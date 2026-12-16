use rusqlite::{Connection, Result, params};
use std::path::Path;

pub fn open(path: &Path) -> Result<Connection> {
    let database = Connection::open(path)?;
    database.execute_batch(
        "CREATE TABLE IF NOT EXISTS searches (
        id INTEGER PRIMARY KEY,
        created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
        usernames TEXT NOT NULL,
        results TEXT NOT NULL
    )",
    )?;
    Ok(database)
}

pub fn save(database: &Connection, usernames: &str, results: &str) -> Result<()> {
    database.execute(
        "INSERT INTO searches(usernames, results) VALUES (?1, ?2)",
        params![usernames, results],
    )?;
    Ok(())
}

pub fn list(database: &Connection) -> Result<Vec<(i64, String, String, String)>> {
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
