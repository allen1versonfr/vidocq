use std::{io::Write, path::Path};

use serde_json::Value;

fn csv_cell(value: &str) -> String {
    let dangerous = value.trim_start().starts_with(['=', '+', '-', '@'])
        || value.starts_with(['\t', '\r', '\n']);
    let prefix = if dangerous { "'" } else { "" };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

fn csv(rows: &[Value]) -> String {
    let mut output = String::from(
        "platform,username,url,identity_status,discovery_method,sources,derived_from\r\n",
    );
    for row in rows {
        let profile = &row["profile"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let fields = [
            text(&profile["platform"]),
            text(&profile["username"]),
            text(&profile["url"]),
            text(&row["identity_status"]),
            text(&row["discovery_method"]),
            row["sources"].to_string(),
            row["derived_from"].to_string(),
        ];
        output.push_str(
            &fields
                .iter()
                .map(|field| csv_cell(field))
                .collect::<Vec<_>>()
                .join(","),
        );
        output.push_str("\r\n");
    }
    output
}

pub fn write(path: &Path, rows: &[Value], as_csv: bool) -> std::io::Result<()> {
    if !as_csv {
        return write_file(path, |file| {
            serde_json::to_writer_pretty(file, rows).map_err(std::io::Error::other)
        });
    }
    write_file(path, |file| file.write_all(csv(rows).as_bytes()))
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
    fn export_refuses_to_overwrite() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("results.csv");
        write(&path, &[], true).unwrap();
        let first = std::fs::read(&path).unwrap();
        assert!(write(&path, &[], false).is_err());
        assert_eq!(std::fs::read(path).unwrap(), first);
    }
}
