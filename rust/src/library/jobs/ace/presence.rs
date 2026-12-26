//! Optional broad presence EQ on the stereo mid channel. This is applied
//! before peak management and before splicing back a repaint.
pub(super) fn apply(pcm: &mut [f32], gain_db: f64) {
    if gain_db == 0. {
        return;
    }
    // Peaking biquad at 2.6 kHz, Q 0.95. The side signal stays untouched.
    let a = 10_f64.powf(gain_db / 40.);
    let w = std::f64::consts::TAU * 2600. / 48000.;
    let alpha = w.sin() / (2. * 0.95);
    let norm = 1. / (1. + alpha / a);
    let b0 = (1. + alpha * a) * norm;
    let b1 = -2. * w.cos() * norm;
    let b2 = (1. - alpha * a) * norm;
    let a2 = (1. - alpha / a) * norm;
    let (mut z1, mut z2) = (0., 0.);
    for frame in pcm.as_chunks_mut::<2>().0 {
        let mid = (f64::from(frame[0]) + f64::from(frame[1])) * 0.5;
        let y = b0 * mid + z1;
        z1 = b1 * (mid - y) + z2;
        z2 = b2 * mid - a2 * y;
        let delta = (y - mid) as f32;
        frame[0] += delta;
        frame[1] += delta;
    }
}

// Dynamic mid-channel de-essing. Extract a unity-peak band centered at
// 6.8 kHz, then subtract only when it is prominent relative to the mix.
// Both channels receive the same correction, leaving the side signal intact.
pub(super) fn de_ess(pcm: &mut [f32], depth_db: f64) {
    if depth_db == 0. {
        return;
    }
    let limit = 1. - 10f64.powf(-depth_db / 20.);
    let w = std::f64::consts::TAU * 6800. / 48000.;
    let alpha = w.sin() / (2. * 1.7);
    let b = alpha / (1. + alpha);
    let a1 = -2. * w.cos() / (1. + alpha);
    let a2 = (1. - alpha) / (1. + alpha);
    let (mut z1, mut z2) = (0., 0.);
    let (mut total, mut high, mut control) = (0., 0., 0.);
    let coefficient = |ms: f64| 1. - (-1. / (48. * ms)).exp();
    let (sense, attack, release) = (coefficient(3.), coefficient(1.5), coefficient(45.));
    for frame in pcm.as_chunks_mut::<2>().0 {
        let mid = (f64::from(frame[0]) + f64::from(frame[1])) * 0.5;
        let band = b * mid + z1;
        z1 = z2 - a1 * band;
        z2 = -b * mid - a2 * band;
        total += sense * (mid * mid - total);
        high += sense * (band * band - high);
        let target = ((high / (total + 1e-5) - 0.12) / 0.40).clamp(0., 1.);
        control += (if target > control { attack } else { release }) * (target - control);
        let reduction = (band * control * limit) as f32;
        frame[0] -= reduction;
        frame[1] -= reduction;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn de_esser_limits_harsh_treble_without_dulling_low_notes() {
        for (hz, db) in [(6800., -4.), (400., 0.)] {
            let mut pcm = Vec::new();
            for i in 0..9600 {
                let m = 0.25 * (std::f32::consts::TAU * hz * i as f32 / 48000.).sin();
                pcm.extend([m + 0.04, m - 0.04]);
            }
            let original = pcm.clone();
            de_ess(&mut pcm, 0.);
            assert_eq!(pcm, original);
            de_ess(&mut pcm, 4.);
            let mut energy = 0.;
            for [l, r] in pcm[9600..].as_chunks::<2>().0 {
                assert!((l - r - 0.08).abs() < 1e-6);
                energy += ((l + r) * 0.5).powi(2);
            }
            let gain = 10. * (energy / (4800. * 0.25 * 0.25 * 0.5)).log10();
            assert!((gain - db).abs() < 0.02);
        }
    }

    #[test]
    fn presence_targets_center_and_keeps_side_and_bypass_intact() {
        let mut stereo = Vec::new();
        for i in 0..4800 {
            let mid = 0.25 * (std::f32::consts::TAU * 2600. * i as f32 / 48000.).sin();
            stereo.extend([mid + 0.05, mid - 0.05]);
        }
        let original = stereo.clone();
        apply(&mut stereo, 0.);
        assert_eq!(stereo, original);
        apply(&mut stereo, 3.);
        let mut energy = 0.;
        for pair in stereo[4800..].as_chunks::<2>().0 {
            assert!((pair[0] - pair[1] - 0.1).abs() < 1e-6);
            energy += ((pair[0] + pair[1]) * 0.5).powi(2);
        }
        let gain = 10. * (energy / (2400. * 0.25 * 0.25 * 0.5)).log10();
        assert!((gain - 3.).abs() < 0.01);
    }
}
