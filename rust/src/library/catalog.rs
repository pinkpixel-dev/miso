use super::*;
use std::collections::HashMap;

pub async fn tasks() -> ResultJson {
    let mut tasks: Vec<Value> =
        serde_json::from_str(include_str!("../../registry/tasks.json")).map_err(internal)?;
    for task in &mut tasks {
        let id = match task["id"].as_str() {
            Some(jobs::ace::COVER | jobs::ace::REPAINT) => {
                task["modelFields"] = json!({(jobs::ace::ID):jobs::registry::remix_fields(task)});
                jobs::ace::ID
            }
            Some("stems.separate") => jobs::roformer::ID,
            Some("analyze.midi") => jobs::LOCAL_MIDI,
            _ => continue,
        };
        task["packageIds"]
            .as_array_mut()
            .ok_or_else(missing)?
            .push(json!(id));
    }
    tasks.push(serde_json::from_str(jobs::musicgen::SPEC).map_err(internal)?);
    tasks.push(serde_json::from_str(jobs::ace::SPEC).map_err(internal)?);
    tasks.push(jobs::registry::repair_spec());
    Ok(Json(Value::Array(tasks)))
}

enum Status {
    Ready(HashMap<String, Value>),
    Scanning,
    Unavailable(&'static str, &'static str),
}
fn parse_report(report: &Value) -> Status {
    if report["state"] == "running" {
        return Status::Scanning;
    }
    let Some(rows) = report["data"].as_array() else {
        return Status::Unavailable("error", "Invalid package size report");
    };
    Status::Ready(
        rows.iter()
            .filter_map(|r| Some((r["id"].as_str()?.to_string(), r.clone())))
            .collect(),
    )
}

async fn status(s: &AppState) -> Result<(String, Status), Error> {
    let settings = crate::settings::get_settings(State(s.clone())).await?;
    let url = settings.0["backendUrl"]
        .as_str()
        .ok_or_else(missing)?
        .to_owned();
    let live = match s
        .client
        .get(format!("{url}/v1/ui/models/package-sizes"))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(report) => parse_report(&report),
            Err(_) => Status::Unavailable("error", "Invalid package size report"),
        },
        Ok(r) if r.status() == StatusCode::FORBIDDEN => {
            Status::Unavailable("management_disabled", "UI model installation is disabled")
        }
        Ok(_) => Status::Unavailable("error", "The backend could not report package sizes"),
        Err(_) => Status::Unavailable("unreachable", "The model backend is offline"),
    };
    Ok((url, live))
}
pub async fn catalog(State(s): State<AppState>) -> ResultJson {
    let (url, live) = status(&s).await?;
    let ace = jobs::ace::family(&s).await;
    let lyric_check = jobs::review::family(&s).await;
    let generator = jobs::musicgen::family(&s).await;
    let local = jobs::roformer::install::family(&s).await;
    run(s,move|db|{
        let mut result:Value=serde_json::from_str(include_str!("../../registry/catalog.json")).map_err(internal)?;
        result["backendUrl"]=json!(url);
        result["localDevice"]=json!(std::env::var("MISO_DEVICE").unwrap_or_else(|_|"cpu".to_string()));
        result["acePrecision"]=json!(std::env::var("MISO_ACE_PRECISION").unwrap_or_else(|_|"f32".to_string()));
        result["cudaCompiled"]=json!(cfg!(feature="cuda"));
        result["live"]=match &live{
            Status::Ready(_)=>json!("ready"),
            Status::Scanning=>json!("scanning"),
            Status::Unavailable(reason,message)=>{
                result["unavailableReason"]=json!(reason);
                result["unavailableMessage"]=json!(message);
                json!("unavailable")
            }
        };
        let mut stmt=db.prepare("SELECT package_id,state,phase,downloaded_bytes,total_bytes,error,started_at,updated_at FROM installs WHERE backend_url=?").map_err(internal)?;
        let mut installs=stmt.query_map([url],|r|{
            let mut v=json!({"state":r.get::<_,String>(1)?,"startedAt":r.get::<_,String>(6)?,"updatedAt":r.get::<_,String>(7)?});
            for (i,k) in [(2,"phase"),(5,"error")]{if let Some(x)=r.get::<_,Option<String>>(i)?{v[k]=json!(x)}}
            for (i,k) in [(3,"downloadedBytes"),(4,"totalBytes")]{if let Some(x)=r.get::<_,Option<u64>>(i)?{v[k]=json!(x)}}
            Ok((r.get::<_,String>(0)?,v))
        }).map_err(internal)?.collect::<rusqlite::Result<HashMap<_,_>>>().map_err(internal)?;
        for family in result["families"].as_array_mut().ok_or_else(missing)?{
            for pkg in family["packages"].as_array_mut().ok_or_else(missing)?{
                let id=pkg["id"].as_str().ok_or_else(missing)?.to_owned();
                if let Status::Ready(data)=&live{
                    if let Some(info)=data.get(&id){
                        pkg["installed"]=json!(info["installed"]==true);
                        if let Some(size)=info["size_bytes"].as_u64(){pkg["bytes"]=json!(size)}
                    }
                }
                if let Some(install)=installs.remove(&id){pkg["install"]=install}
            }
        }
        result["families"].as_array_mut().ok_or_else(missing)?.insert(0,local);
        result["families"].as_array_mut().ok_or_else(missing)?.insert(1,generator);
        result["families"].as_array_mut().ok_or_else(missing)?.insert(2,ace);
        result["families"].as_array_mut().ok_or_else(missing)?.insert(3,lyric_check);
        Ok(Json(result))
    }).await
}
pub async fn usage(State(s): State<AppState>) -> ResultJson {
    let (_, live) = status(&s).await?;
    let models = match live {
        Status::Ready(data) => {
            let mut bytes = 0u64;
            let mut count = 0;
            for info in data.values().filter(|v| v["installed"] == true) {
                bytes = bytes.saturating_add(info["size_bytes"].as_u64().unwrap_or(0));
                count += 1;
            }
            json!({"kind":"ready","bytes":bytes,"count":count})
        }
        Status::Scanning => json!({"kind":"scanning"}),
        Status::Unavailable(..) => json!({"kind":"unavailable"}),
    };
    let local_bytes = jobs::roformer::install::PACKAGE
        .disk_bytes(&s)
        .saturating_add(jobs::musicgen::PACKAGE.disk_bytes(&s))
        .saturating_add(jobs::ace::PACKAGE.disk_bytes(&s))
        .saturating_add(jobs::review::PACKAGE.disk_bytes(&s));
    let projects = list(State(s)).await?.0;
    let total: u64 = projects
        .as_array()
        .ok_or_else(missing)?
        .iter()
        .filter_map(|p| p["bytes"].as_u64())
        .sum();
    Ok(Json(
        json!({"totalBytes":total,"projects":projects,"models":models,"localModelBytes":local_bytes}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_reports() {
        let complete =
            include_str!("../../../src/server/audiocpp/fixtures/package-sizes-complete.json");
        let scanning =
            include_str!("../../../src/server/audiocpp/fixtures/package-sizes-scanning.json");
        assert!(matches!(
            parse_report(&serde_json::from_str(scanning).unwrap()),
            Status::Scanning
        ));
        let Status::Ready(data) = parse_report(&serde_json::from_str(complete).unwrap()) else {
            panic!("Missing package data")
        };
        assert_eq!(data["ace_step_turbo_q8_0"]["installed"], true);
    }
}
