use std::collections::{BTreeMap, BTreeSet};

const MAX_PER_SEED: usize = 4;

pub struct HandlePlan {
    pub usernames: Vec<String>,
    pub variants: BTreeMap<String, BTreeSet<String>>,
}

fn candidates(seed: &str) -> Vec<String> {
    let separator = |character: char| matches!(character, '_' | '-' | '.');
    let compact: String = seed
        .chars()
        .filter(|&character| !separator(character))
        .collect();
    let mut candidates = vec![compact];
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
    let mut seen = BTreeSet::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            !candidate.eq_ignore_ascii_case(seed)
                && candidate.len() >= 4
                && candidate
                    .chars()
                    .any(|character| character.is_ascii_alphabetic())
                && candidate
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
                && seen.insert(candidate.to_ascii_lowercase())
        })
        .take(MAX_PER_SEED)
        .collect()
}

pub fn plan(seeds: &[String], include_variants: bool) -> HandlePlan {
    let exact: BTreeSet<_> = seeds.iter().map(|seed| seed.to_ascii_lowercase()).collect();
    let mut usernames = seeds.to_vec();
    let mut variants = BTreeMap::<String, BTreeSet<String>>::new();
    if include_variants {
        for seed in seeds {
            if !seed
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            {
                continue;
            }
            for variant in candidates(seed) {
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
    fn variants_use_only_seed_characters_and_are_bounded() {
        let planned = plan(&["sample.name42".into()], true);
        assert_eq!(
            planned.usernames,
            [
                "sample.name42",
                "samplename42",
                "sample.name",
                "sample_name42",
                "sample-name42"
            ]
        );
        assert_eq!(planned.variants.len(), 4);
        let plain = plan(&["sample".into()], true);
        assert_eq!(plain.usernames, ["sample"]);
        assert!(plain.variants.is_empty());
    }

    #[test]
    fn supplied_handles_are_never_reclassified_as_variants() {
        let seeds = vec![
            "sample_name".into(),
            "samplename".into(),
            "sample.name".into(),
        ];
        let planned = plan(&seeds, true);
        assert!(!planned.variants.contains_key("samplename"));
        assert_eq!(planned.variants["sample-name"].len(), 2);
        assert_eq!(plan(&seeds, false).usernames, seeds);
    }
}
