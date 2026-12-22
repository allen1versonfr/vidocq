use std::path::Path;

use eframe::egui;
use reqwest::Url;
use serde_json::{Value, json};

use crate::account_evidence::valid_date;

fn profile_link(input: &str) -> Result<(&'static str, String), &'static str> {
    let url = Url::parse(input.trim()).map_err(|_| "Enter a complete HTTPS profile link.")?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Use a direct HTTPS link without credentials, port, query or fragment.");
    }
    let path = url.path().strip_prefix('/').unwrap_or_default();
    let path = path.strip_suffix('/').unwrap_or(path);
    let (platform, identifier) = match url.host_str() {
        Some("bere.al" | "www.bere.al") => ("BeReal", path),
        Some("venmo.com" | "www.venmo.com" | "account.venmo.com") => (
            "Venmo",
            path.strip_prefix("u/")
                .ok_or("Expected a Venmo /u/ profile link.")?,
        ),
        _ => return Err("Unsupported profile-link host."),
    };
    if identifier.is_empty()
        || identifier.len() > 100
        || !identifier.as_bytes()[0].is_ascii_alphanumeric()
        || !identifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("Expected a single profile identifier without extra path segments.");
    }
    Ok((platform, url.to_string()))
}

#[derive(Default)]
pub struct ProfileLinkPanel {
    input: String,
}

impl ProfileLinkPanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("BeReal and Venmo profile links");
        ui.label("Paste a profile link supplied by its account holder to check its format and service domain locally.");
        ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .desired_width(f32::INFINITY)
                .hint_text("https://..."),
        );
        if !self.input.trim().is_empty() {
            match profile_link(&self.input) {
                Ok((platform, url)) => {
                    ui.strong(format!("{platform} · recognized link format"));
                    ui.weak("Account existence and ownership require confirmation from the account holder.");
                    if ui.button("Copy validated link").clicked() {
                        ui.ctx().copy_text(url);
                    }
                }
                Err(error) => {
                    ui.label(error);
                }
            }
        }
        if ui.button("Clear link").clicked() {
            self.input.clear();
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    College,
    Sorority,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::College => "College / university",
            Self::Sorority => "Sorority",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Assessment {
    #[default]
    SelfReported,
    DocumentReviewed,
    Uncertain,
}

impl Assessment {
    fn label(self) -> &'static str {
        match self {
            Self::SelfReported => "Self-reported",
            Self::DocumentReviewed => "Documentation reviewed by user",
            Self::Uncertain => "Uncertain",
        }
    }
}

#[derive(Default)]
struct Affiliation {
    kind: Kind,
    organization: String,
    role: String,
    observed_on: String,
    source: String,
    assessment: Assessment,
}

impl Affiliation {
    fn record(&self) -> Result<Value, &'static str> {
        for (value, error) in [
            (&self.organization, "Enter the supplied organization name."),
            (&self.role, "Enter the supplied relationship or role."),
            (
                &self.source,
                "Enter a reference to the voluntarily supplied evidence.",
            ),
        ] {
            if value.trim().is_empty() || value.len() > 500 || value.chars().any(char::is_control) {
                return Err(error);
            }
        }
        if !valid_date(self.observed_on.trim()) {
            return Err("Enter a valid evidence date (YYYY-MM-DD).");
        }
        Ok(json!({
            "type": self.kind.label(),
            "organization": self.organization.trim(),
            "role": self.role.trim(),
            "observed_on": self.observed_on.trim(),
            "source_reference": self.source.trim(),
            "reviewer_assessment": self.assessment.label(),
        }))
    }
}

#[derive(Default)]
pub struct AffiliationPanel {
    form: Affiliation,
    records: Vec<Value>,
    export_path: String,
    status: String,
}

impl AffiliationPanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("College and sorority evidence");
        ui.label("Record your own affiliation information and documentation shared with you by its subject. Review the evidence before assigning an assessment.");
        ui.horizontal(|ui| {
            for kind in [Kind::College, Kind::Sorority] {
                ui.selectable_value(&mut self.form.kind, kind, kind.label());
            }
        });
        for (label, value, hint) in [
            (
                "Organization",
                &mut self.form.organization,
                "Example University",
            ),
            (
                "Relationship or role",
                &mut self.form.role,
                "Student, alumna, chapter member…",
            ),
            ("Evidence date", &mut self.form.observed_on, "YYYY-MM-DD"),
            (
                "Source reference",
                &mut self.form.source,
                "Document title or other supplied reference",
            ),
        ] {
            ui.label(label);
            ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY),
            );
        }
        egui::ComboBox::from_id_salt("affiliation-assessment")
            .selected_text(self.form.assessment.label())
            .show_ui(ui, |ui| {
                for assessment in [
                    Assessment::SelfReported,
                    Assessment::DocumentReviewed,
                    Assessment::Uncertain,
                ] {
                    ui.selectable_value(&mut self.form.assessment, assessment, assessment.label());
                }
            });
        ui.horizontal(|ui| {
            if ui.button("Add evidence record").clicked() {
                match self.form.record() {
                    Ok(record) if self.records.contains(&record) => {
                        self.status = "This record already exists.".into()
                    }
                    Ok(record) => {
                        self.records.push(record);
                        self.form = Affiliation::default();
                        self.status = "Record added.".into();
                    }
                    Err(error) => self.status = error.into(),
                }
            }
            if ui.button("Clear form").clicked() {
                self.form = Affiliation::default();
                self.status.clear();
            }
        });
        ui.separator();
        ui.strong(format!("{} evidence records", self.records.len()));
        let mut remove = None;
        for (index, record) in self.records.iter().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(record["organization"].as_str().unwrap_or_default());
                    ui.label(record["type"].as_str().unwrap_or_default());
                    if ui.button("Remove").clicked() {
                        remove = Some(index);
                    }
                });
                for key in [
                    "role",
                    "observed_on",
                    "reviewer_assessment",
                    "source_reference",
                ] {
                    ui.label(record[key].as_str().unwrap_or_default());
                }
                ui.separator();
            });
        }
        if let Some(index) = remove {
            self.records.remove(index);
            self.status = "Record removed.".into();
        }
        if !self.records.is_empty() {
            ui.label("Save a local JSON copy (new file)");
            ui.text_edit_singleline(&mut self.export_path);
            if ui.button("Save records").clicked() {
                self.status = match crate::export::write(
                    Path::new(self.export_path.trim()),
                    &self.records,
                    false,
                ) {
                    Ok(()) => "Records saved locally.".into(),
                    Err(error) => error.to_string(),
                };
            }
            ui.weak("Records remain in memory until saved or the app exits.");
        }
        ui.label(&self.status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_format_checks_exact_hosts_and_paths() {
        assert_eq!(profile_link("https://bere.al/fixture").unwrap().0, "BeReal");
        assert_eq!(
            profile_link("https://venmo.com/u/fixture").unwrap().0,
            "Venmo"
        );
        assert!(profile_link("https://account.venmo.com/u/fixture/").is_ok());
        for invalid in [
            "https://bere.al.evil.invalid/fixture",
            "http://bere.al/fixture",
            "https://bere.al/",
            "https://bere.al/a/b",
            "https://bere.al//fixture",
            "https://venmo.com/pay/fixture",
            "https://venmo.com/u/fixture?amount=1",
            "https://user@venmo.com/u/fixture",
            "https://venmo.com:444/u/fixture",
            "https://venmo.com/u/fixture#other",
            "https://venmo.com/u/%2Ffixture",
        ] {
            assert!(profile_link(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn affiliation_records_require_dated_evidence() {
        let mut form = Affiliation {
            organization: "Example University".into(),
            role: "Student".into(),
            observed_on: "2024-02-29".into(),
            source: "Supplied enrollment letter".into(),
            ..Default::default()
        };
        let record = form.record().unwrap();
        assert_eq!(record["reviewer_assessment"], "Self-reported");
        form.kind = Kind::Sorority;
        form.assessment = Assessment::DocumentReviewed;
        assert_eq!(form.record().unwrap()["type"], "Sorority");
        form.observed_on = "2025-02-29".into();
        assert!(form.record().is_err());
        form.observed_on = "2025-03-01".into();
        form.source.clear();
        assert!(form.record().is_err());
    }
}
