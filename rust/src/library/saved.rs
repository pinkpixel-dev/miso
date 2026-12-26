use super::*;
use axum::extract::Query;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Filter {
    kind: Option<String>,
}

fn validate(kind: &str) -> Result<(), Error> {
    if matches!(kind, "prompt" | "lyrics") {
        Ok(())
    } else {
        Err(err(
            StatusCode::BAD_REQUEST,
            "kind must be prompt or lyrics",
        ))
    }
}
fn record(row: &Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id":row.get::<_,String>("id")?,
        "kind":row.get::<_,String>("kind")?,
        "name":row.get::<_,String>("name")?,
        "body":row.get::<_,String>("body")?,
        "createdAt":row.get::<_,String>("created_at")?,
        "updatedAt":row.get::<_,String>("updated_at")?
    }))
}
fn records(db: &Connection, kind: Option<String>) -> ResultJson {
    let mut stmt = db
        .prepare("SELECT * FROM saved_prompts WHERE ?1 IS NULL OR kind=?1 ORDER BY kind,name")
        .map_err(internal)?;
    let rows = stmt
        .query_map([kind], record)
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    Ok(Json(json!(rows)))
}

pub async fn list(State(s): State<AppState>, Query(filter): Query<Filter>) -> ResultJson {
    if let Some(kind) = &filter.kind {
        validate(kind)?;
    }
    run(s, move |db| records(db, filter.kind)).await
}
pub async fn save(
    State(s): State<AppState>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), Error> {
    run(s, move |db| {
        let kind = body["kind"].as_str().unwrap_or_default();
        validate(kind)?;
        let name = body["name"].as_str().unwrap_or_default().trim();
        let text = body["body"].as_str().unwrap_or_default();
        if name.is_empty() || name.encode_utf16().count() > 80 {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Name must contain 1 to 80 characters",
            ));
        }
        if text.trim().is_empty() || text.encode_utf16().count() > 20_000 {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Text must contain 1 to 20000 characters",
            ));
        }
        let item = db
            .query_row(
                "INSERT INTO saved_prompts(id,kind,name,body) VALUES (?,?,?,?)
            ON CONFLICT(kind,name) DO UPDATE SET body=excluded.body,updated_at=datetime('now')
            RETURNING *",
                params![Uuid::new_v4().to_string(), kind, name, text.trim()],
                record,
            )
            .map_err(internal)?;
        Ok((StatusCode::CREATED, Json(item)))
    })
    .await
}
pub async fn delete(State(s): State<AppState>, Path(id): Path<String>) -> ResultJson {
    run(s, move |db| {
        if db
            .execute("DELETE FROM saved_prompts WHERE id=?", [id])
            .map_err(internal)?
            == 0
        {
            return Err(err(StatusCode::NOT_FOUND, "Saved entry not found"));
        }
        records(db, None)
    })
    .await
}
