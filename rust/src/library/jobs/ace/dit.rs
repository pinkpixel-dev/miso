//! Direct text-to-music flow matching, ACE-Step 1.5 Turbo (shift 3).
use super::{
    attention::{attention, encode, mlp, Mask, Positions},
    weights::Weights,
};
use candle_core::{DType, Result, Tensor};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::sync::atomic::{AtomicU8, Ordering};

pub fn condition(
    qwen: &Weights,
    w: &Weights,
    caption: &[u32],
    lyrics: &[u32],
    silence: &Tensor,
) -> Result<Tensor> {
    let text = qwen.embeddings(caption)?;
    let words = qwen.embeddings(lyrics)?;
    let text = encode(qwen, text, "", 28, true)?;
    let text = w.linear(&text, "encoder.text_projector")?;
    let words = w.linear(&words, "encoder.lyric_encoder.embed_tokens")?;
    let words = encode(w, words, "encoder.lyric_encoder.", 8, false)?;
    let reference = w.linear(
        &silence.narrow(0, 0, 750)?,
        "encoder.timbre_encoder.embed_tokens",
    )?;
    let timbre = encode(w, reference, "encoder.timbre_encoder.", 4, false)?.narrow(0, 0, 1)?;
    w.linear(
        &Tensor::cat(&[words, timbre, text], 0)?,
        "decoder.condition_embedder",
    )
}

fn time(w: &Weights, t: f64, key: &str) -> Result<(Tensor, Tensor)> {
    let angles = (0..128).map(|i| 1000. * t * 10000f64.powf(-(i as f64) / 128.));
    let values: Vec<_> = angles
        .clone()
        .map(f64::cos)
        .chain(angles.map(f64::sin))
        .map(|x| x as f32)
        .collect();
    let input = Tensor::from_vec(values, (1, 256), &w.device)?;
    let h = w.linear(&input, &format!("{key}.linear_1"))?.silu()?;
    let h = w.linear(&h, &format!("{key}.linear_2"))?;
    let proj = w
        .linear(&h.silu()?, &format!("{key}.time_proj"))?
        .reshape((6, 2048))?;
    Ok((h, proj))
}

fn modulate(x: &Tensor, m: &Tensor, row: usize) -> Result<Tensor> {
    x.broadcast_mul(&m.get(row + 1)?.affine(1., 1.)?)?
        .broadcast_add(&m.get(row)?)
}
fn layer(
    w: &Weights,
    i: usize,
    x: Tensor,
    cond: &Tensor,
    proj: &Tensor,
    pos: &Positions,
) -> Result<Tensor> {
    let key = format!("decoder.layers.{i}");
    let m = (w.get(&format!("{key}.scale_shift_table"))?.squeeze(0)? + proj)?;
    let h = modulate(&w.norm(&x, &format!("{key}.self_attn_norm"))?, &m, 0)?;
    let h = attention(
        w,
        &h,
        &format!("{key}.self_attn"),
        None,
        Some(pos),
        Mask::alternating(i),
    )?;
    let x = (x + h.broadcast_mul(&m.get(2)?)?)?;
    let h = w.norm(&x, &format!("{key}.cross_attn_norm"))?;
    let x = (x + attention(
        w,
        &h,
        &format!("{key}.cross_attn"),
        Some(cond),
        None,
        Mask::Full,
    )?)?;
    let h = modulate(&w.norm(&x, &format!("{key}.mlp_norm"))?, &m, 3)?;
    x + mlp(w, &h, &format!("{key}.mlp"))?.broadcast_mul(&m.get(5)?)?
}

fn gaussian(seed: u64, n: usize) -> Vec<f32> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut noise = Vec::with_capacity(n * 64);
    for _ in 0..n * 32 {
        let radius = (-2. * (1. - rng.random::<f64>()).ln()).sqrt();
        let theta = std::f64::consts::TAU * rng.random::<f64>();
        noise.extend([(radius * theta.cos()) as f32, (radius * theta.sin()) as f32]);
    }
    noise
}

fn patch(context: &Tensor, x: &Tensor) -> Result<Tensor> {
    let frames = x.dim(0)?;
    Tensor::cat(&[context, x], 1)?
        .pad_with_zeros(0, 0, frames % 2)?
        .reshape((frames.div_ceil(2), 384))
}

pub fn sample(
    w: &Weights,
    cond: &Tensor,
    silence: &Tensor,
    seed: u64,
    progress: &AtomicU8,
) -> Result<Tensor> {
    let n = silence.dim(0)?;
    let mut x = Tensor::from_vec(gaussian(seed, n), (n, 64), &w.device)?;
    let mask = Tensor::ones((n, 64), DType::F32, &w.device)?;
    let context = Tensor::cat(&[silence, &mask], 1)?;
    let pos = Positions::new(n.div_ceil(2), &w.device)?;
    let kernel = |name: &str| w.get(name)?.transpose(1, 2)?.contiguous()?.flatten_from(1);
    let input = kernel("decoder.proj_in.1.weight")?.t()?;
    let output = kernel("decoder.proj_out.1.weight")?;
    // In the Turbo ODE both time inputs are equal, so the difference is zero.
    let (delta, delta_proj) = time(w, 0., "decoder.time_embed_r")?;
    let schedule = [1., 21. / 22., 0.9, 5. / 6., 0.75, 9. / 14., 0.5, 0.3, 0.];
    for (step, pair) in schedule.windows(2).enumerate() {
        let (embed, proj) = time(w, pair[0], "decoder.time_embed")?;
        let proj = (proj + &delta_proj)?;
        let mut h = patch(&context, &x)?
            .matmul(&input)?
            .broadcast_add(&w.get("decoder.proj_in.1.bias")?)?;
        for i in 0..24 {
            h = layer(w, i, h, cond, &proj, &pos)?;
            progress.store(
                10 + ((step * 24 + i + 1) * 75 / 192) as u8,
                Ordering::Relaxed,
            );
        }
        let m = w
            .get("decoder.scale_shift_table")?
            .squeeze(0)?
            .broadcast_add(&(embed + &delta)?)?;
        let h = modulate(&w.norm(&h, "decoder.norm_out")?, &m, 0)?;
        let v = h
            .matmul(&output)?
            .reshape((n.div_ceil(2) * 2, 64))?
            .narrow(0, 0, n)?
            .broadcast_add(&w.get("decoder.proj_out.1.bias")?)?;
        x = (x - v.affine(pair[0] - pair[1], 0.)?)?;
    }
    Ok(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seeded_noise_and_odd_patch_padding() {
        let noise = gaussian(7, 125);
        assert_eq!(noise, gaussian(7, 125));
        assert_ne!(noise, gaussian(8, 125));
        let x = Tensor::from_vec(noise, (125, 64), &candle_core::Device::Cpu).unwrap();
        let ctx = Tensor::cat(&[&x, &x], 1).unwrap();
        let h = patch(&ctx, &x).unwrap();
        assert_eq!(h.dims(), [63, 384]);
        assert!(h.get(62).unwrap().to_vec1::<f32>().unwrap()[192..]
            .iter()
            .all(|&x| x == 0.));
    }
}
