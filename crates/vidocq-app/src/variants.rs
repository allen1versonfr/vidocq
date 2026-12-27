use std::collections::{BTreeMap, BTreeSet};

const CONSERVATIVE_LIMIT: usize = 4;
const EXPANDED_LIMIT: usize = 14;
const TYPO_LIMIT: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Conservative,
    Expanded,
    Typo,
}

impl Mode {
    pub fn enabled(self) -> bool {
        self != Self::Off
    }

    pub fn policy(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Conservative => Some("structural-v1"),
            Self::Expanded => Some("structural-v3"),
            Self::Typo => Some("single-edit-v1"),
        }
    }

    fn limit(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Conservative => CONSERVATIVE_LIMIT,
            Self::Expanded => EXPANDED_LIMIT,
            Self::Typo => TYPO_LIMIT,
        }
    }
}

pub struct HandlePlan {
    pub usernames: Vec<String>,
    pub variants: BTreeMap<String, BTreeSet<String>>,
}

fn separator(character: char) -> bool {
    matches!(character, '_' | '-' | '.')
}

pub fn tokens(seed: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for character in seed.chars() {
        if separator(character) {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            previous = None;
            continue;
        }
        if previous.is_some_and(|before| {
            (before.is_ascii_lowercase() && character.is_ascii_uppercase())
                || (before.is_ascii_alphabetic() && character.is_ascii_digit())
                || (before.is_ascii_digit() && character.is_ascii_alphabetic())
        }) && !current.is_empty()
        {
            words.push(std::mem::take(&mut current));
        }
        current.push(character);
        previous = Some(character);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn shortened_repeats(seed: &str) -> String {
    let mut result = String::new();
    let mut previous = None;
    let mut count = 0;
    for character in seed.chars() {
        if previous == Some(character) {
            count += 1;
        } else {
            count = 1;
        }
        if count <= 2 {
            result.push(character);
        }
        previous = Some(character);
    }
    result
}

/// Whether a made-up name can be a username at all.
pub fn usable(candidate: &str) -> bool {
    (4..=100).contains(&candidate.len())
        && candidate.bytes().any(|byte| byte.is_ascii_alphabetic())
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn candidates(seed: &str, mode: Mode) -> Vec<String> {
    let compact: String = seed
        .chars()
        .filter(|&character| !separator(character))
        .collect();
    let mut candidates = vec![compact.clone()];
    let without_digits = seed.trim_end_matches(|character: char| character.is_ascii_digit());
    if without_digits.len() != seed.len() {
        candidates.push(without_digits.trim_end_matches(separator).to_owned());
    }
    for replacement in ['_', '.', '-'] {
        candidates.push(
            seed.chars()
                .map(|character| {
                    if separator(character) {
                        replacement
                    } else {
                        character
                    }
                })
                .collect(),
        );
    }

    if matches!(mode, Mode::Expanded | Mode::Typo) {
        // Derive boundaries from the seed's own punctuation, case and digit transitions.
        let words = tokens(seed);
        if words.len() > 1 {
            for delimiter in ["_", ".", "-"] {
                candidates.push(words.join(delimiter));
            }
            let alphabetic: Vec<_> = words
                .iter()
                .filter(|word| word.bytes().all(|b| b.is_ascii_alphabetic()))
                .collect();
            if alphabetic.len() >= 2 {
                let first = alphabetic[0];
                let last = alphabetic[alphabetic.len() - 1];
                let first_initial = first.chars().next().unwrap();
                let last_initial = last.chars().next().unwrap();
                candidates.push(format!("{first_initial}{last}"));
                candidates.push(format!("{first}{last_initial}"));
                candidates.push(format!("{last}{first}"));
            }
        }

        let trimmed = seed.trim_matches(separator);
        candidates.push(trimmed.to_owned());
        let leading_digits_removed =
            trimmed.trim_start_matches(|character: char| character.is_ascii_digit());
        if leading_digits_removed.len() != trimmed.len() {
            candidates.push(
                leading_digits_removed
                    .trim_start_matches(separator)
                    .to_owned(),
            );
        }
        candidates.push(shortened_repeats(trimmed));
        // Compose independent structural edits: numeric suffix removal and separator normalization.
        let suffixless = trimmed
            .trim_end_matches(|character: char| character.is_ascii_digit())
            .trim_end_matches(separator);
        if suffixless.len() != trimmed.len() {
            candidates.push(
                suffixless
                    .chars()
                    .filter(|&character| !separator(character))
                    .collect(),
            );
            for delimiter in ['_', '.', '-'] {
                candidates.push(
                    suffixless
                        .chars()
                        .map(|character| {
                            if separator(character) {
                                delimiter
                            } else {
                                character
                            }
                        })
                        .collect(),
                );
            }
        }
        candidates.push(format!("{trimmed}_"));
        candidates.push(format!("_{trimmed}"));
    }
    if mode == Mode::Typo {
        // Two standard one-edit operations. They do not introduce arbitrary characters.
        let characters: Vec<_> = seed.chars().collect();
        for index in 0..characters.len() {
            let mut shortened = characters.clone();
            shortened.remove(index);
            candidates.push(shortened.into_iter().collect());
            if index + 1 < characters.len() {
                let mut transposed = characters.clone();
                transposed.swap(index, index + 1);
                candidates.push(transposed.into_iter().collect());
            }
        }
    }
    let mut seen = BTreeSet::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            !candidate.eq_ignore_ascii_case(seed)
                && usable(candidate)
                && seen.insert(candidate.to_ascii_lowercase())
        })
        .take(mode.limit())
        .collect()
}

pub fn plan(seeds: &[String], mode: Mode) -> HandlePlan {
    let exact: BTreeSet<_> = seeds.iter().map(|seed| seed.to_ascii_lowercase()).collect();
    let mut usernames = seeds.to_vec();
    let mut variants = BTreeMap::<String, BTreeSet<String>>::new();
    if mode.enabled() {
        for seed in seeds {
            if !seed
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            {
                continue;
            }
            for variant in candidates(seed, mode) {
                let key = variant.to_ascii_lowercase();
                if exact.contains(&key) {
                    continue;
                }
                let sources = variants.entry(key).or_insert_with(|| {
                    usernames.push(variant);
                    BTreeSet::new()
                });
                sources.insert(seed.clone());
            }
        }
    }
    HandlePlan {
        usernames,
        variants,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conservative_mode_preserves_previous_behavior() {
        assert_eq!(
            plan(&["sample".into()], Mode::Conservative).usernames,
            ["sample"]
        );
        assert_eq!(
            plan(&["sample.name42".into()], Mode::Conservative).usernames,
            [
                "sample.name42",
                "samplename42",
                "sample.name",
                "sample_name42",
                "sample-name42"
            ]
        );
    }

    #[test]
    fn preserves_previous_variants_and_adds_structural_candidates() {
        let planned = plan(&["sample.name42".into()], Mode::Expanded);
        assert_eq!(
            &planned.usernames[..5],
            [
                "sample.name42",
                "samplename42",
                "sample.name",
                "sample_name42",
                "sample-name42"
            ]
        );
        assert!(planned.usernames.contains(&"sample_name_42".into()));
        assert!(planned.usernames.contains(&"sname".into()));
        assert!(planned.usernames.contains(&"samplename".into()));
        assert!(planned.usernames.contains(&"sample_name".into()));
        assert!(planned.variants.len() <= EXPANDED_LIMIT);
    }

    #[test]
    fn simple_and_repeated_handles_generate_bounded_candidates() {
        let planned = plan(&["sample".into()], Mode::Expanded);
        assert_eq!(planned.usernames, ["sample", "sample_", "_sample"]);
        assert!(
            plan(&["Sammmy22".into()], Mode::Expanded)
                .usernames
                .contains(&"Sammy22".into())
        );
        assert!(
            plan(&["CamelCase".into()], Mode::Expanded)
                .usernames
                .contains(&"Camel_Case".into())
        );
        assert!(
            plan(&["sample/other".into()], Mode::Expanded)
                .variants
                .is_empty()
        );
    }

    #[test]
    fn supplied_handles_are_never_reclassified_as_variants() {
        let seeds = vec![
            "sample_name".into(),
            "samplename".into(),
            "sample.name".into(),
        ];
        let planned = plan(&seeds, Mode::Expanded);
        assert!(!planned.variants.contains_key("samplename"));
        assert_eq!(planned.variants["sample-name"].len(), 2);
        assert_eq!(plan(&seeds, Mode::Off).usernames, seeds);
    }

    #[test]
    fn single_edit_policy_handles_synthetic_typos_without_arbitrary_additions() {
        let planned = plan(&["fixture".into()], Mode::Typo);
        assert!(planned.usernames.contains(&"fxture".into()));
        assert!(planned.usernames.contains(&"fitxure".into()));
        assert!(planned.usernames.contains(&"fixtur".into()));
        assert!(planned.variants.len() <= TYPO_LIMIT);
        assert!(!planned.variants.contains_key("unrelated"));
    }
}
