//! Mel-Band RoFormer, six alternating time/frequency transformer pairs.
//! This network is specific to the pinned 60-band MLX checkpoint.
use super::dsp::{self, Bin, Frame, BINS};
use candle_core::{Device, Result, Tensor};
use candle_nn::{
    ops::{rms_norm, sigmoid, softmax_last_dim},
    rotary_emb::rope_i,
};
use rustfft::num_complex::Complex32;
use std::collections::HashMap;

pub struct Model {
    weights: HashMap<String, Tensor>,
    device: Device,
}

fn rotary(seq: usize, device: &Device) -> Result<(Tensor, Tensor)> {
    let angles: Vec<_> = (0..seq)
        .flat_map(|p| (0..32).map(move |k| p as f32 * 10000_f32.powf(-(k as f32) / 32.)))
        .collect();
    let angles = Tensor::from_vec(angles, (seq, 32), device)?;
    Ok((angles.cos()?, angles.sin()?))
}

impl Model {
    pub fn load(bytes: &[u8]) -> Result<Self> {
        let device = match std::env::var("MISO_DEVICE").as_deref().unwrap_or("cpu") {
            "cpu" => Device::Cpu,
            #[cfg(feature = "cuda")]
            "cuda" => Device::new_cuda(0)?,
            #[cfg(not(feature = "cuda"))]
            "cuda" => candle_core::bail!("Rebuild with --features cuda for MISO_DEVICE=cuda"),
            _ => candle_core::bail!("MISO_DEVICE must be cpu or cuda"),
        };
        Ok(Self {
            weights: candle_core::safetensors::load_buffer(bytes, &device)?,
            device,
        })
    }

    fn get(&self, name: &str) -> Result<&Tensor> {
        self.weights
            .get(name)
            .ok_or_else(|| candle_core::Error::Msg(format!("Missing tensor {name}")))
    }

    fn norm(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        rms_norm(x, self.get(&format!("{key}.gamma"))?, 1e-12)
    }

    fn linear(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        let y = x.matmul(&self.get(&format!("{key}.weight"))?.t()?)?;
        match self.weights.get(&format!("{key}.bias")) {
            Some(bias) => y.broadcast_add(bias),
            None => Ok(y),
        }
    }

    fn block(&self, x: &Tensor, key: &str, cos: &Tensor, sin: &Tensor) -> Result<Tensor> {
        let (batch, seq, dim) = x.dims3()?;
        let x = x.reshape((batch * seq, dim))?;
        let attn = format!("{key}.layers.0.0");
        let norm = self.norm(&x, &format!("{attn}.norm"))?;
        let heads = |suffix: &str| {
            self.linear(&norm, &format!("{attn}.to_{suffix}"))?
                .reshape((batch, seq, 8, 64))?
                .transpose(1, 2)?
                .contiguous()
        };
        let context = {
            let q = rope_i(&heads("q")?, cos, sin)?;
            let k = rope_i(&heads("k")?, cos, sin)?;
            let scores = q.matmul(&k.t()?)?.affine(0.125, 0.)?;
            softmax_last_dim(&scores)?
                .matmul(&heads("v")?)?
                .transpose(1, 2)?
        };
        let gates = sigmoid(&self.linear(&norm, &format!("{attn}.to_gates"))?)?
            .reshape((batch, seq, 8, 1))?;
        let gated = context.broadcast_mul(&gates)?.reshape((batch * seq, 512))?;
        let x = (x + self.linear(&gated, &format!("{attn}.to_out.0"))?)?;
        let ff = format!("{key}.layers.0.1.net");
        let h = self.norm(&x, &format!("{ff}.0"))?;
        let h = self.linear(&h, &format!("{ff}.1"))?.gelu_erf()?;
        let x = (x + self.linear(&h, &format!("{ff}.4"))?)?;
        self.norm(&x, &format!("{key}.norm"))?
            .reshape((batch, seq, dim))
    }

    // Tile independent sequences, never the positions that attend to each other.
    fn transform(&self, x: Tensor, key: &str, positions: &(Tensor, Tensor)) -> Result<Tensor> {
        let (batch, seq, _) = x.dims3()?;
        let tile = (8_000_000 / (8 * seq * seq)).min(8192 / seq).max(1);
        let mut rows = Vec::new();
        for start in (0..batch).step_by(tile) {
            let slice = x.narrow(0, start, tile.min(batch - start))?;
            rows.push(self.block(&slice, key, &positions.0, &positions.1)?);
        }
        Tensor::cat(&rows, 0)?.transpose(0, 1)?.contiguous()
    }

    fn features(&self, data: &[Bin]) -> Result<Tensor> {
        let mut features = Vec::new();
        for (i, band) in dsp::bands().enumerate() {
            let key = format!("band_split.to_features.{i}");
            let mut values = Vec::with_capacity(data.len() / BINS * band.len() * 4);
            for row in data.as_chunks::<BINS>().0 {
                for v in row[band.clone()].iter().flatten() {
                    values.extend([v.re, v.im])
                }
            }
            let x = Tensor::from_vec(values, (data.len() / BINS, band.len() * 4), &self.device)?;
            let x = self.norm(&x, &format!("{key}.0"))?;
            features.push(self.linear(&x, &format!("{key}.1"))?);
        }
        Tensor::stack(&features, 0)
    }

    fn mask(&self, features: &Tensor, index: usize, width: usize) -> Result<Vec<f32>> {
        let key = format!("mask_estimators.0.to_freqs.{index}.0");
        let x = self
            .linear(&features.get(index)?, &format!("{key}.0"))?
            .tanh()?;
        let x = self.linear(&x, &format!("{key}.2"))?.tanh()?;
        let x = self.linear(&x, &format!("{key}.4"))?;
        let gated = (x.narrow(1, 0, width)? * sigmoid(&x.narrow(1, width, width)?.contiguous()?)?)?;
        gated.flatten_all()?.to_vec1()
    }

    pub fn vocals(&self, input: &[Frame]) -> Result<Vec<Frame>> {
        let spectrum = dsp::analyze(input);
        let mut x = self.features(&spectrum)?;
        let time = rotary(spectrum.len() / BINS, &self.device)?;
        let freq = rotary(60, &self.device)?;
        for layer in 0..6 {
            x = self.transform(x, &format!("layers.{layer}.0"), &time)?;
            x = self.transform(x, &format!("layers.{layer}.1"), &freq)?;
        }
        let mut out = vec![Bin::default(); spectrum.len()];
        let mut counts = [0_f32; BINS];
        for (i, band) in dsp::bands().enumerate() {
            let width = band.len() * 4;
            let mask = self.mask(&x, i, width)?;
            for count in &mut counts[band.clone()] {
                *count += 1.;
            }
            for (row, values) in out
                .as_chunks_mut::<BINS>()
                .0
                .iter_mut()
                .zip(mask.chunks_exact(width))
            {
                for (dest, pair) in row[band.clone()]
                    .iter_mut()
                    .flatten()
                    .zip(values.as_chunks::<2>().0)
                {
                    *dest += Complex32::new(pair[0], pair[1]);
                }
            }
        }
        for (i, (dest, src)) in out.iter_mut().zip(spectrum).enumerate() {
            for ch in 0..2 {
                dest[ch] = dest[ch] * src[ch] / counts[i % BINS];
            }
        }
        Ok(dsp::synthesize(&out, input.len()))
    }
}
