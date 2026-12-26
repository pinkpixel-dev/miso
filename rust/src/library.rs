pub mod catalog;
mod decode;
pub mod export;
pub mod history;
pub mod jobs;
pub mod media;
pub mod mix;
pub mod saved;
pub mod storage;
use super::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use uuid::Uuid;

type Error = (StatusCode, Json<Value>);
type ResultJson = Result<Json<Value>, Error>;
fn err(status: StatusCode, msg: &str) -> Error {
    (status, Json(json!({"error":msg})))
}
fn internal(_: impl std::fmt::Display) -> Error {
    err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Library operation failed",
    )
}
fn missing() -> Error {
    err(StatusCode::NOT_FOUND, "Project or asset not found")
}
async fn run<T: Send + 'static>(
    state: AppState,
    f: impl FnOnce(&mut Connection) -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(move || {
        let mut db = Connection::open(state.database.as_path()).map_err(internal)?;
        db.pragma_update(None, "foreign_keys", "ON")
            .map_err(internal)?;
        f(&mut db)
    })
    .await
    .map_err(internal)?
}
const PROJECT:&str="SELECT p.id,p.name,p.created_at,p.updated_at,COUNT(a.id),COALESCE(SUM(a.bytes),0) FROM projects p LEFT JOIN assets a ON a.project_id=p.id";
fn project(r: &Row) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"createdAt":r.get::<_,String>(2)?,"updatedAt":r.get::<_,String>(3)?,"assetCount":r.get::<_,i64>(4)?,"bytes":r.get::<_,i64>(5)?}),
    )
}
fn one(db: &Connection, id: &str) -> Result<Value, Error> {
    db.query_row(
        &format!("{PROJECT} WHERE p.id=? GROUP BY p.id"),
        [id],
        project,
    )
    .optional()
    .map_err(internal)?
    .ok_or_else(missing)
}
fn all(db: &Connection) -> Result<Value, Error> {
    let mut s = db
        .prepare(&format!(
            "{PROJECT} GROUP BY p.id ORDER BY p.created_at DESC,p.rowid DESC"
        ))
        .map_err(internal)?;
    let rows = s
        .query_map([], project)
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    Ok(json!(rows))
}
fn name(body: &Value, key: &str) -> Result<String, Error> {
    let n = body.get(key).and_then(Value::as_str).unwrap_or("").trim();
    if n.is_empty() || n.encode_utf16().count() > 200 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Name must contain 1 to 200 characters",
        ));
    }
    Ok(n.to_owned())
}
const ASSET:&str="SELECT a.id,a.project_id,a.kind,a.label,a.filename,a.format,a.bytes,a.checksum,a.duration_seconds,a.sample_rate,a.channels,a.peaks,a.created_at,EXISTS(SELECT 1 FROM score_artifacts s WHERE s.asset_id=a.id) FROM assets a";
fn asset(r: &Row) -> rusqlite::Result<Value> {
    let mut v = json!({"id":r.get::<_,String>(0)?,"projectId":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"label":r.get::<_,String>(3)?,"filename":r.get::<_,String>(4)?,"format":r.get::<_,String>(5)?,"bytes":r.get::<_,i64>(6)?,"checksum":r.get::<_,String>(7)?,"createdAt":r.get::<_,String>(12)?,"hasScore":r.get::<_,bool>(13)?});
    if let Some(x) = r.get::<_, Option<f64>>(8)? {
        v["durationSeconds"] = json!(x);
    }
    if let Some(x) = r.get::<_, Option<i64>>(9)? {
        v["sampleRate"] = json!(x);
    }
    if let Some(x) = r.get::<_, Option<i64>>(10)? {
        v["channels"] = json!(x);
    }
    if let Some(x) = r.get::<_, Option<String>>(11)? {
        if let Ok(p) = serde_json::from_str::<Value>(&x) {
            v["peaks"] = p;
        }
    }
    Ok(v)
}
fn assets(db: &Connection, id: &str) -> Result<Value, Error> {
    let mut s = db
        .prepare(&format!(
            "{ASSET} WHERE a.project_id=? ORDER BY a.created_at DESC,a.rowid DESC"
        ))
        .map_err(internal)?;
    let rows = s
        .query_map([id], asset)
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    Ok(json!(rows))
}
fn one_asset(db: &Connection, p: &str, a: &str) -> Result<Value, Error> {
    db.query_row(
        &format!("{ASSET} WHERE a.project_id=? AND a.id=?"),
        params![p, a],
        asset,
    )
    .optional()
    .map_err(internal)?
    .ok_or_else(missing)
}
pub async fn list(State(s): State<AppState>) -> ResultJson {
    run(s, |db| all(db)).await.map(Json)
}
pub async fn create(
    State(s): State<AppState>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let n = name(&body, "name")?;
    let v = run(s, move |db| {
        let id = Uuid::new_v4().to_string();
        db.execute("INSERT INTO projects(id,name) VALUES (?,?)", params![id, n])
            .map_err(internal)?;
        one(db, &id)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(v)))
}
pub async fn detail(State(s): State<AppState>, Path(id): Path<String>) -> ResultJson {
    run(s, move |db| {
        Ok(json!({"project":one(db,&id)?,"assets":assets(db,&id)?}))
    })
    .await
    .map(Json)
}
pub async fn rename(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ResultJson {
    let n = name(&body, "name")?;
    run(s, move |db| {
        db.execute(
            "UPDATE projects SET name=?,updated_at=datetime('now') WHERE id=?",
            params![n, id],
        )
        .map_err(internal)?;
        one(db, &id)
    })
    .await
    .map(Json)
}
pub async fn asset_detail(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
) -> ResultJson {
    run(s, move |db| one_asset(db, &p, &a)).await.map(Json)
}
pub async fn asset_rename(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ResultJson {
    let n = name(&body, "label")?;
    run(s, move |db| {
        db.execute(
            "UPDATE assets SET label=? WHERE project_id=? AND id=?",
            params![n, p, a],
        )
        .map_err(internal)?;
        one_asset(db, &p, &a)
    })
    .await
    .map(Json)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_rollup_and_asset_scope() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrations::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO projects(id,name) VALUES ('p','Demo'),('q','Other')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO assets(id,project_id,kind,label,filename,format,bytes,checksum) VALUES ('a','p','source','Track','track.wav','wav',42,'hash')",[]).unwrap();
        assert_eq!(one(&db, "p").unwrap()["bytes"], 42);
        assert_eq!(one(&db, "p").unwrap()["assetCount"], 1);
        assert_eq!(assets(&db, "p").unwrap().as_array().unwrap().len(), 1);
        assert!(one_asset(&db, "q", "a").is_err());
    }
}

pub async fn library_list(State(s): State<AppState>) -> ResultJson {
    run(s,|db|{
        let mut stmt=db.prepare("SELECT a.id,a.project_id,p.name,a.label,a.kind,a.format,a.bytes,a.duration_seconds,a.created_at,a.peaks IS NOT NULL,EXISTS(SELECT 1 FROM score_artifacts s WHERE s.asset_id=a.id),j.task_id,j.title,j.params FROM assets a JOIN projects p ON p.id=a.project_id LEFT JOIN jobs j ON j.id=a.job_id ORDER BY a.created_at DESC,a.rowid DESC").map_err(internal)?;
        let rows=stmt.query_map([],|r|{
            let mut v=json!({"assetId":r.get::<_,String>(0)?,"projectId":r.get::<_,String>(1)?,"projectName":r.get::<_,String>(2)?,"label":r.get::<_,String>(3)?,"kind":r.get::<_,String>(4)?,"format":r.get::<_,String>(5)?,"bytes":r.get::<_,i64>(6)?,"createdAt":r.get::<_,String>(8)?,"hasPeaks":r.get::<_,bool>(9)?,"hasScore":r.get::<_,bool>(10)?});
            if let Some(x)=r.get::<_,Option<f64>>(7)?{v["durationSeconds"]=json!(x);}
            for (i,key) in [(11,"taskId"),(12,"title")]{if let Some(x)=r.get::<_,Option<String>>(i)?{v[key]=json!(x);}}
            if let Some(raw)=r.get::<_,Option<String>>(13)?{if let Ok(p)=serde_json::from_str::<Value>(&raw){for key in ["prompt","lyrics"]{if let Some(x)=p[key].as_str().filter(|x|!x.is_empty()){v[key]=json!(x);}}}}
            Ok(v)
        }).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
        Ok(json!(rows))
    }).await.map(Json)
}
fn valid_peaks(v: &Value) -> bool {
    v.as_array().is_some_and(|channels| {
        !channels.is_empty()
            && channels.len() <= 4
            && channels.iter().all(|c| {
                c.as_array().is_some_and(|samples| {
                    samples.len() == 2048
                        && samples.iter().all(|x| {
                            x.as_f64()
                                .is_some_and(|n| n.is_finite() && (-1.0..=1.0).contains(&n))
                        })
                })
            })
    })
}
pub async fn put_peaks(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ResultJson {
    let peaks = &body["peaks"];
    if !valid_peaks(peaks) {
        return Err(err(StatusCode::BAD_REQUEST, "Those peaks are not usable"));
    }
    let raw = peaks.to_string();
    run(s, move |db| {
        one_asset(db, &p, &a)?;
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
fn safe_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok() && id.len() == 36
}
#[cfg(test)]
mod audio_tests {
    use super::*;
    #[test]
    fn waveform_validation() {
        assert!(valid_peaks(&json!([vec![0.5; 2048]])));
        assert!(!valid_peaks(&json!([vec![2.0; 2048]])));
        assert!(!valid_peaks(&json!([])));
    }
    #[test]
    fn path_validation() {
        assert!(!safe_id("../outside"));
        assert!(safe_id(&Uuid::new_v4().to_string()));
    }
}
