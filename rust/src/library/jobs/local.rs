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
    [musicgen::PACKAGE, roformer::install::PACKAGE]
        .into_iter()
        .find(|p| p.id == id)
}

pub(super) fn device() -> candle_core::Result<candle_core::Device> {
    let name = std::env::var("MISO_DEVICE").unwrap_or_else(|_| "cpu".to_string());
    if name == "cpu" {
        return Ok(candle_core::Device::Cpu);
    }
    let index = if name == "cuda" {
        Some(0)
    } else {
        name.strip_prefix("cuda:")
            .and_then(|s| s.parse::<usize>().ok())
    };
    let Some(index) = index else {
        candle_core::bail!("MISO_DEVICE must be cpu, cuda or cuda:N")
    };
    #[cfg(feature = "cuda")]
    {
        candle_core::Device::new_cuda(index)
    }
    #[cfg(not(feature = "cuda"))]
    candle_core::bail!("Rebuild with --features cuda for MISO_DEVICE=cuda:{index}")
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
        let _guard = s
            .queue
            .gpu
            .try_lock()
            .map_err(|_| conflict("A job is running"))?;
        let dir = self.dir(s);
        let mut removed = false;
        for spec in self.files {
            match fs::remove_file(dir.join(spec.name)) {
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
