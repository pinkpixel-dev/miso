//! Local, bounded repaint attempts. Every comparison uses the entire song,
//! so a repeated chorus cannot pass by matching a different occurrence.
use super::{
    align::{self, Score},
    *,
};
use std::ops::Range;

const RATE: usize = 48_000;
const LIMIT: usize = 3;

#[derive(Debug)]
pub(super) struct Target {
    pub lines: Range<usize>,
    pub frames: Range<usize>,
    pub lyrics: String,
    pub final_chorus: bool,
}

// Work within section boundaries. Keep short choruses intact. Else repaint
// the problematic line and add a neighbor when an omission has no anchor.
fn plan(lyrics: &str, score: &Score, centers: &[usize], frames: usize) -> Vec<Target> {
    if centers.len() < 3
        || centers.len() != score.words - score.missing + score.extra
        || score.words == 0
        || score.missing * 2 > score.words
        || centers.last().is_some_and(|&t| t >= frames)
    {
        return vec![];
    }
    let text = lyrics.lines().map(str::trim).collect::<Vec<_>>();
    let lines = &score.lines;
    let mut groups = vec![];
    let mut label = "";
    let mut last_chorus = None;
    let mut i = 0;
    while i < lines.len() {
        if lines[i].words == 0 {
            if text[i].starts_with('[') && text[i].ends_with(']') {
                label = text[i];
            }
            i += 1;
            continue;
        }
        let a = i;
        while i < lines.len() && lines[i].words > 0 {
            i += 1;
        }
        if ace::chorus(label) {
            last_chorus = Some(a);
        }
        groups.push((a..i, label));
    }
    let mut candidates = Vec::new();
    for (group, label) in groups {
        let final_chorus = last_chorus == Some(group.start);
        for bad in group.clone() {
            let line = &lines[bad];
            if line.penalty() == 0 {
                continue;
            }
            let mut range = bad..bad + 1;
            if ace::chorus(label)
                && group.len() <= 5
                && lines[group.clone()].iter().map(|l| l.words).sum::<usize>() <= 35
            {
                range = group.clone();
            } else if line.first.is_none() || line.words < 4 {
                if bad > group.start {
                    range.start -= 1;
                } else if range.end < group.end {
                    range.end += 1;
                }
            }
            let rows = &lines[range.clone()];
            let words = rows.iter().map(|l| l.words).sum::<usize>();
            let priority = (
                final_chorus,
                rows.iter().any(|l| l.repeated > 0),
                rows.iter().map(|l| l.penalty()).sum::<usize>(),
            );
            let left = lines[..range.start]
                .iter()
                .rev()
                .find_map(|l| l.last)
                .map(|i| centers[i]);
            let right = lines[range.end..]
                .iter()
                .find_map(|l| l.first)
                .map(|i| centers[i]);
            let first = rows.iter().find_map(|l| l.first).map(|i| centers[i]);
            let last = rows.iter().rev().find_map(|l| l.last).map(|i| centers[i]);
            // Missing opening/closing lines may have no anchor. Extend only
            // into available room, never past a neighboring sung line.
            let space = (frames / score.words).clamp(RATE / 3, RATE);
            let expected = space * words;
            let pad = RATE * 5 / 4;
            let mut start = first
                .map(|t| t.saturating_sub(pad))
                .unwrap_or_else(|| left.unwrap_or(0) + RATE / 2);
            let mut end = last
                .map(|t| t + pad)
                .unwrap_or_else(|| right.unwrap_or(frames).saturating_sub(RATE / 3));
            if rows[0].first.is_none() {
                start = start.min(end.saturating_sub(expected));
            }
            if let Some(prev) = left {
                start = start.max((prev + RATE / 2).min(prev.midpoint(first.unwrap_or(end))));
            }
            end = end.max(start + expected).min(frames);
            if let Some(next) = right {
                end = end.min(
                    next.saturating_sub(RATE / 3)
                        .max(next.midpoint(last.unwrap_or(start))),
                );
            }
            // A wholly skipped final chorus has no words to anchor it.
            // Only try the tail when the preceding line is audible and
            // enough contiguous time remains for the requested chorus.
            if first.is_none()
                && right.is_none()
                && final_chorus
                && left.is_some()
                && lines[range.end..].iter().all(|l| l.words == 0)
                && frames.saturating_sub(start) >= expected
            {
                end = start + expected;
            } else if first.is_none() && (left.is_none() || right.is_none()) {
                continue;
            }
            if end <= start
                || end - start < 2 * RATE
                || end - start > 24 * RATE
                || (end - start) * 4 < words * RATE
            {
                continue;
            }
            let sung = text[range.clone()].join("\n");
            let prompt = if label.is_empty() {
                sung
            } else {
                format!("{label}\n{sung}")
            };
            candidates.push((
                priority,
                Target {
                    lines: range,
                    frames: start..end,
                    lyrics: prompt,
                    final_chorus,
                },
            ));
        }
    }
    candidates.sort_by_key(|(priority, _)| std::cmp::Reverse(*priority));
    let mut picked: Vec<Target> = vec![];
    for (_, target) in candidates {
        if picked
            .iter()
            .all(|a| a.frames.end <= target.frames.start || target.frames.end <= a.frames.start)
        {
            picked.push(target);
        }
        if picked.len() == LIMIT {
            break;
        }
    }
    picked
}

fn improves(before: &Score, after: &Score, range: Range<usize>) -> bool {
    let local = |score: &Score| {
        score.lines[range.clone()]
            .iter()
            .map(|l| l.penalty())
            .sum::<usize>()
    };
    after.penalty() < before.penalty()
        && after.edits <= before.edits
        && after.missing <= before.missing
        && after.repeated <= before.repeated
        && local(after) < local(before)
        && before
            .lines
            .iter()
            .zip(&after.lines)
            .enumerate()
            .all(|(i, (a, b))| {
                b.missing <= a.missing
                    && b.repeated <= a.repeated
                    && (range.contains(&i) || b.penalty() <= a.penalty())
            })
}

// A doubled ending can be fixed without asking the singer to perform the
// whole line again. Only remove a second phrase when the alignment shows
// exactly that many extra words and the two adjacent copies agree.
fn doubled_ending(
    score: &Score,
    heard: &[String],
    centers: &[usize],
    target: &Target,
) -> Option<Range<usize>> {
    if target.lines.len() != 1 || centers.len() != heard.len() {
        return None;
    }
    let row = score.lines.get(target.lines.start)?;
    let n = row.extra;
    let end = row.last? + 1;
    if !(2..=12).contains(&n) || row.repeated < 2 || row.missing != 0 || end - row.first? < 2 * n {
        return None;
    }
    let mid = end - n;
    let matches = heard[mid - n..mid]
        .iter()
        .zip(&heard[mid..end])
        .filter(|(a, b)| a == b)
        .count();
    if matches * 4 < n * 3 || centers[mid] < centers[mid - 1] + RATE / 5 {
        return None;
    }
    let start = centers[mid - 1].midpoint(centers[mid]);
    if start <= target.frames.start || start + RATE > target.frames.end {
        return None;
    }
    Some(start..target.frames.end)
}

pub(in crate::library::jobs) fn run(
    dir: &FsPath,
    p: &Value,
    queue: &Queue,
    mut pcm: Vec<f32>,
    source: bool,
) -> Result<(Vec<f32>, Value), Error> {
    let model = reader(&dir.with_file_name(PACKAGE.folder))?;
    let lyrics = p["lyrics"].as_str().ok_or_else(missing)?;
    queue.lyric_phase.store(1, Ordering::Relaxed);
    let mut reading = model
        .read(&pcm, true)
        .map_err(|e| failed(&format!("Lyric check failed: {e}")))?;
    let mut transcript = reading.text();
    let centers = &reading.centers;
    let mut score = align::compare(lyrics, &transcript);
    let before = json!(score);
    let mut repairs = vec![];
    let targets = plan(lyrics, &score, centers, pcm.len() / 2);
    let final_only = p["repairScope"] == "final";
    let repeats_only = p["repairScope"] == "repeats";
    let heard = align::normalize(&transcript);
    let targets = targets
        .into_iter()
        .map(|t| {
            let ending = doubled_ending(&score, &heard, centers, &t);
            (t, ending)
        })
        .collect::<Vec<_>>();
    for (mut target, ending) in targets {
        if final_only && !target.final_chorus {
            continue;
        }
        if score.lines[target.lines.clone()]
            .iter()
            .all(|row| row.penalty() == 0)
        {
            continue;
        }
        if repeats_only
            && score.lines[target.lines.clone()]
                .iter()
                .all(|l| l.repeated == 0)
        {
            continue;
        }
        let mut params = p.clone();
        let backing = ending.is_some();
        if let Some(range) = ending {
            target.frames = range;
            target.lyrics = "[Instrumental]".into();
            params["prompt"] =
                json!("brief instrumental break, matching accompaniment, steady rhythm");
        }
        params["lyrics"] = json!(target.lyrics);
        params["regionStart"] = json!(target.frames.start as f64 / RATE as f64);
        params["regionEnd"] = json!(target.frames.end as f64 / RATE as f64);
        params["lyricGuide"] = json!("ordered");
        params["strength"] = json!(1.);
        let mut result = json!({"start":params["regionStart"],"end":params["regionEnd"],"firstLine":target.lines.start+1,"lastLine":target.lines.end,"finalChorus":target.final_chorus,"before":score.penalty(),"status":"failed"});
        if backing {
            result["backingOnly"] = json!(true);
        }
        // A complete verbatim chorus can be checked cheaply before
        // running diffusion. Allow one uncertain substitution in a long
        // repeat, but no missing, additional or repeated words.
        if let Some(repeat) = chorus::find(lyrics, &score, &reading.centers, &target) {
            queue.lyric_phase.store(5, Ordering::Relaxed);
            let candidate = repeat.splice(&pcm);
            if let Ok(checked) = model.recheck(&candidate, &reading, repeat.dest.clone()) {
                let text = checked.text();
                let new = align::compare(lyrics, &text);
                let region = &new.lines[target.lines.clone()];
                let acceptable = region.iter().all(|l| l.missing + l.extra + l.repeated == 0)
                    && region.iter().map(|l| l.changed).sum::<usize>()
                        <= usize::from(region.iter().map(|l| l.words).sum::<usize>() >= 12);
                if acceptable && improves(&score, &new, target.lines.clone()) {
                    result["chorusFrom"] = json!(repeat.source.start as f64 / RATE as f64);
                    result["end"] = json!(repeat.dest.end as f64 / RATE as f64);
                    result["after"] = json!(new.penalty());
                    result["status"] = json!("accepted");
                    reading = checked;
                    score = new;
                    transcript = text;
                    pcm = candidate;
                    repairs.push(result);
                    continue;
                }
            }
        }
        queue.decoded_percent.store(0, Ordering::Relaxed);
        queue.lyric_phase.store(4, Ordering::Relaxed);
        match ace::repaint(dir, pcm.clone(), params, &queue.decoded_percent) {
            Ok(candidate) => {
                queue.lyric_phase.store(5, Ordering::Relaxed);
                if let Ok(checked) = model.recheck(&candidate, &reading, target.frames) {
                    let text = checked.text();
                    let new = align::compare(lyrics, &text);
                    result["after"] = json!(new.penalty());
                    if (!backing || new.extra < score.extra)
                        && (!(backing || repeats_only) || new.repeated < score.repeated)
                        && improves(&score, &new, target.lines)
                    {
                        reading = checked;
                        score = new;
                        pcm = candidate;
                        transcript = text;
                        result["status"] = json!("accepted");
                    } else {
                        result["status"] = json!("rejected");
                    }
                }
            }
            Err(_) => tracing::warn!("ACE-Step lyric repaint failed, keeping prior audio"),
        }
        let failed = result["status"] == "failed";
        repairs.push(result);
        if failed {
            break;
        }
    }
    let report = json!({"before":before,"finalOnly":final_only,"repeatsOnly":repeats_only,"source":source,"selected":0,"retryFailed":false,"repairs":repairs,"transcript":transcript,
        "takes":[{"guide":p["lyricGuide"].as_str().unwrap_or("ordered"),"timing":p["lyricTiming"].as_f64().unwrap_or(0.),"score":score,"penalty":score.penalty()}]});
    Ok((pcm, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chorus_priority_and_duplicate_line_ownership() {
        let lyrics="[Verse]\nOver the hill\nWait here with me\n[Chorus]\nCarry the flame\nAll the way home\n[Bridge]\nInto the light\n[Final Chorus]\nCarry the flame\nAll the way home";
        let heard="over the hill wait here with me wait here with me carry the flame all the way home into the light carry the flame way home";
        let score = align::compare(lyrics, heard);
        assert_eq!(score.lines[1].penalty(), 0);
        assert_eq!(score.lines[2].extra, 4);
        assert_eq!(score.lines[2].repeated, 4);
        let centers = (1..=align::normalize(heard).len())
            .map(|i| RATE * i)
            .collect::<Vec<_>>();
        let attempts = plan(lyrics, &score, &centers, 35 * RATE);
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].final_chorus);
        assert_eq!(attempts[0].lines, 9..11);
        assert_eq!(
            attempts[0].lyrics,
            "[Final Chorus]\nCarry the flame\nAll the way home"
        );
        assert_eq!(attempts[1].lines, 2..3);
        assert!(attempts[1].frames.contains(&(4 * RATE)));
        assert!(attempts[1].frames.contains(&(11 * RATE)));
        assert!(attempts[1].frames.end < attempts[0].frames.start);
        assert!(attempts[0].frames.end <= 35 * RATE);
    }

    #[test]
    fn missing_final_chorus_requires_an_anchor_and_room() {
        let lyrics = "[Verse]\nBlue skies turn to gold\n[Chorus]\nOver the hill\nInto the night";
        let score = align::compare(lyrics, "blue skies turn to gold");
        let centers = [1, 2, 3, 4, 5].map(|i| i * RATE);
        // An almost empty transcript is too weak for an automatic edit.
        assert!(plan(lyrics, &score, &centers, 17 * RATE).is_empty());
        let lyrics="First light of morning\n[Verse]\nBlue skies turn to gold\n[Chorus]\nOver the hill\nInto the night";
        let score = align::compare(lyrics, "first light of morning blue skies turn to gold");
        let centers = (1..=9).map(|i| i * RATE).collect::<Vec<_>>();
        assert!(plan(lyrics, &score, &centers, 10 * RATE).is_empty());
        assert!(plan(lyrics, &score, &[], 23 * RATE).is_empty());
        let targets = plan(lyrics, &score, &centers, 23 * RATE);
        assert_eq!(targets.len(), 1);
        assert!(targets[0].final_chorus && targets[0].frames.start > 9 * RATE);
        assert_eq!(targets[0].frames.len(), 6 * RATE);
    }

    #[test]
    fn isolate_only_the_second_copy_when_a_phrase_is_doubled() {
        let lyrics = "Someone on the street below\nIs folding up a chair";
        let transcript =
            "Someone on the street below is folding up the chairs folding up the chair";
        let heard = align::normalize(transcript);
        let score = align::compare(lyrics, transcript);
        let centers = (1..=14).map(|i| i * RATE).collect::<Vec<_>>();
        let targets = plan(lyrics, &score, &centers, 18 * RATE);
        let target = &targets[0];
        assert_eq!(target.lines, 1..2);
        let region = doubled_ending(&score, &heard, &centers, target).unwrap();
        assert_eq!(region.start, 10 * RATE + RATE / 2);
        assert!(region.end > 14 * RATE);
        let requested = align::compare(&transcript.replace("below is", "below\nis"), transcript);
        assert!(doubled_ending(&requested, &heard, &centers, target).is_none());
        let different = align::normalize(
            "someone on the street below is folding up a chair while the world sleeps",
        );
        assert!(doubled_ending(&score, &different, &centers, target).is_none());
        let mut close = centers.clone();
        close[10] = close[9] + RATE / 20;
        assert!(doubled_ending(&score, &heard, &close, target).is_none());
    }
    #[test]
    fn clean_sections_are_untouched_and_work_is_bounded() {
        let lyrics = "Blue skies fill the valley\n".repeat(14);
        let good = align::compare(&lyrics, &lyrics);
        let centers = (1..=70).map(|i| i * RATE).collect::<Vec<_>>();
        assert!(plan(&lyrics, &good, &centers, 75 * RATE).is_empty());
        let bad = align::compare(&lyrics, &lyrics.replace("Blue", "Gray"));
        let edits = plan(&lyrics, &bad, &centers, 75 * RATE);
        assert_eq!(edits.len(), LIMIT);
        for (i, e) in edits.iter().enumerate() {
            assert!(e.frames.len() <= 24 * RATE);
            for other in &edits[..i] {
                assert!(e.frames.start >= other.frames.end || e.frames.end <= other.frames.start);
            }
        }
    }

    #[test]
    fn reject_ties_new_repeats_and_regressions_outside_edit() {
        let sheet = "the first line\nall the words we sing tonight\na last goodbye";
        let original = align::compare(sheet, "the first line tonight a last goodbye");
        let check = |s| improves(&original, &align::compare(sheet, s), 1..2);
        assert!(check(sheet));
        assert!(!improves(&original, &original, 1..2));
        assert!(!check(
            "the first line all the words all the words we sing tonight a last goodbye"
        ));
        assert!(!check(
            "the first line all the words we sing tonight a goodbye"
        ));
        assert!(!improves(&original, &align::compare(sheet, sheet), 0..1));
    }
}

#[cfg(test)]
#[test]
fn repair_scope_needs_a_chorus_heading() {
    let task = registry::task(ace::REPAIR, ace::ID).unwrap();
    for scope in ["final", "unknown"] {
        assert!(task
            .validate(&json!({"lyrics":"A new day","repairScope":scope}))
            .is_err());
    }
    for label in ["Chorus 2", "Final Chorus", "Chorus", "Last Chorus"] {
        let lyrics = format!("[Verse]\nA new day\n[{label}]\nLight the way");
        assert!(task
            .validate(&json!({"lyrics":lyrics,"repairScope":"final"}))
            .is_ok());
    }
}
