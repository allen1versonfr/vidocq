use std::path::Path;

use eframe::egui;
use serde_json::{Value, json};

const EXAMPLE_KEY: &str = include_str!("../fixtures/benchmark-template.json");
const EXAMPLE_OBSERVATIONS: &str = include_str!("../fixtures/synthetic-observations.json");

fn parse(text: &str) -> Result<Value, String> {
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|error| error.to_string())
}

fn load(path: &Path) -> Result<Value, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > 2_000_000 {
        return Err("Choose a JSON file under 2 MB.".into());
    }
    parse(&std::fs::read_to_string(path).map_err(|error| error.to_string())?)
}

fn example() -> Result<Value, String> {
    crate::benchmark::score_replay(&parse(EXAMPLE_KEY)?, &parse(EXAMPLE_OBSERVATIONS)?)
}

fn regression_report() -> Result<Value, String> {
    let reports = [
        crate::phone::fixture_report()?,
        crate::address::fixture_report()?,
        crate::directory::fixture_report()?,
        crate::account_evidence::fixture_report()?,
        crate::association::fixture_report()?,
        crate::native::fixture_report()?,
        crate::offline_sources::fixture_report()?,
    ];
    Ok(
        json!({"suite":"offline-regression-suite", "application_version":env!("CARGO_PKG_VERSION"),"network_requests":0,"reports":reports}),
    )
}

#[derive(Default)]
pub struct FixturePanel {
    key_path: String,
    observations_path: String,
    report: Option<Value>,
    status: String,
    save_path: String,
    capture_path: String,
    document_path: String,
    capture_result: Option<Value>,
    capture_status: String,
}

fn file_input(ui: &mut egui::Ui, label: &str, path: &mut String) -> bool {
    ui.label(label);
    let mut changed = false;
    ui.horizontal(|ui| {
        changed = ui
            .add(
                egui::TextEdit::singleline(path)
                    .desired_width((ui.available_width() - 90.0).max(120.0)),
            )
            .changed();
        #[cfg(windows)]
        if ui.button("Browse…").clicked()
            && let Some(selected) = rfd::FileDialog::new()
                .add_filter("JSON", &["json"])
                .pick_file()
        {
            *path = selected.to_string_lossy().into_owned();
            changed = true;
        }
    });
    changed
}

fn percent(value: &Value) -> String {
    value
        .as_f64()
        .map_or("—".into(), |score| format!("{:.1}%", score * 100.0))
}

impl FixturePanel {
    fn review_capture(&mut self, result: Result<Value, String>) {
        match result {
            Ok(result) => {
                self.capture_result = Some(result);
                self.capture_status = "Review complete.".into();
            }
            Err(error) => {
                self.capture_result = None;
                self.capture_status = error;
            }
        }
    }

    fn finish(&mut self, result: Result<Value, String>) {
        match result {
            Ok(report) => {
                self.report = Some(report);
                self.status = "Offline test completed.".into();
            }
            Err(error) => {
                self.report = None;
                self.status = error;
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Offline test runner");
        ui.collapsing("Validate an information JSON document", |ui| {
            ui.label("Check the structure and completeness of the supplied records locally. Only aggregate counts appear in the report.");
            if file_input(ui, "Information JSON", &mut self.document_path) { self.report = None; self.status.clear(); }
            if ui.add_enabled(!self.document_path.trim().is_empty(), egui::Button::new("Validate document")).clicked() {
                self.finish(crate::document_check::review(Path::new(self.document_path.trim().trim_matches('"'))));
            }
        });
        ui.collapsing("Review a saved native response", |ui| {
            ui.label("Select one supplied response capture JSON to review its source, HTTP status, evidence classification and SHA-256. No request is sent.");
            if file_input(ui, "Response capture JSON", &mut self.capture_path) { self.capture_result = None; self.capture_status.clear(); }
            ui.horizontal(|ui| {
                if ui.button("Review sample capture").clicked() { self.review_capture(crate::native::review_capture(&crate::native::sample_capture())); }
                if ui.add_enabled(!self.capture_path.trim().is_empty(), egui::Button::new("Review supplied capture")).clicked() {
                    let result = load(Path::new(self.capture_path.trim().trim_matches('"'))).and_then(|capture| crate::native::review_capture(&capture));
                    self.review_capture(result);
                }
            });
            ui.label(&self.capture_status);
            if let Some(result) = &self.capture_result {
                for key in ["platform", "source_url", "http_status", "content_type", "outcome", "body_sha256"] {
                    ui.label(format!("{}: {}", key.replace('_', " "), result[key].as_str().map(str::to_owned).unwrap_or_else(|| result[key].to_string())));
                }
                if ui.button("Copy evidence summary").clicked() { ui.ctx().copy_text(serde_json::to_string_pretty(result).unwrap_or_default()); }
                ui.weak("Captured responses are supplied evidence. Account existence and ownership require independent verification.");
            }
        });
        ui.separator();
        ui.label("Compare fictional account observations against a separate JSON answer key using Vidocq's scoring logic. Run included tests without network access.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Run sample comparison").clicked() {
                self.finish(example());
            }
            if ui.button("Run regression fixtures").clicked() {
                self.finish(regression_report());
            }
        });
        ui.separator();
        let key_changed = file_input(ui, "Benchmark answer key JSON", &mut self.key_path);
        let observations_changed = file_input(
            ui,
            "Synthetic observations JSON",
            &mut self.observations_path,
        );
        if key_changed || observations_changed {
            self.report = None;
            self.status.clear();
        }
        if ui
            .add_enabled(
                !self.key_path.trim().is_empty() && !self.observations_path.trim().is_empty(),
                egui::Button::new("Compare JSON files"),
            )
            .clicked()
        {
            let result = (|| {
                let key = load(Path::new(self.key_path.trim().trim_matches('"')))?;
                let observations =
                    load(Path::new(self.observations_path.trim().trim_matches('"')))?;
                crate::benchmark::score_replay(&key, &observations)
            })();
            self.finish(result);
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        let Some(report) = &self.report else {
            return;
        };
        ui.separator();
        if report["suite"] == "private-information-document-integrity-v1" {
            ui.strong(format!(
                "Document integrity: {}",
                report["status"].as_str().unwrap_or_default()
            ));
            egui::Grid::new("document-integrity-summary")
                .striped(true)
                .show(ui, |ui| {
                    for (label, key) in [
                        ("Records", "records"),
                        (
                            "Explicit starting identifiers",
                            "records_with_explicit_start",
                        ),
                        ("Missing explicit start", "records_missing_explicit_start"),
                        ("Supplied account rows", "supplied_account_rows"),
                        ("Invalid rows", "invalid_account_rows"),
                        ("Duplicate rows", "duplicate_account_rows"),
                        ("Malformed records", "malformed_records"),
                        ("Network requests", "network_requests"),
                    ] {
                        ui.label(label);
                        ui.label(report[key].to_string());
                        ui.end_row();
                    }
                });
            ui.weak("File integrity checks evaluate supplied text and structure. Discovery accuracy is unmeasured.");
        } else if let Some(reports) = report["reports"].as_array() {
            egui::Grid::new("offline-regression-summary")
                .striped(true)
                .show(ui, |ui| {
                    for label in ["Fixture", "Cases", "Recall", "Precision"] {
                        ui.strong(label);
                    }
                    ui.end_row();
                    for item in reports {
                        ui.label(item["suite"].as_str().unwrap_or_default());
                        ui.label(item["cases"].to_string());
                        ui.label(percent(&item["scores"]["overall_recall"]));
                        ui.label(percent(&item["scores"]["precision"]));
                        ui.end_row();
                    }
                });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!(
                    "Recall {}",
                    percent(&report["scores"]["overall_recall"])
                ));
                ui.strong(format!(
                    "Precision {}",
                    percent(&report["scores"]["precision"])
                ));
                ui.label(format!(
                    "Confirmed {}/{}",
                    report["counts"]["confirmed_found"], report["counts"]["eligible_confirmed"]
                ));
                ui.label(format!("Unexpected {}", report["counts"]["unexpected"]));
            });
            for case in report["cases"].as_array().into_iter().flatten() {
                ui.collapsing(case["id"].as_str().unwrap_or_default(), |ui| {
                    for (key, title) in [
                        ("confirmed", "Confirmed"),
                        ("missed", "Missed"),
                        ("unexpected", "Unexpected"),
                        ("uncertain", "Uncertain"),
                        ("traps", "Negative controls"),
                        ("seed_echoes", "Seed echoes"),
                    ] {
                        ui.strong(title);
                        for row in case["matches"][key].as_array().into_iter().flatten() {
                            ui.label(format!(
                                "{} · {}",
                                row["platform"].as_str().unwrap_or_default(),
                                row["identifier"].as_str().unwrap_or_default()
                            ));
                        }
                    }
                });
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Save report to a new JSON file");
            #[cfg(windows)]
            if ui.button("Choose location…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("offline-report.json")
                    .save_file()
            {
                self.save_path = path.to_string_lossy().into_owned();
            }
        });
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.save_path);
            if ui.button("Save report").clicked() {
                self.status = match crate::export::write_json(
                    Path::new(self.save_path.trim().trim_matches('"')),
                    report,
                ) {
                    Ok(()) => "Saved local report.".into(),
                    Err(error) => error.to_string(),
                };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_uses_real_scoring_and_keeps_expected_accounts_separate() {
        let report = example().unwrap();
        assert_eq!(report["counts"]["confirmed_found"], 2);
        assert_eq!(report["counts"]["eligible_confirmed"], 3);
        assert_eq!(report["counts"]["unexpected"], 1);
        assert_eq!(report["counts"]["trap_violations"], 1);
        assert_eq!(report["scores"]["overall_recall"], 2.0 / 3.0);
        assert_eq!(report["scores"]["precision"], 2.0 / 3.0);
        assert_eq!(report["network_requests"], 0);
    }

    #[test]
    fn offline_replay_rejects_unrelated_ids_and_non_fixture_rows() {
        let truth = parse(EXAMPLE_KEY).unwrap();
        let mut observations = parse(EXAMPLE_OBSERVATIONS).unwrap();
        observations[0]["id"] = json!("fixture-wrong");
        assert!(crate::benchmark::score_replay(&truth, &observations).is_err());
        let mut observations = parse(EXAMPLE_OBSERVATIONS).unwrap();
        observations[0]["profiles"][0]["platform"] = json!("unrelated-platform");
        assert!(crate::benchmark::score_replay(&truth, &observations).is_err());
    }
}
