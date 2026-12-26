//! Align the whole transcript to the expanded lyrics. Never deduplicate
//! the reference: two written choruses must be heard twice.
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Default)]
pub(super) struct Line {
    pub words: usize,
    pub missing: usize,
    pub changed: usize,
    pub extra: usize,
    pub repeated: usize,
    pub first: Option<usize>,
    pub last: Option<usize>,
}
impl Line {
    pub fn penalty(&self) -> usize {
        2 * self.missing + self.changed + self.extra + self.repeated
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Score {
    pub words: usize,
    pub edits: usize,
    pub missing: usize,
    substitutions: usize,
    pub extra: usize,
    pub repeated: usize,
    missing_lines: Vec<usize>,
    missing_words: Vec<String>,
    repeated_phrases: Vec<String>,
    #[serde(skip)]
    pub lines: Vec<Line>,
}

impl Score {
    pub fn penalty(&self) -> usize {
        // Missing words and extra copies of phrases matter more than a
        // possible homophone. Keep the first candidate on ties.
        self.edits + self.missing + self.repeated
    }
}

pub(super) fn normalize(line: &str) -> Vec<String> {
    line.to_lowercase()
        .replace(['\'', '’'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}
fn reference(lyrics: &str) -> (Vec<String>, Vec<usize>) {
    let mut words = vec![];
    let mut lines = vec![];
    for (i, line) in lyrics.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            continue;
        }
        words.extend(normalize(line));
        lines.resize(words.len(), i + 1);
    }
    (words, lines)
}

pub(super) fn has_words(lyrics: &str) -> bool {
    !reference(lyrics).0.is_empty()
}

#[derive(Copy, Clone)]
enum Edit {
    Same,
    Change,
    Remove,
    Add,
}

pub(super) fn compare(lyrics: &str, transcript: &str) -> Score {
    let (written, lines) = reference(lyrics);
    let heard = normalize(transcript);
    let n = written.len();
    let m = heard.len();
    // Store just the backtrace, keeping one row of edit costs.
    let mut trace = vec![Edit::Add; (n + 1) * (m + 1)];
    let mut row: Vec<usize> = (0..=m).collect();
    for i in 1..=n {
        trace[i * (m + 1)] = Edit::Remove;
        let mut diag = row[0];
        row[0] = i;
        for j in 1..=m {
            let same = written[i - 1] == heard[j - 1];
            let sub = diag + usize::from(!same);
            let del = row[j] + 1;
            let add = row[j - 1] + 1;
            diag = row[j];
            row[j] = sub.min(del).min(add);
            trace[i * (m + 1) + j] = if same {
                Edit::Same
            } else if row[j] == sub {
                Edit::Change
            } else if row[j] == del {
                Edit::Remove
            } else {
                Edit::Add
            };
        }
    }
    let mut score = Score {
        lines: lyrics.lines().map(|_| Line::default()).collect(),
        words: n,
        edits: row[m],
        missing: 0,
        substitutions: 0,
        extra: 0,
        repeated: 0,
        missing_lines: vec![],
        missing_words: vec![],
        repeated_phrases: vec![],
    };
    for &line in &lines {
        score.lines[line - 1].words += 1;
    }
    let mut locations = vec![0; m];
    let mut reference_index = vec![None; m];
    let mut inserted = vec![false; m];
    let (mut i, mut j) = (n, m);
    while i + j > 0 {
        let edit = trace[i * (m + 1) + j];
        if n > 0 {
            let line = lines[i.saturating_sub(1)] - 1;
            let details = &mut score.lines[line];
            if !matches!(edit, Edit::Remove) {
                locations[j - 1] = line;
                if !matches!(edit, Edit::Add) {
                    reference_index[j - 1] = Some(i - 1);
                }
            }
            match edit {
                Edit::Same => (),
                Edit::Remove => details.missing += 1,
                Edit::Change => details.changed += 1,
                Edit::Add => (),
            }
        }
        match edit {
            Edit::Same => {
                i -= 1;
                j -= 1;
            }
            Edit::Change => {
                i -= 1;
                j -= 1;
                score.substitutions += 1;
            }
            Edit::Remove => {
                i -= 1;
                score.missing += 1;
                score.missing_words.push(written[i].clone());
                if score.missing_lines.last() != Some(&lines[i]) {
                    score.missing_lines.push(lines[i]);
                }
            }
            Edit::Add => {
                j -= 1;
                inserted[j] = true;
                score.extra += 1;
            }
        }
    }
    score.missing_lines.reverse();
    score.missing_words.reverse();
    let flags = extra_phrases(&written, &heard, &inserted, &reference_index);
    if n > 0 {
        // A minimum-cost backtrace can match the second copy and place
        // the first copy at the end of the previous (correct) line.
        // Group both performances under the requested line in that case.
        let mut k = 0;
        while k < m {
            if !inserted[k] {
                k += 1;
                continue;
            }
            let start = k;
            while k < m && inserted[k] {
                k += 1;
            }
            let len = k - start;
            if len >= 2
                && k + len <= m
                && locations[k] == locations[k + len - 1]
                && heard[start..k] == heard[k..k + len]
            {
                locations.copy_within(k..k + len, start);
            }
        }
        for (index, &flag) in flags.iter().enumerate() {
            let line = &mut score.lines[locations[index]];
            line.first.get_or_insert(index);
            line.last = Some(index);
            line.extra += usize::from(inserted[index]);
            line.repeated += usize::from(flag);
        }
    }
    score.repeated_phrases = phrases(&heard, &flags);
    score.repeated = score
        .repeated_phrases
        .iter()
        .map(|s| s.split_whitespace().count())
        .sum();
    score
}

// A repeated phrase can replace a line, in which case edit distance
// alone calls it substitutions. Count matching runs beyond the reference
// multiplicity. Mark only later copies and merge overlapping windows.
fn extra_phrases(
    written: &[String],
    heard: &[String],
    inserted: &[bool],
    reference_index: &[Option<usize>],
) -> Vec<bool> {
    let mut flagged = vec![false; heard.len()];
    for width in [3, 2] {
        let mut expected = HashMap::new();
        for span in written.windows(width) {
            *expected.entry(span).or_insert(0usize) += 1;
        }
        let mut seen = HashMap::new();
        let mut pairs = std::collections::HashSet::new();
        for (i, span) in heard.windows(width).enumerate() {
            let count = seen.entry(span).or_insert(0usize);
            *count += 1;
            // The recognizer may make the same substitution in two written
            // choruses. Charge the substitutions, not a phantom repeat.
            if let (Some(a), Some(b)) = (reference_index[i], reference_index[i + width - 1]) {
                if b + 1 == a + width
                    && span != &written[a..=b]
                    && !inserted[i..i + width].contains(&true)
                    && !pairs.insert((span, &written[a..=b]))
                {
                    continue;
                }
            }
            if *count <= expected.get(span).copied().unwrap_or(0).max(1) {
                continue;
            }
            // A common two-word fragment is weak evidence unless heard
            // twice back-to-back. Keep longer exact repeats anywhere.
            if width == 3 || (i >= width && &heard[i - width..i] == span) {
                flagged[i..i + width].fill(true);
            }
        }
    }
    // A sung phrase can be recognized differently on the second pass.
    // Check only extra runs, so similar lines that were actually requested
    // do not acquire a repetition penalty.
    let mut k = 0;
    while k < inserted.len() {
        if !inserted[k] {
            k += 1;
            continue;
        }
        let start = k;
        while k < inserted.len() && inserted[k] {
            k += 1;
        }
        let len = k - start;
        if len < 4 || 2 * len > heard.len() {
            continue;
        }
        // Alignment may attribute the common suffix to the second
        // occurrence. Consider every split containing this insertion.
        let candidates = start.saturating_sub(len)..=start.min(heard.len() - 2 * len);
        let best = candidates
            .filter_map(|i| {
                let a = &heard[i..i + len];
                let b = &heard[i + len..i + 2 * len];
                if a[0] != b[0] || a[len - 1] != b[len - 1] {
                    return None;
                }
                let matches = a.iter().zip(b).filter(|(x, y)| x == y).count();
                (matches * 5 >= len * 3).then_some((matches, i))
            })
            .max();
        if let Some((_, i)) = best {
            flagged[i + len..i + 2 * len].fill(true);
        }
    }
    flagged
}
fn phrases(heard: &[String], flagged: &[bool]) -> Vec<String> {
    let mut repeats = vec![];
    let mut i = 0;
    while i < heard.len() {
        if !flagged[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < heard.len() && flagged[i] {
            i += 1;
        }
        repeats.push(heard[start..i].join(" "));
    }
    repeats
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intentional_repeats_are_expected_and_omissions_map_to_the_lyric_sheet() {
        let lyrics = "[Verse]\nDon't go yet\n[Chorus]\nStay here\n\n[Chorus]\nStay here";
        assert_eq!(
            compare(lyrics, "DON’T go yet, stay here. Stay here!").penalty(),
            0
        );
        let diff = compare(lyrics, "Don't yet stay here stay here");
        assert_eq!(diff.missing_lines, [2]);
        assert_eq!(diff.missing, 1);
        assert_eq!(compare(lyrics, "dont go yet stay here").missing, 2);
    }
    #[test]
    fn repeat_replacing_a_line_is_detected_even_without_extra_words() {
        let score = compare(
            "light the fire\nlet it burn",
            "light the fire light the fire",
        );
        assert_eq!(score.extra, 0);
        assert_eq!(score.repeated, 3);
        assert_eq!(score.repeated_phrases, ["light the fire"]);
        assert_eq!(compare("go home", "go home go home").repeated, 2);
        assert_eq!(
            compare(
                "first time here\nfirst time here",
                "first time here first time here"
            )
            .repeated,
            0
        );
    }
    #[test]
    fn catch_a_misheard_second_copy_but_leave_two_written_variations_alone() {
        let partial = "and find my other shoe and find of the shoe";
        let diff = compare("and find my other shoe", partial);
        assert_eq!(diff.repeated, 5);
        assert_eq!(compare(partial, partial).repeated, 0);
    }
    #[test]
    fn same_misheard_word_in_two_written_choruses_is_not_an_extra_copy() {
        let sheet = "turns to gold we can sing\nturns to gold we can sing";
        let heard = sheet.replace("gold", "go");
        let score = compare(sheet, &heard);
        assert!(compare(sheet, &format!("{sheet} turns to gold we can sing")).repeated >= 3);
        assert_eq!(score.substitutions, 2);
        assert_eq!(score.repeated, 0);
        assert!(compare(sheet, &format!("{heard} turns to go we can sing")).repeated >= 3);
    }

    #[test]
    fn extra_copy_costs_more_than_a_substitution() {
        let lyrics = "One small step\nThen another";
        let repeated = compare(lyrics, "one small step one small step then another");
        assert_eq!(repeated.repeated_phrases, ["one small step"]);
        assert_eq!(repeated.extra, 3);
        let other = compare(lyrics, "one bold step then another");
        assert_eq!(other.substitutions, 1);
        assert!(repeated.penalty() > other.penalty());
        assert_eq!(compare(lyrics, "").missing, 5);
        assert_eq!(
            compare(lyrics, "one small step blue sky then another").repeated,
            0
        );
    }
}
