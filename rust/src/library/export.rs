use super::*;
use axum::{
    body::Body,
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use std::{collections::HashSet, fs::File, io};
use tokio_util::io::{ReaderStream, SyncIoBridge};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

fn unique(taken: &mut HashSet<String>, name: &str) -> String {
    let name = media::basename(name);
    let dot = name.rfind('.').filter(|i| *i > 0).unwrap_or(name.len());
    let (base, ext) = name.split_at(dot);
    let mut candidate = name.to_string();
    let mut n = 2;
    while !taken.insert(candidate.to_lowercase()) {
        candidate = format!("{base} {n}{ext}");
        n += 1;
    }
    candidate
}

fn write_archive(
    writer: tokio::io::DuplexStream,
    files: Vec<(String, File)>,
) -> zip::result::ZipResult<()> {
    let mut zip = ZipWriter::new_stream(SyncIoBridge::new(writer));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, mut input) in files {
        zip.start_file(name, options)?;
        io::copy(&mut input, &mut zip)?;
    }
    zip.finish()?;
    Ok(())
}

pub async fn archive(
    State(s): State<AppState>,
    Path((p, job)): Path<(String, String)>,
) -> Result<Response, Error> {
    let root = storage::root(&s);
    let (title,files)=run(s,move|db|{
        let title:String=db.query_row("SELECT coalesce(title,'stems') FROM jobs WHERE project_id=? AND id=?",params![p,job],|r|r.get(0)).optional().map_err(internal)?.ok_or_else(missing)?;
        let mut query=db.prepare("SELECT id,format,filename FROM assets WHERE project_id=? AND job_id=? ORDER BY created_at,rowid").map_err(internal)?;
        let rows=query.query_map(params![p,job],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).map_err(internal)?;
        let mut taken=HashSet::new();
        let mut files=Vec::new();
        for row in rows{
            let (id,ext,name)=row.map_err(internal)?;
            let path=storage::file(&root,&p,&id,&ext)?;
            match File::open(path){
                Ok(file)=>files.push((unique(&mut taken,&name),file)),
                Err(e) if e.kind()==io::ErrorKind::NotFound=>continue,
                Err(e)=>return Err(storage::io_error(e))
            }
        }
        if files.is_empty(){return Err(err(StatusCode::NOT_FOUND,"This job has nothing to export"))}
        Ok((title,files))
    }).await?;
    let name = if title.trim().is_empty() {
        "stems"
    } else {
        title.trim()
    };
    let filename = format!("{}.zip", name.chars().take(200).collect::<String>());
    let (writer, reader) = tokio::io::duplex(64 * 1024);
    tokio::task::spawn_blocking(move || {
        if let Err(e) = write_archive(writer, files) {
            tracing::warn!(%e,"ZIP stream ended early");
        }
    });
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            ),
            (header::CONTENT_DISPOSITION, media::disposition(&filename)?),
        ],
        Body::from_stream(ReaderStream::new(reader)),
    )
        .into_response())
}
