//! Non-causal Oobleck decoder. Tensor layout is [time, channels] throughout.
use super::weights::Weights;
use candle_core::{Result, Tensor};
use std::sync::atomic::{AtomicU8, Ordering};
const HOP: usize = 1920;

struct Conv {
    kernel: Tensor,
    bias: Option<Tensor>,
}
impl Conv {
    fn load(w: &Weights, key: &str) -> Result<Self> {
        let v = w.get(&format!("{key}.weight_v"))?;
        let gain = w.get(&format!("{key}.weight_g"))?;
        let norm = v.sqr()?.sum_keepdim((1, 2))?.sqrt()?;
        let kernel = v
            .broadcast_mul(&(gain / norm)?)?
            .transpose(1, 2)?
            .contiguous()?
            .flatten_from(1)?;
        let bias = if key == "decoder.conv2" {
            None
        } else {
            Some(w.get(&format!("{key}.bias"))?)
        };
        Ok(Self { kernel, bias })
    }
    fn apply(&self, x: &Tensor, dilation: usize) -> Result<Tensor> {
        let n = x.dim(0)?;
        let k = self.kernel.t()?;
        let y = if dilation == 0 {
            x.matmul(&k)?
        } else {
            let padded = x.pad_with_zeros(0, 3 * dilation, 3 * dilation)?;
            let mut tiles = Vec::new();
            for start in (0..n).step_by(4096) {
                let windows = (0..7)
                    .map(|j| padded.narrow(0, start + j * dilation, (n - start).min(4096)))
                    .collect::<Result<Vec<_>>>()?;
                tiles.push(Tensor::cat(&windows, 1)?.matmul(&k)?);
            }
            Tensor::cat(&tiles, 0)?
        };
        match &self.bias {
            Some(b) => y.broadcast_add(b),
            None => Ok(y),
        }
    }
    fn upsample(&self, x: &Tensor, stride: usize) -> Result<Tensor> {
        // Transposed kernel width = 2 * stride. Overlap-add its two halves
        // before cropping half a stride at each end.
        let n = x.dim(0)?;
        let bias = self
            .bias
            .as_ref()
            .ok_or_else(|| candle_core::Error::Msg("Missing upsampler bias".into()))?;
        let c = bias.dim(0)?;
        let y = x.matmul(&self.kernel)?.reshape((n, 2, stride * c))?;
        let half = |i| y.narrow(1, i, 1)?.contiguous()?.reshape((n * stride, c));
        let sum =
            (half(0)?.pad_with_zeros(0, 0, stride)? + half(1)?.pad_with_zeros(0, stride, 0)?)?;
        sum.narrow(0, stride / 2, n * stride)?.broadcast_add(bias)
    }
}
struct Snake(Tensor, Tensor);
impl Snake {
    fn load(w: &Weights, key: &str) -> Result<Self> {
        let param = |s: &str| w.get(&format!("{key}.{s}"))?.flatten_all()?.exp();
        Ok(Self(param("alpha")?, param("beta")?.affine(1., 1e-9)?))
    }
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        x + x
            .broadcast_mul(&self.0)?
            .sin()?
            .sqr()?
            .broadcast_div(&self.1)?
    }
}

struct Pair(Snake, Conv);
impl Pair {
    fn load(w: &Weights, key: &str, num: usize, conv: &str) -> Result<Self> {
        Ok(Self(
            Snake::load(w, &format!("{key}.snake{num}"))?,
            Conv::load(w, &format!("{key}.{conv}"))?,
        ))
    }
    fn apply(&self, x: &Tensor, d: usize) -> Result<Tensor> {
        self.1.apply(&self.0.apply(x)?, d)
    }
}
struct Block {
    up: Pair,
    stride: usize,
    residuals: Vec<(Pair, Pair, usize)>,
}
impl Block {
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        let mut x = self.up.1.upsample(&self.up.0.apply(x)?, self.stride)?;
        for (first, second, d) in &self.residuals {
            let h = first.apply(&x, *d)?;
            x = (x + second.apply(&h, 0)?)?;
        }
        Ok(x)
    }
}
struct Decoder {
    input: Conv,
    blocks: Vec<Block>,
    output: Pair,
}
impl Decoder {
    fn load(w: &Weights) -> Result<Self> {
        let mut blocks = Vec::new();
        for (i, stride) in [10, 6, 4, 4, 2].into_iter().enumerate() {
            let key = format!("decoder.block.{i}");
            let up = Pair::load(w, &key, 1, "conv_t1")?;
            let mut residuals = Vec::new();
            for (j, d) in [1, 3, 9].into_iter().enumerate() {
                let unit = format!("{key}.res_unit{}", j + 1);
                residuals.push((
                    Pair::load(w, &unit, 1, "conv1")?,
                    Pair::load(w, &unit, 2, "conv2")?,
                    d,
                ));
            }
            blocks.push(Block {
                up,
                stride,
                residuals,
            });
        }
        Ok(Self {
            input: Conv::load(w, "decoder.conv1")?,
            blocks,
            output: Pair::load(w, "decoder", 1, "conv2")?,
        })
    }
    fn forward(&self, frames: &Tensor) -> Result<Tensor> {
        let mut h = self.input.apply(frames, 1)?;
        for block in &self.blocks {
            h = block.apply(&h)?;
        }
        self.output.apply(&h, 1)
    }
}

fn windows(n: usize) -> impl Iterator<Item = (std::ops::Range<usize>, std::ops::Range<usize>)> {
    // Each side needs the initial 3 frames, plus the receptive field of
    // the dilated convolutions and overlapping kernels at higher rates.
    (0..n).step_by(64).map(move |start| {
        let end = (start + 64).min(n);
        let left = start.saturating_sub(12);
        (
            left..(end + 12).min(n),
            (start - left) * HOP..(end - left) * HOP,
        )
    })
}

pub fn decode(w: &Weights, x: &Tensor, progress: &AtomicU8) -> Result<Vec<f32>> {
    let decoder = Decoder::load(w)?;
    let n = x.dim(0)?;
    let mut pcm = Vec::with_capacity(n * HOP * 2);
    for (range, crop) in windows(n) {
        let y = decoder.forward(&x.narrow(0, range.start, range.len())?)?;
        pcm.extend(
            y.narrow(0, crop.start, crop.len())?
                .flatten_all()?
                .to_vec1::<f32>()?,
        );
        progress.store(
            85 + (14 * pcm.len() / (n * HOP * 2)) as u8,
            Ordering::Relaxed,
        );
    }
    Ok(pcm)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chunks_cover_every_sample_exactly_once() {
        for seconds in [5, 30, 180, 299, 300] {
            let mut next = 0;
            for (range, crop) in windows(seconds * 25) {
                assert_eq!(range.start * HOP + crop.start, next);
                assert!(range.len() <= 88 && crop.end <= range.len() * HOP);
                next += crop.len();
            }
            assert_eq!(next, seconds * 48000);
        }
    }
    #[test]
    fn overlap_add_matches_two_impulses() {
        let d = &candle_core::Device::Cpu;
        let conv = Conv {
            kernel: Tensor::new(&[[1f32, 2., 3., 4.]], d).unwrap(),
            bias: Some(Tensor::new(&[0.5f32], d).unwrap()),
        };
        let x = Tensor::new(&[[1f32], [10.]], d).unwrap();
        assert_eq!(
            conv.upsample(&x, 2)
                .unwrap()
                .flatten_all()
                .unwrap()
                .to_vec1::<f32>()
                .unwrap(),
            [2.5, 13.5, 24.5, 30.5]
        );
    }
}
