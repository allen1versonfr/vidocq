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

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum TestPage {
    #[default]
    Document,
    Comparison,
    Regression,
    Capture,
}

#[derive(Default)]
struct LocalResult {
    report: Option<Value>,
    status: String,
    save_path: String,
}

impl LocalResult {
    fn finish(&mut self, result: Result<Value, String>) {
        match result {
            Ok(report) => {
                self.report = Some(report);
                self.status = "Completed offline.".into();
            }
            Err(error) => {
                self.report = None;
                self.status = error;
            }
        }
    }

    fn clear(&mut self) {
        self.report = None;
        self.status.clear();
    }

    fn show_status(&self, ui: &mut egui::Ui) {
        if !self.status.is_empty() {
            if self.report.is_some() {
                ui.label(&self.status);
            } else {
                ui.colored_label(ui.visuals().error_fg_color, &self.status);
            }
        }
    }

    fn actions(&mut self, ui: &mut egui::Ui, filename: &str) {
        let Some(report) = &self.report else {
            return;
        };
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            #[cfg(windows)]
            if ui.button("Save new JSON report…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name(filename)
                    .save_file()
            {
                self.status = match crate::export::write_json(&path, report) {
                    Ok(()) => "Saved local report.".into(),
                    Err(error) => error.to_string(),
                };
            }
            if ui.button("Copy JSON summary").clicked() {
                ui.ctx()
                    .copy_text(serde_json::to_string_pretty(report).unwrap_or_default());
                self.status = "Copied local report.".into();
            }
        });
        ui.collapsing("Save by file path", |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.save_path)
                        .hint_text(filename)
                        .desired_width(330.0),
                );
                if ui
                    .add_enabled(!self.save_path.trim().is_empty(), egui::Button::new("Save"))
                    .clicked()
                {
                    self.status = match crate::export::write_json(
                        Path::new(self.save_path.trim().trim_matches('"')),
                        report,
                    ) {
                        Ok(()) => "Saved local report.".into(),
                        Err(error) => error.to_string(),
                    };
                }
            });
        });
    }
}

#[derive(Default)]
pub struct FixturePanel {
    page: TestPage,
    document_path: String,
    document: LocalResult,
    key_path: String,
    observations_path: String,
    comparison: LocalResult,
    regression: LocalResult,
    capture_path: String,
    capture: LocalResult,
    template_status: String,
    feedback: FeedbackPanel,
}

#[derive(PartialEq, Eq)]
enum FileChange {
    None,
    Edited,
    Selected,
}

fn file_input(ui: &mut egui::Ui, label: &str, path: &mut String) -> FileChange {
    ui.label(label);
    let mut changed = FileChange::None;
    ui.horizontal(|ui| {
        if ui
            .add(
                egui::TextEdit::singleline(path)
                    .hint_text("Select a local JSON file or paste its path")
                    .desired_width((ui.available_width() - 105.0).max(120.0)),
            )
            .changed()
        {
            changed = FileChange::Edited;
        }
        #[cfg(windows)]
        if ui.button("Choose file…").clicked()
            && let Some(selected) = rfd::FileDialog::new()
                .add_filter("JSON", &["json"])
                .pick_file()
        {
            *path = selected.to_string_lossy().into_owned();
            changed = FileChange::Selected;
        }
    });
    changed
}

fn file_path(path: &str) -> &Path {
    Path::new(path.trim().trim_matches('"'))
}

fn percent(value: &Value) -> String {
    value
        .as_f64()
        .map_or("—".into(), |score| format!("{:.1}%", score * 100.0))
}

fn summary_metric(ui: &mut egui::Ui, label: &str, value: impl ToString) {
    ui.vertical(|ui| {
        ui.weak(label);
        ui.label(egui::RichText::new(value.to_string()).size(25.0).strong());
    });
}

fn document_results(ui: &mut egui::Ui, report: &Value) {
    ui.heading(if report["status"] == "passed" {
        "Document passed"
    } else {
        "Document needs review"
    });
    ui.horizontal_wrapped(|ui| {
        summary_metric(ui, "Records", &report["records"]);
        ui.separator();
        summary_metric(
            ui,
            "Starting identifiers",
            &report["records_with_explicit_start"],
        );
        ui.separator();
        summary_metric(ui, "Account entries", &report["supplied_account_rows"]);
    });
    ui.add_space(8.0);
    egui::Grid::new("document-integrity-summary")
        .striped(true)
        .show(ui, |ui| {
            for (label, key) in [
                (
                    "Records missing starting identifier",
                    "records_missing_explicit_start",
                ),
                ("Invalid account rows", "invalid_account_rows"),
                ("Duplicate account rows", "duplicate_account_rows"),
                ("Malformed records", "malformed_records"),
                ("Network requests", "network_requests"),
            ] {
                ui.label(label);
                ui.label(report[key].to_string());
                ui.end_row();
            }
        });
    ui.weak("Results concern file integrity and completeness. Discovery accuracy is unmeasured.");
}

fn comparison_results(ui: &mut egui::Ui, report: &Value) {
    ui.heading("Synthetic comparison results");
    ui.horizontal_wrapped(|ui| {
        summary_metric(ui, "Recall", percent(&report["scores"]["overall_recall"]));
        ui.separator();
        summary_metric(ui, "Precision", percent(&report["scores"]["precision"]));
        ui.separator();
        summary_metric(
            ui,
            "Confirmed",
            format!(
                "{}/{}",
                report["counts"]["confirmed_found"], report["counts"]["eligible_confirmed"]
            ),
        );
        ui.separator();
        summary_metric(ui, "Unexpected", &report["counts"]["unexpected"]);
    });
    for case in report["cases"].as_array().into_iter().flatten() {
        ui.collapsing(case["id"].as_str().unwrap_or_default(), |ui| {
            for (key, title) in [
                ("confirmed", "Confirmed matches"),
                ("missed", "Missed"),
                ("unexpected", "Unexpected"),
                ("uncertain", "Uncertain"),
                ("traps", "Negative controls"),
                ("seed_echoes", "Seed echoes"),
            ] {
                let rows = case["matches"][key]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                ui.strong(format!("{title} ({})", rows.len()));
                for row in rows {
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

#[derive(Default)]
struct FeedbackPanel {
    store: Option<crate::fixture_feedback::Store>,
    status: String,
    open_attempted: bool,
}

impl FeedbackPanel {
    fn show(&mut self, ui: &mut egui::Ui, report: &Value) {
        use crate::fixture_feedback::{self, Assessment};
        ui.separator();
        ui.heading("Review synthetic observations");
        ui.label("Mark observed fixture accounts individually. Saved reviews carry forward to comparisons using the same answer key.");
        let (digest, rows) = match fixture_feedback::observations(report) {
            Ok(value) => value,
            Err(error) => {
                ui.label(error);
                return;
            }
        };
        if !self.open_attempted {
            self.open_attempted = true;
            match fixture_feedback::Store::open_default() {
                Ok(store) => self.store = Some(store),
                Err(error) => self.status = error,
            }
        }
        let Some(store) = &self.store else {
            ui.label(&self.status);
            if ui.button("Retry feedback storage").clicked() {
                self.open_attempted = false;
            }
            return;
        };
        let reviews = match store.list(digest) {
            Ok(reviews) => reviews,
            Err(error) => {
                ui.label(error.to_string());
                return;
            }
        };
        let summary = fixture_feedback::summary(digest, &rows, &reviews);
        ui.horizontal_wrapped(|ui| {
            summary_metric(ui, "Saved reviews", &summary["saved_reviews"]);
            ui.separator();
            summary_metric(
                ui,
                "Flagged incorrect, present",
                &summary["incorrect_still_present"],
            );
            ui.separator();
            summary_metric(
                ui,
                "Flagged incorrect, absent",
                &summary["incorrect_absent"],
            );
        });
        if rows.is_empty() {
            ui.label("No discovered fixture observations in this run.");
        }
        egui::Grid::new("fixture-review-table")
            .striped(true)
            .show(ui, |ui| {
                for title in [
                    "Case",
                    "Platform",
                    "Identifier",
                    "Test outcome",
                    "Your review",
                ] {
                    ui.strong(title);
                }
                ui.end_row();
                for (index, row) in rows.iter().enumerate() {
                    ui.label(&row.key.case);
                    ui.label(&row.key.platform);
                    ui.label(&row.key.identifier);
                    ui.label(row.outcome);
                    let previous = reviews.get(&row.key).map(|review| review.assessment);
                    let mut selected = previous;
                    egui::ComboBox::from_id_salt(("fixture-review", index))
                        .selected_text(previous.map_or("Unreviewed", Assessment::label))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut selected, None, "Unreviewed");
                            for label in [
                                Assessment::Correct,
                                Assessment::Incorrect,
                                Assessment::Uncertain,
                            ] {
                                ui.selectable_value(&mut selected, Some(label), label.label());
                            }
                        });
                    ui.end_row();
                    if selected != previous {
                        self.status = match store.set(digest, row, selected) {
                            Ok(()) => "Review saved locally.".into(),
                            Err(error) => error.to_string(),
                        };
                        ui.ctx().request_repaint();
                    }
                }
            });
        ui.weak("The original recall and precision use the answer key. Reviewer judgments are retained independently for future fictional regression comparisons.");
        if !reviews.is_empty() {
            ui.horizontal_wrapped(|ui| {
                #[cfg(windows)]
                if ui.button("Export local review feedback…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("JSON", &["json"])
                        .set_file_name("fixture-feedback.json")
                        .save_file()
                {
                    self.status = match crate::export::write_json(&path, &summary) {
                        Ok(()) => "Review feedback exported locally.".into(),
                        Err(error) => error.to_string(),
                    };
                }
                if ui.button("Copy review summary").clicked() {
                    ui.ctx()
                        .copy_text(serde_json::to_string_pretty(&summary).unwrap_or_default());
                    self.status = "Copied review summary.".into();
                }
            });
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
    }
}

fn fixture_title(name: &str) -> &str {
    match name {
        "synthetic-phone-plan-v2" => "Phone validation",
        "synthetic-street-address-v1" => "Address validation",
        "synthetic-business-directory-v1" => "Business directory",
        "synthetic-account-evidence-v1" => "Account evidence",
        "synthetic-association-review-v1" => "Association review",
        "synthetic-native-response-evidence-v1" => "Native response validation",
        "synthetic-native-supplied-platforms-v1" => "Additional supplied platforms",
        _ => name,
    }
}

fn regression_results(ui: &mut egui::Ui, report: &Value) {
    let reports = report["reports"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let cases = reports
        .iter()
        .filter_map(|row| row["cases"].as_u64())
        .sum::<u64>();
    ui.heading("Regression results");
    ui.horizontal_wrapped(|ui| {
        summary_metric(ui, "Suites", reports.len());
        ui.separator();
        summary_metric(ui, "Fixture cases", cases);
        ui.separator();
        summary_metric(ui, "Network requests", 0);
    });
    ui.add_space(8.0);
    egui::Grid::new("offline-regression-summary")
        .striped(true)
        .show(ui, |ui| {
            for label in ["Fixture", "Cases", "Recall", "Precision"] {
                ui.strong(label);
            }
            ui.end_row();
            for item in reports {
                ui.label(fixture_title(item["suite"].as_str().unwrap_or_default()));
                ui.label(item["cases"].to_string());
                ui.label(percent(&item["scores"]["overall_recall"]));
                ui.label(percent(&item["scores"]["precision"]));
                ui.end_row();
            }
        });
}

impl FixturePanel {
    fn show_document(&mut self, ui: &mut egui::Ui) {
        ui.heading("Check your information JSON");
        ui.label("Select a local information document to check its structure, starting identifiers and account rows.");
        ui.add_space(8.0);
        let changed = file_input(ui, "Information document", &mut self.document_path);
        if changed != FileChange::None {
            self.document.clear();
        }
        let run = ui
            .add_enabled(
                !self.document_path.trim().is_empty(),
                egui::Button::new("Validate document"),
            )
            .clicked();
        if run || changed == FileChange::Selected {
            self.document
                .finish(crate::document_check::review(file_path(
                    &self.document_path,
                )));
        }
        self.document.show_status(ui);
        if let Some(report) = &self.document.report {
            ui.separator();
            document_results(ui, report);
        }
        self.document.actions(ui, "document-integrity.json");
    }

    fn show_comparison(&mut self, ui: &mut egui::Ui) {
        ui.heading("Compare fictional observations");
        ui.label("Choose a synthetic answer key and a separate synthetic observations file, or try the built-in example.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Run sample comparison").clicked() {
                self.comparison.finish(example());
            }
            #[cfg(windows)]
            if ui.button("Save example JSON files…").clicked()
                && let Some(folder) = rfd::FileDialog::new().pick_folder()
            {
                let result = (|| {
                    let key = folder.join("benchmark-template.json");
                    let observations = folder.join("synthetic-observations.json");
                    if key.exists() || observations.exists() {
                        return Err("Choose a folder without either example file.".to_string());
                    }
                    crate::export::write_json(&key, &parse(EXAMPLE_KEY)?)
                        .map_err(|error| error.to_string())?;
                    crate::export::write_json(&observations, &parse(EXAMPLE_OBSERVATIONS)?)
                        .map_err(|error| error.to_string())?;
                    self.key_path = key.to_string_lossy().into_owned();
                    self.observations_path = observations.to_string_lossy().into_owned();
                    self.comparison.clear();
                    Ok(())
                })();
                self.template_status = match result {
                    Ok(()) => "Example files saved and selected.".into(),
                    Err(error) => error,
                };
            }
        });
        if !self.template_status.is_empty() {
            ui.label(&self.template_status);
        }
        let key_changed = file_input(ui, "1. Synthetic answer key", &mut self.key_path);
        let observations_changed =
            file_input(ui, "2. Synthetic observations", &mut self.observations_path);
        if key_changed != FileChange::None || observations_changed != FileChange::None {
            self.comparison.clear();
        }
        if ui
            .add_enabled(
                !self.key_path.trim().is_empty() && !self.observations_path.trim().is_empty(),
                egui::Button::new("Compare selected JSON files"),
            )
            .clicked()
        {
            let result = (|| {
                let key = load(file_path(&self.key_path))?;
                let observations = load(file_path(&self.observations_path))?;
                crate::benchmark::score_replay(&key, &observations)
            })();
            self.comparison.finish(result);
        }
        self.comparison.show_status(ui);
        if let Some(report) = &self.comparison.report {
            ui.separator();
            comparison_results(ui, report);
            self.feedback.show(ui, report);
        }
        self.comparison.actions(ui, "synthetic-comparison.json");
    }

    fn show_regression(&mut self, ui: &mut egui::Ui) {
        ui.heading("Built-in regression tests");
        ui.label("Run Vidocq's seven offline fixture suites without preparing any files.");
        if ui.button("Run all regression tests").clicked() {
            self.regression.finish(regression_report());
        }
        self.regression.show_status(ui);
        if let Some(report) = &self.regression.report {
            ui.separator();
            regression_results(ui, report);
        }
        self.regression.actions(ui, "regression-results.json");
    }

    fn show_capture(&mut self, ui: &mut egui::Ui) {
        ui.heading("Review supplied response evidence");
        ui.label("Inspect a saved response capture JSON, including source, status, evidence classification and body SHA-256.");
        let changed = file_input(ui, "Response capture file", &mut self.capture_path);
        if changed != FileChange::None {
            self.capture.clear();
        }
        let mut run = changed == FileChange::Selected;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.capture_path.trim().is_empty(),
                    egui::Button::new("Review capture"),
                )
                .clicked()
            {
                run = true;
            }
            if ui.button("Review sample capture").clicked() {
                self.capture.finish(crate::native::review_capture(
                    &crate::native::sample_capture(),
                ));
            }
        });
        if run {
            let result = load(file_path(&self.capture_path))
                .and_then(|capture| crate::native::review_capture(&capture));
            self.capture.finish(result);
        }
        self.capture.show_status(ui);
        if let Some(report) = &self.capture.report {
            ui.separator();
            ui.heading("Evidence summary");
            for (label, key) in [
                ("Platform", "platform"),
                ("Supplied source", "source_url"),
                ("HTTP status", "http_status"),
                ("Media type", "content_type"),
                ("Outcome", "outcome"),
                ("Body SHA-256", "body_sha256"),
            ] {
                ui.strong(label);
                ui.label(
                    report[key]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| report[key].to_string()),
                );
            }
            ui.weak("Captured responses require independent evidence of ownership.");
        }
        self.capture.actions(ui, "response-evidence.json");
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Offline test runner");
        ui.weak("Local JSON files and synthetic tests · no network requests");
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            for (page, title) in [
                (TestPage::Document, "Document check"),
                (TestPage::Comparison, "Synthetic comparison"),
                (TestPage::Regression, "Regression tests"),
                (TestPage::Capture, "Response review"),
            ] {
                ui.selectable_value(&mut self.page, page, title);
            }
        });
        ui.separator();
        ui.add_space(6.0);
        match self.page {
            TestPage::Document => self.show_document(ui),
            TestPage::Comparison => self.show_comparison(ui),
            TestPage::Regression => self.show_regression(ui),
            TestPage::Capture => self.show_capture(ui),
        }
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
