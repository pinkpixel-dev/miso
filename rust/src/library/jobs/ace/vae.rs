//! Non-causal Oobleck encoder and decoder. Tensor layout is [time, channels] throughout.
use super::weights::Weights;
use candle_core::{Result, Tensor};
use std::sync::atomic::{AtomicU8, Ordering};
pub const HOP: usize = 1920;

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
            let taps = self.kernel.dim(1)? / x.dim(1)?;
            let pad = (taps / 2) * dilation;
            let padded = x.pad_with_zeros(0, pad, pad)?;
            let mut tiles = Vec::new();
            for start in (0..n).step_by(4096) {
                let windows = (0..taps)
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
    fn downsample(&self, x: &Tensor, stride: usize) -> Result<Tensor> {
        // With a 2*stride kernel each consecutive pair of padded blocks
        // contributes one output. Split by phase to avoid a full im2col.
        let (n, c) = x.dims2()?;
        let count = n / stride;
        let padded = x
            .pad_with_zeros(0, stride / 2, stride / 2)?
            .reshape((count + 1, stride * c))?;
        let phase = |i: usize| {
            padded.narrow(0, i, count)?.matmul(
                &self
                    .kernel
                    .narrow(1, i * stride * c, stride * c)?
                    .contiguous()?
                    .t()?,
            )
        };
        let y = (phase(0)? + phase(1)?)?;
        y.broadcast_add(
            self.bias
                .as_ref()
                .ok_or_else(|| candle_core::Error::Msg("Missing encoder bias".into()))?,
        )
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
    resize: Pair,
    stride: usize,
    residuals: Vec<(Pair, Pair, usize)>,
}
impl Block {
    fn residual(&self, mut x: Tensor) -> Result<Tensor> {
        for (first, second, d) in &self.residuals {
            let h = first.apply(&x, *d)?;
            x = (x + second.apply(&h, 0)?)?;
        }
        Ok(x)
    }
    fn apply(&self, x: Tensor, encode: bool) -> Result<Tensor> {
        let Pair(snake, conv) = &self.resize;
        if encode {
            let h = self.residual(x)?;
            conv.downsample(&snake.apply(&h)?, self.stride)
        } else {
            self.residual(conv.upsample(&snake.apply(&x)?, self.stride)?)
        }
    }
}
struct Network {
    input: Conv,
    blocks: Vec<Block>,
    output: Pair,
    encode: bool,
}
impl Network {
    fn load(w: &Weights, encode: bool) -> Result<Self> {
        let (prefix, strides, resize) = if encode {
            ("encoder", [2, 4, 4, 6, 10], "conv1")
        } else {
            ("decoder", [10, 6, 4, 4, 2], "conv_t1")
        };
        let mut blocks = Vec::new();
        for (i, stride) in strides.into_iter().enumerate() {
            let key = format!("{prefix}.block.{i}");
            let resize = Pair::load(w, &key, 1, resize)?;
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
                resize,
                stride,
                residuals,
            });
        }
        Ok(Self {
            input: Conv::load(w, &format!("{prefix}.conv1"))?,
            blocks,
            output: Pair::load(w, prefix, 1, "conv2")?,
            encode,
        })
    }
    fn forward(&self, frames: &Tensor) -> Result<Tensor> {
        let mut h = self.input.apply(frames, 1)?;
        for block in &self.blocks {
            h = block.apply(h, self.encode)?;
        }
        self.output.apply(&h, 1)
    }
}

pub(super) const HALO: usize = 12;

fn windows(n: usize) -> impl Iterator<Item = (std::ops::Range<usize>, std::ops::Range<usize>)> {
    tiles(0..n, n)
}

fn tiles(
    run: std::ops::Range<usize>,
    n: usize,
) -> impl Iterator<Item = (std::ops::Range<usize>, std::ops::Range<usize>)> {
    // Each side needs the initial 3 frames, plus the receptive field of
    // the dilated convolutions and overlapping kernels at higher rates.
    let limit = run.end;
    run.step_by(64).map(move |start| {
        let end = (start + 64).min(limit);
        let left = start.saturating_sub(HALO);
        (
            left..(end + HALO).min(n),
            (start - left) * HOP..(end - left) * HOP,
        )
    })
}

pub fn encode(
    w: &Weights,
    pcm: &[f32],
    seed: u64,
    progress: &AtomicU8,
    skip: Option<std::ops::Range<usize>>,
) -> Result<Tensor> {
    let encoder = Network::load(w, true)?;
    let n = pcm.len().div_ceil(2 * HOP);
    let mut chunks = Vec::new();
    // Source latents under a full-strength mask are discarded. Preserve
    // posterior noise indices and the convolution halo on both sides.
    let gap = skip.unwrap_or(n..n);
    for (index, run) in [0..gap.start, gap.end..n].into_iter().enumerate() {
        if index == 1 && !gap.is_empty() {
            chunks.push(Tensor::zeros(
                (gap.len(), 128),
                candle_core::DType::F32,
                &w.device,
            )?);
        }
        for (range, crop) in tiles(run, n) {
            let mut tile =
                pcm[range.start * 2 * HOP..(range.end * 2 * HOP).min(pcm.len())].to_vec();
            tile.resize(range.len() * 2 * HOP, 0.);
            let x = Tensor::from_vec(tile, (range.len() * HOP, 2), &w.device)?;
            let stats = encoder.forward(&x)?;
            chunks.push(
                stats
                    .narrow(0, crop.start / HOP, crop.len() / HOP)?
                    .contiguous()?,
            );
            progress.store(4 + (12 * range.end / n) as u8, Ordering::Relaxed);
        }
    }
    let stats = Tensor::cat(&chunks, 0)?;
    let mean = stats.narrow(1, 0, 64)?;
    let scale = stats.narrow(1, 64, 64)?;
    // Stable softplus for the diagonal posterior. Use a separate seeded
    // stream so VAE sampling and diffusion do not share the same noise.
    let std = (scale.maximum(0.)? + scale.abs()?.neg()?.exp()?.affine(1., 1.)?.log()?)?
        .affine(1., 1e-4)?;
    let noise = Tensor::from_vec(super::dit::gaussian(seed ^ 0x564145, n), (n, 64), &w.device)?;
    mean + (noise * std)?
}

fn decode_tile(
    decoder: &Network,
    x: &Tensor,
    range: &std::ops::Range<usize>,
    crop: &std::ops::Range<usize>,
) -> Result<Vec<f32>> {
    let y = decoder.forward(&x.narrow(0, range.start, range.len())?)?;
    y.narrow(0, crop.start, crop.len())?
        .flatten_all()?
        .to_vec1::<f32>()
}

pub fn decode(w: &Weights, x: &Tensor, progress: &AtomicU8) -> Result<Vec<f32>> {
    let decoder = Network::load(w, false)?;
    let n = x.dim(0)?;
    let mut pcm = Vec::with_capacity(n * HOP * 2);
    for (range, crop) in windows(n) {
        pcm.extend(decode_tile(&decoder, x, &range, &crop)?);
        progress.store(
            85 + (14 * pcm.len() / (n * HOP * 2)) as u8,
            Ordering::Relaxed,
        );
    }
    Ok(pcm)
}

// Windows include the same halo as serial decoding. Let faster cards claim
// more tiles and restore chronological order after every worker has joined.
pub fn decode_on(
    w: &Weights,
    x: &Tensor,
    progress: &AtomicU8,
    devices: &[candle_core::Device],
) -> Result<Vec<f32>> {
    use std::sync::atomic::AtomicUsize;
    let n = x.dim(0)?;
    let tiles = windows(n).collect::<Vec<_>>();
    let workers = devices.len().min(tiles.len());
    if workers <= 1 {
        return decode(w, x, progress);
    }
    let next = AtomicUsize::new(workers);
    let finished = AtomicUsize::new(0);
    let mut ordered = vec![Vec::new(); tiles.len()];
    std::thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        let (next, finished, tiles) = (&next, &finished, &tiles);
        for (rank, dev) in devices.iter().take(workers).enumerate() {
            let local = w.on(dev);
            let latent = super::transfer(x, dev)?;
            handles.push(scope.spawn(move || -> Result<_> {
                let decoder = Network::load(&local, false)?;
                let mut completed = Vec::new();
                let mut index = rank;
                while let Some((range, crop)) = tiles.get(index) {
                    completed.push((index, decode_tile(&decoder, &latent, range, crop)?));
                    let done = finished.fetch_add(crop.len(), Ordering::Relaxed) + crop.len();
                    progress.fetch_max(85 + (14 * done / (n * HOP)) as u8, Ordering::Relaxed);
                    index = next.fetch_add(1, Ordering::Relaxed);
                }
                Ok(completed)
            }));
        }
        for handle in handles {
            for (i, pcm) in handle
                .join()
                .map_err(|_| candle_core::Error::Msg("ACE-Step decoder worker failed".into()))??
            {
                ordered[i] = pcm;
            }
        }
        Ok(())
    })?;
    Ok(ordered.concat())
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

    #[test]
    #[ignore = "requires the pinned ACE-Step package in MISO_ACE_DIR"]
    fn ace_checkpoint_encoder_matches_reference() {
        let dir = std::env::var_os("MISO_ACE_DIR").unwrap();
        let dev = super::super::local::device().unwrap();
        let w = Weights::open(
            std::path::Path::new(&dir),
            &super::super::PACKAGE.files[4],
            &dev,
        )
        .unwrap();
        let model = Network::load(&w, true).unwrap();
        let samples = (0..8 * HOP * 2)
            .map(|i| ((i * 17) % 47) as f32 / 23. - 1.)
            .collect::<Vec<_>>();
        let x = Tensor::from_vec(samples, (8 * HOP, 2), &dev).unwrap();
        let out = model.forward(&x).unwrap();
        assert_eq!(out.dims(), [8, 128]);
        let values = out.flatten_all().unwrap().to_vec1::<f32>().unwrap();
        // Separate channel-first NumPy implementation, before sampling.
        for (i, y) in [
            (0, -2.3831403),
            (1, 1.0311048),
            (63, 0.13328147),
            (64, -7.678977),
            (127, -8.413923),
            (304, -2.1298182),
            (505, -9.566056),
            (971, -8.644359),
            (1023, -9.527807),
        ] {
            assert!((values[i] - y).abs() < 0.001, "{i}: {} vs {y}", values[i]);
        }
    }
}
