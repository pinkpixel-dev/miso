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
mod cover;
mod dit;
mod lyrics;
mod ordered;
mod presence;
mod remix;
mod vae;
mod weights;
pub(super) use remix::{check_source, render_source, repaint, source_pcm};
use weights::Weights;

pub(in crate::library) const COVER: &str = "remix.cover";
pub(in crate::library) const REPAIR: &str = "remix.repair";
pub(in crate::library) const REPAINT: &str = "remix.repaint";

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
        "summary":"Generate songs, cover a WAV or repaint a selected section locally. The first install downloads 6.33 GB from Hugging Face.",
        "tasks":["music"],"languages":["multilingual"],"packages":[package]})
}

fn field<'a>(p: &'a Value, k: &str, default: &'a str) -> &'a str {
    p[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}

pub(super) fn chorus(tag: &str) -> bool {
    if !tag.starts_with('[') || !tag.ends_with(']') {
        return false;
    }
    let label = tag.trim_matches(['[', ']']).to_ascii_lowercase();
    matches!(label.as_str(), "final chorus" | "last chorus" | "chorus")
        || label
            .strip_prefix("chorus ")
            .is_some_and(|v| v == "final" || v.parse::<usize>().is_ok())
}

// Expand only explicit repeat cues. A bare [Chorus] might intentionally
// introduce a variation. Store the expanded words with the take for reuse.
fn expand_chorus(lyrics: &str) -> Result<String, Error> {
    let mut output = String::new();
    let mut chorus = Vec::new();
    let mut collecting = false;
    for line in lyrics.lines() {
        let tag = line.trim();
        if tag.starts_with('[') && tag.ends_with(']') {
            collecting = tag.eq_ignore_ascii_case("[chorus]");
            if collecting {
                chorus.clear()
            }
        }
        if tag.eq_ignore_ascii_case("[repeat chorus]") {
            if chorus.is_empty() {
                return Err(bad("Write a [Chorus] with lyrics before [Repeat Chorus]"));
            }
            output.push_str("[Chorus]\n");
            output.push_str(&chorus.join("\n"));
        } else {
            if collecting && !tag.is_empty() && !tag.eq_ignore_ascii_case("[chorus]") {
                chorus.push(line);
            }
            output.push_str(line);
        }
        output.push('\n');
        if output.len() > 48000 {
            return Err(bad("Shorten the repeated lyrics"));
        }
    }
    if output.trim_end().chars().count() > 12000 {
        return Err(bad("Shorten the repeated lyrics"));
    }
    Ok(output.trim_end().to_owned())
}

pub(super) fn validate(task: &str, p: &mut Value) -> Result<(), Error> {
    if !matches!(task, REPAINT | REPAIR) && field(p, "prompt", "").is_empty() {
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
    let lyrics = field(p, "lyrics", "");
    if lyrics
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("[repeat chorus]"))
    {
        p["lyrics"] = json!(expand_chorus(lyrics)?);
    }
    if !field(p, "language", "en")
        .chars()
        .all(|c| c.is_ascii_alphabetic() || c == '-')
    {
        return Err(bad("Enter a vocal language code such as en or fr"));
    }
    if task == REPAIR || review::enabled(p) {
        review::validate(p)?;
        if p["repairScope"] == "final"
            && !field(p, "lyrics", "")
                .lines()
                .any(|line| chorus(line.trim()))
        {
            return Err(bad("Mark the last chorus with [Chorus] or [Final Chorus]"));
        }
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

fn inputs(p: &Value, instruction: &str) -> (String, String) {
    let prompt = field(p, "prompt", "");
    let lyrics = field(p, "lyrics", "[Instrumental]");
    let mut prompt = prompt.to_string();
    if !lyrics.eq_ignore_ascii_case("[instrumental]") {
        let style = match field(p, "vocalStyle", "original") {
            "clear" => "clear close-miked lead vocal, precise diction, natural phrasing, sparse backing, dry studio vocals",
            "warm" => "warm intimate lead vocal, natural breath and dynamics, smooth legato, soft backing, gentle room ambience",
            _ => "",
        };
        if !style.is_empty() {
            if !prompt.is_empty() {
                prompt.push_str(", ");
            }
            prompt.push_str(style);
        }
    }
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
        "# Instruction\n{instruction}\n\n\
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

fn cache_bytes(dev: &Device) -> candle_core::Result<usize> {
    let mib = match std::env::var("MISO_ACE_CACHE_MIB") {
        Ok(v) => v
            .parse::<usize>()
            .ok()
            .filter(|&n| n <= 8192)
            .ok_or_else(|| {
                candle_core::Error::Msg("MISO_ACE_CACHE_MIB must be between 0 and 8192".into())
            })?,
        Err(_) if dev.is_cuda() => 1024,
        Err(_) => 192,
    };
    Ok(mib * 1024 * 1024)
}

// Device-to-host staging also works on PCIe systems without peer access.
// Only activations cross shards. Each card owns its cached weights.
fn transfer(t: &Tensor, dst: &Device) -> candle_core::Result<Tensor> {
    if t.device().same_device(dst) {
        return Ok(t.clone());
    }
    t.to_device(&Device::Cpu)?.to_device(dst)
}

// Hold verified checkpoint files for one job, including alternate takes
// and automatic edits. Each pass still gets a fresh bounded device cache.
pub(in crate::library::jobs) struct Session<'a> {
    dir: &'a FsPath,
    files: Option<[Weights; 3]>,
}

impl<'a> Session<'a> {
    pub(in crate::library::jobs) fn new(dir: &'a FsPath) -> Self {
        Self { dir, files: None }
    }

    fn weights(&mut self) -> candle_core::Result<&[Weights; 3]> {
        if self.files.is_none() {
            let open = |i: usize| Weights::open(self.dir, &PACKAGE.files[i], &Device::Cpu);
            self.files = Some([open(2)?, open(3)?, open(4)?]);
        }
        Ok(self.files.as_ref().expect("verified ACE-Step files"))
    }
    pub(in crate::library::jobs) fn generate(
        &mut self,
        p: &Value,
        progress: &AtomicU8,
    ) -> Result<Vec<f32>, Error> {
        self.render(p, None, progress)
    }
    fn render(
        &mut self,
        p: &Value,
        source: Option<remix::Source>,
        progress: &AtomicU8,
    ) -> Result<Vec<f32>, Error> {
        let devices = local::ace_devices()
            .map_err(|e| failed(&format!("Local ACE-Step device initialization failed: {e}")))?;
        render_on(self, p, source, progress, &devices)
    }
}

fn render_on(
    session: &mut Session<'_>,
    p: &Value,
    source: Option<remix::Source>,
    progress: &AtomicU8,
    devices: &[Device],
) -> Result<Vec<f32>, Error> {
    let dir = session.dir;
    let files = PACKAGE.files;
    let tokenizer = tokenizers::Tokenizer::from_bytes(files[0].read(&dir.join(files[0].name))?)
        .map_err(|_| failed("Cannot load the ACE-Step tokenizer"))?;
    let instruction = match &source {
        None => "Fill the audio semantic mask based on the given conditions:",
        Some(_) if !p["regionStart"].is_null() => {
            "Repaint the mask area based on the given conditions:"
        }
        Some(_) => "Generate audio semantic tokens based on the given conditions:",
    };
    let (caption, words) = inputs(p, instruction);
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
    let sung = field(p, "lyrics", "");
    let lyrics_start = if sung.is_empty() || sung.eq_ignore_ascii_case("[instrumental]") {
        None
    } else {
        let prefix = words.split_once("# Lyric\n").ok_or_else(missing)?.0;
        Some(tokenize(format!("{prefix}# Lyric\n"), "language", 64)?.len())
    };
    let offset = words.len() - "<|endoftext|>".len() - sung.len();
    let words = tokenize(words, "lyrics", 2048)?;
    let lyric_range = lyrics_start.map_or(0..0, |start| start..words.len().saturating_sub(1));
    let focus = p["lyricFocus"].as_f64().unwrap_or(1.);
    let raw = files[1].read(&dir.join(files[1].name))?;
    let frames = match &source {
        Some(s) => s.frames(),
        None => p["durationSeconds"].as_u64().ok_or_else(missing)? as usize * 25,
    };
    let decoded = source
        .as_ref()
        .map_or(0..frames, remix::Source::decode_span);
    let span = source.as_ref().map_or(0..frames, remix::Source::vocal_span);
    let timing = if field(p, "lyricGuide", "lines") == "ordered" {
        ordered::plan(sung, offset, words.get_offsets(), span, 1.)
    } else {
        lyrics::Timing::new(
            sung,
            offset,
            words.get_offsets(),
            span,
            p["lyricTiming"].as_f64().unwrap_or(0.) as f32,
        )
    };
    let seed = p["seed"].as_u64().ok_or_else(missing)?;
    let infer = || -> candle_core::Result<Vec<f32>> {
        let dev = devices[0].clone();
        let budget = cache_bytes(&dev)?;
        let silence = silence(raw, &dev)?;
        let handles = session.weights()?;
        let qwen = handles[0].on(&dev);
        let mut w = handles[1].on(&dev);
        w.configure_precision()?;
        let decoder = handles[2].on(&dev);
        progress.store(3, Ordering::Relaxed);
        let cond = dit::condition(&qwen, &w, caption.get_ids(), words.get_ids(), &silence)?;
        let context = match &source {
            Some(s) => s.context(&w, &decoder, &silence, seed, progress)?,
            None => dit::Context::full(silence.narrow(0, 0, frames)?)?,
        };
        progress.store(18, Ordering::Relaxed);
        let cond = attention::Condition::new(
            cond,
            lyric_range,
            focus,
            timing.as_ref(),
            frames.div_ceil(2),
        )?;
        let shards = dit::shards(&w, &cond, devices, frames, budget)?;
        let x = dit::sample(&w, shards, context, seed, progress)?;
        drop(w);
        drop(cond);
        vae::decode_on(
            &decoder,
            &x.narrow(0, decoded.start, decoded.len())?,
            progress,
            devices,
        )
    };
    let mut audio = infer().map_err(|e| {
        tracing::error!("ACE-Step: {e}");
        failed(&format!("Local ACE-Step generation failed: {e}"))
    })?;
    if !sung.is_empty() && !sung.eq_ignore_ascii_case("[instrumental]") {
        presence::apply(&mut audio, p["vocalPresence"].as_f64().unwrap_or(0.));
        presence::de_ess(&mut audio, p["deEss"].as_f64().unwrap_or(0.));
    }
    if audio.len() != decoded.len() * 1920 * 2 || audio.iter().any(|x| !x.is_finite()) {
        return Err(failed("Invalid ACE-Step waveform"));
    }
    Ok(match source {
        Some(s) => s.finish(audio),
        None => audio,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeat_cues_reuse_only_the_last_supplied_chorus() {
        assert!(expand_chorus("[Verse]\nLine one\n[Repeat Chorus]").is_err());
        let song="[Chorus]\nFirst line\n[Verse]\nAnother line\n[Chorus]\nSecond line\nThird line\n[repeat chorus]";
        let task = registry::task(TASK, ID).unwrap();
        let p = task
            .validate(&json!({"prompt":"folk","lyrics":song}))
            .unwrap();
        assert_eq!(p["lyrics"],"[Chorus]\nFirst line\n[Verse]\nAnother line\n[Chorus]\nSecond line\nThird line\n[Chorus]\nSecond line\nThird line");
        assert_eq!(task.validate(&p).unwrap(), p);
    }
    #[test]
    fn vocal_direction_preserves_words_and_skips_instrumentals() {
        let original = json!({"prompt":"jazz","lyrics":"[Verse]\nAf en toe"});
        let (caption, words) = inputs(&original, "task");
        for (style, description) in [("clear", "precise diction"), ("warm", "smooth legato")] {
            let mut p = original.clone();
            p["vocalStyle"] = json!(style);
            let (directed, sung) = inputs(&p, "task");
            assert!(directed.contains(description));
            assert!(directed.contains("jazz"));
            assert!(!caption.contains(description));
            assert_eq!(words, sung);
            p["lyrics"] = json!("");
            assert_eq!(
                inputs(&p, "task"),
                inputs(&json!({"prompt":"jazz"}), "task")
            );
        }
    }
    #[test]
    fn captions_and_lyrics_are_separate() {
        let task = registry::task(TASK, ID).unwrap();
        let p = task.validate(&json!({"prompt":"soft folk"})).unwrap();
        assert!(p["seed"].is_u64());
        assert_eq!(p["lyricFocus"], 1);
        let (caption, words) = inputs(&p, "instruction");
        assert!(caption.contains("- duration: 180 seconds"));
        assert!(words.contains("[Instrumental]"));
        let (caption, words) = inputs(
            &json!({"prompt":"soul","language":"fr","lyrics":"[Verse]\nLe ciel se déplie","durationSeconds":90,"bpm":105}),
            "instruction",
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
        let start = std::time::Instant::now();
        let pcm = Session::new(FsPath::new(&dir))
            .generate(&params, &AtomicU8::new(0))
            .unwrap();
        let elapsed = start.elapsed().as_secs_f64();
        eprintln!(
            "ACE-Step rendered {seconds} s in {elapsed:.2} s ({:.2}x real time)",
            seconds.parse::<f64>().unwrap() / elapsed
        );
        assert_eq!(pcm.len(), seconds.parse::<usize>().unwrap() * 96000);
        assert!(pcm.iter().any(|x| x.abs() > 0.001));
        assert!(pcm
            .as_chunks::<2>()
            .0
            .iter()
            .any(|x| (x[0] - x[1]).abs() > 0.00001));
    }
    #[test]
    #[ignore = "requires the pinned ACE-Step package in MISO_ACE_DIR"]
    fn ace_checkpoint_sharded_replay() {
        let dir = std::env::var_os("MISO_ACE_DIR").unwrap();
        let params = registry::task(TASK, ID)
            .unwrap()
            .validate(&json!({
                "prompt":"soft acoustic guitar with a solo singer",
                "lyrics":"[Verse]\nMorning finds my window open\nSunlight paints the air",
                "language":"en","bpm":110,"durationSeconds":5,"seed":234,
                "lyricTiming":1,"vocalStyle":"clear"
            }))
            .unwrap();
        // Exercise layer ownership, both K/V caches and concurrent decoder
        // workers on CPU even when NVIDIA devices are not attached.
        let run = |devices: &[Device]| {
            let progress = AtomicU8::new(0);
            let pcm = render_on(
                &mut Session::new(FsPath::new(&dir)),
                &params,
                None,
                &progress,
                devices,
            )
            .unwrap();
            assert_eq!(progress.load(Ordering::Relaxed), 99);
            assert_eq!(pcm.len(), 5 * 96000);
            pcm
        };
        let single = run(&[Device::Cpu]);
        let dual = run(&[Device::Cpu, Device::Cpu]);
        assert!(single == dual, "CPU shard scheduling changed the waveform");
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
