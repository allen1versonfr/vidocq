use std::{collections::BTreeSet, path::Path};

use eframe::egui;
use reqwest::Url;
use serde_json::{Value, json};
use vidocq_benchmark::Counts;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Observation {
    observed_on: String,
    account: String,
    status: String,
    source: String,
}

pub(crate) fn web_url(value: &str) -> Result<String, String> {
    let url = Url::parse(value.trim()).map_err(|_| "Invalid URL.")?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Expected an HTTP(S) URL without credentials.".into());
    }
    Ok(url.into())
}

pub(crate) fn valid_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
    {
        return false;
    }
    let year: u32 = date[..4].parse().unwrap();
    let month: usize = date[5..7].parse().unwrap();
    let day: u32 = date[8..].parse().unwrap();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    year > 0 && (1..=12).contains(&month) && (1..=days[month - 1]).contains(&day)
}

fn parse(text: &str) -> Result<Vec<Observation>, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let rows = value
        .as_array()
        .ok_or("Expected an array of account observations.")?;
    let mut observations = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        let field = |key: &str| {
            row[key]
                .as_str()
                .map(str::trim)
                .ok_or_else(|| format!("Observation {} is missing {key}.", index + 1))
        };
        let date = field("observed_on")?;
        if !valid_date(date) {
            return Err(format!(
                "Observation {} needs a valid YYYY-MM-DD date.",
                index + 1
            ));
        }
        let status = field("status")?;
        if !matches!(status, "present" | "unavailable" | "uncertain") {
            return Err(format!("Observation {} has an invalid status.", index + 1));
        }
        observations.insert(Observation {
            observed_on: date.into(),
            account: web_url(field("account_url")?)?,
            status: status.into(),
            source: web_url(field("source_url")?)?,
        });
    }
    Ok(observations.into_iter().rev().collect())
}

fn load(path: &Path) -> Result<Vec<Observation>, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > 2_000_000 {
        return Err("Choose a JSON file no larger than 2 MB.".into());
    }
    parse(&std::fs::read_to_string(path).map_err(|error| error.to_string())?)
}

fn timeline<'a>(
    observations: &'a [Observation],
    account: &str,
) -> Result<Vec<&'a Observation>, String> {
    let account = web_url(account)?;
    Ok(observations
        .iter()
        .filter(|observation| observation.account == account)
        .collect())
}

fn conflict_count(rows: &[&Observation]) -> usize {
    rows.chunk_by(|left, right| left.observed_on == right.observed_on)
        .filter(|group| {
            group.iter().any(|row| row.status == "present")
                && group.iter().any(|row| row.status == "unavailable")
        })
        .count()
}

#[derive(Default)]
pub struct AccountEvidencePanel {
    path: String,
    account: String,
    observations: Vec<Observation>,
    status: String,
    searched: bool,
}

impl AccountEvidencePanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Account records");
        ui.label("Open a records file, then type an account's link to see everything written down about it, in date order.");
        ui.label("Your records file (JSON)");
        ui.horizontal(|ui| {
            if ui
                .add(egui::TextEdit::singleline(&mut self.path).desired_width(380.0))
                .changed()
                | super::dialogs::choose(ui, &mut self.path, "JSON", "json")
            {
                self.observations.clear();
                self.searched = false;
                self.status.clear();
            }
            if ui.button("Open it").clicked() {
                self.observations.clear();
                self.searched = false;
                match load(Path::new(self.path.trim())) {
                    Ok(rows) => {
                        self.status = format!("Loaded {} unique observations.", rows.len());
                        self.observations = rows;
                    }
                    Err(error) => self.status = error,
                }
            }
        });
        ui.weak(&self.status);
        ui.label("Link to the account");
        if ui.text_edit_singleline(&mut self.account).changed() {
            self.searched = false;
        }
        if ui
            .add_enabled(
                !self.observations.is_empty() && web_url(&self.account).is_ok(),
                egui::Button::new("Show records"),
            )
            .clicked()
        {
            self.searched = true;
        }
        if self.searched {
            match timeline(&self.observations, &self.account) {
                Ok(rows) => {
                    ui.separator();
                    ui.label(format!(
                        "{} observations · {} dates with conflicting statuses",
                        rows.len(),
                        conflict_count(&rows)
                    ));
                    if rows.is_empty() {
                        ui.weak("Nothing in this file about that account.");
                    }
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for row in rows {
                            ui.horizontal(|ui| {
                                ui.strong(&row.observed_on);
                                ui.label(&row.status);
                            });
                            ui.label(&row.source);
                            if ui.button("Copy source link").clicked() {
                                ui.ctx().copy_text(row.source.clone());
                            }
                            ui.separator();
                        }
                    });
                }
                Err(error) => {
                    ui.label(error);
                }
            }
        }
    }
}

pub fn fixture_report() -> Result<Value, String> {
    let records = parse(
        r#"[
        {"account_url":"https://example.invalid/account-a","observed_on":"2024-02-29","status":"present","source_url":"https://example.invalid/source-one"},
        {"account_url":"https://example.invalid/account-a","observed_on":"2025-03-01","status":"unavailable","source_url":"https://example.invalid/source-two"},
        {"account_url":"https://example.invalid/account-a","observed_on":"2025-03-01","status":"present","source_url":"https://example.invalid/source-three"},
        {"account_url":"https://example.invalid/account-a","observed_on":"2025-03-01","status":"present","source_url":"https://example.invalid/source-three"},
        {"account_url":"https://example.invalid/account-b","observed_on":"2025-03-01","status":"uncertain","source_url":"https://example.invalid/source-four"}
    ]"#,
    )?;
    let expected = [
        (
            "https://example.invalid/account-a",
            &[
                "https://example.invalid/source-one",
                "https://example.invalid/source-two",
                "https://example.invalid/source-three",
            ][..],
        ),
        (
            "https://example.invalid/account-b",
            &["https://example.invalid/source-four"][..],
        ),
        ("https://example.invalid/account-c", &[][..]),
        ("https://example.invalid/ACCOUNT-A", &[][..]),
    ];
    let mut counts = Counts::default();
    let mut conflicting_dates = 0;
    for (account, sources) in expected {
        counts.eligible_confirmed += sources.len() as u64;
        counts.eligible_active += sources.len() as u64;
        let rows = timeline(&records, account)?;
        conflicting_dates += conflict_count(&rows);
        for row in rows {
            if sources.contains(&row.source.as_str()) {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
    }
    let scores = counts.scores();
    Ok(json!({
        "suite": "synthetic-account-evidence-v1",
        "app_version": env!("CARGO_PKG_VERSION"),
        "cases": expected.len(),
        "unique_observations": records.len(),
        "conflicting_dates": conflicting_dates,
        "counts": counts,
        "scores": scores
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_preserves_conflicts_and_account_boundaries() {
        let report = fixture_report().unwrap();
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
        assert_eq!(report["unique_observations"], 4);
        assert_eq!(report["conflicting_dates"], 1);
    }

    #[test]
    fn dates_and_url_validation() {
        assert!(valid_date("2024-02-29"));
        assert!(!valid_date("2025-02-29"));
        assert!(!valid_date("2025-04-31"));
        assert!(!valid_date("0000-01-01"));
        assert!(!valid_date("2025-00-01"));
        assert!(!valid_date("2025-12-0é"));
        assert!(web_url("https://example.invalid/account").is_ok());
        assert!(web_url("https://user:secret@example.invalid/account").is_err());
        assert!(web_url("file:///account").is_err());
        assert!(parse(r#"[{"account_url":"https://example.invalid/a","source_url":"https://example.invalid/s","observed_on":"2025-01-01","status":"unknown"}]"#).is_err());
    }

    #[test]
    fn timeline_is_newest_first() {
        let records = parse(r#"[
            {"account_url":"https://example.invalid/a","source_url":"https://example.invalid/s","observed_on":"2024-01-01","status":"present"},
            {"account_url":"https://example.invalid/a","source_url":"https://example.invalid/s","observed_on":"2025-01-01","status":"uncertain"}
        ]"#).unwrap();
        let timeline = timeline(&records, "https://example.invalid/a").unwrap();
        assert_eq!(timeline[0].observed_on, "2025-01-01");
        assert_eq!(timeline[1].observed_on, "2024-01-01");
    }
}
