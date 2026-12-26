use super::*;
use backend::Backend;
use std::{f64::consts::PI, fs::File, io::BufWriter, path::Path as FsPath};
use tempfile::NamedTempFile;

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b)
    }
    a
}

// Match src/shared/resample.ts. Only the 33 frames surrounding the current
// output sample are needed, regardless of the duration of the input.
pub(super) fn convert(
    input: &FsPath,
    out: &NamedTempFile,
    rate: Option<u32>,
    pad: bool,
) -> Result<(), Error> {
    let mut wav = decode::Wave::open(input)
        .map_err(|_| bad("This tool requires a PCM WAV for sample rate conversion or lead-in"))?;
    let target = rate.unwrap_or(wav.rate);
    if !(1..=384000).contains(&target) {
        return Err(bad("Unsupported sample rate"));
    }
    let divisor = gcd(target, wav.rate);
    let (up, down) = (i64::from(target / divisor), i64::from(wav.rate / divisor));
    let count = i64::from(wav.frames) * up / down;
    let lead = if pad { target } else { 0 };
    if count == 0 || (count + i64::from(lead)) * wav.channels as i64 * 2 > 512 << 20 {
        return Err(bad("Converted WAV size is out of range"));
    }
    let spec = hound::WavSpec {
        channels: wav.channels as u16,
        sample_rate: target,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer =
        hound::WavWriter::new(BufWriter::new(out.as_file()), spec).map_err(internal)?;
    for _ in 0..lead as usize * wav.channels {
        writer.write_sample(0i16).map_err(internal)?;
    }
    let centre = 16 * up;
    let cutoff = 1. / (up.max(down) as f64);
    let taps: Vec<_> = if up == down {
        Vec::new()
    } else {
        (0..=2 * centre)
            .map(|i| {
                let phase = PI * i as f64 / centre as f64;
                let x = PI * cutoff * (i - centre) as f64;
                let sinc = if i == centre { 1. } else { x.sin() / x };
                up as f64 * cutoff * sinc * (0.42 - 0.5 * phase.cos() + 0.08 * (2. * phase).cos())
            })
            .collect()
    };
    let mut ring = [[0f32; 4]; 33];
    let mut next = 0;
    for n in 0..count {
        let position = n * down;
        let base = position / up;
        let end = (base + 16).min(i64::from(wav.frames) - 1);
        while next <= end {
            wav.frame(&mut ring[(next % 33) as usize])?;
            next += 1;
        }
        for ch in 0..wav.channels {
            let sample = if up == down {
                ring[(base % 33) as usize][ch]
            } else {
                let mut sum = 0.;
                for i in (base - 16).max(0)..=end {
                    let tap = (position - i * up + centre) as usize;
                    if let Some(weight) = taps.get(tap) {
                        sum += weight * f64::from(ring[(i % 33) as usize][ch])
                    }
                }
                sum as f32
            };
            writer
                .write_sample((f64::from(sample) * 32768. + 0.5).floor() as i16)
                .map_err(internal)?;
        }
    }
    writer.finalize().map_err(internal)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Inputs {
    pub paths: Value,
    pub reused: Vec<(String, String)>,
    pub source: Option<Value>,
}

pub(super) async fn prepare(
    s: &AppState,
    backend: &Backend,
    job: &Value,
    task: &registry::Task,
) -> Result<Inputs, Error> {
    let mut staged = Inputs {
        paths: json!({}),
        ..Default::default()
    };
    for role in &task.input_roles {
        let Some(link) = job["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["role"] == *role)
        else {
            if task.optional_input_roles.contains(role) {
                continue;
            }
            return Err(bad("A required input was removed from the library"));
        };
        let id = text(link, "assetId")?;
        let p = text(job, "projectId")?;
        let root = storage::root(s);
        let url = backend.base.clone();
        let (item, cached, path) = run(s.clone(), move |db| {
            let asset = one_asset(db, &p, &id)?;
            let cached = db
                .query_row(
                    "SELECT remote_path FROM staged_uploads WHERE asset_id=? AND server_identity=?",
                    params![id, url],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(internal)?;
            let path = storage::file(&root, &p, &id, &text(&asset, "format")?)?;
            Ok((asset, cached, path))
        })
        .await?;
        if role == "source" {
            staged.source = Some(item.clone())
        }
        let id = text(&item, "id")?;
        let rate = (task.id == "stems.separate" && item["sampleRate"] != 44100).then_some(44100);
        let pad = task.id == "analyze.midi";
        let original = rate.is_none() && !pad;
        if let Some(remote) = cached.filter(|_| original) {
            staged.paths[role] = json!(remote);
            staged.reused.push((id, remote));
            continue;
        }
        let name = text(&item, "filename")?;
        let root = storage::root(s);
        let p = text(job, "projectId")?;
        let file = tokio::task::spawn_blocking(move || {
            if original {
                return File::open(path).map_err(storage::io_error);
            }
            let temp = storage::stage(&root, &p)?;
            convert(&path, &temp, rate, pad)?;
            temp.reopen().map_err(storage::io_error)
        })
        .await
        .map_err(internal)??;
        let remote = backend.stage(file, &name).await?;
        staged.paths[role] = json!(remote);
        if original {
            let url = backend.base.clone();
            run(s.clone(),move|db|{
                db.execute("INSERT INTO staged_uploads(asset_id,server_identity,remote_path) VALUES(?,?,?)
                    ON CONFLICT(asset_id,server_identity) DO UPDATE SET remote_path=excluded.remote_path,created_at=datetime('now')",
                    params![id,url,remote]).map_err(internal)?;
                Ok(())
            }).await?;
        }
    }
    Ok(staged)
}
