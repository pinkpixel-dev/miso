use super::weights::Weights;
use candle_core::{Device, Result, Tensor};
use candle_nn::{ops::softmax_last_dim, rotary_emb::rope};

pub struct Positions(Tensor, Tensor);
impl Positions {
    pub fn new(n: usize, dev: &Device) -> Result<Self> {
        let angles: Vec<_> = (0..n)
            .flat_map(|i| (0..64).map(move |j| i as f32 * 1e6f32.powf(-(j as f32) / 64.)))
            .collect();
        let a = Tensor::from_vec(angles, (n, 64), dev)?;
        Ok(Self(a.cos()?, a.sin()?))
    }
}

#[derive(Clone, Copy)]
pub enum Mask {
    Causal,
    Full,
    Local,
}
impl Mask {
    pub fn alternating(i: usize) -> Self {
        if i.is_multiple_of(2) {
            Self::Local
        } else {
            Self::Full
        }
    }
    fn range(self, start: usize, end: usize, len: usize) -> std::ops::Range<usize> {
        match self {
            Self::Causal => 0..end,
            Self::Full => 0..len,
            Self::Local => start.saturating_sub(128)..(end + 128).min(len),
        }
    }
    fn allows(self, i: usize, j: usize) -> bool {
        match self {
            Self::Causal => j <= i,
            Self::Full => true,
            Self::Local => i.abs_diff(j) <= 128,
        }
    }
}

// Tile query positions, never truncate the keys for full attention.
// This keeps the score tensor bounded even for a five-minute song.
fn attend(q: &Tensor, k: &Tensor, v: &Tensor, mask: Mask) -> Result<Tensor> {
    let nq = q.dim(1)?;
    let nk = k.dim(1)?;
    let mut out = Vec::new();
    for start in (0..nq).step_by(128) {
        let end = (start + 128).min(nq);
        let range = mask.range(start, end, nk);
        let slice = |t: &Tensor| t.narrow(1, range.start, range.len())?.contiguous();
        let mut scores = q
            .narrow(1, start, end - start)?
            .contiguous()?
            .matmul(&slice(k)?.t()?)?
            .affine(1. / 128f64.sqrt(), 0.)?;
        if !matches!(mask, Mask::Full) {
            let values: Vec<_> = (start..end)
                .flat_map(|i| {
                    range.clone().map(move |j| {
                        if mask.allows(i, j) {
                            0f32
                        } else {
                            f32::NEG_INFINITY
                        }
                    })
                })
                .collect();
            scores = scores.broadcast_add(&Tensor::from_vec(
                values,
                (end - start, range.len()),
                q.device(),
            )?)?;
        }
        out.push(
            softmax_last_dim(&scores)?
                .matmul(&slice(v)?)?
                .transpose(0, 1)?
                .flatten_from(1)?,
        );
    }
    Tensor::cat(&out, 0)
}

pub fn attention(
    w: &Weights,
    x: &Tensor,
    prefix: &str,
    context: Option<&Tensor>,
    positions: Option<&Positions>,
    mask: Mask,
) -> Result<Tensor> {
    let project = |src: &Tensor, s: &str, heads: usize| -> Result<Tensor> {
        let mut h =
            w.linear(src, &format!("{prefix}.{s}_proj"))?
                .reshape((src.dim(0)?, heads, 128))?;
        if s != "v" {
            h = w.norm(&h, &format!("{prefix}.{s}_norm"))?;
        }
        h = h.transpose(0, 1)?.contiguous()?;
        if s != "v" {
            if let Some(pos) = positions {
                h = rope(&h.unsqueeze(0)?, &pos.0, &pos.1)?.squeeze(0)?;
            }
        }
        if heads == 8 {
            let h = h.unsqueeze(1)?;
            Tensor::cat(&[&h, &h], 1)?.reshape((16, src.dim(0)?, 128))
        } else {
            Ok(h)
        }
    };
    let source = context.unwrap_or(x);
    let q = project(x, "q", 16)?;
    let k = project(source, "k", 8)?;
    let v = project(source, "v", 8)?;
    w.linear(&attend(&q, &k, &v, mask)?, &format!("{prefix}.o_proj"))
}

pub fn mlp(w: &Weights, x: &Tensor, key: &str) -> Result<Tensor> {
    let gate = w.linear(x, &format!("{key}.gate_proj"))?.silu()?;
    let h = (gate * w.linear(x, &format!("{key}.up_proj"))?)?;
    w.linear(&h, &format!("{key}.down_proj"))
}

pub fn encode(
    w: &Weights,
    mut x: Tensor,
    prefix: &str,
    depth: usize,
    causal: bool,
) -> Result<Tensor> {
    let positions = Positions::new(x.dim(0)?, &w.device)?;
    for i in 0..depth {
        let key = format!("{prefix}layers.{i}");
        let mask = if causal {
            Mask::Causal
        } else {
            Mask::alternating(i)
        };
        let h = w.norm(&x, &format!("{key}.input_layernorm"))?;
        x = (x + attention(
            w,
            &h,
            &format!("{key}.self_attn"),
            None,
            Some(&positions),
            mask,
        )?)?;
        let h = w.norm(&x, &format!("{key}.post_attention_layernorm"))?;
        x = (x + mlp(w, &h, &format!("{key}.mlp"))?)?;
    }
    w.norm(&x, &format!("{prefix}norm"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiled_windows_include_both_endpoints() {
        let d = &Device::Cpu;
        let zeros = Tensor::zeros((1, 300, 128), candle_core::DType::F32, d).unwrap();
        let v = Tensor::arange(0f32, 300., d)
            .unwrap()
            .reshape((1, 300, 1))
            .unwrap();
        for mask in [Mask::Full, Mask::Local, Mask::Causal] {
            let y = attend(&zeros, &zeros, &v, mask)
                .unwrap()
                .flatten_all()
                .unwrap()
                .to_vec1::<f32>()
                .unwrap();
            for (i, sample) in y.iter().enumerate() {
                let expected = match mask {
                    Mask::Full => 149.5,
                    Mask::Local => (i.saturating_sub(128) + (i + 128).min(299)) as f32 / 2.,
                    Mask::Causal => i as f32 / 2.,
                };
                assert!((sample - expected).abs() < 0.001);
            }
        }
    }
}
