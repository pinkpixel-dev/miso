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

// Attention sometimes aligns an isolated first token with the rest
// before its line. Only borrow room for a missing line, never past the
// second word, and require the neighboring line to survive rechecking.
pub(super) fn next_anchor(
    score: &Score,
    centers: &[usize],
    from: usize,
    missing: bool,
) -> Option<usize> {
    let row = score.lines[from..].iter().find(|l| l.first.is_some())?;
    let j = row.first?;
    let first = centers[j];
    if missing && row.last? > j && centers[j + 1] > first + RATE * 5 / 2 {
        return Some((centers[j + 1] - RATE).min(first + 4 * RATE));
    }
    Some(first)
}

#[cfg(test)]
fn plan(lyrics: &str, score: &Score, centers: &[usize], frames: usize) -> Vec<Target> {
    scoped_plan(lyrics, score, centers, frames, "whole")
}

// Work within section boundaries. Keep short choruses intact. Else repaint
// the problematic line and add a neighbor when an omission has no anchor.
fn scoped_plan(
    lyrics: &str,
    score: &Score,
    centers: &[usize],
    frames: usize,
    scope: &str,
) -> Vec<Target> {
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
            if line.penalty() == 0
                // Do not spend another diffusion pass on a possible
                // homophone when the song has clear gaps or repetitions.
                || (scope=="whole" && score.missing+score.repeated>0
                    && line.missing+line.repeated+line.extra==0)
                || (scope == "quick" && line.missing + line.extra + line.repeated == 0)
                || (scope == "repeats" && line.repeated == 0)
                || (scope == "final" && !final_chorus)
                || (scope == "missing" && line.missing == 0)
                || (scope == "verse" && (line.missing != line.words || ace::chorus(label)))
            {
                continue;
            }
            let mut range = bad..bad + 1;
            if ace::chorus(label)
                && group.len() <= 5
                && lines[group.clone()].iter().map(|l| l.words).sum::<usize>() <= 35
            {
                range = group.clone();
            } else if line.first.is_none() || line.words < 4 {
                // Prefer a suspect neighbor to a clean preceding line.
                if bad + 1 < group.end
                    && (bad == group.start || lines[bad + 1].penalty() > lines[bad - 1].penalty())
                {
                    range.end += 1;
                } else if bad > group.start {
                    range.start -= 1;
                } else if range.end < group.end {
                    range.end += 1;
                }
            }
            let rows = &lines[range.clone()];
            let words = rows.iter().map(|l| l.words).sum::<usize>();
            let priority = (
                rows.iter().any(|l| l.missing + l.repeated > 0),
                final_chorus,
                rows.iter().any(|l| l.repeated > 0),
                rows.iter().map(|l| l.penalty()).sum::<usize>(),
            );
            let left = lines[..range.start]
                .iter()
                .rev()
                .find_map(|l| l.last)
                .map(|i| centers[i]);
            let right = next_anchor(score, centers, range.end, rows[0].first.is_none());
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
        if scope != "quick" && picked.len() == LIMIT {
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
    // Whisper can change one substitution far from the splice in the
    // same recognition window, even though that audio is untouched.
    let mut remote_changes = 0;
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
                if b.missing > a.missing || b.repeated > a.repeated {
                    return false;
                }
                if range.contains(&i) || b.penalty() <= a.penalty() {
                    return true;
                }
                remote_changes += b.changed.saturating_sub(a.changed);
                (i + 2 < range.start || i >= range.end + 2)
                    && b.extra <= a.extra
                    && remote_changes <= 1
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

// A short chorus is normally planned as one unit. Narrow it to the
// doubled ending only when there is no other omission or repeat in it.
fn isolate_ending(
    score: &Score,
    heard: &[String],
    centers: &[usize],
    target: &mut Target,
) -> Option<Range<usize>> {
    if target.lines.len() == 1 {
        return doubled_ending(score, heard, centers, target);
    }
    let mut bad = target.lines.clone().filter(|&i| {
        let l = &score.lines[i];
        l.missing + l.extra + l.repeated > 0
    });
    let i = bad.next()?;
    if bad.next().is_some() {
        return None;
    }
    let last = centers[score.lines[i].last?];
    let mut end = target.frames.end.min(last + RATE * 5 / 4);
    if let Some(next) = next_anchor(score, centers, i + 1, false) {
        end = end.min(next.saturating_sub(RATE / 3));
    }
    if end <= last + RATE / 5 {
        return None;
    }
    let single = Target {
        lines: i..i + 1,
        frames: target.frames.start..end,
        lyrics: String::new(),
        final_chorus: target.final_chorus,
    };
    let span = doubled_ending(score, heard, centers, &single)?;
    *target = single;
    Some(span)
}

pub(in crate::library::jobs) fn run(
    dir: &FsPath,
    p: &Value,
    queue: &Queue,
    mut pcm: Vec<f32>,
    session: Option<ace::Session<'_>>,
    alternate: Option<Vec<f32>>,
) -> Result<(Vec<f32>, Value), Error> {
    let source = session.is_none();
    let mut session = session.unwrap_or_else(|| ace::Session::new(dir));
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
    let scope = match p["lyricCheck"].as_str() {
        Some(mode @ ("quick" | "verse")) => mode,
        _ => p["repairScope"].as_str().unwrap_or("whole"),
    };
    let quick = scope == "quick";
    let missing_only = scope == "missing";
    let final_only = scope == "final";
    let repeats_only = scope == "repeats";
    let heard = align::normalize(&transcript);
    // Capture all word positions before accepted edits change transcript
    // indices. Every candidate stays on the source PCM timeline.
    let planned = scoped_plan(lyrics, &score, centers, pcm.len() / 2, scope);
    let needs_alternate = planned
        .iter()
        .any(|t| score.lines[t.lines.clone()].iter().any(|l| l.missing > 0));
    let donor = alternate
        .filter(|_| needs_alternate)
        .map(|pcm| recovery::Alternate::read(&model, lyrics, pcm))
        .transpose()
        .map_err(|e| failed(&format!("Alternate lyric check failed: {e}")))?;
    let mut targets = planned
        .into_iter()
        .map(|mut t| {
            let ending = isolate_ending(&score, &heard, centers, &mut t);
            let copy = chorus::missing_line(lyrics, &score, centers, &t)
                .map(|(line, r)| (Some(line), r))
                .or_else(|| chorus::find(lyrics, &score, centers, &t).map(|r| (None, r)));
            let passage = donor.as_ref().and_then(|d| d.locate(&t, &score, centers));
            let reduced = scope == "whole" && recovery::reduced_phrase(&score, &heard, &t);
            (t, ending, copy, passage, reduced)
        })
        .collect::<Vec<_>>();
    targets.sort_by_key(|(_, ending, copy, passage, _)| {
        ending.is_none() && copy.is_none() && passage.is_none()
    });
    let mut accepted: Vec<Range<usize>> = vec![];
    for (mut target, ending, copy, passage, reduced) in targets {
        if repairs.len() == LIMIT {
            break;
        }
        let rows = &score.lines[target.lines.clone()];
        let untouched = |span: &Range<usize>| {
            accepted
                .iter()
                .all(|r| r.end <= span.start || span.end <= r.start)
        };
        if rows.iter().all(|l| l.penalty() == 0)
            || (repeats_only && rows.iter().all(|l| l.repeated == 0))
            || (missing_only && rows.iter().all(|l| l.missing == 0))
            || !untouched(&target.frames)
        {
            continue;
        }
        let copy = copy.filter(|(_, r)| untouched(&r.dest) && untouched(&r.source));
        let started = std::time::Instant::now();
        let fresh = scope == "verse" && recovery::can_render(&target);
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
        for attempt in ["local", "alternate", "generate"] {
            if attempt == "generate" && (quick || reduced) {
                break;
            }
            let mut span = target.frames.clone();
            let mut lines = target.lines.clone();
            let (candidate, method) = if attempt == "alternate" {
                let Some((r, d)) = passage.as_ref().zip(donor.as_ref()) else {
                    continue;
                };
                span = r.dest.clone();
                (r.splice(&pcm, &d.pcm), "alternate")
            } else if attempt == "generate" {
                queue.decoded_percent.store(0, Ordering::Relaxed);
                queue.lyric_phase.store(4, Ordering::Relaxed);
                let generated = if fresh {
                    recovery::render(
                        &mut session,
                        &pcm,
                        &target,
                        params.clone(),
                        &queue.decoded_percent,
                    )
                } else {
                    ace::repaint(
                        &mut session,
                        pcm.clone(),
                        params.clone(),
                        &queue.decoded_percent,
                    )
                };
                let Ok(candidate) = generated else {
                    result["status"] = json!("failed");
                    tracing::warn!("ACE-Step lyric repaint failed, keeping prior audio");
                    break;
                };
                (candidate, if fresh { "retake" } else { "repaint" })
            } else if let Some((line, r)) = &copy {
                span = r.dest.clone();
                if let Some(i) = *line {
                    lines = i..i + 1;
                }
                (r.splice(&pcm), "reuse")
            } else if backing {
                let Some(candidate) = cleanup::suppress(&pcm, span.clone()) else {
                    continue;
                };
                (candidate, "center")
            } else {
                continue;
            };
            result["method"] = json!(method);
            result["start"] = json!(span.start as f64 / RATE as f64);
            result["end"] = json!(span.end as f64 / RATE as f64);
            result["firstLine"] = json!(lines.start + 1);
            result["lastLine"] = json!(lines.end);
            queue.lyric_phase.store(5, Ordering::Relaxed);
            let Ok(checked) = model.recheck(&candidate, &reading, span.clone()) else {
                result["status"] = json!("failed");
                break;
            };
            let text = checked.text();
            let new = align::compare(lyrics, &text);
            let region = &new.lines[lines.clone()];
            let valid = (!backing || new.extra < score.extra)
                && (!(backing || repeats_only) || new.repeated < score.repeated)
                && (!(missing_only || scope == "verse" || method == "alternate")
                    || region.iter().map(|l| l.missing).sum::<usize>()
                        < score.lines[lines.clone()]
                            .iter()
                            .map(|l| l.missing)
                            .sum::<usize>())
                && (!matches!(method, "reuse" | "alternate") || recovery::complete(region));
            result["after"] = json!(new.penalty());
            result["status"] = json!("rejected");
            if valid && improves(&score, &new, lines) {
                if let Some(r) = passage.as_ref().filter(|_| method == "alternate") {
                    result["alternateFrom"] = json!(r.source.start as f64 / RATE as f64);
                }
                if let Some((line, r)) = copy.as_ref().filter(|_| method == "reuse") {
                    result[if line.is_some() {
                        "lineFrom"
                    } else {
                        "chorusFrom"
                    }] = json!(r.source.start as f64 / RATE as f64);
                }
                result["status"] = json!("accepted");
                accepted.push(span);
                reading = checked;
                score = new;
                transcript = text;
                pcm = candidate;
                break;
            }
        }
        if result["method"].is_null() && (quick || reduced) {
            continue;
        }
        result["elapsedMs"] = json!(started.elapsed().as_millis());
        let failed = result["status"] == "failed";
        repairs.push(result);
        if failed {
            break;
        }
    }
    let report = json!({"before":before,"verseOnly":scope=="verse","quick":quick,"missingOnly":missing_only,"finalOnly":final_only,"repeatsOnly":repeats_only,"source":source,"selected":0,"retryFailed":false,"repairs":repairs,"transcript":transcript,
        "takes":[{"guide":p["lyricGuide"].as_str().unwrap_or("ordered"),"timing":p["lyricTiming"].as_f64().unwrap_or(0.),"score":score,"penalty":score.penalty()}]});
    Ok((pcm, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_only_one_distant_substitution_and_no_new_omissions() {
        let sheet = "leave the light on\ntoday\nin the sky\ntomorrow\nnight comes slowly";
        let before = align::compare(
            sheet,
            "leave on today in the sky tomorrow night comes slowly",
        );
        let better = |s: &str| improves(&before, &align::compare(sheet, s), 0..1);
        assert!(better(&sheet.replace("night", "light")));
        assert!(!better(&sheet.replace("today", "again")));
        assert!(!better(&sheet.replace("night comes", "light goes")));
        assert!(!better(&sheet.replace("night ", "")));
        assert!(!better(&sheet.replace("night", "night light")));
    }

    #[test]
    fn only_borrow_time_for_missing_words_before_isolated_onsets() {
        let text = "sing along\nup here\nyes";
        let score = align::compare(text, "sing along up here yes");
        let ts = [1, 2, 3, 7, 8].map(|i| i * RATE);
        assert_eq!(next_anchor(&score, &ts, 1, true), Some(6 * RATE));
        assert_eq!(next_anchor(&score, &ts, 1, false), Some(3 * RATE));
        assert_eq!(next_anchor(&score, &ts, 2, true), Some(8 * RATE));
        let ts = [1, 2, 3, 5, 8].map(|i| i * RATE);
        assert_eq!(next_anchor(&score, &ts, 1, true), Some(3 * RATE));
    }

    #[test]
    fn verse_mode_skips_choruses_and_auto_prioritizes_omissions() {
        let lyrics="[Verse]\nHere comes the day\nBright morning sun\nLights up the bay\n[Chorus]\nSing along now\nCome along home\n[Outro]\nWe can start again";
        let heard = "here comes the day lights up the bay come along home we can wait again";
        let score = align::compare(lyrics, heard);
        let ts = [1, 2, 3, 4, 9, 10, 11, 12, 17, 18, 19, 22, 23, 24, 25].map(|i| i * RATE);
        let targets = scoped_plan(lyrics, &score, &ts, 28 * RATE, "verse");
        assert_eq!(targets.len(), 1);
        assert!(targets[0].lines.contains(&2));
        assert!(!targets[0].final_chorus);
        let auto = plan(lyrics, &score, &ts, 28 * RATE);
        assert!(auto.iter().any(|t| t.final_chorus));
        assert!(auto.iter().all(|t| !t.lines.contains(&8)));
        let task = registry::task(ace::TASK, ace::ID).unwrap();
        let params = task
            .validate(&json!({"lyrics":lyrics,"prompt":"folk","lyricCheck":"verse"}))
            .unwrap();
        assert!(enabled(&params));
    }

    #[test]
    fn quick_and_missing_modes_validate_and_filter_candidates() {
        let task = registry::task(ace::REPAIR, ace::ID).unwrap();
        for scope in ["quick", "missing", "verse"] {
            assert!(task
                .validate(&json!({"lyrics":"A new day","repairScope":scope}))
                .is_ok());
        }
        let p = json!({"lyricCheck":"quick","language":"fr","lyrics":"Bonjour"});
        assert!(enabled(&p));
        assert!(validate(&p).is_err());
        let lyrics = "One two three four\nFive six seven eight\nWe walked all night";
        let score = align::compare(
            lyrics,
            "one two three four four five six seven eight we walked night",
        );
        let ts = (1..=12).map(|i| i * RATE).collect::<Vec<_>>();
        let targets = scoped_plan(lyrics, &score, &ts, 15 * RATE, "missing");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].lines, 2..3);
    }

    #[test]
    #[ignore = "requires MISO_WHISPER_DIR, MISO_WHISPER_LYRICS and stereo 48 kHz PCM16 MISO_WHISPER_WAV"]
    fn quick_repair_checkpoint_preserves_untouched_audio() {
        let dir = std::path::PathBuf::from(std::env::var_os("MISO_WHISPER_DIR").unwrap());
        let lyrics =
            std::fs::read_to_string(std::env::var_os("MISO_WHISPER_LYRICS").unwrap()).unwrap();
        let mut wav =
            hound::WavReader::open(std::env::var_os("MISO_WHISPER_WAV").unwrap()).unwrap();
        assert_eq!((wav.spec().channels, wav.spec().sample_rate), (2, 48000));
        let pcm: Vec<_> = wav
            .samples::<i16>()
            .map(|v| v.unwrap() as f32 / 32768.)
            .collect();
        let params = json!({"lyrics":lyrics,"repairScope":"quick"});
        let (out, report) = run(
            &dir.with_file_name("unused"),
            &params,
            &Queue::default(),
            pcm.clone(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(out.len(), pcm.len());
        let mut touched = vec![false; pcm.len() / 2];
        for edit in report["repairs"].as_array().unwrap() {
            assert_ne!(edit["method"], "repaint");
            assert_ne!(edit["status"], "failed");
            if edit["status"] == "accepted" {
                let index =
                    |key: &str| (edit[key].as_f64().unwrap() * RATE as f64).round() as usize;
                touched[index("start")..index("end")].fill(true);
            }
        }
        for (i, changed) in touched.iter().enumerate() {
            if !changed {
                assert_eq!(pcm[2 * i..2 * i + 2], out[2 * i..2 * i + 2]);
            }
        }
        println!("Report {report}");
    }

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
    fn isolate_extra_ending_inside_a_chorus_without_touching_the_next_line() {
        let lyrics = "[Final Chorus]\nCarry us home tonight\nOut across the sea";
        let transcript = "carry us home tonight home tonight out across the sea";
        let heard = align::normalize(transcript);
        let score = align::compare(lyrics, transcript);
        let ts = (1..=10).map(|i| i * RATE).collect::<Vec<_>>();
        let mut target = scoped_plan(lyrics, &score, &ts, 15 * RATE, "quick").remove(0);
        assert!(target.final_chorus);
        let span = isolate_ending(&score, &heard, &ts, &mut target).unwrap();
        assert_eq!(target.lines, 1..2);
        assert_eq!(span.start, 4 * RATE + RATE / 2);
        assert!(span.end > 6 * RATE && span.end < 7 * RATE);
        let score = align::compare(lyrics, "carry us home today out across the sea");
        assert!(scoped_plan(lyrics, &score, &ts[..8], 15 * RATE, "quick").is_empty());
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
