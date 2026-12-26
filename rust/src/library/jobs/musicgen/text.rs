//! The checkpoint's T5-base encoder. Relative position biases are shared
//! across layers. Unlike the audio decoder, T5 does not scale attention.
use candle_core::{Result, Tensor};
use candle_nn::{
    ops::{rms_norm, softmax_last_dim},
    VarBuilder,
};

fn bucket(distance: isize) -> u32 {
    let n = distance.unsigned_abs();
    let base = if distance > 0 { 16 } else { 0 };
    base + if n < 8 {
        n as u32
    } else {
        (8 + ((n as f64 / 8.).ln() * 8. / 16_f64.ln()) as u32).min(15)
    }
}

pub fn encode(vb: VarBuilder<'_>, ids: &[u32]) -> Result<Tensor> {
    let n = ids.len();
    let dev = vb.device();
    let text = vb.pp("text_encoder");
    let encoder = text.pp("encoder");
    let mut x = text
        .get((32128, 768), "shared.weight")?
        .index_select(&Tensor::new(ids, dev)?, 0)?;
    let positions: Vec<_> = (0..n)
        .flat_map(|q| (0..n).map(move |k| bucket(k as isize - q as isize)))
        .collect();
    let bias = encoder
        .get(
            (32, 12),
            "block.0.layer.0.SelfAttention.relative_attention_bias.weight",
        )?
        .index_select(&Tensor::new(positions.as_slice(), dev)?, 0)?
        .t()?
        .contiguous()?
        .reshape((12, n, n))?;
    let norm = |x: &Tensor, p: &VarBuilder| rms_norm(x, &p.get(768, "layer_norm.weight")?, 1e-6);
    for i in 0..12 {
        let layer = encoder.pp(format!("block.{i}.layer"));
        let attn = layer.pp(0);
        let h = norm(&x, &attn)?;
        let project = |k: &str| {
            h.matmul(
                &attn
                    .get((768, 768), &format!("SelfAttention.{k}.weight"))?
                    .t()?,
            )?
            .reshape((n, 12, 64))?
            .transpose(0, 1)?
            .contiguous()
        };
        let logits = (project("q")?.matmul(&project("k")?.t()?)? + &bias)?;
        let context = softmax_last_dim(&logits)?
            .matmul(&project("v")?)?
            .transpose(0, 1)?
            .reshape((n, 768))?;
        x = (x + context.matmul(&attn.get((768, 768), "SelfAttention.o.weight")?.t()?)?)?;
        let ff = layer.pp(1);
        let h = norm(&x, &ff)?
            .matmul(&ff.get((3072, 768), "DenseReluDense.wi.weight")?.t()?)?
            .relu()?;
        x = (x + h.matmul(&ff.get((768, 3072), "DenseReluDense.wo.weight")?.t()?)?)?;
    }
    let h = rms_norm(&x, &encoder.get(768, "final_layer_norm.weight")?, 1e-6)?;
    h.matmul(&vb.get((1024, 768), "enc_to_dec_proj.weight")?.t()?)?
        .broadcast_add(&vb.get(1024, "enc_to_dec_proj.bias")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t5_relative_positions() {
        assert_eq!(
            [0, -1, 1, 7, 8, -128, 511].map(bucket),
            [0, 1, 17, 23, 24, 15, 31]
        );
    }
}
