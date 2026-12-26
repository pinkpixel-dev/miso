use super::*;
use axum::{
    body::{to_bytes, Body, Bytes},
    http::{HeaderMap, Request},
};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    dir: tempfile::TempDir,
    app: Router,
    state: AppState,
}
impl Fixture {
    fn new() -> Self {
        Self::backend("http://localhost:1".into())
    }
    fn backend(backend_url: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("miso.sqlite");
        initialize_database(&database).unwrap();
        let state = AppState {
            database: Arc::new(database),
            backend_url,
            queue: Default::default(),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let app = router(state.clone(), dir.path().join("client"));
        Self { dir, app, state }
    }
    fn db(&self) -> Connection {
        Connection::open(self.dir.path().join("miso.sqlite")).unwrap()
    }
    fn project_dir(&self, p: &str) -> PathBuf {
        self.dir.path().join("projects").join(p)
    }
    async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: impl Into<Body>,
        status: u16,
    ) -> (HeaderMap, Bytes) {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("/api/{path}"));
        for (k, v) in headers {
            builder = builder.header(*k, *v)
        }
        let response = self
            .app
            .clone()
            .oneshot(builder.body(body.into()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 2_000_000).await.unwrap();
        assert_eq!(
            parts.status,
            status,
            "{method} {path}: {:?}",
            &bytes[..bytes.len().min(200)]
        );
        (parts.headers, bytes)
    }
    async fn api(&self, method: &str, path: &str, body: Value, status: u16) -> Value {
        let (_, bytes) = self
            .request(
                method,
                path,
                &[("content-type", "application/json")],
                body.to_string(),
                status,
            )
            .await;
        serde_json::from_slice(&bytes).unwrap()
    }
    async fn project(&self) -> String {
        self.api("POST", "projects", json!({"name":"Test"}), 201)
            .await["id"]
            .as_str()
            .unwrap()
            .into()
    }
    async fn upload(&self, p: &str, bytes: Vec<u8>) -> Value {
        let (_, body) = self
            .request(
                "POST",
                &format!("projects/{p}/assets"),
                &[("x-miso-filename", "Caf%C3%A9.MP3")],
                bytes,
                201,
            )
            .await;
        serde_json::from_slice(&body).unwrap()
    }
}
fn wav(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let mut buffer = Cursor::new(Vec::new());
    let mut w = hound::WavWriter::new(
        &mut buffer,
        hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for &v in samples {
        w.write_sample(v).unwrap()
    }
    w.finalize().unwrap();
    buffer.into_inner()
}
#[tokio::test]
async fn upload_seek_download_peaks_and_delete() {
    let f = Fixture::new();
    let p = f.project().await;
    let other = f.project().await;
    let bytes = wav(2, 44100, &[-32768, 16384, 8192, 0]);
    let item = f.upload(&p, bytes.clone()).await;
    let id = item["id"].as_str().unwrap();
    let path = format!("projects/{p}/assets/{id}");
    let stored = f.project_dir(&p).join(format!("{id}.wav"));
    assert_eq!(item["format"], "wav");
    assert_eq!(item["label"], "Café");
    assert_eq!(item["checksum"], format!("{:x}", Sha256::digest(&bytes)));
    assert_eq!(fs::read(&stored).unwrap(), bytes);
    let (headers, chunk) = f
        .request(
            "GET",
            &format!("{path}/audio"),
            &[("range", "bytes=2-7")],
            "",
            206,
        )
        .await;
    assert_eq!(
        headers["content-range"],
        format!("bytes 2-7/{}", bytes.len())
    );
    assert_eq!(chunk, &bytes[2..8]);
    f.request(
        "GET",
        &format!("{path}/audio"),
        &[("range", "bytes=999-")],
        "",
        416,
    )
    .await;
    let (headers, download) = f
        .request("GET", &format!("{path}/download"), &[], "", 200)
        .await;
    assert_eq!(download, bytes);
    assert_eq!(headers["content-type"], "audio/wav");
    assert!(headers["content-disposition"]
        .to_str()
        .unwrap()
        .contains("Caf%C3%A9"));
    let updated = f
        .api("POST", &format!("{path}/peaks/read"), Value::Null, 200)
        .await;
    let peaks = &updated["peaks"];
    assert_eq!(peaks[0].as_array().unwrap().len(), 2048);
    assert_eq!(peaks[0][1023], 1.0);
    assert_eq!(peaks[0][1024], 0.25);
    assert_eq!(peaks[1][0], 0.5);
    assert_eq!(
        f.api("GET", "library", Value::Null, 200).await[0]["hasPeaks"],
        true
    );
    f.api(
        "DELETE",
        &format!("projects/{other}/assets/{id}"),
        Value::Null,
        404,
    )
    .await;
    assert!(stored.exists());
    assert_eq!(f.api("DELETE", &path, Value::Null, 200).await, json!([]));
    assert!(!stored.exists());
    f.upload(&p, bytes).await;
    f.api("DELETE", &format!("projects/{p}"), Value::Null, 200)
        .await;
    assert!(!f.project_dir(&p).exists());
}

#[tokio::test]
async fn failures_leave_no_partial_uploads() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/assets");
    for (name, data, status) in [
        ("", "abc", 400),
        ("x.txt", "abc", 415),
        ("x.wav", "", 400),
        ("x.wav", "corrupt", 415),
    ] {
        f.request("POST", &path, &[("x-miso-filename", name)], data, status)
            .await;
    }
    f.request(
        "POST",
        &path,
        &[
            ("x-miso-filename", "x.wav"),
            ("content-length", "209715201"),
        ],
        "",
        413,
    )
    .await;
    let broken = futures_util::stream::iter([Ok("first"), Err(std::io::Error::other("cancelled"))]);
    f.request(
        "POST",
        &path,
        &[("x-miso-filename", "x.wav")],
        Body::from_stream(broken),
        400,
    )
    .await;
    f.db()
        .execute_batch(
            "CREATE TRIGGER reject BEFORE INSERT ON assets BEGIN SELECT RAISE(ABORT,'test'); END;",
        )
        .unwrap();
    f.request(
        "POST",
        &path,
        &[("x-miso-filename", "x.wav")],
        wav(1, 8000, &[0, 1]),
        500,
    )
    .await;
    assert_eq!(fs::read_dir(f.project_dir(&p)).unwrap().count(), 0);
    assert_eq!(f.api("GET", "library", Value::Null, 200).await, json!([]));
}

#[tokio::test]
async fn rollback_and_startup_recovery() {
    let f = Fixture::new();
    let p = f.project().await;
    let item = f.upload(&p, wav(1, 8000, &[0, 1])).await;
    let id = item["id"].as_str().unwrap();
    let db = f.db();
    let dir = f.project_dir(&p);
    let file = dir.join(format!("{id}.wav"));
    db.execute_batch(
        "CREATE TRIGGER reject BEFORE DELETE ON assets BEGIN SELECT RAISE(ABORT,'test'); END;",
    )
    .unwrap();
    f.api(
        "DELETE",
        &format!("projects/{p}/assets/{id}"),
        Value::Null,
        500,
    )
    .await;
    assert!(file.exists());
    let temp = dir.join(format!(".tmp-{}", Uuid::new_v4()));
    fs::write(&temp, b"unfinished").unwrap();
    fs::write(dir.join(".tmp-other"), b"keep").unwrap();
    let database = f.dir.path().join("miso.sqlite");
    initialize_database(&database).unwrap();
    assert!(!temp.exists() && file.exists() && dir.join(".tmp-other").exists());
    db.execute_batch("DROP TRIGGER reject; DELETE FROM assets")
        .unwrap();
    db.execute(
        "INSERT INTO rust_pending_removals VALUES (?,?,'wav')",
        params![p, id],
    )
    .unwrap();
    initialize_database(&database).unwrap();
    assert!(!file.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_to_another_project_is_rejected() {
    let f = Fixture::new();
    let p = f.project().await;
    let item = f.upload(&p, wav(1, 8000, &[0, 1])).await;
    let id = item["id"].as_str().unwrap();
    let other = f.project().await;
    let q = f.project_dir(&other);
    fs::rename(f.project_dir(&p), &q).unwrap();
    std::os::unix::fs::symlink(&q, f.project_dir(&p)).unwrap();
    f.api(
        "GET",
        &format!("projects/{p}/assets/{id}/audio"),
        Value::Null,
        404,
    )
    .await;
    f.api("DELETE", &format!("projects/{p}"), Value::Null, 404)
        .await;
    assert!(q.join(format!("{id}.wav")).exists());
}

#[tokio::test]
async fn stem_mix_lineage_and_zip() {
    let f = Fixture::new();
    let p = f.project().await;
    let db = f.db();
    let first = wav(1, 44100, &[24576, -24576]);
    let second = wav(2, 44100, &[24576, 0, -24576, 0, 100, 200]);
    let mut ids = Vec::new();
    db.execute("INSERT INTO jobs(id,project_id,task_id,model_id,params,state,title) VALUES ('split',?1,'stems.separate','','{}','complete','Demo'),('converted',?1,'voice.rvc','','{}','complete',NULL)",[&p]).unwrap();
    for (bytes, job) in [(&first, "split"), (&second, "split"), (&first, "converted")] {
        let item = f.upload(&p, bytes.clone()).await;
        let id = item["id"].as_str().unwrap().to_owned();
        db.execute(
            "UPDATE assets SET kind='stem',job_id=?,filename='../part.wav' WHERE id=?",
            params![job, id],
        )
        .unwrap();
        ids.push(id);
    }
    db.execute(
        "INSERT INTO asset_lineage VALUES ('converted',?,'source')",
        [&ids[0]],
    )
    .unwrap();
    let base = format!("projects/{p}/jobs");
    let mix = format!("{base}/split/mix");
    f.api(
        "POST",
        &mix,
        json!({"gains":{&ids[0]:0,&ids[1]:0,&ids[2]:0}}),
        400,
    )
    .await;
    let out = f
        .api(
            "POST",
            &mix,
            json!({"gains":{&ids[0]:-1,&ids[1]:1,&ids[2]:2}}),
            201,
        )
        .await;
    assert_eq!(out["clipped"], 2);
    let item = &out["asset"];
    assert_eq!(item["kind"], "mix");
    assert_eq!(item["label"], "Demo (mix)");
    assert_eq!(item["peaks"][0][0], 1.0);
    let file = f
        .project_dir(&p)
        .join(format!("{}.wav", item["id"].as_str().unwrap()));
    let samples = hound::WavReader::open(file)
        .unwrap()
        .into_samples::<i16>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(samples, [32767, 24576, -32768, -24576, 100, 200]);
    let jobs = f.api("GET", &base, Value::Null, 200).await;
    assert_eq!(jobs[0]["taskId"], "stems.mix");
    assert_eq!(jobs[0]["state"], "complete");
    assert_eq!(jobs[0]["inputs"].as_array().unwrap().len(), 2);
    assert_eq!(jobs[0]["params"]["gains"][&ids[2]], 1.0);
    assert_eq!(jobs[0]["outputAssetIds"][0], item["id"]);
    assert!(f
        .api("POST", &format!("{base}/dismiss"), Value::Null, 200)
        .await[0]["dismissedAt"]
        .is_string());
    let (_, zip) = f
        .request("GET", &format!("{base}/split/outputs.zip"), &[], "", 200)
        .await;
    let mut archive = zip::ZipArchive::new(Cursor::new(zip)).unwrap();
    assert_eq!(archive.len(), 2);
    for (name, bytes) in [("part.wav", first), ("part 2.wav", second)] {
        let mut actual = Vec::new();
        archive
            .by_name(name)
            .unwrap()
            .read_to_end(&mut actual)
            .unwrap();
        assert_eq!(actual, bytes);
    }
    fs::write(
        f.project_dir(&p).join(format!("{}.wav", ids[0])),
        wav(1, 8000, &[1, 2]),
    )
    .unwrap();
    f.api("POST", &mix, json!({"gains":{}}), 422).await;
    assert_eq!(
        f.api("GET", &base, Value::Null, 200)
            .await
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn project_artifacts_are_scoped_and_cleaned() {
    let f = Fixture::new();
    let p = f.project().await;
    let q = f.project().await;
    let item = f.upload(&p, wav(1, 8000, &[0, 1])).await;
    let id = item["id"].as_str().unwrap();
    let mid = Uuid::new_v4().to_string();
    let path = f.project_dir(&p).join(format!("{mid}.mid"));
    fs::write(&path, b"MThd").unwrap();
    let db = f.db();
    db.execute("INSERT INTO midi_artifacts(id,project_id,source_asset_id,label,filename,bytes,checksum,note_count,events) VALUES (?,?,?,'Test','test.mid',4,'hash',0,'[]')",params![mid,p,id]).unwrap();
    db.execute("INSERT INTO score_artifacts(id,project_id,asset_id,label,filename,bytes,checksum,abc) VALUES ('score',?,?,'Test','test.abc',3,'hash','X:1')",params![p,id]).unwrap();
    let base = format!("projects/{p}");
    assert_eq!(
        f.api("GET", &format!("{base}/midi"), Value::Null, 200)
            .await[0]["notes"],
        json!([])
    );
    assert_eq!(
        f.api("GET", &format!("{base}/scores"), Value::Null, 200)
            .await[0]["assetId"],
        id
    );
    f.request(
        "GET",
        &format!("projects/{q}/midi/{mid}/download"),
        &[],
        "",
        404,
    )
    .await;
    f.request(
        "GET",
        &format!("projects/{q}/assets/{id}/score"),
        &[],
        "",
        404,
    )
    .await;
    assert_eq!(
        f.request("GET", &format!("{base}/midi/{mid}/download"), &[], "", 200)
            .await
            .1,
        "MThd"
    );
    assert_eq!(
        f.request("GET", &format!("{base}/assets/{id}/score"), &[], "", 200)
            .await
            .1,
        "X:1"
    );
    f.api("DELETE", &format!("{base}/assets/{id}"), Value::Null, 200)
        .await;
    assert!(!path.exists());
    assert_eq!(
        f.api("GET", &format!("{base}/scores"), Value::Null, 200)
            .await,
        json!([])
    );
}

#[tokio::test]
async fn saved_entries_are_replaced_by_name_and_kind() {
    let f = Fixture::new();
    let first = f
        .api(
            "POST",
            "saved",
            json!({"kind":"prompt","name":"Draft","body":"Version 1"}),
            201,
        )
        .await;
    let next = f
        .api(
            "POST",
            "saved",
            json!({"kind":"prompt","name":" Draft ","body":"Version 2"}),
            201,
        )
        .await;
    assert_eq!(first["id"], next["id"]);
    assert_eq!(next["body"], "Version 2");
    f.api(
        "POST",
        "saved",
        json!({"kind":"lyrics","name":"Draft","body":"Placeholder"}),
        201,
    )
    .await;
    assert_eq!(
        f.api("GET", "saved?kind=prompt", Value::Null, 200).await,
        json!([next])
    );
    let left = f
        .api(
            "DELETE",
            &format!("saved/{}", first["id"].as_str().unwrap()),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(left[0]["kind"], "lyrics");
    f.api("GET", "saved?kind=other", Value::Null, 400).await;
}

mod queue;
