use super::*;
use rusqlite::TransactionBehavior;
use std::{
    fs, io,
    path::{Path as FsPath, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) fn io_error(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::StorageFull => err(StatusCode::INSUFFICIENT_STORAGE, "The disk is full"),
        io::ErrorKind::NotFound => missing(),
        _ => internal(e),
    }
}

pub(super) fn root(s: &AppState) -> PathBuf {
    s.database.with_file_name("projects")
}

// Only descend through real directories. Even a link to another project inside
// the library would bypass the ownership check in SQLite.
fn check(path: &FsPath, directory: bool) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(m) if (directory && m.is_dir()) || (!directory && m.is_file()) => Ok(true),
        Ok(_) => Err(missing()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(e)),
    }
}

pub(super) fn directory(root: &FsPath, p: &str, create: bool) -> Result<PathBuf, Error> {
    if !safe_id(p) {
        return Err(missing());
    }
    let dir = root.join(p);
    for path in [root, &dir] {
        if !check(path, true)? && create {
            if let Err(e) = fs::create_dir(path) {
                if e.kind() != io::ErrorKind::AlreadyExists || !check(path, true)? {
                    return Err(io_error(e));
                }
            }
        }
    }
    Ok(dir)
}

pub(super) fn file(root: &FsPath, p: &str, a: &str, ext: &str) -> Result<PathBuf, Error> {
    if !safe_id(a) || !matches!(ext, "wav" | "flac" | "mp3" | "m4a" | "mid") {
        return Err(missing());
    }
    let path = directory(root, p, false)?.join(format!("{a}.{ext}"));
    check(&path, false)?;
    Ok(path)
}

pub(super) fn stage(root: &FsPath, p: &str) -> Result<NamedTempFile, Error> {
    let dir = directory(root, p, true)?;
    tempfile::Builder::new()
        .prefix(&format!(".tmp-{}", Uuid::new_v4()))
        .rand_bytes(0)
        .tempfile_in(dir)
        .map_err(io_error)
}

// Persist the deletion intent in the same transaction as the cascading SQL
// delete. A rollback leaves every file intact. A crash after commit is retried
// on startup. Paths are always reconstructed from validated identifiers.
pub(super) fn schedule(
    tx: &Connection,
    root: &FsPath,
    p: &str,
    id: &str,
    ext: &str,
) -> Result<(), Error> {
    target(root, p, id, ext)?;
    tx.execute(
        "INSERT INTO rust_pending_removals(project_id,file_id,extension) VALUES (?,?,?)",
        params![p, id, ext],
    )
    .map_err(internal)?;
    Ok(())
}
fn target(root: &FsPath, p: &str, id: &str, ext: &str) -> Result<PathBuf, Error> {
    if id.is_empty() && ext.is_empty() {
        directory(root, p, false)
    } else {
        file(root, p, id, ext)
    }
}
pub(super) fn drain(db: &Connection, root: &FsPath) -> Result<(), Error> {
    let mut query = db
        .prepare("SELECT project_id,file_id,extension FROM rust_pending_removals")
        .map_err(internal)?;
    let rows = query
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    for (p, id, ext) in rows {
        let Ok(path) = target(root, &p, &id, &ext) else {
            continue;
        };
        let result = if id.is_empty() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        if let Err(e) = result {
            if e.kind() != io::ErrorKind::NotFound {
                tracing::warn!(%e,"Deferred library file cleanup");
                continue;
            }
        }
        db.execute(
            "DELETE FROM rust_pending_removals WHERE project_id=? AND file_id=? AND extension=?",
            params![p, id, ext],
        )
        .map_err(internal)?;
    }
    Ok(())
}

pub(crate) fn recover(db: &Connection, root: &FsPath) -> Result<(), Error> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS rust_pending_removals(
        project_id TEXT NOT NULL,file_id TEXT NOT NULL,extension TEXT NOT NULL,
        PRIMARY KEY(project_id,file_id,extension)) STRICT;",
    )
    .map_err(internal)?;
    drain(db, root)?;
    if !check(root, true)? {
        return Ok(());
    }
    for entry in fs::read_dir(root).map_err(io_error)? {
        let dir = entry.map_err(io_error)?;
        if !dir.file_type().map_err(io_error)?.is_dir()
            || !safe_id(&dir.file_name().to_string_lossy())
        {
            continue;
        }
        for entry in fs::read_dir(dir.path()).map_err(io_error)? {
            let f = entry.map_err(io_error)?;
            if f.file_name()
                .to_string_lossy()
                .strip_prefix(".tmp-")
                .is_some_and(safe_id)
                && f.file_type().map_err(io_error)?.is_file()
            {
                fs::remove_file(f.path()).map_err(io_error)?;
            }
        }
    }
    Ok(())
}

pub async fn delete_asset(
    State(s): State<AppState>,
    Path((p, a)): Path<(String, String)>,
) -> ResultJson {
    let root = root(&s);
    run(s, move |db| {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(internal)?;
        let item = one_asset(&tx, &p, &a)?;
        schedule(
            &tx,
            &root,
            &p,
            &a,
            item["format"].as_str().ok_or_else(missing)?,
        )?;
        {
            let mut stmt = tx
                .prepare("SELECT id FROM midi_artifacts WHERE project_id=? AND source_asset_id=?")
                .map_err(internal)?;
            let ids = stmt
                .query_map(params![p, a], |r| r.get::<_, String>(0))
                .map_err(internal)?;
            for id in ids {
                schedule(&tx, &root, &p, &id.map_err(internal)?, "mid")?;
            }
        }
        tx.execute(
            "DELETE FROM assets WHERE project_id=? AND id=?",
            params![p, a],
        )
        .map_err(internal)?;
        let remaining = assets(&tx, &p)?;
        tx.commit().map_err(internal)?;
        drain(db, &root)?;
        Ok(Json(remaining))
    })
    .await
}
pub async fn delete_project(State(s): State<AppState>, Path(p): Path<String>) -> ResultJson {
    let root = root(&s);
    run(s, move |db| {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(internal)?;
        one(&tx, &p)?;
        schedule(&tx, &root, &p, "", "")?;
        tx.execute("DELETE FROM projects WHERE id=?", [p])
            .map_err(internal)?;
        let remaining = all(&tx)?;
        tx.commit().map_err(internal)?;
        drain(db, &root)?;
        Ok(Json(remaining))
    })
    .await
}
