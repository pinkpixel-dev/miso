//! Read only the active tensors from a verified checkpoint. In particular,
//! never expand the entire 4.79 GB BF16 diffusion file into host memory.
use super::local::FileSpec;
use candle_core::{Device, Result, Tensor};
use std::{
    cell::RefCell,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub struct Weights {
    file: RefCell<File>,
    base: u64,
    header: serde_json::Value,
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
            file: RefCell::new(f),
            base: 8 + length,
            header,
            device: device.clone(),
        })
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

    fn expand(&self, raw: &[u8], shape: Vec<usize>) -> Result<Tensor> {
        let data: Vec<f32> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| f32::from_bits((u16::from_le_bytes(b) as u32) << 16))
            .collect();
        Tensor::from_vec(data, shape, &self.device)
    }
    pub fn get(&self, key: &str) -> Result<Tensor> {
        let (offset, shape) = self.location(key)?;
        let mut f = self.file.borrow_mut();
        f.seek(SeekFrom::Start(offset))?;
        let mut raw = vec![0u8; shape.iter().product::<usize>() * 2];
        f.read_exact(&mut raw)?;
        self.expand(&raw, shape)
    }

    // Gather only the requested rows. Expanding the complete vocabulary
    // would require a 621 MB temporary tensor even for a one-line prompt.
    pub fn embeddings(&self, ids: &[u32]) -> Result<Tensor> {
        let (offset, shape) = self.location("embed_tokens.weight")?;
        let &[rows, width] = shape.as_slice() else {
            candle_core::bail!("Invalid token embedding")
        };
        let mut f = self.file.borrow_mut();
        let mut raw = vec![0u8; ids.len() * width * 2];
        for (&id, row) in ids.iter().zip(raw.chunks_exact_mut(width * 2)) {
            if id as usize >= rows {
                candle_core::bail!("Unknown token {id}")
            }
            f.seek(SeekFrom::Start(offset + u64::from(id) * row.len() as u64))?;
            f.read_exact(row)?;
        }
        self.expand(&raw, vec![ids.len(), width])
    }

    pub fn linear(&self, x: &Tensor, key: &str) -> Result<Tensor> {
        let y = x.matmul(&self.get(&format!("{key}.weight"))?.t()?)?;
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
