use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::Path,
    sync::atomic::AtomicBool,
    time::Instant,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use vidocq_benchmark::Counts;
use vidocq_core::{SearchRequest, normalize_username};

const TIERS: &[&str] = &[
    "exact_handle",
    "handle_variant",
    "name_geo_search",
    "pivot_or_history",
    "phone_lookup",
];

type Key = (String, String);

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .filter(|word| !word.trim().is_empty())
        .ok_or_else(|| format!("Missing or invalid {field}."))
}

fn array<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], String> {
    value[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("Missing or invalid {field}."))
}

fn platform_key(platform: &str) -> String {
    let platform = platform.trim().to_lowercase();
    match platform.as_str() {
        "twitter" | "x (twitter)" | "x/twitter" => "x".into(),
        "last.fm" => "lastfm".into(),
        "dev.to" | "devto" => "dev community".into(),
        _ => platform,
    }
}

fn key(value: &Value) -> Result<Key, String> {
    let platform = platform_key(text(value, "platform")?);
    let name = if value["tier"] == "phone_lookup" {
        text(value, "value")?
            .chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
    } else {
        normalize_username(text(value, "username")?).to_lowercase()
    };
    if name.is_empty() {
        return Err("Empty profile identifier.".into());
    }
    Ok((platform, name))
}

struct Case {
    id: String,
    seeds: BTreeSet<Key>,
    supplemental_seeds: BTreeSet<Key>,
    request: SearchRequest,
    confirmed: BTreeMap<Key, String>,
    uncertain: BTreeSet<Key>,
    traps: BTreeSet<Key>,
}

impl Case {
    fn parse(case: &Value) -> Result<Self, String> {
        let id = text(case, "id")?.to_owned();
        let mut seeds = BTreeSet::new();
        let mut usernames = BTreeSet::new();
        for seed in array(&case["inputs"], "seed_accounts")? {
            let username = normalize_username(text(seed, "username")?);
            if !username
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
                || matches!(username, "" | "." | "..")
            {
                return Err("A benchmark seed is not a valid exact username.".into());
            }
            seeds.insert(key(seed)?);
            usernames.insert(username.to_owned());
        }
        let request = SearchRequest {
            usernames: usernames.into_iter().collect(),
            platforms: Vec::new(),
            timeout_seconds: 120,
        };
        let truth = &case["ground_truth"];
        let mut labels = BTreeSet::new();
        let mut confirmed = BTreeMap::new();
        let mut uncertain = BTreeSet::new();
        let mut traps = BTreeSet::new();
        for label in ["confirmed", "uncertain", "false_positives"] {
            for row in array(truth, label)? {
                let profile = key(row)?;
                if !labels.insert(profile.clone()) {
                    return Err(format!(
                        "Duplicate or contradictory profile label in case {id}."
                    ));
                }
                if label == "false_positives" {
                    traps.insert(profile);
                    continue;
                }
                let tier = text(row, "tier")?;
                if !TIERS.contains(&tier) {
                    return Err(format!("Unsupported tier in case {id}."));
                }
                if label == "uncertain" {
                    uncertain.insert(profile);
                } else if !seeds.contains(&profile) {
                    confirmed.insert(profile, tier.to_owned());
                }
            }
        }
        Ok(Self {
            id,
            seeds,
            supplemental_seeds: BTreeSet::new(),
            request,
            confirmed,
            uncertain,
            traps,
        })
    }
}

fn add_supplemental_seeds(cases: &mut [Case], manifest: &Value) -> Result<usize, String> {
    let mut seen = BTreeSet::new();
    let mut added = 0;
    for entry in array(manifest, "cases")? {
        let id = text(entry, "id")?;
        if !seen.insert(id) {
            return Err("Duplicate supplemental case ID.".into());
        }
        let case = cases
            .iter_mut()
            .find(|case| case.id == id)
            .ok_or("Unknown supplemental case ID.")?;
        let mut usernames: BTreeSet<_> = case.request.usernames.iter().cloned().collect();
        for seed in array(entry, "seed_accounts")? {
            let username = normalize_username(text(seed, "username")?);
            if matches!(username, "" | "." | "..")
                || username.len() > 100
                || !username.chars().all(|character| {
                    character.is_alphanumeric() || matches!(character, '_' | '-' | '.')
                })
            {
                return Err("Invalid supplemental seed username.".into());
            }
            // Provenance is required locally; neither provenance nor case IDs enter search requests.
            text(seed, "source")?;
            let profile = (
                platform_key(text(seed, "platform")?),
                username.to_lowercase(),
            );
            if case.seeds.insert(profile.clone()) {
                case.supplemental_seeds.insert(profile);
                added += 1;
            }
            usernames.insert(username.to_owned());
        }
        if usernames.len() > 20 {
            return Err("A benchmark case may have at most 20 seed usernames.".into());
        }
        case.request.usernames = usernames.into_iter().collect();
    }
    Ok(added)
}

fn score(case: &Case, rows: &[Value], active_tiers: &[&str]) -> Result<(Counts, Value), String> {
    let found = rows
        .iter()
        .map(|row| key(&row["profile"]))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut counts = Counts {
        eligible_confirmed: case.confirmed.len() as u64,
        eligible_active: case
            .confirmed
            .values()
            .filter(|tier| active_tiers.contains(&tier.as_str()))
            .count() as u64,
        ..Counts::default()
    };
    let mut output = json!({"confirmed": [], "missed": [], "uncertain": [], "unexpected": [], "traps": [], "seed_echoes": []});
    let mut add = |label: &str, profile: &Key, tier: Option<&str>| {
        output[label].as_array_mut().unwrap().push(json!({
            "platform": profile.0, "identifier": profile.1, "tier": tier
        }));
    };
    for (profile, tier) in &case.confirmed {
        if !found.contains(profile) || case.supplemental_seeds.contains(profile) {
            add("missed", profile, Some(tier));
        }
    }
    for profile in found {
        if case.seeds.contains(&profile) {
            add("seed_echoes", &profile, None);
        } else if let Some(tier) = case.confirmed.get(&profile) {
            counts.confirmed_found += 1;
            counts.active_found += u64::from(active_tiers.contains(&tier.as_str()));
            add("confirmed", &profile, Some(tier));
        } else if case.uncertain.contains(&profile) {
            counts.uncertain_found += 1;
            add("uncertain", &profile, None);
        } else {
            counts.unexpected += 1;
            add("unexpected", &profile, None);
            if case.traps.contains(&profile) {
                counts.trap_violations += 1;
                add("traps", &profile, None);
            }
        }
    }
    Ok((counts, output))
}

// Replay recorded fictional observations through the production scoring function, entirely offline.
fn fixture_profile(row: &Value) -> Result<(), String> {
    for field in ["platform", "username"] {
        let value = text(row, field)?;
        if !value.starts_with("fixture-")
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err("Use fictional fixture- identifiers in this offline demonstration.".into());
        }
    }
    Ok(())
}

pub(crate) fn score_replay(truth: &Value, observations: &Value) -> Result<Value, String> {
    let cases = truth
        .as_array()
        .ok_or("Expected an array of benchmark cases.")?;
    let observed = observations
        .as_array()
        .ok_or("Expected an array of observation cases.")?;
    if cases.is_empty() || cases.len() > 1000 || observed.len() != cases.len() {
        return Err(
            "Answer key and observations need matching, nonempty case lists (up to 1000).".into(),
        );
    }
    let mut by_id = BTreeMap::new();
    for row in observed {
        let id = text(row, "id")?;
        if by_id.insert(id, row).is_some() {
            return Err("Duplicate observation case ID.".into());
        }
    }
    let mut total = Counts::default();
    let mut results = Vec::new();
    for raw in cases {
        let id = text(raw, "id")?;
        if !(id.starts_with("fictional-") || id.starts_with("fixture-")) {
            return Err("Use fictional- or fixture- case IDs.".into());
        }
        let observed = by_id.remove(id).ok_or("Missing or duplicate case ID.")?;
        for row in array(&raw["inputs"], "seed_accounts")? {
            fixture_profile(row)?;
        }
        for label in ["confirmed", "uncertain", "false_positives"] {
            for row in array(&raw["ground_truth"], label)? {
                fixture_profile(row)?;
                if label != "false_positives" && row["tier"] != "exact_handle" {
                    return Err("Offline fixtures use the exact_handle tier.".into());
                }
            }
        }
        let mut rows = Vec::new();
        for profile in array(observed, "profiles")? {
            fixture_profile(profile)?;
            rows.push(json!({"profile":profile}));
        }
        let case = Case::parse(raw)?;
        let (counts, matches) = score(&case, &rows, &TIERS[..1])?;
        total.eligible_confirmed += counts.eligible_confirmed;
        total.eligible_active += counts.eligible_active;
        total.confirmed_found += counts.confirmed_found;
        total.active_found += counts.active_found;
        total.uncertain_found += counts.uncertain_found;
        total.unexpected += counts.unexpected;
        total.trap_violations += counts.trap_violations;
        results.push(json!({"id":id,"scores":counts.scores(),"counts":counts,"matches":matches}));
    }
    Ok(
        json!({"suite":"synthetic-account-replay-v1", "application_version":env!("CARGO_PKG_VERSION"), "network_requests":0, "dataset_sha256":format!("{:x}", Sha256::digest(serde_json::to_vec(truth).map_err(|e|e.to_string())?)), "counts":total, "scores":total.scores(),"cases":results}),
    )
}

pub(crate) fn run(
    engine: super::Engine,
    variant_mode: super::variants::Mode,
    dataset: &Path,
    checksum: &Path,
    output: &Path,
    supplemental: Option<&Path>,
    calibration_path: Option<&Path>,
) -> Result<(), String> {
    let bytes = std::fs::read(dataset).map_err(|error| error.to_string())?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    let expected = std::fs::read_to_string(checksum).map_err(|error| error.to_string())?;
    if !actual.eq_ignore_ascii_case(expected.split_whitespace().next().unwrap_or_default()) {
        return Err("Ground-truth SHA-256 mismatch.".into());
    }
    let data: Vec<Value> =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
            .map_err(|error| error.to_string())?;
    let mut cases = data
        .iter()
        .map(Case::parse)
        .collect::<Result<Vec<_>, _>>()?;
    let ids: BTreeSet<_> = cases.iter().map(|case| &case.id).collect();
    if cases.is_empty() || ids.len() != cases.len() {
        return Err("Benchmark requires unique case IDs.".into());
    }
    if output.exists() {
        return Err("Choose a new report path.".into());
    }
    let supplemental_digest = if let Some(path) = supplemental {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        let manifest: Value =
            serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
                .map_err(|error| error.to_string())?;
        if add_supplemental_seeds(&mut cases, &manifest)? == 0 {
            return Err("Supplemental manifest contains no new seed accounts.".into());
        }
        Some(format!("{:x}", Sha256::digest(&bytes)))
    } else {
        None
    };
    let calibration = calibration_path
        .map(super::reliability::Calibration::load)
        .transpose()?;
    if calibration.is_some() && engine != super::Engine::Sherlock {
        return Err("Calibration applies to Sherlock only.".into());
    }
    let include_variants = variant_mode.enabled();
    let active_tiers = if include_variants {
        &TIERS[..2]
    } else {
        &TIERS[..1]
    };
    let mut tier_counts = BTreeMap::<String, (u64, u64)>::new();
    let mut total = Counts::default();
    let mut reports = Vec::new();
    let mut complete = 0;
    let mut skipped = 0;
    let cancel = AtomicBool::new(false);
    let resources = super::diagnostics::ResourceSampler::new();
    let health = engine.health(&cancel)?;
    let catalog: BTreeSet<_> = array(&health, "platforms")?
        .iter()
        .filter_map(Value::as_str)
        .map(platform_key)
        .collect();
    for case in cases {
        let plan = super::variants::plan(&case.request.usernames, variant_mode);
        let start = Instant::now();
        let (rows, unavailable, unfinished, checks, status) = if case.request.usernames.is_empty() {
            skipped += 1;
            (
                Vec::new(),
                0,
                0,
                Vec::new(),
                "no_exact_handle_input".to_owned(),
            )
        } else {
            match super::search(
                engine,
                &case.request,
                &cancel,
                super::How::Normal,
                variant_mode,
                calibration.as_ref(),
                &|_| {},
            ) {
                Ok(super::SearchOutput {
                    rows,
                    unavailable,
                    unfinished,
                    timed_out,
                    checks,
                }) => {
                    let status = if timed_out {
                        "partial_timeout"
                    } else {
                        complete += 1;
                        "complete"
                    };
                    (rows, unavailable, unfinished, checks, status.to_owned())
                }
                Err(error) => (Vec::new(), 0, 0, Vec::new(), error),
            }
        };
        let (counts, mut matches) = score(&case, &rows, active_tiers)?;
        let check_by_profile: BTreeMap<_, _> = checks
            .iter()
            .map(|check| Ok((key(check)?, check)))
            .collect::<Result<_, String>>()?;
        for missed in matches["missed"].as_array_mut().unwrap() {
            let profile = (
                text(missed, "platform")?.to_owned(),
                text(missed, "identifier")?.to_owned(),
            );
            let reason = if case.supplemental_seeds.contains(&profile) {
                "supplied_seed_account"
            } else if !active_tiers.contains(&text(missed, "tier")?) {
                "tier_disabled"
            } else if !plan
                .usernames
                .iter()
                .any(|name| name.to_lowercase() == profile.1)
            {
                if include_variants {
                    "username_not_generated"
                } else {
                    "username_not_in_inputs"
                }
            } else if !catalog.contains(&profile.0) {
                "platform_not_in_catalog"
            } else if let Some(check) = check_by_profile.get(&profile) {
                missed["http_status"] = check["http_status"].clone();
                text(check, "outcome")?
            } else if status == "partial_timeout" {
                "check_unfinished"
            } else {
                "check_missing"
            };
            missed["reason"] = json!(reason);
        }
        for tier in case.confirmed.values() {
            tier_counts.entry(tier.clone()).or_default().0 += 1;
        }
        for matched in array(&matches, "confirmed")? {
            tier_counts
                .entry(text(matched, "tier")?.to_owned())
                .or_default()
                .1 += 1;
        }
        total.eligible_confirmed += counts.eligible_confirmed;
        total.eligible_active += counts.eligible_active;
        total.confirmed_found += counts.confirmed_found;
        total.active_found += counts.active_found;
        total.uncertain_found += counts.uncertain_found;
        total.unexpected += counts.unexpected;
        total.trap_violations += counts.trap_violations;
        reports.push(json!({
            "id":case.id, "planned_usernames":plan.usernames, "counts":counts, "scores":counts.scores(), "matches":matches,
            "status":status, "unavailable_checks":unavailable, "unfinished_checks":unfinished, "checks":checks, "elapsed_seconds":start.elapsed().as_secs_f64()
        }));
    }
    let tier_scores: BTreeMap<_, _> = tier_counts
        .into_iter()
        .map(|(tier, (eligible, found))| {
            (
                tier,
                json!({"eligible":eligible, "found":found, "recall":if eligible == 0 {
            None
        } else { Some(found as f64 / eligible as f64) }}),
            )
        })
        .collect();
    let result = json!({
        "application_version":env!("CARGO_PKG_VERSION"), "engine":format!("{} {}", engine.name(), engine.version()), "catalog_size":catalog.len(),
        "network_policy":health["network_policy"], "resource_usage":resources.report(),
        "dataset_sha256":actual, "supplemental_seed_sha256":supplemental_digest, "calibration_sha256":calibration.as_ref().map(|calibration| &calibration.digest),"calibrated_suspect_sites":calibration.as_ref().map(|calibration|calibration.count()), "active_tiers":active_tiers, "tier_scores":tier_scores, "variant_mode":include_variants, "variant_policy":variant_mode.policy(), "request_timeout_seconds":120,
        "counts":total, "scores":total.scores(), "completed_cases":complete,
        "skipped_cases":skipped, "cases":reports
    });
    let directory = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged =
        tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    serde_json::to_writer_pretty(&mut staged, &result).map_err(|error| error.to_string())?;
    staged.flush().map_err(|error| error.to_string())?;
    staged
        .persist_noclobber(output)
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_corrupt_ground_truth_before_starting_an_engine() {
        let folder = tempfile::tempdir().unwrap();
        let dataset = folder.path().join("dataset.json");
        let checksum = folder.path().join("checksum.sha256");
        let report = folder.path().join("report.json");
        std::fs::write(&dataset, b"[]").unwrap();
        std::fs::write(&checksum, "0".repeat(64)).unwrap();
        let failure = run(
            super::super::Engine::Sherlock,
            super::super::variants::Mode::Off,
            &dataset,
            &checksum,
            &report,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(failure, "Ground-truth SHA-256 mismatch.");
        assert!(!report.exists());
    }

    #[test]
    fn variant_activation_keeps_overall_denominator_and_seed_exclusion() {
        let case = Case::parse(&json!({
            "id":"synthetic",
            "inputs":{"seed_accounts":[{"platform":"github","username":"sample_name"}]},
            "ground_truth":{"confirmed":[
                {"platform":"github","username":"sample_name","tier":"exact_handle"},
                {"platform":"instagram","username":"sample_name","tier":"exact_handle"},
                {"platform":"tiktok","username":"samplename","tier":"handle_variant"},
                {"platform":"vsco","username":"different","tier":"pivot_or_history"}
            ],"uncertain":[],"false_positives":[]}
        }))
        .unwrap();
        let rows = [
            json!({"profile":{"platform":"github","username":"sample_name"}}),
            json!({"profile":{"platform":"instagram","username":"sample_name"}}),
            json!({"profile":{"platform":"tiktok","username":"samplename"}}),
            json!({"profile":{"platform":"tiktok","username":"samplename"}}),
        ];
        let (exact, _) = score(&case, &rows, &TIERS[..1]).unwrap();
        let (variants, _) = score(&case, &rows, &TIERS[..2]).unwrap();
        assert_eq!(exact.eligible_confirmed, 3);
        assert_eq!(variants.eligible_confirmed, 3);
        assert_eq!(variants.confirmed_found, 2);
        assert_eq!((exact.active_found, exact.eligible_active), (1, 1));
        assert_eq!((variants.active_found, variants.eligible_active), (2, 2));
    }

    #[test]
    fn labels_and_free_text_are_absent_from_worker_request() {
        let case = Case::parse(&json!({
            "id":"fixture",
            "inputs":{"full_name":"NAME", "locations":["LOCATION"], "notes":"SECRET",
              "seed_accounts":[{"platform":"github","username":"@allowed","url":"https://github.com/allowed"}]},
            "ground_truth":{
                "confirmed":[{"platform":"x","username":"CONFIRMED","tier":"exact_handle"}],
                "uncertain":[{"platform":"reddit","username":"UNCERTAIN","tier":"pivot_or_history"}],
                "false_positives":[{"platform":"github","username":"TRAP"}]
            }
        })).unwrap();
        assert_eq!(
            serde_json::to_value(&case.request).unwrap(),
            json!({
                "usernames":["allowed"], "platforms":[], "timeout_seconds":120
            })
        );
        let rows = [
            json!({"profile":{"platform":"GitHub","username":"allowed"}}),
            json!({"profile":{"platform":"Twitter","username":"confirmed"}}),
            json!({"profile":{"platform":"Reddit","username":"uncertain"}}),
            json!({"profile":{"platform":"GitHub","username":"trap"}}),
        ];
        let (counts, report) = score(&case, &rows, &TIERS[..1]).unwrap();
        assert_eq!(counts.confirmed_found, 1);
        assert_eq!(counts.uncertain_found, 1);
        assert_eq!(counts.unexpected, 1);
        assert_eq!(counts.trap_violations, 1);
        assert_eq!(report["seed_echoes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn supplementary_seeds_preserve_denominator_and_do_not_score_known_accounts() {
        let mut cases = [Case::parse(&json!({
            "id":"fixture", "inputs":{"seed_accounts":[{"platform":"github","username":"original"}]},
            "ground_truth":{"confirmed":[
                {"platform":"github","username":"newseed","tier":"exact_handle"},
                {"platform":"reddit","username":"newseed","tier":"handle_variant"}
            ],"uncertain":[],"false_positives":[]}
        })).unwrap()];
        let manifest = json!({"cases":[{"id":"fixture","seed_accounts":[{"platform":"github","username":"newseed","source":"independent owner provided"}]}]});
        assert_eq!(add_supplemental_seeds(&mut cases, &manifest).unwrap(), 1);
        assert_eq!(
            serde_json::to_value(&cases[0].request).unwrap(),
            json!({"usernames":["newseed","original"],"platforms":[],"timeout_seconds":120})
        );
        let rows = [
            json!({"profile":{"platform":"github","username":"newseed"}}),
            json!({"profile":{"platform":"reddit","username":"newseed"}}),
        ];
        let (counts, report) = score(&cases[0], &rows, &TIERS[..2]).unwrap();
        assert_eq!(counts.eligible_confirmed, 2);
        assert_eq!(counts.confirmed_found, 1);
        assert_eq!(report["seed_echoes"].as_array().unwrap().len(), 1);
        assert_eq!(report["missed"].as_array().unwrap().len(), 1);
        assert!(
            add_supplemental_seeds(
                &mut cases,
                &json!({"cases":[{"id":"unknown","seed_accounts":[]}]})
            )
            .is_err()
        );
    }
}
