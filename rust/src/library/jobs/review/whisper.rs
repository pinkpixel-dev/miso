//! Greedy Whisper base.en inference with per-window decoder key/value
//! caches. The recognizer never sees the supplied lyrics or caption.
use super::audio;
use candle_core::{Device, Result, Tensor};
use candle_nn::ops::{layer_norm, softmax_last_dim};
use std::collections::HashMap;

pub(super) struct Reader {
    weights: HashMap<String, Tensor>,
    tokenizer: tokenizers::Tokenizer,
    suppress: Vec<usize>,
}
type Kv = (Tensor, Tensor);

impl Reader {
    pub fn load(weights: &[u8], tokens: &[u8], config: &[u8]) -> Result<Self> {
        let tokenizer =
            tokenizers::Tokenizer::from_bytes(tokens).map_err(candle_core::Error::wrap)?;
        let weights = candle_core::safetensors::load_buffer(weights, &Device::Cpu)?;
        let config: serde_json::Value =
            serde_json::from_slice(config).map_err(candle_core::Error::wrap)?;
        let suppress = serde_json::from_value(config["suppress_tokens"].clone())
            .map_err(candle_core::Error::wrap)?;
        Ok(Self {
            weights,
            tokenizer,
            suppress,
        })
    }
    fn get(&self, key: &str) -> Result<&Tensor> {
        self.weights
            .get(&format!("model.{key}"))
            .ok_or_else(|| candle_core::Error::Msg(format!("Missing Whisper tensor {key}")))
    }
    fn norm(&self, x: &Tensor, name: &str) -> Result<Tensor> {
        layer_norm(
            x,
            self.get(&format!("{name}.weight"))?,
            self.get(&format!("{name}.bias"))?,
            1e-5,
        )
    }
    fn linear(&self, x: &Tensor, name: &str) -> Result<Tensor> {
        let y = x.matmul(&self.get(&format!("{name}.weight"))?.t()?)?;
        if name.ends_with(".k_proj") {
            return Ok(y);
        }
        y.broadcast_add(self.get(&format!("{name}.bias"))?)
    }
    fn heads(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        self.linear(x, key)?
            .reshape((x.dim(0)?, 8, 64))?
            .transpose(0, 1)?
            .contiguous()
    }
    fn kv(&self, x: &Tensor, key: &str) -> Result<Kv> {
        Ok((
            self.heads(x, &format!("{key}.k_proj"))?,
            self.heads(x, &format!("{key}.v_proj"))?,
        ))
    }
    fn attend(&self, x: &Tensor, key: &str, (k, v): &Kv) -> Result<Tensor> {
        let q = self.heads(x, &format!("{key}.q_proj"))?;
        let mut parts = Vec::new();
        for i in (0..x.dim(0)?).step_by(128) {
            let q = q.narrow(1, i, 128.min(x.dim(0)? - i))?.contiguous()?;
            let a = softmax_last_dim(&q.matmul(&k.t()?)?.affine(0.125, 0.)?)?;
            parts.push(a.matmul(v)?.transpose(0, 1)?.flatten_from(1)?);
        }
        self.linear(&Tensor::cat(&parts, 0)?, &format!("{key}.out_proj"))
    }
    fn feed_forward(&self, x: Tensor, key: &str) -> Result<Tensor> {
        let h = self.norm(&x, &format!("{key}.final_layer_norm"))?;
        let h = self.linear(&h, &format!("{key}.fc1"))?.gelu_erf()?;
        x + self.linear(&h, &format!("{key}.fc2"))?
    }
    fn encode(&self, samples: &[f32]) -> Result<Tensor> {
        let mut x = Tensor::from_vec(audio::mel(samples), (1, 80, 3000), &Device::Cpu)?;
        for i in 1..=2 {
            let key = format!("encoder.conv{i}");
            x = x
                .conv1d(self.get(&format!("{key}.weight"))?, 1, i, 1, 1)?
                .broadcast_add(&self.get(&format!("{key}.bias"))?.unsqueeze(1)?)?
                .gelu_erf()?;
        }
        let mut x =
            (x.squeeze(0)?.t()?.contiguous()? + self.get("encoder.embed_positions.weight")?)?;
        for i in 0..6 {
            let layer = format!("encoder.layers.{i}");
            let att = format!("{layer}.self_attn");
            let h = self.norm(&x, &format!("{att}_layer_norm"))?;
            x = (x + self.attend(&h, &att, &self.kv(&h, &att)?)?)?;
            x = self.feed_forward(x, &layer)?;
        }
        self.norm(&x, "encoder.layer_norm")
    }

    fn segment(&self, samples: &[f32]) -> Result<String> {
        const END: usize = 50256;
        let encoded = self.encode(samples)?;
        let mut cross = Vec::new();
        for i in 0..6 {
            cross.push(self.kv(&encoded, &format!("decoder.layers.{i}.encoder_attn"))?);
        }
        let mut cache: Vec<Option<Kv>> = vec![None; 6];
        let embeddings = self.get("decoder.embed_tokens.weight")?;
        let positions = self.get("decoder.embed_positions.weight")?;
        let mut ids = vec![50257u32, 50362];
        for step in 0..223 {
            let mut x =
                (embeddings.narrow(0, ids[step] as usize, 1)? + positions.narrow(0, step, 1)?)?;
            for (i, slot) in cache.iter_mut().enumerate() {
                let layer = format!("decoder.layers.{i}");
                let att = format!("{layer}.self_attn");
                let h = self.norm(&x, &format!("{att}_layer_norm"))?;
                let (k, v) = self.kv(&h, &att)?;
                let pair = match slot.take() {
                    Some((a, b)) => (Tensor::cat(&[a, k], 1)?, Tensor::cat(&[b, v], 1)?),
                    None => (k, v),
                };
                x = (x + self.attend(&h, &att, &pair)?)?;
                *slot = Some(pair);
                let att = format!("{layer}.encoder_attn");
                let h = self.norm(&x, &format!("{att}_layer_norm"))?;
                x = (x + self.attend(&h, &att, &cross[i])?)?;
                x = self.feed_forward(x, &layer)?;
            }
            let h = self.norm(&x, "decoder.layer_norm")?;
            let mut scores = h.matmul(&embeddings.t()?)?.squeeze(0)?.to_vec1::<f32>()?;
            if step == 0 {
                let peak = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let denom = scores.iter().map(|v| (*v - peak).exp()).sum::<f32>();
                if (scores[50361] - peak).exp() / denom > 0.8 {
                    return Ok(String::new());
                }
                continue;
            }
            if step == 1 {
                scores[220] = f32::NEG_INFINITY;
            }
            for &id in &self.suppress {
                scores[id] = f32::NEG_INFINITY;
            }
            let next = scores[..=END]
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap()
                .0;
            if next == END {
                break;
            }
            ids.push(next as u32);
        }
        self.tokenizer
            .decode(&ids[2..], true)
            .map_err(candle_core::Error::wrap)
    }
    pub fn transcribe(&self, pcm: &[f32]) -> Result<String> {
        let mut transcript = Vec::new();
        for samples in audio::windows(&audio::mono(pcm)) {
            if samples.iter().any(|x| x.abs() > 0.0001) {
                transcript.push(self.segment(samples)?);
            }
        }
        Ok(transcript.join(" "))
    }
}
