use super::*;
use axum::routing::post;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::sync::Mutex;

const MODEL: &str = "ace_step_turbo_q8_0";
const SEP: &str = "bs_roformer_q8_0";
const MIDI: &str = "muscriptor_small_f32";

fn request() -> Value {
    json!({"taskId":"generate.text2music","modelId":MODEL,"params":{"prompt":"test","extra":false,"steps":"9"},"originalPrompt":"test","title":"  Example  "})
}

#[tokio::test]
async fn submission_validation_ownership_and_cancellation() {
    let f = Fixture::new();
    let p = f.project().await;
    let q = f.project().await;
    let item = f.upload(&q, wav(1, 8000, &[0, 1])).await;
    let path = format!("projects/{p}/jobs");
    for patch in [
        json!({"taskId":"unknown"}),
        json!({"modelId":SEP}),
        json!({"params":{}}),
        json!({"params":{"prompt":"test","steps":0}}),
        json!({"taskId":"remix.repaint","params":{"regionStart":2,"regionEnd":1}}),
        json!({"taskId":"stems.separate","modelId":SEP}),
        json!({"studio":{"vocalMode":"invalid"}}),
        json!({"inputs":[{"assetId":item["id"],"role":"source"}]}),
    ] {
        let mut body = request();
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        f.api("POST", &path, body, 400).await;
    }
    f.api("POST",&path,json!({"taskId":"stems.separate","modelId":SEP,"inputs":[{"assetId":item["id"],"role":"source"}]}),404).await;
    assert_eq!(f.api("GET", &path, Value::Null, 200).await, json!([]));
    let queued = f.api("POST", &path, request(), 201).await;
    let id = queued["id"].as_str().unwrap();
    assert_eq!(queued["state"], "queued");
    assert_eq!(queued["title"], "Example");
    assert_eq!(queued["params"]["steps"], 9);
    assert!(queued["params"].get("extra").is_none() && queued.get("originalPrompt").is_none());
    f.api(
        "DELETE",
        &format!("projects/{q}/jobs/{id}"),
        Value::Null,
        404,
    )
    .await;
    let cancelled = f
        .api("DELETE", &format!("{path}/{id}"), Value::Null, 200)
        .await;
    assert_eq!(cancelled["state"], "cancelled");
    assert!(cancelled["finishedAt"].is_string());
    f.api("DELETE", &format!("{path}/{id}"), Value::Null, 409)
        .await;
}

#[derive(Clone, Default)]
struct Calls {
    posts: Arc<Mutex<Vec<(String, Value)>>>,
    uploads: Arc<Mutex<Vec<Bytes>>>,
    results: Arc<Mutex<std::collections::VecDeque<(StatusCode, Value)>>>,
}
impl Calls {
    fn respond(&self, status: StatusCode, body: Value) {
        self.results.lock().unwrap().push_back((status, body))
    }
    async fn fixture(&self) -> Fixture {
        let uploads = self.uploads.clone();
        let calls = self.clone();
        let app=Router::new()
            .route("/v1/models",get(||async{Json(json!({"data":[{"id":"old","loaded":true}]}))}))
            .route("/v1/ui/models/package-sizes",get(||async{Json(json!({"state":"complete","data":[{"id":MODEL,"installed":true},{"id":SEP,"installed":true},{"id":MIDI,"installed":true}]}))}))
            .route("/v1/ui/models-root",get(||async{Json(json!({"models_root":"/models/"}))}))
            .route("/v1/ui/models/install-status",get(||async{Json(json!({"state":"complete","exit_code":0,"downloaded_bytes":42}))}))
            .route("/v1/ui/upload",post(move|data:Bytes|async move{
                let mut list=uploads.lock().unwrap();
                list.push(data);
                Json(json!({"path":format!("/staged/{}",list.len())}))
            }))
            .route("/v1/{*path}",post(move|uri:axum::http::Uri,Json(body):Json<Value>|async move{
                calls.posts.lock().unwrap().push((uri.path().to_owned(),body));
                let (code,response)=if uri.path()=="/v1/tasks/run"{
                    calls.results.lock().unwrap().pop_front().unwrap_or((StatusCode::BAD_REQUEST,json!({})))
                }else{(StatusCode::OK,json!({}))};
                (code,Json(response))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Fixture::backend(url)
    }
}

async fn done(f: &Fixture, p: &str, id: &Value) -> Value {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let jobs = f
                .api("GET", &format!("projects/{p}/jobs"), Value::Null, 200)
                .await;
            let job = jobs
                .as_array()
                .unwrap()
                .iter()
                .find(|j| j["id"] == *id)
                .unwrap();
            if job["finishedAt"].is_string() {
                return job.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("job did not reach a terminal state")
}

#[tokio::test]
async fn worker_loads_model_persists_audio_and_recovers_after_restart() {
    let calls = Calls::default();
    let f = calls.fixture().await;
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let interrupted = f.api("POST", &path, request(), 201).await;
    f.db()
        .execute("UPDATE jobs SET state='running'", [])
        .unwrap();
    let queued = f.api("POST", &path, request(), 201).await;
    let raw = wav(1, 8000, &[0; 80]);
    calls.respond(StatusCode::OK,json!({"named_audio_outputs":[{"id":"audio_0","audio":STANDARD.encode(&raw)}],"artifacts":[{"meta":{"extension":"abc"},"payload":"WDox"}]}));
    library::jobs::start(f.state.clone()).await.unwrap();
    assert_eq!(done(&f, &p, &interrupted["id"]).await["state"], "failed");
    let job = done(&f, &p, &queued["id"]).await;
    assert_eq!(job["state"], "complete", "{job}");
    let asset = job["outputAssetIds"][0].as_str().unwrap();
    let info = f
        .api(
            "GET",
            &format!("projects/{p}/assets/{asset}"),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(info["kind"], "generated");
    assert_eq!(info["label"], "Example");
    assert_eq!(info["hasScore"], true);
    assert_eq!(
        fs::read(f.project_dir(&p).join(format!("{asset}.wav"))).unwrap(),
        raw
    );
    let posts = calls.posts.lock().unwrap();
    assert_eq!(posts[0].0, "/v1/models/unload");
    assert_eq!(posts[1].1["path"], "/models/ACE-Step1.5-GGUF/turbo");
    assert_eq!(posts[1].1["session_options"]["ace_step.mem_saver"], "true");
    assert_eq!(posts[2].1["request"]["task_route"], "text2music");
    assert_eq!(posts[2].1["model"], format!("miso:{MODEL}"));
}

#[tokio::test]
async fn staging_converts_rates_and_midi_preview_removes_lead_in() {
    let calls = Calls::default();
    let f = calls.fixture().await;
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let item = f.upload(&p, wav(1, 48000, &[0; 480])).await;
    let raw = STANDARD.encode(wav(1, 44100, &[0; 441]));
    calls.respond(
        StatusCode::OK,
        json!({"named_audio_outputs":[{"id":"a","audio":raw},{"id":"b","audio":raw}]}),
    );
    calls.respond(
        StatusCode::OK,
        json!({"artifacts":[{"kind":"midi","payload":"TVRoZA=="}],"text":json!([
        {"type":"start","index":0,"pitch":60,"start_time":1.25},
        {"type":"end","start_event_index":0,"end_time":1.5}
    ]).to_string()}),
    );
    library::jobs::start(f.state.clone()).await.unwrap();
    for (task, model) in [("stems.separate", SEP), ("analyze.midi", MIDI)] {
        let body = json!({"taskId":task,"modelId":model,"inputs":[{"assetId":item["id"],"role":"source"}]});
        let job = f.api("POST", &path, body, 201).await;
        let result = done(&f, &p, &job["id"]).await;
        assert_eq!(result["state"], "complete", "{result}");
        if model == SEP {
            assert_eq!(result["outputAssetIds"].as_array().unwrap().len(), 2)
        }
    }
    let artifacts = f
        .api("GET", &format!("projects/{p}/midi"), Value::Null, 200)
        .await;
    assert_eq!(artifacts[0]["notes"][0]["start"], 0.25);
    assert_eq!(artifacts[0]["durationSeconds"], 0.5);
    let uploads = calls.uploads.lock().unwrap();
    let split = hound::WavReader::new(Cursor::new(&uploads[0])).unwrap();
    assert_eq!((split.spec().sample_rate, split.duration()), (44100, 441));
    let midi = hound::WavReader::new(Cursor::new(&uploads[1])).unwrap();
    assert_eq!((midi.spec().sample_rate, midi.duration()), (48000, 48480));
}

#[tokio::test]
async fn cached_paths_are_retried_and_output_groups_rollback() {
    let calls = Calls::default();
    let f = calls.fixture().await;
    let p = f.project().await;
    let item = f.upload(&p, wav(1, 44100, &[0; 441])).await;
    let db = f.db();
    db.execute(
        "INSERT INTO staged_uploads(asset_id,server_identity,remote_path) VALUES(?,?,'/expired')",
        params![item["id"].as_str(), f.state.backend_url],
    )
    .unwrap();
    db.execute_batch("CREATE TRIGGER fail_second BEFORE INSERT ON assets WHEN NEW.label LIKE '%(b)' BEGIN SELECT RAISE(ABORT,'rollback'); END;").unwrap();
    let raw = STANDARD.encode(wav(1, 44100, &[0; 441]));
    calls.respond(
        StatusCode::BAD_REQUEST,
        json!({"error":{"message":"missing /expired"}}),
    );
    calls.respond(
        StatusCode::OK,
        json!({"named_audio_outputs":[{"id":"a","audio":raw},{"id":"b","audio":raw}]}),
    );
    let body = json!({"taskId":"stems.separate","modelId":SEP,"inputs":[{"assetId":item["id"],"role":"source"}]});
    let job = f
        .api("POST", &format!("projects/{p}/jobs"), body, 201)
        .await;
    library::jobs::start(f.state.clone()).await.unwrap();
    let result = done(&f, &p, &job["id"]).await;
    assert_eq!(result["state"], "failed");
    assert_eq!(result["attempts"], 1);
    assert_eq!(calls.uploads.lock().unwrap().len(), 1);
    assert_eq!(result["outputAssetIds"], json!([]));
    assert_eq!(fs::read_dir(f.project_dir(&p)).unwrap().count(), 1);
}

#[tokio::test]
async fn install_folder_conflicts_cancel_and_remove() {
    let calls = Calls::default();
    let f = calls.fixture().await;
    let path = format!("catalog/packages/{MODEL}");
    f.api("POST", &format!("{path}/install"), Value::Null, 200)
        .await;
    f.api(
        "POST",
        "catalog/packages/ace_step_turbo_bf16/install",
        Value::Null,
        409,
    )
    .await;
    f.api("POST", &format!("{path}/install/stop"), Value::Null, 200)
        .await;
    assert_eq!(
        f.db()
            .query_row("SELECT state FROM installs", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "cancelled"
    );
    f.api("DELETE", &path, Value::Null, 200).await;
    f.api("POST", "backend/unload", Value::Null, 200).await;
    assert_eq!(calls.posts.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn native_midi_without_an_inference_server() {
    let f = Fixture::new();
    let p = f.project().await;
    let tasks = f.api("GET", "tasks", Value::Null, 200).await;
    let midi = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "analyze.midi")
        .unwrap();
    assert!(midi["packageIds"]
        .as_array()
        .unwrap()
        .contains(&json!("rust-yin")));
    library::jobs::start(f.state.clone()).await.unwrap();
    // A single synthetic 440 Hz test signal with silence before and after it.
    let samples: Vec<_> = (0..44100)
        .map(|i| {
            if (4410..39690).contains(&i) {
                ((i as f64 * 440. * std::f64::consts::TAU / 44100.).sin() * 10000.) as i16
            } else {
                0
            }
        })
        .collect();
    for silent in [true, false] {
        let bytes = if silent {
            wav(1, 8000, &[0; 800])
        } else {
            wav(1, 44100, &samples)
        };
        let source = f.upload(&p, bytes).await;
        let job=f.api("POST",&format!("projects/{p}/jobs"),json!({"taskId":"analyze.midi","modelId":"rust-yin","inputs":[{"assetId":source["id"],"role":"source"}]}),201).await;
        let result = done(&f, &p, &job["id"]).await;
        if silent {
            assert_eq!(result["state"], "failed");
            assert!(result["error"].as_str().unwrap().contains("pitch"));
            continue;
        }
        assert_eq!(result["state"], "complete", "{result}");
        let list = f
            .api("GET", &format!("projects/{p}/midi"), Value::Null, 200)
            .await;
        assert_eq!(list[0]["noteCount"], 1);
        assert_eq!(list[0]["notes"][0]["pitch"], 69);
        assert!((0.07..0.14).contains(&list[0]["notes"][0]["start"].as_f64().unwrap()));
        let id = list[0]["id"].as_str().unwrap();
        let (_, data) = f
            .request(
                "GET",
                &format!("projects/{p}/midi/{id}/download"),
                &[],
                "",
                200,
            )
            .await;
        assert_eq!(&data[..4], b"MThd");
        assert_eq!(&data[14..18], b"MTrk");
        assert_eq!(
            u32::from_be_bytes(data[18..22].try_into().unwrap()) as usize,
            data.len() - 22
        );
        assert_eq!(&data[data.len() - 4..], &[0, 255, 47, 0]);
    }
}

#[tokio::test]
async fn a_settings_change_never_redirects_a_queued_upload() {
    let calls = Calls::default();
    let f = Fixture::new();
    let p = f.project().await;
    let item = f.upload(&p, wav(1, 44100, &[0; 441])).await;
    let body = json!({"taskId":"stems.separate","modelId":SEP,"inputs":[{"assetId":item["id"],"role":"source"}]});
    let job = f
        .api("POST", &format!("projects/{p}/jobs"), body, 201)
        .await;
    let new = calls.fixture().await;
    f.api(
        "PUT",
        "settings",
        json!({"backendUrl":new.state.backend_url}),
        200,
    )
    .await;
    library::jobs::start(f.state.clone()).await.unwrap();
    let result = done(&f, &p, &job["id"]).await;
    assert_eq!(result["state"], "failed");
    assert!(result["error"]
        .as_str()
        .unwrap()
        .contains("Backend changed"));
    assert!(calls.uploads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn backend_busy_retry_keeps_one_job_and_one_output() {
    let calls = Calls::default();
    let f = calls.fixture().await;
    let p = f.project().await;
    calls.respond(StatusCode::SERVICE_UNAVAILABLE, json!({}));
    calls.respond(
        StatusCode::OK,
        json!({"audio":STANDARD.encode(wav(1,8000,&[0;8]))}),
    );
    let queued = f
        .api("POST", &format!("projects/{p}/jobs"), request(), 201)
        .await;
    library::jobs::start(f.state.clone()).await.unwrap();
    let job = done(&f, &p, &queued["id"]).await;
    assert_eq!(job["attempts"], 1);
    assert_eq!(job["state"], "complete", "{job}");
    assert_eq!(job["outputAssetIds"].as_array().unwrap().len(), 1);
    assert_eq!(
        calls
            .posts
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/v1/tasks/run")
            .count(),
        2
    );
}

#[tokio::test]
async fn polling_resumes_active_downloads_on_startup() {
    let calls = Calls::default();
    let f = calls.fixture().await;
    f.api(
        "POST",
        &format!("catalog/packages/{MODEL}/install"),
        Value::Null,
        200,
    )
    .await;
    library::jobs::start(f.state.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let report = f
                .db()
                .query_row("SELECT state,downloaded_bytes FROM installs", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
                })
                .unwrap();
            if report.0 == "complete" {
                assert_eq!(report.1, Some(42));
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn local_roformer_catalog_and_failure_do_not_require_a_backend() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let model = "rust-mel-roformer";
    let tasks = f.api("GET", "tasks", Value::Null, 200).await;
    let matching: Vec<_> = tasks
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["packageIds"].as_array().unwrap().contains(&json!(model)))
        .map(|v| &v["id"])
        .collect();
    assert_eq!(matching, vec!["stems.separate"]);
    let catalog = f.api("GET", "catalog", Value::Null, 200).await;
    assert_eq!(catalog["live"], "unavailable");
    let package = &catalog["families"][0]["packages"][0];
    assert_eq!(package["id"], model);
    assert_eq!(package["installed"], false);
    let body = |task: &str, source: &Value| json!({"taskId":task,"modelId":model,"inputs":[{"assetId":source["id"],"role":"source"}]});
    let surround = f.upload(&p, wav(4, 44100, &[0; 400])).await;
    f.api("POST", &path, body("stems.separate", &surround), 400)
        .await;
    let source = f.upload(&p, wav(1, 16000, &[0; 160])).await;
    f.api("POST", &path, body("analyze.midi", &source), 400)
        .await;
    library::jobs::start(f.state.clone()).await.unwrap();
    let weights = f
        .dir
        .path()
        .join("models/mel-roformer-mlx/model.safetensors");
    for expected in ["Install", "checksum"] {
        if expected == "checksum" {
            fs::create_dir_all(weights.parent().unwrap()).unwrap();
            fs::write(&weights, b"invalid model").unwrap();
            assert_eq!(
                f.api("GET", "storage", Value::Null, 200).await["localModelBytes"],
                13
            );
        }
        let job = f
            .api("POST", &path, body("stems.separate", &source), 201)
            .await;
        let result = done(&f, &p, &job["id"]).await;
        assert_eq!(result["state"], "failed");
        assert!(
            result["error"].as_str().unwrap().contains(expected),
            "{result}"
        );
        assert_eq!(result["attempts"], 0);
        assert_eq!(result["outputAssetIds"], json!([]));
    }
    f.api(
        "DELETE",
        &format!("catalog/packages/{model}"),
        Value::Null,
        200,
    )
    .await;
    assert!(!weights.exists());
    assert_eq!(
        f.api("GET", "storage", Value::Null, 200).await["localModelBytes"],
        0
    );
}

#[tokio::test]
async fn local_musicgen_validates_and_keeps_its_seed_offline() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let id = "rust-musicgen-small";
    let task = "generate.musicgen";
    let tasks = f.api("GET", "tasks", Value::Null, 200).await;
    let spec = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == task)
        .unwrap();
    assert_eq!(spec["packageIds"], json!([id]));
    let dir = f.dir.path().join("models/musicgen-small");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("tokenizer.json"), "invalid").unwrap();
    let catalog = f.api("GET", "catalog", Value::Null, 200).await;
    let pkg = &catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .unwrap()["packages"][0];
    assert_eq!(pkg["installed"], false);
    assert_eq!(pkg["partial"], true);
    let body = |p: Value| json!({"taskId":task,"modelId":id,"params":p});
    for invalid in [
        json!({"prompt":" "}),
        json!({"prompt":"test","durationSeconds":0}),
        json!({"prompt":"test","durationSeconds":31}),
        json!({"prompt":"test","topK":1.5}),
        json!({"prompt":"test","temperature":0}),
        json!({"prompt":"test","seed":-1}),
    ] {
        f.api("POST", &path, body(invalid), 400).await;
    }
    f.api(
        "POST",
        &path,
        json!({"taskId":task,"modelId":MODEL,"params":{"prompt":"test"}}),
        400,
    )
    .await;
    f.api(
        "POST",
        &path,
        json!({"taskId":"generate.text2music","modelId":id,"params":{"prompt":"test"}}),
        400,
    )
    .await;
    let job = f
        .api("POST", &path, body(json!({"prompt":"test"})), 201)
        .await;
    assert!(job["params"]["seed"].as_u64().is_some());
    assert_eq!(job["params"]["durationSeconds"], 5);
    library::jobs::start(f.state.clone()).await.unwrap();
    let result = done(&f, &p, &job["id"]).await;
    assert_eq!(result["params"], job["params"]);
    assert_eq!(result["attempts"], 0);
    assert!(result["error"].as_str().unwrap().contains("checksum"));
    assert_eq!(result["outputAssetIds"], json!([]));
    f.api(
        "DELETE",
        &format!("catalog/packages/{id}"),
        Value::Null,
        200,
    )
    .await;
    assert!(!dir.join("tokenizer.json").exists());
}

#[tokio::test]
async fn ace_step_keeps_full_song_settings_and_rejects_broken_weights_locally() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let id = "rust-ace-step-turbo";
    let task = "generate.acestep";
    let body = |params: Value| json!({"taskId":task,"modelId":id,"params":params});
    let tasks = f.api("GET", "tasks", Value::Null, 200).await;
    let spec = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == task)
        .unwrap();
    assert_eq!(spec["packageIds"], json!([id]));
    assert_eq!(spec["vocals"], "both");
    for invalid in [
        json!({"prompt":" "}),
        json!({"prompt":"jazz","durationSeconds":4}),
        json!({"prompt":"jazz","vocalStyle":"invalid"}),
        json!({"prompt":"jazz","lyricTiming":-0.1}),
        json!({"prompt":"jazz","lyricTiming":2.1}),
        json!({"prompt":"jazz","lyricGuide":"unknown"}),
        json!({"prompt":"jazz","lyricCheck":"invalid"}),
        json!({"prompt":"jazz","deEss":6.1}),
        json!({"prompt":"jazz","vocalPresence":4}),
        json!({"prompt":"jazz","durationSeconds":301}),
        json!({"prompt":"jazz","durationSeconds":120.5}),
        json!({"prompt":"jazz","bpm":90.3}),
        json!({"prompt":"jazz","seed":4294967296u64}),
        json!({"prompt":"jazz","lyrics":"<|endoftext|>"}),
        json!({"prompt":"jazz","language":"en\nlyrics"}),
    ] {
        f.api("POST", &path, body(invalid), 400).await;
    }
    f.api(
        "POST",
        &path,
        json!({"taskId":task,"modelId":MODEL,"params":{"prompt":"test"}}),
        400,
    )
    .await;
    let folder = f
        .dir
        .path()
        .join("models/ace-step-1.5/Qwen3-Embedding-0.6B");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("tokenizer.json"), "invalid").unwrap();
    let catalog = f.api("GET", "catalog", Value::Null, 200).await;
    let family = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .unwrap();
    assert_eq!(family["packages"][0]["partial"], true);
    let params = json!({"prompt":"soft folk duet","lyricFocus":1.25,"lyricTiming":0.8,"lyricGuide":"ordered","lyricCheck":"off","deEss":2.5,"vocalStyle":"clear","vocalPresence":1.5,"durationSeconds":300,"lyrics":"[Verse]\nMorning finds my window open","language":"en","bpm":106,"keyscale":"D major","timesignature":"4","seed":234});
    let job = f.api("POST", &path, body(params.clone()), 201).await;
    library::jobs::start(f.state.clone()).await.unwrap();
    let result = done(&f, &p, &job["id"]).await;
    assert_eq!(result["params"], params);
    assert_eq!(result["attempts"], 0);
    assert!(result["error"].as_str().unwrap().contains("checksum"));
    assert_eq!(result["outputAssetIds"], json!([]));
    f.api(
        "DELETE",
        &format!("catalog/packages/{id}"),
        Value::Null,
        200,
    )
    .await;
    assert!(!folder.join("tokenizer.json").exists());
}

#[tokio::test]
async fn local_ace_remix_validates_source_and_persists_lineage() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let model = "rust-ace-step-turbo";
    let tasks = f.api("GET", "tasks", Value::Null, 200).await;
    for id in ["remix.cover", "remix.repaint"] {
        let t = tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap();
        assert!(t["packageIds"].as_array().unwrap().contains(&json!(model)));
        assert!(t["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "steps"));
        let fields = t["modelFields"][model].as_array().unwrap();
        assert!(!fields.iter().any(|v| v["name"] == "steps"));
        for name in [
            "lyricFocus",
            "lyricGuide",
            "lyricTiming",
            "vocalStyle",
            "vocalPresence",
            "deEss",
        ] {
            assert!(fields.iter().any(|v| v["name"] == name));
        }
    }
    let item = f.upload(&p, wav(1, 8000, &vec![1000; 16000])).await;
    let short = f.upload(&p, wav(1, 8000, &[0, 0])).await;
    let body = |task: &str, id: &Value, params: Value| {
        json!({"modelId":model,"taskId":task,
        "inputs":[{"assetId":id,"role":"source"}],"params":params})
    };
    let id = &item["id"];
    for params in [
        json!({"regionStart":0,"regionEnd":2.1}),
        json!({"regionStart":0.5,"regionEnd":0.5}),
        json!({"regionStart":0,"regionEnd":1,"strength":1.5}),
    ] {
        f.api("POST", &path, body("remix.repaint", id, params), 400)
            .await;
    }
    for params in [
        json!({"prompt":"jazz","steps":9}),
        json!({"prompt":"jazz","lyricFocus":2.1}),
        json!({"prompt":" "}),
    ] {
        f.api("POST", &path, body("remix.cover", id, params), 400)
            .await;
    }
    f.api(
        "POST",
        &path,
        body("remix.cover", &short["id"], json!({"prompt":"jazz"})),
        400,
    )
    .await;
    f.api(
        "POST",
        &path,
        json!({"modelId":model,"taskId":"remix.cover","params":{"prompt":"jazz"}}),
        400,
    )
    .await;
    let queued = f
        .api(
            "POST",
            &path,
            body(
                "remix.repaint",
                id,
                json!({"regionStart":0.25,"regionEnd":1.8,"strength":0}),
            ),
            201,
        )
        .await;
    assert!(queued["params"]["seed"].is_u64());
    library::jobs::start(f.state.clone()).await.unwrap();
    let result = done(&f, &p, &queued["id"]).await;
    assert_eq!(result["state"], "complete", "{result}");
    assert_eq!(result["inputs"][0]["assetId"], *id);
    let output = result["outputAssetIds"][0].as_str().unwrap();
    let (_, data) = f
        .request(
            "GET",
            &format!("projects/{p}/assets/{output}/audio"),
            &[],
            "",
            200,
        )
        .await;
    let wav = hound::WavReader::new(Cursor::new(data)).unwrap();
    assert_eq!(wav.duration(), 96000);
    assert_eq!(wav.spec().sample_rate, 48000);
    assert_eq!(wav.spec().channels, 2);
    let cover = f
        .api(
            "POST",
            &path,
            body(
                "remix.cover",
                id,
                json!({"prompt":"jazz","language":"fr","lyricFocus":1.1}),
            ),
            201,
        )
        .await;
    let result = done(&f, &p, &cover["id"]).await;
    assert_eq!(result["state"], "failed");
    assert_eq!(result["attempts"], 0);
    assert!(result["error"]
        .as_str()
        .unwrap()
        .contains("Install the local model"));
}

#[tokio::test]
async fn local_lyric_checker_is_optional_and_verifies_its_install_before_generation() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let body = json!({"modelId":"rust-ace-step-turbo","taskId":"generate.acestep",
        "params":{"prompt":"acoustic guitar","lyrics":"[Chorus]\nMorning sun\n[Repeat Chorus]","lyricCheck":"compare"}});
    let reject = f.api("POST", &path, body.clone(), 400).await;
    assert!(reject["error"].as_str().unwrap().contains("Whisper"));
    assert_eq!(f.api("GET", &path, Value::Null, 200).await, json!([]));
    let dir = f.dir.path().join("models/whisper-base.en");
    fs::create_dir_all(&dir).unwrap();
    for name in ["config.json", "model.safetensors", "tokenizer.json"] {
        fs::write(dir.join(name), b"invalid").unwrap();
    }
    let catalog = f.api("GET", "catalog", Value::Null, 200).await;
    let model = catalog["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "rust-whisper-base-en")
        .unwrap();
    assert_eq!(model["packages"][0]["installed"], true);
    let job = f.api("POST", &path, body, 201).await;
    assert_eq!(
        job["params"]["lyrics"],
        "[Chorus]\nMorning sun\n[Chorus]\nMorning sun"
    );
    library::jobs::start(f.state.clone()).await.unwrap();
    let result = done(&f, &p, &job["id"]).await;
    assert!(result["error"].as_str().unwrap().contains("checksum"));
    assert!(result.get("lyricReview").is_none());
    assert_eq!(result["outputAssetIds"], json!([]));
    f.api(
        "DELETE",
        "catalog/packages/rust-whisper-base-en",
        Value::Null,
        200,
    )
    .await;
    assert!(!dir.join("model.safetensors").exists());
}

#[tokio::test]
async fn english_repair_is_local_only_and_requires_a_source_and_checker() {
    let f = Fixture::new();
    let p = f.project().await;
    let path = format!("projects/{p}/jobs");
    let tasks = f.api("GET", "tasks", Value::Null, 200).await;
    let spec = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "remix.repair")
        .unwrap();
    assert_eq!(spec["inputRoles"], json!(["source", "alternate"]));
    assert_eq!(spec["optionalInputRoles"], json!(["alternate"]));
    assert_eq!(spec["packageIds"], json!(["rust-ace-step-turbo"]));
    let fields = spec["fields"].as_array().unwrap();
    assert!(fields
        .iter()
        .any(|f| f["name"] == "lyrics" && f["required"] == true));
    assert!(!fields
        .iter()
        .any(|f| f["name"] == "regionStart" || f["name"] == "durationSeconds"));
    let asset = f.upload(&p, wav(1, 8000, &vec![1000; 16000])).await;
    let body = json!({"modelId":"rust-ace-step-turbo","taskId":"remix.repair","params":{"lyrics":"[Chorus]\nLight the way\n[Repeat Chorus]"},"inputs":[{"role":"source","assetId":asset["id"]}]});
    let err = f.api("POST", &path, body.clone(), 400).await;
    assert!(err["error"].as_str().unwrap().contains("Whisper"));
    let err=f.api("POST",&path,json!({"modelId":"rust-ace-step-turbo","taskId":"generate.acestep","params":{"lyrics":"Look around","prompt":"soft solo vocal","lyricCheck":"repair"}}),400).await;
    assert!(err["error"].as_str().unwrap().contains("Whisper"));
    let dir = f.dir.path().join("models/whisper-base.en");
    fs::create_dir_all(&dir).unwrap();
    for name in ["config.json", "model.safetensors", "tokenizer.json"] {
        fs::write(dir.join(name), b"invalid").unwrap();
    }
    let mut invalid = body.clone();
    invalid["inputs"] = json!([]);
    f.api("POST", &path, invalid, 400).await;
    let mut invalid = body.clone();
    invalid["params"]["lyrics"] = json!("[Instrumental]");
    f.api("POST", &path, invalid, 400).await;
    let mut paired = body.clone();
    paired["inputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"alternate","assetId":asset["id"]}));
    let err = f.api("POST", &path, paired.clone(), 400).await;
    assert!(err["error"].as_str().unwrap().contains("different WAV"));
    let second = f.upload(&p, wav(1, 8000, &vec![500; 16000])).await;
    paired["inputs"][1]["assetId"] = second["id"].clone();
    paired["inputs"].as_array_mut().unwrap().reverse();
    let multi = f.api("POST", &path, paired, 201).await;
    assert!(multi["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["role"] == "alternate" && v["assetId"] == second["id"]));
    let accepted = f.api("POST", &path, body, 201).await;
    assert_eq!(accepted["inputs"][0]["assetId"], asset["id"]);
    assert_eq!(
        accepted["params"]["lyrics"],
        "[Chorus]\nLight the way\n[Chorus]\nLight the way"
    );
}
