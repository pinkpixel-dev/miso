//! Only fixed, revision-pinned assets can be fetched. All components must
//! pass verification before a package is published or loaded into Candle.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::SystemTime,
};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

pub(super) struct FileSpec {
    pub name: &'static str,
    pub size: u64,
    pub sha: &'static str,
}
pub(in crate::library) struct Package {
    pub id: &'static str,
    pub folder: &'static str,
    pub base: &'static str,
    pub(super) files: &'static [FileSpec],
    pub label: &'static str,
}

pub(super) fn package(id: &str) -> Option<&'static Package> {
    [
        ace::PACKAGE,
        musicgen::PACKAGE,
        roformer::install::PACKAGE,
        review::PACKAGE,
    ]
    .into_iter()
    .find(|p| p.id == id)
}

fn gpu_indices(name: &str) -> candle_core::Result<Vec<usize>> {
    if name == "cpu" {
        return Ok(vec![]);
    }
    if name == "cuda" {
        return Ok(vec![0]);
    }
    let Some(list) = name.strip_prefix("cuda:") else {
        candle_core::bail!("MISO_DEVICE must be cpu, cuda or cuda:N[,N...]")
    };
    let mut indices = Vec::new();
    for item in list.split(',') {
        let Ok(index) = item.parse::<usize>() else {
            candle_core::bail!("Invalid NVIDIA index in MISO_DEVICE: {item:?}")
        };
        if !item.bytes().all(|b| b.is_ascii_digit())
            || index > i32::MAX as usize
            || indices.contains(&index)
        {
            candle_core::bail!("MISO_DEVICE requires distinct, non-negative NVIDIA indices")
        }
        indices.push(index);
        if indices.len() > 24 {
            candle_core::bail!("ACE-Step supports up to 24 GPUs")
        }
    }
    Ok(indices)
}

fn cuda(index: usize) -> candle_core::Result<candle_core::Device> {
    #[cfg(feature = "cuda")]
    {
        candle_core::Device::new_cuda(index)
            .map_err(|e| candle_core::Error::Msg(format!("Cannot initialize cuda:{index}: {e}")))
    }
    #[cfg(not(feature = "cuda"))]
    candle_core::bail!("Rebuild with --features cuda for MISO_DEVICE=cuda:{index}")
}

fn configured_gpus() -> candle_core::Result<Vec<usize>> {
    gpu_indices(&std::env::var("MISO_DEVICE").unwrap_or_else(|_| "cpu".into()))
}

// Models that do not support sharding use the primary device.
pub(super) fn device() -> candle_core::Result<candle_core::Device> {
    match configured_gpus()?.first() {
        Some(&index) => cuda(index),
        None => Ok(candle_core::Device::Cpu),
    }
}

pub(super) fn ace_devices() -> candle_core::Result<Vec<candle_core::Device>> {
    let indices = configured_gpus()?;
    if indices.is_empty() {
        return Ok(vec![candle_core::Device::Cpu]);
    }
    let devices = indices
        .into_iter()
        .map(cuda)
        .collect::<candle_core::Result<Vec<_>>>()?;
    #[cfg(feature = "cuda")]
    for device in &devices {
        if let candle_core::Device::Cuda(gpu) = device {
            let stream = gpu.cuda_stream();
            let ctx = stream.context();
            let (major, minor) = ctx.compute_capability().map_err(candle_core::Error::wrap)?;
            tracing::info!(
                ordinal = ctx.ordinal(),
                major,
                minor,
                "ACE-Step CUDA device"
            );
            if major < 8 && std::env::var("MISO_ACE_PRECISION").as_deref() == Ok("bf16") {
                candle_core::bail!(
                    "ACE-Step BF16 requires compute capability 8.0 or newer on every GPU"
                )
            }
        }
    }
    Ok(devices)
}

#[cfg(test)]
#[test]
fn gpu_order_is_explicit_and_invalid_lists_fail() {
    assert!(gpu_indices("cpu").unwrap().is_empty());
    assert_eq!(gpu_indices("cuda").unwrap(), [0]);
    assert_eq!(gpu_indices("cuda:3,1,0").unwrap(), [3, 1, 0]);
    for name in [
        "cuda:",
        "cuda:0,0",
        "cuda:0,00",
        "cuda:0,",
        "cuda:0,-1",
        "cuda:0,abc",
        "cuda:0,2147483648",
        "cpu,1",
    ] {
        assert!(gpu_indices(name).is_err(), "{name}");
    }
    let ids = (0..25).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    assert!(gpu_indices(&format!("cuda:{ids}")).is_err());
}

impl FileSpec {
    fn check(&self, size: u64, hash: Sha256) -> Result<(), Error> {
        if size != self.size || format!("{:x}", hash.finalize()) != self.sha {
            return Err(failed(
                "Model checksum mismatch. Remove and reinstall the local package.",
            ));
        }
        Ok(())
    }
    pub(super) fn read(&self, path: &FsPath) -> Result<Vec<u8>, Error> {
        let f = fs::File::open(path).map_err(|_| bad("Install the local model in Models first"))?;
        if f.metadata().map_err(storage::io_error)?.len() != self.size {
            return Err(failed(
                "Model checksum mismatch. Remove and reinstall the local package.",
            ));
        }
        let mut buf = Vec::with_capacity(self.size as usize + 1);
        f.take(self.size + 1)
            .read_to_end(&mut buf)
            .map_err(storage::io_error)?;
        self.check(buf.len() as u64, Sha256::new().chain_update(&buf))?;
        Ok(buf)
    }
}

#[derive(Default)]
pub(in crate::library) struct Download {
    task: Option<tokio::task::AbortHandle>,
    bytes: Arc<AtomicU64>,
    started: Option<SystemTime>,
    error: Option<String>,
}

impl Package {
    pub fn dir(&self, s: &AppState) -> PathBuf {
        s.database.with_file_name("models").join(self.folder)
    }
    pub fn disk_bytes(&self, s: &AppState) -> u64 {
        self.files
            .iter()
            .filter_map(|f| self.dir(s).join(f.name).metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum()
    }
    pub async fn info(&self, s: &AppState) -> Value {
        let downloads = s.queue.local_download.lock().await;
        let dir = self.dir(s);
        let size: u64 = self.files.iter().map(|f| f.size).sum();
        let present = self
            .files
            .iter()
            .filter(|f| dir.join(f.name).is_file())
            .count();
        let mut pkg = json!({"id":self.id,"label":self.label,"precision":"F32",
            "installed":present==self.files.len(),"bytes":size,"recommended":true,
            "partial":present>0&&present<self.files.len()});
        if let Some(state) = downloads.get(self.id) {
            let status = if state.task.is_some() {
                "running"
            } else if state.error.is_some() {
                "failed"
            } else {
                "cancelled"
            };
            pkg["install"] = json!({"state":status,"downloadedBytes":state.bytes.load(Ordering::Relaxed),
                "totalBytes":size,"startedAt":httpdate::fmt_http_date(state.started.unwrap_or_else(SystemTime::now)),
                "updatedAt":httpdate::fmt_http_date(SystemTime::now())});
            if let Some(error) = &state.error {
                pkg["install"]["error"] = json!(error);
            }
        }
        pkg
    }

    pub async fn install(&'static self, s: &AppState) -> Result<(), Error> {
        let mut downloads = s.queue.local_download.lock().await;
        let dir = self.dir(s);
        if downloads.get(self.id).is_some_and(|s| s.task.is_some())
            || self.files.iter().any(|f| dir.join(f.name).exists())
        {
            return Err(conflict(
                "Model already present or downloading. Remove any partial install first.",
            ));
        }
        let queue = s.queue.clone();
        let bytes = Arc::new(AtomicU64::new(0));
        let progress = bytes.clone();
        let handle = tokio::spawn(async move {
            let result = self.download(&dir, &progress).await;
            // Cancellation aborts the task while this lock is held. Once
            // acquired, publication contains no await points.
            let mut downloads = queue.local_download.lock().await;
            match result.and_then(|temps| self.publish(&dir, temps)) {
                Ok(()) => {
                    downloads.remove(self.id);
                }
                Err(e) => {
                    if let Some(state) = downloads.get_mut(self.id) {
                        state.task = None;
                        state.error = Some(
                            e.1 .0["error"]
                                .as_str()
                                .unwrap_or("Download failed")
                                .to_owned(),
                        );
                    }
                }
            }
        });
        downloads.insert(
            self.id,
            Download {
                task: Some(handle.abort_handle()),
                bytes,
                started: Some(SystemTime::now()),
                error: None,
            },
        );
        Ok(())
    }

    fn publish(&self, dir: &FsPath, temps: Vec<NamedTempFile>) -> Result<(), Error> {
        // Keep temporary ownership of published paths until every move succeeds.
        let mut published = Vec::new();
        for (temp, spec) in temps.into_iter().zip(self.files) {
            let (file, temp) = temp.into_parts();
            drop(file);
            let target = dir.join(spec.name);
            let parent = target.parent().ok_or_else(missing)?;
            fs::create_dir_all(parent).map_err(storage::io_error)?;
            if parent.is_symlink() {
                return Err(bad("Unexpected model directory link"));
            }
            temp.persist_noclobber(&target)
                .map_err(|e| storage::io_error(e.error))?;
            published.push(tempfile::TempPath::try_from_path(target).map_err(storage::io_error)?);
        }
        for path in published {
            path.keep().map_err(|e| storage::io_error(e.error))?;
        }
        Ok(())
    }

    pub async fn stop(&self, s: &AppState) -> Result<(), Error> {
        let mut downloads = s.queue.local_download.lock().await;
        downloads
            .get_mut(self.id)
            .and_then(|v| v.task.take())
            .ok_or_else(|| conflict("No local download running"))?
            .abort();
        Ok(())
    }

    pub async fn remove(&self, s: &AppState) -> Result<(), Error> {
        let mut downloads = s.queue.local_download.lock().await;
        if downloads.get(self.id).is_some_and(|s| s.task.is_some()) {
            return Err(conflict("Stop the download first"));
        }
        // An idle worker briefly takes this lock to check the queue again
        // after marking a job finished. Let that check drain before reporting
        // a conflict, without waiting for a running render to finish.
        let _guard = tokio::time::timeout(Duration::from_millis(250), s.queue.gpu.lock())
            .await
            .map_err(|_| conflict("A job is running"))?;
        let dir = self.dir(s);
        let mut removed = false;
        for spec in self.files {
            let file = dir.join(spec.name);
            if file.parent().is_some_and(|p| p.is_symlink()) {
                return Err(bad("Unexpected model directory link"));
            }
            match fs::remove_file(file) {
                Ok(()) => removed = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(storage::io_error(e)),
            }
        }
        if !removed {
            return Err(missing());
        }
        downloads.remove(self.id);
        Ok(())
    }

    async fn download(
        &self,
        dir: &FsPath,
        progress: &AtomicU64,
    ) -> Result<Vec<NamedTempFile>, Error> {
        fs::create_dir_all(dir).map_err(storage::io_error)?;
        let network = |e: reqwest::Error| {
            tracing::warn!("Local model download: {:?}", e.without_url());
            failed("Could not download the model from Hugging Face. Check connectivity or install offline.")
        };
        let mut builder = reqwest::Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(90));
        if let Some(path) = std::env::var_os("SSL_CERT_FILE") {
            let pem = fs::read(path).map_err(|_| failed("Could not read SSL_CERT_FILE"))?;
            for cert in reqwest::Certificate::from_pem_bundle(&pem).map_err(network)? {
                builder = builder.add_root_certificate(cert);
            }
        }
        let client = builder.build().map_err(network)?;
        let mut temps = Vec::new();
        for spec in self.files {
            let url = format!("{}/{}", self.base, spec.name);
            let temp = NamedTempFile::new_in(dir).map_err(storage::io_error)?;
            let mut out = tokio::fs::File::from_std(temp.reopen().map_err(storage::io_error)?);
            let mut hash = Sha256::new();
            let mut written = 0;
            while written < spec.size {
                let end = (written + 16 * 1024 * 1024).min(spec.size);
                let mut response = client
                    .get(&url)
                    .header(
                        reqwest::header::RANGE,
                        format!("bytes={written}-{}", end - 1),
                    )
                    .send()
                    .await
                    .map_err(network)?
                    .error_for_status()
                    .map_err(network)?;
                let target = match response.status() {
                    StatusCode::PARTIAL_CONTENT => end,
                    StatusCode::OK if written == 0 => spec.size,
                    _ => return Err(failed("Unexpected model range response")),
                };
                while let Some(bytes) = response.chunk().await.map_err(network)? {
                    written += bytes.len() as u64;
                    if written > target {
                        return Err(failed("Invalid model download size"));
                    }
                    hash.update(&bytes);
                    out.write_all(&bytes).await.map_err(storage::io_error)?;
                    progress.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
                if written != target {
                    return Err(failed("Incomplete model download"));
                }
            }
            spec.check(written, hash)?;
            out.flush().await.map_err(storage::io_error)?;
            out.sync_all().await.map_err(storage::io_error)?;
            temps.push(temp);
        }
        Ok(temps)
    }
}

pub(super) fn generate(
    db: &mut Connection,
    root: &FsPath,
    dir: &FsPath,
    job: &Value,
    params: &Value,
    queue: &Queue,
) -> Result<(), Error> {
    let progress = &queue.decoded_percent;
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
    let model = super::text(job, "modelId")?;
    let task = super::text(job, "taskId")?;
    let mut report = None;
    let (audio, channels, sample_rate) = match model.as_str() {
        musicgen::ID => (musicgen::render(dir, params, progress)?, 1, 32000),
        ace::ID if task == ace::TASK => {
            let (pcm, review) = review::generate(dir, params, queue)?;
            report = review;
            (pcm, 2, 48000)
        }
        ace::ID if task == ace::REPAIR => {
            let source = ace::input_pcm(db, root, job, "source")?;
            let alternate = job["inputs"]
                .as_array()
                .is_some_and(|links| links.iter().any(|link| link["role"] == "alternate"))
                .then(|| ace::input_pcm(db, root, job, "alternate"))
                .transpose()?;
            let (audio, review) = review::repair_song(dir, params, queue, source, None, alternate)?;
            report = Some(review);
            (audio, 2, 48000)
        }
        ace::ID => (
            ace::render_source(db, root, dir, job, params, progress)?,
            2,
            48000,
        ),
        _ => return Err(missing()),
    };
    progress.store(100, Ordering::Relaxed);
    let temp = storage::stage(root, &p)?;
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w =
        hound::WavWriter::new(std::io::BufWriter::new(temp.as_file()), spec).map_err(internal)?;
    let repaint = matches!(task.as_str(), ace::REPAINT | ace::REPAIR)
        || matches!(
            params["lyricCheck"].as_str(),
            Some("repair" | "quick" | "verse")
        );
    let peak = if repaint {
        1.
    } else {
        audio.iter().fold(1f32, |m, x| m.max(x.abs()))
    };
    for x in audio {
        w.write_sample((x / peak * if repaint { 32768. } else { 32767. }).round() as i16)
            .map_err(internal)?;
    }
    w.finalize().map_err(internal)?;
    temp.as_file().sync_all().map_err(storage::io_error)?;
    let label = results::label(job, registry::task(&task, &model)?, None);
    let output = results::prepare_audio(root, &p, temp, label, None)?;
    let tx = results::finish(db, &id, &p)?;
    if let Some(report) = report {
        tx.execute(
            "INSERT INTO rust_lyric_reviews(job_id,report) VALUES(?,?)",
            params![id, report.to_string()],
        )
        .map_err(internal)?;
    }
    let mut files = media::Publication::default();
    output.insert(&tx, &p, Some(&id), "generated", &mut files)?;
    files.commit(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_ace_package_is_published_together_or_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let package = ace::PACKAGE;
        let temps = || {
            package
                .files
                .iter()
                .map(|_| NamedTempFile::new_in(dir).unwrap())
                .collect()
        };
        let last = dir.join(package.files.last().unwrap().name);
        fs::create_dir_all(last.parent().unwrap()).unwrap();
        fs::write(&last, "existing").unwrap();
        assert!(package.publish(dir, temps()).is_err());
        assert_eq!(fs::read(&last).unwrap(), b"existing");
        fs::remove_file(last).unwrap();
        assert!(package.files.iter().all(|f| !dir.join(f.name).exists()));
        package.publish(dir, temps()).unwrap();
        assert!(package.files.iter().all(|f| dir.join(f.name).is_file()));
    }
}
