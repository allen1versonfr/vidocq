//! Runs one or more engines, combines what they report and retries checks that gave no answer.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{LazyLock, atomic::AtomicBool},
    thread,
    time::Duration,
};

use reqwest::Url;
use serde_json::{Value, json};
use vidocq_core::{SearchRequest, same_profile};

use super::{
    Engine, How, Live, SearchOutput, app_log, reliability::Calibration, search, sites, variants,
};

#[derive(Clone)]
pub struct Job {
    pub engine: Engine,
    pub request: SearchRequest,
    pub variants: variants::Mode,
    pub calibration: Option<Calibration>,
    /// The matched profile whose link led to this lookup.
    pub linked_from: Option<String>,
    /// Look at the sites in a browser window.
    pub window: bool,
}

pub struct Outcome {
    pub output: SearchOutput,
    /// Engines that could not run, with the reason.
    pub failures: Vec<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// Engines spell platforms differently ("Hacker News", "HackerNews").
fn platform_key(name: &str) -> String {
    let key: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if key == "twitter" { "x".into() } else { key }
}

pub fn account_key(value: &Value) -> (String, String) {
    let platform = text(value, "platform");
    (
        platform_key(platform),
        sites::short_name(platform, text(value, "username")).to_owned(),
    )
}

pub fn describe(check: &Value) -> &'static str {
    if check.get("reliability_reason").is_some() {
        return "The site says yes to made-up names too, so its answer means nothing";
    }
    match text(check, "outcome") {
        "window_failed" => "The browser window didn't work",
        "blocked" => "The site blocked the check or asked for a login",
        "rate_limited" => "The site said to slow down",
        "network_error" => "Could not connect",
        "request_timeout" => "The site took too long to answer",
        "unavailable" => "The site is having problems",
        "authentication_required" => "Needs an API key",
        "unsupported_username" => "This site does not allow usernames like this",
        "unsupported_method" => "The site refused this kind of check",
        "worker_error" => "The check crashed",
        "unfinished" => "The search stopped before this check",
        "engine_failed" => "The engine could not run",
        _ => "The site's answer was unclear",
    }
}

/// Notes in the log how a search went. Usernames are left out.
pub fn write_down(outcome: &Outcome, time: Duration) {
    let checks = &outcome.output.checks;
    let failed: Vec<_> = checks.iter().filter(|check| unanswered(check)).collect();
    app_log::note(format!(
        "Search done in {} s: {} checks, {} without an answer, {} found",
        time.as_secs(),
        checks.len(),
        failed.len(),
        outcome.output.rows.len()
    ));
    for check in failed.iter().take(60) {
        app_log::note(format!(
            "No answer: {} ({}), {}, code {}",
            text(check, "platform"),
            text(check, "engine"),
            text(check, "outcome"),
            check["http_status"]
        ));
    }
    for failure in &outcome.failures {
        app_log::note(format!("Engine problem: {failure}"));
    }
}

/// Sites that Sherlock is no longer asked about. Older searches can still mention them.
static REMOVED: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../workers/sherlock/removed.json"))
        .expect("bundled list of removed sites")
});

fn removed(check: &Value) -> bool {
    text(check, "engine") == Engine::Sherlock.source().name
        && REMOVED.contains(text(check, "platform"))
}

pub fn unanswered(check: &Value) -> bool {
    !matches!(text(check, "outcome"), "match" | "not_found")
}

/// Whether a visit in a browser window could give an answer.
pub fn window_helps(check: &Value) -> bool {
    text(check, "engine") == Engine::Native.source().name
        && matches!(
            text(check, "outcome"),
            "blocked" | "indeterminate" | "window_failed"
        )
        && check.get("reliability_reason").is_none()
        && crate::sites::find(text(check, "platform")).is_some_and(|site| site.windowed())
}

/// The profile page of a check, for the user to look at. Only known for sites in Vidocq's list.
pub fn page_to_open(check: &Value) -> Option<String> {
    let site = crate::sites::find(text(check, "platform"))?;
    let username = site.full_name(text(check, "username"));
    site.valid(&username).then(|| site.profile(&username))
}

/// Whether asking again could give a different answer.
pub fn retryable(check: &Value) -> bool {
    unanswered(check)
        && !removed(check)
        && !matches!(
            text(check, "outcome"),
            "authentication_required" | "unsupported_username" | "unsupported_method"
        )
}

pub fn planned_checks(job: &Job) -> usize {
    variants::plan(&job.request.usernames, job.variants)
        .usernames
        .len()
        * job.request.platforms.len()
}

/// Tagged placeholders for the checks a stopped search never got to.
pub fn unfinished_checks(job: &Job, checks: &[Value]) -> Vec<Value> {
    let engine = job.engine.source().name;
    let own: Vec<_> = checks
        .iter()
        .filter(|check| text(check, "engine") == engine)
        .cloned()
        .collect();
    let mut missing = missing_checks(job, &own, "unfinished");
    for check in &mut missing {
        check["engine"] = json!(engine);
    }
    missing
}

/// Placeholder checks for everything the job planned but never reported.
fn missing_checks(job: &Job, checks: &[Value], outcome: &str) -> Vec<Value> {
    let done: BTreeSet<_> = checks.iter().map(account_key).collect();
    let plan = variants::plan(&job.request.usernames, job.variants);
    let mut missing = Vec::new();
    for username in &plan.usernames {
        for platform in &job.request.platforms {
            let mut check = json!({"platform":platform,"username":username,"outcome":outcome,"http_status":null});
            if done.contains(&account_key(&check)) {
                continue;
            }
            let seeds = plan.variants.get(&username.to_ascii_lowercase());
            check["discovery_method"] = json!(if seeds.is_some() {
                "handle_variant"
            } else {
                "exact_handle"
            });
            if let Some(seeds) = seeds {
                check["derived_from"] = json!(seeds);
            }
            missing.push(check);
        }
    }
    missing
}

fn run_job(
    job: &Job,
    cancel: &AtomicBool,
    fixture: bool,
    live: Live,
) -> Result<(SearchOutput, Option<String>), String> {
    let how = match (fixture, job.window) {
        (true, _) => How::Fixture,
        (false, true) => How::Window,
        (false, false) => How::Normal,
    };
    let result = search(
        job.engine,
        &job.request,
        cancel,
        how,
        job.variants,
        job.calibration.as_ref(),
        &|mut output| {
            annotate(job, &mut output);
            live(output);
        },
    );
    let (mut output, failure) = match result {
        Ok(mut output) => {
            let missing = missing_checks(job, &output.checks, "unfinished");
            output.checks.extend(missing);
            (output, None)
        }
        Err(error) if error == "Search cancelled." => return Err(error),
        Err(error) => {
            let checks = missing_checks(job, &[], "engine_failed");
            let output = SearchOutput {
                rows: Vec::new(),
                unavailable: checks.len() as u64,
                unfinished: 0,
                timed_out: false,
                checks,
            };
            (output, Some(format!("{}: {error}", job.engine.name())))
        }
    };
    annotate(job, &mut output);
    Ok((output, failure))
}

/// Adds the engine to each check and, to each match, when and how it was found.
fn annotate(job: &Job, output: &mut SearchOutput) {
    for check in &mut output.checks {
        check["engine"] = json!(job.engine.source().name);
    }
    if let Some(source) = &job.linked_from {
        for item in output.checks.iter_mut().chain(&mut output.rows) {
            item["discovery_method"] = json!("linked_profile");
            item["derived_from"] = json!([source]);
        }
    }
    let matched: BTreeMap<_, _> = output
        .checks
        .iter()
        .filter(|check| check["outcome"] == "match")
        .map(|check| (account_key(check), check))
        .collect();
    for row in &mut output.rows {
        let Some(check) = matched.get(&account_key(&row["profile"])) else {
            continue;
        };
        row["evidence"] = json!([{
            "engine":check["engine"], "engine_version":job.engine.version(),
            "checked_at":check["checked_at"], "source_url":check["source_url"],
            "http_status":check["http_status"], "control":check["control"]
        }]);
        if let Some(method) = check.get("method") {
            row["evidence"][0]["method"] = method.clone();
        }
        if let Some(proof) = row["profile"]
            .as_object_mut()
            .and_then(|p| p.remove("proof"))
        {
            row["evidence"][0]["proof"] = proof;
        }
    }
}

/// Engines run side by side; jobs for the same engine run one after another.
pub fn run(
    jobs: &[Job],
    cancel: &AtomicBool,
    fixture: bool,
    live: Live,
) -> Result<Outcome, String> {
    let engines = [Engine::Native, Engine::Supplemental, Engine::Sherlock];
    let results = thread::scope(|scope| {
        let handles: Vec<_> = engines
            .into_iter()
            .map(|engine| {
                scope.spawn(move || {
                    jobs.iter()
                        .filter(|job| job.engine == engine)
                        .map(|job| run_job(job, cancel, fixture, live))
                        .collect::<Result<Vec<_>, _>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| "Search task ended unexpectedly.".to_owned())?
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let mut combined = SearchOutput {
        rows: Vec::new(),
        unavailable: 0,
        unfinished: 0,
        timed_out: false,
        checks: Vec::new(),
    };
    let mut failures = Vec::new();
    for (output, failure) in results.into_iter().flatten() {
        merge_rows(&mut combined.rows, output.rows);
        combined.unavailable += output.unavailable;
        combined.unfinished += output.unfinished;
        combined.timed_out |= output.timed_out;
        combined.checks.extend(output.checks);
        failures.extend(failure);
    }
    if !jobs.is_empty() && failures.len() == jobs.len() {
        failures.dedup();
        return Err(failures.join(" · "));
    }
    failures.dedup();
    mark_disputes(&mut combined.rows, &combined.checks);
    Ok(Outcome {
        output: combined,
        failures,
    })
}

pub fn same_account(first: &Value, second: &Value) -> bool {
    let (first, second) = (&first["profile"], &second["profile"]);
    account_key(first) == account_key(second)
        || matches!(
            (Url::parse(text(first, "url")), Url::parse(text(second, "url"))),
            (Ok(first), Ok(second)) if same_profile(&first, &second)
        )
}

fn append(target: &mut Value, incoming: &Value) {
    let Some(incoming) = incoming.as_array() else {
        return;
    };
    if !target.is_array() {
        *target = json!([]);
    }
    let target = target.as_array_mut().unwrap();
    for item in incoming {
        if !target.contains(item) {
            target.push(item.clone());
        }
    }
}

/// Adds rows, folding reports of the same account into one row that lists every engine.
pub fn merge_rows(rows: &mut Vec<Value>, incoming: Vec<Value>) {
    for row in incoming {
        let Some(existing) = rows
            .iter_mut()
            .find(|existing| same_account(existing, &row))
        else {
            rows.push(row);
            continue;
        };
        append(&mut existing["sources"], &row["sources"]);
        append(&mut existing["evidence"], &row["evidence"]);
        for field in ["details", "picture"] {
            if existing["profile"].get(field).is_none()
                && let Some(value) = row["profile"].get(field)
            {
                existing["profile"][field] = value.clone();
            }
        }
    }
}

/// Records which engines looked at a matched account and reported that it does not exist.
fn mark_disputes(rows: &mut [Value], checks: &[Value]) {
    let mut absent = BTreeMap::<_, BTreeSet<&str>>::new();
    for check in checks {
        if check["outcome"] == "not_found" {
            absent
                .entry(account_key(check))
                .or_default()
                .insert(text(check, "engine"));
        }
    }
    for row in rows {
        match absent.get(&account_key(&row["profile"])) {
            Some(engines) => row["disputed_by"] = json!(engines),
            None => {
                if let Some(row) = row.as_object_mut() {
                    row.remove("disputed_by");
                }
            }
        }
    }
}

/// Jobs for the checks that are worth repeating.
pub fn retry_jobs(
    checks: &[Value],
    timeout_seconds: u32,
    calibration: Option<&Calibration>,
) -> Vec<Job> {
    jobs_for(checks, retryable, timeout_seconds, calibration)
}

/// Jobs that ask everything a finished search asked, to see what changed since.
pub fn repeat_jobs(
    checks: &[Value],
    timeout_seconds: u32,
    calibration: Option<&Calibration>,
) -> Vec<Job> {
    jobs_for(checks, |_| true, timeout_seconds, calibration)
}

/// Repeated names keep the record of how they were first produced.
pub fn copy_origins(output: &mut SearchOutput, previous: &[Value]) {
    let origins: BTreeMap<_, _> = previous
        .iter()
        .map(|check| (account_key(check), check))
        .collect();
    let copy = |key: (String, String), target: &mut Value| {
        for field in ["discovery_method", "derived_from"] {
            if let Some(value) = origins.get(&key).and_then(|check| check.get(field)) {
                target[field] = value.clone();
            }
        }
    };
    for check in &mut output.checks {
        copy(account_key(check), check);
    }
    for row in &mut output.rows {
        copy(account_key(&row["profile"]), row);
    }
}

/// One job per engine and platform set, covering exactly the wanted checks.
fn jobs_for(
    checks: &[Value],
    wanted: fn(&Value) -> bool,
    timeout_seconds: u32,
    calibration: Option<&Calibration>,
) -> Vec<Job> {
    let mut jobs = Vec::new();
    for engine in [Engine::Native, Engine::Supplemental, Engine::Sherlock] {
        let name = engine.source().name;
        let mut by_username = BTreeMap::<&str, BTreeSet<&str>>::new();
        for check in checks {
            if text(check, "engine") == name && wanted(check) && !removed(check) {
                by_username
                    .entry(text(check, "username"))
                    .or_default()
                    .insert(text(check, "platform"));
            }
        }
        let mut by_platforms = BTreeMap::<BTreeSet<&str>, Vec<String>>::new();
        for (username, platforms) in by_username {
            by_platforms
                .entry(platforms)
                .or_default()
                .push(username.to_owned());
        }
        for (platforms, usernames) in by_platforms {
            jobs.push(Job {
                engine,
                request: SearchRequest {
                    usernames,
                    platforms: platforms.into_iter().map(str::to_owned).collect(),
                    timeout_seconds,
                },
                variants: variants::Mode::Off,
                calibration: calibration.filter(|_| engine == Engine::Sherlock).cloned(),
                linked_from: None,
                window: false,
            });
        }
    }
    jobs
}

/// Replaces repeated checks with their new answers and adds any newly found accounts.
pub fn apply_retry(rows: &mut Vec<Value>, checks: &mut Vec<Value>, output: SearchOutput) {
    let key = |check: &Value| (text(check, "engine").to_owned(), account_key(check));
    let mut positions: BTreeMap<_, _> = checks
        .iter()
        .enumerate()
        .map(|(index, check)| (key(check), index))
        .collect();
    let mut origin = BTreeMap::new();
    for mut check in output.checks {
        if let Some(&index) = positions.get(&key(&check)) {
            // The retry asked for this exact name, so restore how the name was first produced.
            for field in ["discovery_method", "derived_from"] {
                if let Some(value) = checks[index].get(field) {
                    check[field] = value.clone();
                }
            }
            origin.insert(account_key(&check), check.clone());
            checks[index] = check;
        } else {
            positions.insert(key(&check), checks.len());
            checks.push(check);
        }
    }
    let mut found = output.rows;
    for row in &mut found {
        if let Some(check) = origin.get(&account_key(&row["profile"])) {
            for field in ["discovery_method", "derived_from"] {
                if let Some(value) = check.get(field) {
                    row[field] = value.clone();
                }
            }
        }
    }
    merge_rows(rows, found);
    mark_disputes(rows, checks);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(platform: &str, url: &str, engine: &str) -> Value {
        json!({"profile":{"platform":platform,"username":"fixture","url":url},
            "identity_status":"unverified","discovery_method":"exact_handle",
            "sources":[{"name":engine,"version":"1"}],"evidence":[{"engine":engine}]})
    }

    fn check(engine: &str, platform: &str, username: &str, outcome: &str) -> Value {
        json!({"engine":engine,"platform":platform,"username":username,"outcome":outcome})
    }

    fn output(rows: Vec<Value>, checks: Vec<Value>) -> SearchOutput {
        SearchOutput {
            rows,
            unavailable: 0,
            unfinished: 0,
            timed_out: false,
            checks,
        }
    }

    #[test]
    fn engines_reporting_one_account_share_a_row() {
        let mut first = row("x", "https://x.com/fixture", "native");
        first["review"] = json!({"label":"likely"});
        let mut rows = vec![first];
        let mut other = row("x", "https://twitter.com/fixture", "sherlock");
        other["profile"]["details"] = json!({"bio":"hello"});
        merge_rows(
            &mut rows,
            vec![
                other,
                row(
                    "wikipedia",
                    "https://example.org/Special:User/fixture",
                    "sherlock",
                ),
            ],
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["sources"].as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["evidence"].as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["profile"]["details"]["bio"], "hello");
        assert_eq!(rows[0]["review"]["label"], "likely");
        // The same platform and name is one account even when the engines link to different pages.
        merge_rows(
            &mut rows,
            vec![row(
                "Wikipedia",
                "https://example.org/User:fixture",
                "native",
            )],
        );
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn retry_covers_only_repeatable_failures_and_groups_them() {
        let checks = [
            check("native", "GitHub", "a", "rate_limited"),
            check("native", "GitHub", "b", "blocked"),
            check("native", "GitLab", "b", "not_found"),
            check("native", "Steam", "a", "authentication_required"),
            check("sherlock", "GitLab", "a", "unfinished"),
            check("sherlock", "Reddit", "a", "unfinished"),
        ];
        let jobs = retry_jobs(&checks, 5, None);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].request.usernames, ["a", "b"]);
        assert_eq!(jobs[0].request.platforms, ["GitHub"]);
        assert!(jobs[1].engine == Engine::Sherlock);
        assert_eq!(jobs[1].request.platforms, ["GitLab"]);
        // Sherlock's check of Reddit was removed, Vidocq's own was not.
        let sherlock = [check("sherlock", "Reddit", "a", "match")];
        assert!(repeat_jobs(&sherlock, 5, None).is_empty());
        let native = [check("native", "Reddit", "a", "match")];
        assert_eq!(repeat_jobs(&native, 5, None).len(), 1);
    }

    #[test]
    fn one_failed_site_can_be_retried_and_opened() {
        let failed = check("native", "GitHub", "fixture", "request_timeout");
        let jobs = retry_jobs(std::slice::from_ref(&failed), 5, None);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].request.platforms, ["GitHub"]);
        assert_eq!(describe(&failed), "The site took too long to answer");
        assert_eq!(page_to_open(&failed).unwrap(), "https://github.com/fixture");
        let unknown = check("sherlock", "Not a platform", "fixture", "blocked");
        assert_eq!(page_to_open(&unknown), None);
        let dots = check("native", "GitHub", "..", "blocked");
        assert_eq!(page_to_open(&dots), None);
    }

    #[test]
    fn retry_replaces_answers_and_keeps_variant_origin() {
        let mut rows = Vec::new();
        let mut blocked = check("native", "X", "fixture", "blocked");
        blocked["discovery_method"] = json!("handle_variant");
        blocked["derived_from"] = json!(["fix.ture"]);
        let mut checks = vec![blocked, check("native", "GitHub", "fixture", "not_found")];
        let mut answered = check("native", "X", "fixture", "match");
        answered["discovery_method"] = json!("exact_handle");
        apply_retry(
            &mut rows,
            &mut checks,
            output(
                vec![row("x", "https://x.com/fixture", "native")],
                vec![answered],
            ),
        );
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0]["outcome"], "match");
        assert_eq!(checks[0]["derived_from"], json!(["fix.ture"]));
        assert_eq!(rows[0]["discovery_method"], "handle_variant");
        assert_eq!(rows[0]["derived_from"], json!(["fix.ture"]));
    }

    #[test]
    fn disagreement_between_engines_is_recorded() {
        let mut rows = vec![row(
            "hackernews",
            "https://news.example/fixture",
            "sherlock",
        )];
        let checks = [check("native", "Hacker News", "fixture", "not_found")];
        mark_disputes(&mut rows, &checks);
        assert_eq!(rows[0]["disputed_by"], json!(["native"]));
        mark_disputes(&mut rows, &[]);
        assert!(rows[0].get("disputed_by").is_none());
    }

    #[test]
    fn a_failed_engine_leaves_visible_retryable_checks() {
        let job = Job {
            engine: Engine::Native,
            request: SearchRequest {
                usernames: vec!["fixture".into()],
                platforms: vec!["Not a platform".into()],
                timeout_seconds: 2,
            },
            variants: variants::Mode::Off,
            calibration: None,
            linked_from: None,
            window: false,
        };
        let cancel = AtomicBool::new(false);
        let (output, failure) = run_job(&job, &cancel, false, &|_| {}).unwrap();
        assert!(failure.unwrap().starts_with("Native Rust: "));
        assert_eq!(output.checks[0]["outcome"], "engine_failed");
        assert!(retryable(&output.checks[0]));
        assert_eq!(planned_checks(&job), 1);
        assert_eq!(unfinished_checks(&job, &[])[0]["outcome"], "unfinished");
        assert!(unfinished_checks(&job, &output.checks).is_empty());
        assert!(run(&[job], &cancel, false, &|_| {}).is_err());
    }
}
