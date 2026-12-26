//! Decode four residual codebooks with the 32 kHz, non-causal EnCodec.
//! Tensors are time-major. Matrix products keep the convolutions on the
//! selected Candle device and avoid requiring a separate cuDNN runtime.
use super::decoder::Codes;
use candle_core::{Result, Tensor};
use candle_nn::{lstm, LSTMConfig, VarBuilder, RNN};

struct Conv {
    weight: Tensor,
    bias: Tensor,
}
impl Conv {
    fn load(v: VarBuilder<'_>) -> Result<Self> {
        let v = v.pp("conv");
        let w = v.get_unchecked("weight_v")?;
        let scale = v
            .get_unchecked("weight_g")?
            .div(&w.sqr()?.sum_keepdim((1, 2))?.sqrt()?)?;
        Ok(Self {
            weight: w
                .broadcast_mul(&scale)?
                .transpose(1, 2)?
                .contiguous()?
                .flatten_from(1)?,
            bias: v.get_unchecked("bias")?,
        })
    }

    // Stride one, dilation one. Reflect without repeating the edge sample.
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let (len, channels) = x.dims2()?;
        let kernel = self.weight.dim(1)? / channels;
        let radius = kernel / 2;
        let mut parts = Vec::new();
        for i in (1..=radius).rev() {
            parts.push(x.narrow(0, i, 1)?)
        }
        parts.push(x.clone());
        for i in 1..=radius {
            parts.push(x.narrow(0, len - 1 - i, 1)?)
        }
        let padded = Tensor::cat(&parts, 0)?;
        let windows = (0..kernel)
            .map(|i| padded.narrow(0, i, len))
            .collect::<Result<Vec<_>>>()?;
        Tensor::cat(&windows, 1)?
            .matmul(&self.weight.t()?)?
            .broadcast_add(&self.bias)
    }

    // Each frame projects to two adjacent stride-sized blocks. Sum their
    // overlap and trim half a stride at each end (odd extra sample on left).
    fn upsample(&self, x: &Tensor, stride: usize) -> Result<Tensor> {
        let len = x.dim(0)? * stride;
        let channels = self.bias.dim(0)?;
        let y = x.matmul(&self.weight)?.reshape(((), 2, stride, channels))?;
        let part = |i| y.narrow(1, i, 1)?.contiguous()?.reshape((len, channels));
        let out =
            (part(0)?.pad_with_zeros(0, 0, stride)? + part(1)?.pad_with_zeros(0, stride, 0)?)?;
        out.narrow(0, stride.div_ceil(2), len)?
            .broadcast_add(&self.bias)
    }
}

struct Stage {
    stride: usize,
    up: Conv,
    reduce: Conv,
    expand: Conv,
}
impl Stage {
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        let x = self.up.upsample(&x.elu(1.)?, self.stride)?;
        let h = self.reduce.forward(&x.elu(1.)?)?.elu(1.)?;
        x + self.expand.forward(&h)?
    }
}

pub fn decode(vb: VarBuilder<'_>, codes: &Codes) -> Result<Vec<f32>> {
    let enc = vb.pp("audio_encoder");
    let frames = codes[0].len();
    let mut latents = Tensor::zeros((frames, 128), vb.dtype(), vb.device())?;
    for (i, ids) in codes.iter().enumerate() {
        let table = enc.get((2048, 128), &format!("quantizer.layers.{i}.codebook.embed"))?;
        latents = (latents + table.index_select(&Tensor::new(ids.as_slice(), vb.device())?, 0)?)?;
    }
    let v = enc.pp("decoder.layers");
    let residual = Conv::load(v.pp(0))?.forward(&latents)?.unsqueeze(0)?;
    let mut x = residual.clone();
    for layer_idx in 0..2 {
        let layer = lstm(
            1024,
            1024,
            LSTMConfig {
                layer_idx,
                ..Default::default()
            },
            v.pp("1.lstm"),
        )?;
        x = layer.states_to_tensor(&layer.seq(&x)?)?;
    }
    let x = (x + residual)?.squeeze(0)?;
    let mut stages = Vec::new();
    for (i, stride) in [8, 5, 4, 4].into_iter().enumerate() {
        let j = 3 + i * 3;
        stages.push(Stage {
            stride,
            up: Conv::load(v.pp(j))?,
            reduce: Conv::load(v.pp(j + 1).pp("block.1"))?,
            expand: Conv::load(v.pp(j + 1).pp("block.3"))?,
        });
    }
    let last = Conv::load(v.pp(15))?;
    // Only the recurrent stage needs the whole timeline. Include neighboring
    // frames for the finite receptive field of the upsampling stack.
    let mut audio = Vec::with_capacity(frames * 640);
    for start in (0..frames).step_by(50) {
        let end = frames.min(start + 50);
        let left = start.saturating_sub(4);
        let right = frames.min(end + 4);
        let mut h = x.narrow(0, left, right - left)?;
        for stage in &stages {
            h = stage.apply(&h)?;
        }
        let pcm =
            last.forward(&h.elu(1.)?)?
                .narrow(0, (start - left) * 640, (end - start) * 640)?;
        audio.extend(pcm.flatten_all()?.to_vec1::<f32>()?);
    }
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use candle_core::Device;
    #[test]
    fn centered_odd_stride_upsampling() {
        let d = &Device::Cpu;
        let op = Conv {
            weight: Tensor::new(&[[1f32, 2., 3., 4., 5., 6.]], d).unwrap(),
            bias: Tensor::new(&[0f32], d).unwrap(),
        };
        let x = Tensor::new(&[[1f32], [2.]], d).unwrap();
        let y = op.upsample(&x, 3).unwrap();
        assert_eq!(
            y.flatten_all().unwrap().to_vec1::<f32>().unwrap(),
            [3., 6., 9., 12., 8., 10.]
        );
    }
}
