use super::*;
use backend::Backend;

async fn claim(s: &AppState, preferred: Option<String>) -> Result<Option<Value>, Error> {
    let default = s.backend_url.clone();
    run(s.clone(), move |db| {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(internal)?;
        let next = tx
            .query_row(
                "SELECT project_id,id FROM jobs WHERE state='queued'
            ORDER BY (model_id=?1) DESC,created_at,rowid LIMIT 1",
                [preferred],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(internal)?;
        let Some((p, id)) = next else { return Ok(None) };
        tx.execute(
            "UPDATE jobs SET state='staging',started_at=coalesce(started_at,datetime('now')),
            updated_at=datetime('now'),error=NULL WHERE id=? AND state='queued'",
            [&id],
        )
        .map_err(internal)?;
        tx.execute(
            "INSERT OR IGNORE INTO rust_job_targets VALUES(?,?)",
            params![id, url(&tx, &default)?],
        )
        .map_err(internal)?;
        let target: String = tx
            .query_row(
                "SELECT backend_url FROM rust_job_targets WHERE job_id=?",
                [&id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        let mut job = history::job(&tx, &p, &id)?;
        job["target"] = json!(target);
        tx.commit().map_err(internal)?;
        Ok(Some(job))
    })
    .await
}

fn message(e: &Error) -> String {
    e.1 .0["error"]
        .as_str()
        .unwrap_or("Task failed")
        .chars()
        .take(2048)
        .collect()
}

async fn execute(s: &AppState, job: &Value) -> Result<(), Error> {
    let id = text(job, "id")?;
    let model = text(job, "modelId")?;
    let task = registry::task(&text(job, "taskId")?, &model)?;
    let params = task.validate(&job["params"])?;
    if model == musicgen::ID || model == ace::ID {
        let root = storage::root(s);
        let dir = local::package(&model).ok_or_else(missing)?.dir(s);
        let queue = s.queue.clone();
        queue
            .decoded_percent
            .store(0, std::sync::atomic::Ordering::Relaxed);
        queue
            .lyric_phase
            .store(0, std::sync::atomic::Ordering::Relaxed);
        let job = job.clone();
        return run(s.clone(), move |db| {
            local::generate(db, &root, &dir, &job, &params, &queue)
        })
        .await;
    }
    if model == roformer::ID {
        let job = job.clone();
        let root = storage::root(s);
        let weights = roformer::install::PACKAGE.dir(s).join("model.safetensors");
        return run(s.clone(), move |db| {
            roformer::separate(db, &root, &weights, &job)
        })
        .await;
    }
    if model == LOCAL_MIDI {
        let job = job.clone();
        let root = storage::root(s);
        return run(s.clone(), move |db| native::transcribe(db, &root, &job)).await;
    }
    let backend = Backend::current(s).await?;
    if job["target"] != backend.base {
        return Err(bad(
            "Backend changed while queued. Submit again to use the new backend.",
        ));
    }
    let staged = stage::prepare(s, &backend, job, task).await?;
    backend
        .load(&model, task.server_task(&staged.paths))
        .await?;
    run(s.clone(),move|db|{
        if db.execute("UPDATE jobs SET state='running',updated_at=datetime('now') WHERE id=? AND state='staging'",[id]).map_err(internal)?!=1{
            return Err(missing())
        }
        Ok(())
    }).await?;
    let response = backend
        .infer(&model, task.request(&params, &staged.paths))
        .await;
    let result = match response {
        Ok(v) => v,
        Err(e) => {
            let reason = message(&e);
            let stale: Vec<_> = staged
                .reused
                .into_iter()
                .filter(|(_, path)| reason.contains(path))
                .collect();
            if !stale.is_empty() && job["attempts"] == 0 {
                run(s.clone(),move|db|{
                    for (asset,path) in stale{
                        db.execute("DELETE FROM staged_uploads WHERE asset_id=? AND server_identity=? AND remote_path=?",params![asset,backend.base,path]).map_err(internal)?;
                    }
                    Ok(())
                }).await?;
                return Err(err(StatusCode::GONE, "Restaging expired backend upload"));
            }
            return Err(e);
        }
    };
    let root = storage::root(s);
    let job = job.clone();
    run(s.clone(), move |db| {
        results::store(db, &root, &job, task, staged.source.as_ref(), result)
    })
    .await
}

fn backoff(attempts: u64) -> Duration {
    Duration::from_secs((5u64 << attempts.min(5)).min(120))
}

async fn settle(s: &AppState, job: &Value, e: Error) -> Result<Duration, Error> {
    let attempts = job["attempts"].as_u64().unwrap_or(0);
    let retry = match e.0 {
        StatusCode::SERVICE_UNAVAILABLE if attempts < 9 => Some(backoff(attempts)),
        StatusCode::GONE if attempts == 0 => Some(Duration::ZERO),
        _ => None,
    };
    let id = text(job, "id")?;
    let reason = message(&e);
    run(s.clone(),move|db|{
        if let Some(delay)=retry{
            db.execute("UPDATE jobs SET state='queued',attempts=attempts+1,updated_at=datetime('now')
                WHERE id=? AND state IN ('staging','running')",[id]).map_err(internal)?;
            return Ok(delay)
        }
        db.execute("UPDATE jobs SET state='failed',error=?,finished_at=datetime('now'),updated_at=datetime('now')
            WHERE id=? AND state IN ('staging','running')",params![reason,id]).map_err(internal)?;
        Ok(Duration::ZERO)
    }).await
}

pub(super) async fn drain(s: AppState) {
    let mut preferred = None;
    loop {
        let guard = s.queue.gpu.lock().await;
        let job = match claim(&s, preferred.clone()).await {
            Ok(Some(job)) => job,
            Ok(None) => {
                drop(guard);
                s.queue.wake.notified().await;
                continue;
            }
            Err(e) => {
                tracing::error!("Queue claim failed: {}", message(&e));
                drop(guard);
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        preferred = job["modelId"].as_str().map(str::to_owned);
        let result = execute(&s, &job).await;
        drop(guard);
        if let Err(e) = result {
            // Never run an inference twice because the local state write failed.
            loop {
                match settle(&s, &job, e.clone()).await {
                    Ok(delay) => {
                        tokio::time::sleep(delay).await;
                        break;
                    }
                    Err(_) => {
                        tracing::error!("Retrying job state update");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        }
    }
}
