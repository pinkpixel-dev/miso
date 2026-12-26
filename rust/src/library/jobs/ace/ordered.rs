//! Place each occurrence of a sung word on the timeline. Tokenizer offsets
//! are UTF-8 byte indices in the full formatted input, including its prefix.
use super::lyrics::Timing;
use std::ops::Range;

struct Word {
    bytes: Range<usize>,
    center: f32,
}

fn unspaced(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7af | 0x20000..=0x323af)
}

fn words(line: &str, start: usize, cursor: &mut f32, out: &mut Vec<Word>) {
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !c.is_alphanumeric() {
            continue;
        }
        let mut count = 1;
        let mut end = i + c.len_utf8();
        if !unspaced(c) {
            while let Some(&(j, next)) = chars.peek() {
                if unspaced(next) || !(next.is_alphanumeric() || matches!(next, '\'' | '’' | '-'))
                {
                    break;
                }
                count += usize::from(next.is_alphanumeric());
                end = j + next.len_utf8();
                chars.next();
            }
        }
        // A short function word still gets a distinct time slot. Avoid
        // letting a long spelling stretch an entire phrase out of rhythm.
        let weight = 0.58 + 0.11 * count.min(9) as f32;
        out.push(Word {
            bytes: start + i..start + end,
            center: *cursor + weight * 0.5,
        });
        *cursor += weight;
    }
}

pub fn plan(
    lyrics: &str,
    offset: usize,
    tokens: &[(usize, usize)],
    span: Range<usize>,
    strength: f32,
) -> Option<Timing> {
    if span.is_empty() {
        return None;
    }
    let mut byte = offset;
    let mut cursor = 0.;
    let mut lines = 0;
    let mut events = Vec::new();
    let mut last_chorus = None;
    for raw in lyrics.split_inclusive('\n') {
        let line = raw.trim();
        let start = byte + raw.len() - raw.trim_start().len();
        byte += raw.len();
        if line.starts_with('[') && line.ends_with(']') {
            if super::chorus(line) {
                last_chorus = Some(cursor);
            }
            let cue = line.to_ascii_lowercase();
            if matches!(
                cue.as_str(),
                "[instrumental]" | "[break]" | "[instrumental break]" | "[solo]" | "[interlude]"
            ) {
                cursor += 9.;
            } else if !events.is_empty() {
                cursor += 1.;
            }
            continue;
        }
        let before = events.len();
        words(line, start, &mut cursor, &mut events);
        if events.len() > before {
            cursor += 1.35;
            lines += 1;
        }
    }
    if events.len() < 2 {
        return None;
    }
    let centers = tokens
        .iter()
        .map(|&(a, b)| {
            let i = events.partition_point(|w| w.bytes.end <= a);
            let word = events.get(i)?;
            (word.bytes.start < b && a < b).then_some(word.center / cursor)
        })
        .collect();
    // Width is in phrases, not a fixed percentage of the whole track.
    // Short lyrics need more flexibility and long songs need a bounded
    // neighborhood to disambiguate repeated sections.
    let width = (0.96 / lines as f32).min(0.16).max(3.0 / cursor).min(0.22);
    // Give the closing chorus up to 25% more phrasing room from the
    // instrumental tail without moving earlier lines or shortening a take.
    let ending = last_chorus
        .map(|at| at / cursor)
        .filter(|&at| span.len() >= 45 * 25 && (0.5..1.).contains(&at));
    Some(Timing::ordered(centers, span, strength, width, ending))
}

#[cfg(test)]
mod tests {
    use super::*;
    use candle_core::Device;

    #[test]
    fn repeated_choruses_get_distinct_slots_and_prior_words_fade() {
        let lyrics = "[Chorus]\nCome to me\n[Verse]\nRest here\n[Chorus]\nCome to me";
        let mut offsets = vec![(0, 8)];
        for (i, word) in lyrics
            .match_indices("Come")
            .chain(lyrics.match_indices("me\n"))
            .chain(lyrics.match_indices("to"))
        {
            offsets.push((i, i + word.len()));
        }
        offsets.sort();
        let plan = plan(lyrics, 0, &offsets, 0..3750, 1.).unwrap();
        let guide = plan
            .bias(1875, &vec![0.; offsets.len()], &Device::Cpu)
            .unwrap()
            .to_vec2::<f32>()
            .unwrap();
        let max = |i: usize| {
            guide
                .iter()
                .enumerate()
                .max_by(|a, b| a.1[i].total_cmp(&b.1[i]))
                .unwrap()
                .0
        };
        assert!(guide.iter().all(|r| r[0] == 0.));
        let first = max(1);
        let last = max(4);
        assert!(first < max(2) && max(2) < max(3));
        assert!(last > first + 800);
        assert!(guide[last][4] > 1. && guide[last][1] < -4.);
        // The leading edge permits more look-ahead than the trailing
        // edge permits looking back. Both must favor the correct copy.
        assert!(guide[first][1] - guide[first][4] > 2.5);
        assert!(guide[first][4] > guide[last][1]);
    }

    #[test]
    fn full_song_keeps_successive_occurrences_distinct() {
        let text = "Every word is here\n".repeat(40);
        let offsets = text
            .match_indices("word")
            .map(|(i, s)| (i, i + s.len()))
            .collect::<Vec<_>>();
        let guide = plan(&text, 0, &offsets, 0..7500, 1.)
            .unwrap()
            .bias(3750, &[0.; 40], &Device::Cpu)
            .unwrap()
            .to_vec2::<f32>()
            .unwrap();
        let mut previous = 0;
        for j in 0..40 {
            let peak = guide
                .iter()
                .enumerate()
                .max_by(|a, b| a.1[j].total_cmp(&b.1[j]))
                .unwrap()
                .0;
            assert!(peak > previous);
            if j >= 4 {
                assert!(guide[peak][j - 4] < -4.);
            }
            previous = peak;
        }
    }
    #[test]
    fn split_tokens_share_an_anchor_and_unicode_words_advance() {
        let text = "Don't go 海边";
        let tokens = [(0, 3), (3, 5), (5, 8), (9, 12), (12, 15)];
        let plan = plan(text, 0, &tokens, 0..500, 1.).unwrap();
        let bias = plan
            .bias(250, &[0.; 5], &Device::Cpu)
            .unwrap()
            .to_vec2::<f32>()
            .unwrap();
        assert!(bias.iter().all(|row| row[0] == row[1]));
        let peak = |i: usize| {
            bias.iter()
                .enumerate()
                .max_by(|a, b| a.1[i].total_cmp(&b.1[i]))
                .unwrap()
                .0
        };
        assert!(peak(1) < peak(2) && peak(2) < peak(3) && peak(3) < peak(4));
    }
}

#[cfg(test)]
#[test]
fn final_chorus_uses_outro_room_without_shifting_the_verse() {
    use candle_core::Device;
    let text = format!(
        "{}[Chorus]\nStay with me\nUntil tomorrow\n",
        "Come on home tonight\n".repeat(18)
    );
    let offsets = [(0, 4), (text.find("tomorrow").unwrap(), text.len() - 1)];
    let rows = |s: &str| {
        plan(s, 0, &offsets, 0..3750, 1.)
            .unwrap()
            .bias(1875, &[0., 0.], &Device::Cpu)
            .unwrap()
            .to_vec2::<f32>()
            .unwrap()
    };
    let old = rows(&text.replace("[Chorus]", "[Bridge]"));
    let new = rows(&text);
    assert_eq!(new[..1300], old[..1300]);
    let peak = |rows: &[Vec<f32>]| {
        rows.iter()
            .enumerate()
            .max_by(|a, b| a.1[1].total_cmp(&b.1[1]))
            .unwrap()
            .0
    };
    assert!(peak(&new) > peak(&old));
    assert!(new.last().unwrap()[1] < old.last().unwrap()[1]);
}
