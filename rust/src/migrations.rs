use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

const MIGRATIONS: &[(&str, &str)] = &[
    (
        "001_initial.sql",
        include_str!("../../src/server/db/migrations/001_initial.sql"),
    ),
    (
        "002_installs.sql",
        include_str!("../../src/server/db/migrations/002_installs.sql"),
    ),
    (
        "003_library.sql",
        include_str!("../../src/server/db/migrations/003_library.sql"),
    ),
    (
        "004_jobs.sql",
        include_str!("../../src/server/db/migrations/004_jobs.sql"),
    ),
    (
        "005_studio.sql",
        include_str!("../../src/server/db/migrations/005_studio.sql"),
    ),
    (
        "006_assistant.sql",
        include_str!("../../src/server/db/migrations/006_assistant.sql"),
    ),
    (
        "007_dismiss.sql",
        include_str!("../../src/server/db/migrations/007_dismiss.sql"),
    ),
    (
        "008_mix.sql",
        include_str!("../../src/server/db/migrations/008_mix.sql"),
    ),
    (
        "009_midi.sql",
        include_str!("../../src/server/db/migrations/009_midi.sql"),
    ),
    (
        "010_scores.sql",
        include_str!("../../src/server/db/migrations/010_scores.sql"),
    ),
];

pub fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT (datetime('now'))) STRICT;")?;
    for (name, sql) in MIGRATIONS {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let applied = tx
            .query_row(
                "SELECT 1 FROM schema_migrations WHERE name = ?",
                [name],
                |row| row.get::<_, i32>(0),
            )
            .optional()?;
        if applied.is_none() {
            tx.execute_batch(sql)?;
            tx.execute("INSERT INTO schema_migrations(name) VALUES (?)", [name])?;
        }
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fresh_database_and_repeat_migration() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO projects(id,name) VALUES ('test','Preserve me')",
            [],
        )
        .unwrap();
        migrate(&mut db).unwrap();
        let count: usize = db
            .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MIGRATIONS.len());
        let name: String = db
            .query_row("SELECT name FROM projects WHERE id='test'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(name, "Preserve me");
    }
}
