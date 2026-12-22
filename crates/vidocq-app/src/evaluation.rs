use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde_json::{Value, json};

type CheckKey = (String, String, String);

struct Summary {
    inputs: BTreeMap<String, BTreeSet<String>>,
    checks: BTreeMap<CheckKey, String>,
    elapsed: f64,
}

fn str_field<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Benchmark report is missing {key}."))
}

fn platform(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "twitter" | "x (twitter)" | "x/twitter" => "x".into(),
        "last.fm" => "lastfm".into(),
        "hacker news" => "hackernews".into(),
        value => value.to_owned(),
    }
}

fn summarize(report: &Value) -> Result<Summary, String> {
    let cases = report["cases"]
        .as_array()
        .ok_or("Benchmark cases are missing.")?;
    if cases.is_empty() {
        return Err("Benchmark has no cases.".into());
    }
    let mut inputs = BTreeMap::new();
    let mut checks = BTreeMap::new();
    let mut elapsed = 0.0;
    for case in cases {
        let id = str_field(case, "id")?;
        let planned: BTreeSet<_> = case["planned_usernames"]
            .as_array()
            .ok_or("Benchmark lacks planned usernames.")?
            .iter()
            .map(|name| {
                name.as_str()
                    .map(str::to_owned)
                    .ok_or("Invalid planned username.")
            })
            .collect::<Result<_, _>>()?;
        if inputs.insert(id.to_owned(), planned.clone()).is_some() {
            return Err("Duplicate benchmark case identifier.".into());
        }
        elapsed += case["elapsed_seconds"]
            .as_f64()
            .filter(|n| *n >= 0.0)
            .ok_or("Invalid case duration.")?;
        let checked = case["checks"]
            .as_array()
            .ok_or("Benchmark check diagnostics are missing.")?;
        let mut observed = BTreeSet::new();
        for check in checked {
            let username = str_field(check, "username")?;
            if !planned.contains(username) {
                return Err("A report contains a check for an unplanned username.".into());
            }
            observed.insert(username.to_owned());
            let key = (
                id.to_owned(),
                platform(str_field(check, "platform")?),
                username.to_owned(),
            );
            if checks
                .insert(key, str_field(check, "outcome")?.to_owned())
                .is_some()
            {
                return Err("Duplicate platform check in benchmark report.".into());
            }
        }
        if case["status"] == "complete" && observed != planned {
            return Err("A completed benchmark case is missing a planned username.".into());
        }
    }
    Ok(Summary {
        inputs,
        checks,
        elapsed,
    })
}

pub fn compare(left: &Value, right: &Value) -> Result<Value, String> {
    for field in [
        "dataset_sha256",
        "active_tiers",
        "request_timeout_seconds",
        "variant_mode",
    ] {
        if left[field].is_null() || left[field] != right[field] {
            return Err(format!(
                "Reports have different or missing {field}; comparison rejected."
            ));
        }
    }
    if left["supplemental_seed_sha256"] != right["supplemental_seed_sha256"] {
        return Err("Reports used different supplemental seed manifests.".into());
    }
    if left["engine"] == right["engine"] {
        return Err("The comparison requires two different engines.".into());
    }
    let left_summary = summarize(left)?;
    let right_summary = summarize(right)?;
    if left_summary.inputs != right_summary.inputs {
        return Err("Reports did not use identical planned usernames.".into());
    }
    let mut agreement = 0;
    let mut common = 0;
    let mut both_match = 0;
    let mut left_only = 0;
    let mut right_only = 0;
    for (key, before) in &left_summary.checks {
        if let Some(after) = right_summary.checks.get(key) {
            common += 1;
            agreement += usize::from(before == after);
            both_match += usize::from(before == "match" && after == "match");
            left_only += usize::from(before == "match" && after != "match");
            right_only += usize::from(before != "match" && after == "match");
        }
    }

    let engine = |report: &Value, summary: &Summary| -> Result<Value, String> {
        let mut outcomes = BTreeMap::new();
        for outcome in summary.checks.values() {
            // Only known outcome categories are exposed in the aggregate.
            let category = match outcome.as_str() {
                name @ ("match"
                | "not_found"
                | "blocked"
                | "rate_limited"
                | "network_error"
                | "request_timeout"
                | "unavailable"
                | "unsupported_method"
                | "authentication_required"
                | "unsupported_username"
                | "indeterminate"
                | "worker_error") => name,
                _ => "other",
            };
            *outcomes.entry(category).or_insert(0_u64) += 1;
        }
        Ok(json!({
            "engine":str_field(report,"engine")?,
            "application_version":str_field(report,"application_version")?,
            "catalog_size":report["catalog_size"],
            "checks":summary.checks.len(),
            "elapsed_seconds":summary.elapsed,
            "overall_recall":report["scores"]["overall_recall"],
            "active_recall":report["scores"]["active_recall"],
            "precision":report["scores"]["precision"],
            "trap_violations":report["counts"]["trap_violations"],
            "completed_cases":report["completed_cases"],
            "outcomes":outcomes,
            "resource_usage":report["resource_usage"]
        }))
    };
    Ok(json!({
        "left":engine(left,&left_summary)?,
        "right":engine(right,&right_summary)?,
        "shared_platform_checks":common,
        "identical_outcomes":agreement,
        "matches_by_both":both_match,
        "matches_only_left_on_shared_checks":left_only,
        "matches_only_right_on_shared_checks":right_only
    }))
}

pub fn compare_files(left: &Path, right: &Path, output: &Path) -> Result<(), String> {
    let read = |path: &Path| {
        let data = std::fs::read(path).map_err(|error| error.to_string())?;
        serde_json::from_slice::<Value>(&data).map_err(|error| error.to_string())
    };
    let comparison = compare(&read(left)?, &read(right)?)?;
    let directory = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged =
        tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    serde_json::to_writer_pretty(&mut staged, &comparison).map_err(|error| error.to_string())?;
    staged
        .persist_noclobber(output)
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(engine: &str, outcome: &str) -> Value {
        json!({"engine":engine,"application_version":"0.7.0","dataset_sha256":"synthetic",
            "active_tiers":["exact_handle"],"variant_mode":false,"request_timeout_seconds":120,
            "cases":[{"id":"private-case","planned_usernames":["private-handle"],
                "status":"complete","elapsed_seconds":1.0,"checks":[{"platform":"GitHub",
                "username":"private-handle","outcome":outcome}]}]})
    }

    #[test]
    fn equivalent_runs_compare_intersection_without_exposing_handle_or_case() {
        let result = compare(&fixture("Sherlock", "match"), &fixture("Native", "blocked")).unwrap();
        assert_eq!(result["shared_platform_checks"], 1);
        assert_eq!(result["matches_only_left_on_shared_checks"], 1);
        assert_eq!(result["identical_outcomes"], 0);
        assert!(!result.to_string().contains("private-handle"));
        assert!(!result.to_string().contains("private-case"));
    }

    #[test]
    fn rejects_changed_inputs_duplicate_checks_and_mismatched_dataset() {
        let baseline = fixture("Sherlock", "match");
        let mut candidate = fixture("Native", "match");
        candidate["cases"][0]["planned_usernames"] = json!(["other"]);
        assert!(compare(&baseline, &candidate).is_err());
        candidate = fixture("Native", "match");
        let check = candidate["cases"][0]["checks"][0].clone();
        candidate["cases"][0]["checks"]
            .as_array_mut()
            .unwrap()
            .push(check);
        assert!(compare(&baseline, &candidate).is_err());
        candidate = fixture("Native", "match");
        candidate["dataset_sha256"] = json!("changed");
        assert!(compare(&baseline, &candidate).is_err());
    }
}
