use super::*;
use backend::Backend;
use registry::PACKAGES;

fn directory(id: &str) -> Result<&'static str, Error> {
    PACKAGES[id]["directory"]
        .as_str()
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Unknown model package"))
}

fn progress(status: &Value) -> (&'static str, Option<&str>) {
    match status["state"].as_str() {
        Some("complete") if status["exit_code"] == 0 => ("complete", None),
        Some("failed" | "complete") => (
            "failed",
            Some(status["message"].as_str().unwrap_or("Download failed")),
        ),
        Some("disabled") => (
            "interrupted",
            Some("This backend no longer allows model management"),
        ),
        Some("running" | "queued") => ("running", None),
        _ => (
            "interrupted",
            Some("The backend no longer knows this download. Install again to restart it."),
        ),
    }
}

async fn refresh(s: &AppState) -> Result<(), Error> {
    let _guard = s.queue.installs.lock().await;
    let records = run(s.clone(), |db| {
        let mut stmt = db
            .prepare("SELECT backend_url,package_id FROM installs WHERE state='running'")
            .map_err(internal)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(internal)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)
    })
    .await?;
    for (url, id) in records {
        let backend = Backend::at(s, url.clone());
        let path = format!(
            "/v1/ui/models/install-status?id={}",
            percent_encoding::utf8_percent_encode(&id, percent_encoding::NON_ALPHANUMERIC)
        );
        let report = match backend.get(&path).await {
            Ok(v) => v,
            Err((StatusCode::FORBIDDEN, _)) => json!({"state":"disabled"}),
            Err(_) => continue, // A network failure says nothing about download completion.
        };
        run(s.clone(), move |db| {
            let (state, error) = progress(&report);
            db.execute(
                "UPDATE installs SET state=?,phase=?,downloaded_bytes=coalesce(?,downloaded_bytes),
                total_bytes=coalesce(?,total_bytes),error=?,updated_at=datetime('now')
                WHERE package_id=? AND backend_url=? AND state='running'",
                params![
                    state,
                    report["state"].as_str(),
                    report["downloaded_bytes"].as_i64(),
                    report["total_bytes"].as_i64(),
                    error,
                    id,
                    url
                ],
            )
            .map_err(internal)?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}
pub(super) async fn poll(s: AppState) {
    loop {
        if let Err((status, _)) = refresh(&s).await {
            tracing::warn!(%status,"Could not update model downloads")
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn check_folder(s: &AppState, base: &str, id: &str) -> Result<(), Error> {
    let wanted = directory(id)?;
    let url = base.to_owned();
    run(s.clone(), move |db| {
        let mut stmt = db
            .prepare("SELECT package_id FROM installs WHERE backend_url=? AND state='running'")
            .map_err(internal)?;
        let rows = stmt
            .query_map([url], |r| r.get::<_, String>(0))
            .map_err(internal)?;
        for row in rows {
            let other = row.map_err(internal)?;
            if directory(&other).ok() == Some(wanted) {
                return Err(conflict(&format!(
                    "{other} is downloading into the same directory"
                )));
            }
        }
        Ok(())
    })
    .await
}

pub async fn install(State(s): State<AppState>, Path(id): Path<String>) -> ResultJson {
    if let Some(package) = local::package(&id) {
        package.install(&s).await?;
        return catalog::catalog(State(s)).await;
    }
    let guard = s.queue.installs.lock().await;
    let backend = Backend::current(&s).await?;
    check_folder(&s, &backend.base, &id).await?;
    backend
        .manage("/v1/ui/models/install", json!({"id":id}))
        .await?;
    run(s.clone(),move|db|{
        db.execute("INSERT INTO installs(package_id,backend_url,state,phase) VALUES(?,?,'running','queued')
            ON CONFLICT(package_id,backend_url) DO UPDATE SET state='running',phase='queued',error=NULL,
            downloaded_bytes=NULL,total_bytes=NULL,started_at=datetime('now'),updated_at=datetime('now')",
            params![id,backend.base]).map_err(internal)?;
        Ok(())
    }).await?;
    drop(guard);
    catalog::catalog(State(s)).await
}
pub async fn stop(State(s): State<AppState>, Path(id): Path<String>) -> ResultJson {
    if let Some(package) = local::package(&id) {
        package.stop(&s).await?;
        return catalog::catalog(State(s)).await;
    }
    directory(&id)?;
    let guard = s.queue.installs.lock().await;
    let backend = Backend::current(&s).await?;
    backend
        .manage("/v1/ui/models/install/stop", json!({"id":id}))
        .await?;
    run(s.clone(),move|db|{
        db.execute("UPDATE installs SET state='cancelled',updated_at=datetime('now') WHERE package_id=? AND backend_url=? AND state='running'",params![id,backend.base]).map_err(internal)?;
        Ok(())
    }).await?;
    drop(guard);
    catalog::catalog(State(s)).await
}
pub async fn remove(State(s): State<AppState>, Path(id): Path<String>) -> ResultJson {
    if let Some(package) = local::package(&id) {
        package.remove(&s).await?;
        return catalog::catalog(State(s)).await;
    }
    let guard = s.queue.installs.lock().await;
    let backend = Backend::current(&s).await?;
    check_folder(&s, &backend.base, &id).await?;
    let gpu = s
        .queue
        .gpu
        .try_lock()
        .map_err(|_| conflict("A job is using the backend"))?;
    backend
        .manage("/v1/ui/models/delete", json!({"id":id}))
        .await?;
    run(s.clone(), move |db| {
        db.execute(
            "DELETE FROM installs WHERE package_id=? AND backend_url=?",
            params![id, backend.base],
        )
        .map_err(internal)?;
        Ok(())
    })
    .await?;
    drop(gpu);
    drop(guard);
    catalog::catalog(State(s)).await
}
pub async fn clean(State(s): State<AppState>) -> ResultJson {
    let guard = s.queue.installs.lock().await;
    let backend = Backend::current(&s).await?;
    let mut removed = None;
    for id in PACKAGES.as_object().unwrap().keys() {
        check_folder(&s, &backend.base, id).await?;
    }
    for id in PACKAGES.as_object().unwrap().keys() {
        let result = backend
            .manage("/v1/ui/models/clean-partial", json!({"id":id}))
            .await?;
        let words: Vec<_> = result["message"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        if let Some(n) = words
            .windows(3)
            .find(|w| w[0].eq_ignore_ascii_case("cleaned") && w[2].eq_ignore_ascii_case("partial"))
            .and_then(|w| w[1].parse::<u64>().ok())
        {
            removed = Some(n.saturating_add(removed.unwrap_or(0)));
        }
    }
    drop(guard);
    let mut response = json!({"catalog":catalog::catalog(State(s)).await?.0});
    if let Some(n) = removed {
        response["removed"] = json!(n)
    }
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_match_recorded_downloads() {
        for (fixture, expected) in [
            ("running", "running"),
            ("complete", "complete"),
            ("failed", "failed"),
            ("unknown", "interrupted"),
        ] {
            let path = format!("../src/server/audiocpp/fixtures/install-status-{fixture}.json");
            let data = std::fs::read(path).unwrap();
            assert_eq!(
                progress(&serde_json::from_slice(&data).unwrap()).0,
                expected
            );
        }
    }
}
