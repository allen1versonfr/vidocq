use std::{collections::BTreeSet, io::Read, path::Path};

use eframe::egui;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use vidocq_benchmark::Counts;

use crate::account_evidence::{valid_date, web_url};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Record {
    date: String,
    first: String,
    second: String,
    assessment: String,
    source: String,
    artifact_digest: Option<String>,
}

fn pair(first: &str, second: &str) -> Result<(String, String), String> {
    let mut first = web_url(first)?;
    let mut second = web_url(second)?;
    if first == second {
        return Err("Choose two distinct account URLs.".into());
    }
    if first > second {
        std::mem::swap(&mut first, &mut second);
    }
    Ok((first, second))
}

fn digest_text(value: &str) -> Result<String, String> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Expected a 64-character SHA-256 digest.".into());
    }
    Ok(value.to_ascii_lowercase())
}

fn parse(text: &str) -> Result<Vec<Record>, String> {
    let rows: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let rows = rows
        .as_array()
        .ok_or("Expected an array of association evidence records.")?;
    let mut records = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        let field = |key: &str| {
            row[key]
                .as_str()
                .map(str::trim)
                .ok_or_else(|| format!("Record {} is missing {key}.", index + 1))
        };
        let date = field("observed_on")?;
        if !valid_date(date) {
            return Err(format!(
                "Record {} needs a valid YYYY-MM-DD date.",
                index + 1
            ));
        }
        let assessment = field("assessment")?;
        if !matches!(assessment, "supports" | "contradicts" | "uncertain") {
            return Err(format!("Record {} has an invalid assessment.", index + 1));
        }
        let (first, second) = pair(field("first_account_url")?, field("second_account_url")?)?;
        let artifact_digest = match &row["artifact_sha256"] {
            Value::Null => None,
            Value::String(value) => Some(digest_text(value.trim())?),
            _ => {
                return Err(format!(
                    "Record {} has an invalid artifact digest.",
                    index + 1
                ));
            }
        };
        records.insert(Record {
            date: date.into(),
            first,
            second,
            assessment: assessment.into(),
            source: web_url(field("source_url")?)?,
            artifact_digest,
        });
    }
    Ok(records.into_iter().rev().collect())
}

fn load(path: &Path) -> Result<Vec<Record>, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > 2_000_000 {
        return Err("Choose a JSON evidence file no larger than 2 MB.".into());
    }
    parse(&std::fs::read_to_string(path).map_err(|error| error.to_string())?)
}

fn review<'a>(records: &'a [Record], first: &str, second: &str) -> Result<Vec<&'a Record>, String> {
    let (first, second) = pair(first, second)?;
    Ok(records
        .iter()
        .filter(|record| record.first == first && record.second == second)
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewStatus {
    NoRecords,
    Supports,
    Contradicts,
    Uncertain,
    Mixed,
}

fn summarize(records: &[&Record]) -> ReviewStatus {
    let supports = records.iter().any(|record| record.assessment == "supports");
    let contradicts = records
        .iter()
        .any(|record| record.assessment == "contradicts");
    match (supports, contradicts) {
        (true, true) => ReviewStatus::Mixed,
        (true, false) => ReviewStatus::Supports,
        (false, true) => ReviewStatus::Contradicts,
        (false, false) if records.is_empty() => ReviewStatus::NoRecords,
        (false, false) => ReviewStatus::Uncertain,
    }
}

fn verify_artifact(path: &Path, expected: &str) -> Result<bool, String> {
    let expected = digest_text(expected)?;
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    const LIMIT: u64 = 32 * 1024 * 1024;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return Err("Choose a local evidence file no larger than 32 MiB.".into());
    }
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("The evidence file exceeds 32 MiB.".into());
    }
    Ok(format!("{:x}", Sha256::digest(&bytes)) == expected)
}

#[derive(Default)]
pub struct AssociationPanel {
    path: String,
    first: String,
    second: String,
    records: Vec<Record>,
    status: String,
    searched: bool,
    expected_digest: String,
    artifact_path: String,
    integrity_status: String,
}

impl AssociationPanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Compare two accounts");
        ui.label("Open an evidence file, then enter two account links to see what the file says about them. It only shows what is in the file.");
        ui.label("Your evidence file (JSON)");
        ui.horizontal(|ui| {
            if ui
                .add(egui::TextEdit::singleline(&mut self.path).desired_width(380.0))
                .changed()
                | super::dialogs::choose(ui, &mut self.path, "JSON", "json")
            {
                self.records.clear();
                self.searched = false;
                self.status.clear();
            }
            if ui.button("Open it").clicked() {
                self.records.clear();
                self.searched = false;
                match load(Path::new(self.path.trim())) {
                    Ok(records) => {
                        self.status = format!("Loaded {} unique records.", records.len());
                        self.records = records;
                    }
                    Err(error) => self.status = error,
                }
            }
        });
        ui.weak(&self.status);
        for (label, field) in [
            ("First account URL", &mut self.first),
            ("Second account URL", &mut self.second),
        ] {
            ui.label(label);
            if ui.text_edit_singleline(field).changed() {
                self.searched = false;
            }
        }
        if ui
            .add_enabled(
                !self.records.is_empty() && pair(&self.first, &self.second).is_ok(),
                egui::Button::new("Compare"),
            )
            .clicked()
        {
            self.searched = true;
        }
        if self.searched
            && let Ok(records) = review(&self.records, &self.first, &self.second)
        {
            ui.separator();
            ui.strong(match summarize(&records) {
                ReviewStatus::NoRecords => "No supplied records for this pair.",
                ReviewStatus::Supports => "Supplied records include supporting evidence.",
                ReviewStatus::Contradicts => "Supplied records include contradictory evidence.",
                ReviewStatus::Uncertain => "Supplied records are uncertain.",
                ReviewStatus::Mixed => "Mixed supporting and contradictory records.",
            });
            egui::ScrollArea::vertical()
                .max_height(150.0)
                .show(ui, |ui| {
                    for record in records {
                        ui.label(format!("{} · {}", record.date, record.assessment));
                        ui.label(&record.source);
                        ui.horizontal(|ui| {
                            if ui.button("Copy source link").clicked() {
                                ui.ctx().copy_text(record.source.clone());
                            }
                            if let Some(digest) = &record.artifact_digest
                                && ui.button("Use this fingerprint below").clicked()
                            {
                                self.expected_digest.clone_from(digest);
                                self.integrity_status.clear();
                            }
                        });
                        ui.separator();
                    }
                });
        }
        ui.separator();
        ui.heading("Has a file been changed?");
        ui.label("Every file has a fingerprint (SHA-256). If the file changes, the fingerprint changes too.");
        ui.label("The fingerprint you wrote down earlier");
        if ui.text_edit_singleline(&mut self.expected_digest).changed() {
            self.integrity_status.clear();
        }
        ui.label("The file to check");
        if ui.text_edit_singleline(&mut self.artifact_path).changed()
            | super::dialogs::choose(ui, &mut self.artifact_path, "Any file", "*")
        {
            self.integrity_status.clear();
        }
        if ui
            .add_enabled(
                digest_text(self.expected_digest.trim()).is_ok()
                    && !self.artifact_path.trim().is_empty(),
                egui::Button::new("Check the file"),
            )
            .clicked()
        {
            self.integrity_status = match verify_artifact(
                Path::new(self.artifact_path.trim()),
                self.expected_digest.trim(),
            ) {
                Ok(true) => "File matches recorded digest.".into(),
                Ok(false) => "File differs from recorded digest.".into(),
                Err(error) => error,
            };
        }
        ui.weak(&self.integrity_status);
    }
}

const FIXTURE: &str = r#"[
    {"first_account_url":"https://example.invalid/a","second_account_url":"https://example.invalid/b","observed_on":"2025-01-01","assessment":"supports","source_url":"https://example.invalid/source1"},
    {"first_account_url":"https://example.invalid/b","second_account_url":"https://example.invalid/a","observed_on":"2025-01-01","assessment":"supports","source_url":"https://example.invalid/source1"},
    {"first_account_url":"https://example.invalid/b","second_account_url":"https://example.invalid/c","observed_on":"2025-01-02","assessment":"supports","source_url":"https://example.invalid/source2"},
    {"first_account_url":"https://example.invalid/d","second_account_url":"https://example.invalid/e","observed_on":"2025-01-03","assessment":"supports","source_url":"https://example.invalid/source3"},
    {"first_account_url":"https://example.invalid/d","second_account_url":"https://example.invalid/e","observed_on":"2025-01-04","assessment":"contradicts","source_url":"https://example.invalid/source4"},
    {"first_account_url":"https://example.invalid/f","second_account_url":"https://example.invalid/g","observed_on":"2025-01-05","assessment":"uncertain","source_url":"https://example.invalid/source5"}
]"#;

pub fn fixture_report() -> Result<Value, String> {
    let records = parse(FIXTURE)?;
    let fixtures = [
        ("a", "b", ReviewStatus::Supports),
        ("b", "a", ReviewStatus::Supports),
        ("b", "c", ReviewStatus::Supports),
        ("a", "c", ReviewStatus::NoRecords),
        ("d", "e", ReviewStatus::Mixed),
        ("f", "g", ReviewStatus::Uncertain),
        ("a", "g", ReviewStatus::NoRecords),
    ];
    let mut counts = Counts::default();
    let mut correct = 0;
    for (first, second, expected) in fixtures {
        if expected == ReviewStatus::Supports {
            counts.eligible_confirmed += 1;
            counts.eligible_active += 1;
        }
        let rows = review(
            &records,
            &format!("https://example.invalid/{first}"),
            &format!("https://example.invalid/{second}"),
        )?;
        let status = summarize(&rows);
        correct += usize::from(status == expected);
        if status == ReviewStatus::Supports {
            if status == expected {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
    }
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let file = directory.path().join("artifact.txt");
    std::fs::write(&file, b"synthetic evidence").map_err(|error| error.to_string())?;
    let digest = format!("{:x}", Sha256::digest(b"synthetic evidence"));
    let correct_digest = verify_artifact(&file, &digest)?;
    std::fs::write(&file, b"modified evidence").map_err(|error| error.to_string())?;
    let changed_detected = !verify_artifact(&file, &digest)?;
    let scores = counts.scores();
    Ok(json!({
        "suite": "synthetic-association-review-v1",
        "app_version": env!("CARGO_PKG_VERSION"),
        "cases": fixtures.len(),
        "correct_cases": correct,
        "unique_records": records.len(),
        "artifact_digest_matched": correct_digest,
        "artifact_change_detected": changed_detected,
        "counts": counts,
        "scores": scores
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_preserves_conflicts_and_direct_pairs() {
        let report = fixture_report().unwrap();
        assert_eq!(report["correct_cases"], report["cases"]);
        assert_eq!(report["unique_records"], 5);
        assert_eq!(report["artifact_digest_matched"], true);
        assert_eq!(report["artifact_change_detected"], true);
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
    }

    #[test]
    fn rejects_self_links_and_invalid_metadata() {
        assert!(pair("https://example.invalid/a", "https://example.invalid/a").is_err());
        assert!(pair("file:///a", "https://example.invalid/b").is_err());
        assert!(digest_text("not a checksum").is_err());
        assert!(digest_text(&"g".repeat(64)).is_err());
        assert!(parse(&FIXTURE.replace("2025-01-01", "2025-02-30")).is_err());
        assert!(parse(&FIXTURE.replace("supports", "unknown")).is_err());
    }
}
