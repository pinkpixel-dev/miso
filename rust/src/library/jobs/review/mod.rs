use super::*;
use local::{FileSpec, Package};
use std::{path::Path as FsPath, sync::atomic::Ordering};

mod align;
mod audio;
mod chorus;
mod cleanup;
mod recovery;
mod repair;
mod timing;
mod whisper;
pub(super) use repair::run as repair_song;

pub(in crate::library) fn enabled(p: &Value) -> bool {
    matches!(
        p["lyricCheck"].as_str(),
        Some("report" | "compare" | "repair" | "quick" | "verse")
    )
}

pub(in crate::library) const ID: &str = "rust-whisper-base-en";
pub(in crate::library) const PACKAGE: &Package = &Package {
    id: ID,
    folder: "whisper-base.en",
    label: "Whisper base.en (local lyric check)",
    base: "https://huggingface.co/openai/whisper-base.en/resolve/911407f4214e0e1d82085af863093ec0b66f9cd6/",
    files: &[
        FileSpec {
            name: "model.safetensors",
            size: 290401888,
            sha: "d4dd5542fd6a1d35639e21384238f3bfe6c557c849d392b5905d33ee29e71db5",
        },
        FileSpec {
            name: "tokenizer.json",
            size: 2405679,
            sha: "5eb60cec1e77aeeb6869a2bb5a8e01a84c3fe5d072d75369343021fe6f5310d0",
        },
        FileSpec {
            name: "config.json",
            size: 1937,
            sha: "160c1df40a60d4ef5a6014d536fd845c33aabfd1f318458ac7f87cfe91ebbe76",
        },
    ],
};
fn reader(dir: &FsPath) -> Result<whisper::Reader, Error> {
    let read = |i: usize| PACKAGE.files[i].read(&dir.join(PACKAGE.files[i].name));
    whisper::Reader::load(&read(0)?, &read(1)?, &read(2)?)
        .map_err(|e| failed(&format!("Whisper model load failed: {e}")))
}

pub(in crate::library) async fn family(s: &AppState) -> Value {
    let package = PACKAGE.info(s).await;
    json!({"id":ID,"family":"lyric_check","displayName":"Whisper base.en · Rust",
        "summary":"Optional local check for English ACE-Step vocals. Compare the sung words with your lyrics and flag possible omissions or extra repeats.",
        "tasks":["Lyric check"],"languages":["en"],"packages":[package]})
}

pub(super) fn validate(p: &Value) -> Result<(), Error> {
    let lang = p["language"].as_str().unwrap_or("en").trim();
    if !lang
        .split('-')
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("en"))
    {
        return Err(bad(
            "English lyric check requires English vocals. Turn the check off for other languages.",
        ));
    }
    if !align::has_words(p["lyrics"].as_str().unwrap_or("")) {
        return Err(bad("Enter lyrics to use English lyric check"));
    }
    Ok(())
}

struct Candidate {
    pcm: Vec<f32>,
    score: align::Score,
    transcript: String,
    guide: String,
    timing: f64,
}

impl Candidate {
    fn summary(&self) -> Value {
        json!({"guide":self.guide,"timing":self.timing,"score":self.score,"penalty":self.score.penalty()})
    }
}

fn alternate(p: &Value) -> Value {
    let mut next = p.clone();
    if p["lyricGuide"] == "ordered" {
        next["lyricGuide"] = json!("lines");
        if next["lyricTiming"].as_f64().unwrap_or(0.) == 0. {
            next["lyricTiming"] = json!(1);
        }
    } else {
        next["lyricGuide"] = json!("ordered");
    }
    next
}

fn select(
    p: &Value,
    mut run: impl FnMut(&Value, u8) -> Result<Candidate, Error>,
) -> Result<(Vec<f32>, Value), Error> {
    let mut best = run(p, 0)?;
    let mut takes = vec![best.summary()];
    let mut selected = 0;
    let mut retry_failed = false;
    if p["lyricCheck"] == "compare" && best.score.edits > 0 {
        match run(&alternate(p), 2) {
            Ok(other) => {
                takes.push(other.summary());
                if other.score.penalty() < best.score.penalty() {
                    best = other;
                    selected = 1;
                }
            }
            Err(_) => {
                // Keep a successfully generated and scored first take.
                retry_failed = true;
                tracing::warn!("ACE-Step alternate take failed. Keeping first take");
            }
        }
    }
    let report = json!({"selected":selected,"takes":takes,"transcript":best.transcript,"retryFailed":retry_failed});
    Ok((best.pcm, report))
}

pub(super) fn generate(
    dir: &FsPath,
    p: &Value,
    queue: &Queue,
) -> Result<(Vec<f32>, Option<Value>), Error> {
    let progress = &queue.decoded_percent;
    let mut session = ace::Session::new(dir);
    if matches!(p["lyricCheck"].as_str(), Some("repair" | "quick" | "verse")) {
        let mut pcm = session.generate(p, progress)?;
        // Work at the published volume so edits never rescale good sections.
        let peak = pcm.iter().fold(1f32, |m, x| m.max(x.abs()));
        for v in &mut pcm {
            *v = (*v / peak * 32767.).round() / 32768.;
        }
        let (pcm, report) = repair::run(dir, p, queue, pcm, Some(session), None)?;
        return Ok((pcm, Some(report)));
    }
    if !enabled(p) {
        return Ok((session.generate(p, progress)?, None));
    }
    validate(p)?;
    let whisper = reader(&dir.with_file_name(PACKAGE.folder))?;
    let (pcm, report) = select(p, |params, phase| {
        progress.store(0, Ordering::Relaxed);
        queue.lyric_phase.store(phase, Ordering::Relaxed);
        let pcm = session.generate(params, progress)?;
        queue.lyric_phase.store(phase + 1, Ordering::Relaxed);
        let transcript = whisper
            .transcribe(&pcm)
            .map_err(|e| failed(&format!("Lyric check failed: {e}")))?;
        let score = align::compare(params["lyrics"].as_str().unwrap_or(""), &transcript);
        let guide = params["lyricGuide"].as_str().unwrap_or("lines").to_owned();
        let timing = params["lyricTiming"].as_f64().unwrap_or(0.);
        Ok(Candidate {
            pcm,
            score,
            transcript,
            guide,
            timing,
        })
    })?;
    Ok((pcm, Some(report)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn trial(p: &Value, transcript: &str, value: f32) -> Candidate {
        Candidate {
            pcm: vec![value],
            transcript: transcript.into(),
            score: align::compare("morning sun lights the field", transcript),
            guide: p["lyricGuide"].as_str().unwrap().to_owned(),
            timing: p["lyricTiming"].as_f64().unwrap_or_default(),
        }
    }

    #[test]
    fn compare_preserves_inputs_and_saves_the_closer_performance() {
        let p = json!({"lyricCheck":"compare","lyricGuide":"lines","seed":42,"lyrics":"morning sun lights the field"});
        let (pcm, report) = select(&p, |params, i| {
            assert_eq!(params["seed"], 42);
            assert_eq!(params["lyrics"], p["lyrics"]);
            if i == 0 {
                Ok(trial(params, "morning sun morning sun the field", 0.))
            } else {
                Ok(trial(params, "morning sun lights the field", 1.))
            }
        })
        .unwrap();
        assert_eq!(pcm, [1.]);
        assert_eq!(report["selected"], 1);
        assert_eq!(report["takes"][1]["guide"], "ordered");
        assert_eq!(report["takes"][1]["score"]["edits"], 0);
    }

    #[test]
    fn skip_redundant_retries_and_preserve_original_on_failure_or_tie() {
        let p = json!({"lyricCheck":"compare","lyricGuide":"ordered"});
        let (_, r) = select(&p, |p, i| {
            assert_eq!(i, 0);
            Ok(trial(p, "morning sun lights the field", 0.))
        })
        .unwrap();
        assert_eq!(r["takes"].as_array().unwrap().len(), 1);
        for fail in [true, false] {
            let (pcm, r) = select(&p, |p, i| {
                if i == 2 && fail {
                    return Err(failed("second render"));
                }
                Ok(trial(p, "morning sun", i as f32))
            })
            .unwrap();
            assert_eq!(pcm, [0.]);
            assert_eq!(r["selected"], 0);
            assert_eq!(r["retryFailed"], fail);
        }
        let (_, r) = select(
            &json!({"lyricCheck":"report","lyricGuide":"ordered"}),
            |p, i| {
                assert_eq!(i, 0);
                Ok(trial(p, "morning", 0.))
            },
        )
        .unwrap();
        assert_eq!(r["takes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn require_english_lyrics_only_when_requested() {
        let task = registry::task(ace::TASK, ace::ID).unwrap();
        assert!(task
            .validate(&json!({"prompt":"guitar","language":"fr","lyrics":"Bonjour"}))
            .is_ok());
        for lyrics in ["", "[Instrumental]", "[Verse]"] {
            assert!(task
                .validate(&json!({"prompt":"guitar","lyricCheck":"report","lyrics":lyrics}))
                .is_err());
        }
        assert!(task
            .validate(
                &json!({"prompt":"guitar","lyricCheck":"report","language":"fr","lyrics":"Bonjour"})
            )
            .is_err());
        let p=task.validate(&json!({"prompt":"guitar","lyricCheck":"compare","language":"en-GB","lyrics":"[Chorus]\nStay here\n[Repeat Chorus]"})).unwrap();
        assert_eq!(
            align::compare(p["lyrics"].as_str().unwrap(), "Stay here stay here").penalty(),
            0
        );
    }

    #[test]
    #[ignore = "requires MISO_WHISPER_DIR and a stereo 48 kHz PCM16 MISO_WHISPER_WAV"]
    fn whisper_checkpoint_transcribes() {
        let dir = std::env::var_os("MISO_WHISPER_DIR").unwrap();
        let model = reader(FsPath::new(&dir)).unwrap();
        let mut wav =
            hound::WavReader::open(std::env::var_os("MISO_WHISPER_WAV").unwrap()).unwrap();
        assert_eq!(wav.spec().channels, 2);
        assert_eq!(wav.spec().sample_rate, 48000);
        let pcm = wav
            .samples::<i16>()
            .map(|v| v.unwrap() as f32 / 32768.)
            .collect::<Vec<_>>();
        let reading = model.read(&pcm, true).unwrap();
        let result = reading.text();
        let centers = reading.centers;
        assert_eq!(align::normalize(&result).len(), centers.len());
        assert!(centers.is_sorted() && centers.last().is_some_and(|&t| t < pcm.len() / 2));
        println!("{result}");
        if let Some(file) = std::env::var_os("MISO_WHISPER_LYRICS") {
            let lyrics = std::fs::read_to_string(file).unwrap();
            let score = align::compare(&lyrics, &result);
            println!(
                "Review {}",
                json!({"penalty":score.penalty(),"score":score})
            );
        }
        assert!(!result.trim().is_empty());
    }
}
