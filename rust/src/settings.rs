use super::AppState;
use axum::{extract::State, http::StatusCode, Json};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn error(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error":message})))
}
fn internal(_: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not access settings",
    )
}
pub(crate) fn read(db: &Connection, default_url: &str) -> rusqlite::Result<Value> {
    let mut stmt = db.prepare("SELECT key,value FROM settings")?;
    let values = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let get = |key: &str, fallback: &str| {
        values
            .get(key)
            .filter(|v| !v.is_empty())
            .map(String::as_str)
            .unwrap_or(fallback)
            .to_owned()
    };
    Ok(json!({
        "backendUrl":get("backendUrl",default_url).trim().trim_end_matches('/'),
        "lyricsEngine":if get("lyricsEngine","external") == "local" {"local"} else {"external"},
        "lyricsExternalUrl":get("lyricsExternalUrl","https://api.openai.com/v1").trim().trim_end_matches('/'),
        "lyricsExternalModel":get("lyricsExternalModel",""),
        "lyricsExternalKeySet":!get("lyricsExternalKey","").is_empty(),
        "lyricsLocalUrl":get("lyricsLocalUrl","http://127.0.0.1:8081/v1").trim().trim_end_matches('/'),
        "lyricsLocalModel":get("lyricsLocalModel","local-model")
    }))
}
pub async fn get_settings(State(state): State<AppState>) -> ApiResult {
    tokio::task::spawn_blocking(move || {
        let db = Connection::open(state.database.as_path()).map_err(internal)?;
        read(&db, &state.backend_url).map(Json).map_err(internal)
    })
    .await
    .map_err(internal)?
}
pub async fn put_settings(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult {
    let mut patch = Vec::new();
    for key in [
        "backendUrl",
        "lyricsEngine",
        "lyricsExternalUrl",
        "lyricsExternalModel",
        "lyricsExternalKey",
        "lyricsLocalUrl",
        "lyricsLocalModel",
    ] {
        if let Some(value) = body.get(key) {
            let value = value.as_str().ok_or_else(|| {
                error(StatusCode::BAD_REQUEST, &format!("{key} must be a string"))
            })?;
            let mut value = value.trim().to_owned();
            if key.ends_with("Url") {
                value = value.trim_end_matches('/').to_owned();
                let url = reqwest::Url::parse(&value)
                    .map_err(|_| error(StatusCode::BAD_REQUEST, "Invalid URL"))?;
                if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                    return Err(error(StatusCode::BAD_REQUEST, "URL must be HTTP or HTTPS"));
                }
            }
            if key == "lyricsEngine" && !matches!(value.as_str(), "external" | "local") {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "lyricsEngine must be external or local",
                ));
            }
            patch.push((key, value));
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut db = Connection::open(state.database.as_path()).map_err(internal)?;
        let tx = db.transaction().map_err(internal)?;
        for (key,value) in patch {
            tx.execute("INSERT INTO settings(key,value,updated_at) VALUES (?,?,datetime('now')) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",params![key,value]).map_err(internal)?;
        }
        tx.commit().map_err(internal)?;
        read(&db,&state.backend_url).map(Json).map_err(internal)
    }).await.map_err(internal)?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secret_is_not_returned() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrations::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO settings(key,value) VALUES ('lyricsExternalKey','secret')",
            [],
        )
        .unwrap();
        let result = read(&db, "http://localhost:8080").unwrap();
        assert_eq!(result["lyricsExternalKeySet"], true);
        assert!(!result.to_string().contains("secret"));
    }
}
