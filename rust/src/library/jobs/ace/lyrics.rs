//! Soft timing hints for lyric cross-attention. Follow the written lines,
//! while allowing the singer to stretch syllables and take instrumental breaks.
use candle_core::{Device, Result, Tensor};
use std::ops::Range;

pub struct Timing {
    centers: Vec<Option<f32>>,
    span: Range<usize>,
    strength: f32,
    ordered_width: Option<f32>,
    ending: Option<f32>,
}

impl Timing {
    pub fn ordered(
        centers: Vec<Option<f32>>,
        span: Range<usize>,
        strength: f32,
        width: f32,
        ending: Option<f32>,
    ) -> Self {
        Self {
            centers,
            span,
            strength,
            ordered_width: Some(width),
            ending,
        }
    }

    pub fn new(
        lyrics: &str,
        offset: usize,
        tokens: &[(usize, usize)],
        span: Range<usize>,
        strength: f32,
    ) -> Option<Self> {
        if strength == 0. || span.is_empty() {
            return None;
        }
        let mut byte = offset;
        let mut total = 0.;
        let mut lines = Vec::new();
        for raw in lyrics.split_inclusive('\n') {
            let line = raw.trim();
            if !line.is_empty() && !(line.starts_with('[') && line.ends_with(']')) {
                // Count non-whitespace characters so scripts without space
                // delimiters still receive time in proportion to line length.
                let weight = (line.chars().filter(|c| !c.is_whitespace()).count() as f32).sqrt();
                let start = byte + raw.len() - raw.trim_start().len();
                lines.push((start..start + line.len(), total + weight * 0.5));
                total += weight;
            }
            byte += raw.len();
        }
        if lines.len() < 2 {
            return None;
        }
        let centers = tokens
            .iter()
            .map(|&(a, b)| {
                lines
                    .iter()
                    .find(|(line, _)| a < line.end && b > line.start)
                    .map(|(_, center)| center / total)
            })
            .collect();
        Some(Self {
            centers,
            span,
            strength,
            ordered_width: None,
            ending: None,
        })
    }

    pub fn bias(&self, queries: usize, base: &[f32], device: &Device) -> Result<Tensor> {
        // One query spans two acoustic frames. Leave the language, caption,
        // section markers and timbre unconstrained. Never hard-mask a word.
        let mut values = Vec::with_capacity(queries * base.len());
        for i in 0..queries {
            let position = (2 * i + 1) as f32;
            let t = (position - self.span.start as f32) / self.span.len() as f32;
            let raw = (t - 0.05) / 0.86;
            let center = match self.ending {
                Some(at) if raw > at => {
                    // Continue beyond the final word instead of holding its
                    // peak through the remaining instrumental tail.
                    let length = 1. - at;
                    let extra = (length * 0.25).min(0.05 / 0.86);
                    at + (raw - at) * length / (length + extra)
                }
                _ => raw.clamp(0., 1.),
            };
            let row = values.len();
            values.extend_from_slice(base);
            if (0.0..=1.).contains(&t) {
                for (j, target) in self.centers.iter().enumerate() {
                    if let Some(target) = target {
                        let delta = center - target;
                        let adjustment = if let Some(width) = self.ordered_width {
                            // A shorter trailing edge discourages singing an
                            // earlier phrase twice. Keep some look-ahead.
                            let distance = delta / (width * if delta > 0. { 0.82 } else { 1.15 });
                            1.45 - (0.5 * distance * distance).min(7.)
                        } else {
                            let distance = delta / 0.18;
                            0.85 - (0.5 * distance * distance).min(6.)
                        };
                        values[row + j] += self.strength * adjustment;
                    }
                }
            }
        }
        Tensor::from_vec(values, (queries, base.len()), device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_uses_utf8_byte_offsets_and_only_the_selected_span() {
        let words = "[Verse]\r\n  海\r\n  élan";
        let a = 10 + words.find('海').unwrap();
        let b = 10 + words.find('é').unwrap();
        let tokens = [(0, 9), (10, 17), (a, a + 3), (b, b + 2), (b + 2, b + 5)];
        let plan = Timing::new(words, 10, &tokens, 20..220, 1.).unwrap();
        let rows = plan
            .bias(130, &[0.; 7], &Device::Cpu)
            .unwrap()
            .to_vec2::<f32>()
            .unwrap();
        assert_eq!(rows[0], [0.; 7]);
        assert_eq!(rows[110], [0.; 7]);
        assert!(rows[24][2] > rows[24][3]);
        assert!(rows[94][2] < rows[94][3]);
        for row in rows {
            assert_eq!(row[3], row[4]);
            for i in [0, 1, 5, 6] {
                assert_eq!(row[i], 0.);
            }
        }
    }

    #[test]
    fn no_guide_for_one_line_or_when_disabled() {
        for text in ["", "[Instrumental]", "[Verse]\nOne\n[Break]"] {
            assert!(Timing::new(text, 0, &[], 0..100, 1.).is_none());
        }
        assert!(Timing::new("One\nTwo", 0, &[], 0..100, 0.).is_none());
    }
}
