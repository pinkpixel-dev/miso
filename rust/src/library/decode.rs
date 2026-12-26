use super::*;
use std::{
    fs::File,
    io::{BufReader, Read},
    path::Path as FsPath,
};
use symphonia::core::{
    codecs::{CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3},
    io::MediaSourceStream,
    probe::Hint,
};

pub(super) struct Facts {
    pub format: &'static str,
    pub rate: u32,
    pub channels: usize,
    pub duration: Option<f64>,
}

fn invalid() -> Error {
    err(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "Could not decode this audio file",
    )
}

pub(super) fn probe(path: &FsPath) -> Result<Facts, Error> {
    let mut file = File::open(path).map_err(storage::io_error)?;
    let mut header = [0; 12];
    file.read_exact(&mut header).map_err(|_| invalid())?;
    let wave = &header[..4] == b"RIFF" && &header[8..] == b"WAVE";
    let m4a = &header[4..] == b"ftypM4A ";
    let stream = MediaSourceStream::new(
        Box::new(File::open(path).map_err(storage::io_error)?),
        Default::default(),
    );
    let mut reader = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            stream,
            &Default::default(),
            &Default::default(),
        )
        .map_err(|_| invalid())?
        .format;
    let track = reader.default_track().ok_or_else(invalid)?;
    let id = track.id;
    let params = &track.codec_params;
    let format = match params.codec {
        _ if wave => "wav",
        CODEC_TYPE_FLAC => "flac",
        CODEC_TYPE_MP3 => "mp3",
        CODEC_TYPE_AAC | CODEC_TYPE_ALAC if m4a && reader.tracks().len() == 1 => "m4a",
        _ => return Err(invalid()),
    };
    let duration = params.time_base.zip(params.n_frames).map(|(base, n)| {
        let t = base.calc_time(n);
        t.seconds as f64 + t.frac
    });
    let mut decoder = symphonia::default::get_codecs()
        .make(params, &Default::default())
        .map_err(|_| invalid())?;
    // A recognized container alone is insufficient. Require a decodable packet.
    loop {
        let packet = reader.next_packet().map_err(|_| invalid())?;
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(|_| invalid())?;
        if decoded.frames() == 0 {
            continue;
        }
        let spec = decoded.spec();
        return Ok(Facts {
            format,
            rate: spec.rate,
            channels: spec.channels.count(),
            duration,
        });
    }
}

pub(super) struct Wave {
    reader: hound::WavReader<BufReader<File>>,
    pub rate: u32,
    pub channels: usize,
    pub frames: u32,
    scale: Option<f32>,
}
impl Wave {
    pub fn open(path: &FsPath) -> Result<Self, Error> {
        let file = File::open(path).map_err(storage::io_error)?;
        let reader = hound::WavReader::new(BufReader::new(file)).map_err(|_| invalid())?;
        let spec = reader.spec();
        if !(1..=4).contains(&spec.channels) || spec.sample_rate == 0 || reader.duration() == 0 {
            return Err(invalid());
        }
        let scale = match (spec.sample_format, spec.bits_per_sample) {
            (hound::SampleFormat::Float, 32) => None,
            (hound::SampleFormat::Int, bits @ (8 | 16 | 24 | 32)) => {
                Some((1_u32 << (bits - 1)) as f32)
            }
            _ => return Err(invalid()),
        };
        Ok(Self {
            rate: spec.sample_rate,
            channels: spec.channels as usize,
            frames: reader.duration(),
            reader,
            scale,
        })
    }

    pub fn frame(&mut self, out: &mut [f32; 4]) -> Result<(), Error> {
        for x in &mut out[..self.channels] {
            *x = match self.scale {
                Some(scale) => {
                    self.reader
                        .samples::<i32>()
                        .next()
                        .ok_or_else(invalid)?
                        .map_err(|_| invalid())? as f32
                        / scale
                }
                None => self
                    .reader
                    .samples::<f32>()
                    .next()
                    .ok_or_else(invalid)?
                    .map_err(|_| invalid())?,
            };
            if !x.is_finite() {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

// Same floor boundaries as src/shared/peaks.ts. A short recording can put
// the same frame in multiple buckets, so keep the previous frame available.
pub(super) fn peaks(path: &FsPath) -> Result<Vec<Vec<f64>>, Error> {
    const N: u64 = 2048;
    let mut wave = Wave::open(path)?;
    let frames = wave.frames as u64;
    let mut out = vec![Vec::with_capacity(N as usize); wave.channels];
    let mut frame = [0.; 4];
    let mut next = 0;
    for bucket in 0..N {
        let start = bucket * frames / N;
        let end = ((bucket + 1) * frames / N).max(start + 1);
        let mut loud = [0_f32; 4];
        for i in start..end {
            if i == next {
                wave.frame(&mut frame)?;
                next += 1;
            }
            for c in 0..wave.channels {
                loud[c] = loud[c].max(frame[c].abs());
            }
        }
        for (channel, peak) in out.iter_mut().zip(loud) {
            channel.push((f64::from(peak.min(1.)) * 1000.).round() / 1000.);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_match_original_fixtures() {
        let fixtures = FsPath::new("../src/server/library/fixtures");
        for format in ["wav", "flac", "mp3", "m4a"] {
            let f = probe(&fixtures.join(format!("tone.{format}"))).unwrap();
            assert_eq!(f.format, format);
            assert_eq!((f.rate, f.channels), (44100, 2));
            assert!((0.5..2.0).contains(&f.duration.unwrap()));
        }
        for name in ["video.mp4", "not-audio.wav"] {
            assert!(probe(&fixtures.join(name)).is_err());
        }
    }
}
