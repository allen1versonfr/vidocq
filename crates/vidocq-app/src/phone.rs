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

fn normalize_for_input(input: &str, north_american: bool) -> Result<String, &'static str> {
    let input = input.trim();
    let number = if north_american && !input.starts_with('+') {
        let national = normalize(&format!("+{input}"))?;
        match national.len() {
            11 => format!("+1{}", &national[1..]),
            12 if national.starts_with("+1") => national,
            _ => return Err("Enter ten North American digits, or include + and a country code."),
        }
    } else {
        normalize(input)?
    };
    if let Some(national) = number.strip_prefix("+1") {
        let digits = national.as_bytes();
        if digits.len() != 10
            || !matches!(digits[0], b'2'..=b'9')
            || !matches!(digits[3], b'2'..=b'9')
        {
            return Err(
                "North American numbering requires ten digits with area and exchange codes beginning at 2–9.",
            );
        }
    }
    Ok(number)
}

fn same_number(left: &str, right: &str) -> Result<bool, &'static str> {
    Ok(normalize_for_input(left, false)? == normalize_for_input(right, false)?)
}

#[derive(Default)]
pub struct PhonePanel {
    left: String,
    right: String,
    north_american: bool,
}

impl PhonePanel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Phone number validation");
        ui.label("Normalize and compare supplied numbers locally. Enter international format with a leading + and country code.");
        ui.checkbox(
            &mut self.north_american,
            "Accept North American domestic numbers (+1)",
        );
        ui.weak("The check evaluates syntax and the +1 numbering pattern. Assignment, reachability and ownership require independent verification.");
        ui.add_space(8.0);
        ui.label("First supplied number");
        ui.add(egui::TextEdit::singleline(&mut self.left).hint_text("+1 (202) 555-0100"));
        show_normalized(ui, &self.left, self.north_american);
        ui.add_space(10.0);
        ui.label("Second supplied number (optional)");
        ui.add(egui::TextEdit::singleline(&mut self.right).hint_text("+1 202 555 0100"));
        show_normalized(ui, &self.right, self.north_american);
        if !self.left.trim().is_empty() && !self.right.trim().is_empty() {
            ui.separator();
            if let (Ok(left), Ok(right)) = (
                normalize_for_input(&self.left, self.north_american),
                normalize_for_input(&self.right, self.north_american),
            ) {
                let equal = left == right;
                ui.strong(if equal {
                    "Same normalized number."
                } else {
                    "Different normalized numbers."
                });
            }
        }
        if ui.button("Clear numbers").clicked() {
            self.left.clear();
            self.right.clear();
        }
    }
}

fn show_normalized(ui: &mut egui::Ui, input: &str, north_american: bool) {
    if input.trim().is_empty() {
        return;
    }
    match normalize_for_input(input, north_american) {
        Ok(number) => {
            ui.weak(if number.starts_with("+1") {
                "North American numbering pattern valid."
            } else {
                "International syntax valid. Country-specific plan not checked."
            });
            ui.horizontal(|ui| {
                ui.label(&number);
                if ui.button("Copy normalized number").clicked() {
                    ui.ctx().copy_text(number);
                }
            });
        }
        Err(error) => {
            ui.weak(error);
        }
    }
}

pub fn fixture_report() -> Result<Value, String> {
    // These North American subscriber numbers fall in the reserved fictional range.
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
        "suite": "synthetic-phone-format-v1",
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
        assert_eq!(report["rejected_cases"], 5);
    }

    #[test]
    fn explicit_domestic_mode_and_nanp_pattern() {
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
