mod library;
mod migrations;
mod settings;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
struct AppState {
    database: Arc<PathBuf>,
    backend_url: String,
    client: reqwest::Client,
    queue: Arc<library::jobs::Queue>,
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    version: &'static str,
}

#[derive(Deserialize)]
struct BackendQuery {
    url: Option<String>,
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<Health>) {
    let path = state.database.clone();
    let healthy = tokio::task::spawn_blocking(move || {
        Connection::open_with_flags(path.as_path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|db| db.query_row("SELECT 1", [], |row| row.get::<_, i32>(0)))
            .is_ok()
    })
    .await
    .unwrap_or(false);
    (
        if healthy {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(Health {
            ok: healthy,
            version: "0.1.0",
        }),
    )
}

async fn backend_status(
    State(state): State<AppState>,
    Query(query): Query<BackendQuery>,
) -> Json<Value> {
    let base = match query.url.filter(|v| !v.trim().is_empty()) {
        Some(url) => url,
        None => settings::get_settings(State(state.clone()))
            .await
            .ok()
            .and_then(|v| v.0["backendUrl"].as_str().map(str::to_owned))
            .unwrap_or_else(|| state.backend_url.clone()),
    };
    let base = base.trim_end_matches('/');
    let start = Instant::now();
    let response = state.client.get(format!("{base}/health")).send().await;
    match response {
        Ok(response) => {
            let latency = start.elapsed().as_millis() as u64;
            if !response.status().is_success() {
                return Json(json!({"reachable":false,"url":base,"latencyMs":latency,
                    "error":format!("Server answered with HTTP {}",response.status().as_u16())}));
            }
            match response.json::<Value>().await {
                Ok(body) if body.get("status").and_then(Value::as_str) == Some("ok") => {
                    Json(json!({
                        "reachable":true,"url":base,"latencyMs":latency,
                        "backend":body.get("backend"),"models":body.get("models"),
                        "managementEnabled":body.get("ui_management") == Some(&Value::Bool(true))
                    }))
                }
                _ => Json(json!({"reachable":false,"url":base,"latencyMs":latency,
                    "error":"Reached a server, but it did not return a healthy audio.cpp response."})),
            }
        }
        Err(error) => Json(json!({"reachable":false,"url":base,"error":error.to_string()})),
    }
}

fn initialize_database(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut db = Connection::open(path)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    migrations::migrate(&mut db)?;
    library::jobs::initialize(&db)?;
    library::storage::recover(&db, &path.with_file_name("projects"))
        .map_err(|e| format!("Storage recovery failed: {}", e.1 .0))?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let data_dir = PathBuf::from(env::var("MISO_DATA_DIR").unwrap_or_else(|_| "./data".into()));
    let database = data_dir.join("miso.sqlite");
    initialize_database(&database)?;
    let state = AppState {
        database: Arc::new(database),
        backend_url: env::var("MISO_BACKEND_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        queue: Default::default(),
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(4))
            .build()?,
    };
    let assets =
        PathBuf::from(env::var("MISO_CLIENT_DIR").unwrap_or_else(|_| "./dist/client".into()));

    let host = env::var("MISO_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = env::var("MISO_PORT")
        .unwrap_or_else(|_| "5171".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}")).await?;
    library::jobs::start(state.clone())
        .await
        .map_err(|e| format!("Queue startup failed: {}", e.1 .0))?;
    let app = router(state, assets);
    tracing::info!("Rust Miso listening at http://{host}:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn router(state: AppState, assets: PathBuf) -> Router {
    use axum::routing::post;
    use library::{catalog, export, history, jobs, media, mix, saved, storage};
    Router::new()
        .route("/api/health", get(health))
        .route("/api/projects", get(library::list).post(library::create))
        .route("/api/library", get(library::library_list))
        .route("/api/saved", get(saved::list).post(saved::save))
        .route("/api/saved/{id}", axum::routing::delete(saved::delete))
        .route("/api/tasks", get(catalog::tasks))
        .route("/api/catalog", get(catalog::catalog))
        .route("/api/storage", get(catalog::usage))
        .route(
            "/api/projects/{id}/jobs",
            get(history::list).post(jobs::submit),
        )
        .route(
            "/api/projects/{id}/jobs/{job_id}",
            axum::routing::delete(jobs::cancel),
        )
        .route("/api/backend/unload", post(jobs::backend::unload))
        .route(
            "/api/catalog/packages/{id}/install",
            post(jobs::installs::install),
        )
        .route(
            "/api/catalog/packages/{id}/install/stop",
            post(jobs::installs::stop),
        )
        .route(
            "/api/catalog/packages/{id}",
            axum::routing::delete(jobs::installs::remove),
        )
        .route("/api/catalog/partials/clean", post(jobs::installs::clean))
        .route("/api/projects/{id}/jobs/dismiss", post(history::dismiss))
        .route("/api/projects/{id}/jobs/{job_id}/mix", post(mix::mix))
        .route(
            "/api/projects/{id}/jobs/{job_id}/outputs.zip",
            get(export::archive),
        )
        .route("/api/projects/{id}/midi", get(history::midi))
        .route(
            "/api/projects/{id}/midi/{midi_id}/download",
            get(history::download),
        )
        .route(
            "/api/projects/{id}/midi/{midi_id}",
            axum::routing::delete(history::delete),
        )
        .route("/api/projects/{id}/scores", get(history::scores))
        .route(
            "/api/projects/{id}/assets/{asset_id}/audio",
            get(media::serve),
        )
        .route("/api/projects/{id}/assets", post(media::upload))
        .route(
            "/api/projects/{id}/assets/{asset_id}/download",
            get(media::serve),
        )
        .route(
            "/api/projects/{id}/assets/{asset_id}/score",
            get(media::score),
        )
        .route(
            "/api/projects/{id}/assets/{asset_id}/peaks/read",
            post(media::read_peaks),
        )
        .route(
            "/api/projects/{id}/assets/{asset_id}/peaks",
            axum::routing::put(library::put_peaks),
        )
        .route(
            "/api/projects/{id}",
            get(library::detail)
                .patch(library::rename)
                .delete(storage::delete_project),
        )
        .route(
            "/api/projects/{id}/assets/{asset_id}",
            get(library::asset_detail)
                .patch(library::asset_rename)
                .delete(storage::delete_asset),
        )
        .route(
            "/api/settings",
            get(settings::get_settings).put(settings::put_settings),
        )
        .route("/api/backend/status", get(backend_status))
        .route(
            "/api/{*path}",
            axum::routing::any(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error":"Unknown API endpoint"})),
                )
            }),
        )
        .fallback_service(
            ServeDir::new(&assets).fallback(ServeFile::new(assets.join("index.html"))),
        )
        .with_state(state)
}

#[cfg(test)]
mod http_tests;
