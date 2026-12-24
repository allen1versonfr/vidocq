use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use rusqlite::{
    Connection, DatabaseName, OpenFlags, OptionalExtension, Result, TransactionBehavior, params,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::Path,
};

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
    /// In the computer's own time zone.
    pub created: String,
    pub usernames: String,
    pub case: Option<i64>,
}

/// A folder of searches that belong together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    pub id: i64,
    pub name: String,
    pub notes: String,
}

/// What can be looked up in public sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Phone,
    Address,
}

impl Kind {
    pub const ALL: [Self; 2] = [Self::Phone, Self::Address];

    /// Table and the column that tells its rows apart.
    fn table(self) -> (&'static str, &'static str) {
        match self {
            Self::Phone => ("phones", "number"),
            Self::Address => ("addresses", "address"),
        }
    }
}

/// A phone number or address that was looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lookup {
    pub kind: Kind,
    pub id: i64,
    /// In the computer's own time zone.
    pub created: String,
    pub name: String,
    pub report: String,
    pub note: String,
    pub case: Option<i64>,
}

/// Usernames, accounts, phone numbers and addresses that the user says belong together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: i64,
    pub name: String,
    pub notes: String,
    /// JSON list, see `people::Member`.
    pub members: String,
}

/// What a search is saved under.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filed {
    pub case: Option<i64>,
    /// Set when this was a check of everything a person has.
    pub person: Option<i64>,
}

/// How a saved search relates to others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub created: String,
    pub filed: Filed,
    /// The earlier search this one repeated.
    pub previous: Option<i64>,
}

const SCHEMA_VERSION: i64 = 1;
/// Columns added since the first release.
const ADDED: [(&str, &str); 5] = [
    ("checks", "TEXT NOT NULL DEFAULT '[]'"),
    ("case_id", "INTEGER"),
    ("previous", "INTEGER"),
    ("person_id", "INTEGER"),
    ("web", "TEXT NOT NULL DEFAULT ''"),
];

fn has_column(database: &Connection, name: &str) -> Result<bool> {
    database.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('searches') WHERE name = ?1",
        [name],
        |row| row.get(0),
    )
}

fn has_table(database: &Connection, name: &str) -> Result<bool> {
    database.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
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
    // The version stays at 1 because earlier releases ignore these additions. Raising it
    // would lock people out of their history after rolling the app back.
    for (name, kind) in ADDED {
        if !has_column(&transaction, name)? {
            transaction.execute_batch(&format!("ALTER TABLE searches ADD COLUMN {name} {kind}"))?;
        }
    }
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS cases (
            id INTEGER PRIMARY KEY, name TEXT NOT NULL, notes TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS proofs (sha256 TEXT PRIMARY KEY, packed BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS people (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            notes TEXT NOT NULL DEFAULT '',
            members TEXT NOT NULL DEFAULT '[]'
        );",
    )?;
    for kind in Kind::ALL {
        let (table, name) = kind.table();
        transaction.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                id INTEGER PRIMARY KEY,
                created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                {name} TEXT NOT NULL UNIQUE,
                report TEXT NOT NULL,
                note TEXT NOT NULL DEFAULT '',
                case_id INTEGER
            )"
        ))?;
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

/// Keeps the web pages found for a search, as JSON.
pub fn set_web(database: &Connection, id: i64, pages: &str) -> Result<()> {
    database.execute(
        "UPDATE searches SET web = ?2 WHERE id = ?1",
        params![id, pages],
    )?;
    Ok(())
}

/// Empty when the web was not searched.
pub fn web(database: &Connection, id: i64) -> Result<String> {
    let found = database
        .query_row("SELECT web FROM searches WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(found.unwrap_or_default())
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
    let checks = if has_column(database, "checks")? {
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
        .prepare(
            "SELECT id, datetime(created, 'localtime'), usernames, case_id
             FROM searches ORDER BY id DESC",
        )?
        .query_map([], |row| {
            Ok(Summary {
                id: row.get(0)?,
                created: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                usernames: row.get(2)?,
                case: row.get(3)?,
            })
        })?
        .collect()
}

pub fn place(database: &Connection, id: i64) -> Result<Option<Place>> {
    database
        .query_row(
            "SELECT datetime(created, 'localtime'), case_id, person_id, previous
             FROM searches WHERE id = ?1",
            [id],
            |row| {
                Ok(Place {
                    created: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    filed: Filed {
                        case: row.get(1)?,
                        person: row.get(2)?,
                    },
                    previous: row.get(3)?,
                })
            },
        )
        .optional()
}

pub fn set_previous(database: &Connection, id: i64, previous: i64) -> Result<()> {
    database.execute(
        "UPDATE searches SET previous = ?2 WHERE id = ?1",
        [id, previous],
    )?;
    Ok(())
}

pub fn set_case(database: &Connection, id: i64, case: Option<i64>) -> Result<()> {
    database.execute(
        "UPDATE searches SET case_id = ?2 WHERE id = ?1",
        params![id, case],
    )?;
    Ok(())
}

pub fn set_person(database: &Connection, id: i64, person: Option<i64>) -> Result<()> {
    database.execute(
        "UPDATE searches SET person_id = ?2 WHERE id = ?1",
        params![id, person],
    )?;
    Ok(())
}

pub fn people(database: &Connection) -> Result<Vec<Person>> {
    database
        .prepare("SELECT id, name, notes, members FROM people ORDER BY name COLLATE NOCASE, id")?
        .query_map([], |row| {
            Ok(Person {
                id: row.get(0)?,
                name: row.get(1)?,
                notes: row.get(2)?,
                members: row.get(3)?,
            })
        })?
        .collect()
}

pub fn person(database: &Connection, id: i64) -> Result<Option<Person>> {
    Ok(people(database)?.into_iter().find(|person| person.id == id))
}

pub fn add_person(database: &Connection, name: &str) -> Result<i64> {
    database.execute("INSERT INTO people(name) VALUES (?1)", [name])?;
    Ok(database.last_insert_rowid())
}

/// Saves the name and notes.
pub fn update_person(database: &Connection, person: &Person) -> Result<()> {
    database.execute(
        "UPDATE people SET name = ?2, notes = ?3 WHERE id = ?1",
        params![person.id, person.name, person.notes],
    )?;
    Ok(())
}

pub fn set_members(database: &Connection, id: i64, members: &str) -> Result<()> {
    database.execute(
        "UPDATE people SET members = ?2 WHERE id = ?1",
        params![id, members],
    )?;
    Ok(())
}

/// The person's searches stay in history.
pub fn delete_person(database: &Connection, id: i64) -> Result<()> {
    database.execute(
        "UPDATE searches SET person_id = NULL WHERE person_id = ?1",
        [id],
    )?;
    database.execute("DELETE FROM people WHERE id = ?1", [id])?;
    Ok(())
}

/// Every check of a person with its local time, newest first.
pub fn person_searches(database: &Connection, person: i64) -> Result<Vec<(i64, String)>> {
    database
        .prepare(
            "SELECT id, datetime(created, 'localtime') FROM searches
             WHERE person_id = ?1 ORDER BY id DESC",
        )?
        .query_map([person], |row| {
            Ok((
                row.get(0)?,
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        })?
        .collect()
}

pub fn cases(database: &Connection) -> Result<Vec<Case>> {
    database
        .prepare("SELECT id, name, notes FROM cases ORDER BY name COLLATE NOCASE, id")?
        .query_map([], |row| {
            Ok(Case {
                id: row.get(0)?,
                name: row.get(1)?,
                notes: row.get(2)?,
            })
        })?
        .collect()
}

pub fn add_case(database: &Connection, name: &str) -> Result<i64> {
    database.execute("INSERT INTO cases(name) VALUES (?1)", [name])?;
    Ok(database.last_insert_rowid())
}

pub fn update_case(database: &Connection, case: &Case) -> Result<()> {
    database.execute(
        "UPDATE cases SET name = ?2, notes = ?3 WHERE id = ?1",
        params![case.id, case.name, case.notes],
    )?;
    Ok(())
}

/// Newest first.
pub fn lookups(database: &Connection, kind: Kind) -> Result<Vec<Lookup>> {
    let (table, name) = kind.table();
    database
        .prepare(&format!(
            "SELECT id, datetime(created, 'localtime'), {name}, report, note, case_id
             FROM {table} ORDER BY created DESC, id DESC"
        ))?
        .query_map([], |row| {
            Ok(Lookup {
                kind,
                id: row.get(0)?,
                created: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                name: row.get(2)?,
                report: row.get(3)?,
                note: row.get(4)?,
                case: row.get(5)?,
            })
        })?
        .collect()
}

pub fn all_lookups(database: &Connection) -> Result<Vec<Lookup>> {
    let mut all = Vec::new();
    for kind in Kind::ALL {
        all.extend(lookups(database, kind)?);
    }
    Ok(all)
}

/// Each number or address is kept once: looking it up again renews what was found and
/// keeps the note and case.
pub fn save_lookup(database: &Connection, kind: Kind, name: &str, report: &str) -> Result<Lookup> {
    let (table, column) = kind.table();
    database.execute(
        &format!(
            "INSERT INTO {table}({column}, report) VALUES (?1, ?2) ON CONFLICT({column})
             DO UPDATE SET report = excluded.report, created = CURRENT_TIMESTAMP"
        ),
        [name, report],
    )?;
    lookups(database, kind)?
        .into_iter()
        .find(|lookup| lookup.name == name)
        .ok_or(rusqlite::Error::QueryReturnedNoRows)
}

pub fn set_lookup_note(database: &Connection, kind: Kind, id: i64, note: &str) -> Result<()> {
    let table = kind.table().0;
    database.execute(
        &format!("UPDATE {table} SET note = ?2 WHERE id = ?1"),
        params![id, note],
    )?;
    Ok(())
}

pub fn set_lookup_case(
    database: &Connection,
    kind: Kind,
    id: i64,
    case: Option<i64>,
) -> Result<()> {
    let table = kind.table().0;
    database.execute(
        &format!("UPDATE {table} SET case_id = ?2 WHERE id = ?1"),
        params![id, case],
    )?;
    Ok(())
}

pub fn delete_lookup(database: &Connection, kind: Kind, id: i64) -> Result<()> {
    let table = kind.table().0;
    database.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
    Ok(())
}

/// Removes the folder only; everything in it stays in history.
pub fn delete_case(database: &Connection, id: i64) -> Result<()> {
    database.execute(
        "UPDATE searches SET case_id = NULL WHERE case_id = ?1",
        [id],
    )?;
    for kind in Kind::ALL {
        let table = kind.table().0;
        database.execute(
            &format!("UPDATE {table} SET case_id = NULL WHERE case_id = ?1"),
            [id],
        )?;
    }
    database.execute("DELETE FROM cases WHERE id = ?1", [id])?;
    Ok(())
}

/// Moves what the sites answered out of the results into its own compressed storage.
pub fn store_proofs(database: &Connection, rows: &mut [Value]) -> std::result::Result<(), String> {
    let proofs = rows
        .iter_mut()
        .filter_map(|row| row["evidence"].as_array_mut())
        .flatten()
        .filter_map(|item| item.get_mut("proof")?.as_object_mut());
    for proof in proofs {
        let (Some(body), Some(sha256)) = (proof.get("body"), proof.get("sha256")) else {
            continue;
        };
        let mut packer = GzEncoder::new(Vec::new(), Compression::default());
        packer
            .write_all(body.as_str().unwrap_or_default().as_bytes())
            .map_err(|error| error.to_string())?;
        let packed = packer.finish().map_err(|error| error.to_string())?;
        database
            .execute(
                "INSERT OR IGNORE INTO proofs(sha256, packed) VALUES (?1, ?2)",
                params![sha256.as_str(), packed],
            )
            .map_err(|error| error.to_string())?;
        proof.remove("body");
    }
    Ok(())
}

/// The saved answer, but only while it still matches its fingerprint.
pub fn proof(database: &Connection, sha256: &str) -> std::result::Result<Vec<u8>, String> {
    let packed: Vec<u8> = database
        .query_row(
            "SELECT packed FROM proofs WHERE sha256 = ?1",
            [sha256],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?
        .ok_or("The saved copy is missing.")?;
    let mut body = Vec::new();
    GzDecoder::new(packed.as_slice())
        .take(64 * 1024 * 1024)
        .read_to_end(&mut body)
        .map_err(|_| "The saved copy is damaged.")?;
    if format!("{:x}", Sha256::digest(&body)) != sha256 {
        return Err("Careful: the saved copy was changed after it was saved.".into());
    }
    Ok(body)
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
    database.execute(
        "UPDATE searches SET previous = NULL WHERE previous = ?1",
        [id],
    )?;
    database.execute(
        "DELETE FROM proofs WHERE NOT EXISTS
            (SELECT 1 FROM searches WHERE instr(searches.results, proofs.sha256) > 0)",
        [],
    )?;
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

fn read_backup(source: &Path) -> std::result::Result<(Connection, Vec<Record>), String> {
    let database = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    let records = verify(&database)?;
    Ok((database, records))
}

/// Copies cases, people, saved answers, lookups and links between searches. Older backups have none.
fn copy_extras(from: &Connection, to: &Connection) -> Result<()> {
    if has_table(from, "cases")? {
        for case in cases(from)? {
            to.execute(
                "INSERT INTO cases(id, name, notes) VALUES (?1, ?2, ?3)",
                params![case.id, case.name, case.notes],
            )?;
        }
    }
    if has_table(from, "proofs")? {
        let mut statement = from.prepare("SELECT sha256, packed FROM proofs")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            to.execute(
                "INSERT INTO proofs(sha256, packed) VALUES (?1, ?2)",
                params![row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?],
            )?;
        }
    }
    for kind in Kind::ALL {
        let (table, name) = kind.table();
        if !has_table(from, table)? {
            continue;
        }
        let columns = format!("id, created, {name}, report, note, case_id");
        let mut statement = from.prepare(&format!("SELECT {columns} FROM {table}"))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            to.execute(
                &format!("INSERT INTO {table}({columns}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"),
                params![
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<i64>>(5)?
                ],
            )?;
        }
    }
    if has_table(from, "people")? {
        for person in people(from)? {
            to.execute(
                "INSERT INTO people(id, name, notes, members) VALUES (?1, ?2, ?3, ?4)",
                params![person.id, person.name, person.notes, person.members],
            )?;
        }
    }
    if has_column(from, "person_id")? {
        let mut statement =
            from.prepare("SELECT id, person_id FROM searches WHERE person_id IS NOT NULL")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            set_person(to, row.get(0)?, row.get(1)?)?;
        }
    }
    if has_column(from, "web")? {
        let mut statement = from.prepare("SELECT id, web FROM searches WHERE web != ''")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            set_web(to, row.get(0)?, &row.get::<_, String>(1)?)?;
        }
    }
    if has_column(from, "case_id")? && has_column(from, "previous")? {
        let mut statement = from.prepare("SELECT id, case_id, previous FROM searches")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            to.execute(
                "UPDATE searches SET case_id = ?2, previous = ?3 WHERE id = ?1",
                params![
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?
                ],
            )?;
        }
    }
    Ok(())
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
    let (origin, replacement) = read_backup(source)?;
    let staged = staged_file(recovery)?;
    let transaction = database
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let current = verify(&transaction)?;
    {
        let mut snapshot = open(&staged).map_err(|error| error.to_string())?;
        let write = snapshot.transaction().map_err(|error| error.to_string())?;
        insert_records(&write, &current).map_err(|error| error.to_string())?;
        copy_extras(&transaction, &write).map_err(|error| error.to_string())?;
        write.commit().map_err(|error| error.to_string())?;
        verify(&snapshot)?;
    }
    staged
        .persist_noclobber(recovery)
        .map_err(|error| error.to_string())?;
    transaction
        .execute_batch(
            "DELETE FROM searches; DELETE FROM cases; DELETE FROM proofs; DELETE FROM phones;
             DELETE FROM addresses; DELETE FROM people;",
        )
        .map_err(|error| error.to_string())?;
    insert_records(&transaction, &replacement).map_err(|error| error.to_string())?;
    copy_extras(&origin, &transaction).map_err(|error| error.to_string())?;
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
        assert_eq!(read_backup(&old_backup).unwrap().1[0].checks, "[]");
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
        assert_eq!(read_backup(&recovery).unwrap().1, current);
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
    fn cases_and_saved_answers_survive_backup_and_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let mut database = open(&temp.path().join("history.sqlite")).unwrap();
        let sha256 = format!("{:x}", Sha256::digest(b"answer"));
        let mut rows = [serde_json::json!({"evidence":[{"proof":
            {"sha256":sha256,"media_type":"text/html","body":"answer"}}]})];
        store_proofs(&database, &mut rows).unwrap();
        assert!(rows[0]["evidence"][0]["proof"].get("body").is_none());
        let results = serde_json::json!(rows).to_string();
        let first = save(&database, "fixture", &results, "[]").unwrap();
        let second = save(&database, "fixture", &results, "[]").unwrap();
        let case = add_case(&database, "Fictional case").unwrap();
        set_case(&database, second, Some(case)).unwrap();
        set_previous(&database, second, first).unwrap();
        for (kind, name) in [
            (Kind::Phone, "+12025550100"),
            (Kind::Address, "70 Example Street"),
        ] {
            let saved = save_lookup(&database, kind, name, "{}").unwrap();
            set_lookup_note(&database, kind, saved.id, "made up").unwrap();
            set_lookup_case(&database, kind, saved.id, Some(case)).unwrap();
            let again = save_lookup(&database, kind, name, "[1]").unwrap();
            assert_eq!((again.id, again.note.as_str()), (saved.id, "made up"));
            assert_eq!(again.report, "[1]");
        }

        let person = add_person(&database, "Fixture Person").unwrap();
        set_members(&database, person, "[1]").unwrap();
        set_person(&database, second, Some(person)).unwrap();

        let copy = temp.path().join("backup.sqlite");
        backup(&database, &copy).unwrap();
        delete(&database, first).unwrap();
        assert_eq!(place(&database, second).unwrap().unwrap().previous, None);
        assert_eq!(proof(&database, &sha256).unwrap(), b"answer");
        delete(&database, second).unwrap();
        for lookup in all_lookups(&database).unwrap() {
            delete_lookup(&database, lookup.kind, lookup.id).unwrap();
        }
        assert!(all_lookups(&database).unwrap().is_empty());
        assert!(proof(&database, &sha256).is_err());

        restore(&mut database, &copy, &temp.path().join("recovery.sqlite")).unwrap();
        let restored = place(&database, second).unwrap().unwrap();
        assert_eq!(
            (restored.filed.case, restored.previous),
            (Some(case), Some(first))
        );
        assert_eq!(cases(&database).unwrap()[0].name, "Fictional case");
        assert_eq!(people(&database).unwrap()[0].members, "[1]");
        assert_eq!(person_searches(&database, person).unwrap()[0].0, second);
        delete_person(&database, person).unwrap();
        assert!(person_searches(&database, person).unwrap().is_empty());
        assert!(get(&database, second).unwrap().is_some());
        let cases_of = |database: &Connection| -> Vec<_> {
            let lookups = all_lookups(database).unwrap();
            lookups.into_iter().map(|lookup| lookup.case).collect()
        };
        assert_eq!(cases_of(&database), [Some(case); 2]);
        let mut packer = GzEncoder::new(Vec::new(), Compression::default());
        packer.write_all(b"changed").unwrap();
        database
            .execute("UPDATE proofs SET packed = ?1", [packer.finish().unwrap()])
            .unwrap();
        assert!(proof(&database, &sha256).unwrap_err().contains("changed"));
        delete_case(&database, case).unwrap();
        assert_eq!(place(&database, second).unwrap().unwrap().filed.case, None);
        assert_eq!(cases_of(&database), [None; 2]);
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
