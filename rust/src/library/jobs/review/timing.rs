//! Infer word positions from Whisper's own unprompted decoder attention.
//! Rows are predictions and columns are 20 ms encoder frames.
use super::align::normalize;
use candle_core::{Result, Tensor};

#[derive(Default)]
pub(super) struct Alignment {
    attention: Vec<Vec<f32>>,
    pub centers: Vec<usize>,
}

impl Alignment {
    pub fn collect(&mut self, layer: usize, weights: &Tensor) -> Result<()> {
        // Alignment heads for the pinned base.en checkpoint.
        let heads: &[usize] = match layer {
            3 => &[3],
            4 => &[7],
            5 => &[1, 5, 7],
            _ => return Ok(()),
        };
        for &head in heads {
            self.attention.push(weights.get(head)?.get(0)?.to_vec1()?);
        }
        Ok(())
    }

    pub fn words(&self, tokens: &[String], frames: usize) -> Vec<usize> {
        let n = tokens.len();
        if n == 0 || frames == 0 {
            return vec![];
        }
        let mut scores = vec![vec![0f32; frames]; n];
        // Standardize each head over text tokens to suppress common peaks
        // (padding, long silences and instrumental attacks).
        for head in 0..5 {
            let mut values = vec![0.; n];
            for t in 0..frames {
                for (i, x) in values.iter_mut().enumerate() {
                    *x = self.attention[i * 5 + head][t];
                }
                let mean = values.iter().sum::<f32>() / n as f32;
                let scale = (values.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n as f32)
                    .sqrt()
                    .max(1e-4);
                for (row, x) in scores.iter_mut().zip(&values) {
                    row[t] += ((x - mean) / scale).min(4.);
                }
            }
        }
        let peaks = monotone(&scores);
        // Merge subwords and contractions exactly as the edit scorer does.
        let mut centers = Vec::new();
        let mut text = String::new();
        for (token, t) in tokens.iter().zip(peaks) {
            text.push_str(token);
            centers.resize(normalize(&text).len(), t);
        }
        centers
    }
}

// Best nondecreasing path through smoothed token scores. Prefix maxima
// keep the work linear in the attention matrix size.
fn monotone(scores: &[Vec<f32>]) -> Vec<usize> {
    let frames = scores[0].len();
    let mut prev = vec![0f32; frames];
    let mut back = vec![vec![0; frames]; scores.len()];
    for (row, trace) in scores.iter().zip(&mut back) {
        let mut best = 0;
        for (t, parent) in trace.iter_mut().enumerate() {
            if prev[t] > prev[best] {
                best = t;
            }
            *parent = best;
        }
        for t in (0..frames).rev() {
            let a = t.saturating_sub(4);
            let b = (t + 5).min(frames);
            prev[t] = prev[trace[t]] + row[a..b].iter().sum::<f32>() / (b - a) as f32;
        }
    }
    let mut t = prev
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap()
        .0;
    let mut out = vec![0; scores.len()];
    for i in (0..scores.len()).rev() {
        out[i] = t;
        t = back[i][t];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subwords_and_contractions_do_not_shift_later_anchors() {
        let mut timing = Alignment::default();
        let tokens = [" We", "'re", " learn", "ing", " today."].map(String::from);
        for time in [10, 20, 40, 50, 75] {
            for _ in 0..5 {
                let mut row = vec![0.; 100];
                row[time - 2..time + 3].fill(0.8);
                timing.attention.push(row);
            }
        }
        let centers = timing.words(&tokens, 100);
        assert_eq!(centers.len(), 3);
        for (a, b) in centers.into_iter().zip([10, 40, 75]) {
            assert!(a.abs_diff(b) < 5);
        }
    }
}
