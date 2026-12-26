use super::*;
use std::ops::Range;

const RATE: usize = 48000;
pub(super) const HOP: usize = vae::HOP;

pub(in crate::library::jobs) fn check_source(info: &Value) -> Result<(), Error> {
    if info["format"] != "wav" || !matches!(info["channels"].as_u64(), Some(1 | 2)) {
        return Err(bad("Local ACE-Step requires a mono or stereo PCM WAV"));
    }
    if !info["durationSeconds"]
        .as_f64()
        .is_some_and(|d| (1.0..=300.).contains(&d))
    {
        return Err(bad("Choose a WAV between 1 and 300 seconds"));
    }
    Ok(())
}

fn load_pcm(path: &FsPath, root: &FsPath, project: &str) -> Result<Vec<f32>, Error> {
    let mut wav = decode::Wave::open(path)?;
    if wav.channels > 2
        || wav.frames < wav.rate
        || u64::from(wav.frames) > 300 * u64::from(wav.rate)
    {
        return Err(bad("Choose a mono or stereo WAV between 1 and 300 seconds"));
    }
    let converted;
    if wav.rate != RATE as u32 {
        converted = storage::stage(root, project)?;
        stage::convert(path, &converted, Some(RATE as u32), false)?;
        wav = decode::Wave::open(converted.path())?;
    }
    let mut pcm = Vec::with_capacity(wav.frames as usize * 2);
    let mut sample = [0.; 4];
    for _ in 0..wav.frames {
        wav.frame(&mut sample)?;
        pcm.extend([sample[0], sample[wav.channels - 1]]);
    }
    Ok(pcm)
}

// All ranges here refer to stereo frames, not individual samples. Model
// context starts on the global latent grid, even for a fractional edit.
pub struct Source {
    pcm: Vec<f32>,
    window: Range<usize>,
    edit: Option<Range<usize>>,
    strength: f64,
}
impl Source {
    fn new(pcm: Vec<f32>, task: &str, p: &Value) -> Result<Self, Error> {
        let n = pcm.len() / 2;
        let mut window = 0..n;
        let edit = if task == REPAINT {
            let index = |name: &str| -> Result<usize, Error> {
                Ok((p[name].as_f64().ok_or_else(missing)? * RATE as f64).round() as usize)
            };
            let start = index("regionStart")?;
            let end = index("regionEnd")?.min(n);
            if end <= start {
                return Err(bad("Select at least one audio frame to repaint"));
            }
            // Limit work for short edits on long tracks to eight seconds of
            // musical context on either side, plus the requested section.
            window.start = start.saturating_sub(8 * RATE) / HOP * HOP;
            window.end = (end + 8 * RATE).next_multiple_of(HOP).min(n);
            Some(start..end)
        } else {
            None
        };
        Ok(Self {
            pcm,
            window,
            edit,
            strength: p["strength"].as_f64().unwrap_or(1.),
        })
    }
    pub fn vocal_span(&self) -> Range<usize> {
        match &self.edit {
            Some(edit) => {
                (edit.start - self.window.start) / HOP..(edit.end - self.window.start).div_ceil(HOP)
            }
            None => 0..self.frames(),
        }
    }
    pub fn frames(&self) -> usize {
        self.window.len().div_ceil(HOP)
    }
    pub fn context(
        &self,
        w: &Weights,
        vae: &Weights,
        silence: &Tensor,
        seed: u64,
        progress: &AtomicU8,
    ) -> candle_core::Result<dit::Context> {
        let raw = &self.pcm[self.window.start * 2..self.window.end * 2];
        let x = vae::encode(vae, raw, seed, progress)?;
        if let Some(edit) = &self.edit {
            let start = (edit.start - self.window.start) / HOP;
            let end = (edit.end - self.window.start).div_ceil(HOP);
            dit::Context::repaint(
                x,
                &silence.narrow(0, 0, self.frames())?,
                start..end,
                self.strength,
            )
        } else {
            dit::Context::full(cover::condition(w, &x, silence)?)
        }
    }
    pub fn finish(mut self, mut audio: Vec<f32>) -> Vec<f32> {
        let Some(edit) = self.edit else {
            audio.truncate(self.pcm.len());
            return audio;
        };
        // Entire fade lies inside the requested span. No normalization
        // of the original samples before or after the edit.
        let fade = (RATE / 20).min(edit.len() / 2);
        let start = (edit.start - self.window.start) * 2;
        let peak = audio[start..start + edit.len() * 2]
            .iter()
            .fold(1f32, |a, x| a.max(x.abs()));
        for i in edit.clone() {
            let edge = (i - edit.start).min(edit.end - 1 - i);
            let w = if edge >= fade {
                1.
            } else {
                0.5 - 0.5 * (std::f32::consts::PI * (edge + 1) as f32 / (fade + 1) as f32).cos()
            };
            for c in 0..2 {
                let value = audio[(i - self.window.start) * 2 + c] / peak;
                self.pcm[2 * i + c] = self.pcm[2 * i + c] * (1. - w) + value * w;
            }
        }
        self.pcm
    }
}

pub(in crate::library::jobs) fn source_pcm(
    db: &Connection,
    root: &FsPath,
    job: &Value,
) -> Result<Vec<f32>, Error> {
    let project = super::super::text(job, "projectId")?;
    let link = job["inputs"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["role"] == "source"))
        .ok_or_else(missing)?;
    let id = super::super::text(link, "assetId")?;
    check_source(&one_asset(db, &project, &id)?)?;
    load_pcm(&storage::file(root, &project, &id, "wav")?, root, &project)
}

pub(in crate::library::jobs) fn repaint(
    dir: &FsPath,
    pcm: Vec<f32>,
    mut params: Value,
    progress: &AtomicU8,
) -> Result<Vec<f32>, Error> {
    let source = Source::new(pcm, REPAINT, &params)?;
    params["durationSeconds"] = json!(source.window.len().div_ceil(RATE));
    render(dir, &params, Some(source), progress)
}

pub(in crate::library::jobs) fn render_source(
    db: &Connection,
    root: &FsPath,
    dir: &FsPath,
    job: &Value,
    params: &Value,
    progress: &AtomicU8,
) -> Result<Vec<f32>, Error> {
    let task = super::super::text(job, "taskId")?;
    let source = Source::new(source_pcm(db, root, job)?, &task, params)?;
    if source.strength == 0. {
        return Ok(source.pcm);
    }
    let mut p = params.clone();
    p["durationSeconds"] = json!(source.window.len().div_ceil(RATE));
    render(dir, &p, Some(source), progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splice_never_changes_the_outside_or_length() {
        let original = vec![0.25; 50 * RATE * 2 + 26];
        let p = json!({"regionStart":18.123,"regionEnd":20.234,"strength":0.7});
        let s = Source::new(original.clone(), REPAINT, &p).unwrap();
        assert!(s.window.start > 0 && s.window.end < original.len() / 2);
        let n = s.frames();
        let out = s.finish(vec![-2.; 2 * n * HOP]);
        let a = 2 * 869904;
        let b = 2 * 971232;
        assert_eq!(&out[..a], &original[..a]);
        assert_eq!(&out[b..], &original[b..]);
        assert_eq!(out[a + 6000], -1.);
        assert!(out[a] > 0.24 && out[b - 1] > 0.24);
    }
}
