use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use media::{NewAudio, Publication};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, Write},
    path::Path as FsPath,
};
use tempfile::NamedTempFile;

pub(super) fn label(job: &Value, t: &registry::Task, source: Option<&Value>) -> String {
    if let Some(title) = job["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return title.to_owned();
    }
    let shorten = |s: &str| {
        if s.chars().count() > 60 {
            format!("{}...", s.chars().take(57).collect::<String>())
        } else {
            s.to_owned()
        }
    };
    for key in ["prompt", "lyrics"] {
        if let Some(line) = job["params"][key].as_str().and_then(|s| {
            s.lines()
                .map(str::trim)
                .find(|v| !v.is_empty() && !(v.starts_with('[') && v.ends_with(']')))
        }) {
            return shorten(line);
        }
    }
    if let Some(name) = source.and_then(|v| v["label"].as_str()) {
        let suffix = match t.id.as_str() {
            "voice.vevo2" => Some("vevo2"),
            "voice.rvc" => job["params"]["voiceId"].as_str(),
            _ => None,
        };
        return shorten(&suffix.map_or_else(|| name.to_owned(), |s| format!("{name} ({s})")));
    }
    t.label.clone()
}

fn payload(raw: &str) -> Result<Vec<u8>, Error> {
    let bytes = STANDARD
        .decode(raw)
        .map_err(|_| failed("Invalid base64 output from model"))?;
    if bytes.is_empty() {
        return Err(failed("Model returned an empty file"));
    }
    Ok(bytes)
}

fn write(root: &FsPath, p: &str, raw: &str) -> Result<NamedTempFile, Error> {
    let mut temp = storage::stage(root, p)?;
    temp.write_all(&payload(raw)?).map_err(storage::io_error)?;
    temp.as_file().sync_all().map_err(storage::io_error)?;
    Ok(temp)
}

fn audio(
    root: &FsPath,
    p: &str,
    raw: &str,
    name: String,
    rate: Option<u32>,
) -> Result<NewAudio, Error> {
    prepare_audio(root, p, write(root, p, raw)?, name, rate)
}
pub(super) fn prepare_audio(
    root: &FsPath,
    p: &str,
    mut temp: NamedTempFile,
    name: String,
    rate: Option<u32>,
) -> Result<NewAudio, Error> {
    let mut facts = decode::probe(temp.path())?;
    if facts.format == "wav" && rate.is_some_and(|r| r != facts.rate) {
        let converted = storage::stage(root, p)?;
        stage::convert(temp.path(), &converted, rate, false)?;
        temp = converted;
        facts = decode::probe(temp.path())?;
    }
    let peaks = if facts.format == "wav" {
        decode::peaks(temp.path())
            .ok()
            .map(|v| serde_json::to_string(&v))
            .transpose()
            .map_err(internal)?
    } else {
        None
    };
    let mut hash = Sha256::new();
    io::copy(&mut temp.reopen().map_err(storage::io_error)?, &mut hash)
        .map_err(storage::io_error)?;
    Ok(NewAudio {
        temp,
        filename: format!("{name}.{}", facts.format),
        label: name,
        checksum: format!("{:x}", hash.finalize()),
        facts,
        peaks,
    })
}

// The backend's event indices refer to note starts, not pitches. Repeated
// pitches can overlap. Remove the one-second transcription lead-in for preview.
fn notes(raw: &Value) -> (Vec<Value>, Option<f64>) {
    let mut open = HashMap::new();
    let mut notes = Vec::new();
    let mut duration = None;
    let events: Vec<Value> = raw
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    for event in events {
        match event["type"].as_str() {
            Some("start") => {
                if let (Some(index), Some(pitch), Some(start)) = (
                    event["index"].as_i64(),
                    event["pitch"].as_i64(),
                    event["start_time"].as_f64(),
                ) {
                    open.insert(
                        index,
                        (
                            pitch,
                            start,
                            event["instrument"].as_str().unwrap_or("").to_owned(),
                        ),
                    );
                }
            }
            Some("end") => {
                let (Some(index), Some(end)) = (
                    event["start_event_index"].as_i64(),
                    event["end_time"].as_f64(),
                ) else {
                    continue;
                };
                if let Some((pitch, start, instrument)) = open.remove(&index) {
                    let end = (end - 1.).max(0.);
                    duration = Some(end.max(duration.unwrap_or(0.)));
                    notes.push(json!({"pitch":pitch,"start":(start-1.).max(0.),"end":end,"instrument":instrument}));
                }
            }
            _ => {}
        }
    }
    notes.sort_by(|a, b| {
        a["start"]
            .as_f64()
            .partial_cmp(&b["start"].as_f64())
            .unwrap()
            .then(a["pitch"].as_i64().cmp(&b["pitch"].as_i64()))
    });
    (notes, duration)
}

pub(super) fn store(
    db: &mut Connection,
    root: &FsPath,
    job: &Value,
    t: &registry::Task,
    source: Option<&Value>,
    result: Value,
) -> Result<(), Error> {
    let p = text(job, "projectId")?;
    let id = text(job, "id")?;
    one(db, &p)?;
    let name = label(job, t, source);
    let rate = source
        .filter(|_| t.id.starts_with("voice."))
        .and_then(|s| s["sampleRate"].as_u64())
        .and_then(|n| u32::try_from(n).ok());
    let mut outputs = Vec::new();
    let mut midi = Vec::new();
    let mut scores = Vec::new();
    let artifacts = result["artifacts"].as_array().into_iter().flatten();
    let named = result["named_audio_outputs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let kind = if named.len() > 1 || t.id.starts_with("voice.") || t.id == "stems.separate" {
        "stem"
    } else {
        "generated"
    };
    if t.id == "analyze.midi" {
        for a in artifacts.filter(|a| a["kind"] == "midi") {
            let temp = write(root, &p, &text(a, "payload")?)?;
            let mut hash = Sha256::new();
            let len = io::copy(&mut temp.reopen().map_err(storage::io_error)?, &mut hash)
                .map_err(storage::io_error)?;
            midi.push((temp, len, format!("{:x}", hash.finalize())));
        }
        if midi.is_empty() {
            return Err(failed("Transcription returned no MIDI file"));
        }
    } else {
        if named.len() > 1 {
            for output in named {
                let tag = text(output, "id")?;
                let raw = output["audio"]
                    .as_str()
                    .ok_or_else(|| failed("Missing audio output"))?;
                outputs.push(audio(root, &p, raw, format!("{name} ({tag})"), rate)?);
            }
        } else {
            let raw = result["audio"]
                .as_str()
                .filter(|v| !v.is_empty())
                .or_else(|| named.first()?["audio"].as_str())
                .ok_or_else(|| failed("Model returned no audio"))?;
            outputs.push(audio(root, &p, raw, name.clone(), rate)?);
        }
        for a in artifacts.filter(|a| a["meta"]["extension"] == "abc") {
            let abc = String::from_utf8(payload(&text(a, "payload")?)?)
                .map_err(|_| failed("Invalid score text"))?;
            if !abc.trim().is_empty() {
                scores.push(abc)
            }
        }
    }
    let (events, duration) = notes(&result["text"]);
    if !midi.is_empty() {
        return save_midi(
            db,
            root,
            job,
            source.ok_or_else(missing)?,
            Transcription {
                name,
                events,
                duration,
                midi,
            },
        );
    }
    let tx = finish(db, &id, &p)?;
    let mut files = Publication::default();
    for (index, item) in outputs.into_iter().enumerate() {
        let asset = item.insert(&tx, &p, Some(&id), kind, &mut files)?;
        if index == 0 {
            for abc in &scores {
                tx.execute("INSERT INTO score_artifacts(id,project_id,asset_id,job_id,label,filename,bytes,checksum,abc)
                    VALUES(?,?,?,?,?,?,?,?,?)",params![Uuid::new_v4().to_string(),p,asset,id,name,format!("{name}.abc"),abc.len(),format!("{:x}",Sha256::digest(abc.as_bytes())),abc]).map_err(internal)?;
            }
        }
    }
    files.commit(tx)
}

pub(super) struct Transcription {
    pub name: String,
    pub events: Vec<Value>,
    pub duration: Option<f64>,
    pub midi: Vec<(NamedTempFile, u64, String)>,
}

pub(super) fn finish<'a>(
    db: &'a mut Connection,
    id: &str,
    p: &str,
) -> Result<rusqlite::Transaction<'a>, Error> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let changed=tx.execute("UPDATE jobs SET state='complete',finished_at=datetime('now'),updated_at=datetime('now')
        WHERE id=? AND project_id=? AND state='running'",params![id,p]).map_err(internal)?;
    if changed != 1 {
        return Err(missing());
    }
    Ok(tx)
}

pub(super) fn save_midi(
    db: &mut Connection,
    root: &FsPath,
    job: &Value,
    source: &Value,
    output: Transcription,
) -> Result<(), Error> {
    let Transcription {
        name,
        events,
        duration,
        midi,
    } = output;
    let id = text(job, "id")?;
    let p = text(job, "projectId")?;
    let tx = finish(db, &id, &p)?;
    let mut files = Publication::default();
    for (temp, len, checksum) in midi {
        let asset = text(source, "id")?;
        let mid = Uuid::new_v4().to_string();
        tx.execute("INSERT INTO midi_artifacts(id,project_id,source_asset_id,job_id,label,filename,bytes,checksum,note_count,duration_seconds,events)
            VALUES(?,?,?,?,?,?,?,?,?,?,?)",params![mid,p,asset,id,name,format!("{name}.mid"),len,checksum,events.len(),duration,serde_json::to_string(&events).map_err(internal)?]).map_err(internal)?;
        files.persist(temp, storage::file(root, &p, &mid, "mid")?)?;
    }
    files.commit(tx)
}
