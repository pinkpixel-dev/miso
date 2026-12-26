use super::storage::{io_error, root};
use super::*;
use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use rusqlite::TransactionBehavior;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;

const LIMIT: u64 = 200 * 1024 * 1024;

pub(super) fn disposition(name: &str) -> Result<HeaderValue, Error> {
    let safe = basename(name);
    let ascii: String = safe
        .chars()
        .map(|c| match c {
            '"' => '\'',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let encoded = utf8_percent_encode(safe, NON_ALPHANUMERIC);
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
        .parse()
        .map_err(internal)
}
pub(super) fn basename(name: &str) -> &str {
    name.rsplit(['/', '\\'])
        .next()
        .filter(|s| !matches!(*s, "" | "." | ".."))
        .unwrap_or("download")
}

pub(super) struct NewAudio {
    pub temp: NamedTempFile,
    pub label: String,
    pub filename: String,
    pub checksum: String,
    pub facts: decode::Facts,
    pub peaks: Option<String>,
}

impl NewAudio {
    // Keep the SQLite write lock only during publication, never while receiving
    // the body, probing codecs or rendering the mix.
    pub fn publish(
        self,
        tx: rusqlite::Transaction<'_>,
        p: &str,
        job: Option<&str>,
    ) -> Result<Value, Error> {
        let kind = if job.is_some() { "mix" } else { "source" };
        let mut files = Publication::default();
        let id = self.insert(&tx, p, job, kind, &mut files)?;
        let item = one_asset(&tx, p, &id)?;
        files.commit(tx)?;
        Ok(item)
    }

    pub fn insert(
        self,
        tx: &Connection,
        p: &str,
        job: Option<&str>,
        kind: &str,
        files: &mut Publication,
    ) -> Result<String, Error> {
        one(tx, p)?;
        let id = Uuid::new_v4().to_string();
        let facts = self.facts;

        let size = self.temp.as_file().metadata().map_err(io_error)?.len();
        let path = self
            .temp
            .path()
            .with_file_name(format!("{id}.{}", facts.format));
        tx.execute("INSERT INTO assets(id,project_id,kind,label,filename,format,bytes,checksum,duration_seconds,sample_rate,channels,peaks,job_id)
            VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",params![id,p,kind,self.label,self.filename,facts.format,size,self.checksum,facts.duration,facts.rate,facts.channels,self.peaks,job]).map_err(internal)?;
        files.persist(self.temp, path)?;
        Ok(id)
    }
}

// Roll back all published files if any output fails, including SQL commit.
// This also covers an error after one of several stems was already renamed.
#[derive(Default)]
pub(super) struct Publication(Vec<std::path::PathBuf>);
impl Publication {
    pub fn persist(&mut self, temp: NamedTempFile, path: std::path::PathBuf) -> Result<(), Error> {
        temp.persist_noclobber(&path)
            .map_err(|e| io_error(e.error))?;
        self.0.push(path);
        Ok(())
    }
    pub fn commit(mut self, tx: rusqlite::Transaction<'_>) -> Result<(), Error> {
        tx.commit().map_err(internal)?;
        self.0.clear();
        Ok(())
    }
}
impl Drop for Publication {
    fn drop(&mut self) {
        for path in &self.0 {
            if let Err(e) = std::fs::remove_file(path) {
                tracing::error!(%e,"Failed to remove unpublished output")
            }
        }
    }
}

fn too_large() -> Error {
    err(
        StatusCode::PAYLOAD_TOO_LARGE,
        "That file is larger than the 200 MB limit",
    )
}

async fn receive(temp: &NamedTempFile, body: Body, limit: u64) -> Result<String, Error> {
    let mut file = tokio::fs::File::from_std(temp.reopen().map_err(io_error)?);
    let mut stream = body.into_data_stream();
    let mut bytes = 0_u64;
    let mut hash = Sha256::new();
    while let Some(result) = stream.next().await {
        let chunk = result.map_err(|_| err(StatusCode::BAD_REQUEST, "Upload interrupted"))?;
        bytes += chunk.len() as u64;
        if bytes > limit {
            return Err(too_large());
        }
        hash.update(&chunk);
        file.write_all(&chunk).await.map_err(io_error)?;
    }
    if bytes == 0 {
        return Err(err(StatusCode::BAD_REQUEST, "The request carried no file"));
    }
    file.flush().await.map_err(io_error)?;
    file.sync_all().await.map_err(io_error)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub async fn upload(
    State(s): State<AppState>,
    Path(p): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<Value>), Error> {
    let raw = headers
        .get("x-miso-filename")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .unwrap_or_else(|_| raw.into());
    let filename = decoded.trim().to_owned();
    if filename.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "The x-miso-filename header is required",
        ));
    }
    let (stem, ext) = filename.rsplit_once('.').unwrap_or(("", ""));
    if !matches!(
        ext.to_ascii_lowercase().as_str(),
        "wav" | "flac" | "mp3" | "m4a"
    ) {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Accepted formats are wav, flac, mp3 and m4a",
        ));
    }
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n > LIMIT)
    {
        return Err(too_large());
    }
    let label = if stem.trim().is_empty() {
        filename.clone()
    } else {
        stem.to_owned()
    };
    let root = root(&s);
    let project = p.clone();
    let temp = run(s.clone(), move |db| {
        one(db, &project)?;
        storage::stage(&root, &project)
    })
    .await?;
    let checksum = receive(&temp, body, LIMIT).await?;
    let item = run(s, move |db| {
        let facts = decode::probe(temp.path())?;
        let data = NewAudio {
            temp,
            label,
            filename,
            checksum,
            facts,
            peaks: None,
        };
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(internal)?;
        data.publish(tx, &p, None)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(item)))
}

pub async fn read_peaks(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
) -> ResultJson {
    let root = root(&s);
    run(s, move |db| {
        let item = one_asset(db, &p, &a)?;
        if item["format"] != "wav" {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Only WAV is decoded for server waveforms",
            ));
        }
        let path = storage::file(&root, &p, &a, "wav")?;
        let raw = serde_json::to_string(&decode::peaks(&path)?).map_err(internal)?;
        db.execute(
            "UPDATE assets SET peaks=? WHERE project_id=? AND id=?",
            params![raw, p, a],
        )
        .map_err(internal)?;
        one_asset(db, &p, &a)
    })
    .await
    .map(Json)
}

pub async fn serve(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
    request: axum::extract::Request,
) -> Result<Response, Error> {
    let root = root(&s);
    let download = request.uri().path().ends_with("/download");
    let (path, mime, filename) = run(s, move |db| {
        let item = one_asset(db, &p, &a)?;
        let ext = item["format"].as_str().ok_or_else(missing)?;
        let mime = match ext {
            "wav" => "audio/wav",
            "flac" => "audio/flac",
            "mp3" => "audio/mpeg",
            "m4a" => "audio/mp4",
            _ => return Err(missing()),
        };
        let path = storage::file(&root, &p, &a, ext)?;
        Ok((
            path,
            mime,
            item["filename"].as_str().ok_or_else(missing)?.to_owned(),
        ))
    })
    .await?;
    let mut response = tower_http::services::ServeFile::new(path)
        .oneshot(request)
        .await
        .map_err(internal)?
        .into_response();
    if response.status() == StatusCode::NOT_FOUND {
        return Err(missing());
    }
    if response.status().is_success() {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        if download {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, disposition(&filename)?);
        }
    }
    Ok(response)
}

pub async fn score(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
) -> Result<Response, Error> {
    run(s,move|db|{
        one_asset(db,&p,&a)?;
        let (filename,abc):(String,String)=db.query_row("SELECT filename, abc FROM score_artifacts WHERE project_id=? AND asset_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1",params![p,a],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(internal)?.ok_or_else(missing)?;
        Ok(([(header::CONTENT_TYPE,HeaderValue::from_static("text/vnd.abc; charset=utf-8")),(header::CONTENT_DISPOSITION,disposition(&filename)?)],abc).into_response())
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn streamed_limit_without_content_length() {
        let temp = NamedTempFile::new().unwrap();
        let chunks = futures_util::stream::iter([Ok::<_, std::io::Error>("abc"), Ok("def")]);
        assert_eq!(
            receive(&temp, Body::from_stream(chunks), 5)
                .await
                .unwrap_err()
                .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}
