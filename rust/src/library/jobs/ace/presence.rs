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

#[cfg(test)]
mod tests {
    use super::*;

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
