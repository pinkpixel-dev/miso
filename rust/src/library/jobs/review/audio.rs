//! Whisper log-mel input from stereo ACE-Step audio. All inference stays local.
use rustfft::{num_complex::Complex32, FftPlanner};
pub(super) const WINDOW: usize = 480_000;

// Low-pass before decimating. Reflect at the track boundaries.
pub(super) fn mono(pcm: &[f32]) -> Vec<f32> {
    let taps: Vec<_> = (-24..=24)
        .map(|i| {
            let x = i as f32 * std::f32::consts::PI;
            let sinc = if i == 0 { 0.31 } else { (x * 0.31).sin() / x };
            sinc * (0.5 + 0.5 * (x / 24.).cos())
        })
        .collect();
    let norm: f32 = taps.iter().sum();
    let mid = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[l, r]| (l + r) * 0.5)
        .collect::<Vec<_>>();
    let n = mid.len();
    let mut padded = Vec::with_capacity(n + 48);
    padded.extend(mid[1..=24].iter().rev().copied());
    padded.extend_from_slice(&mid);
    padded.extend(mid[n - 25..n - 1].iter().rev().copied());
    padded
        .windows(49)
        .step_by(3)
        .map(|x| x.iter().zip(&taps).map(|(a, b)| a * b).sum::<f32>() / norm)
        .collect()
}

// Keep the original 3:1 sampling phase and the FIR halo at each edge.
pub(super) fn mono_window(pcm: &[f32], range: std::ops::Range<usize>) -> Vec<f32> {
    let start = range.start.saturating_sub(8);
    let end = ((range.end + 8) * 3).min(pcm.len() / 2);
    let window = mono(&pcm[start * 6..end * 2]);
    window[range.start - start..range.end - start].to_vec()
}

fn filters() -> Vec<Vec<(usize, f32)>> {
    // Slaney scale, unit area triangles from DC to 8 kHz.
    let step = 6.4_f64.ln() / 27.;
    let top = 15. + 8_f64.ln() / step;
    let freqs = (0..82)
        .map(|i| {
            let m = top * (i as f64) / 81.;
            if m <= 15. {
                m * 1000. / 15.
            } else {
                1000. * ((m - 15.) * step).exp()
            }
        })
        .collect::<Vec<_>>();
    freqs
        .windows(3)
        .map(|f| {
            (0..201)
                .filter_map(|k| {
                    let hz = k as f64 * 40.;
                    let w = ((hz - f[0]) / (f[1] - f[0])).min((f[2] - hz) / (f[2] - f[1]));
                    (w > 0.).then_some((k, (2. * w / (f[2] - f[0])) as f32))
                })
                .collect()
        })
        .collect()
}

pub(super) fn mel(samples: &[f32]) -> Vec<f32> {
    let mut signal = vec![0.; WINDOW];
    signal[..samples.len()].copy_from_slice(samples);
    let fft = FftPlanner::<f32>::new().plan_fft_forward(400);
    let hann: Vec<_> = (0..400)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 400.).cos())
        .collect();
    let mut spectrum = [Complex32::default(); 400];
    let banks = filters();
    let mut out = vec![0.; 80 * 3000];
    let mut peak = -10f32;
    for frame in 0..3000 {
        for (i, v) in spectrum.iter_mut().enumerate() {
            let k = (frame * 160 + i).abs_diff(200);
            let j = if k >= WINDOW { 2 * WINDOW - 2 - k } else { k };
            *v = Complex32::new(signal[j] * hann[i], 0.);
        }
        fft.process(&mut spectrum);
        for (band, bank) in banks.iter().enumerate() {
            let p = bank
                .iter()
                .map(|(i, w)| spectrum[*i].norm_sqr() * w)
                .sum::<f32>()
                .max(1e-10)
                .log10();
            peak = peak.max(p);
            out[band * 3000 + frame] = p;
        }
    }
    for v in &mut out {
        *v = (v.max(peak - 8.) + 4.) / 4.;
    }
    out
}

// An accepted splice can put a syllable at what used to be a quiet
// window boundary. Search at most a second either side, within the edit.
// Preserve both outer cuts so recognition of other windows stays cached.
pub(super) fn repair_cut(
    pcm: &[f32],
    left: &std::ops::Range<usize>,
    right: &std::ops::Range<usize>,
    edit: &std::ops::Range<usize>,
) -> usize {
    const SECOND: usize = 16_000;
    const HALF: usize = SECOND / 12;
    const STEP: usize = SECOND / 50;
    let cut = left.end;
    if cut * 3 <= edit.start || cut * 3 >= edit.end {
        return cut;
    }
    let a = cut
        .saturating_sub(SECOND)
        .max(left.start + 6 * SECOND)
        .max(right.end.saturating_sub(WINDOW))
        .max(edit.start.div_ceil(3));
    let b = (cut + SECOND)
        .min(left.start + WINDOW)
        .min(right.end.saturating_sub(6 * SECOND))
        .min(edit.end / 3);
    if a > cut || b < cut || a == b {
        return cut;
    }
    let x = mono_window(pcm, a - HALF..b + HALF);
    let energy = |t: usize| {
        x[t - a..t - a + 2 * HALF]
            .iter()
            .map(|v| v * v)
            .sum::<f32>()
    };
    let current = energy(cut);
    let mut best = (cut, current);
    for pos in (a.next_multiple_of(STEP)..=b).step_by(STEP) {
        let e = energy(pos);
        if e < best.1 {
            best = (pos, e);
        }
    }
    if best.1 * 2. < current {
        best.0
    } else {
        cut
    }
}

// Cut at a quiet interval near the end of each 30 s window. Every sample
// belongs to exactly one window, so overlap cannot create extra words.
pub(super) fn windows(mut samples: &[f32]) -> Vec<&[f32]> {
    const SECOND: usize = 16000;
    const HALF: usize = SECOND / 12;
    let mut parts = Vec::new();
    while samples.len() > WINDOW {
        let end = WINDOW.min(samples.len() - 6 * SECOND);
        let mut cut = end;
        let mut best = f32::INFINITY;
        for pos in (24 * SECOND..=end).step_by(SECOND / 50) {
            let energy = samples[pos - HALF..pos + HALF]
                .iter()
                .map(|x| x * x)
                .sum::<f32>();
            if energy <= best {
                best = energy;
                cut = pos;
            }
        }
        let (part, rest) = samples.split_at(cut);
        parts.push(part);
        samples = rest;
    }
    if !samples.is_empty() {
        parts.push(samples);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recut_only_inside_edit_and_respect_the_30_second_limit() {
        let mut pcm = vec![0.4; 60 * 96000];
        pcm[28 * 96000 - 9600..28 * 96000 + 9600].fill(0.);
        let left = 0..29 * 16000;
        let right = left.end..55 * 16000;
        let inside = 27 * 48000..31 * 48000;
        let t = repair_cut(&pcm, &left, &right, &inside);
        assert!(t.abs_diff(28 * 16000) < 1000);
        assert_eq!(repair_cut(&pcm, &left, &right, &(10..10000)), left.end);
        let full = left.end..left.end + WINDOW;
        assert_eq!(repair_cut(&pcm, &left, &full, &inside), left.end);
    }

    #[test]
    fn partial_resampling_matches_whole_song_even_at_edges() {
        let pcm: Vec<_> = (0..2002).map(|i| (i as f32 * 0.07).sin()).collect();
        let full = mono(&pcm);
        for r in [0..35, 67..187, 212..334, 333..334] {
            assert_eq!(mono_window(&pcm, r.clone()), full[r]);
        }
    }

    #[test]
    fn quiet_boundaries_preserve_every_sample_including_short_tails() {
        let mut samples = vec![1.; WINDOW * 2 + 1234];
        samples[26 * 16000 - 1600..26 * 16000 + 1600].fill(0.);
        let slices = windows(&samples);
        assert!(slices[0].len().abs_diff(26 * 16000) < 1600);
        assert!(slices
            .iter()
            .all(|s| s.len() <= WINDOW && s.len() >= 6 * 16000));
        assert_eq!(slices.concat(), samples);
    }
    #[test]
    fn decimator_preserves_center_and_rejects_out_of_band_aliases() {
        let constant = mono(&vec![0.4; 48000 * 2]);
        assert_eq!(constant.len(), 16000);
        assert!(constant.iter().all(|v| (*v - 0.4).abs() < 0.0001));
        let x = (0..48000)
            .flat_map(|i| [(std::f32::consts::FRAC_PI_2 * i as f32).sin(); 2])
            .collect::<Vec<_>>();
        let reduced = mono(&x);
        assert!(reduced[30..15970].iter().all(|v| v.abs() < 0.01));
    }
}
