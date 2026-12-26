//! Native text-to-music inference. No audio, text or job metadata is
//! forwarded to a separate service.
use super::*;
use candle_core::DType;
use candle_nn::VarBuilder;
use local::{FileSpec, Package};
use std::sync::atomic::AtomicU8;
use std::{io::BufWriter, path::Path as FsPath};
mod codec;
mod decoder;
mod text;

pub(in crate::library) const ID: &str = "rust-musicgen-small";
pub(super) const TASK: &str = "generate.musicgen";
pub(in crate::library) const SPEC: &str = include_str!("task.json");
pub(in crate::library) const PACKAGE: &Package = &Package {
    id: ID,
    folder: "musicgen-small",
    label: "MusicGen Small · Rust (local)",
    base: concat!(
        "https://huggingface.co/facebook/musicgen-small/resolve/",
        "4c8334b02c6ec4e8664a91979669a501ec497792"
    ),
    files: &[
        FileSpec {
            name: "tokenizer.json",
            size: 2422095,
            sha: "5f0ed8ab5b8cfa9812bb73752f1d80c292e52bcf5a87a144dc9ab2d251056cbb",
        },
        FileSpec {
            name: "model.safetensors",
            size: 2364427288,
            sha: "1bdc99d43eb6c775967df24b65b0a9f847c0907e95664698d93b5a1c35f5090d",
        },
    ],
};

pub(in crate::library) async fn family(s: &AppState) -> Value {
    let package = PACKAGE.info(s).await;
    json!({"id":ID,"family":"musicgen","displayName":"MusicGen Small · Rust",
        "summary":"Generate short instrumental clips from English prompts on this computer. Downloads Meta’s MusicGen Small weights from Hugging Face. Weights are for noncommercial use only (CC BY-NC 4.0).",
        "tasks":["music"],"languages":["en"],"packages":[package]})
}

struct Options {
    frames: usize,
    top_k: usize,
    temperature: f64,
    guidance: f64,
    seed: u64,
}

pub(super) fn validate(params: &mut Value) -> Result<(), Error> {
    let prompt = params["prompt"].as_str().unwrap_or("").trim();
    if prompt.is_empty() || prompt.chars().count() > 1000 {
        return Err(bad("Enter a music description of 1 to 1000 characters"));
    }
    if params["seed"].is_null() {
        params["seed"] = json!(rand::random::<u32>())
    }
    for key in ["durationSeconds", "topK", "seed"] {
        if params[key].as_u64().is_none() {
            return Err(bad(&format!("{key} must be a whole number")));
        }
    }
    Ok(())
}

fn infer(
    bytes: Vec<u8>,
    ids: &[u32],
    opts: &Options,
    progress: &AtomicU8,
) -> candle_core::Result<Vec<f32>> {
    let device = local::device()?;
    let vb = VarBuilder::from_buffered_safetensors(bytes, DType::F32, &device)?;
    let prompt = text::encode(vb.clone(), ids)?;
    let codes = decoder::generate(vb.clone(), &prompt, opts, progress)?;
    codec::decode(vb, &codes)
}

fn render(dir: &FsPath, params: &Value, progress: &AtomicU8) -> Result<Vec<f32>, Error> {
    let read = |f: &FileSpec| f.read(&dir.join(f.name));
    let tokenizer = tokenizers::Tokenizer::from_bytes(read(&PACKAGE.files[0])?)
        .map_err(|_| failed("Cannot load MusicGen tokenizer"))?;
    let encoded = tokenizer
        .encode(params["prompt"].as_str().ok_or_else(missing)?.trim(), true)
        .map_err(|_| bad("Could not tokenize the music prompt"))?;
    if encoded.is_empty() || encoded.len() > 256 {
        return Err(bad("Shorten the music description to 256 tokens or fewer"));
    }
    let opts = Options {
        frames: params["durationSeconds"].as_u64().ok_or_else(missing)? as usize * 50,
        top_k: params["topK"].as_u64().ok_or_else(missing)? as usize,
        temperature: params["temperature"].as_f64().ok_or_else(missing)?,
        guidance: params["guidanceScale"].as_f64().ok_or_else(missing)?,
        seed: params["seed"].as_u64().ok_or_else(missing)?,
    };
    let audio =
        infer(read(&PACKAGE.files[1])?, encoded.get_ids(), &opts, progress).map_err(|e| {
            tracing::error!("MusicGen: {e}");
            failed(&format!("Local generation failed: {e}"))
        })?;
    if audio.len() != opts.frames * 640 || audio.iter().any(|x| !x.is_finite()) {
        return Err(failed("Invalid MusicGen waveform"));
    }
    Ok(audio)
}

pub(super) fn generate(
    db: &mut Connection,
    root: &FsPath,
    dir: &FsPath,
    job: &Value,
    params: &Value,
    progress: &AtomicU8,
) -> Result<(), Error> {
    let id = super::text(job, "id")?;
    let p = super::text(job, "projectId")?;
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
    let audio = render(dir, params, progress)?;
    let temp = storage::stage(root, &p)?;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 32000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::new(BufWriter::new(temp.as_file()), spec).map_err(internal)?;
    let peak = audio.iter().fold(1f32, |m, x| m.max(x.abs()));
    for x in audio {
        w.write_sample((x / peak * 32767.).round() as i16)
            .map_err(internal)?;
    }
    w.finalize().map_err(internal)?;
    temp.as_file().sync_all().map_err(storage::io_error)?;
    let label = results::label(job, registry::task(TASK, ID)?, None);
    let output = results::prepare_audio(root, &p, temp, label, None)?;
    let tx = results::finish(db, &id, &p)?;
    let mut files = media::Publication::default();
    output.insert(&tx, &p, Some(&id), "generated", &mut files)?;
    files.commit(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent NumPy reference using full causal attention (no cache)
    // and full-length convolution on a synthetic sequence crossing a chunk.
    #[test]
    #[ignore = "set MISO_MUSICGEN_CHECKPOINT to the pinned model.safetensors"]
    fn musicgen_checkpoint_matches_reference() {
        let file = std::env::var_os("MISO_MUSICGEN_CHECKPOINT").unwrap();
        let bytes = PACKAGE.files[1].read(FsPath::new(&file)).unwrap();
        let device = local::device().unwrap();
        let vb = VarBuilder::from_buffered_safetensors(bytes, DType::F32, &device).unwrap();
        let x = text::encode(vb.clone(), &[3, 17, 220, 84, 1]).unwrap();
        let row = x.get(0).unwrap().to_vec1::<f32>().unwrap();
        for (actual, expected) in row.iter().zip([
            0.2793104, 0.7939674, 0.41968006, -0.5381051, 0.30538586, 0.48309654,
        ]) {
            assert!(
                (actual - expected).abs() < 2e-4,
                "encoder {actual} vs {expected}"
            );
        }
        let opts = Options {
            frames: 4,
            guidance: 3.,
            temperature: 1.,
            top_k: 1,
            seed: 234,
        };
        let progress = AtomicU8::new(0);
        let predicted = decoder::generate(vb.clone(), &x, &opts, &progress).unwrap();
        assert_eq!(progress.into_inner(), 100);
        assert_eq!(
            predicted,
            [
                vec![166, 166, 166, 166],
                vec![1931, 1931, 2044, 2044],
                vec![2019, 2019, 2019, 2019],
                vec![1770, 1770, 1770, 1854]
            ]
        );
        let codes =
            std::array::from_fn(|i| (0..55).map(|t| (t * 101 + i as u32 * 71) % 2048).collect());
        let pcm = codec::decode(vb, &codes).unwrap();
        assert_eq!(pcm.len(), 35200);
        for (i, expected) in [
            (0, 0.25763127),
            (1, 0.25041878),
            (31, 0.17116387),
            (500, -0.5504609),
            (1024, 0.10652771),
            (12000, 0.16611929),
            (31999, -0.65833855),
            (32000, -0.62943935),
            (32001, -0.587277),
            (35199, 0.03464193),
        ] {
            assert!(
                (pcm[i] - expected).abs() < 3e-4,
                "sample {i} was {} vs {expected}",
                pcm[i]
            );
        }
    }
}
