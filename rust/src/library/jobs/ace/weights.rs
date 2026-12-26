//! Read only the active tensors from a verified checkpoint. In particular,
//! never expand the entire 4.79 GB BF16 diffusion file into host memory.
use super::local::FileSpec;
use candle_core::{Device, Result, Tensor};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex},
};

// Scoped to one render and one device. Keep the first tensors that fit
// rather than evicting them on each sequential pass through the network.
#[derive(Default)]
struct Cache {
    remaining: usize,
    tensors: HashMap<String, Tensor>,
}
impl Cache {
    fn insert(&mut self, key: &str, x: &Tensor) {
        let bytes = x.elem_count() * x.dtype().size_in_bytes();
        if bytes <= self.remaining {
            self.remaining -= bytes;
            self.tensors.insert(key.to_owned(), x.clone());
        }
    }
}
pub struct Weights {
    cache: RefCell<Cache>,
    file: Arc<Mutex<File>>,
    base: u64,
    header: Arc<serde_json::Value>,
    bf16: bool,
    pub device: Device,
}

impl Weights {
    pub fn open(dir: &Path, spec: &FileSpec, device: &Device) -> Result<Self> {
        let mut f = File::open(dir.join(spec.name))?;
        if f.metadata()?.len() != spec.size {
            candle_core::bail!("Incomplete ACE-Step checkpoint")
        }
        use sha2::Digest;
        let mut digest = sha2::Sha256::new();
        std::io::copy(&mut f, &mut digest)?;
        if format!("{:x}", digest.finalize()) != spec.sha {
            candle_core::bail!("ACE-Step checksum mismatch. Reinstall the model.")
        }
        f.rewind()?;
        let mut len = [0; 8];
        f.read_exact(&mut len)?;
        let length = u64::from_le_bytes(len);
        if length > 4 << 20 {
            candle_core::bail!("Invalid safetensors header")
        }
        let mut raw = vec![0; length as usize];
        f.read_exact(&mut raw)?;
        let header = serde_json::from_slice(&raw).map_err(candle_core::Error::wrap)?;
        Ok(Self {
            file: Arc::new(Mutex::new(f)),
            cache: RefCell::default(),
            base: 8 + length,
            header: Arc::new(header),
            bf16: false,
            device: device.clone(),
        })
    }
    // Share the verified file handle. A seek and its reads form a single
    // transaction even when VAE workers are loading weights concurrently.
    pub fn on(&self, device: &Device) -> Self {
        Self {
            file: self.file.clone(),
            base: self.base,
            header: self.header.clone(),
            cache: RefCell::default(),
            device: device.clone(),
            bf16: self.bf16,
        }
    }
    fn location(&self, key: &str) -> Result<(u64, Vec<usize>)> {
        let info = &self.header[key];
        if info["dtype"] != "BF16" {
            candle_core::bail!("Missing BF16 tensor {key}")
        }
        let shape: Vec<usize> =
            serde_json::from_value(info["shape"].clone()).map_err(candle_core::Error::wrap)?;
        let offset = info["data_offsets"][0]
            .as_u64()
            .ok_or_else(|| candle_core::Error::Msg("Missing offset".into()))?;
        Ok((self.base + offset, shape))
    }

    fn supports_bf16(&self) -> bool {
        self.device.is_cuda()
            && cfg!(target_endian = "little")
            && option_env!("CUDA_COMPUTE_CAP")
                .and_then(|sm| sm.parse::<u32>().ok())
                .is_some_and(|sm| sm >= 80)
    }

    pub fn configure_precision(&mut self) -> Result<()> {
        match std::env::var("MISO_ACE_PRECISION").as_deref() {
            Err(_) | Ok("f32") => (),
            Ok("bf16") if self.supports_bf16() => self.bf16 = true,
            Ok("bf16") => candle_core::bail!(
                "MISO_ACE_PRECISION=bf16 requires CUDA and a build with CUDA_COMPUTE_CAP >= 80"
            ),
            _ => candle_core::bail!("MISO_ACE_PRECISION must be f32 or bf16"),
        }
        Ok(())
    }

    fn expand(&self, raw: &[u8], shape: Vec<usize>, mixed: bool) -> Result<Tensor> {
        if self.supports_bf16() {
            use candle_core::DType;
            let native = Tensor::from_raw_buffer(raw, DType::BF16, &shape, &self.device)?;
            return if mixed {
                Ok(native)
            } else {
                native.to_dtype(DType::F32)
            };
        }
        let data: Vec<f32> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| f32::from_bits((u16::from_le_bytes(b) as u32) << 16))
            .collect();
        Tensor::from_vec(data, shape, &self.device)
    }
    pub fn cache_decoder(&mut self, bytes: usize) {
        self.cache.get_mut().remaining = bytes;
    }
    pub fn get(&self, key: &str) -> Result<Tensor> {
        if let Some(x) = self.cache.borrow().tensors.get(key) {
            return Ok(x.clone());
        }
        let (offset, shape) = self.location(key)?;
        let mut f = self
            .file
            .lock()
            .map_err(|_| candle_core::Error::Msg("ACE-Step checkpoint reader failed".into()))?;
        f.seek(SeekFrom::Start(offset))?;
        let mut raw = vec![0u8; shape.iter().product::<usize>() * 2];
        f.read_exact(&mut raw)?;
        drop(f);
        // Only DiT attention and MLP projection matrices use BF16 GEMMs.
        // Keep norms, modulation, attention scores and residuals in F32.
        let mixed = self.bf16
            && key.starts_with("decoder.layers.")
            && key.ends_with("_proj.weight")
            && shape.len() == 2;
        let x = self.expand(&raw, shape, mixed)?;
        if key.starts_with("decoder.")
            && !key.contains(".cross_attn.k_")
            && !key.contains(".cross_attn.v_")
        {
            self.cache.borrow_mut().insert(key, &x);
        }
        Ok(x)
    }

    // Gather only the requested rows. Expanding the complete vocabulary
    // would require a 621 MB temporary tensor even for a one-line prompt.
    pub fn embeddings(&self, ids: &[u32]) -> Result<Tensor> {
        let (offset, shape) = self.location("embed_tokens.weight")?;
        let &[rows, width] = shape.as_slice() else {
            candle_core::bail!("Invalid token embedding")
        };
        let mut f = self
            .file
            .lock()
            .map_err(|_| candle_core::Error::Msg("ACE-Step checkpoint reader failed".into()))?;
        let mut raw = vec![0u8; ids.len() * width * 2];
        for (&id, row) in ids.iter().zip(raw.chunks_exact_mut(width * 2)) {
            if id as usize >= rows {
                candle_core::bail!("Unknown token {id}")
            }
            f.seek(SeekFrom::Start(offset + u64::from(id) * row.len() as u64))?;
            f.read_exact(row)?;
        }
        self.expand(&raw, vec![ids.len(), width], false)
    }

    pub fn linear(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        let matrix = self.get(&format!("{key}.weight"))?;
        let y = x
            .to_dtype(matrix.dtype())?
            .matmul(&matrix.t()?)?
            .to_dtype(x.dtype())?;
        let bias = format!("{key}.bias");
        if self.header.get(&bias).is_some() {
            y.broadcast_add(&self.get(&bias)?)
        } else {
            Ok(y)
        }
    }
    pub fn norm(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        candle_nn::ops::rms_norm(x, &self.get(&format!("{key}.weight"))?, 1e-6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_has_a_hard_limit_and_never_evicts_a_resident_layer() {
        let mut cache = Cache::default();
        let tensor = Tensor::new(&[1f32, 2.], &Device::Cpu).unwrap();
        cache.insert("disabled", &tensor);
        assert!(cache.tensors.is_empty());
        cache.remaining = 12;
        cache.insert("first", &tensor);
        cache.insert("second", &tensor);
        assert_eq!(cache.remaining, 4);
        assert_eq!(cache.tensors.len(), 1);
        assert_eq!(cache.tensors["first"].id(), tensor.id());
    }
}
