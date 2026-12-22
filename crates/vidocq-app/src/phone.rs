use eframe::egui;
use serde_json::{Value, json};
use vidocq_benchmark::Counts;

/// Normalize the international-format syntax without inferring a country code.
fn normalize(input: &str) -> Result<String, &'static str> {
    let input = input
        .trim()
        .strip_prefix('+')
        .ok_or("Include + and the international country code.")?;
    let mut digits = String::new();
    let mut group_start = None;
    for character in input.chars() {
        match character {
            digit if digit.is_ascii_digit() => digits.push(digit),
            ' ' | '-' | '.' => {}
            '(' if group_start.is_none() => group_start = Some(digits.len()),
            ')' if group_start.is_some_and(|start| digits.len() > start) => group_start = None,
            _ => {
                return Err(
                    "Use digits and ordinary formatting separators. Extensions are unsupported.",
                );
            }
        }
    }
    if group_start.is_some() {
        return Err("Close the parenthesized digit group.");
    }
    if !(2..=15).contains(&digits.len()) || digits.starts_with('0') {
        return Err("Enter 2–15 digits beginning with a nonzero digit.");
    }
    Ok(format!("+{digits}"))
}

fn parse_number(
    input: &str,
    region: Option<phonenumber::country::Id>,
) -> Result<phonenumber::PhoneNumber, &'static str> {
    let input = input.trim();
    let number = if input.starts_with('+') {
        let international = normalize(input)?;
        let parsed = phonenumber::parse(None, &international)
            .map_err(|_| "Unrecognized international numbering format or calling code.")?;
        if e164(&parsed) != international {
            return Err("Use the international number without a domestic trunk prefix.");
        }
        parsed
    } else {
        let region =
            region.ok_or("Enter + and the country calling code, or select a domestic region.")?;
        // The leading 1 lets the existing syntax checker preserve domestic leading zeroes.
        let digits = normalize(&format!("+1{input}"))?;
        phonenumber::parse(Some(region), &digits[2..])
            .map_err(|_| "Invalid domestic number for the selected region.")?
    };
    if number.extension().is_some() || !number.is_valid() {
        return Err("This number does not match the numbering plan's valid patterns.");
    }
    Ok(number)
}

fn e164(number: &phonenumber::PhoneNumber) -> String {
    number.format().mode(phonenumber::Mode::E164).to_string()
}

fn same_number(left: &str, right: &str) -> Result<bool, &'static str> {
    Ok(e164(&parse_number(left, None)?) == e164(&parse_number(right, None)?))
}

fn number_type(number: &phonenumber::PhoneNumber) -> &'static str {
    use phonenumber::Type;
    match number.number_type(&phonenumber::metadata::DATABASE) {
        Type::FixedLine => "Fixed line",
        Type::Mobile => "Mobile",
        Type::FixedLineOrMobile => "Fixed line or mobile",
        Type::TollFree => "Toll-free",
        Type::PremiumRate => "Premium rate",
        Type::SharedCost => "Shared cost",
        Type::Voip => "VoIP pattern",
        Type::Unknown => "Unknown",
        _ => "Other service number",
    }
}

#[derive(Default)]
pub struct PhonePanel {
    left: String,
    right: String,
    domestic_region: String,
}

impl PhonePanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Phone number validation");
        ui.label("Enter a number with its country calling code, or choose a region for domestic numbers. Validation uses embedded international numbering-plan metadata.");
        ui.horizontal(|ui| {
            ui.label("Domestic region (optional ISO code)");
            ui.add(
                egui::TextEdit::singleline(&mut self.domestic_region)
                    .hint_text("US, GB, IN…")
                    .desired_width(120.0),
            );
            if ui.button("US").clicked() {
                self.domestic_region = "US".into();
            }
            if ui.button("International").clicked() {
                self.domestic_region.clear();
            }
        });
        let region = if self.domestic_region.trim().is_empty() {
            Ok(None)
        } else {
            self.domestic_region
                .trim()
                .to_ascii_uppercase()
                .parse::<phonenumber::country::Id>()
                .map(Some)
                .map_err(|_| "Enter a valid two-letter region code, or leave it empty.")
        };
        ui.weak("Numbering-plan classification is based on number patterns. Assignment, reachability and ownership require independent evidence.");
        ui.add_space(8.0);
        ui.label("First supplied number");
        ui.add(egui::TextEdit::singleline(&mut self.left).hint_text("+1 (202) 555-0100"));
        let first = show_normalized(ui, &self.left, region);
        ui.add_space(10.0);
        ui.label("Second supplied number (optional)");
        ui.add(egui::TextEdit::singleline(&mut self.right).hint_text("+1 202 555 0100"));
        let second = show_normalized(ui, &self.right, region);
        if let (Some(left), Some(right)) = (first, second) {
            ui.separator();
            ui.strong(if left == right {
                "Same normalized number."
            } else {
                "Different normalized numbers."
            });
        }
        if ui.button("Clear numbers").clicked() {
            self.left.clear();
            self.right.clear();
        }
    }
}

fn show_normalized(
    ui: &mut egui::Ui,
    input: &str,
    region: Result<Option<phonenumber::country::Id>, &'static str>,
) -> Option<String> {
    if input.trim().is_empty() {
        return None;
    }
    match region.and_then(|region| parse_number(input, region)) {
        Ok(number) => {
            let canonical = e164(&number);
            ui.strong("Valid numbering-plan pattern");
            egui::Grid::new(ui.next_auto_id()).show(ui, |ui| {
                ui.label("E.164");
                ui.label(&canonical);
                ui.end_row();
                ui.label("International");
                ui.label(
                    number
                        .format()
                        .mode(phonenumber::Mode::International)
                        .to_string(),
                );
                ui.end_row();
                ui.label("National");
                ui.label(
                    number
                        .format()
                        .mode(phonenumber::Mode::National)
                        .to_string(),
                );
                ui.end_row();
                ui.label("Calling code");
                ui.label(format!("+{}", number.country().code()));
                ui.end_row();
                ui.label("Number type (pattern)");
                ui.label(number_type(&number));
                ui.end_row();
            });
            if ui.button("Copy E.164 number").clicked() {
                ui.ctx().copy_text(canonical.clone());
            }
            Some(canonical)
        }
        Err(error) => {
            ui.label(error);
            None
        }
    }
}

pub fn fixture_report() -> Result<Value, String> {
    // Valid-pattern examples are from North American and UK reserved fictional ranges.
    let fixtures = [
        ("+1 (202) 555-0100", "+12025550100", Some(true)),
        (" +1.202.555.0100 ", "+1 202 555 0100", Some(true)),
        ("+1 202 555 0101", "+1 (202) 555-0101", Some(true)),
        ("+1 202 555 0100", "+1 202 555 0101", Some(false)),
        ("+1 202 555 0100", "+1 303 555 0100", Some(false)),
        ("202 555 0100", "+12025550100", None),
        ("+1 202 555 0100 x2", "+12025550100", None),
        ("+1 (202 555-0100", "+12025550100", None),
        ("+0 202 555 0100", "+12025550100", None),
        ("+1234567890123456", "+12025550100", None),
        ("+44 20 7946 0958", "+442079460958", Some(true)),
        ("+99912345678", "+99912345678", None),
        ("+44 123", "+44 123", None),
        ("+44 020 7946 0958", "+44 020 7946 0958", None),
        ("+800123", "+800123", None),
    ];
    let mut counts = Counts::default();
    let mut correct = 0;
    let mut rejected = 0;
    for (left, right, expected) in fixtures {
        if expected == Some(true) {
            counts.eligible_active += 1;
            counts.eligible_confirmed += 1;
        }
        let observed = same_number(left, right).ok();
        if observed == expected {
            correct += 1;
        }
        if observed.is_none() {
            rejected += 1;
        }
        if observed == Some(true) {
            if expected == Some(true) {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
    }
    let scores = counts.scores();
    Ok(json!({
        "suite": "synthetic-phone-plan-v2",
        "app_version": env!("CARGO_PKG_VERSION"),
        "cases": fixtures.len(),
        "correct_cases": correct,
        "rejected_cases": rejected,
        "counts": counts,
        "scores": scores
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_fixture_matches_and_rejects_as_expected() {
        let report = fixture_report().unwrap();
        assert_eq!(report["cases"], report["correct_cases"]);
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
        assert_eq!(report["rejected_cases"], 9);
    }

    #[test]
    fn explicit_domestic_mode_and_nanp_pattern() {
        let normalize_for_input = |input: &str, domestic: bool| {
            parse_number(input, domestic.then_some(phonenumber::country::Id::US))
                .map(|number| e164(&number))
        };
        assert_eq!(
            normalize_for_input("(202) 555-0100", true),
            Ok("+12025550100".into())
        );
        assert_eq!(
            normalize_for_input("1 202 555 0100", true),
            Ok("+12025550100".into())
        );
        assert!(normalize_for_input("2025550100", false).is_err());
        for invalid in [
            "+10125550100",
            "+12021550100",
            "+1202555010",
            "+120255501001",
        ] {
            assert!(normalize_for_input(invalid, false).is_err());
        }
        assert_eq!(
            normalize_for_input("+44 20 7946 0958", false),
            Ok("+442079460958".into())
        );
    }

    #[test]
    fn international_numbering_plan_rejects_invalid_codes_and_lengths() {
        for invalid in [
            "+99912345678",
            "+44 123",
            "+44 020 7946 0958",
            "+800123",
            "+120255501001",
        ] {
            assert!(parse_number(invalid, None).is_err(), "{invalid}");
        }
        let fixed = parse_number("020 7946 0958", Some(phonenumber::country::Id::GB)).unwrap();
        assert_eq!(e164(&fixed), "+442079460958");
        assert_eq!(number_type(&fixed), "Fixed line");
        // The UK drama mobile range is deliberately unallocated and rejected by the metadata.
        assert!(parse_number("07700 900123", Some(phonenumber::country::Id::GB)).is_err());
    }

    #[test]
    fn malformed_numbers_do_not_collapse_to_valid_numbers() {
        for invalid in [
            "+",
            "+1",
            "++12025550100",
            "+1 () 2025550100",
            "+1 (2(02))5550100",
            "+12025550100)",
            "+1\n2025550100",
            "+１２０２５５５０１００",
            "+12025550100#2",
        ] {
            assert!(normalize(invalid).is_err(), "{invalid:?}");
        }
        assert_eq!(normalize("+123456789012345"), Ok("+123456789012345".into()));
    }
}
