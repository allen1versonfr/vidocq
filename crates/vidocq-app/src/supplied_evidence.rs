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
        ui.heading("BeReal and Venmo links");
        ui.label("Paste the link here.");
        ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .desired_width(f32::INFINITY)
                .hint_text("https://..."),
        );
        if !self.input.trim().is_empty() {
            match profile_link(&self.input) {
                Ok((platform, url)) => {
                    ui.strong(format!("{platform} · recognized link format"));
                    ui.weak("The link looks right. Only the person themselves can confirm it is theirs.");
                    if ui.button("Copy link").clicked() {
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
    Contradicted,
    Uncertain,
}

impl Assessment {
    fn label(self) -> &'static str {
        match self {
            Self::SelfReported => "Self-reported",
            Self::DocumentReviewed => "Documentation reviewed by user",
            Self::Contradicted => "Contradicted by supplied evidence",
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

fn normalize_claim(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn claim_summary(records: &[Value], kind: Kind, organization: &str, role: &str) -> Value {
    let organization = normalize_claim(organization);
    let role = normalize_claim(role);
    let mut reviewed = 0;
    let mut contradicted = 0;
    let mut self_reported = 0;
    let mut uncertain = 0;
    for record in records {
        if record["type"] != kind.label()
            || normalize_claim(record["organization"].as_str().unwrap_or_default()) != organization
            || normalize_claim(record["role"].as_str().unwrap_or_default()) != role
        {
            continue;
        }
        match record["reviewer_assessment"].as_str() {
            Some("Documentation reviewed by user") => reviewed += 1,
            Some("Contradicted by supplied evidence") => contradicted += 1,
            Some("Self-reported") => self_reported += 1,
            Some("Uncertain") => uncertain += 1,
            _ => {}
        }
    }
    json!({"documentation_reviewed":reviewed,"contradicted":contradicted,"self_reported":self_reported,"uncertain":uncertain})
}

#[derive(Default)]
pub struct AffiliationPanel {
    form: Affiliation,
    records: Vec<Value>,
    status: String,
    claim_kind: Kind,
    claim_organization: String,
    claim_role: String,
}

impl AffiliationPanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Schools and groups");
        ui.label("Write down what someone showed you, such as a student card or a letter, and how sure you are about it.");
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
                    Assessment::Contradicted,
                    Assessment::Uncertain,
                ] {
                    ui.selectable_value(&mut self.form.assessment, assessment, assessment.label());
                }
            });
        ui.horizontal(|ui| {
            if ui.button("Add").clicked() {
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
        ui.collapsing("Check what someone claims", |ui| {
            ui.label("See if a claim matches the records you added.");
            ui.horizontal(|ui| {
                for kind in [Kind::College, Kind::Sorority] {
                    ui.selectable_value(&mut self.claim_kind, kind, kind.label());
                }
            });
            ui.label("School or group they claim");
            ui.text_edit_singleline(&mut self.claim_organization);
            ui.label("What they say they are there");
            ui.text_edit_singleline(&mut self.claim_role);
            if !self.claim_organization.trim().is_empty() && !self.claim_role.trim().is_empty() {
                let report = claim_summary(
                    &self.records,
                    self.claim_kind,
                    &self.claim_organization,
                    &self.claim_role,
                );
                for (label, key) in [
                    ("Documentation reviewed", "documentation_reviewed"),
                    ("Contradicted", "contradicted"),
                    ("Self-reported", "self_reported"),
                    ("Uncertain", "uncertain"),
                ] {
                    ui.label(format!("{label}: {}", report[key]));
                }
                if report["documentation_reviewed"].as_u64().unwrap_or(0) > 0
                    && report["contradicted"].as_u64().unwrap_or(0) > 0
                {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "Conflicting evidence assessments need independent review.",
                    );
                }
                ui.weak("This is based only on what you wrote down.");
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
            if ui.button("Save records").clicked()
                && let Some(path) =
                    super::dialogs::save("Raw data", "json", "Vidocq school and group records")
            {
                self.status = match path.and_then(|path| {
                    crate::export::write(&path, &self.records, false)
                        .map_err(|error| error.to_string())
                }) {
                    Ok(()) => "Records saved.".into(),
                    Err(error) => error,
                };
            }
            ui.label("These records are lost when you close Vidocq, unless you save them.");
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
    fn claim_summary_retains_conflicting_assessments() {
        let records = [
            json!({"type":Kind::College.label(),"organization":"Example University","role":"Student","reviewer_assessment":Assessment::DocumentReviewed.label()}),
            json!({"type":Kind::College.label(),"organization":"Example University","role":"Student","reviewer_assessment":Assessment::Contradicted.label()}),
        ];
        let report = claim_summary(&records, Kind::College, " example  university ", "student");
        assert_eq!(report["documentation_reviewed"], 1);
        assert_eq!(report["contradicted"], 1);
        assert_eq!(
            claim_summary(&records, Kind::Sorority, "Example University", "student")["documentation_reviewed"],
            0
        );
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
