use eframe::egui;
use serde_json::{Value, json};
use vidocq_benchmark::Counts;

#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct Address {
    street: String,
    unit: String,
    city: String,
    region: String,
    postal: String,
    country: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparison {
    Same,
    Different,
    Ambiguous,
}

fn normalize_field(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn normalize_country(value: &str) -> String {
    let country = normalize_field(value);
    match country.as_str() {
        "us" | "usa" | "u.s." | "u.s.a." | "united states of america" => "united states".into(),
        _ => country,
    }
}

fn valid_us_zip(postal: &str) -> bool {
    let five_digits = |part: &str| part.len() == 5 && part.bytes().all(|b| b.is_ascii_digit());
    if let Some((first, last)) = postal.split_once('-') {
        five_digits(first) && last.len() == 4 && last.bytes().all(|b| b.is_ascii_digit())
    } else {
        five_digits(postal)
    }
}

impl Address {
    fn normalized(&self) -> Result<Self, &'static str> {
        let fields = [
            &self.street,
            &self.unit,
            &self.city,
            &self.region,
            &self.postal,
            &self.country,
        ];
        if fields
            .iter()
            .any(|field| field.len() > 200 || field.chars().any(char::is_control))
        {
            return Err("Use single-line address fields of at most 200 bytes.");
        }
        for required in [&self.street, &self.city, &self.country] {
            if !required.chars().any(char::is_alphanumeric) {
                return Err("Street, city and country are required.");
            }
        }
        for optional in [&self.unit, &self.region, &self.postal] {
            if !optional.trim().is_empty() && !optional.chars().any(char::is_alphanumeric) {
                return Err("Optional fields must contain letters or digits when supplied.");
            }
        }
        let country = normalize_country(&self.country);
        let postal = normalize_field(&self.postal);
        if country == "united states" && !postal.is_empty() && !valid_us_zip(&postal) {
            return Err("Enter a five-digit US ZIP code or ZIP+4 (12345-6789).");
        }
        Ok(Self {
            street: normalize_field(&self.street),
            unit: normalize_field(&self.unit),
            city: normalize_field(&self.city),
            region: normalize_field(&self.region),
            postal,
            country,
        })
    }

    fn has_input(&self) -> bool {
        [
            &self.street,
            &self.unit,
            &self.city,
            &self.region,
            &self.postal,
            &self.country,
        ]
        .iter()
        .any(|field| !field.trim().is_empty())
    }
}

fn compare(left: &Address, right: &Address) -> Result<Comparison, &'static str> {
    let left = left.normalized()?;
    let right = right.normalized()?;
    if left.street != right.street || left.city != right.city || left.country != right.country {
        return Ok(Comparison::Different);
    }
    for (a, b) in [
        (&left.unit, &right.unit),
        (&left.region, &right.region),
        (&left.postal, &right.postal),
    ] {
        if !a.is_empty() && !b.is_empty() && a != b {
            return Ok(Comparison::Different);
        }
    }
    if left.region.is_empty()
        || right.region.is_empty()
        || left.postal.is_empty()
        || right.postal.is_empty()
        || left.unit.is_empty() != right.unit.is_empty()
    {
        return Ok(Comparison::Ambiguous);
    }
    Ok(Comparison::Same)
}

#[derive(Default)]
pub struct AddressPanel {
    first: Address,
    second: Address,
}

impl AddressPanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Street-address validation");
        ui.label("Validate supplied address fields and compare a second address locally.");
        ui.weak("Case and whitespace are normalized. A matching address requires independent confirmation of its existence and use.");
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.columns(2, |columns| {
                address_form(&mut columns[0], "First address", &mut self.first);
                address_form(
                    &mut columns[1],
                    "Second address (optional)",
                    &mut self.second,
                );
            });
            ui.separator();
            if self.first.has_input() && self.second.has_input() {
                match compare(&self.first, &self.second) {
                    Ok(Comparison::Same) => ui.strong("Same normalized address fields."),
                    Ok(Comparison::Different) => ui.strong("Address fields differ."),
                    Ok(Comparison::Ambiguous) => ui
                        .strong("Incomplete comparison: a unit, region or postal code is missing."),
                    Err(error) => ui.weak(error),
                };
            }
            if ui.button("Clear addresses").clicked() {
                self.first = Address::default();
                self.second = Address::default();
            }
        });
    }
}

fn address_form(ui: &mut egui::Ui, title: &str, address: &mut Address) {
    ui.heading(title);
    for (label, field) in [
        ("Street (include number)", &mut address.street),
        ("Unit / suite (if applicable)", &mut address.unit),
        ("City", &mut address.city),
        ("Region / state", &mut address.region),
        ("Postal code", &mut address.postal),
        ("Country", &mut address.country),
    ] {
        ui.label(label);
        ui.add(egui::TextEdit::singleline(field).desired_width(f32::INFINITY));
    }
    if address.has_input() {
        match address.normalized() {
            Ok(normalized) => {
                if normalized.region.is_empty() || normalized.postal.is_empty() {
                    ui.weak("Add region and postal code for a complete comparison.");
                } else {
                    ui.weak(if normalized.country == "united states" {
                        "Required fields and US ZIP format are valid."
                    } else {
                        "Required fields are present."
                    });
                }
                if ui.button("Copy normalized address").clicked() {
                    let parts = [
                        normalized.street,
                        normalized.unit,
                        normalized.city,
                        normalized.region,
                        normalized.postal,
                        normalized.country,
                    ];
                    ui.ctx().copy_text(
                        parts
                            .into_iter()
                            .filter(|value| !value.is_empty())
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
            }
            Err(error) => {
                ui.weak(error);
            }
        };
    }
}

fn sample() -> Address {
    Address {
        street: "70 Example Street".into(),
        unit: "Suite 4".into(),
        city: "Fixtureville".into(),
        region: "Example Region".into(),
        postal: "TEST 01".into(),
        country: "Example Country".into(),
    }
}

pub fn fixture_report() -> Result<Value, String> {
    let reference = sample();
    let equal = Address {
        street: " 70 EXAMPLE  STREET ".into(),
        unit: "suite 4".into(),
        postal: "test  01".into(),
        ..sample()
    };
    let fixtures = [
        (equal, Some(Comparison::Same)),
        (sample(), Some(Comparison::Same)),
        (
            Address {
                street: "71 Example Street".into(),
                ..sample()
            },
            Some(Comparison::Different),
        ),
        (
            Address {
                unit: "Suite 5".into(),
                ..sample()
            },
            Some(Comparison::Different),
        ),
        (
            Address {
                region: "Other Region".into(),
                ..sample()
            },
            Some(Comparison::Different),
        ),
        (
            Address {
                postal: "TEST 02".into(),
                ..sample()
            },
            Some(Comparison::Different),
        ),
        (
            Address {
                country: "Other Country".into(),
                ..sample()
            },
            Some(Comparison::Different),
        ),
        (
            Address {
                unit: String::new(),
                ..sample()
            },
            Some(Comparison::Ambiguous),
        ),
        (
            Address {
                region: String::new(),
                ..sample()
            },
            Some(Comparison::Ambiguous),
        ),
        (
            Address {
                postal: String::new(),
                ..sample()
            },
            Some(Comparison::Ambiguous),
        ),
        (
            Address {
                street: String::new(),
                ..sample()
            },
            None,
        ),
        (
            Address {
                country: String::new(),
                ..sample()
            },
            None,
        ),
    ];
    let mut counts = Counts::default();
    let mut correct = 0;
    let mut ambiguous = 0;
    let mut rejected = 0;
    let cases = fixtures.len();
    for (address, expected) in fixtures {
        if expected == Some(Comparison::Same) {
            counts.eligible_active += 1;
            counts.eligible_confirmed += 1;
        }
        let observed = compare(&reference, &address).ok();
        correct += usize::from(observed == expected);
        ambiguous += usize::from(observed == Some(Comparison::Ambiguous));
        rejected += usize::from(observed.is_none());
        if observed == Some(Comparison::Same) {
            if expected == observed {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
    }
    let scores = counts.scores();
    Ok(json!({
        "suite": "synthetic-street-address-v1",
        "app_version": env!("CARGO_PKG_VERSION"),
        "cases": cases,
        "correct_cases": correct,
        "ambiguous_cases": ambiguous,
        "rejected_cases": rejected,
        "counts": counts,
        "scores": scores
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_preserves_distinct_and_incomplete_addresses() {
        let report = fixture_report().unwrap();
        assert_eq!(report["correct_cases"], report["cases"]);
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
        assert_eq!(report["ambiguous_cases"], 3);
        assert_eq!(report["rejected_cases"], 2);
    }

    #[test]
    fn us_zip_format_and_country_aliases() {
        let reference = Address {
            country: "US".into(),
            postal: "01234-5678".into(),
            ..sample()
        };
        assert!(reference.normalized().is_ok());
        assert_eq!(
            compare(
                &reference,
                &Address {
                    country: "United States".into(),
                    ..reference.clone()
                }
            ),
            Ok(Comparison::Same)
        );
        for invalid in ["1234", "123456789", "12345-123", "abcde", "12345-12345"] {
            assert!(
                Address {
                    postal: invalid.into(),
                    ..reference.clone()
                }
                .normalized()
                .is_err()
            );
        }
        assert!(
            Address {
                postal: "01234".into(),
                ..reference
            }
            .normalized()
            .is_ok()
        );
    }

    #[test]
    fn invalid_fields_and_significant_punctuation_are_preserved() {
        assert!(
            Address {
                street: "70 Example\nStreet".into(),
                ..sample()
            }
            .normalized()
            .is_err()
        );
        assert!(
            Address {
                city: " ... ".into(),
                ..sample()
            }
            .normalized()
            .is_err()
        );
        assert!(
            Address {
                postal: "x".repeat(201),
                ..sample()
            }
            .normalized()
            .is_err()
        );
        assert_eq!(
            compare(
                &sample(),
                &Address {
                    street: "70-Example Street".into(),
                    ..sample()
                }
            ),
            Ok(Comparison::Different)
        );
        let missing = Address {
            unit: String::new(),
            ..sample()
        };
        assert_eq!(compare(&missing, &missing), Ok(Comparison::Same));
    }
}
