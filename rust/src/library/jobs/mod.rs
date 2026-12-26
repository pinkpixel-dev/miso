use super::*;
use rusqlite::TransactionBehavior;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

pub(super) mod ace;
pub mod backend;
pub mod installs;
mod local;
pub(super) mod musicgen;
mod native;
pub(super) mod registry;
pub(super) const LOCAL_MIDI: &str = "rust-yin";
mod results;
pub(super) mod review;
pub(super) mod roformer;
mod stage;
mod worker;

#[derive(Default)]
pub(crate) struct Queue {
    wake: Notify,
    // One inference job at a time. Polling this avoids a database write
    // for every audio token of a long generation.
    pub(super) lyric_phase: std::sync::atomic::AtomicU8,
    pub(super) decoded_percent: std::sync::atomic::AtomicU8,
    // Serialize GPU work with unload and package deletion, including while the
    // job is still staging. Model downloads have a separate lock.
    gpu: Mutex<()>,
    installs: Mutex<()>,
    local_download: Mutex<std::collections::HashMap<&'static str, local::Download>>,
}

fn bad(message: &str) -> Error {
    err(StatusCode::BAD_REQUEST, message)
}
fn conflict(message: &str) -> Error {
    err(StatusCode::CONFLICT, message)
}
fn failed(message: &str) -> Error {
    err(StatusCode::BAD_GATEWAY, message)
}
fn text(v: &Value, key: &str) -> Result<String, Error> {
    v[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| bad(&format!("Missing {key}")))
}
fn optional(v: &Value, limit: usize) -> Result<Option<String>, Error> {
    if v.is_null() {
        return Ok(None);
    }
    let value = v.as_str().ok_or_else(|| bad("Expected text"))?.trim();
    if value.encode_utf16().count() > limit {
        return Err(bad("Text is too long"));
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}
fn url(db: &Connection, default: &str) -> Result<String, Error> {
    text(
        &crate::settings::read(db, default).map_err(internal)?,
        "backendUrl",
    )
}
pub(crate) async fn start(s: AppState) -> Result<(), Error> {
    run(s.clone(),|db|{
        db.execute("UPDATE jobs SET state='failed',error='Interrupted by a studio restart',updated_at=datetime('now'),finished_at=datetime('now') WHERE state IN ('running','staging')",[]).map_err(internal)?;
        Ok(())
    }).await?;
    tokio::spawn(worker::drain(s.clone()));
    tokio::spawn(installs::poll(s));
    Ok(())
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    // A settings edit must never redirect an already queued upload to a
    // different server. Legacy rows are bound on their first claim.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS rust_job_targets(
        job_id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
        backend_url TEXT NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS rust_lyric_reviews(
        job_id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
        report TEXT NOT NULL) STRICT;",
    )
}

fn inputs(
    db: &Connection,
    p: &str,
    t: &registry::Task,
    body: &Value,
    params: &Value,
) -> Result<Vec<(String, String)>, Error> {
    let mut links = Vec::new();
    if !body["inputs"].is_null() && !body["inputs"].is_array() {
        return Err(bad("Expected a list of inputs"));
    }
    for entry in body["inputs"].as_array().into_iter().flatten() {
        let role = text(entry, "role")?;
        let id = text(entry, "assetId")?;
        if !t.input_roles.contains(&role) || links.iter().any(|(_, r)| *r == role) {
            return Err(bad("Unsupported or duplicate input role"));
        }
        let info = one_asset(db, p, &id)?;
        if role == "source" {
            if let (Some(end), Some(duration)) = (
                params["regionEnd"].as_f64(),
                info["durationSeconds"].as_f64(),
            ) {
                if end > duration {
                    return Err(bad("That region runs past the end of the track"));
                }
            }
        }
        links.push((id, role));
    }
    for role in &t.input_roles {
        if !t.optional_input_roles.contains(role) && !links.iter().any(|(_, r)| r == role) {
            return Err(bad(&format!("This task needs a {role} track")));
        }
    }
    Ok(links)
}

pub async fn submit(
    State(s): State<AppState>,
    Path(p): Path<String>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let queue = s.queue.clone();
    if body["modelId"] == ace::ID
        && (body["taskId"] == ace::REPAIR
            || (body["taskId"] == ace::TASK && review::enabled(&body["params"])))
        && review::PACKAGE.info(&s).await["installed"] != true
    {
        return Err(bad(
            "Install Whisper base.en in Models or turn off English lyric check",
        ));
    }
    let default = s.backend_url.clone();
    let result = run(s, move |db| {
        let job = enqueue(db, &p, &default, body)?;
        queue.wake.notify_one();
        Ok(job)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(result)))
}

fn enqueue(db: &mut Connection, p: &str, default: &str, body: Value) -> Result<Value, Error> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    one(&tx, p)?;
    let model = text(&body, "modelId")?;
    let task = registry::task(&text(&body, "taskId")?, &model)?;
    let values = task.validate(&body["params"])?;
    let title = optional(&body["title"], 120)?;
    let original = optional(&body["originalPrompt"], 4000)?
        .filter(|v| Some(v.as_str()) != values["prompt"].as_str().map(str::trim));
    let studio = if body["studio"].is_null() {
        None
    } else {
        Some(
            history::studio(&body["studio"].to_string())
                .ok_or_else(|| bad("Invalid studio state"))?
                .to_string(),
        )
    };
    let links = inputs(&tx, p, task, &body, &values)?;
    if model == LOCAL_MIDI
        && one_asset(&tx, p, &links.first().ok_or_else(missing)?.0)?["format"] != "wav"
    {
        return Err(bad("Local transcription requires a WAV"));
    }
    if model == ace::ID && task.id != ace::TASK {
        for (id, _) in &links {
            ace::check_source(&one_asset(&tx, p, id)?)?;
        }
        if task.id == ace::REPAIR && links.len() == 2 && links[0].0 == links[1].0 {
            return Err(bad("Choose a different WAV as the alternate take"));
        }
    }
    if model == roformer::ID {
        let info = one_asset(&tx, p, &links.first().ok_or_else(missing)?.0)?;
        if info["format"] != "wav" || info["channels"].as_u64().is_some_and(|c| c > 2) {
            return Err(bad("Local separation requires a mono or stereo WAV"));
        }
    }
    let id = Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO jobs(id,project_id,task_id,model_id,params,title,studio,original_prompt,state)
            VALUES(?,?,?,?,?,?,?,?,'queued')",
        params![
            id,
            p,
            task.id,
            model,
            values.to_string(),
            title,
            studio,
            original
        ],
    )
    .map_err(internal)?;
    tx.execute(
        "INSERT INTO rust_job_targets VALUES(?,?)",
        params![id, url(&tx, default)?],
    )
    .map_err(internal)?;
    for (asset, role) in links {
        tx.execute(
            "INSERT INTO asset_lineage(job_id,asset_id,role) VALUES(?,?,?)",
            params![id, asset, role],
        )
        .map_err(internal)?;
    }
    let job = history::job(&tx, p, &id)?;
    tx.commit().map_err(internal)?;
    Ok(job)
}

pub async fn cancel(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
) -> ResultJson {
    run(s,move|db|{
        let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(internal)?;
        let changed=tx.execute("UPDATE jobs SET state='cancelled',finished_at=datetime('now'),updated_at=datetime('now')
            WHERE project_id=? AND id=? AND state='queued'",params![p,id]).map_err(internal)?;
        let job=history::job(&tx,&p,&id)?;
        if changed==0{return Err(conflict("Only queued jobs can be cancelled"))}
        tx.commit().map_err(internal)?;
        Ok(Json(job))
    }).await
}
