use super::*;
use dsp::{Frame, RATE};
use std::{io::BufWriter, path::Path as FsPath};
use tempfile::NamedTempFile;

mod dsp;
pub(in crate::library) mod install;
mod model;

pub(in crate::library) const ID: &str = "rust-mel-roformer";
const CHUNK: usize = 8 * RATE as usize;

fn inference_error(e: candle_core::Error) -> Error {
    tracing::error!("RoFormer inference: {e}");
    failed(&format!("Local separation failed: {e}"))
}

// Keep only the pending half-window. The next prediction of those samples
// crossfades into the previous prediction before either stem is written.
fn split(
    mut wave: decode::Wave,
    files: &[NamedTempFile; 2],
    chunk: usize,
    mut predict: impl FnMut(&[Frame]) -> Result<Vec<Frame>, Error>,
) -> Result<(), Error> {
    let spec = hound::WavSpec {
        channels: wave.channels as u16,
        sample_rate: RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let writer = |f: &NamedTempFile| {
        hound::WavWriter::new(BufWriter::new(f.reopen().map_err(storage::io_error)?), spec)
            .map_err(internal)
    };
    let mut voice = writer(&files[0])?;
    let mut backing = writer(&files[1])?;
    let mut input = Vec::with_capacity(chunk);
    let mut pending: Vec<Frame> = Vec::new();
    let mut left = wave.frames as usize;
    while left > 0 {
        let count = left.min(chunk - input.len());
        for _ in 0..count {
            let mut frame = [0.; 4];
            wave.frame(&mut frame)?;
            input.push([frame[0], frame[wave.channels - 1]]);
        }
        left -= count;
        let mut vocals = predict(&input)?;
        let n = if left == 0 { input.len() } else { chunk / 2 };
        for i in 0..n {
            for ch in 0..wave.channels {
                let mut v = vocals[i][ch];
                if i < pending.len() {
                    let t = i as f32 / pending.len() as f32;
                    v = t * v + (1. - t) * pending[i][ch];
                }
                let remainder = input[i][ch] - v;
                if !v.is_finite() || !remainder.is_finite() {
                    return Err(failed("Non-finite stem sample"));
                }
                voice.write_sample(v).map_err(internal)?;
                backing.write_sample(remainder).map_err(internal)?;
            }
        }
        pending = vocals.split_off(n);
        input.drain(..n);
    }
    voice.finalize().map_err(internal)?;
    backing.finalize().map_err(internal)?;
    for f in files {
        f.as_file().sync_all().map_err(storage::io_error)?;
    }
    Ok(())
}

pub(super) fn separate(
    db: &mut Connection,
    root: &FsPath,
    weights: &FsPath,
    job: &Value,
) -> Result<(), Error> {
    let p = text(job, "projectId")?;
    let id = text(job, "id")?;
    let a = text(&job["inputs"][0], "assetId")?;
    let item = one_asset(db, &p, &a)?;
    let path = storage::file(root, &p, &a, "wav")?;
    let mut wave = decode::Wave::open(&path)?;
    if wave.channels > 2 {
        return Err(bad("Local separation requires a mono or stereo WAV"));
    }
    let converted;
    if wave.rate != RATE {
        converted = storage::stage(root, &p)?;
        stage::convert(&path, &converted, Some(RATE), false)?;
        wave = decode::Wave::open(converted.path())?;
    }
    let model = install::load(weights)?;
    let changed = db
        .execute(
            "UPDATE jobs SET state='running',updated_at=datetime('now')
         WHERE id=? AND state='staging'",
            [&id],
        )
        .map_err(internal)?;
    if changed != 1 {
        return Err(missing());
    }
    let files = [storage::stage(root, &p)?, storage::stage(root, &p)?];
    split(wave, &files, CHUNK, |x| {
        model.vocals(x).map_err(inference_error)
    })?;
    drop(model);
    let name = job["title"]
        .as_str()
        .or_else(|| item["label"].as_str())
        .unwrap_or("Stems");
    let mut outputs = Vec::new();
    for (temp, tag) in files.into_iter().zip(["vocals", "instrumental"]) {
        outputs.push(results::prepare_audio(
            root,
            &p,
            temp,
            format!("{name} ({tag})"),
            None,
        )?);
    }
    let tx = results::finish(db, &id, &p)?;
    let mut publication = media::Publication::default();
    for audio in outputs {
        audio.insert(&tx, &p, Some(&id), "stem", &mut publication)?;
    }
    publication.commit(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossfade_preserves_mixture_and_final_partial_window() {
        let input = NamedTempFile::new().unwrap();
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::new(input.as_file(), spec).unwrap();
        for i in 0..13 {
            w.write_sample(i * 1024_i16).unwrap();
        }
        w.finalize().unwrap();
        let files = [NamedTempFile::new().unwrap(), NamedTempFile::new().unwrap()];
        let mut calls = 0;
        split(decode::Wave::open(input.path()).unwrap(), &files, 8, |x| {
            assert!(x.iter().all(|f| f[0] == f[1]));
            calls += 1;
            Ok(vec![[calls as f32 * 0.25; 2]; x.len()])
        })
        .unwrap();
        assert_eq!(calls, 3);
        let [voice, backing] = files.map(|f| {
            hound::WavReader::open(f.path())
                .unwrap()
                .into_samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        });
        assert_eq!((voice.len(), backing.len()), (13, 13));
        assert_eq!(&voice[4..9], &[0.25, 0.3125, 0.375, 0.4375, 0.5]);
        for i in 0..13 {
            assert_eq!(voice[i] + backing[i], i as f32 / 32.);
        }
    }

    // Independent NumPy/SciPy complex STFT, transformer and iSTFT results.
    // Opt in explicitly so CI never downloads weights.
    #[test]
    #[ignore = "set MISO_ROFORMER_CHECKPOINT to the pinned model.safetensors"]
    fn roformer_checkpoint_matches_reference() {
        let path = std::env::var_os("MISO_ROFORMER_CHECKPOINT").unwrap();
        let model = install::load(FsPath::new(&path)).unwrap();
        let x: Vec<_> = (0..8822)
            .map(|t| {
                [
                    (((t * 31991 + 77) % 16384) - 8192) as f32 / 32768.,
                    (((t * 1297 + 137) % 10000) - 5000) as f32 / 32768.,
                ]
            })
            .collect();
        let y = model.vocals(&x).unwrap();
        assert_eq!(y.len(), x.len());
        assert!(y.iter().flatten().all(|v| v.is_finite()));
        for (i, expected) in [
            (0, [1.3790153e-5, -1.3696364e-5]),
            (200, [7.549426e-6, -2.1211556e-6]),
            (1234, [2.3040536e-6, 1.5741913e-6]),
            (3111, [4.460845e-7, 2.1667171e-8]),
            (8192, [-2.0559368e-7, -7.66816e-7]),
            (8821, [-4.982505e-7, 2.5345786e-6]),
        ] {
            for (actual, reference) in y[i].iter().zip(expected) {
                assert!(
                    (actual - reference).abs() < 2e-9,
                    "sample {i}: {actual} vs {reference}"
                );
            }
        }
    }
}
