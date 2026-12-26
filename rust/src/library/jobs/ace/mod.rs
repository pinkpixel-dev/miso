//! Direct caption and lyric conditioning without a planning language model.
use super::*;
use candle_core::{Device, Tensor};
use local::{FileSpec, Package};
use std::{
    io::{Cursor, Read},
    path::Path as FsPath,
    sync::atomic::{AtomicU8, Ordering},
};

mod attention;
mod dit;
mod vae;
mod weights;
use weights::Weights;

pub(in crate::library) const ID: &str = "rust-ace-step-turbo";
pub(super) const TASK: &str = "generate.acestep";
pub(in crate::library) const SPEC: &str = include_str!("task.json");
pub(in crate::library) const PACKAGE: &Package = &Package {
    id: ID,
    folder: "ace-step-1.5",
    label: "ACE-Step 1.5 Turbo (local Rust)",
    base: concat!(
        "https://huggingface.co/ACE-Music/Ace-Step1.5/resolve/",
        "19671f406d603126926c1b7e2adc169acbcade22"
    ),
    files: &[
        FileSpec {
            name: "Qwen3-Embedding-0.6B/tokenizer.json",
            size: 11423705,
            sha: "def76fb086971c7867b829c23a26261e38d9d74e02139253b38aeb9df8b4b50a",
        },
        FileSpec {
            name: "acestep-v15-turbo/silence_latent.pt",
            size: 3841215,
            sha: "a778e9dd942f5e8b2c09c55370782d318834432b03dabbcdf70e6ed49ad6358b",
        },
        FileSpec {
            name: "Qwen3-Embedding-0.6B/model.safetensors",
            size: 1191586416,
            sha: "0437e45c94563b09e13cb7a64478fc406947a93cb34a7e05870fc8dcd48e23fd",
        },
        FileSpec {
            name: "acestep-v15-turbo/model.safetensors",
            size: 4787825604,
            sha: "3f6e0797fad420a39bd33979eb6e840e30989e34a3794e843d23b60ec6e422d7",
        },
        FileSpec {
            name: "vae/diffusion_pytorch_model.safetensors",
            size: 337431388,
            sha: "da17edb604c40deaf09e9b24974e590d1ca83a374070e5d0884cfa4bed9a99b0",
        },
    ],
};

pub(in crate::library) async fn family(s: &AppState) -> Value {
    let package = PACKAGE.info(s).await;
    json!({"id":ID,"family":"ace_step","displayName":"ACE-Step 1.5 Turbo · Rust",
        "summary":"Generate 5–300 seconds of stereo music locally with your own lyrics or as an instrumental. The first install downloads 6.33 GB from Hugging Face.",
        "tasks":["music"],"languages":["multilingual"],"packages":[package]})
}

fn field<'a>(p: &'a Value, k: &str, default: &'a str) -> &'a str {
    p[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}

pub(super) fn validate(p: &mut Value) -> Result<(), Error> {
    if field(p, "prompt", "").is_empty() {
        return Err(bad("Enter a music description"));
    }
    for (key, max) in [
        ("prompt", 1000),
        ("lyrics", 12000),
        ("keyscale", 32),
        ("language", 12),
    ] {
        let s = field(p, key, "");
        if s.chars().count() > max || s.contains("<|") {
            return Err(bad(&format!(
                "Invalid {key}. Use at most {max} characters and omit special tokens."
            )));
        }
    }
    if !field(p, "language", "en")
        .chars()
        .all(|c| c.is_ascii_alphabetic() || c == '-')
    {
        return Err(bad("Enter a vocal language code such as en or fr"));
    }
    if p["seed"].is_null() {
        p["seed"] = json!(rand::random::<u32>())
    }
    for key in ["durationSeconds", "seed", "bpm"] {
        if !p[key].is_null() && p[key].as_u64().is_none() {
            return Err(bad(&format!("{key} must be a whole number")));
        }
    }
    Ok(())
}

fn inputs(p: &Value) -> (String, String) {
    let prompt = field(p, "prompt", "");
    let lyrics = field(p, "lyrics", "[Instrumental]");
    let language = if lyrics == "[Instrumental]" {
        "unknown"
    } else {
        field(p, "language", "en")
    };
    let bpm = p["bpm"]
        .as_u64()
        .map(|v| v.to_string())
        .unwrap_or_else(|| "N/A".into());
    let key = field(p, "keyscale", "N/A");
    let meter = field(p, "timesignature", "N/A");
    let duration = &p["durationSeconds"];
    let caption = format!(
        "# Instruction\nFill the audio semantic mask based on the given conditions:\n\n\
         # Caption\n{prompt}\n\n# Metas\n- bpm: {bpm}\n- timesignature: {meter}\n\
         - keyscale: {key}\n- duration: {duration} seconds\n<|endoftext|>\n"
    );
    let words = format!("# Languages\n{language}\n\n# Lyric\n{lyrics}<|endoftext|>");
    (caption, words)
}

// The pinned archive stores one channel-major float array. Never deserialize pickle.
fn silence(bytes: Vec<u8>, dev: &Device) -> candle_core::Result<Tensor> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(candle_core::Error::wrap)?;
    let mut raw = vec![0; 64 * 15000 * 4];
    archive
        .by_name("silence_latent/data/0")
        .map_err(candle_core::Error::wrap)?
        .read_exact(&mut raw)?;
    let values: Vec<_> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect();
    Tensor::from_vec(values, (64, 15000), dev)?
        .t()?
        .contiguous()
}

pub(super) fn render(dir: &FsPath, p: &Value, progress: &AtomicU8) -> Result<Vec<f32>, Error> {
    let files = PACKAGE.files;
    let tokenizer = tokenizers::Tokenizer::from_bytes(files[0].read(&dir.join(files[0].name))?)
        .map_err(|_| failed("Cannot load the ACE-Step tokenizer"))?;
    let (caption, words) = inputs(p);
    let tokenize = |s: String, label: &str, max: usize| {
        let ids = tokenizer
            .encode(s, false)
            .map_err(|_| bad("Could not tokenize the song"))?;
        if ids.len() > max {
            return Err(bad(&format!(
                "Shorten the {label} to fit {max} tokens including formatting"
            )));
        }
        Ok(ids)
    };
    let caption = tokenize(caption, "caption", 256)?;
    let words = tokenize(words, "lyrics", 2048)?;
    let raw = files[1].read(&dir.join(files[1].name))?;
    let frames = p["durationSeconds"].as_u64().ok_or_else(missing)? as usize * 25;
    let seed = p["seed"].as_u64().ok_or_else(missing)?;
    let infer = || -> candle_core::Result<Vec<f32>> {
        let dev = local::device()?;
        let silence = silence(raw, &dev)?;
        let qwen = Weights::open(dir, &files[2], &dev)?;
        let w = Weights::open(dir, &files[3], &dev)?;
        let decoder = Weights::open(dir, &files[4], &dev)?;
        progress.store(3, Ordering::Relaxed);
        let cond = dit::condition(&qwen, &w, caption.get_ids(), words.get_ids(), &silence)?;
        progress.store(10, Ordering::Relaxed);
        let x = dit::sample(&w, &cond, &silence.narrow(0, 0, frames)?, seed, progress)?;
        vae::decode(&decoder, &x, progress)
    };
    let audio = infer().map_err(|e| {
        tracing::error!("ACE-Step: {e}");
        failed(&format!("Local ACE-Step generation failed: {e}"))
    })?;
    if audio.len() != frames * 1920 * 2 || audio.iter().any(|x| !x.is_finite()) {
        return Err(failed("Invalid ACE-Step waveform"));
    }
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captions_and_lyrics_are_separate() {
        let task = registry::task(TASK, ID).unwrap();
        let p = task.validate(&json!({"prompt":"soft folk"})).unwrap();
        assert!(p["seed"].is_u64());
        let (caption, words) = inputs(&p);
        assert!(caption.contains("- duration: 180 seconds"));
        assert!(words.contains("[Instrumental]"));
        let (caption, words) = inputs(
            &json!({"prompt":"soul","language":"fr","lyrics":"[Verse]\nLe ciel se déplie","durationSeconds":90,"bpm":105}),
        );
        assert!(caption.contains("- bpm: 105"));
        assert!(!caption.contains("Le ciel"));
        assert_eq!(
            words,
            "# Languages\nfr\n\n# Lyric\n[Verse]\nLe ciel se déplie<|endoftext|>"
        );
    }

    #[test]
    #[ignore = "requires the pinned ACE-Step package in MISO_ACE_DIR"]
    fn ace_checkpoint_vocal_render() {
        let dir = std::env::var_os("MISO_ACE_DIR").unwrap();
        let seconds = std::env::var("MISO_ACE_SECONDS").unwrap_or_else(|_| "5".into());
        let params = registry::task(TASK, ID)
            .unwrap()
            .validate(&json!({
                "prompt":"clear solo male singer with soft acoustic guitar, warm pop vocal",
                "lyrics":"[Verse]\nMorning finds my window open\nSunlight paints the air",
                "language":"en","bpm":110,"durationSeconds":seconds,"seed":234
            }))
            .unwrap();
        let pcm = render(FsPath::new(&dir), &params, &AtomicU8::new(0)).unwrap();
        assert_eq!(pcm.len(), seconds.parse::<usize>().unwrap() * 96000);
        assert!(pcm.iter().any(|x| x.abs() > 0.001));
        assert!(pcm
            .as_chunks::<2>()
            .0
            .iter()
            .any(|x| (x[0] - x[1]).abs() > 0.00001));
    }
    // Independent NumPy calculation with a single channel-first forward
    // pass over all 65 frames. Check both channels across the chunk seam.
    #[test]
    #[ignore = "requires the pinned ACE-Step package in MISO_ACE_DIR"]
    fn ace_checkpoint_decoder_matches_reference() {
        let dir = std::env::var_os("MISO_ACE_DIR").unwrap();
        let dev = local::device().unwrap();
        let decoder = Weights::open(FsPath::new(&dir), &PACKAGE.files[4], &dev).unwrap();
        let latent = (0..65 * 64)
            .map(|i| ((i * 17) % 47) as f32 / 23. - 1.)
            .collect::<Vec<_>>();
        let x = Tensor::from_vec(latent, (65, 64), &dev).unwrap();
        let pcm = vae::decode(&decoder, &x, &AtomicU8::new(0)).unwrap();
        assert_eq!(pcm.len(), 65 * 1920 * 2);
        for (i, expected) in [
            (0, -0.07118895),
            (1, -0.06658725),
            (1843, 0.11414931),
            (62003, 0.19956337),
            (245758, 0.14816725),
            (245759, 0.1782836),
            (245760, 0.17062515),
            (245761, 0.19750936),
            (246812, -0.12281366),
            (249599, -0.3668503),
        ] {
            assert!(
                (pcm[i] - expected).abs() < 3e-4,
                "sample {i}: {} vs {expected}",
                pcm[i]
            );
        }
    }
}
