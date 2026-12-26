// Monophonic pitch estimation for the local WAV transcription option.
// No inference server, model files or network calls are involved.
use super::*;
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path as FsPath};

const RATE: u32 = 8000;
const HOP: usize = 80; // 10 ms
const WINDOW: usize = 400;
const MAX_LAG: usize = 128;
const COMPARE: usize = WINDOW - MAX_LAG;

// YIN cumulative mean normalized difference, first reliable minimum and
// parabolic refinement. Silence and unstable windows are left unvoiced.
fn pitch(frame: &[f32; WINDOW]) -> Option<u8> {
    let power = frame.iter().map(|v| v * v).sum::<f32>() / WINDOW as f32;
    if power < 0.000025 {
        return None;
    }
    let mut diff = [1_f32; MAX_LAG + 1];
    let mut total = 0.;
    for lag in 1..=MAX_LAG {
        let mut d = 0.;
        for i in 0..COMPARE {
            let x = frame[i] - frame[i + lag];
            d += x * x;
        }
        total += d;
        if total > 0. {
            diff[lag] = d * lag as f32 / total;
        }
        if lag < 6 {
            continue;
        }
        let [a, b, c] = [diff[lag - 2], diff[lag - 1], diff[lag]];
        if b < 0.14 && b < a && b <= c {
            let refined = (lag - 1) as f32 + 0.5 * (a - c) / (a - 2. * b + c);
            let hz = RATE as f32 / refined;
            if (65.0..=1500.).contains(&hz) {
                return Some((69. + 12. * (hz / 440.).log2()).round() as u8);
            }
        }
    }
    None
}

struct Note {
    pitch: u8,
    start: u32,
    end: u32,
}

fn detect(mut wav: decode::Wave) -> Result<Vec<Note>, Error> {
    let mut frame = [0.; WINDOW];
    let mut channels = [0.; 4];
    let mut notes = Vec::new();
    let mut previous = None;
    let mut start = 0;
    let mut filled = 0;
    let mut offset = 0;
    for _ in 0..wav.frames {
        wav.frame(&mut channels)?;
        frame[filled] = channels[..wav.channels].iter().sum::<f32>() / wav.channels as f32;
        filled += 1;
        if filled < WINDOW {
            continue;
        }
        let current = pitch(&frame);
        let time = if offset == 0 { 0 } else { offset + 25 };
        if previous != current {
            if let Some(note) = previous.filter(|_| time - start >= 50) {
                notes.push(Note {
                    pitch: note,
                    start,
                    end: time,
                });
            }
            start = time;
            previous = current;
        }
        offset += 10;
        frame.copy_within(HOP.., 0);
        filled -= HOP;
    }
    let end = (u64::from(wav.frames) * 1000 / u64::from(RATE)) as u32;
    if let Some(note) = previous.filter(|_| end - start >= 50) {
        notes.push(Note {
            pitch: note,
            start,
            end,
        })
    }
    Ok(notes)
}

fn delta(track: &mut Vec<u8>, ticks: u32) {
    for shift in [21, 14, 7] {
        if ticks >> shift != 0 {
            track.push(((ticks >> shift) as u8 & 0x7f) | 0x80);
        }
    }
    track.push((ticks & 0x7f) as u8);
}

// Format 0, 500 ticks per quarter at 120 bpm gives one tick per millisecond.
fn encode(notes: &[Note]) -> Vec<u8> {
    let mut data = b"MThd\0\0\0\x06\0\0\0\x01\x01\xf4MTrk".to_vec();
    let mut track = vec![0, 0xff, 0x51, 3, 0x07, 0xa1, 0x20];
    let mut last = 0;
    for note in notes {
        delta(&mut track, note.start - last);
        track.extend_from_slice(&[0x90, note.pitch, 90]);
        delta(&mut track, note.end - note.start);
        track.extend_from_slice(&[0x80, note.pitch, 0]);
        last = note.end;
    }
    track.extend_from_slice(&[0, 0xff, 0x2f, 0]);
    data.extend_from_slice(&(track.len() as u32).to_be_bytes());
    data.extend(track);
    data
}

pub(super) fn transcribe(db: &mut Connection, root: &FsPath, job: &Value) -> Result<(), Error> {
    let p = text(job, "projectId")?;
    let id = text(job, "id")?;
    let source = job["inputs"]
        .as_array()
        .and_then(|items| items.iter().find(|v| v["role"] == "source"))
        .ok_or_else(missing)?;
    let a = text(source, "assetId")?;
    let item = one_asset(db, &p, &a)?;
    let path = storage::file(root, &p, &a, "wav")?;
    if db.execute("UPDATE jobs SET state='running',updated_at=datetime('now') WHERE id=? AND state='staging'",[id]).map_err(internal)?!=1{return Err(missing())}
    let converted = storage::stage(root, &p)?;
    stage::convert(&path, &converted, Some(RATE), false)?;
    let notes = detect(decode::Wave::open(converted.path())?)?;
    if notes.is_empty() {
        return Err(bad(
            "No stable pitch detected. Try a clear recording with one note at a time.",
        ));
    }
    let bytes = encode(&notes);
    let mut temp = storage::stage(root, &p)?;
    temp.write_all(&bytes).map_err(storage::io_error)?;
    temp.as_file().sync_all().map_err(storage::io_error)?;
    let duration = notes.last().map(|n| f64::from(n.end) / 1000.);
    let events=notes.iter().map(|n|json!({"pitch":n.pitch,"start":f64::from(n.start)/1000.,"end":f64::from(n.end)/1000.,"instrument":""})).collect();
    let name = job["title"]
        .as_str()
        .unwrap_or(item["label"].as_str().unwrap_or("Transcription"))
        .to_owned();
    let output = results::Transcription {
        name,
        events,
        duration,
        midi: vec![(
            temp,
            bytes.len() as u64,
            format!("{:x}", Sha256::digest(&bytes)),
        )],
    };
    results::save_midi(db, root, job, &item, output)
}
