#![windows_subsystem = "windows"]

mod account_evidence;
mod address;
mod address_lookup;
mod address_page;
mod alts;
mod app_log;
mod association;
mod benchmark;
mod bitcoin_page;
mod broker_report;
mod broker_report_page;
mod car_page;
mod changes;
mod churn;
mod cleansweep_folders;
mod cleansweep_page;
mod cleansweep_viewer;
mod clips;
mod clips_page;
mod clock;
mod close_circle;
mod dashboard;
mod decoders;
mod diagnostics;
mod dialogs;
mod digest;
mod directory;
mod document_check;
mod dossier;
mod email_page;
mod evaluation;
mod export;
mod face_match;
mod face_search;
mod fixture_feedback;
mod fixture_runner;
mod follow_history;
mod follows;
mod follows_page;
mod friends_page;
mod gallery;
mod handle_ideas;
mod harvest;
mod help;
mod highlights;
mod history;
mod investigation;
mod job;
mod leads;
mod library;
mod location_trail;
mod lookup;
mod media;
mod mentions_page;
mod menu;
mod name_page;
mod native;
mod offline_sources;
mod old_pages;
mod old_pictures;
mod people;
mod person_graph_page;
mod phone;
mod phone_lookup;
mod phone_page;
mod photo_page;
mod photos;
mod picture;
mod picture_matches_page;
mod pivots;
mod platforms;
mod posts;
mod posts_page;
mod profile_details;
mod redact;
mod reliability;
mod report;
mod results;
mod reverse_image;
mod reverse_image_page;
mod roots;
mod search_box;
mod seeds;
mod site_check;
mod sites;
mod sound;
mod sources;
mod supplied_evidence;
mod transcript;
mod transcript_page;
mod updater;
mod username_web;
mod variants;
mod video_frame;
mod video_frame_page;
mod vsco_page;
mod watch;
mod watch_page;
mod web;
mod website_page;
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
use history::Filed;
use rusqlite::Connection;
use search_box::What;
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

/// How a search reaches the sites.
#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Normal,
    /// Bundled test data instead of real sites.
    Fixture,
    /// A browser window, for sites that only answer a real visitor.
    Window,
}

fn search(
    engine: Engine,
    request: &SearchRequest,
    cancel: &AtomicBool,
    how: How,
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
            input["fixture"] = json!(how == How::Fixture);
            input["stream"] = json!(true);
            let budget = Duration::from_secs(
                30 + u64::from(request.timeout_seconds) * query.usernames.len() as u64,
            );
            worker::run_streaming(input, cancel, budget, &emit)?
        }
        Engine::Native if how == How::Window => native::search_in_window(&query, cancel, &emit)?,
        Engine::Native => native::search(&query, cancel, &emit)?,
        Engine::Supplemental => native::supplemental_search(&query, cancel, &emit)?,
    };
    finish_reply(engine, &plan, calibration, reply)
}

/// The searched names a spelling variant was made from.
fn seeds<'a>(
    plan: &'a variants::HandlePlan,
    account: &Value,
) -> Option<&'a std::collections::BTreeSet<String>> {
    let platform = account["platform"].as_str().unwrap_or_default();
    let username = account["username"].as_str().unwrap_or_default();
    plan.variants
        .get(&sites::short_name(platform, username).to_ascii_lowercase())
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
        if let Some(seeds) = seeds(plan, &row["profile"]) {
            row["discovery_method"] = json!("handle_variant");
            row["derived_from"] = json!(seeds);
        } else {
            row["discovery_method"] = json!("exact_handle");
        }
    }
    for check in &mut checks {
        if let Some(seeds) = seeds(plan, check) {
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
        How::Fixture,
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
        window: false,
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
        How::Fixture,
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
        How::Fixture,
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
            "usernames":["vidocqfixture"], "platforms":["GitHub","GitLab"],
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
    // Windows keeps loaded files open, so they go next to the report instead of a folder
    // that would have to be removed.
    let decoders = decoders::unpack(&report.with_file_name("smoke-decoders"))?
        .ok_or("The CleanSweep decoders are missing.")?;
    engine::decode::set_library_folder(decoders);
    if !engine::decode::heif_available() || !engine::decode::video_available() {
        return Err("The CleanSweep decoders can't be used.".into());
    }
    let usage = resources.report();
    if usage["sampled"] != true || usage["peak_resident_bytes"].as_u64().unwrap_or(0) == 0 {
        return Err("Resource sampling did not find the running Vidocq process.".into());
    }
    std::fs::write(report, json!({"resources":usage,"status":"passed","worker":health["version"],"checks":["bundled catalog","platform checkbox catalogs","offline Sherlock search","dated match evidence","normalization","variant provenance","expanded variants","SQLite save/reopen/delete","SQLite backup/restore","CSV export","partial timeout retention","cancellation","CleanSweep decoders","resource sampling"]}).to_string())
        .map_err(|error| error.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Page {
    Search,
    Results,
    History,
    SiteCheck,
    Benchmarks,
    TestRunner,
    Settings,
    Diagnostics,
    Directory,
    AccountEvidence,
    ProfileLinks,
    Affiliations,
    Name,
    Phone,
    People,
    Address,
    Posts,
    Follows,
    Friends,
    PersonGraph,
    BrokerReport,
    Mentions,
    Watch,
    Clips,
    VideoFrame,
    Transcript,
    ReverseImage,
    PictureMatches,
    Vsco,
    CleanSweep,
    Email,
    OldPages,
    Website,
    Photo,
    Car,
    Bitcoin,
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
    /// Runs an earlier search again, to compare.
    Repeat(Option<i64>),
    /// Adds to a search already on record: a retry or a followed link.
    Existing(Option<i64>),
}

struct Task {
    started: Instant,
    engine: String,
    query: String,
    target: Target,
    filed: Filed,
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
    /// What the user says is in the search box. Vidocq works it out otherwise.
    what: Option<What>,
    /// Looked up together with the accounts on the Results page, or instead of them.
    along: Vec<What>,
    /// Whether the last search was also about accounts.
    accounts: bool,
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
    /// What is wrong with the search form, shown next to its button.
    problem: String,
    /// The page the log knows about.
    seen: Option<Page>,
    /// New searches are filed here.
    case: Option<i64>,
    library: library::LibraryPanel,
    site_check: site_check::SiteCheckPanel,
    dashboard: dashboard::Dashboard,
    fixture_runner: fixture_runner::FixturePanel,
    directory: directory::DirectoryPanel,
    account_evidence: account_evidence::AccountEvidencePanel,
    profile_links: supplied_evidence::ProfileLinkPanel,
    affiliations: supplied_evidence::AffiliationPanel,
    phone: phone_page::PhonePage,
    people: people::PeoplePanel,
    address: address_page::AddressPage,
    vsco: vsco_page::VscoPage,
    cleansweep: cleansweep_page::CleanSweepPage,
    email: email_page::EmailPage,
    old_pages: old_pages::OldPages,
    website: website_page::WebsitePage,
    name: name_page::NamePage,
    photo: photo_page::PhotoPage,
    posts: posts_page::PostsPage,
    follows: follows_page::FollowsPage,
    friends: friends_page::FriendsPage,
    person_graph: person_graph_page::PersonGraphPage,
    broker_report: broker_report_page::BrokerReportPage,
    mentions: mentions_page::MentionsPage,
    picture_matches: picture_matches_page::PictureMatchesPage,
    watch: watch_page::WatchPage,
    clips: clips_page::ClipsPage,
    video_frame: video_frame_page::VideoFramePage,
    transcript: transcript_page::TranscriptPage,
    reverse_image: reverse_image_page::ReverseImagePage,
    car: car_page::CarPage,
    bitcoin: bitcoin_page::BitcoinPage,
    association: association::AssociationPanel,
    menu: menu::Menu,
    updates: updater::UpdatePanel,
    diagnostics: diagnostics::Diagnostics,
}

impl App {
    fn new(report_folder: Option<std::path::PathBuf>) -> Self {
        let data = std::env::var_os("LOCALAPPDATA")
            .map(|folder| std::path::PathBuf::from(folder).join("Vidocq"));
        let logins = data.as_ref().map(|folder| folder.join("logins"));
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
            what: None,
            along: Vec::new(),
            accounts: true,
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
            problem: String::new(),
            seen: None,
            case: None,
            library: library::LibraryPanel::default(),
            site_check: site_check::SiteCheckPanel::default(),
            dashboard: dashboard::Dashboard::new(report_folder.clone()),
            fixture_runner: fixture_runner::FixturePanel::default(),
            directory: directory::DirectoryPanel::default(),
            account_evidence: account_evidence::AccountEvidencePanel::default(),
            profile_links: supplied_evidence::ProfileLinkPanel::default(),
            affiliations: supplied_evidence::AffiliationPanel::default(),
            phone: phone_page::PhonePage::default(),
            people: people::PeoplePanel::default(),
            address: address_page::AddressPage::default(),
            vsco: vsco_page::VscoPage::default(),
            cleansweep: cleansweep_page::CleanSweepPage::new(
                std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from),
            ),
            email: email_page::EmailPage::default(),
            old_pages: old_pages::OldPages::default(),
            website: website_page::WebsitePage::default(),
            name: name_page::NamePage::default(),
            photo: photo_page::PhotoPage::default(),
            posts: posts_page::PostsPage::new(logins.clone()),
            follows: follows_page::FollowsPage::new(logins),
            friends: friends_page::FriendsPage::default(),
            person_graph: person_graph_page::PersonGraphPage::default(),
            broker_report: broker_report_page::BrokerReportPage::default(),
            mentions: mentions_page::MentionsPage::new(data.clone()),
            picture_matches: picture_matches_page::PictureMatchesPage::default(),
            watch: watch_page::WatchPage::new(data.clone()),
            clips: clips_page::ClipsPage::default(),
            video_frame: video_frame_page::VideoFramePage::default(),
            transcript: transcript_page::TranscriptPage::default(),
            reverse_image: reverse_image_page::ReverseImagePage::default(),
            car: car_page::CarPage::default(),
            bitcoin: bitcoin_page::BitcoinPage::default(),
            association: association::AssociationPanel::default(),
            menu: menu::Menu::new(data.clone()),
            updates: updater::UpdatePanel::new(data),
            diagnostics: diagnostics::Diagnostics::new(report_folder),
        }
    }

    /// Looks up whatever is in the search box, everywhere it fits.
    fn start(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        let plan = match search_box::plan(&self.names, self.what, self.phone.region()) {
            Ok(plan) => plan,
            Err(problem) => {
                self.problem = problem;
                return;
            }
        };
        let accounts = !plan.usernames.is_empty();
        if accounts
            && let Err(problem) = self.search_accounts(ctx, &plan.usernames.join("\n"), true)
        {
            self.problem = problem;
            return;
        }
        for (what, text) in &plan.others {
            self.look_up(ctx, *what, text.clone());
        }
        self.what = None;
        self.accounts = accounts;
        self.along = plan.others.iter().map(|(what, _)| *what).collect();
        self.page = match (accounts, self.along.as_slice()) {
            // Only one thing to show, so go right there.
            (false, [what]) => page_of(*what),
            _ => Page::Results,
        };
    }

    fn look_up(&mut self, ctx: &egui::Context, what: What, text: String) {
        match what {
            What::Username => {}
            What::Name => self.name.open(ctx, &text),
            What::Phone => self.phone.find(ctx, self.db.as_ref(), text, self.case),
            What::Email => self.email.open(ctx, text),
            What::Address => self.address.find(ctx, text, self.case),
            What::Website => self.website.open(ctx, text),
            What::Car => self.car.open(ctx, text),
            What::Bitcoin => self.bitcoin.open(ctx, text),
        }
    }

    /// Goes to the search box with a username that another page found.
    fn suggest(&mut self, username: String) {
        self.names = username;
        self.what = Some(What::Username);
        self.page = Page::Search;
    }

    /// Searches for a username that was clicked on another page.
    fn search_for(&mut self, ctx: &egui::Context, username: String) {
        self.suggest(username);
        // While another search runs, the name waits in the search box.
        if self.task.is_none() {
            self.start(ctx);
        }
    }

    /// One line for everything that was looked up besides accounts.
    fn show_along(&mut self, ui: &mut egui::Ui) {
        if self.along.is_empty() {
            return;
        }
        ui.heading("What Vidocq found");
        for what in self.along.clone() {
            let glance = match what {
                What::Username => continue,
                What::Name => self.name.glance(),
                What::Phone => self.phone.glance(),
                What::Email => self.email.glance(),
                What::Address => self.address.glance(),
                What::Website => self.website.glance(),
                What::Car => self.car.glance(),
                What::Bitcoin => self.bitcoin.glance(),
            };
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.strong(glance.title);
                    if ui.button("See everything").clicked() {
                        self.page = page_of(what);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if glance.busy {
                        ui.spinner();
                        ui.label("Still looking.");
                    }
                    ui.label(glance.text);
                });
            });
        }
        if self.accounts && self.along.contains(&What::Email) {
            ui.label("The accounts below use the name from the email. It can also be somebody else with the same name.");
        }
        ui.add_space(6.0);
    }

    /// Asks the sites who uses these names, and the web too when `web` is set. Says why not
    /// when the settings don't allow it.
    fn search_accounts(
        &mut self,
        ctx: &egui::Context,
        names: &str,
        web: bool,
    ) -> Result<(), String> {
        let usernames = read_names(names)?;
        let engines = self.engines();
        if engines
            .iter()
            .any(|&engine| self.platforms.selected(engine).is_empty())
        {
            return Err("Tick at least one site under More options for usernames.".into());
        }
        let calibration = self.calibration(&engines)?;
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
                window: false,
            })
            .collect();
        if let Err(error) = self.results.begin(self.db.as_ref()) {
            self.status = error;
        }
        if web {
            self.results.search_web(ctx, self.db.as_ref(), &usernames);
        }
        self.launch(
            ctx,
            jobs,
            usernames.join(", "),
            Target::NewSearch,
            Filed {
                case: self.case,
                person: None,
            },
        );
        Ok(())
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

    /// Asks again: only what gave no answer, or everything in order to compare.
    fn ask_again(&mut self, ctx: &egui::Context, everything: bool) {
        if let Err(problem) = self.try_again(ctx, everything, true) {
            self.status = problem;
        }
    }

    fn retry_one(&mut self, ctx: &egui::Context, check: serde_json::Value) {
        let checks = [check];
        let engines: Vec<_> = investigation::retry_jobs(&checks, self.timeout, None)
            .iter()
            .map(|job| job.engine)
            .collect();
        let calibration = match self.calibration(&engines) {
            Ok(calibration) => calibration,
            Err(problem) => return self.status = problem,
        };
        let jobs = investigation::retry_jobs(&checks, self.timeout, calibration.as_ref());
        if jobs.is_empty() {
            self.status = "Vidocq no longer asks this site.".into();
            return;
        }
        let record = self.results.record();
        let (query, filed) = (self.results.query().to_owned(), self.results.filed());
        self.launch(ctx, jobs, query, Target::Existing(record), filed);
    }

    /// Says why when nothing was started. The web is only searched when `web` is set.
    fn try_again(
        &mut self,
        ctx: &egui::Context,
        everything: bool,
        web: bool,
    ) -> Result<(), String> {
        let build = if everything {
            investigation::repeat_jobs
        } else {
            investigation::retry_jobs
        };
        let engines: Vec<_> = build(self.results.checks(), self.timeout, None)
            .iter()
            .map(|job| job.engine)
            .collect();
        let calibration = self.calibration(&engines)?;
        let jobs = build(self.results.checks(), self.timeout, calibration.as_ref());
        if jobs.is_empty() {
            return Err("Vidocq no longer asks these sites, so there is nothing to check.".into());
        }
        let (record, filed) = (self.results.record(), self.results.filed());
        let query = self.results.query().to_owned();
        if !everything {
            self.launch(ctx, jobs, query, Target::Existing(record), filed);
            return Ok(());
        }
        if let Err(error) = self.results.begin(self.db.as_ref()) {
            self.status = error;
        }
        if web && filed.person.is_none() {
            let usernames: Vec<_> = query.split(", ").map(str::to_owned).collect();
            self.results.search_web(ctx, self.db.as_ref(), &usernames);
        }
        self.launch(ctx, jobs, query, Target::Repeat(record), filed);
        Ok(())
    }

    /// Puts the search on the Results page on the watch list, or takes it off.
    fn toggle_watched(&mut self) {
        let record = self.results.record();
        let saved = self
            .db
            .as_ref()
            .zip(record)
            .and_then(|(database, id)| history::get(database, id).ok().flatten());
        // SQLite writes "2026-01-02 03:04:05", also in UTC.
        let made = saved.map(|saved| format!("{}Z", saved.created.replace(' ', "T")));
        self.watch.toggle(watch::Item {
            query: self.results.query().to_owned(),
            record,
            checked_at: made.unwrap_or_default(),
            problem: String::new(),
        });
    }

    /// Starts the next check of the watch list. What can't be checked says why, and the one
    /// after it is started instead. `receive` comes back here when a check is done.
    fn check_next_watched(&mut self, ctx: &egui::Context) {
        while let Some(item) = self.watch.next() {
            match self.check_watched(ctx, &item) {
                Ok(()) => return,
                Err(problem) => self.watch.finished(Err(problem)),
            }
        }
        self.status = "The watch list is done. What changed is on the Watch list page.".into();
    }

    /// Searches for a watched item again to compare, or for the first time. The web is left
    /// out: its pages are not compared, and every item would open a browser window.
    /// Each check takes over the Results page, as any new search does, because there is one
    /// page for running searches. Everything stays under History.
    fn check_watched(&mut self, ctx: &egui::Context, item: &watch::Item) -> Result<(), String> {
        let database = self
            .db
            .as_ref()
            .ok_or("Your history could not be opened, so there is nothing to compare with.")?;
        let Some(id) = item.record else {
            self.search_accounts(ctx, &item.query, false)?;
            self.only_accounts();
            return Ok(());
        };
        // The number of a deleted search can be given to another one later.
        let saved = history::get(database, id).map_err(|error| error.to_string())?;
        if !saved.is_some_and(|saved| watch::same(&saved.usernames, &item.query)) {
            self.watch.forget_record(&item.query);
            return Err("The last check is no longer in History, so there is nothing to compare with. The next check starts over.".into());
        }
        self.results.open(database, id)?;
        self.only_accounts();
        self.try_again(ctx, true, false)
    }

    /// What the search that was just saved says about a watched item.
    fn watched_result(&self) -> Result<watch::Checked, String> {
        let database = self.db.as_ref();
        let (database, record) = database
            .zip(self.results.record())
            .ok_or("The search could not be saved in History.")?;
        Ok(watch::Checked {
            record,
            at: clock::now(),
            changes: results::changes_in(database, record)?,
        })
    }

    /// The Results page is about accounts alone again.
    fn only_accounts(&mut self) {
        self.along.clear();
        self.accounts = true;
    }

    /// Checks every username and account of a person.
    fn check_person(
        &mut self,
        ctx: &egui::Context,
        person: history::Person,
        members: &[people::Member],
    ) {
        let everywhere: Vec<_> = self
            .engines()
            .into_iter()
            .map(|engine| (engine.source().name, self.platforms.selected(engine)))
            .collect();
        let questions = people::questions(members, &everywhere);
        if questions.is_empty() {
            return;
        }
        let engines: Vec<_> = investigation::repeat_jobs(&questions, self.timeout, None)
            .iter()
            .map(|job| job.engine)
            .collect();
        let calibration = match self.calibration(&engines) {
            Ok(calibration) => calibration,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let jobs = investigation::repeat_jobs(&questions, self.timeout, calibration.as_ref());
        // Saves notes on the last check before it is compared with.
        if let Err(error) = self.results.begin(self.db.as_ref()) {
            self.status = error;
        }
        let last = self
            .db
            .as_ref()
            .and_then(|database| history::person_searches(database, person.id).ok())
            .and_then(|searches| searches.first().map(|(id, _)| *id));
        let filed = Filed {
            case: None,
            person: Some(person.id),
        };
        self.only_accounts();
        self.launch(ctx, jobs, person.name, Target::Repeat(last), filed);
    }

    /// Repeats one check in a browser window.
    fn check_in_window(&mut self, ctx: &egui::Context, platform: String, username: String) {
        let job = investigation::Job {
            engine: Engine::Native,
            request: SearchRequest {
                usernames: vec![username],
                platforms: vec![platform],
                timeout_seconds: self.timeout,
            },
            variants: variants::Mode::Off,
            calibration: None,
            linked_from: None,
            window: true,
        };
        let record = self.results.record();
        let target = Target::Existing(record);
        self.launch(ctx, vec![job], String::new(), target, Filed::default());
        self.status = "A browser window is opening. If the site asks whether you are a person, wait for the second window, answer it there, then close that window.".into();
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
            window: false,
        };
        let record = self.results.record();
        self.launch(
            ctx,
            vec![job],
            String::new(),
            Target::Existing(record),
            Filed::default(),
        );
    }

    fn launch(
        &mut self,
        ctx: &egui::Context,
        jobs: Vec<investigation::Job>,
        query: String,
        target: Target,
        filed: Filed,
    ) {
        let mut names: Vec<_> = jobs.iter().map(|job| job.engine.name()).collect();
        names.dedup();
        let engine = names.join(" + ");
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let (sender, message) = mpsc::channel();
        let repaint = ctx.clone();
        let planned = jobs.iter().map(investigation::planned_checks).sum();
        app_log::note(format!("Search started: {engine}, {planned} checks"));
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
            filed,
            jobs,
            planned,
            done: 0,
            cancel,
            message,
            thread,
        });
        self.status.clear();
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let Some(task) = &mut self.task else {
            return;
        };
        let result = loop {
            match task.message.try_recv() {
                Ok(Message::Progress(output)) => {
                    task.done += output.checks.len();
                    if !matches!(task.target, Target::Existing(_)) {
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
        let stopped = task.cancel.load(Ordering::Relaxed);
        let ended = self.finish(task, result);
        if !self.watch.checking() {
            return;
        }
        let checked = match ended {
            Ok(()) => self.watched_result(),
            Err(_) if stopped => Err("You stopped this check.".into()),
            Err(problem) => Err(format!("This check didn't work. {problem}")),
        };
        self.watch.finished(checked);
        if stopped {
            self.watch.stop();
        } else {
            self.check_next_watched(ctx);
        }
    }

    /// Shows and saves what a search found. Says why when it can't be relied on.
    fn finish(
        &mut self,
        task: Task,
        result: Result<investigation::Outcome, String>,
    ) -> Result<(), String> {
        self.people.refresh();
        let _ = task.thread.join();
        match &result {
            Ok(outcome) => investigation::write_down(outcome, task.started.elapsed()),
            Err(error) => app_log::note(format!("Search ended: {error}")),
        }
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
                self.status.clone_from(&error);
                if !matches!(task.target, Target::Existing(_)) {
                    // Keep what was already found, and list the rest as not checked.
                    match self.results.keep_partial(
                        self.db.as_ref(),
                        &task.query,
                        &task.jobs,
                        task.filed,
                    ) {
                        Ok(true) => self.status.push_str(" Finished checks were kept."),
                        Ok(false) => {}
                        Err(error) => self.status.push_str(&format!(" · {error}")),
                    }
                }
                return Err(error);
            }
        };
        let (timed_out, unfinished) = (outcome.output.timed_out, outcome.output.unfinished);
        let shown = match task.target {
            Target::Existing(record) => {
                self.results
                    .finish_retry(self.db.as_ref(), record, outcome.output)
            }
            Target::NewSearch | Target::Repeat(_) => {
                let repeats = match task.target {
                    Target::Repeat(record) => record,
                    _ => None,
                };
                let database = self.db.as_ref();
                self.results
                    .show_new(database, &task.query, outcome.output, repeats, task.filed)
            }
        };
        self.status = self.results.summary();
        if timed_out {
            self.status.push_str(&format!(
                " · Ran out of time, {unfinished} sites were not asked"
            ));
        }
        let offline = self.results.offline();
        if offline {
            self.status = OFFLINE.into();
        }
        for problem in outcome.failures.iter().chain(shown.as_ref().err()) {
            self.status.push_str(&format!(" · {problem}"));
        }
        if offline {
            return Err(OFFLINE.into());
        }
        shown
    }
}

fn page_of(what: What) -> Page {
    match what {
        What::Username => Page::Results,
        What::Name => Page::Name,
        What::Phone => Page::Phone,
        What::Email => Page::Email,
        What::Address => Page::Address,
        What::Website => Page::Website,
        What::Car => Page::Car,
        What::Bitcoin => Page::Bitcoin,
    }
}

/// The account that a pasted profile link belongs to.
fn linked_account(text: &str) -> Option<(&'static sites::Site, String)> {
    let mut url = if text.contains("://") {
        reqwest::Url::parse(text)
    } else if text.contains('/') {
        reqwest::Url::parse(&format!("https://{text}"))
    } else {
        return None;
    }
    .ok()?;
    url.set_fragment(None);
    sites::recognize(&url).or_else(|| {
        url.set_query(None);
        sites::recognize(&url)
    })
}

/// Names from the search box. A pasted profile link counts as the name in it.
fn read_names(input: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for part in input
        .split([',', ';', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let account = linked_account(part);
        let name = match &account {
            Some((site, name)) => sites::short_name(&site.name, name),
            None if part.contains('/') => {
                return Err(format!(
                    "\"{part}\" is a web address Vidocq doesn't know. Type just the username."
                ));
            }
            None => normalize_username(part),
        };
        if name.contains(char::is_whitespace) {
            return Err(format!(
                "\"{name}\" has a space in it. Usernames have no spaces. \
                 Looking for more than one? Put each on its own line."
            ));
        }
        if name.len() > 100 || name.chars().any(char::is_control) {
            return Err("One of these usernames is too long.".into());
        }
        if !name.is_empty() {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names.dedup();
    match names.len() {
        0 => Err("Type a username first.".into()),
        1..=20 => Ok(names),
        count => Err(format!(
            "That's {count} usernames. Vidocq can do 20 at a time."
        )),
    }
}

fn good_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(120, 205, 130)
    } else {
        egui::Color32::from_rgb(20, 115, 45)
    }
}

fn caution_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(235, 180, 90)
    } else {
        egui::Color32::from_rgb(150, 85, 0)
    }
}

fn roomy_style(style: &mut egui::Style) {
    for (kind, size) in [
        (egui::TextStyle::Body, 15.0),
        (egui::TextStyle::Button, 15.0),
        (egui::TextStyle::Heading, 23.0),
        (egui::TextStyle::Small, 13.0),
    ] {
        style
            .text_styles
            .insert(kind, egui::FontId::proportional(size));
    }
    style.spacing.item_spacing = egui::vec2(9.0, 7.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.0);
}

const OFFLINE: &str = "No website could be reached. Check your internet connection and try again.";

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
        let _drawing = app_log::drawing(menu::name(self.page));
        if self.seen != Some(self.page) {
            self.seen = Some(self.page);
            app_log::note(format!("Page: {}", menu::name(self.page)));
        }
        self.receive(ctx);
        if let Err(error) = self.results.poll_web(self.db.as_ref()) {
            self.status = error;
        }
        self.results.poll_pictures(&mut self.status);
        self.name.poll();
        self.email.poll();
        self.phone.poll(self.db.as_ref());
        self.address.poll(ctx, self.db.as_ref());
        self.vsco.poll(ctx, self.db.as_ref());
        self.cleansweep.poll(ctx);
        self.people.poll(self.db.as_ref());
        if let Err(error) = self.results.autosave(ctx, self.db.as_ref()) {
            self.status = error;
        }
        self.updates.poll(ctx);
        self.follows.poll();
        self.friends.poll(self.page == Page::Friends);
        self.person_graph.poll(self.page == Page::PersonGraph);
        self.clips.poll();
        self.video_frame.poll();
        self.transcript.poll();
        self.reverse_image.poll(self.page == Page::ReverseImage);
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
            .exact_width(196.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.menu.show(ui, &mut self.page);
                        ui.add_space(9.0);
                    });
            });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            if let Some(task) = &self.task {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "Searching. {} of {} checks done, {:.0} seconds",
                        task.done.min(task.planned),
                        task.planned,
                        task.started.elapsed().as_secs_f32()
                    ));
                    if ui.button("Stop").clicked() {
                        task.cancel.store(true, Ordering::Relaxed);
                    }
                });
                ctx.request_repaint_after(Duration::from_millis(100));
            } else if !self.status.is_empty() {
                ui.label(&self.status);
            }
        });
        let busy = self.busy();
        if self.page != Page::Settings && self.updates.notice(ctx, busy) {
            self.page = Page::Settings;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.updates.installing() {
                // Work started now would be cut off when Vidocq restarts.
                ui.disable();
            }
            if let Some(purpose) = menu::purpose(self.page) {
                ui.label(egui::RichText::new(purpose).strong());
                ui.separator();
            }
            self.show_page(ctx, ui);
        });
    }
}

impl App {
    /// Whether something runs that a restart would cut off.
    fn busy(&self) -> bool {
        self.task.is_some()
            || self.results.searching_web()
            || self.results.saving_pictures()
            || self.vsco.busy()
            || self.posts.busy()
            || self.follows.busy()
            || self.clips.busy()
            || self.video_frame.busy()
            || self.transcript.busy()
            || self.reverse_image.busy()
            || self.cleansweep.busy()
    }

    fn show_page(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        match self.page {
            Page::Search => self.show_search(ctx, ui),
            Page::Results => {
                self.show_along(ui);
                if !self.accounts {
                    return;
                }
                let busy = self.task.is_some();
                let watched = self.watch.has(self.results.query());
                match self
                    .results
                    .show(ui, self.db.as_ref(), busy, watched, &mut self.status)
                {
                    Some(results::Action::Retry) => self.ask_again(ctx, false),
                    Some(results::Action::RetryOne(check)) => self.retry_one(ctx, check),
                    Some(results::Action::Open(page)) => {
                        if let Err(problem) = web::show_page(&page) {
                            self.status = problem;
                        }
                    }
                    Some(results::Action::Repeat) => self.ask_again(ctx, true),
                    Some(results::Action::Watch) => self.toggle_watched(),
                    Some(results::Action::Follow(trail)) => match trail {
                        leads::Trail::Account(lead) => self.follow(ctx, lead),
                        leads::Trail::Name(name) => self.suggest(name),
                        leads::Trail::Website(host) => {
                            self.website.open(ctx, host);
                            self.page = Page::Website;
                        }
                        leads::Trail::Email(address) => {
                            self.email.open(ctx, address);
                            self.page = Page::Email;
                        }
                    },
                    Some(results::Action::Window(platform, username)) => {
                        self.check_in_window(ctx, platform, username);
                    }
                    Some(results::Action::OldPages(link)) => {
                        self.old_pages.start(ctx, &link);
                        self.page = Page::OldPages;
                    }
                    Some(results::Action::Follows(site, username)) => {
                        self.follows.open(site, username);
                        self.page = Page::Follows;
                    }
                    Some(results::Action::Clips(username)) => {
                        self.clips.open(username);
                        self.page = Page::Clips;
                    }
                    Some(results::Action::Built(person)) => self.people.go_to(Some(person)),
                    Some(results::Action::NewSearch) => self.page = Page::Search,
                    None => {}
                }
            }
            Page::History => self.show_history(ui),
            Page::SiteCheck => {
                let broken = self.site_check.show(ui);
                self.platforms.untick(&broken);
            }
            Page::Benchmarks => self.dashboard.show(ui),
            Page::TestRunner => {
                egui::ScrollArea::vertical().show(ui, |ui| self.fixture_runner.show(ui));
            }
            Page::Directory => self.directory.show(ui),
            Page::AccountEvidence => self.account_evidence.show(ui),
            Page::ProfileLinks => self.profile_links.show(ui),
            Page::Affiliations => {
                egui::ScrollArea::vertical().show(ui, |ui| self.affiliations.show(ui));
            }
            Page::Phone => match self.phone.show(ui, self.db.as_ref(), &mut self.status) {
                Some(phone_page::Next::Open(id)) => self.open_search(id),
                Some(phone_page::Next::Name(name)) => {
                    self.name.open(ctx, &name);
                    self.page = Page::Name;
                }
                Some(phone_page::Next::Address(id)) => {
                    self.open_lookup(history::Kind::Address, id);
                }
                None => {}
            },
            Page::People => {
                let busy = self.task.is_some();
                match self
                    .people
                    .show(ui, self.db.as_ref(), busy, &mut self.status)
                {
                    Some(people::Action::Check(person, members)) => {
                        self.check_person(ctx, person, &members);
                    }
                    Some(people::Action::OpenSearch(id)) => self.open_search(id),
                    Some(people::Action::OpenLookup(kind, id)) => self.open_lookup(kind, id),
                    None => {}
                }
            }
            Page::Address => match self.address.show(ui, self.db.as_ref(), &mut self.status) {
                Some(address_page::Next::Open(id)) => self.open_search(id),
                Some(address_page::Next::Phone(id)) => {
                    self.open_lookup(history::Kind::Phone, id);
                }
                None => {}
            },
            Page::Posts => self.posts.show(ui, self.follows.busy()),
            Page::Follows => self.follows.show(ui, self.posts.busy()),
            Page::Friends => {
                if let Some(name) = self.friends.show(ui) {
                    self.search_for(ctx, name);
                }
            }
            Page::PersonGraph => {
                if let Some(name) = self.person_graph.show(ui, self.db.as_ref()) {
                    self.search_for(ctx, name);
                }
            }
            Page::BrokerReport => {
                let region = self.phone.region();
                let database = self.db.as_ref();
                if let Some((what, text)) =
                    self.broker_report
                        .show(ui, database, region, &mut self.status)
                {
                    self.look_up(ctx, what, text);
                    self.page = page_of(what);
                }
            }
            Page::Mentions => {
                if let Some(name) = self.mentions.show(ui) {
                    self.search_for(ctx, name);
                }
            }
            Page::Watch => {
                if self.watch.show(ui, self.task.is_some()) {
                    self.watch.begin();
                    self.check_next_watched(ctx);
                }
            }
            Page::Clips => self.clips.show(ui),
            Page::VideoFrame => self.video_frame.show(ui),
            Page::Transcript => self.transcript.show(ui, &self.names),
            Page::ReverseImage => self.reverse_image.show(ui),
            Page::PictureMatches => {
                if let Some(name) = self.picture_matches.show(ui) {
                    self.search_for(ctx, name);
                }
            }
            Page::Vsco => {
                let database = self.db.as_ref();
                if let Some(id) = self.vsco.show(ui, database, self.timeout, &mut self.status) {
                    self.open_search(id);
                }
            }
            Page::CleanSweep => self.cleansweep.show(ctx, ui),
            Page::Email => {
                if let Some(name) = self.email.show(ui) {
                    self.suggest(name);
                }
            }
            Page::Name => match self.name.show(ui) {
                Some(name_page::Next::Suggest(name)) => self.suggest(name),
                Some(name_page::Next::Search(name)) => self.search_for(ctx, name),
                Some(name_page::Next::Email(address)) => {
                    self.email.open(ctx, address);
                    self.page = Page::Email;
                }
                None => {}
            },
            Page::OldPages => self.old_pages.show(ui),
            Page::Website => {
                if let Some(website_page::Next::OldPages(link)) = self.website.show(ui) {
                    self.old_pages.start(ctx, &link);
                    self.page = Page::OldPages;
                }
            }
            Page::Photo => self.photo.show(ui),
            Page::Car => self.car.show(ui),
            Page::Bitcoin => self.bitcoin.show(ui),
            Page::Association => {
                egui::ScrollArea::vertical().show(ui, |ui| self.association.show(ui));
            }
            Page::Settings => {
                ui.heading("Settings");
                ui.add(
                    egui::Slider::new(&mut self.timeout, 2..=60)
                        .text("seconds to wait for a slow website"),
                );
                self.menu.show_setting(ui);
                let busy = self.busy();
                self.updates.show(ui, busy);
                ui.separator();
                ui.heading("Something not working?");
                ui.label("Press the button right after it goes wrong, then paste it where you ask for help. It says what Vidocq did, step by step.");
                app_log::show(ui);
                ui.weak("It stays on your computer until you paste it somewhere. Who you looked up is left out, but names of photos and videos that made trouble are in it.");
            }
            Page::Diagnostics => self
                .diagnostics
                .show(ui, self.task.is_some(), self.db.is_some()),
        }
    }

    fn open_search(&mut self, id: i64) {
        let Some(db) = &self.db else {
            return;
        };
        match self.results.open(db, id) {
            Ok(()) => {
                self.only_accounts();
                self.page = Page::Results;
            }
            Err(error) => self.status = error,
        }
    }

    fn open_lookup(&mut self, kind: history::Kind, id: i64) {
        let Some(db) = &self.db else {
            return;
        };
        self.page = match kind {
            history::Kind::Phone => {
                self.phone.open(db, id);
                Page::Phone
            }
            history::Kind::Address => {
                self.address.open(db, id);
                Page::Address
            }
        };
    }

    fn show_history(&mut self, ui: &mut egui::Ui) {
        // Pending notes belong in reports and backups made from this page.
        if let Err(error) = self.results.flush(self.db.as_ref()) {
            self.status = error;
        }
        let Some(db) = &mut self.db else {
            ui.heading("History");
            ui.label("Your history could not be opened, so searches are not being saved.");
            return;
        };
        let busy = self.task.is_some();
        match self.library.show(ui, db, busy, &mut self.status) {
            Some(library::Action::Open(id)) => self.open_search(id),
            Some(library::Action::OpenLookup(kind, id)) => {
                self.open_lookup(kind, id);
            }
            Some(library::Action::Deleted(id)) => {
                self.people.refresh();
                if self.results.record() == Some(id) {
                    self.results.detach();
                }
            }
            Some(library::Action::Replaced) => {
                self.results.detach();
                self.phone.detach();
                self.address.detach();
                self.vsco.detach();
                self.people.detach();
                self.person_graph.detach();
                self.case = None;
            }
            Some(library::Action::SearchIn(id)) => {
                self.case = Some(id);
                self.page = Page::Search;
            }
            None => {}
        }
    }

    fn show_search(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("What do you want to look up?");
                ui.label("Type anything: a username, a name, a phone number, an email, an address or a website. Vidocq works out what it is and looks everywhere it can.");
                let field = ui.add(
                    egui::TextEdit::multiline(&mut self.names)
                        .hint_text("For example: alex_smith99 or 202-555-0100")
                        .font(egui::FontId::proportional(18.0))
                        .desired_rows(2)
                        .desired_width(460.0)
                        .return_key(egui::KeyboardShortcut::new(
                            egui::Modifiers::SHIFT,
                            egui::Key::Enter,
                        )),
                );
                let enter = field.has_focus()
                    && ui.input(|input| {
                        input.key_pressed(egui::Key::Enter) && !input.modifiers.shift
                    });
                let accounts = self.show_guess(ui);
                // Only one search for accounts can run at a time.
                let ready = !accounts || self.task.is_none();
                let button = egui::Button::new(egui::RichText::new("Search").size(18.0).strong())
                    .min_size(egui::vec2(130.0, 36.0));
                let clicked = ui.add_enabled(ready, button).clicked();
                if !ready {
                    ui.label("A search is running. Wait for it to finish, or press Stop below.");
                }
                if !self.problem.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.problem);
                }
                ui.label(
                    "You can also paste a profile link. For several things at once, press \
                     Shift+Enter and put each on its own line.",
                );
                self.show_case_choice(ui);
                ui.add_space(8.0);
                ui.collapsing("More options for usernames", |ui| self.show_options(ui));
                if ready && (clicked || enter) {
                    self.start(ctx);
                }
            });
    }

    /// Says what the text in the search box is taken for, and lets the user correct it.
    /// Returns whether accounts would be searched.
    fn show_guess(&mut self, ui: &mut egui::Ui) -> bool {
        if self.names.trim().is_empty() {
            self.what = None;
            return true;
        }
        let plan = search_box::plan(&self.names, self.what, self.phone.region());
        if let Ok(plan) = &plan {
            ui.label(format!("Vidocq will look for {}.", plan.describe()));
        }
        ui.horizontal(|ui| {
            ui.label("Not right? It is a:");
            egui::ComboBox::from_id_salt("what")
                .width(220.0)
                .height(320.0)
                .selected_text(self.what.map_or("Let Vidocq work it out", What::label))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.what, None, "Let Vidocq work it out");
                    for what in What::ALL {
                        ui.selectable_value(&mut self.what, Some(what), what.label());
                    }
                });
        });
        let phone = |plan: &search_box::Plan| {
            plan.others.iter().any(|(what, text)| {
                *what == What::Phone && !text.trim_start().starts_with(['+', '0'])
            })
        };
        if plan.as_ref().is_ok_and(phone) || self.what == Some(What::Phone) {
            ui.horizontal(|ui| {
                ui.label("Country of the phone number:");
                self.phone.choose_country(ui);
            });
        }
        plan.is_ok_and(|plan| !plan.usernames.is_empty())
    }

    fn show_case_choice(&mut self, ui: &mut egui::Ui) {
        let Some(Ok(cases)) = self.db.as_ref().map(history::cases) else {
            return;
        };
        if !cases.iter().any(|case| Some(case.id) == self.case) {
            self.case = None;
        }
        if !cases.is_empty() {
            ui.horizontal(|ui| {
                ui.label("Save in case:");
                if let Some(case) = library::case_menu(ui, &cases, self.case) {
                    self.case = case;
                }
            });
        }
    }

    fn show_options(&mut self, ui: &mut egui::Ui) {
        ui.label("The normal settings are fine for most searches.");
        ui.checkbox(
            &mut self.include_variants,
            "Also try similar spellings (alex_smith, alex.smith…)",
        );
        if self.include_variants {
            ui.indent("variants", |ui| {
                ui.checkbox(
                    &mut self.expanded_variants,
                    "Try more spellings (finds more, but also more wrong people)",
                );
                if self.engine == Engine::Sherlock {
                    self.typo_variants = false;
                } else if self.expanded_variants {
                    ui.checkbox(
                        &mut self.typo_variants,
                        "Try typing mistakes too (expect many wrong people)",
                    );
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label("Search with:");
            egui::ComboBox::from_id_salt("discovery_engine")
                .selected_text(results::engine_label(&self.engine.source().name))
                .show_ui(ui, |ui| {
                    for (engine, label) in [
                        (Engine::Native, "Vidocq (recommended)"),
                        (Engine::Sherlock, "Sherlock (another search tool, slower)"),
                        (
                            Engine::Supplemental,
                            "Vidocq extra lookup (experimental, 4 sites)",
                        ),
                    ] {
                        ui.selectable_value(&mut self.engine, engine, label);
                    }
                });
        });
        if self.engine == Engine::Native {
            ui.checkbox(
                &mut self.also_sherlock,
                "Also run Sherlock (slower, but asks other sites too)",
            );
        }
        let engines = self.engines();
        for &engine in &engines {
            if engines.len() > 1 {
                ui.strong(results::engine_label(&engine.source().name));
            }
            ui.push_id(engine.name(), |ui| self.platforms.show(ui, engine));
        }
        if engines.contains(&Engine::Sherlock) {
            ui.label("Sherlock test file (optional, for experts)");
            ui.add(
                egui::TextEdit::singleline(&mut self.calibration_path)
                    .hint_text("Path to a calibration JSON file"),
            );
        }
    }
}

fn main() -> eframe::Result {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == "--help") {
        use std::io::Write;
        // `print!` panics when the reader closes the pipe early.
        let _ = std::io::stdout().write_all(help::TEXT.as_bytes());
        return Ok(());
    }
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
    // For a scheduled task: one check of stories and highlights, then exit.
    if args.get(1).is_some_and(|arg| arg == "--watch-stories") {
        let Some(profile) = args.get(2).and_then(|arg| arg.to_str()) else {
            std::process::exit(2);
        };
        std::process::exit(highlights::watch::run(profile));
    }
    // For a scheduled task: one check for a changed handle, then exit.
    if args.get(1).is_some_and(|arg| arg == "--watch-churn") {
        let Some(profile) = args.get(2).and_then(|arg| arg.to_str()) else {
            std::process::exit(2);
        };
        std::process::exit(churn::run(profile));
    }
    // For a scheduled task: one check for new alt leads in what is saved, then exit.
    if args.get(1).is_some_and(|arg| arg == "--watch-alts") {
        let Some(profile) = args.get(2).and_then(|arg| arg.to_str()) else {
            std::process::exit(2);
        };
        std::process::exit(alts::watch::run(profile));
    }
    // For a scheduled task: one text of what is new about a profile, then exit.
    if args.get(1).is_some_and(|arg| arg == "--digest") {
        let Some(profile) = args.get(2).and_then(|arg| arg.to_str()) else {
            std::process::exit(2);
        };
        std::process::exit(digest::run(profile));
    }
    if args.get(1).is_some_and(|arg| arg == "test-sites") {
        let Some(path) = args.get(2).map(Path::new) else {
            std::process::exit(2);
        };
        if let Err(error) = site_check::write_report(path) {
            let _ = std::fs::write(path.with_extension("error.txt"), error);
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
    let data = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    app_log::start(data.map(|folder| folder.join("Vidocq")).as_deref());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1040.0, 780.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Vidocq",
        options,
        Box::new(move |creation| {
            creation.egui_ctx.set_visuals(egui::Visuals::dark());
            creation.egui_ctx.all_styles_mut(roomy_style);
            Ok(Box::new(App::new(report_folder)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::read_names;

    #[test]
    fn the_search_box_accepts_what_people_paste() {
        assert_eq!(
            read_names(" @alex, sam;alex\n\nhttps://www.instagram.com/kim/?hl=en ").unwrap(),
            ["alex", "kim", "sam"]
        );
        assert_eq!(read_names("github.com/octocat").unwrap(), ["octocat"]);
        assert_eq!(
            read_names("https://bsky.app/profile/fixture.bsky.social").unwrap(),
            ["fixture"]
        );
        for (input, problem) in [
            ("  ", "Type a username"),
            ("Alex Smith", "space"),
            ("https://example.org/alex", "web address"),
        ] {
            assert!(read_names(input).unwrap_err().contains(problem), "{input}");
        }
        let many: Vec<_> = (0..21).map(|n| format!("name{n}")).collect();
        assert!(read_names(&many.join(",")).unwrap_err().contains("21"));
    }
}
