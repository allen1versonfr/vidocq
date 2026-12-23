use std::path::Path;

use eframe::egui;
use reqwest::Url;
use serde_json::{Value, json};
use vidocq_benchmark::Counts;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Business {
    name: String,
    city: String,
    region: String,
    source: String,
}

fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn load(path: &Path) -> Result<Vec<Business>, String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > 2_000_000 {
        return Err("Choose a JSON file no larger than 2 MB.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    parse(&text)
}

fn parse(text: &str) -> Result<Vec<Business>, String> {
    let rows: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let rows = rows
        .as_array()
        .ok_or("Expected an array of business records.")?;
    let mut records = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let field = |key: &str| -> Result<String, String> {
            row[key]
                .as_str()
                .map(str::trim)
                .filter(|value| !normalize(value).is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("Record {} must have a valid {key}.", index + 1))
        };
        let source = field("source")?;
        let url = Url::parse(&source)
            .map_err(|_| format!("Record {} has an invalid source URL.", index + 1))?;
        if !matches!(url.scheme(), "https" | "http")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(format!("Record {} has an invalid source URL.", index + 1));
        }
        let record = Business {
            name: field("name")?,
            city: field("city")?,
            region: field("region")?,
            source,
        };
        if !records.contains(&record) {
            records.push(record);
        }
    }
    Ok(records)
}

fn matches<'a>(records: &'a [Business], name: &str, city: &str, region: &str) -> Vec<&'a Business> {
    let name = normalize(name);
    let city = normalize(city);
    let region = normalize(region);
    if name.is_empty() || city.is_empty() || region.is_empty() {
        return Vec::new();
    }
    records
        .iter()
        .filter(|record| {
            normalize(&record.name) == name
                && normalize(&record.city) == city
                && normalize(&record.region) == region
        })
        .collect()
}

#[derive(Default)]
pub struct DirectoryPanel {
    path: String,
    name: String,
    city: String,
    region: String,
    records: Vec<Business>,
    status: String,
    searched: bool,
}

impl DirectoryPanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Business records");
        ui.label("Type a business name and place to find it in your records file. The file stays on this computer.");
        ui.label("Your records file (JSON)");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.path).desired_width(380.0));
            super::dialogs::choose(ui, &mut self.path, "JSON", "json");
            if ui.button("Open it").clicked() {
                self.records.clear();
                self.searched = false;
                match load(Path::new(self.path.trim())) {
                    Ok(records) => {
                        self.status = format!("Loaded {} records.", records.len());
                        self.records = records;
                    }
                    Err(error) => self.status = error,
                }
            }
        });
        ui.weak(&self.status);
        for (label, field) in [
            ("Business name", &mut self.name),
            ("City", &mut self.city),
            ("Region / state", &mut self.region),
        ] {
            ui.label(label);
            if ui.text_edit_singleline(field).changed() {
                self.searched = false;
            }
        }
        if ui
            .add_enabled(
                !self.records.is_empty()
                    && [&self.name, &self.city, &self.region]
                        .iter()
                        .all(|field| !normalize(field).is_empty()),
                egui::Button::new("Look it up"),
            )
            .clicked()
        {
            self.searched = true;
        }
        if self.searched {
            let candidates = matches(&self.records, &self.name, &self.city, &self.region);
            ui.separator();
            ui.label(match candidates.len() {
                0 => "No matching directory records.",
                1 => "One matching directory record. Source verification is required.",
                _ => "Ambiguous location: multiple records match.",
            });
            egui::ScrollArea::vertical().show(ui, |ui| {
                for record in candidates {
                    ui.label(format!(
                        "{} · {}, {}",
                        record.name, record.city, record.region
                    ));
                    ui.label(&record.source);
                    if ui.button("Copy source link").clicked() {
                        ui.ctx().copy_text(record.source.clone());
                    }
                    ui.separator();
                }
            });
        }
    }
}

pub fn fixture_report() -> Result<Value, String> {
    let records = parse(
        r#"[
        {"name":"Example Orchard","city":"Northfield","region":"VA","source":"https://example.invalid/orchard"},
        {"name":"Example Orchard","city":"Northfield","region":"WA","source":"https://example.invalid/orchard-west"},
        {"name":"Fixture Cafe","city":"Westhaven","region":"VA","source":"https://example.invalid/cafe-a"},
        {"name":"Fixture Cafe","city":"Westhaven","region":"VA","source":"https://example.invalid/cafe-b"}
    ]"#,
    )?;
    let fixtures = [
        (
            " EXAMPLE-ORCHARD ",
            "Northfield",
            "VA",
            Some("https://example.invalid/orchard"),
        ),
        (
            "Example Orchard",
            "Northfield",
            "WA",
            Some("https://example.invalid/orchard-west"),
        ),
        ("Example Orchard", "Northfield", "NY", None),
        ("Fixture Cafe", "Westhaven", "VA", None),
        ("Orchard", "Northfield", "VA", None),
        ("Example Orchard", "", "VA", None),
    ];
    let mut counts = Counts::default();
    let mut ambiguous = 0;
    for (name, city, region, expected) in fixtures {
        let candidates = matches(&records, name, city, region);
        ambiguous += u64::from(candidates.len() > 1);
        if expected.is_some() {
            counts.eligible_confirmed += 1;
            counts.eligible_active += 1;
        }
        if let [record] = candidates.as_slice() {
            if Some(record.source.as_str()) == expected {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
    }
    let scores = counts.scores();
    Ok(json!({
        "suite": "synthetic-business-directory-v1",
        "app_version": env!("CARGO_PKG_VERSION"),
        "cases": fixtures.len(),
        "ambiguous_cases": ambiguous,
        "counts": counts,
        "scores": scores
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_evaluation_preserves_ambiguity() {
        let report = fixture_report().unwrap();
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
        assert_eq!(report["counts"]["unexpected"], 0);
        assert_eq!(report["ambiguous_cases"], 1);
    }

    #[test]
    fn invalid_and_incomplete_records_are_rejected() {
        assert!(parse(r#"[{"name":"Example","city":"Northfield","region":"VA","source":"file:///tmp/test"}]"#).is_err());
        assert!(
            parse(r#"[{"name":"Example","city":"Northfield","source":"https://example.invalid"}]"#)
                .is_err()
        );
        assert!(parse("{}").is_err());
    }
}
