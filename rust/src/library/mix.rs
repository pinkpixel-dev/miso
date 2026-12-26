use super::*;
use super::{decode::Wave, media::NewAudio};
use rusqlite::TransactionBehavior;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufWriter},
    path::Path as FsPath,
};

struct Stem {
    wave: Wave,
    gain: f64,
    id: String,
}

fn unprocessable() -> Error {
    err(
        StatusCode::UNPROCESSABLE_ENTITY,
        "The stems must be readable WAVs at the same sample rate",
    )
}

// Include converted descendants, but never a saved mix of the same stems.
// UNION deduplicates a stem reached through multiple inputs.
fn sources(
    db: &Connection,
    root: &FsPath,
    p: &str,
    job: &str,
    gains: &serde_json::Map<String, Value>,
) -> Result<Vec<Stem>, Error> {
    let mut query = db
        .prepare(
            "WITH RECURSIVE stems(id) AS (
        SELECT id FROM assets WHERE job_id=?1 AND project_id=?2 AND kind='stem'
        UNION
        SELECT a.id FROM stems s JOIN asset_lineage l ON l.asset_id=s.id
        JOIN jobs j ON j.id=l.job_id AND j.project_id=?2
        JOIN assets a ON a.job_id=j.id AND a.project_id=?2 AND a.kind='stem'
    ) SELECT a.id,a.format FROM assets a JOIN stems s ON s.id=a.id ORDER BY a.created_at,a.rowid",
        )
        .map_err(internal)?;
    let rows = query
        .query_map(params![job, p], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(internal)?;
    let mut stems = Vec::new();
    for row in rows {
        let (id, ext) = row.map_err(internal)?;
        let gain = gains
            .get(&id)
            .and_then(Value::as_f64)
            .unwrap_or(1.)
            .clamp(0., 1.);
        if gain == 0. {
            continue;
        }
        let path = storage::file(root, p, &id, &ext)?;
        let wave = Wave::open(&path).map_err(|_| unprocessable())?;
        stems.push(Stem { wave, gain, id });
    }
    Ok(stems)
}

fn render(stems: &mut [Stem], target: &File) -> Result<u64, Error> {
    let rate = stems
        .first()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "There is nothing audible to mix"))?
        .wave
        .rate;
    if stems.iter().any(|s| s.wave.rate != rate) {
        return Err(unprocessable());
    }
    let channels = stems.iter().map(|s| s.wave.channels).max().unwrap_or(1);
    let frames = stems.iter().map(|s| s.wave.frames).max().unwrap_or(0);
    if rate > u32::MAX / (channels as u32 * 2)
        || u64::from(frames) * channels as u64 * 2 + 44 > u64::from(u32::MAX)
    {
        return Err(unprocessable());
    }
    let spec = hound::WavSpec {
        sample_rate: rate,
        channels: channels as u16,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(BufWriter::new(target), spec).map_err(internal)?;
    let mut clipped = 0;
    for frame in 0..frames {
        let mut sum = [0_f32; 4];
        for stem in stems.iter_mut() {
            if frame >= stem.wave.frames {
                continue;
            }
            let mut samples = [0_f32; 4];
            stem.wave.frame(&mut samples).map_err(|_| unprocessable())?;
            for (c, value) in sum[..channels].iter_mut().enumerate() {
                let x = samples[c.min(stem.wave.channels - 1)];
                *value = (f64::from(*value) + f64::from(x) * stem.gain) as f32;
            }
        }
        for &value in &sum[..channels] {
            if value.abs() > 1. {
                clipped += 1;
            }
            let sample = (f64::from(value) * 32768. + 0.5).floor() as i16;
            writer.write_sample(sample).map_err(internal)?;
        }
    }
    writer.finalize().map_err(internal)?;
    target.sync_all().map_err(storage::io_error)?;
    Ok(clipped)
}

pub async fn mix(
    State(s): State<AppState>,
    Path((p, job)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let root = storage::root(&s);
    run(s,move|db|{
        let title:String=db.query_row("SELECT coalesce((SELECT a.label FROM asset_lineage l JOIN assets a ON a.id=l.asset_id WHERE l.job_id=j.id AND l.role='source' AND a.project_id=?1 LIMIT 1),j.title,'Stems')
            FROM jobs j WHERE project_id=?1 AND id=?2",params![p,job],|r|r.get(0)).optional().map_err(internal)?.ok_or_else(missing)?;
        let gains=body["gains"].as_object().ok_or_else(||err(StatusCode::BAD_REQUEST,"gains must be an object of asset ids to levels"))?;
        let mut stems=sources(db,&root,&p,&job,gains)?;
        let temp=storage::stage(&root,&p)?;
        let clipped=render(&mut stems,temp.as_file())?;
        let facts=decode::probe(temp.path())?;
        let peaks=Some(serde_json::to_string(&decode::peaks(temp.path())?).map_err(internal)?);
        let mut hash=Sha256::new();
        io::copy(&mut temp.reopen().map_err(storage::io_error)?,&mut hash).map_err(storage::io_error)?;
        let label=format!("{title} (mix)");
        let output=NewAudio{temp,filename:format!("{label}.wav"),label:label.clone(),facts,peaks,checksum:format!("{:x}",hash.finalize())};
        let levels=stems.iter().map(|s|(s.id.clone(),json!(s.gain))).collect::<serde_json::Map<_,_>>();
        let mix_id=Uuid::new_v4().to_string();
        let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(internal)?;
        tx.execute("INSERT INTO jobs(id,project_id,task_id,model_id,params,title,state,started_at,finished_at)
            VALUES (?,?,'stems.mix','',?,?,'complete',datetime('now'),datetime('now'))",params![mix_id,p,json!({"gains":levels}).to_string(),label]).map_err(internal)?;
        for stem in stems{
            tx.execute("INSERT INTO asset_lineage(job_id,asset_id,role) VALUES (?,?,'stem')",params![mix_id,stem.id]).map_err(internal)?;
        }
        let asset=output.publish(tx,&p,Some(&mix_id))?;
        Ok((StatusCode::CREATED,Json(json!({"asset":asset,"clipped":clipped}))))
    }).await
}
