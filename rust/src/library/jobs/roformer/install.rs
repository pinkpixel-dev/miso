use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::SystemTime,
};
use tokio::io::AsyncWriteExt;

const URL: &str = concat!(
    "https://huggingface.co/mlx-community/mel-roformer-mlx/resolve/",
    "639de4848eb79a9e29cc8cba3c01170ddf165eef/model.safetensors"
);
const SIZE: u64 = 912885288;
const SHA: &str = "86eee1472d825bf978bc6b6bb104bb71cb7950c4fea9dd192a8c55ed2db28b27";

pub(in crate::library) fn path(s: &AppState) -> PathBuf {
    s.database
        .with_file_name("models")
        .join("mel-roformer-mlx/model.safetensors")
}

fn check(size: u64, hash: Sha256) -> Result<(), Error> {
    if size != SIZE || format!("{:x}", hash.finalize()) != SHA {
        return Err(failed(
            "RoFormer checksum mismatch. Remove and reinstall the local model.",
        ));
    }
    Ok(())
}

pub(super) fn load(path: &FsPath) -> Result<model::Model, Error> {
    let file = fs::File::open(path)
        .map_err(|_| bad("Install the local RoFormer model in Models first"))?;
    if file.metadata().map_err(storage::io_error)?.len() != SIZE {
        return Err(failed(
            "RoFormer checksum mismatch. Remove and reinstall the local model.",
        ));
    }
    let mut bytes = Vec::with_capacity(SIZE as usize + 1);
    file.take(SIZE + 1)
        .read_to_end(&mut bytes)
        .map_err(storage::io_error)?;
    check(bytes.len() as u64, Sha256::new().chain_update(&bytes))?;
    model::Model::load(&bytes).map_err(inference_error)
}

#[derive(Default)]
pub(in crate::library) struct Download {
    task: Option<tokio::task::AbortHandle>,
    bytes: Arc<AtomicU64>,
    started: Option<SystemTime>,
    error: Option<String>,
}

pub(in crate::library) async fn family(s: &AppState) -> Value {
    let state = s.queue.local_download.lock().await;
    let installed = path(s).is_file();
    let mut package = json!({
        "id": ID, "label": "Mel-Band RoFormer · Rust (local)",
        "precision": "F32", "installed": installed, "bytes": SIZE, "recommended": true
    });
    if let Some(started) = state.started {
        let status = if state.task.is_some() {
            "running"
        } else if state.error.is_some() {
            "failed"
        } else {
            "cancelled"
        };
        package["install"] = json!({
            "state":status, "downloadedBytes":state.bytes.load(Ordering::Relaxed),
            "totalBytes":SIZE, "startedAt":httpdate::fmt_http_date(started),
            "updatedAt":httpdate::fmt_http_date(SystemTime::now())
        });
        if let Some(error) = &state.error {
            package["install"]["error"] = json!(error);
        }
    }
    json!({"id":ID,"family":"mel_band_roformer","displayName":"Mel-Band RoFormer · Rust",
        "summary":"Split a mono or stereo WAV into vocals and instrumental locally. Install downloads weights from Hugging Face. CPU processing can be slow.",
        "tasks":["sep"],"languages":[],"packages":[package]})
}

async fn download(path: &FsPath, progress: Arc<AtomicU64>) -> Result<NamedTempFile, Error> {
    let dir = path.parent().ok_or_else(missing)?;
    fs::create_dir_all(dir).map_err(storage::io_error)?;
    let temp = NamedTempFile::new_in(dir).map_err(storage::io_error)?;
    let mut out = tokio::fs::File::from_std(temp.reopen().map_err(storage::io_error)?);
    let network = |e: reqwest::Error| {
        tracing::warn!("RoFormer download: {:?}", e.without_url());
        failed("Could not download RoFormer from Hugging Face. Check connectivity or install the checkpoint offline.")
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
    let mut hash = Sha256::new();
    let mut written = 0;
    // Bound each HTTP response on proxies that limit large downloads. A
    // server that ignores Range can still send the entire file in one pass.
    while written < SIZE {
        let end = (written + 16 * 1024 * 1024).min(SIZE);
        let mut response = client
            .get(URL)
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
            StatusCode::OK if written == 0 => SIZE,
            _ => return Err(failed("Unexpected RoFormer range response")),
        };
        while let Some(bytes) = response.chunk().await.map_err(network)? {
            written += bytes.len() as u64;
            if written > target {
                return Err(failed("Invalid RoFormer download size"));
            }
            hash.update(&bytes);
            out.write_all(&bytes).await.map_err(storage::io_error)?;
            progress.store(written, Ordering::Relaxed);
        }
        if written != target {
            return Err(failed("Incomplete RoFormer download"));
        }
    }
    check(written, hash)?;
    out.flush().await.map_err(storage::io_error)?;
    out.sync_all().await.map_err(storage::io_error)?;
    Ok(temp)
}

pub(in crate::library) async fn install(s: &AppState) -> Result<(), Error> {
    let mut state = s.queue.local_download.lock().await;
    let path = path(s);
    if state.task.is_some() || path.exists() {
        return Err(conflict("Local model already present or downloading"));
    }
    let queue = s.queue.clone();
    let bytes = Arc::new(AtomicU64::new(0));
    let progress = bytes.clone();
    let handle = tokio::spawn(async move {
        let result = download(&path, progress).await;
        // Publication and cancellation are mutually exclusive. A cancelled
        // future drops its temporary file without replacing an offline copy.
        let mut state = queue.local_download.lock().await;
        let result = result.and_then(|temp| {
            temp.persist_noclobber(path)
                .map_err(|e| storage::io_error(e.error))
        });
        *state = match result {
            Ok(_) => Download::default(),
            Err(e) => Download {
                task: None,
                bytes: state.bytes.clone(),
                started: state.started,
                error: Some(
                    e.1 .0["error"]
                        .as_str()
                        .unwrap_or("Download failed")
                        .to_owned(),
                ),
            },
        };
    });
    *state = Download {
        task: Some(handle.abort_handle()),
        bytes,
        started: Some(SystemTime::now()),
        error: None,
    };
    Ok(())
}
pub(in crate::library) async fn stop(s: &AppState) -> Result<(), Error> {
    let mut state = s.queue.local_download.lock().await;
    state
        .task
        .take()
        .ok_or_else(|| conflict("No local download running"))?
        .abort();
    Ok(())
}
pub(in crate::library) async fn remove(s: &AppState) -> Result<(), Error> {
    let mut state = s.queue.local_download.lock().await;
    if state.task.is_some() {
        return Err(conflict("Stop the download first"));
    }
    let _guard = s
        .queue
        .gpu
        .try_lock()
        .map_err(|_| conflict("A job is running"))?;
    fs::remove_file(path(s)).map_err(storage::io_error)?;
    *state = Download::default();
    Ok(())
}
