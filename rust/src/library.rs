use super::AppState;
use axum::{extract::{Path,State},http::StatusCode,Json};
use rusqlite::{Connection,Row,OptionalExtension,params};
use serde_json::{Value,json};
use uuid::Uuid;

type Error=(StatusCode,Json<Value>);
type ResultJson=Result<Json<Value>,Error>;
fn err(status:StatusCode,msg:&str)->Error{(status,Json(json!({"error":msg})))}
fn internal(_:impl std::fmt::Display)->Error{err(StatusCode::INTERNAL_SERVER_ERROR,"Library operation failed")}
fn missing()->Error{err(StatusCode::NOT_FOUND,"Project or asset not found")}
async fn run<T:Send+'static>(state:AppState,f:impl FnOnce(&mut Connection)->Result<T,Error>+Send+'static)->Result<T,Error>{
    tokio::task::spawn_blocking(move||{
        let mut db=Connection::open(state.database.as_path()).map_err(internal)?;
        db.pragma_update(None,"foreign_keys","ON").map_err(internal)?;
        f(&mut db)
    }).await.map_err(internal)?
}
const PROJECT:&str="SELECT p.id,p.name,p.created_at,p.updated_at,COUNT(a.id),COALESCE(SUM(a.bytes),0) FROM projects p LEFT JOIN assets a ON a.project_id=p.id";
fn project(r:&Row)->rusqlite::Result<Value>{Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"createdAt":r.get::<_,String>(2)?,"updatedAt":r.get::<_,String>(3)?,"assetCount":r.get::<_,i64>(4)?,"bytes":r.get::<_,i64>(5)?}))}
fn one(db:&Connection,id:&str)->Result<Value,Error>{db.query_row(&format!("{PROJECT} WHERE p.id=? GROUP BY p.id"),[id],project).optional().map_err(internal)?.ok_or_else(missing)}
fn all(db:&Connection)->Result<Value,Error>{
    let mut s=db.prepare(&format!("{PROJECT} GROUP BY p.id ORDER BY p.created_at DESC,p.rowid DESC")).map_err(internal)?;
    let rows=s.query_map([],project).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(json!(rows))
}
fn name(body:&Value,key:&str)->Result<String,Error>{
    let n=body.get(key).and_then(Value::as_str).unwrap_or("").trim();
    if n.is_empty()||n.encode_utf16().count()>200{return Err(err(StatusCode::BAD_REQUEST,"Name must contain 1 to 200 characters"))}
    Ok(n.to_owned())
}
const ASSET:&str="SELECT a.id,a.project_id,a.kind,a.label,a.filename,a.format,a.bytes,a.checksum,a.duration_seconds,a.sample_rate,a.channels,a.peaks,a.created_at,EXISTS(SELECT 1 FROM score_artifacts s WHERE s.asset_id=a.id) FROM assets a";
fn asset(r:&Row)->rusqlite::Result<Value>{
    let mut v=json!({"id":r.get::<_,String>(0)?,"projectId":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"label":r.get::<_,String>(3)?,"filename":r.get::<_,String>(4)?,"format":r.get::<_,String>(5)?,"bytes":r.get::<_,i64>(6)?,"checksum":r.get::<_,String>(7)?,"createdAt":r.get::<_,String>(12)?,"hasScore":r.get::<_,bool>(13)?});
    if let Some(x)=r.get::<_,Option<f64>>(8)?{v["durationSeconds"]=json!(x);}
    if let Some(x)=r.get::<_,Option<i64>>(9)?{v["sampleRate"]=json!(x);}
    if let Some(x)=r.get::<_,Option<i64>>(10)?{v["channels"]=json!(x);}
    if let Some(x)=r.get::<_,Option<String>>(11)?{if let Ok(p)=serde_json::from_str::<Value>(&x){v["peaks"]=p;}}
    Ok(v)
}
fn assets(db:&Connection,id:&str)->Result<Value,Error>{
    let mut s=db.prepare(&format!("{ASSET} WHERE a.project_id=? ORDER BY a.created_at DESC,a.rowid DESC")).map_err(internal)?;
    let rows=s.query_map([id],asset).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(json!(rows))
}
fn one_asset(db:&Connection,p:&str,a:&str)->Result<Value,Error>{
    db.query_row(&format!("{ASSET} WHERE a.project_id=? AND a.id=?"),params![p,a],asset).optional().map_err(internal)?.ok_or_else(missing)
}
pub async fn list(State(s):State<AppState>)->ResultJson{run(s,|db|all(db)).await.map(Json)}
pub async fn create(State(s):State<AppState>,Json(body):Json<Value>)->Result<(StatusCode,Json<Value>),Error>{
    let n=name(&body,"name")?;
    let v=run(s,move|db|{let id=Uuid::new_v4().to_string();db.execute("INSERT INTO projects(id,name) VALUES (?,?)",params![id,n]).map_err(internal)?;one(db,&id)}).await?;
    Ok((StatusCode::CREATED,Json(v)))
}
pub async fn detail(State(s):State<AppState>,Path(id):Path<String>)->ResultJson{
    run(s,move|db|Ok(json!({"project":one(db,&id)?,"assets":assets(db,&id)?}))).await.map(Json)
}
pub async fn rename(State(s):State<AppState>,Path(id):Path<String>,Json(body):Json<Value>)->ResultJson{
    let n=name(&body,"name")?;
    run(s,move|db|{db.execute("UPDATE projects SET name=?,updated_at=datetime('now') WHERE id=?",params![n,id]).map_err(internal)?;one(db,&id)}).await.map(Json)
}
pub async fn asset_detail(State(s):State<AppState>,Path((p,a)):Path<(String,String)>)->ResultJson{
    run(s,move|db|one_asset(db,&p,&a)).await.map(Json)
}
pub async fn asset_rename(State(s):State<AppState>,Path((p,a)):Path<(String,String)>,Json(body):Json<Value>)->ResultJson{
    let n=name(&body,"label")?;
    run(s,move|db|{db.execute("UPDATE assets SET label=? WHERE project_id=? AND id=?",params![n,p,a]).map_err(internal)?;one_asset(db,&p,&a)}).await.map(Json)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn project_rollup_and_asset_scope(){
        let mut db=Connection::open_in_memory().unwrap();
        crate::migrations::migrate(&mut db).unwrap();
        db.execute("INSERT INTO projects(id,name) VALUES ('p','Demo'),('q','Other')",[]).unwrap();
        db.execute("INSERT INTO assets(id,project_id,kind,label,filename,format,bytes,checksum) VALUES ('a','p','source','Track','track.wav','wav',42,'hash')",[]).unwrap();
        assert_eq!(one(&db,"p").unwrap()["bytes"],42);
        assert_eq!(one(&db,"p").unwrap()["assetCount"],1);
        assert_eq!(assets(&db,"p").unwrap().as_array().unwrap().len(),1);
        assert!(one_asset(&db,"q","a").is_err());
    }
}
