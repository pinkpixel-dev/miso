//! Reduce an isolated extra vocal in stereo using the side signal as a
//! reference. Keep original phase, bass, highs and left-right difference.
use rustfft::{num_complex::Complex32, FftPlanner};
use std::ops::Range;

const N: usize = 2048;
const STEP: usize = N / 4;
const RATE: usize = 48000;

pub(super) fn suppress(pcm: &[f32], span: Range<usize>) -> Option<Vec<f32>> {
    let x = pcm.get(2 * span.start..2 * span.end)?.as_chunks::<2>().0;
    let n = x.len();
    let (mid, side) = x.iter().fold((0., 0.), |(m, s), [l, r]| {
        (m + (l + r).powi(2), s + (l - r).powi(2))
    });
    // A mono recording has no usable side reference.
    if n < N || mid < 1e-5 || side < mid * 0.0025 {
        return None;
    }
    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft_forward(N);
    let inverse = planner.plan_fft_inverse(N);
    let window: Vec<_> = (0..N)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos())
        .collect();
    let mut m = vec![Complex32::default(); N];
    let mut s = m.clone();
    let mut delta = vec![0.; n];
    for base in (0..n + N / 2).step_by(STEP) {
        for i in 0..N {
            let [l, r] = x
                .get((base + i).wrapping_sub(N / 2))
                .copied()
                .unwrap_or_default();
            m[i] = Complex32::new(0.5 * (l + r) * window[i], 0.);
            s[i] = Complex32::new(0.5 * (l - r) * window[i], 0.);
        }
        fft.process(&mut m);
        fft.process(&mut s);
        for (i, v) in m.iter_mut().enumerate() {
            let hz = i.min(N - i) * RATE / N;
            let gain = if (145..=8200).contains(&hz) {
                (1.4 * s[i].norm() / (v.norm() + 1e-8)).clamp(0.14, 1.)
            } else {
                1.
            };
            *v *= gain - 1.;
        }
        inverse.process(&mut m);
        for i in 0..N {
            if let Some(d) = delta.get_mut((base + i).wrapping_sub(N / 2)) {
                // Four overlapping squared Hann windows sum to 1.5.
                *d += m[i].re * window[i] / (1.5 * N as f32);
            }
        }
    }
    let mut out = pcm.to_vec();
    for (i, d) in delta.into_iter().enumerate() {
        let edge = i.min(n - 1 - i);
        let mix = (edge as f32 / (0.08 * RATE as f32)).min(1.);
        let idx = (span.start + i) * 2;
        let [l, r] = x[i];
        let low = -1. - l.min(r);
        let high = 1. - l.max(r);
        if low > high {
            return None;
        }
        let change = (d * mix).clamp(low, high);
        out[idx] += change;
        out[idx + 1] += change;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_center_only_inside_edit_and_skip_mono() {
        let stereo: Vec<_> = (0..2 * RATE)
            .flat_map(|i| {
                let phase = std::f32::consts::TAU * i as f32 / RATE as f32;
                let mid = 0.6 * (480. * phase).sin();
                let side = 0.1 * (900. * phase).sin();
                [mid + side, mid - side]
            })
            .collect();
        let span = RATE / 2..3 * RATE / 2;
        let out = suppress(&stereo, span.clone()).unwrap();
        assert_eq!(stereo[..RATE], out[..RATE]);
        assert_eq!(stereo[3 * RATE..], out[3 * RATE..]);
        let mut energy = 0.;
        for i in span {
            let k = i * 2;
            assert!(((out[k] - out[k + 1]) - (stereo[k] - stereo[k + 1])).abs() < 1e-6);
            energy += (out[k] + out[k + 1]).powi(2);
        }
        assert!(energy < 0.12 * RATE as f32);
        assert!(suppress(&vec![0.2; 2 * RATE], 0..RATE).is_none());
    }
}
