//! Centered, unnormalized STFT with periodic Hann windows and reflected edges.
use rustfft::{num_complex::Complex32, FftPlanner};
use std::ops::Range;

pub const RATE: u32 = 44100;
const FFT: usize = 2048;
const HOP: usize = 441;
pub const BINS: usize = FFT / 2 + 1;
pub type Frame = [f32; 2];
pub type Bin = [Complex32; 2];

// Slaney mel filter support. The first and last bands include DC and Nyquist.
pub fn bands() -> impl Iterator<Item = Range<usize>> {
    let edge = |i: usize| {
        let m = (15. + 22.05_f64.ln() * 27. / 6.4_f64.ln()) * i as f64 / 61.;
        let hz = if m <= 15. {
            m * 200. / 3.
        } else {
            1000. * 6.4_f64.powf((m - 15.) / 27.)
        };
        (hz * FFT as f64 / RATE as f64).ceil() as usize
    };
    (0..60).map(move |i| edge(i)..if i == 59 { BINS } else { edge(i + 2) })
}

fn reflect(index: isize, len: usize) -> usize {
    if len == 1 {
        return 0;
    }
    let period = 2 * (len - 1);
    let offset = index.rem_euclid(period as isize) as usize;
    offset.min(period - offset)
}

fn window() -> Vec<f32> {
    (0..FFT)
        .map(|i| (std::f32::consts::PI * i as f32 / FFT as f32).sin().powi(2))
        .collect()
}

pub fn analyze(input: &[Frame]) -> Vec<Bin> {
    let fft = FftPlanner::new().plan_fft_forward(FFT);
    let w = window();
    let mut data = vec![Bin::default(); (input.len() / HOP + 1) * BINS];
    let mut buf = vec![Complex32::default(); FFT];
    for (t, row) in data.as_chunks_mut::<BINS>().0.iter_mut().enumerate() {
        for ch in 0..2 {
            for (i, v) in buf.iter_mut().enumerate() {
                let j = reflect((t * HOP + i) as isize - (FFT / 2) as isize, input.len());
                *v = Complex32::from(input[j][ch] * w[i]);
            }
            fft.process(&mut buf);
            for (bin, v) in row.iter_mut().zip(&buf) {
                bin[ch] = *v
            }
        }
    }
    data
}

pub fn synthesize(data: &[Bin], len: usize) -> Vec<Frame> {
    let fft = FftPlanner::new().plan_fft_inverse(FFT);
    let w = window();
    let mut out = vec![[0.; 2]; len];
    let mut norm = vec![0.; len];
    let mut buf = vec![Complex32::default(); FFT];
    for (t, row) in data.as_chunks::<BINS>().0.iter().enumerate() {
        for ch in 0..2 {
            for (v, bin) in buf.iter_mut().zip(row) {
                *v = bin[ch]
            }
            for i in BINS..FFT {
                buf[i] = buf[FFT - i].conj()
            }
            fft.process(&mut buf);
            for (i, v) in buf.iter().enumerate() {
                let j = (t * HOP + i).wrapping_sub(FFT / 2);
                if j < len {
                    out[j][ch] += v.re * w[i];
                    if ch == 0 {
                        norm[j] += w[i] * w[i]
                    }
                }
            }
        }
    }
    for (frame, n) in out.iter_mut().zip(norm) {
        for value in frame {
            *value /= n * FFT as f32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn centered_transform_preserves_edges_and_channels() {
        for n in [1, 2, 440, 441, 2048, 8821] {
            let x: Vec<_> = (0..n)
                .map(|i| [(i as f32 * 0.1).sin(), (i as f32 * 0.23).cos()])
                .collect();
            let y = synthesize(&analyze(&x), n);
            for (a, b) in x.iter().flatten().zip(y.iter().flatten()) {
                assert!((a - b).abs() < 1e-5)
            }
        }
    }
    #[test]
    fn bands_cover_all_bins() {
        let mut counts = [0; BINS];
        for band in bands() {
            for i in band {
                counts[i] += 1
            }
        }
        assert_eq!(bands().count(), 60);
        assert_eq!(bands().next(), Some(0..7));
        assert_eq!(bands().last(), Some(895..1025));
        assert!(counts.iter().all(|&v| v == 1 || v == 2));
    }
}
