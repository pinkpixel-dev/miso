//! Recover short, anchored passages at their original playback rate.
//! The alternate take and the source each have their own word timeline.
use super::{
    align::{self, Score},
    repair::Target,
    whisper::Reader,
};
use std::ops::Range;

const RATE: usize = 48_000;
const FADE: usize = RATE / 5;

pub(super) struct Alternate {
    pub pcm: Vec<f32>,
    score: Score,
    centers: Vec<usize>,
}

impl Alternate {
    pub fn read(reader: &Reader, lyrics: &str, pcm: Vec<f32>) -> candle_core::Result<Self> {
        let reading = reader.read(&pcm, true)?;
        Ok(Self {
            score: align::compare(lyrics, &reading.text()),
            centers: reading.centers,
            pcm,
        })
    }

    pub fn locate(&self, target: &Target, original: &Score, times: &[usize]) -> Option<Passage> {
        let rows = &self.score.lines[target.lines.clone()];
        let prior = &original.lines[target.lines.clone()];
        if !prior.iter().any(|l| l.missing > 0)
            || self.score.edits * 2 > self.score.words
            || self.centers.len() != self.score.words - self.score.missing + self.score.extra
            || !complete(rows)
        {
            return None;
        }
        let i = rows.first()?.first?;
        let j = rows.last()?.last?;
        let first = self.centers[i];
        let last = self.centers[j];
        // Retain consonants on both ends without borrowing adjacent vocals.
        let left = i
            .checked_sub(1)
            .map_or(0, |prev| self.centers[prev] + RATE / 2);
        let right = self
            .centers
            .get(j + 1)
            .map_or(self.pcm.len() / 2, |next| next.saturating_sub(RATE / 2));
        let start = first.saturating_sub(RATE * 5 / 4).max(left);
        let end = (last + RATE * 5 / 4).min(right);
        let len = end.saturating_sub(start).min(target.frames.len());
        if len < 2 * RATE || len < last - first + 2 * FADE {
            return None;
        }
        let pad = (len - (last - first)) / 2;
        let a = first.saturating_sub(pad).clamp(start, end - len);
        if a + FADE > first || a + len < last + FADE {
            return None;
        }
        // When both ends were audible, align the sung phrase itself.
        // A missing opening or ending needs the full planned gap.
        let center = match (prior.first()?.first, prior.last()?.last) {
            (Some(left), Some(right)) => times[left].midpoint(times[right]),
            _ => target.frames.start.midpoint(target.frames.end),
        };
        let dest = center
            .saturating_sub(len / 2)
            .clamp(target.frames.start, target.frames.end - len);
        // A shorter passage must still cover the entire wrong rendition.
        if prior.iter().any(|l| {
            l.first.is_some_and(|k| times[k] < dest + FADE)
                || l.last.is_some_and(|k| times[k] + FADE > dest + len)
        }) {
            return None;
        }
        Some(Passage {
            source: a..a + len,
            dest: dest..dest + len,
        })
    }
}

// A single uncertain homophone is permissible in a long two-line
// passage, but never a skipped word, added word or repeated phrase.
pub(super) fn complete(rows: &[align::Line]) -> bool {
    let words = rows.iter().map(|l| l.words).sum::<usize>();
    words >= 3
        && rows.iter().all(|l| l.missing + l.extra + l.repeated == 0)
        && rows.iter().map(|l| l.changed).sum::<usize>()
            <= usize::from(rows.len() >= 2 && words >= 12)
}

pub(super) struct Passage {
    pub source: Range<usize>,
    pub dest: Range<usize>,
}

impl Passage {
    pub fn splice(&self, pcm: &[f32], take: &[f32]) -> Vec<f32> {
        let original = &pcm[2 * self.dest.start..2 * self.dest.end];
        let new = &take[2 * self.source.start..2 * self.source.end];
        let energy = |x: &[f32]| x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
        let peak = new.iter().fold(0.001_f32, |m, v| m.max(v.abs()));
        let gain = ((energy(original) / energy(new).max(1e-8)).sqrt() as f32)
            .clamp(0.7, 1.4)
            .min(0.995 / peak);
        let mut out = pcm.to_vec();
        for i in 0..self.dest.len() {
            let edge = i.min(self.dest.len() - 1 - i).min(FADE);
            let mix = 0.5 - 0.5 * (std::f32::consts::PI * edge as f32 / FADE as f32).cos();
            for c in 0..2 {
                let j = 2 * i + c;
                out[self.dest.start * 2 + j] = original[j] * (1. - mix) + new[j] * gain * mix;
            }
        }
        out
    }
}

// An opt-in short take avoids the source encoder and the diffusion
// context on both sides of a missing passage. Restrict it to an anchored
// phrase and use the caller's style, tempo and seed.
pub(super) fn can_render(target: &Target) -> bool {
    (5 * RATE..=12 * RATE).contains(&target.frames.len()) && target.lines.len() <= 2
}

pub(super) fn render(
    session: &mut super::ace::Session<'_>,
    pcm: &[f32],
    target: &Target,
    mut params: serde_json::Value,
    progress: &std::sync::atomic::AtomicU8,
) -> Result<Vec<f32>, super::Error> {
    let n = target.frames.len();
    params["durationSeconds"] = serde_json::json!(n.div_ceil(RATE));
    params["lyricFocus"] = serde_json::json!(params["lyricFocus"].as_f64().unwrap_or(1.).max(1.15));
    let audio = session.generate(&params, progress)?;
    Ok(Passage {
        source: 0..n,
        dest: target.frames.clone(),
    }
    .splice(pcm, &audio))
}

// In automatic mode a single colloquial reduction alone is weak evidence
// of an omission. Keep literal scores and allow explicit Missing words
// only or a verified alternate take to address it.
pub(super) fn reduced_phrase(score: &Score, heard: &[String], target: &Target) -> bool {
    if target.lines.len() != 1 {
        return false;
    }
    let row = &score.lines[target.lines.start];
    if row.missing != 1 || row.changed != 1 || row.extra + row.repeated != 0 {
        return false;
    }
    let (Some(first), Some(last)) = (row.first, row.last) else {
        return false;
    };
    let words = target
        .lyrics
        .lines()
        .filter(|s| !s.starts_with('['))
        .flat_map(align::normalize)
        .collect::<Vec<_>>();
    let Some(performed) = heard.get(first..=last) else {
        return false;
    };
    if words.len() != performed.len() + 1 {
        return false;
    }
    performed.iter().enumerate().any(|(i, w)| {
        matches!(
            (words[i].as_str(), words[i + 1].as_str(), w.as_str()),
            ("want", "to", "wanna") | ("going", "to", "gonna") | ("got", "to", "gotta")
        ) && words[..i] == performed[..i]
            && words[i + 2..] == performed[i + 1..]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(lines: Range<usize>, seconds: Range<usize>, text: &str) -> Target {
        Target {
            lines,
            frames: seconds.start * RATE..seconds.end * RATE,
            lyrics: text.into(),
            final_chorus: false,
        }
    }

    #[test]
    fn align_alternate_to_the_same_verse_with_independent_word_times() {
        let text = "First rays of light\nFill the sky\nOver the sea\nWe head home";
        let missing = align::compare(text, "first rays of light over the sea we head home");
        let ts = [1, 2, 3, 4, 9, 10, 11, 14, 15, 16].map(|i| i * RATE);
        let mut d = Alternate {
            score: align::compare(text, text),
            pcm: vec![0.; 36 * RATE],
            centers: (1..=13).map(|i| i * RATE).collect(),
        };
        let t = target(1..3, 5..13, "Fill the sky\nOver the sea");
        let r = d.locate(&t, &missing, &ts).unwrap();
        assert!(r.source.start > 4 * RATE && r.source.end < 11 * RATE);
        assert!(r.dest.start >= 5 * RATE && r.dest.end <= 13 * RATE);
        assert_eq!(r.source.len(), r.dest.len());
        assert!(d.locate(&t, &d.score, &d.centers).is_none());
        let short = target(1..3, 5..8, "");
        assert!(d.locate(&short, &missing, &ts).is_none());
        d.score = align::compare(text, &text.replace("sky", "road"));
        assert!(d.locate(&t, &missing, &ts).is_none());
        d.score = align::compare(text, text);
        d.centers.pop();
        assert!(d.locate(&t, &missing, &ts).is_none());
    }

    #[test]
    fn level_match_limits_gain_and_crossfades_only_the_inside() {
        let src = vec![0.25; 8 * RATE];
        let alt = vec![-0.1; 6 * RATE];
        let edit = Passage {
            source: 0..2 * RATE,
            dest: RATE..3 * RATE,
        };
        let out = edit.splice(&src, &alt);
        assert_eq!(out.len(), src.len());
        assert_eq!(&out[..=2 * RATE], &src[..=2 * RATE]);
        assert_eq!(&out[6 * RATE - 2..], &src[6 * RATE - 2..]);
        assert!((out[4 * RATE] + 0.14).abs() < 1e-6);
        let mut alt = alt;
        alt[2 * RATE] = 1.;
        assert!(edit.splice(&src, &alt).iter().all(|x| x.abs() <= 1.));
    }

    #[test]
    fn only_exact_colloquial_reductions_avoid_automatic_diffusion() {
        let line = "Tell me what you want to say";
        let t = target(0..1, 10..16, line);
        let heard = "Tell me what you wanna say";
        let score = align::compare(line, heard);
        assert_eq!(score.missing, 1);
        assert!(reduced_phrase(&score, &align::normalize(heard), &t));
        for other in [
            "Tell me what you might say",
            "Tell what you wanna say",
            "Tell me what you wanna do",
        ] {
            assert!(!reduced_phrase(
                &align::compare(line, other),
                &align::normalize(other),
                &t
            ));
        }
    }

    #[test]
    fn fresh_takes_are_short_and_bounded() {
        assert!(can_render(&target(1..3, 10..17, "")));
        assert!(!can_render(&target(1..3, 10..14, "")));
        assert!(!can_render(&target(1..3, 10..23, "")));
        assert!(!can_render(&target(1..4, 10..17, "")));
    }
}
