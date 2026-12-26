//! ACE-Step cover conditioning. Compress five acoustic frames into one
//! finite scalar quantization (FSQ) code, then reconstruct the DiT hints.
use super::{
    attention::{encode, Mask},
    weights::Weights,
};
use candle_core::{Result, Tensor};

const WIDTH: usize = 5;
const LEVELS: [usize; 6] = [8, 8, 8, 5, 5, 5];

fn quantize(x: f32, levels: usize) -> f32 {
    let span = (levels - 1) as f32;
    let limit = 1. + 1. / span;
    let value = ((x / limit).tanh() * limit).clamp(-1., 1.);
    let index = ((value + 1.) * span * 0.5).round();
    index * (2. / span) - 1.
}

fn hints(w: &Weights, frames: &Tensor) -> Result<Tensor> {
    let groups = frames.dim(0)? / WIDTH;
    let x = w.linear(frames, "tokenizer.audio_acoustic_proj")?;
    let x = w
        .linear(&x, "tokenizer.attention_pooler.embed_tokens")?
        .reshape((groups, WIDTH, 2048))?;
    let special = w
        .get("tokenizer.attention_pooler.special_token")?
        .repeat((groups, 1, 1))?;
    let x = Tensor::cat(&[special, x], 1)?.reshape((groups * (WIDTH + 1), 2048))?;
    let x = encode(
        w,
        x,
        "tokenizer.attention_pooler.",
        2,
        Mask::Groups(WIDTH + 1),
    )?;
    let pooled = x
        .reshape((groups, WIDTH + 1, 2048))?
        .narrow(1, 0, 1)?
        .contiguous()?
        .reshape((groups, 2048))?;
    // No need to pack the six quantized values into a single integer
    // just to unpack them again for the detokenizer.
    let mut codes = w
        .linear(&pooled, "tokenizer.quantizer.project_in")?
        .flatten_all()?
        .to_vec1::<f32>()?;
    for (v, levels) in codes.iter_mut().zip(LEVELS.into_iter().cycle()) {
        *v = quantize(*v, levels);
    }
    let codes = Tensor::from_vec(codes, (groups, 6), &w.device)?;
    let h = w.linear(&codes, "tokenizer.quantizer.project_out")?;
    let h = w.linear(&h, "detokenizer.embed_tokens")?.unsqueeze(1)?;
    let h = h
        .broadcast_add(&w.get("detokenizer.special_tokens")?)?
        .reshape((groups * WIDTH, 2048))?;
    let h = encode(w, h, "detokenizer.", 2, Mask::Groups(WIDTH))?;
    w.linear(&h, "detokenizer.proj_out")
}

pub fn condition(w: &Weights, source: &Tensor, silence: &Tensor) -> Result<Tensor> {
    let n = source.dim(0)?;
    let pad = n.next_multiple_of(WIDTH) - n;
    let input = if pad > 0 {
        Tensor::cat(&[source, &silence.narrow(0, 0, pad)?], 0)?
    } else {
        source.clone()
    };
    // The attention windows are independent. Cap intermediate activations
    // for long songs without splitting any code across two batches.
    const BATCH: usize = 256 * WIDTH;
    let mut chunks = Vec::new();
    for start in (0..n).step_by(BATCH) {
        chunks.push(hints(
            w,
            &input.narrow(0, start, (n + pad - start).min(BATCH))?,
        )?);
    }
    Tensor::cat(&chunks, 0)?.narrow(0, 0, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fsq_has_expected_bins() {
        for levels in [5, 8] {
            assert_eq!(quantize(-100., levels), -1.);
            assert_eq!(quantize(100., levels), 1.);
            let mut values = (-100..=100)
                .map(|i| quantize(i as f32 / 20., levels))
                .collect::<Vec<_>>();
            values.dedup();
            assert_eq!(values.len(), levels);
        }
        assert_eq!(quantize(0., 5), 0.);
        assert!((quantize(0., 8) - 1. / 7.).abs() < 1e-6);
    }
}
