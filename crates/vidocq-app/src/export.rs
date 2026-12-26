use std::{io::Write, path::Path};

use serde_json::Value;

use crate::leads;

fn csv_cell(value: &str) -> String {
    let dangerous = value.trim_start().starts_with(['=', '+', '-', '@'])
        || value.starts_with(['\t', '\r', '\n']);
    let prefix = if dangerous { "'" } else { "" };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

fn csv(rows: &[Value]) -> String {
    let mut output = String::from(
        "platform,username,url,identity_status,discovery_method,sources,derived_from,\
         display_name,bio,location,email,joined,account_id,links,followers,following,posts,likes,\
         review_label,review_note,disputed_by,evidence,found_links,trust\r\n",
    );
    for (row, trust) in rows.iter().zip(leads::trust(rows)) {
        let profile = &row["profile"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let details = &profile["details"];
        let number = |value: &Value| {
            value
                .as_u64()
                .map(|number| number.to_string())
                .unwrap_or_default()
        };
        let review = &row["review"];
        let list = |value: &Value| {
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let fields = [
            text(&profile["platform"]),
            text(&profile["username"]),
            text(&profile["url"]),
            text(&row["identity_status"]),
            text(&row["discovery_method"]),
            row["sources"].to_string(),
            row["derived_from"].to_string(),
            text(&details["display_name"]),
            text(&details["bio"]),
            text(&details["location"]),
            text(&details["email"]),
            text(&details["joined"]),
            text(&details["account_id"]),
            list(&details["links"]),
            number(&details["followers"]),
            number(&details["following"]),
            number(&details["posts"]),
            number(&details["likes"]),
            text(&review["label"]),
            text(&review["note"]),
            list(&row["disputed_by"]),
            row["evidence"].to_string(),
            details["found_links"].to_string(),
            trust.label().to_owned(),
        ];
        push_line(&mut output, &fields);
    }
    output
}

fn push_line(output: &mut String, fields: &[String]) {
    output.push_str(
        &fields
            .iter()
            .map(|field| csv_cell(field))
            .collect::<Vec<_>>()
            .join(","),
    );
    output.push_str("\r\n");
}

fn checks_csv(checks: &[Value]) -> String {
    const COLUMNS: [&str; 8] = [
        "platform",
        "username",
        "outcome",
        "http_status",
        "engine",
        "checked_at",
        "source_url",
        "discovery_method",
    ];
    let mut output = COLUMNS.join(",") + "\r\n";
    for check in checks {
        let fields = COLUMNS.map(|column| match &check[column] {
            Value::Null => String::new(),
            Value::String(value) => value.clone(),
            value => value.to_string(),
        });
        push_line(&mut output, &fields);
    }
    output
}

/// Every check with its outcome, including the ones that gave no answer.
pub fn write_checks(path: &Path, checks: &[Value]) -> std::io::Result<()> {
    write_file(path, |file| file.write_all(checks_csv(checks).as_bytes()))
}

pub fn write(path: &Path, rows: &[Value], as_csv: bool) -> std::io::Result<()> {
    if !as_csv {
        return write_file(path, |file| {
            serde_json::to_writer_pretty(file, rows).map_err(std::io::Error::other)
        });
    }
    write_file(path, |file| file.write_all(csv(rows).as_bytes()))
}

pub fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_file(path, |file| file.write_all(bytes))
}

pub fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    write_file(path, |file| {
        serde_json::to_writer_pretty(file, value).map_err(std::io::Error::other)
    })
}

fn write_file(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    write(file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn csv_escapes_data_and_formula_prefixes() {
        let rows = vec![json!({
            "profile": {"platform":"example","username":"=fixture","url":"https://example.invalid/a,b"},
            "identity_status":"unverified","discovery_method":"exact_handle",
            "sources":[{"name":"fixture","version":"1"}]
        })];
        let data = csv(&rows);
        assert!(data.contains("\"'=fixture\""));
        assert!(data.contains("\"https://example.invalid/a,b\""));
        assert!(data.contains("\"unverified\""));
        assert!(data.contains("\"[{\"\"name\"\""));
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_cell(" +123"), "\"' +123\"");
    }

    #[test]
    fn exports_include_evidence_notes_and_failed_checks() {
        let rows = vec![json!({
            "profile":{"platform":"example","username":"fixture","url":"https://example.invalid/a",
                "details":{"bio":"=cmd","links":["https://example.org/","https://example.net/"],
                    "followers":3512,"posts":0}},
            "review":{"label":"likely","note":"same photo"},
            "evidence":[{"engine":"native","checked_at":"2025-01-02T03:04:05Z"}]
        })];
        let data = csv(&rows);
        let mut lines = data.lines();
        let columns = lines.next().unwrap().split(',').count();
        assert_eq!(columns, 24);
        let row = lines.next().unwrap();
        assert!(row.contains("\"'=cmd\""));
        assert!(
            row.contains("\"https://example.org/ https://example.net/\",\"3512\",\"\",\"0\",\"\"")
        );
        assert!(row.contains("\"likely\",\"same photo\""));
        assert!(row.contains("2025-01-02T03:04:05Z"));
        assert!(row.ends_with(",\"Found by username\""));
        let linked = [json!({"discovery_method":"linked_profile"})];
        assert!(csv(&linked).contains("\"Confirmed by a link from another account\""));
        let checks = checks_csv(&[json!({"platform":"Example","username":"fixture",
            "outcome":"blocked","http_status":403,"engine":"native"})]);
        assert!(checks.contains("\"Example\",\"fixture\",\"blocked\",\"403\",\"native\""));
    }

    #[test]
    fn export_refuses_to_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("results.csv");
        write(&path, &[], true).unwrap();
        let first = std::fs::read(&path).unwrap();
        assert!(write(&path, &[], false).is_err());
        assert_eq!(std::fs::read(path).unwrap(), first);
    }
}
