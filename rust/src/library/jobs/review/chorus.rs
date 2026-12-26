//! Reuse verified lines or a complete closing chorus from an identical
//! earlier chorus. Never interpolate words or stretch the performance.
use super::{align::Score, repair::Target};
use std::ops::Range;

const RATE: usize = 48_000;
const FADE: usize = RATE / 5;

pub(super) struct Repeat {
    pub source: Range<usize>,
    pub dest: Range<usize>,
}

pub(super) fn find(
    lyrics: &str,
    score: &Score,
    centers: &[usize],
    target: &Target,
) -> Option<Repeat> {
    let lines = &score.lines;
    let group = target.lines.clone();
    let text = lyrics.lines().map(str::trim).collect::<Vec<_>>();
    if !target.final_chorus
        || group.len() < 2
        || group.start == 0
        || !super::ace::chorus(text[group.start - 1])
        || lines.get(group.end).is_some_and(|l| l.words > 0)
        || centers.len() != score.words - score.missing + score.extra
    {
        return None;
    }
    let prev = (1..group.start).rev().find(|&i| {
        let end = i + group.len();
        end < group.start
            && super::ace::chorus(text[i - 1])
            && text[i..end] == text[group.clone()]
            && lines[end].words == 0
            && lines[i..end].iter().all(|l| l.penalty() == 0)
    })?;
    let end = prev + group.len();
    let start_time = centers[lines[prev].first?];
    let end_time = centers[lines[end - 1].last?];
    let left = lines[..prev]
        .iter()
        .rev()
        .find_map(|l| l.last)
        .map_or(0, |i| centers[i] + RATE * 7 / 10);
    let right = lines[end..]
        .iter()
        .find_map(|l| l.first)
        .map_or(target.frames.start, |i| centers[i].saturating_sub(RATE / 2));
    let a = start_time.saturating_sub(RATE * 3 / 4).max(left);
    let b = (end_time + RATE * 3 / 2).min(right);
    if b <= a
        || b > target.frames.start
        || b - a > target.frames.len()
        || b - a < 4 * RATE
        || a + RATE / 12 > start_time
        || b < end_time + RATE / 2
    {
        return None;
    }
    let length = b - a;
    let dest = target.frames.start..target.frames.start + length;
    // Do not leave the end of a defective performance after the splice.
    if lines[group]
        .iter()
        .filter_map(|l| l.last)
        .any(|i| centers[i] + RATE / 2 > dest.end)
    {
        return None;
    }
    Some(Repeat { source: a..b, dest })
}

// Recover only the omitted line, leaving the rest of this chorus intact.
pub(super) fn missing_line(
    lyrics: &str,
    score: &Score,
    centers: &[usize],
    target: &Target,
) -> Option<(usize, Repeat)> {
    let group = target.lines.clone();
    let lines = &score.lines;
    let text = lyrics.lines().map(str::trim).collect::<Vec<_>>();
    if group.len() < 2
        || group.start == 0
        || !super::ace::chorus(text[group.start - 1])
        || lines.get(group.end).is_some_and(|l| l.words > 0)
        || centers.len() != score.words - score.missing + score.extra
    {
        return None;
    }
    let mut absent = group.clone().filter(|&i| lines[i].missing > 0);
    let i = absent.next()?;
    if absent.next().is_some() || lines[i].first.is_some() || lines[i].words < 3 {
        return None;
    }
    let offset = i - group.start;
    let donor = (1..group.start).rev().find(|&a| {
        let b = a + group.len();
        b < group.start
            && super::ace::chorus(text[a - 1])
            && text[a..b] == text[group.clone()]
            && lines[b].words == 0
            && lines[a + offset].penalty() == 0
    })? + offset;
    let prev = |id: usize| {
        lines[..id]
            .iter()
            .rev()
            .find_map(|l| l.last)
            .map(|k| centers[k])
    };
    let next = lines[donor + 1..].iter().find_map(|l| l.first)?;
    let a = centers[lines[donor].first?]
        .saturating_sub(RATE * 3 / 5)
        .max(prev(donor)? + RATE / 2);
    let b = (centers[lines[donor].last?] + RATE).min(centers[next].saturating_sub(RATE / 2));
    let start = prev(i)? + RATE * 3 / 5;
    let limit = super::repair::next_anchor(score, centers, i + 1, true)?;
    if b <= a + RATE
        || b - a > 10 * RATE
        || b > start
        || start + (b - a) + RATE / 3 > limit
        || a + FADE > centers[lines[donor].first?]
        || b < centers[lines[donor].last?] + FADE
    {
        return None;
    }
    Some((
        i,
        Repeat {
            source: a..b,
            dest: start..start + (b - a),
        },
    ))
}

impl Repeat {
    pub fn splice(&self, pcm: &[f32]) -> Vec<f32> {
        let mut out = pcm.to_vec();
        for (src, dst) in self.source.clone().zip(self.dest.clone()) {
            let edge = (dst - self.dest.start).min(self.dest.end - 1 - dst);
            let mix = if edge >= FADE {
                1.
            } else {
                0.5 - 0.5 * (std::f32::consts::PI * edge as f32 / FADE as f32).cos()
            };
            for c in 0..2 {
                out[2 * dst + c] = pcm[2 * src + c] * mix + pcm[2 * dst + c] * (1. - mix);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::jobs::review::align::compare;

    #[test]
    fn one_missing_line_requires_a_clean_match_and_room() {
        let sheet = "[Chorus]\nFirst rays of light\nFill the sky\n[Verse]\nLong way home\n[Chorus]\nFirst rays of light\nFill the sky\n[Outro]\nClosing time";
        let heard =
            "first rays of light fill the sky long way home first rays of light closing time";
        let mut centers = (1..=16).map(|i| i * RATE).collect::<Vec<_>>();
        centers[14] = 20 * RATE;
        centers[15] = 21 * RATE;
        let target = Target {
            lines: 6..8,
            frames: 10 * RATE..20 * RATE,
            lyrics: String::new(),
            final_chorus: false,
        };
        let check = |s: &str, h: &str, ts: &[usize]| missing_line(s, &compare(s, h), ts, &target);
        let (line, r) = check(sheet, heard, &centers).unwrap();
        assert_eq!(line, 7);
        assert!(r.source.start > 4 * RATE && r.source.end < 8 * RATE);
        assert!(r.dest.start > 14 * RATE && r.dest.end < 20 * RATE);
        assert_eq!(r.dest.len(), r.source.len());
        assert!(check(sheet, &heard.replace("sky", "night"), &centers).is_none());
        assert!(check(&sheet.replacen("sky", "night", 1), heard, &centers).is_none());
        centers[14] = 16 * RATE;
        centers[15] = 17 * RATE;
        assert!(check(sheet, heard, &centers).is_none());
    }

    #[test]
    fn only_complete_verified_identical_choruses_can_be_reused() {
        let sheet="[Chorus]\nHere comes the morning\nOut in the rain\n[Verse]\nWe go our way\n[Final Chorus]\nHere comes the morning\nOut in the rain";
        let heard =
            "here comes the morning out in the rain we go our way here comes out in the rain";
        let centers = (1..=18).map(|i| i * RATE).collect::<Vec<_>>();
        let target = Target {
            lines: 6..8,
            frames: 12 * RATE..24 * RATE,
            lyrics: String::new(),
            final_chorus: true,
        };
        let check = |s: &str, h: &str| find(s, &compare(s, h), &centers, &target);
        let r = check(sheet, heard).unwrap();
        assert!(r.source.end < r.dest.start);
        let pcm = (0..48 * RATE)
            .map(|i| i as f32 / (48 * RATE) as f32)
            .collect::<Vec<_>>();
        let y = r.splice(&pcm);
        assert_eq!(y.len(), pcm.len());
        assert_eq!(y[..=2 * r.dest.start], pcm[..=2 * r.dest.start]);
        assert_eq!(y[2 * r.dest.end - 2..], pcm[2 * r.dest.end - 2..]);
        assert_eq!(
            y[2 * (r.dest.start + RATE)],
            pcm[2 * (r.source.start + RATE)]
        );
        assert!(check(&sheet.replacen("rain", "sun", 1), heard).is_none());
        assert!(check(sheet, &heard.replacen("rain", "sun", 1)).is_none());
        assert!(check(&sheet.replace("[Chorus]", "[Verse]"), heard).is_none());
    }
}
