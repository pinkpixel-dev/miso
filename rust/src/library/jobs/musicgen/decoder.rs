//! MusicGen Small uses four codebooks staggered by one position each.
//! We cache self-attention keys/values and project the prompt once per layer.
use candle_core::{Result, Tensor};
use candle_nn::{
    kv_cache::KvCache,
    ops::{layer_norm, softmax_last_dim},
    VarBuilder,
};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

const BOOKS: usize = 4;
const VOCAB: usize = 2048;
const PAD: u32 = VOCAB as u32;
const D: usize = 1024;

struct Norm(Tensor, Tensor);
impl Norm {
    fn new(v: VarBuilder<'_>) -> Result<Self> {
        Ok(Self(v.get(D, "weight")?, v.get(D, "bias")?))
    }
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        layer_norm(x, &self.0, &self.1, 1e-5)
    }
}

fn heads(x: Tensor, batch: usize) -> Result<Tensor> {
    x.reshape((batch, (), 16, 64))?
        .transpose(1, 2)?
        .contiguous()?
        .reshape((batch * 16, (), 64))
}
fn attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Result<Tensor> {
    let scores = q.matmul(&k.t()?)?.affine(0.125, 0.)?;
    softmax_last_dim(&scores)?.matmul(v)?.reshape(((), D))
}

struct Block {
    norm: Norm,
    query: Tensor,
    key: Tensor,
    value: Tensor,
    out: Tensor,
    cache: KvCache,
    cross_norm: Norm,
    cross_query: Tensor,
    cross_k: Tensor,
    cross_v: Tensor,
    cross_out: Tensor,
    final_norm: Norm,
    fc1: Tensor,
    fc2: Tensor,
}
impl Block {
    fn new(v: VarBuilder<'_>, text: &Tensor, steps: usize) -> Result<Self> {
        let proj = |prefix: &str| v.get((D, D), &format!("{prefix}.weight"))?.t();
        Ok(Self {
            norm: Norm::new(v.pp("self_attn_layer_norm"))?,
            query: proj("self_attn.q_proj")?,
            key: proj("self_attn.k_proj")?,
            value: proj("self_attn.v_proj")?,
            out: proj("self_attn.out_proj")?,
            cache: KvCache::new(1, steps),
            cross_norm: Norm::new(v.pp("encoder_attn_layer_norm"))?,
            cross_query: proj("encoder_attn.q_proj")?,
            cross_k: heads(text.matmul(&proj("encoder_attn.k_proj")?)?, 1)?,
            cross_v: heads(text.matmul(&proj("encoder_attn.v_proj")?)?, 1)?,
            cross_out: proj("encoder_attn.out_proj")?,
            final_norm: Norm::new(v.pp("final_layer_norm"))?,
            fc1: v.get((4096, D), "fc1.weight")?.t()?,
            fc2: v.get((D, 4096), "fc2.weight")?.t()?,
        })
    }
    fn step(&mut self, x: Tensor, batch: usize) -> Result<Tensor> {
        let h = self.norm.apply(&x)?;
        let q = heads(h.matmul(&self.query)?, batch)?;
        let (k, v) = self.cache.append(
            &heads(h.matmul(&self.key)?, batch)?,
            &heads(h.matmul(&self.value)?, batch)?,
        )?;
        let x = (x + attention(&q, &k, &v)?.matmul(&self.out)?)?;
        // Unconditional text is zero and the attention projections have no bias.
        let prompt = self.cross_norm.apply(&x.narrow(0, 0, 1)?)?;
        let q = heads(prompt.matmul(&self.cross_query)?, 1)?;
        let context = attention(&q, &self.cross_k, &self.cross_v)?.matmul(&self.cross_out)?;
        let x = (x + context.pad_with_zeros(0, 0, batch - 1)?)?;
        let h = self.final_norm.apply(&x)?.matmul(&self.fc1)?.gelu_erf()?;
        x + h.matmul(&self.fc2)?
    }
}

fn sample(scores: &[f32], k: usize, temperature: f64, rng: &mut ChaCha8Rng) -> Result<u32> {
    if scores.iter().any(|v| !v.is_finite()) {
        candle_core::bail!("Invalid decoder logits")
    }
    let mut ids: Vec<_> = (0..scores.len()).collect();
    ids.select_nth_unstable_by(k - 1, |&a, &b| {
        scores[b].total_cmp(&scores[a]).then(a.cmp(&b))
    });
    ids.truncate(k);
    ids.sort_unstable();
    let peak = ids
        .iter()
        .map(|&i| scores[i])
        .fold(f32::NEG_INFINITY, f32::max);
    let weight = |i: usize| ((scores[i] - peak) as f64 / temperature).exp();
    let mut draw = rng.random::<f64>() * ids.iter().map(|&i| weight(i)).sum::<f64>();
    for &i in &ids {
        draw -= weight(i);
        if draw <= 0. {
            return Ok(i as u32);
        }
    }
    Ok(ids[k - 1] as u32)
}

fn frame_index(step: usize, book: usize, frames: usize) -> Option<usize> {
    step.checked_sub(book).filter(|&i| i < frames)
}

pub type Codes = [Vec<u32>; BOOKS];
pub fn generate(
    vb: VarBuilder<'_>,
    text: &Tensor,
    opts: &super::Options,
    progress: &super::AtomicU8,
) -> Result<Codes> {
    let steps = opts.frames + BOOKS - 1;
    let batch = if opts.guidance == 1. { 1 } else { 2 };
    let d = vb.pp("decoder.model.decoder");
    let pos = d.get((2048, D), "embed_positions.weights")?;
    let embeds = (0..BOOKS)
        .map(|i| d.get((VOCAB + 1, D), &format!("embed_tokens.{i}.weight")))
        .collect::<Result<Vec<_>>>()?;
    let heads = (0..BOOKS)
        .map(|i| {
            vb.get((VOCAB, D), &format!("decoder.lm_heads.{i}.weight"))?
                .t()
        })
        .collect::<Result<Vec<_>>>()?;
    let mut layers = (0..24)
        .map(|i| Block::new(d.pp(format!("layers.{i}")), text, steps))
        .collect::<Result<Vec<_>>>()?;
    let norm = Norm::new(d.pp("layer_norm"))?;
    let mut rng = ChaCha8Rng::seed_from_u64(opts.seed);
    let mut prev = [PAD; BOOKS];
    let mut codes = std::array::from_fn(|_| Vec::with_capacity(opts.frames));
    for step in 0..steps {
        let mut x = pos.narrow(0, step, 1)?;
        for (table, id) in embeds.iter().zip(prev) {
            x = (x + table.narrow(0, id as usize, 1)?)?;
        }
        x = x.repeat((batch, 1))?;
        for layer in &mut layers {
            x = layer.step(x, batch)?;
        }
        let h = norm.apply(&x)?;
        // Guidance commutes with the bias-free output projections.
        let h = if batch == 2 {
            let uncond = h.narrow(0, 1, 1)?;
            (&uncond + (h.narrow(0, 0, 1)? - &uncond)?.affine(opts.guidance, 0.)?)?
        } else {
            h
        };
        for b in 0..BOOKS {
            prev[b] = PAD;
            if frame_index(step, b, opts.frames).is_some() {
                let scores = h.matmul(&heads[b])?.flatten_all()?.to_vec1::<f32>()?;
                prev[b] = sample(&scores, opts.top_k, opts.temperature, &mut rng)?;
                codes[b].push(prev[b]);
            }
        }
        progress.store(
            ((step + 1) * 100 / steps) as u8,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    Ok(codes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_books_are_aligned() {
        for n in [1, 50, 1500] {
            for b in 0..4 {
                let pairs: Vec<_> = (0..n + 3)
                    .filter_map(|i| frame_index(i, b, n).map(|j| (i, j)))
                    .collect();
                assert_eq!(pairs, (0..n).map(|j| (j + b, j)).collect::<Vec<_>>());
            }
        }
    }
    #[test]
    fn sampling_is_seeded_and_restricted_to_top_k() {
        let draw = || {
            let mut rng = ChaCha8Rng::seed_from_u64(12);
            (0..40)
                .map(|_| sample(&[0., 1000., 999., 1.], 2, 1., &mut rng).unwrap())
                .collect::<Vec<_>>()
        };
        let a = draw();
        assert_eq!(a, draw());
        assert!(a.contains(&1) && a.contains(&2) && a.iter().all(|&i| i == 1 || i == 2));
    }
}
