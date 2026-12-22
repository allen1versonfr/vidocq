use std::{collections::BTreeSet, io::Read, path::Path};

use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MAX_BYTES: u64 = 2_000_000;

fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn handle(value: &Value) -> bool {
    text(value).is_some_and(|value| {
        let value = value.strip_prefix('@').unwrap_or(value);
        !matches!(value, "" | "." | "..")
            && value.len() <= 100
            && value
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    })
}

fn row_key(row: &Value) -> Option<String> {
    if let Some(raw) = text(&row["url"]) {
        let url = Url::parse(raw).ok()?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        return Some(url.to_string());
    }
    let platform = text(&row["platform"])?;
    let identifier = if handle(&row["username"]) {
        text(&row["username"])?.trim_start_matches('@')
    } else {
        let id = text(&row["user_id"])?;
        if id.len() > 200 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        id
    };
    Some(format!(
        "{}:{}",
        platform.to_lowercase(),
        identifier.to_lowercase()
    ))
}

fn summarize(doc: &Value) -> Result<Value, String> {
    let records = doc["records"]
        .as_array()
        .filter(|records| !records.is_empty())
        .ok_or("Expected an information document with a nonempty records array.")?;
    let mut explicit_starts = 0;
    let mut malformed_records = 0;
    let mut account_rows = 0;
    let mut invalid_rows = 0;
    let mut duplicate_rows = 0;
    for record in records {
        let starting_account = &record["starting_account"];
        let supplied_start = if starting_account.is_object() {
            handle(&starting_account["username"])
                && text(&starting_account["platform"]).is_some()
                && (starting_account["url"].is_null() || row_key(starting_account).is_some())
        } else {
            handle(&record["starting_username_as_supplied"])
        };
        explicit_starts += usize::from(supplied_start);
        let rows = record["known_accounts_for_checking_later"].as_array();
        if !record.is_object()
            || (text(&record["full_name"]).is_none() && text(&record["label"]).is_none())
            || rows.is_none()
        {
            malformed_records += 1;
        }
        let Some(rows) = rows else {
            continue;
        };
        let mut seen = BTreeSet::new();
        for row in rows {
            account_rows += 1;
            match row_key(row) {
                Some(key) => {
                    duplicate_rows += usize::from(!seen.insert(key));
                }
                None => invalid_rows += 1,
            }
        }
    }
    Ok(json!({
        "suite":"private-information-document-integrity-v1", "application_version":env!("CARGO_PKG_VERSION"),
        "records":records.len(), "records_with_explicit_start":explicit_starts,
        "records_missing_explicit_start":records.len()-explicit_starts,
        "supplied_account_rows":account_rows, "invalid_account_rows":invalid_rows,
        "duplicate_account_rows":duplicate_rows, "malformed_records":malformed_records,
        "network_requests":0,
        "status":if explicit_starts == records.len() && invalid_rows == 0 && duplicate_rows == 0 && malformed_records == 0 {"passed"} else {"review_required"}
    }))
}

pub(crate) fn review(path: &Path) -> Result<Value, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err("Choose an information JSON file under 2 MB.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Information JSON exceeds 2 MB.".into());
    }
    let doc: Value = serde_json::from_slice(
        bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
    )
    .map_err(|error| {
        format!(
            "Invalid JSON at line {}, column {}.",
            error.line(),
            error.column()
        )
    })?;
    let mut report = summarize(&doc)?;
    report["source_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_integrity_excludes_supplied_text() {
        let doc = json!({"records":[{"label":"Fixture A","starting_account":{"platform":"fixture-a","username":"fixture-seed","url":"https://example.invalid/fixture-seed"},"known_accounts_for_checking_later":[{"url":"https://example.invalid/fixture-a"},{"platform":"fixture-b","username":"fixture-other"}]},{"full_name":"Fixture B","starting_username_as_supplied":"fixture-second","known_accounts_for_checking_later":[{"platform":"fixture-c","user_id":"fixture-123"}]}]});
        let report = summarize(&doc).unwrap();
        assert_eq!(report["status"], "passed");
        assert_eq!(report["records"], 2);
        assert_eq!(report["records_with_explicit_start"], 2);
        assert_eq!(report["supplied_account_rows"], 3);
        assert_eq!(report["network_requests"], 0);
        assert!(!report.to_string().contains("Fixture A"));
        assert!(!report.to_string().contains("fixture-other"));
    }

    #[test]
    fn detects_missing_duplicate_invalid_and_malformed_inputs() {
        let doc = json!({"records":[{"label":"Fixture","known_accounts_for_checking_later":[{"platform":"fixture","username":"fixture-a"},{"platform":"fixture","username":"Fixture-A"},{"url":"file:///fixture"}]}]});
        let report = summarize(&doc).unwrap();
        assert_eq!(report["status"], "review_required");
        assert_eq!(report["records_missing_explicit_start"], 1);
        assert_eq!(report["invalid_account_rows"], 1);
        assert_eq!(report["duplicate_account_rows"], 1);
        assert!(summarize(&json!({"records":[]})).is_err());
    }
}
