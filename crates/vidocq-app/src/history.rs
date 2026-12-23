use rusqlite::{
    Connection, DatabaseName, OpenFlags, OptionalExtension, Result, TransactionBehavior, params,
};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub id: i64,
    pub created: String,
    pub usernames: String,
    pub results: String,
    pub checks: String,
}

/// List entry without the potentially large result columns.
pub struct Summary {
    pub id: i64,
    pub created: String,
    pub usernames: String,
}

const SCHEMA_VERSION: i64 = 1;

fn has_checks(database: &Connection) -> Result<bool> {
    database.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('searches') WHERE name = 'checks'",
        [],
        |row| row.get(0),
    )
}

pub fn open(path: &Path) -> Result<Connection> {
    let mut database = Connection::open(path)?;
    let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        0 => {
            transaction.execute_batch(
                "CREATE TABLE IF NOT EXISTS searches (
                    id INTEGER PRIMARY KEY,
                    created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    usernames TEXT NOT NULL,
                    results TEXT NOT NULL
                )",
            )?;
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        SCHEMA_VERSION => {}
        _ => return Err(rusqlite::Error::InvalidQuery),
    }
    // The version stays at 1 because earlier releases ignore this column. Raising it would
    // lock people out of their history after rolling the app back.
    if !has_checks(&transaction)? {
        transaction
            .execute_batch("ALTER TABLE searches ADD COLUMN checks TEXT NOT NULL DEFAULT '[]'")?;
    }
    transaction.commit()?;
    Ok(database)
}

pub fn save(database: &Connection, usernames: &str, results: &str, checks: &str) -> Result<i64> {
    database.execute(
        "INSERT INTO searches(usernames, results, checks) VALUES (?1, ?2, ?3)",
        params![usernames, results, checks],
    )?;
    Ok(database.last_insert_rowid())
}

/// Returns false when the saved search no longer exists.
pub fn update(database: &Connection, id: i64, results: &str, checks: &str) -> Result<bool> {
    let changed = database.execute(
        "UPDATE searches SET results = ?2, checks = ?3 WHERE id = ?1",
        params![id, results, checks],
    )?;
    Ok(changed == 1)
}

fn record(row: &rusqlite::Row) -> Result<Record> {
    Ok(Record {
        id: row.get(0)?,
        created: row.get(1)?,
        usernames: row.get(2)?,
        results: row.get(3)?,
        checks: row.get(4)?,
    })
}

pub fn list(database: &Connection) -> Result<Vec<Record>> {
    // Backups written by earlier releases have no checks column.
    let checks = if has_checks(database)? {
        "checks"
    } else {
        "'[]'"
    };
    database
        .prepare(&format!(
            "SELECT id, created, usernames, results, {checks} FROM searches ORDER BY id DESC"
        ))?
        .query_map([], record)?
        .collect()
}

pub fn summaries(database: &Connection) -> Result<Vec<Summary>> {
    database
        .prepare("SELECT id, created, usernames FROM searches ORDER BY id DESC")?
        .query_map([], |row| {
            Ok(Summary {
                id: row.get(0)?,
                created: row.get(1)?,
                usernames: row.get(2)?,
            })
        })?
        .collect()
}

pub fn get(database: &Connection, id: i64) -> Result<Option<Record>> {
    database
        .query_row(
            "SELECT id, created, usernames, results, checks FROM searches WHERE id = ?1",
            [id],
            record,
        )
        .optional()
}

pub fn delete(database: &Connection, id: i64) -> Result<()> {
    database.execute("DELETE FROM searches WHERE id = ?1", [id])?;
    Ok(())
}

fn staged_file(path: &Path) -> std::result::Result<tempfile::TempPath, String> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if path.as_os_str().is_empty() || path.exists() {
        return Err("Choose a new destination file.".into());
    }
    tempfile::NamedTempFile::new_in(parent)
        .map(|file| file.into_temp_path())
        .map_err(|error| error.to_string())
}

fn verify(database: &Connection) -> std::result::Result<Vec<Record>, String> {
    let version: i64 = database
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| error.to_string())?;
    if !matches!(version, 0 | SCHEMA_VERSION) {
        return Err("Unsupported history schema version.".into());
    }
    let integrity: String = database
        .pragma_query_value(None, "quick_check", |row| row.get(0))
        .map_err(|error| error.to_string())?;
    if integrity != "ok" {
        return Err("History database failed its integrity check.".into());
    }
    let rows = list(database).map_err(|error| error.to_string())?;
    for row in &rows {
        for column in [&row.results, &row.checks] {
            let value: serde_json::Value =
                serde_json::from_str(column).map_err(|_| "Invalid history results JSON.")?;
            if !value.is_array() {
                return Err("History results must contain an array.".into());
            }
        }
    }
    Ok(rows)
}

fn read_backup(source: &Path) -> std::result::Result<Vec<Record>, String> {
    let database = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    verify(&database)
}

pub fn backup(database: &Connection, destination: &Path) -> std::result::Result<(), String> {
    let staged = staged_file(destination)?;
    database
        .backup(DatabaseName::Main, &staged, None)
        .map_err(|error| error.to_string())?;
    read_backup(&staged)?;
    staged
        .persist_noclobber(destination)
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn insert_records(database: &Connection, records: &[Record]) -> Result<()> {
    let mut statement = database.prepare(
        "INSERT INTO searches(id, created, usernames, results, checks) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for record in records {
        statement.execute(params![
            record.id,
            record.created,
            record.usernames,
            record.results,
            record.checks
        ])?;
    }
    Ok(())
}

pub fn restore(
    database: &mut Connection,
    source: &Path,
    recovery: &Path,
) -> std::result::Result<usize, String> {
    let replacement = read_backup(source)?;
    let staged = staged_file(recovery)?;
    let transaction = database
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let current = verify(&transaction)?;
    {
        let mut snapshot = open(&staged).map_err(|error| error.to_string())?;
        let write = snapshot.transaction().map_err(|error| error.to_string())?;
        insert_records(&write, &current).map_err(|error| error.to_string())?;
        write.commit().map_err(|error| error.to_string())?;
        verify(&snapshot)?;
    }
    staged
        .persist_noclobber(recovery)
        .map_err(|error| error.to_string())?;
    transaction
        .execute("DELETE FROM searches", [])
        .map_err(|error| error.to_string())?;
    insert_records(&transaction, &replacement).map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(replacement.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_history_migrates_and_backup_restore_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("history.sqlite");
        let legacy = Connection::open(&path).unwrap();
        legacy.execute_batch("CREATE TABLE searches(id INTEGER PRIMARY KEY, created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usernames TEXT NOT NULL, results TEXT NOT NULL);").unwrap();
        legacy
            .execute(
                "INSERT INTO searches(usernames, results) VALUES ('fixture', '[]')",
                [],
            )
            .unwrap();
        let old_backup = temp.path().join("old-backup.sqlite");
        legacy
            .backup(DatabaseName::Main, &old_backup, None)
            .unwrap();
        assert_eq!(read_backup(&old_backup).unwrap()[0].checks, "[]");
        drop(legacy);
        let mut database = open(&path).unwrap();
        let original = list(&database).unwrap();
        let version: i64 = database
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let backup_path = temp.path().join("backup.sqlite");
        backup(&database, &backup_path).unwrap();
        assert!(backup(&database, &backup_path).is_err());
        save(&database, "newer", "[]", "[]").unwrap();
        let current = list(&database).unwrap();
        let recovery = temp.path().join("recovery.sqlite");
        assert_eq!(restore(&mut database, &backup_path, &recovery).unwrap(), 1);
        assert_eq!(list(&database).unwrap(), original);
        assert_eq!(read_backup(&recovery).unwrap(), current);
        assert!(restore(&mut database, &backup_path, &recovery).is_err());
        assert_eq!(list(&database).unwrap(), original);
    }

    #[test]
    fn saved_searches_can_be_updated_and_reopened() {
        let temp = tempfile::tempdir().unwrap();
        let database = open(&temp.path().join("history.sqlite")).unwrap();
        let id = save(&database, "fixture", "[]", "[]").unwrap();
        assert!(update(&database, id, r#"[{"a":1}]"#, r#"[{"b":2}]"#).unwrap());
        let record = get(&database, id).unwrap().unwrap();
        assert_eq!(record.results, r#"[{"a":1}]"#);
        assert_eq!(record.checks, r#"[{"b":2}]"#);
        assert_eq!(summaries(&database).unwrap().len(), 1);
        delete(&database, id).unwrap();
        assert!(!update(&database, id, "[]", "[]").unwrap());
        assert!(get(&database, id).unwrap().is_none());
    }

    #[test]
    fn invalid_backup_preserves_current_history() {
        let temp = tempfile::tempdir().unwrap();
        let mut database = open(&temp.path().join("history.sqlite")).unwrap();
        save(&database, "fixture", "[]", "[]").unwrap();
        let before = list(&database).unwrap();
        let invalid = temp.path().join("bad.sqlite");
        std::fs::write(&invalid, b"invalid database").unwrap();
        let recovery = temp.path().join("recovery.sqlite");
        assert!(restore(&mut database, &invalid, &recovery).is_err());
        assert_eq!(list(&database).unwrap(), before);
        assert!(!recovery.exists());
    }
}
