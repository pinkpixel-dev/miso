use super::*;
use axum::{
    body::Body,
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use tokio_util::io::ReaderStream;

fn descriptor(v: &Value) -> Option<String> {
    let text = match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_owned(),
        Value::Array(items) if items.len() <= 24 => {
            let mut parts = Vec::new();
            for item in items {
                let part = item.as_str()?.trim();
                if !part.is_empty() && !parts.contains(&part) {
                    parts.push(part)
                }
            }
            parts.join(", ")
        }
        _ => return None,
    };
    (text.encode_utf16().count() <= 600).then_some(text)
}
pub(super) fn studio(raw: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let style = descriptor(if v["style"].is_null() {
        &v["genre"]
    } else {
        &v["style"]
    })?;
    let extra = descriptor(&v["customStyle"])?;
    let combined = [style, extra]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let vocal = if v["vocalStyle"].is_null() {
        ""
    } else {
        v["vocalStyle"].as_str()?.trim()
    };
    let mode = v["vocalMode"].as_str()?;
    if !matches!(mode, "male" | "female" | "instrumental" | "duet")
        || combined.encode_utf16().count() > 600
        || vocal.encode_utf16().count() > 400
    {
        return None;
    }
    Some(
        json!({"style":combined,"mood":descriptor(&v["mood"])?,"vocalMode":mode,"vocalStyle":vocal}),
    )
}

fn jobs(db: &Connection, p: &str) -> ResultJson {
    Ok(Json(Value::Array(select(db, p, None)?)))
}
pub(super) fn job(db: &Connection, p: &str, id: &str) -> Result<Value, Error> {
    select(db, p, Some(id))?
        .pop()
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Unknown job"))
}
fn select(db: &Connection, p: &str, id: Option<&str>) -> Result<Vec<Value>, Error> {
    one(db, p)?;
    let mut stmt=db.prepare("SELECT j.*,
        (SELECT report FROM rust_lyric_reviews WHERE job_id=j.id) AS lyric_review,
        (SELECT json_group_array(id ORDER BY created_at,rowid) FROM assets WHERE job_id=j.id AND project_id=j.project_id) AS outputs,
        (SELECT json_group_array(json_object('assetId',l.asset_id,'role',l.role) ORDER BY l.role)
          FROM asset_lineage l JOIN assets a ON a.id=l.asset_id WHERE l.job_id=j.id AND a.project_id=j.project_id) AS inputs
        FROM jobs j WHERE project_id=?1 AND (?2 IS NULL OR j.id=?2) ORDER BY created_at DESC,rowid DESC").map_err(internal)?;
    let rows=stmt.query_map(params![p,id], |r|{
        let field=|key:&str|r.get::<_,String>(key);
        let mut v=json!({"id":field("id")?,"projectId":p,"taskId":field("task_id")?,"modelId":field("model_id")?,
            "params":serde_json::from_str::<Value>(&field("params")?).unwrap_or(json!({})),
            "state":field("state")?,"attempts":r.get::<_,i64>("attempts")?,"createdAt":field("created_at")?,"updatedAt":field("updated_at")?,
            "outputAssetIds":serde_json::from_str::<Value>(&field("outputs")?).unwrap_or(json!([])),
            "inputs":serde_json::from_str::<Value>(&field("inputs")?).unwrap_or(json!([]))});
        for (column,key) in [("title","title"),("original_prompt","originalPrompt"),("error","error"),("started_at","startedAt"),("finished_at","finishedAt"),("dismissed_at","dismissedAt")]{
            if let Some(value)=r.get::<_,Option<String>>(column)?{v[key]=json!(value)}
        }
        if let Some(report)=r.get::<_,Option<String>>("lyric_review")?{v["lyricReview"]=serde_json::from_str(&report).unwrap_or(Value::Null);}
        if let Some(state)=r.get::<_,Option<String>>("studio")?.as_deref().and_then(studio){v["studio"]=state}
        Ok(v)
    }).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(rows)
}

pub async fn list(State(s): State<AppState>, Path(p): Path<String>) -> ResultJson {
    let queue = s.queue.clone();
    run(s, move |db| {
        let mut rows = select(db, &p, None)?;
        for row in &mut rows {
            if row["state"] == "running"
                && (row["modelId"] == jobs::musicgen::ID || row["modelId"] == jobs::ace::ID)
            {
                if matches!(
                    row["params"]["lyricCheck"].as_str(),
                    Some("report" | "compare")
                ) {
                    row["lyricPhase"] =
                        json!(queue.lyric_phase.load(std::sync::atomic::Ordering::Relaxed));
                }
                row["decodedPercent"] = json!(queue
                    .decoded_percent
                    .load(std::sync::atomic::Ordering::Relaxed));
            }
        }
        Ok(Json(Value::Array(rows)))
    })
    .await
}
pub async fn dismiss(State(s): State<AppState>, Path(p): Path<String>) -> ResultJson {
    run(s,move|db|{
        db.execute("UPDATE jobs SET dismissed_at=datetime('now') WHERE project_id=? AND dismissed_at IS NULL AND state IN ('complete','failed','cancelled')",[&p]).map_err(internal)?;
        jobs(db,&p)
    }).await
}

fn artifacts(db: &Connection, p: &str, midi: bool) -> ResultJson {
    one(db, p)?;
    let sql = if midi {
        "SELECT * FROM midi_artifacts WHERE project_id=? ORDER BY created_at DESC,rowid DESC"
    } else {
        "SELECT * FROM score_artifacts WHERE project_id=? ORDER BY created_at DESC,rowid DESC"
    };
    let mut stmt = db.prepare(sql).map_err(internal)?;
    let list=stmt.query_map([p],|r|{
        let field=|key:&str|r.get::<_,String>(key);
        let mut v=json!({"id":field("id")?,"projectId":p,"label":field("label")?,"filename":field("filename")?,"bytes":r.get::<_,i64>("bytes")?,"createdAt":field("created_at")?});
        if let Some(job)=r.get::<_,Option<String>>("job_id")?{v["jobId"]=json!(job)}
        if midi{
            v["sourceAssetId"]=json!(field("source_asset_id")?);
            v["noteCount"]=json!(r.get::<_,i64>("note_count")?);
            if let Some(d)=r.get::<_,Option<f64>>("duration_seconds")?{v["durationSeconds"]=json!(d)}
            v["notes"]=serde_json::from_str::<Value>(&field("events")?).ok().filter(Value::is_array).unwrap_or(json!([]));
        }else{
            v["assetId"]=json!(field("asset_id")?);
            v["abc"]=json!(field("abc")?);
        }
        Ok(v)
    }).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(Json(json!(list)))
}
pub async fn midi(State(s): State<AppState>, Path(p): Path<String>) -> ResultJson {
    run(s, move |db| artifacts(db, &p, true)).await
}
pub async fn scores(State(s): State<AppState>, Path(p): Path<String>) -> ResultJson {
    run(s, move |db| artifacts(db, &p, false)).await
}
pub async fn download(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
) -> Result<Response, Error> {
    let root = storage::root(&s);
    let (filename, path) = run(s, move |db| {
        let name: String = db
            .query_row(
                "SELECT filename FROM midi_artifacts WHERE project_id=? AND id=?",
                params![p, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or_else(missing)?;
        Ok((name, storage::file(&root, &p, &id, "mid")?))
    })
    .await?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(storage::io_error)?;
    let len = file.metadata().await.map_err(storage::io_error)?.len();
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("audio/midi")),
            (header::CONTENT_LENGTH, HeaderValue::from(len)),
            (header::CONTENT_DISPOSITION, media::disposition(&filename)?),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}
pub async fn delete(
    State(s): State<AppState>,
    Path((p, id)): Path<(String, String)>,
) -> ResultJson {
    let root = storage::root(&s);
    run(s, move |db| {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(internal)?;
        if tx
            .execute(
                "DELETE FROM midi_artifacts WHERE project_id=? AND id=?",
                params![p, id],
            )
            .map_err(internal)?
            == 0
        {
            return Err(missing());
        }
        storage::schedule(&tx, &root, &p, &id, "mid")?;
        let list = artifacts(&tx, &p, true)?;
        tx.commit().map_err(internal)?;
        storage::drain(db, &root)?;
        Ok(list)
    })
    .await
}
