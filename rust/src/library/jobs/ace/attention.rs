use super::weights::Weights;
use candle_core::{Device, Result, Tensor};
use candle_nn::{ops::softmax_last_dim, rotary_emb::rope};

const TILE: usize = 128;
pub struct Positions {
    cos: Tensor,
    sin: Tensor,
    masks: Vec<Tensor>,
}
impl Positions {
    pub fn new(n: usize, dev: &Device, mask: Mask) -> Result<Self> {
        let period = if let Mask::Groups(width) = mask {
            width
        } else {
            n
        };
        let angles: Vec<_> = (0..n)
            .flat_map(|i| {
                (0..64).map(move |j| (i % period) as f32 * 1e6f32.powf(-(j as f32) / 64.))
            })
            .collect();
        let a = Tensor::from_vec(angles, (n, 64), dev)?;
        Ok(Self {
            cos: a.cos()?,
            sin: a.sin()?,
            masks: mask.tiles(n, dev)?,
        })
    }
}

#[derive(Clone, Copy)]
pub enum Mask {
    Causal,
    Full,
    Local,
    Groups(usize),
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
            Self::Full | Self::Groups(_) => 0..len,
            Self::Local => start.saturating_sub(128)..(end + 128).min(len),
        }
    }
    // A sequence uses identical local or causal masks at every layer and
    // diffusion step. Build and transfer each tile only once.
    fn tiles(self, n: usize, dev: &Device) -> Result<Vec<Tensor>> {
        let mut tiles = Vec::new();
        if matches!(self, Self::Causal | Self::Local) {
            for start in (0..n).step_by(TILE) {
                let end = (start + TILE).min(n);
                let range = self.range(start, end, n);
                let values = (start..end)
                    .flat_map(|i| {
                        range.clone().map(move |j| {
                            if self.allows(i, j) {
                                0f32
                            } else {
                                f32::NEG_INFINITY
                            }
                        })
                    })
                    .collect::<Vec<_>>();
                tiles.push(Tensor::from_vec(values, (end - start, range.len()), dev)?);
            }
        }
        Ok(tiles)
    }
    fn allows(self, i: usize, j: usize) -> bool {
        match self {
            Self::Causal => j <= i,
            Self::Full | Self::Groups(_) => true,
            Self::Local => i.abs_diff(j) <= 128,
        }
    }
}

// Tile query positions, never truncate the keys for full attention.
// This keeps the score tensor bounded even for a five-minute song.
fn attend(q: &Tensor, k: &Tensor, v: &Tensor, mask: Mask, offsets: &[Tensor]) -> Result<Tensor> {
    if let Mask::Groups(width) = mask {
        // Every five-frame audio code is a separate attention sequence.
        let (heads, n, d) = q.dims3()?;
        let grouped = |h: &Tensor| h.reshape((heads * (n / width), width, d));
        let scores = grouped(q)?
            .matmul(&grouped(k)?.t()?)?
            .affine(1. / (d as f64).sqrt(), 0.)?;
        return softmax_last_dim(&scores)?
            .matmul(&grouped(v)?)?
            .reshape((heads, n, d))?
            .transpose(0, 1)?
            .flatten_from(1);
    }
    let nq = q.dim(1)?;
    let nk = k.dim(1)?;
    let mut out = Vec::new();
    for start in (0..nq).step_by(TILE) {
        let end = (start + TILE).min(nq);
        let range = mask.range(start, end, nk);
        let slice = |t: &Tensor| t.narrow(1, range.start, range.len())?.contiguous();
        let mut scores = q
            .narrow(1, start, end - start)?
            .contiguous()?
            .matmul(&slice(k)?.t()?)?
            .affine(1. / 128f64.sqrt(), 0.)?;
        if let Some(offset) = offsets.get(if matches!(mask, Mask::Full) {
            0
        } else {
            start / TILE
        }) {
            if offset.rank() == 2 && matches!(mask, Mask::Full) {
                scores = scores.broadcast_add(&offset.narrow(0, start, end - start)?)?;
            } else {
                scores = scores.broadcast_add(offset)?;
            }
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

fn project(
    w: &Weights,
    prefix: &str,
    src: &Tensor,
    s: &str,
    heads: usize,
    positions: Option<&Positions>,
) -> Result<Tensor> {
    let mut h = w
        .linear(src, &format!("{prefix}.{s}_proj"))?
        .reshape((src.dim(0)?, heads, 128))?;
    if s != "v" {
        h = w.norm(&h, &format!("{prefix}.{s}_norm"))?;
    }
    h = h.transpose(0, 1)?.contiguous()?;
    if s != "v" {
        if let Some(pos) = positions {
            h = rope(&h.unsqueeze(0)?, &pos.cos, &pos.sin)?.squeeze(0)?;
        }
    }
    if heads == 8 {
        let h = h.unsqueeze(1)?;
        Tensor::cat(&[&h, &h], 1)?.reshape((16, src.dim(0)?, 128))
    } else {
        Ok(h)
    }
}
pub fn attention(
    w: &Weights,
    x: &Tensor,
    prefix: &str,
    positions: &Positions,
    mask: Mask,
) -> Result<Tensor> {
    let q = project(w, prefix, x, "q", 16, Some(positions))?;
    let k = project(w, prefix, x, "k", 8, Some(positions))?;
    let v = project(w, prefix, x, "v", 8, None)?;
    let offsets = if matches!(mask, Mask::Full) {
        &[][..]
    } else {
        positions.masks.as_slice()
    };
    w.linear(
        &attend(&q, &k, &v, mask, offsets)?,
        &format!("{prefix}.o_proj"),
    )
}

// The caption, voice and lyric keys/values stay fixed across all eight
// iterations. Cache only as many layers as the job's memory budget allows.
pub struct Condition {
    hidden: Tensor,
    bias: Option<Tensor>,
    first: usize,
    layers: Vec<Option<(Tensor, Tensor)>>,
}
impl Condition {
    pub fn new(
        hidden: Tensor,
        words: std::ops::Range<usize>,
        focus: f64,
        timing: Option<&super::lyrics::Timing>,
        queries: usize,
    ) -> Result<Self> {
        let n = hidden.dim(0)?;
        // Adding log(focus) before softmax scales only the odds of attending
        // to lyric content. Caption, language prefix and timbre stay neutral.
        let bias = if words.is_empty() || (focus == 1. && timing.is_none()) {
            None
        } else {
            let mut offsets = vec![0f32; n];
            offsets[words].fill(focus.ln() as f32);
            Some(match timing {
                Some(plan) => plan.bias(queries, &offsets, hidden.device())?,
                None => Tensor::from_vec(offsets, n, hidden.device())?,
            })
        };
        Ok(Self {
            hidden,
            bias,
            first: 0,
            layers: vec![],
        })
    }
    pub fn shard(
        &self,
        device: &Device,
        layers: std::ops::Range<usize>,
        budget: &mut usize,
    ) -> Result<Self> {
        let per_layer = 2 * 2048 * self.hidden.dim(0)? * 4;
        let count = (*budget / per_layer).min(layers.len());
        *budget -= count * per_layer;
        Ok(Self {
            hidden: super::transfer(&self.hidden, device)?,
            bias: self
                .bias
                .as_ref()
                .map(|t| super::transfer(t, device))
                .transpose()?,
            first: layers.start,
            layers: vec![None; count],
        })
    }
    pub fn cross(&mut self, w: &Weights, x: &Tensor, i: usize) -> Result<Tensor> {
        let key = format!("decoder.layers.{i}.cross_attn");
        let q = project(w, &key, x, "q", 16, None)?;
        let (k, v) = if let Some(Some(kv)) = self.layers.get(i - self.first) {
            kv.clone()
        } else {
            let kv = (
                project(w, &key, &self.hidden, "k", 8, None)?,
                project(w, &key, &self.hidden, "v", 8, None)?,
            );
            if let Some(slot) = self.layers.get_mut(i - self.first) {
                *slot = Some(kv.clone())
            }
            kv
        };
        w.linear(
            &attend(&q, &k, &v, Mask::Full, self.bias.as_slice())?,
            &format!("{key}.o_proj"),
        )
    }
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
    mask: Mask,
) -> Result<Tensor> {
    let n = x.dim(0)?;
    let positions = Positions::new(n, &w.device, mask)?;
    for i in 0..depth {
        let key = format!("{prefix}layers.{i}");
        let mask = if matches!(mask, Mask::Local) {
            Mask::alternating(i)
        } else {
            mask
        };
        let h = w.norm(&x, &format!("{key}.input_layernorm"))?;
        x = (x + attention(w, &h, &format!("{key}.self_attn"), &positions, mask)?)?;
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
            let y = attend(&zeros, &zeros, &v, mask, &mask.tiles(300, d).unwrap())
                .unwrap()
                .flatten_all()
                .unwrap()
                .to_vec1::<f32>()
                .unwrap();
            for (i, sample) in y.iter().enumerate() {
                let expected = match mask {
                    Mask::Full | Mask::Groups(_) => 149.5,
                    Mask::Local => (i.saturating_sub(128) + (i + 128).min(299)) as f32 / 2.,
                    Mask::Causal => i as f32 / 2.,
                };
                assert!((sample - expected).abs() < 0.001);
            }
        }
    }

    #[test]
    fn grouped_attention_isolates_codes() {
        let dev = &Device::Cpu;
        let q = Tensor::zeros((2, 10, 1), candle_core::DType::F32, dev).unwrap();
        let v = Tensor::arange(0f32, 20., dev)
            .unwrap()
            .reshape((2, 10, 1))
            .unwrap();
        let out = attend(&q, &q, &v, Mask::Groups(5), &[])
            .unwrap()
            .to_vec2::<f32>()
            .unwrap();
        for (i, row) in out.iter().enumerate() {
            for (head, x) in row.iter().enumerate() {
                assert!((x - (i / 5 * 5 + 2 + 10 * head) as f32).abs() < 1e-5)
            }
        }
    }
    #[test]
    fn lyric_focus_and_budget_are_scoped() {
        let dev = &Device::Cpu;
        let t = Tensor::zeros((4, 128), candle_core::DType::F32, dev).unwrap();
        let mut budget = 65537;
        let cond = Condition::new(t.clone(), 1..3, 2., None, 0)
            .unwrap()
            .shard(dev, 12..24, &mut budget)
            .unwrap();
        assert_eq!((cond.layers.len(), budget), (1, 1));
        let q = t.unsqueeze(0).unwrap();
        let v = Tensor::new(&[[[0f32], [1.], [1.], [0.]]], dev).unwrap();
        for (bias, expected) in [(cond.bias.clone(), 2. / 3.), (None, 0.5)] {
            let x = attend(&q, &q, &v, Mask::Full, bias.as_slice())
                .unwrap()
                .flatten_all()
                .unwrap()
                .to_vec1::<f32>()
                .unwrap();
            assert!(x.iter().all(|v| (v - expected).abs() < 1e-6));
        }
    }
}
