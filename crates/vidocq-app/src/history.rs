use rusqlite::{Connection, DatabaseName, OpenFlags, Result, TransactionBehavior, params};
use std::path::Path;

type Record = (i64, String, String, String);
const SCHEMA_VERSION: i64 = 1;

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
    transaction.commit()?;
    Ok(database)
}

pub fn save(database: &Connection, usernames: &str, results: &str) -> Result<()> {
    database.execute(
        "INSERT INTO searches(usernames, results) VALUES (?1, ?2)",
        params![usernames, results],
    )?;
    Ok(())
}

pub fn list(database: &Connection) -> Result<Vec<Record>> {
    let mut statement = database
        .prepare("SELECT id, created, usernames, results FROM searches ORDER BY id DESC")?;
    statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect()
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
        let result: serde_json::Value =
            serde_json::from_str(&row.3).map_err(|_| "Invalid history results JSON.")?;
        if !result.is_array() {
            return Err("History results must contain an array.".into());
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
    let mut statement = database
        .prepare("INSERT INTO searches(id, created, usernames, results) VALUES (?1, ?2, ?3, ?4)")?;
    for (id, created, usernames, results) in records {
        statement.execute(params![id, created, usernames, results])?;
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
        save(&legacy, "fixture", "[]").unwrap();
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
        save(&database, "newer", "[]").unwrap();
        let current = list(&database).unwrap();
        let recovery = temp.path().join("recovery.sqlite");
        assert_eq!(restore(&mut database, &backup_path, &recovery).unwrap(), 1);
        assert_eq!(list(&database).unwrap(), original);
        assert_eq!(read_backup(&recovery).unwrap(), current);
        assert!(restore(&mut database, &backup_path, &recovery).is_err());
        assert_eq!(list(&database).unwrap(), original);
    }

    #[test]
    fn invalid_backup_preserves_current_history() {
        let temp = tempfile::tempdir().unwrap();
        let mut database = open(&temp.path().join("history.sqlite")).unwrap();
        save(&database, "fixture", "[]").unwrap();
        let before = list(&database).unwrap();
        let invalid = temp.path().join("bad.sqlite");
        std::fs::write(&invalid, b"invalid database").unwrap();
        let recovery = temp.path().join("recovery.sqlite");
        assert!(restore(&mut database, &invalid, &recovery).is_err());
        assert_eq!(list(&database).unwrap(), before);
        assert!(!recovery.exists());
    }
}
