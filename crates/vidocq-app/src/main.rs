#![windows_subsystem = "windows"]

mod account_evidence;
mod address;
mod association;
mod benchmark;
mod clock;
mod dashboard;
mod diagnostics;
mod directory;
mod document_check;
mod evaluation;
mod export;
mod fixture_feedback;
mod fixture_runner;
mod history;
mod investigation;
mod leads;
mod native;
mod offline_sources;
mod phone;
mod platforms;
mod profile_details;
mod reliability;
mod results;
mod sites;
mod supplied_evidence;
mod updater;
mod variants;
mod worker;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use rusqlite::Connection;
use serde_json::{Value, json};
use vidocq_core::{
    EngineSource, ProfileMatch, SearchRequest, normalize_discoveries, normalize_username,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Engine {
    Sherlock,
    Native,
    Supplemental,
}

impl Engine {
    fn name(self) -> &'static str {
        match self {
            Self::Sherlock => "Sherlock",
            Self::Native => "Native Rust",
            Self::Supplemental => "Supplemental API",
        }
    }

    fn version(self) -> &'static str {
        match self {
            Self::Sherlock => "0.16.2",
            Self::Native | Self::Supplemental => env!("CARGO_PKG_VERSION"),
        }
    }

    fn source(self) -> EngineSource {
        EngineSource {
            name: match self {
                Self::Sherlock => "sherlock",
                Self::Native => "native",
                Self::Supplemental => "supplemental_api",
            }
            .into(),
            version: self.version().into(),
        }
    }

    fn health(self, cancel: &AtomicBool) -> Result<Value, String> {
        match self {
            Self::Sherlock => worker::run(json!({"health":true}), cancel, Duration::from_secs(45)),
            Self::Native => Ok(native::health()),
            Self::Supplemental => Ok(native::supplemental_health()),
        }
    }
}

/// Receives the results of a search piece by piece.
type Live<'a> = &'a (dyn Fn(SearchOutput) + Sync);

struct SearchOutput {
    rows: Vec<Value>,
    unavailable: u64,
    unfinished: u64,
    timed_out: bool,
    checks: Vec<Value>,
}

fn search(
    engine: Engine,
    request: &SearchRequest,
    cancel: &AtomicBool,
    fixture: bool,
    variant_mode: variants::Mode,
    calibration: Option<&reliability::Calibration>,
    live: Live,
) -> Result<SearchOutput, String> {
    let plan = variants::plan(&request.usernames, variant_mode);
    let mut query = request.clone();
    query.usernames = plan.usernames.clone();
    let emit = |check: &Value, profile: Option<&Value>| {
        let profiles: Vec<_> = profile.into_iter().collect();
        let reply = json!({"profiles":profiles,"checks":[check],"unavailable":0});
        if let Ok(output) = finish_reply(engine, &plan, calibration, reply) {
            live(output);
        }
    };
    let reply = match engine {
        Engine::Sherlock => {
            let mut input = serde_json::to_value(&query).map_err(|error| error.to_string())?;
            input["fixture"] = json!(fixture);
            input["stream"] = json!(true);
            let budget = Duration::from_secs(
                30 + u64::from(request.timeout_seconds) * query.usernames.len() as u64,
            );
            worker::run_streaming(input, cancel, budget, &emit)?
        }
        Engine::Native => native::search(&query, cancel, &emit)?,
        Engine::Supplemental => native::supplemental_search(&query, cancel, &emit)?,
    };
    finish_reply(engine, &plan, calibration, reply)
}

fn finish_reply(
    engine: Engine,
    plan: &variants::HandlePlan,
    calibration: Option<&reliability::Calibration>,
    mut reply: Value,
) -> Result<SearchOutput, String> {
    if let Some(calibration) = calibration {
        if engine != Engine::Sherlock {
            return Err("Calibration applies to Sherlock only.".into());
        }
        calibration.apply(&mut reply)?;
    }
    let profiles: Vec<ProfileMatch> =
        serde_json::from_value(reply["profiles"].take()).map_err(|error| error.to_string())?;
    let source = engine.source();
    let results = normalize_discoveries(
        profiles
            .into_iter()
            .map(|profile| (profile, source.clone())),
        &[],
    );
    let rows = serde_json::to_value(results).map_err(|error| error.to_string())?;
    let Value::Array(mut rows) = rows else {
        return Err("Invalid results.".into());
    };
    let unavailable = reply["unavailable"]
        .as_u64()
        .ok_or("Missing engine availability count.")?;
    let Value::Array(mut checks) = reply["checks"].take() else {
        return Err("Invalid engine check diagnostics.".into());
    };
    for row in &mut rows {
        let username = row["profile"]["username"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(seeds) = plan.variants.get(&username) {
            row["discovery_method"] = json!("handle_variant");
            row["derived_from"] = json!(seeds);
        } else {
            row["discovery_method"] = json!("exact_handle");
        }
    }
    for check in &mut checks {
        let username = check["username"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(seeds) = plan.variants.get(&username) {
            check["discovery_method"] = json!("handle_variant");
            check["derived_from"] = json!(seeds);
        } else {
            check["discovery_method"] = json!("exact_handle");
        }
    }
    Ok(SearchOutput {
        rows,
        unavailable,
        unfinished: reply["unfinished_checks"].as_u64().unwrap_or_default(),
        timed_out: reply["timed_out"] == true,
        checks,
    })
}

fn smoke(report: &Path) -> Result<(), String> {
    let resources = diagnostics::ResourceSampler::new();
    let stop = AtomicBool::new(false);
    let health = worker::run(json!({"health": true}), &stop, Duration::from_secs(45))?;
    if health["version"] != "0.16.2"
        || !health["platforms"]
            .as_array()
            .is_some_and(|sites| sites.len() > 100)
    {
        return Err("Bundled engine failed the catalog check.".into());
    }
    platforms::verify_catalogs(&health)?;
    let request = SearchRequest {
        usernames: vec!["vidocqfixture".into()],
        platforms: vec!["GitHub".into()],
        timeout_seconds: 5,
    };
    let SearchOutput {
        rows, unavailable, ..
    } = search(
        Engine::Sherlock,
        &request,
        &stop,
        true,
        variants::Mode::Off,
        None,
        &|_| {},
    )?;
    if rows.len() != 1
        || rows[0]["profile"]["url"] != "https://www.github.com/vidocqfixture"
        || rows[0]["identity_status"] != "unverified"
        || unavailable != 0
    {
        return Err(format!("Unexpected offline results: {rows:?}"));
    }
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = temp.path().join("smoke.sqlite");
    let db = history::open(&path).map_err(|error| error.to_string())?;
    let encoded = json!(rows).to_string();
    history::save(&db, "vidocqfixture", &encoded, "[]").map_err(|error| error.to_string())?;
    drop(db);
    let mut db = history::open(&path).map_err(|error| error.to_string())?;
    let records = history::list(&db).map_err(|error| error.to_string())?;
    if records.len() != 1 || records[0].results != encoded {
        return Err("SQLite persistence check failed.".into());
    }
    let backup = temp.path().join("backup.sqlite");
    history::backup(&db, &backup)?;
    history::delete(&db, records[0].id).map_err(|error| error.to_string())?;
    if !history::list(&db)
        .map_err(|error| error.to_string())?
        .is_empty()
    {
        return Err("SQLite deletion check failed.".into());
    }
    let recovery = temp.path().join("recovery.sqlite");
    if history::restore(&mut db, &backup, &recovery)? != 1
        || history::list(&db).map_err(|error| error.to_string())? != records
    {
        return Err("SQLite backup/restore check failed.".into());
    }
    let csv = temp.path().join("results.csv");
    export::write(&csv, &rows, true).map_err(|error| error.to_string())?;
    if !std::fs::read_to_string(&csv)
        .map_err(|error| error.to_string())?
        .contains("vidocqfixture")
    {
        return Err("CSV export check failed.".into());
    }
    let job = investigation::Job {
        engine: Engine::Sherlock,
        request: request.clone(),
        variants: variants::Mode::Off,
        calibration: None,
        linked_from: None,
    };
    let combined = investigation::run(&[job], &stop, true, &|_| {})?.output;
    if combined.rows.len() != 1
        || combined.checks.len() != 1
        || combined.checks[0]["engine"] != "sherlock"
        || combined.rows[0]["evidence"][0]["checked_at"]
            .as_str()
            .is_none_or(|time| time.len() != 20)
    {
        return Err("Combined search did not record when its match was found.".into());
    }
    let variant_request = SearchRequest {
        usernames: vec!["sample.name42".into()],
        platforms: vec!["GitHub".into()],
        timeout_seconds: 5,
    };
    let variant = search(
        Engine::Sherlock,
        &variant_request,
        &stop,
        true,
        variants::Mode::Conservative,
        None,
        &|_| {},
    )?;
    if !variant.rows.iter().any(|row| {
        row["profile"]["username"] == "samplename42"
            && row["discovery_method"] == "handle_variant"
            && row["derived_from"] == json!(["sample.name42"])
            && row["identity_status"] == "unverified"
    }) {
        return Err("The variant pipeline did not preserve its seed provenance.".into());
    }
    let expanded_request = SearchRequest {
        usernames: vec!["CamelCase".into()],
        platforms: vec!["GitHub".into()],
        timeout_seconds: 5,
    };
    let expanded = search(
        Engine::Sherlock,
        &expanded_request,
        &stop,
        true,
        variants::Mode::Expanded,
        None,
        &|_| {},
    )?;
    if !expanded.rows.iter().any(|row| {
        row["profile"]["username"] == "Camel-Case"
            && row["discovery_method"] == "handle_variant"
            && row["derived_from"] == json!(["CamelCase"])
    }) {
        return Err("Expanded variant discovery failed its offline check.".into());
    }
    let partial = worker::run(
        json!({
            "usernames":["vidocqfixture"], "platforms":["GitHub","Reddit"],
            "timeout_seconds":30, "fixture":true, "fixture_stall":true, "stream":true
        }),
        &stop,
        Duration::from_secs(12),
    )?;
    if partial["timed_out"] != true
        || partial["unfinished_checks"] != 1
        || partial["checks"].as_array().map(Vec::len) != Some(1)
        || partial["profiles"].as_array().map(Vec::len) != Some(1)
        || partial["profiles"][0]["platform"] != "GitHub"
    {
        return Err(format!(
            "Timeout failed to retain the completed check: {partial}"
        ));
    }
    stop.store(true, Ordering::Relaxed);
    if worker::run(json!({"health": true}), &stop, Duration::from_secs(10)).is_ok() {
        return Err("Worker cancellation check failed.".into());
    }
    let usage = resources.report();
    if usage["sampled"] != true || usage["peak_resident_bytes"].as_u64().unwrap_or(0) == 0 {
        return Err("Resource sampling did not find the running Vidocq process.".into());
    }
    std::fs::write(report, json!({"resources":usage,"status":"passed","worker":health["version"],"checks":["bundled catalog","platform checkbox catalogs","offline Sherlock search","dated match evidence","normalization","variant provenance","expanded variants","SQLite save/reopen/delete","SQLite backup/restore","CSV export","partial timeout retention","cancellation","resource sampling"]}).to_string())
        .map_err(|error| error.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Search,
    Results,
    History,
    Benchmarks,
    TestRunner,
    Settings,
    Diagnostics,
    Directory,
    AccountEvidence,
    ProfileLinks,
    Affiliations,
    Phone,
    Address,
    Association,
}

enum Message {
    /// Finished checks while the search is still running.
    Progress(SearchOutput),
    Done(Result<investigation::Outcome, String>),
}

/// Where the answers of a task belong.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    NewSearch,
    /// Adds to a search already on record: a retry or a followed link.
    Existing(Option<i64>),
}

struct Task {
    started: Instant,
    engine: String,
    query: String,
    target: Target,
    jobs: Vec<investigation::Job>,
    planned: usize,
    done: usize,
    cancel: Arc<AtomicBool>,
    message: mpsc::Receiver<Message>,
    thread: thread::JoinHandle<()>,
}

struct App {
    page: Page,
    names: String,
    engine: Engine,
    also_sherlock: bool,
    include_variants: bool,
    expanded_variants: bool,
    typo_variants: bool,
    calibration_path: String,
    platforms: platforms::PlatformPicker,
    timeout: u32,
    task: Option<Task>,
    results: results::ResultsPanel,
    db: Option<Connection>,
    status: String,
    backup_path: String,
    restore_path: String,
    restore_confirmed: bool,
    dashboard: dashboard::Dashboard,
    fixture_runner: fixture_runner::FixturePanel,
    directory: directory::DirectoryPanel,
    account_evidence: account_evidence::AccountEvidencePanel,
    profile_links: supplied_evidence::ProfileLinkPanel,
    affiliations: supplied_evidence::AffiliationPanel,
    phone: phone::PhonePanel,
    address: address::AddressPanel,
    association: association::AssociationPanel,
    updates: updater::UpdatePanel,
    diagnostics: diagnostics::Diagnostics,
}

impl App {
    fn new(report_folder: Option<std::path::PathBuf>) -> Self {
        let db = (|| -> Result<Connection, String> {
            let dir = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable.")?;
            let dir = std::path::PathBuf::from(dir).join("Vidocq");
            std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
            history::open(&dir.join("history.sqlite")).map_err(|error| error.to_string())
        })();
        let status = db.as_ref().err().cloned().unwrap_or_default();
        let page = if report_folder.is_some() {
            Page::Benchmarks
        } else {
            Page::Search
        };
        let report_folder = report_folder.unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("Vidocq")
                .join("benchmarks")
        });
        Self {
            page,
            names: String::new(),
            engine: Engine::Native,
            also_sherlock: false,
            include_variants: false,
            expanded_variants: false,
            typo_variants: false,
            calibration_path: String::new(),
            platforms: platforms::PlatformPicker::new(),
            timeout: 10,
            task: None,
            results: results::ResultsPanel::default(),
            db: db.ok(),
            status,
            backup_path: String::new(),
            restore_path: String::new(),
            restore_confirmed: false,
            dashboard: dashboard::Dashboard::new(report_folder.clone()),
            fixture_runner: fixture_runner::FixturePanel::default(),
            directory: directory::DirectoryPanel::default(),
            account_evidence: account_evidence::AccountEvidencePanel::default(),
            profile_links: supplied_evidence::ProfileLinkPanel::default(),
            affiliations: supplied_evidence::AffiliationPanel::default(),
            phone: phone::PhonePanel::default(),
            address: address::AddressPanel::default(),
            association: association::AssociationPanel::default(),
            updates: updater::UpdatePanel::default(),
            diagnostics: diagnostics::Diagnostics::new(report_folder),
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        let mut usernames: Vec<_> = self
            .names
            .split([',', '\n'])
            .map(normalize_username)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        usernames.sort();
        usernames.dedup();
        if usernames.is_empty()
            || usernames.len() > 20
            || usernames
                .iter()
                .any(|name| name.len() > 100 || name.chars().any(char::is_control))
        {
            self.status = "Enter 1–20 valid usernames of up to 100 bytes each.".into();
            return;
        }
        let engines = self.engines();
        if engines
            .iter()
            .any(|&engine| self.platforms.selected(engine).is_empty())
        {
            self.status = "Select at least one supported platform for each engine.".into();
            return;
        }
        let calibration = match self.calibration(&engines) {
            Ok(calibration) => calibration,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let jobs = engines
            .into_iter()
            .map(|engine| investigation::Job {
                engine,
                request: SearchRequest {
                    usernames: usernames.clone(),
                    platforms: self.platforms.selected(engine),
                    timeout_seconds: self.timeout,
                },
                variants: if !self.include_variants {
                    variants::Mode::Off
                } else if self.expanded_variants && self.typo_variants && engine != Engine::Sherlock
                {
                    variants::Mode::Typo
                } else if self.expanded_variants {
                    variants::Mode::Expanded
                } else {
                    variants::Mode::Conservative
                },

                calibration: calibration.clone().filter(|_| engine == Engine::Sherlock),
                linked_from: None,
            })
            .collect();
        if let Err(error) = self.results.begin(self.db.as_ref()) {
            self.status = error;
        }
        self.page = Page::Results;
        self.launch(ctx, jobs, usernames.join(", "), Target::NewSearch);
    }

    fn engines(&self) -> Vec<Engine> {
        if self.engine == Engine::Native && self.also_sherlock {
            vec![Engine::Native, Engine::Sherlock]
        } else {
            vec![self.engine]
        }
    }

    fn calibration(&self, engines: &[Engine]) -> Result<Option<reliability::Calibration>, String> {
        let path = self.calibration_path.trim();
        if path.is_empty() || !engines.contains(&Engine::Sherlock) {
            return Ok(None);
        }
        reliability::Calibration::load(Path::new(path)).map(Some)
    }

    fn retry(&mut self, ctx: &egui::Context) {
        let engines: Vec<_> = investigation::retry_jobs(self.results.checks(), self.timeout, None)
            .iter()
            .map(|job| job.engine)
            .collect();
        match self.calibration(&engines) {
            Ok(calibration) => {
                let jobs = investigation::retry_jobs(
                    self.results.checks(),
                    self.timeout,
                    calibration.as_ref(),
                );
                let record = self.results.record();
                self.launch(ctx, jobs, String::new(), Target::Existing(record));
            }
            Err(error) => self.status = error,
        }
    }

    /// Looks up one account that a matched profile links to.
    fn follow(&mut self, ctx: &egui::Context, lead: leads::Lead) {
        let job = investigation::Job {
            engine: Engine::Native,
            request: SearchRequest {
                usernames: vec![lead.username],
                platforms: vec![lead.platform],
                timeout_seconds: self.timeout,
            },
            variants: variants::Mode::Off,
            calibration: None,
            linked_from: Some(lead.source),
        };
        let record = self.results.record();
        self.launch(ctx, vec![job], String::new(), Target::Existing(record));
    }

    fn launch(
        &mut self,
        ctx: &egui::Context,
        jobs: Vec<investigation::Job>,
        query: String,
        target: Target,
    ) {
        let mut names: Vec<_> = jobs.iter().map(|job| job.engine.name()).collect();
        names.dedup();
        let engine = names.join(" + ");
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let (sender, message) = mpsc::channel();
        let repaint = ctx.clone();
        let planned = jobs.iter().map(investigation::planned_checks).sum();
        let thread_jobs = jobs.clone();
        let thread = thread::spawn(move || {
            let result = investigation::run(&thread_jobs, &thread_cancel, false, &|output| {
                let _ = sender.send(Message::Progress(output));
                repaint.request_repaint();
            });
            let _ = sender.send(Message::Done(result));
            repaint.request_repaint();
        });
        self.task = Some(Task {
            started: Instant::now(),
            engine,
            query,
            target,
            jobs,
            planned,
            done: 0,
            cancel,
            message,
            thread,
        });
        self.status.clear();
    }

    fn receive(&mut self) {
        let Some(task) = &mut self.task else {
            return;
        };
        let result = loop {
            match task.message.try_recv() {
                Ok(Message::Progress(output)) => {
                    task.done += output.checks.len();
                    if task.target == Target::NewSearch {
                        self.results.progress(output);
                    }
                }
                Ok(Message::Done(result)) => break result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    break Err("Search task ended unexpectedly.".into());
                }
            }
        };
        let task = self.task.take().unwrap();
        let _ = task.thread.join();
        self.diagnostics.record(
            &task.engine,
            task.started.elapsed(),
            result
                .as_ref()
                .map(|outcome| &outcome.output)
                .map_err(String::as_str),
        );
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                self.status = error;
                if task.target == Target::NewSearch {
                    // Keep what was already found, and list the rest as not checked.
                    match self
                        .results
                        .keep_partial(self.db.as_ref(), &task.query, &task.jobs)
                    {
                        Ok(true) => self.status.push_str(" Finished checks were kept."),
                        Ok(false) => {}
                        Err(error) => self.status.push_str(&format!(" · {error}")),
                    }
                }
                return;
            }
        };
        let (timed_out, unfinished) = (outcome.output.timed_out, outcome.output.unfinished);
        let shown = match task.target {
            Target::Existing(record) => {
                self.results
                    .finish_retry(self.db.as_ref(), record, outcome.output)
            }
            Target::NewSearch => {
                self.results
                    .show_new(self.db.as_ref(), &task.query, outcome.output)
            }
        };
        self.status = self.results.summary();
        if timed_out {
            self.status
                .push_str(&format!(" · Timed out with {unfinished} unfinished checks"));
        }
        for problem in outcome.failures.into_iter().chain(shown.err()) {
            self.status.push_str(&format!(" · {problem}"));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.cancel.store(true, Ordering::Relaxed);
            let _ = task.thread.join();
        }
        let _ = self.results.flush(self.db.as_ref());
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive();
        if let Err(error) = self.results.autosave(ctx, self.db.as_ref()) {
            self.status = error;
        }
        self.updates.poll(ctx);
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                ui.heading("Vidocq");
                ui.weak(concat!("v", env!("CARGO_PKG_VERSION")));
            });
            ui.add_space(9.0);
        });
        egui::SidePanel::left("navigation")
            .resizable(false)
            .default_width(144.0)
            .show(ctx, |ui| {
                ui.add_space(9.0);
                for (page, label) in [
                    (Page::Search, "Search"),
                    (Page::Results, "Results"),
                    (Page::History, "History"),
                    (Page::Benchmarks, "Benchmarks"),
                    (Page::TestRunner, "Test runner"),
                    (Page::Settings, "Settings"),
                    (Page::Diagnostics, "Diagnostics"),
                    (Page::Directory, "Business directory"),
                    (Page::AccountEvidence, "Account evidence"),
                    (Page::ProfileLinks, "Profile links"),
                    (Page::Affiliations, "Affiliations"),
                    (Page::Phone, "Phone validation"),
                    (Page::Address, "Street address"),
                    (Page::Association, "Association review"),
                ] {
                    ui.selectable_value(&mut self.page, page, label);
                }
            });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            if let Some(task) = &self.task {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "Searching · {} of {} checks · {:.1}s",
                        task.done.min(task.planned),
                        task.planned,
                        task.started.elapsed().as_secs_f32()
                    ));
                    if ui.button("Cancel").clicked() {
                        task.cancel.store(true, Ordering::Relaxed);
                    }
                });
                ctx.request_repaint_after(Duration::from_millis(100));
            } else if !self.status.is_empty() {
                ui.label(&self.status);
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| match self.page {
            Page::Search => { egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.heading("Username search");
                ui.label("Usernames");
                ui.add(
                    egui::TextEdit::multiline(&mut self.names)
                        .hint_text("One username per line")
                        .desired_width(410.0),
                );
                ui.label("Discovery engine");
                egui::ComboBox::from_id_salt("discovery_engine")
                    .selected_text(self.engine.name())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.engine, Engine::Native, "Native Rust");
                        ui.selectable_value(&mut self.engine, Engine::Sherlock, "Sherlock");
                        ui.selectable_value(&mut self.engine, Engine::Supplemental, "Supplemental API (experimental)");
                    });
                if self.engine == Engine::Native {
                    ui.checkbox(&mut self.also_sherlock, "Also run Sherlock and combine the results");
                }
                ui.checkbox(
                    &mut self.include_variants,
                    "Check suggested username variants",
                );
                if self.include_variants {
                    ui.checkbox(&mut self.expanded_variants, "Expanded candidates (experimental)");
                    if self.expanded_variants && self.engine != Engine::Sherlock {
                        ui.checkbox(&mut self.typo_variants, "Single-edit candidates (experimental)");
                    } else if self.engine == Engine::Sherlock {
                        self.typo_variants = false;
                    }
                    ui.weak(if self.expanded_variants && self.typo_variants {
                        "Up to twenty-four candidates; includes omissions and adjacent swaps. Additional unrelated leads are likely."
                    } else if self.expanded_variants {
                        "Up to fourteen candidates; broader coverage can produce additional unrelated leads."
                    } else {
                        "Up to four high-priority structural candidates."
                    });
                }
                let engines = self.engines();
                if engines.contains(&Engine::Sherlock) {
                    ui.label("Optional local site calibration file");
                    ui.add(egui::TextEdit::singleline(&mut self.calibration_path).hint_text("Calibration JSON path"));
                }
                for &engine in &engines {
                    if engines.len() > 1 {
                        ui.strong(engine.name());
                    }
                    ui.push_id(engine.name(), |ui| self.platforms.show(ui, engine));
                }
                if ui
                    .add_enabled(
                        self.task.is_none() && engines.iter().all(|&engine| !self.platforms.selected(engine).is_empty()),
                        egui::Button::new("Search"),
                    )
                    .clicked()
                {
                    self.start(ctx);
                }
            }); }
            Page::Results => {
                match self.results.show(ui, self.task.is_some(), &mut self.status) {
                    Some(results::Action::Retry) => self.retry(ctx),
                    Some(results::Action::Follow(lead)) => self.follow(ctx, lead),
                    None => {}
                }
            }
            Page::History => {
                ui.heading("Search history");
                ui.weak("Stored locally · Times are UTC");
                if let Some(db) = &mut self.db {
                    ui.collapsing("Backup and restore", |ui| {
                        ui.label("New backup or recovery file path");
                        if ui.text_edit_singleline(&mut self.backup_path).changed() {
                            self.restore_confirmed = false;
                        }
                        if ui.add_enabled(!self.backup_path.trim().is_empty(), egui::Button::new("Create backup")).clicked() {
                            self.status = history::backup(db, Path::new(self.backup_path.trim()))
                                .map(|_| "History backup created.".into())
                                .unwrap_or_else(|error| error);
                        }
                        ui.label("Existing backup to restore");
                        if ui.text_edit_singleline(&mut self.restore_path).changed() {
                            self.restore_confirmed = false;
                        }
                        ui.weak("Restoring replaces saved searches after writing the current searches to the new recovery file above.");
                        ui.checkbox(&mut self.restore_confirmed, "I want to restore this backup and save a recovery copy.");
                        if ui.add_enabled(self.task.is_none() && self.restore_confirmed && !self.backup_path.trim().is_empty() && !self.restore_path.trim().is_empty(), egui::Button::new("Restore history")).clicked() {
                            self.restore_confirmed = false;
                            // Save pending notes first so they reach the recovery copy.
                            let _ = self.results.flush(Some(db));
                            self.status = history::restore(db, Path::new(self.restore_path.trim()), Path::new(self.backup_path.trim()))
                                .inspect(|_| self.results.detach())
                                .map(|count| format!("Restored {count} saved searches. Recovery copy created."))
                                .unwrap_or_else(|error| error);
                        }
                    });
                    match history::summaries(db) {
                        Ok(records) => {
                            if records.is_empty() {
                                ui.label("No saved searches.");
                            }
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                for history::Summary { id, created, usernames } in records {
                                    ui.horizontal(|ui| {
                                        if ui.link(format!("{created}  ·  {usernames}")).clicked() {
                                            match self.results.open(db, id) {
                                                Ok(()) => self.page = Page::Results,
                                                Err(error) => self.status = error,
                                            }
                                        }
                                        if ui.small_button("Delete").clicked() {
                                            match history::delete(db, id) {
                                                Ok(()) if self.results.record() == Some(id) => self.results.detach(),
                                                Ok(()) => {}
                                                Err(error) => self.status = error.to_string(),
                                            }
                                        }
                                    });
                                }
                            });
                        }
                        Err(error) => {
                            ui.label(error.to_string());
                        }
                    }
                } else {
                    ui.label("Local history is unavailable.");
                }
            }
            Page::Benchmarks => self.dashboard.show(ui),
            Page::TestRunner => { egui::ScrollArea::vertical().show(ui, |ui| self.fixture_runner.show(ui)); }
            Page::Directory => self.directory.show(ui),
            Page::AccountEvidence => self.account_evidence.show(ui),
            Page::ProfileLinks => self.profile_links.show(ui),
            Page::Affiliations => { egui::ScrollArea::vertical().show(ui, |ui| self.affiliations.show(ui)); }
            Page::Phone => self.phone.show(ui),
            Page::Address => self.address.show(ui),
            Page::Association => {
                egui::ScrollArea::vertical().show(ui, |ui| self.association.show(ui));
            }
            Page::Settings => {
                ui.heading("Settings");
                ui.add(
                    egui::Slider::new(&mut self.timeout, 2..=60).text("Request timeout (seconds)"),
                );
                self.updates.show(ui, self.task.is_some());
            }
            Page::Diagnostics => self
                .diagnostics
                .show(ui, self.task.is_some(), self.db.is_some()),
        });
    }
}

fn main() -> eframe::Result {
    let args: Vec<_> = std::env::args_os().collect();
    if args
        .get(1)
        .is_some_and(|arg| arg == "--apply-github-update")
    {
        if !matches!(args.len(), 5 | 6) {
            std::process::exit(2);
        }
        let parent = args
            .get(5)
            .and_then(|arg| arg.to_str())
            .and_then(|pid| pid.parse().ok());
        updater::apply(&args[2], &args[3], &args[4], parent);
        return Ok(());
    }
    if args
        .get(1)
        .is_some_and(|arg| arg == "validate-information-document")
    {
        if args.len() != 4 {
            std::process::exit(2);
        }
        let output = Path::new(&args[3]);
        let result = document_check::review(Path::new(&args[2])).and_then(|report| {
            export::write_json(output, &report).map_err(|error| error.to_string())
        });
        if let Err(error) = result {
            let _ = std::fs::write(output.with_extension("error.txt"), error);
            std::process::exit(1);
        }
        return Ok(());
    }
    if args.get(1).is_some_and(|arg| arg == "compare-benchmarks") {
        if args.len() != 5 {
            std::process::exit(2);
        }
        let output = Path::new(&args[4]);
        if let Err(error) =
            evaluation::compare_files(Path::new(&args[2]), Path::new(&args[3]), output)
        {
            let _ = std::fs::write(output.with_extension("error.txt"), error);
            std::process::exit(1);
        }
        return Ok(());
    }
    if args.get(1).is_some_and(|arg| {
        arg == "benchmark-directory-fixture"
            || arg == "benchmark-account-evidence-fixture"
            || arg == "benchmark-phone-fixture"
            || arg == "benchmark-address-fixture"
            || arg == "benchmark-association-fixture"
            || arg == "benchmark-native-evidence-fixture"
            || arg == "benchmark-supplied-platforms-fixture"
    }) {
        if args.len() != 3 {
            std::process::exit(2);
        }
        let output = Path::new(&args[2]);
        let fixture = if args[1] == "benchmark-supplied-platforms-fixture" {
            offline_sources::fixture_report()
        } else if args[1] == "benchmark-native-evidence-fixture" {
            native::fixture_report()
        } else if args[1] == "benchmark-association-fixture" {
            association::fixture_report()
        } else if args[1] == "benchmark-address-fixture" {
            address::fixture_report()
        } else if args[1] == "benchmark-phone-fixture" {
            phone::fixture_report()
        } else if args[1] == "benchmark-account-evidence-fixture" {
            account_evidence::fixture_report()
        } else {
            directory::fixture_report()
        };
        let result = fixture.and_then(|report| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(output)
                .map_err(|error| error.to_string())?;
            file.write_all(report.to_string().as_bytes())
                .map_err(|error| error.to_string())
        });
        if let Err(error) = result {
            let _ = std::fs::write(output.with_extension("error.txt"), error);
            std::process::exit(1);
        }
        return Ok(());
    }
    let benchmark_engine = match args.get(1).and_then(|arg| arg.to_str()) {
        Some("benchmark") => Some((Engine::Sherlock, variants::Mode::Off)),
        Some("benchmark-calibrated") => Some((Engine::Sherlock, variants::Mode::Off)),
        Some("benchmark-calibrated-variants") => {
            Some((Engine::Sherlock, variants::Mode::Conservative))
        }
        Some("benchmark-variants") => Some((Engine::Sherlock, variants::Mode::Conservative)),
        Some("benchmark-native") => Some((Engine::Native, variants::Mode::Off)),
        Some("benchmark-supplemental") => Some((Engine::Supplemental, variants::Mode::Off)),
        Some("benchmark-supplemental-variants") => {
            Some((Engine::Supplemental, variants::Mode::Conservative))
        }
        Some("benchmark-supplemental-expanded-variants") => {
            Some((Engine::Supplemental, variants::Mode::Expanded))
        }
        Some("benchmark-native-variants") => Some((Engine::Native, variants::Mode::Conservative)),
        Some("benchmark-native-expanded-variants") => {
            Some((Engine::Native, variants::Mode::Expanded))
        }
        Some("benchmark-native-typo-variants") => Some((Engine::Native, variants::Mode::Typo)),
        Some("benchmark-supplemental-typo-variants") => {
            Some((Engine::Supplemental, variants::Mode::Typo))
        }
        _ => None,
    };
    if let Some((engine, variant_mode)) = benchmark_engine {
        let calibrated =
            args[1] == "benchmark-calibrated" || args[1] == "benchmark-calibrated-variants";
        if !matches!(args.len(), 5 | 6) || calibrated && args.len() != 6 {
            std::process::exit(2);
        }
        let output = Path::new(&args[4]);
        if let Err(error) = benchmark::run(
            engine,
            variant_mode,
            Path::new(&args[2]),
            Path::new(&args[3]),
            output,
            if calibrated {
                None
            } else {
                args.get(5).map(Path::new)
            },
            if calibrated {
                args.get(5).map(Path::new)
            } else {
                None
            },
        ) {
            let diagnostic = output.with_extension("error.txt");
            let _ = std::fs::write(diagnostic, error);
            std::process::exit(1);
        }
        return Ok(());
    }
    if args.get(1).is_some_and(|arg| arg == "--smoke-test") {
        let Some(path) = args.get(2).map(Path::new) else {
            std::process::exit(2);
        };
        if let Err(error) = smoke(path).and_then(|()| {
            if let Some(folder) = args.get(3).map(Path::new) {
                dashboard::verify_loaded(folder, path)?;
            }
            Ok(())
        }) {
            let _ = std::fs::write(path, error);
            std::process::exit(1);
        }
        return Ok(());
    }
    let report_folder = if args.get(1).is_some_and(|arg| arg == "--reports") {
        let Some(folder) = args.get(2) else {
            std::process::exit(2);
        };
        Some(std::path::PathBuf::from(folder))
    } else {
        None
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 630.0])
            .with_min_inner_size([720.0, 470.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Vidocq",
        options,
        Box::new(move |creation| {
            creation.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(App::new(report_folder)))
        }),
    )
}
