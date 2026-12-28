//! The Results page: matches with their public details, reviewer notes and unanswered checks.

use std::{
    collections::{BTreeSet, HashMap},
    sync::mpsc,
    time::{Duration, Instant},
};

use eframe::egui;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::{
    SearchOutput,
    changes::{self, Change, Kind},
    clips,
    clips_page::grouped,
    dialogs, export,
    history::{self, Filed},
    investigation,
    leads::{self, Sign, Ties, Trail, Trust},
    library, media, old_pictures, people, photos, picture, posts,
    profile_details::COUNTS,
    sites,
    username_web::UsernameWeb,
};

const LABELS: [(&str, &str); 4] = [
    ("", "Not decided yet"),
    ("checked", "Looked at"),
    ("likely", "Probably them"),
    ("ruled_out", "Not them"),
];
const FACTS: [(&str, &str); 5] = [
    ("display_name", "Name"),
    ("location", "Says they are in"),
    ("email", "Email"),
    ("joined", "Joined"),
    ("account_id", "Account ID"),
];
const SAVE_DELAY: Duration = Duration::from_millis(800);

pub fn engine_label(name: &str) -> &'static str {
    match name {
        "native" => "Vidocq",
        "supplemental_api" => "Vidocq (extra lookup)",
        "sherlock" => "Sherlock",
        _ => "Unknown",
    }
}

pub fn label_name(key: &str) -> &'static str {
    LABELS
        .iter()
        .find(|(label, _)| *label == key)
        .map_or("", |(_, name)| name)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn removed(row: &Value) -> bool {
    row["removed"] == true
}

fn array(json: &str) -> Result<Vec<Value>, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

fn matches_filter(row: &Value, filter: &str) -> bool {
    let profile = &row["profile"];
    let details = &profile["details"];
    let label = label_name(text(&row["review"], "label"));
    [
        text(profile, "platform"),
        text(profile, "username"),
        text(profile, "url"),
        text(details, "display_name"),
        text(details, "bio"),
        text(details, "location"),
        text(&row["review"], "note"),
        label,
    ]
    .iter()
    .any(|value| value.to_lowercase().contains(filter))
}

/// Something the reviewer asked for that needs the network or another page.
pub enum Action {
    Retry,
    /// Ask again for this one check.
    RetryOne(Value),
    /// Open this page in a browser window for the user to look at.
    Open(String),
    /// Run the same search again and show what changed.
    Repeat,
    /// Put this search on the watch list, or take it off.
    Watch,
    Follow(Trail),
    /// Check this site and username in a browser window.
    Window(String, String),
    /// Look for old copies of this profile.
    OldPages(String),
    /// Have this profile ready on the page for followers.
    Follows(posts::Site, String),
    /// Have this channel ready on the page for Twitch clips.
    Clips(String),
    /// This person was just made. Have them ready on the People page.
    Built(i64),
    /// Open the Search page.
    NewSearch,
}

/// The running search's results so far.
#[derive(Default)]
enum Running {
    #[default]
    None,
    OnScreen,
    /// Another search was opened meanwhile.
    Aside(Vec<Value>, Vec<Value>),
}

#[derive(Default)]
pub struct ResultsPanel {
    /// Web pages that name the username.
    web: UsernameWeb,
    record: Option<i64>,
    rows: Vec<Value>,
    checks: Vec<Value>,
    filter: String,
    show_removed: bool,
    /// The searched names.
    query: String,
    place: history::Place,
    changes: Vec<Change>,
    pictures: HashMap<String, Option<egui::TextureHandle>>,
    edited: Option<Instant>,
    running: Running,
    /// Per row, refreshed when rows or checks change.
    leads: Vec<Vec<Trail>>,
    ties: Ties,
    trust: Vec<Trust>,
    stale: bool,
    saving: Option<Saving>,
    saved: Option<SavedPhotos>,
    /// Profile pictures that are being saved.
    downloading: Option<photos::Run>,
    /// Earlier profile pictures that are being looked for in the archive.
    digging: Option<old_pictures::Run>,
    /// Typed under "Build person".
    person_name: String,
}

/// Photos of one profile that are being saved.
pub struct Saving {
    run: photos::Run,
    /// Set when Vidocq can try again by itself.
    site: Option<&'static sites::Site>,
    username: String,
    line: String,
    looking: bool,
    /// What is saved, such as "photos".
    noun: &'static str,
}

impl Saving {
    /// `username` is whose photos or posts these are.
    pub fn new(run: photos::Run, noun: &'static str, username: String) -> Self {
        Self {
            run,
            site: None,
            username,
            line: "Opening the profile in a browser window…".into(),
            looking: true,
            noun,
        }
    }

    /// Asks for a folder first. Nothing starts without one.
    pub fn start(ctx: &egui::Context, site: &'static sites::Site, username: &str) -> Option<Self> {
        let title = dialogs::folder_name(&format!("{} - {username}", site.name));
        site.photos.as_ref()?;
        Self::run(ctx, site, username, dialogs::folder()?.join(title))
    }

    fn run(
        ctx: &egui::Context,
        site: &'static sites::Site,
        username: &str,
        folder: std::path::PathBuf,
    ) -> Option<Self> {
        let pattern = site.photos.clone()?;
        let title = format!("{} - {username}", site.name);
        let page = site.profile(username);
        let repaint = ctx.clone();
        let run = photos::start(title, page, pattern, folder, move || {
            repaint.request_repaint();
        });
        Some(Self {
            site: Some(site),
            ..Self::new(run, "photos", username.to_owned())
        })
    }
}

/// How saving photos ended, with what was missed.
pub struct SavedPhotos {
    summary: photos::Summary,
    site: Option<&'static sites::Site>,
    username: String,
    noun: &'static str,
}

impl SavedPhotos {
    /// Lists every missed photo. Returns whether to try again.
    fn show(&self, ui: &mut egui::Ui) -> bool {
        let summary = &self.summary;
        let mut again = false;
        if !summary.complete() {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(
                    super::caution_color(ui),
                    egui::RichText::new(match summary.missed.len() {
                        0 => format!("Not all {} of {} were found", self.noun, self.username),
                        1 => format!(
                            "1 {} of {} is missing",
                            self.noun.trim_end_matches('s'),
                            self.username
                        ),
                        count => format!("{count} {} of {} are missing", self.noun, self.username),
                    })
                    .strong(),
                );
                if let Some(why) = &summary.unseen {
                    ui.label(format!(
                        "There are more {} that Vidocq couldn't see. {why}.",
                        self.noun
                    ));
                }
                egui::ScrollArea::vertical()
                    .id_salt("missed_photos")
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for unread in summary.unread() {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(&unread.title);
                                ui.hyperlink_to("Look at it", &unread.link);
                                ui.weak(&unread.why);
                            });
                        }
                        for missed in &summary.missed {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(missed.date.as_deref().unwrap_or("Unknown date"));
                                ui.hyperlink_to("Look at it", &missed.link);
                                ui.weak(&missed.why);
                            });
                        }
                    });
                if self.site.is_some() {
                    again = ui
                        .button("Try the missing ones again")
                        .on_hover_text("Photos you already have are not saved twice.")
                        .clicked();
                } else {
                    ui.label("Save the same profile in the same folder again to get only the missing ones.");
                }
            });
        }
        if !summary.videos.is_empty() {
            ui.collapsing(
                format!("Videos, which are not saved: {}", summary.videos.len()),
                |ui| {
                    for video in &summary.videos {
                        ui.hyperlink(video);
                    }
                },
            );
        }
        again
    }
}

impl ResultsPanel {
    pub fn record(&self) -> Option<i64> {
        self.record
    }

    pub fn checks(&self) -> &[Value] {
        &self.checks
    }

    pub fn summary(&self) -> String {
        let matches = self.rows.iter().filter(|row| !removed(row)).count();
        let unanswered = self
            .checks
            .iter()
            .filter(|check| investigation::unanswered(check))
            .count();
        let absent = self
            .checks
            .iter()
            .filter(|check| check["outcome"] == "not_found")
            .count();
        let noun = if matches == 1 { "match" } else { "matches" };
        format!("{matches} {noun} · {unanswered} couldn't be checked · {absent} not there")
    }

    /// Clears the page for a search whose results will arrive one by one.
    pub fn begin(&mut self, database: Option<&Connection>) -> Result<(), String> {
        let previous = self.flush(database);
        self.rows.clear();
        self.checks.clear();
        self.record = None;
        self.query.clear();
        self.place = history::Place::default();
        self.changes.clear();
        self.running = Running::OnScreen;
        self.web.forget_unsaved();
        self.stale = true;
        previous
    }

    /// Also looks for pages with these usernames. Goes with the search that `begin` started.
    pub fn search_web(
        &mut self,
        ctx: &egui::Context,
        database: Option<&Connection>,
        usernames: &[String],
    ) {
        self.web.start(ctx, database, usernames);
    }

    pub fn poll_web(&mut self, database: Option<&Connection>) -> Result<(), String> {
        self.web.poll(database)
    }

    pub fn searching_web(&self) -> bool {
        self.web.busy()
    }

    pub fn progress(&mut self, output: SearchOutput) {
        match &mut self.running {
            Running::None => {}
            Running::OnScreen => {
                investigation::apply_retry(&mut self.rows, &mut self.checks, output);
                self.stale = true;
            }
            Running::Aside(rows, checks) => investigation::apply_retry(rows, checks, output),
        }
    }

    fn take_running(&mut self) -> (Vec<Value>, Vec<Value>) {
        match std::mem::take(&mut self.running) {
            Running::None => (Vec::new(), Vec::new()),
            Running::OnScreen => {
                self.edited = None;
                (
                    std::mem::take(&mut self.rows),
                    std::mem::take(&mut self.checks),
                )
            }
            Running::Aside(rows, checks) => (rows, checks),
        }
    }

    /// Saves the finished part of a stopped search. Returns false when nothing had finished.
    pub fn keep_partial(
        &mut self,
        database: Option<&Connection>,
        query: &str,
        jobs: &[investigation::Job],
        filed: Filed,
    ) -> Result<bool, String> {
        let (rows, mut checks) = self.take_running();
        if checks.is_empty() {
            self.stale = true;
            return Ok(false);
        }
        for job in jobs {
            let missing = investigation::unfinished_checks(job, &checks);
            checks.extend(missing);
        }
        let output = SearchOutput {
            rows,
            unavailable: 0,
            unfinished: 0,
            timed_out: false,
            checks,
        };
        self.show_new(database, query, output, None, filed)
            .map(|()| true)
    }

    /// Shows a new search and saves it to history. `repeats` is the earlier run it is
    /// compared with.
    pub fn show_new(
        &mut self,
        database: Option<&Connection>,
        query: &str,
        mut output: SearchOutput,
        repeats: Option<i64>,
        filed: Filed,
    ) -> Result<(), String> {
        let earlier = match (database, repeats) {
            (Some(database), Some(id)) => earlier(database, filed.person, Some(id), i64::MAX)?,
            _ => None,
        };
        let repeats = repeats.filter(|_| earlier.is_some());
        if let Some((rows, checks)) = &earlier {
            investigation::copy_origins(&mut output, checks);
            keep_reviews(&mut output.rows, rows);
        }
        // Labels and notes written while the search was running.
        keep_reviews(&mut output.rows, &self.take_running().0);
        // A problem saving the previous page must not hide the new results.
        let previous = self.flush(database);
        self.rows = output.rows;
        self.checks = output.checks;
        self.record = None;
        self.query = query.to_owned();
        self.place = history::Place::default();
        self.stale = true;
        self.changes = earlier.map_or_else(Vec::new, |(rows, checks)| {
            changes::compare(&rows, &checks, &self.rows, &self.checks)
        });
        if let Some(database) = database {
            history::store_proofs(database, &mut self.rows)?;
            let id = history::save(
                database,
                query,
                &json!(self.rows).to_string(),
                &json!(self.checks).to_string(),
            )
            .map_err(|error| error.to_string())?;
            self.record = Some(id);
            self.web.attach(Some(database), id)?;
            let linked = history::set_case(database, id, filed.case)
                .and_then(|()| history::set_person(database, id, filed.person))
                .and_then(|()| match repeats {
                    Some(repeats) => history::set_previous(database, id, repeats),
                    None => Ok(()),
                });
            linked.map_err(|error| error.to_string())?;
            self.place = history::place(database, id)
                .map_err(|error| error.to_string())?
                .unwrap_or_default();
        }
        previous
    }

    pub fn open(&mut self, database: &Connection, id: i64) -> Result<(), String> {
        self.flush(Some(database))?;
        self.load(database, id)
    }

    fn load(&mut self, database: &Connection, id: i64) -> Result<(), String> {
        let record = history::get(database, id)
            .map_err(|error| error.to_string())?
            .ok_or("This saved search no longer exists.")?;
        let (rows, checks) = (array(&record.results)?, array(&record.checks)?);
        let place = history::place(database, id)
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let earlier = earlier(database, place.filed.person, place.previous, id)?;
        if matches!(self.running, Running::OnScreen) {
            let (rows, checks) = self.take_running();
            self.running = Running::Aside(rows, checks);
        }
        self.changes = earlier.map_or_else(Vec::new, |(old_rows, old_checks)| {
            changes::compare(&old_rows, &old_checks, &rows, &checks)
        });
        self.query = record.usernames;
        self.place = place;
        self.rows = rows;
        self.checks = checks;
        self.record = Some(id);
        self.stale = true;
        Ok(())
    }

    /// Adds retried answers to the search they came from, even if another one is now on screen.
    pub fn finish_retry(
        &mut self,
        database: Option<&Connection>,
        record: Option<i64>,
        output: SearchOutput,
    ) -> Result<(), String> {
        let mut previous = Ok(());
        if record != self.record {
            let (Some(database), Some(id)) = (database, record) else {
                return Err("The retried search is no longer available.".into());
            };
            previous = self.flush(Some(database));
            self.load(database, id)?;
        }
        investigation::apply_retry(&mut self.rows, &mut self.checks, output);
        self.edited = Some(Instant::now());
        self.stale = true;
        self.flush(database).and(previous)
    }

    /// The history entry behind this page was deleted or replaced.
    pub fn detach(&mut self) {
        self.record = None;
        self.edited = None;
        self.web.detach();
    }

    pub fn flush(&mut self, database: Option<&Connection>) -> Result<(), String> {
        // Edits made during a search are saved together with it.
        if self.edited.take().is_none() || matches!(self.running, Running::OnScreen) {
            return Ok(());
        }
        let (Some(database), Some(id)) = (database, self.record) else {
            return Err("Changes to these results are not saved in history.".into());
        };
        history::store_proofs(database, &mut self.rows)?;
        match history::update(
            database,
            id,
            &json!(self.rows).to_string(),
            &json!(self.checks).to_string(),
        ) {
            Ok(true) => Ok(()),
            Ok(false) => Err("This search was deleted, so changes to it were not saved.".into()),
            Err(error) => Err(format!("Changes could not be saved ({error}).")),
        }
    }

    /// Saves edits shortly after typing stops.
    pub fn autosave(
        &mut self,
        ctx: &egui::Context,
        database: Option<&Connection>,
    ) -> Result<(), String> {
        match self.edited {
            Some(edited) if edited.elapsed() >= SAVE_DELAY => self.flush(database),
            Some(_) => {
                ctx.request_repaint_after(SAVE_DELAY);
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub fn filed(&self) -> Filed {
        self.place.filed
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    fn export(&self, kind: &str) -> Option<String> {
        let (label, extension) = match kind {
            "json" => ("Raw data", "json"),
            _ => ("Spreadsheet", "csv"),
        };
        let path = match dialogs::save(label, extension, &format!("Vidocq - {}", self.query))? {
            Ok(path) => path,
            Err(error) => return Some(error),
        };
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| !removed(row))
            .cloned()
            .collect();
        let written = match kind {
            "json" => {
                let trust = leads::trust(&rows);
                for (row, trust) in rows.iter_mut().zip(trust) {
                    row["trust"] = json!(trust.label());
                }
                export::write(&path, &rows, false)
            }
            "csv" => export::write(&path, &rows, true),
            _ => export::write_checks(&path, &self.checks),
        };
        Some(match written {
            Ok(()) => "Saved.".into(),
            Err(error) => format!("The file could not be saved ({error})."),
        })
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        busy: bool,
        watched: bool,
        status: &mut String,
    ) -> Option<Action> {
        if std::mem::take(&mut self.stale) {
            self.leads = leads::suggest(&self.rows, &self.checks);
            self.ties = leads::ties(&self.rows);
            self.trust = leads::trust(&self.rows);
        }
        show_saving(ui, &mut self.saving, &mut self.saved, status);
        let mut action = None;
        if self.rows.is_empty() && self.checks.is_empty() {
            ui.heading("Results");
            if busy {
                ui.label("Searching. Accounts show up here as soon as they are found.");
            } else {
                ui.label(
                    "Nothing here yet. Search for a username first, or open one from History.",
                );
                if ui.button("Go to Search").clicked() {
                    action = Some(Action::NewSearch);
                }
            }
            return action;
        }
        ui.horizontal_wrapped(|ui| {
            ui.heading(if self.query.is_empty() {
                "Results so far".to_owned()
            } else {
                format!("Results for {}", self.query)
            });
            ui.weak(&self.place.created);
        });
        self.show_totals(ui);
        ui.label(
            "\"Found\" means an account with that name exists. It does not prove who owns it.",
        );
        ui.horizontal_wrapped(|ui| {
            action = self.show_buttons(ui, database, busy, watched, status);
            self.show_save_pictures(ui, busy, status);
            self.show_save_old_pictures(ui, busy, status);
        });
        let hidden = self.rows.iter().filter(|row| removed(row)).count();
        if self.rows.len() > 4 || hidden > 0 || !self.filter.is_empty() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text("Look for a word in these results")
                        .desired_width(300.0),
                );
                if hidden > 0 {
                    ui.checkbox(&mut self.show_removed, format!("Show hidden ({hidden})"));
                }
            });
        }
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Err(problem) = self.web.show(ui, database, self.record) {
                    *status = problem;
                }
                self.show_changes(ui);
                self.show_connections(ui);
                match self.show_matches(ui, database, busy, status) {
                    Some(wanted) => action = Some(wanted),
                    None => ui.add_space(6.0),
                }
                if let Some(wanted) = self.show_unanswered(ui, busy) {
                    action = Some(wanted);
                }
            });
        action
    }

    /// Every check failed to connect, so the problem is probably this computer's internet.
    pub fn offline(&self) -> bool {
        let failed = |check: &&Value| check["outcome"] == "network_error";
        let count = self.checks.iter().filter(failed).count();
        count > 0
            && self
                .checks
                .iter()
                .all(|check| failed(&check) || !investigation::retryable(check))
            && self.rows.is_empty()
            && self
                .checks
                .iter()
                .all(|check| check["outcome"] != "not_found")
    }

    fn show_totals(&self, ui: &mut egui::Ui) {
        if self.offline() {
            ui.colored_label(ui.visuals().error_fg_color, super::OFFLINE);
        }
        let found = self.rows.iter().filter(|row| !removed(row)).count();
        let count = |wanted: fn(&Value) -> bool| self.checks.iter().filter(|c| wanted(c)).count();
        let failed = count(investigation::unanswered);
        let absent = count(|check| check["outcome"] == "not_found");
        ui.horizontal_wrapped(|ui| {
            let (good, caution) = (super::good_color(ui), super::caution_color(ui));
            ui.label(
                egui::RichText::new(format!("{found} found"))
                    .color(good)
                    .strong(),
            );
            ui.label("·");
            let text = egui::RichText::new(format!("{failed} couldn't be checked"));
            ui.label(if failed > 0 {
                text.color(caution)
            } else {
                text
            });
            ui.label("·");
            ui.label(format!("{absent} not there"));
        });
    }

    fn show_buttons(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        busy: bool,
        watched: bool,
        status: &mut String,
    ) -> Option<Action> {
        let mut action = None;
        let (Some(database), Some(id)) = (database, self.record) else {
            return None;
        };
        if ui.button("Save report").clicked() {
            if let Err(error) = self.flush(Some(database)) {
                *status = error;
            }
            let title = format!("Vidocq report - {}", self.query);
            let search = [(id, self.query.clone())];
            if let Some(message) = library::save_report(database, &title, "", &search, &[], None) {
                *status = message;
            }
        }
        let button = ui
            .add_enabled(
                !busy && !self.checks.is_empty(),
                egui::Button::new("Search again and compare"),
            )
            .on_hover_text("Runs the same search again and shows what is different now.");
        if button.clicked() {
            action = Some(Action::Repeat);
        }
        // A person has "Check everything now" on the People page instead.
        if self.place.filed.person.is_none() && !self.checks.is_empty() {
            let (label, hint) = if watched {
                ("Watched", "Click to take this search off the watch list.")
            } else {
                (
                    "Watch this search",
                    "Adds it to the watch list under More tools, where you can check it again.",
                )
            };
            let button = ui.selectable_label(watched, label).on_hover_text(hint);
            if button.clicked() {
                action = Some(Action::Watch);
            }
        }
        ui.menu_button("Save as…", |ui| {
            for (label, kind) in [
                ("Spreadsheet of accounts found", "csv"),
                ("Spreadsheet of every site asked", "checks"),
                ("Raw data (JSON)", "json"),
            ] {
                if ui.button(label).clicked() {
                    ui.close_menu();
                    if let Some(message) = self.export(kind) {
                        *status = message;
                    }
                }
            }
        });
        if let Ok(cases) = history::cases(database)
            && !cases.is_empty()
            && let Some(case) = library::case_menu(ui, &cases, self.place.filed.case)
        {
            match history::set_case(database, id, case) {
                Ok(()) => self.place.filed.case = case,
                Err(error) => *status = error.to_string(),
            }
        }
        if !busy && self.rows.iter().any(|row| !removed(row)) {
            action = self.show_build(ui, database, status).or(action);
        }
        action
    }

    /// Saves the profile pictures of all matches that are not hidden.
    fn show_save_pictures(&mut self, ui: &mut egui::Ui, busy: bool, status: &mut String) {
        if self.downloading.is_some() {
            if ui.button("Stop saving pictures").clicked() {
                self.downloading = None;
                *status = "Stopped. Pictures that were already saved are kept.".into();
            }
            return;
        }
        if busy || self.rows.iter().all(removed) {
            return;
        }
        // One at a time, because both tell how far they are in the same line.
        let button = ui
            .add_enabled(self.digging.is_none(), egui::Button::new("Save pictures"))
            .on_hover_text(
                "Saves the profile picture of every account that is not hidden, in the largest \
                 size the site shows to everyone. The pictures belong to the person who made them.",
            );
        if !button.clicked() {
            return;
        }
        let wanted = media::wanted(&self.rows);
        if wanted.is_empty() {
            *status = "None of these accounts came with a picture.".into();
            return;
        }
        let Some(root) = media::root() else {
            *status = "Vidocq has no folder on this computer to work in.".into();
            return;
        };
        *status = format!("Saving pictures. 0 of {} done…", wanted.len());
        let repaint = ui.ctx().clone();
        self.downloading = Some(media::start(wanted, root, move || {
            repaint.request_repaint();
        }));
    }

    /// Saves earlier profile pictures of all matches that are not hidden.
    fn show_save_old_pictures(&mut self, ui: &mut egui::Ui, busy: bool, status: &mut String) {
        if self.digging.is_some() {
            if ui.button("Stop saving old pictures").clicked() {
                self.digging = None;
                *status = "Stopped. Old pictures that were already saved are kept.".into();
            }
            return;
        }
        if busy || self.rows.iter().all(removed) {
            return;
        }
        let ready = self.downloading.is_none() && self.rows.iter().any(old_pictures::has_link);
        let button = ui
            .add_enabled(ready, egui::Button::new("Save old pictures"))
            .on_hover_text(
                "Looks for earlier profile pictures in the copies that the Wayback Machine kept. \
                 The links of all accounts that are not hidden are sent to web.archive.org. \
                 This can take a few minutes for each account.",
            );
        if !button.clicked() {
            return;
        }
        let Some(root) = media::root() else {
            *status = "Vidocq has no folder on this computer to work in.".into();
            return;
        };
        *status = "Asking the archive for old copies…".into();
        let repaint = ui.ctx().clone();
        let profiles = old_pictures::profiles(&self.rows);
        self.digging = Some(old_pictures::start(profiles, root, move || {
            repaint.request_repaint();
        }));
    }

    pub fn saving_pictures(&self) -> bool {
        self.downloading.is_some() || self.digging.is_some()
    }

    fn poll_old_pictures(&mut self, status: &mut String) {
        while let Some(run) = &self.digging {
            match run.steps.try_recv() {
                Ok(step) => {
                    *status = old_pictures::describe(&step);
                    if matches!(step, old_pictures::Step::Done(_)) {
                        self.digging = None;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    *status = "Something went wrong. Try again.".into();
                    self.digging = None;
                }
            }
        }
    }

    /// Tells how far saving pictures is, on every page.
    pub fn poll_pictures(&mut self, status: &mut String) {
        self.poll_old_pictures(status);
        while let Some(run) = &self.downloading {
            match run.steps.try_recv() {
                Ok(photos::Step::Saved(count, all)) => {
                    *status = format!("Saving pictures. {count} of {all} done…");
                }
                Ok(photos::Step::Done(result)) => {
                    *status = match result {
                        Ok(summary) => media::describe(&summary),
                        Err(problem) => format!("The pictures could not be saved. {problem}."),
                    };
                    self.downloading = None;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    *status = "Something went wrong. Try again.".into();
                    self.downloading = None;
                }
            }
        }
    }

    /// Makes one person out of the matches and the accounts they mention.
    fn show_build(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        status: &mut String,
    ) -> Option<Action> {
        let mut action = None;
        let menu = ui.menu_button("Build person", |ui| {
            ui.set_min_width(280.0);
            let (found, mentioned) = people::from_search(&self.rows, &self.checks);
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.person_name).hint_text("Name of the person"),
            );
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let noun = |count| if count == 1 { "account" } else { "accounts" };
            ui.label(format!(
                "{} found {}, {} mentioned {}",
                found.len(),
                noun(found.len()),
                mentioned.len(),
                noun(mentioned.len())
            ));
            ui.weak("Some can belong to somebody else. You can remove those under People.");
            let name = self.person_name.trim();
            let all = [found, mentioned].concat();
            let ready = !name.is_empty() && !all.is_empty();
            let button = ui.add_enabled(ready, egui::Button::new("Add this person"));
            if button.clicked() || (enter && ready) {
                ui.close_menu();
                *status = match people::build(database, name, &all) {
                    Ok((person, added)) => {
                        action = Some(Action::Built(person));
                        format!("Added {added} {} to person {name}.", noun(added))
                    }
                    Err(error) => error,
                };
            }
        });
        // Each time it opens, it starts with the searched name.
        if menu.inner.is_none() {
            self.person_name.clone_from(&self.query);
        }
        action
    }

    fn show_changes(&self, ui: &mut egui::Ui) {
        if self.place.previous.is_none() {
            return;
        }
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            show_change_list(ui, &self.changes);
        });
        ui.add_space(6.0);
    }

    /// Which account led to which.
    fn show_connections(&mut self, ui: &mut egui::Ui) {
        let steps = self.ties.tree(&self.rows);
        if steps.is_empty() {
            return;
        }
        let mut wanted = None;
        egui::CollapsingHeader::new(format!("How these accounts connect ({})", steps.len()))
            .id_salt("connections")
            .default_open(steps.len() <= 12)
            .show(ui, |ui| {
                ui.weak("These are hints, not proof. Click a name to see only that account.");
                for step in &steps {
                    let profile = &self.rows[step.row]["profile"];
                    ui.horizontal(|ui| {
                        if step.depth > 0 {
                            let size = egui::vec2(24.0 * step.depth as f32, 20.0);
                            let (area, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                            let line = ui.visuals().widgets.noninteractive.fg_stroke;
                            let corner = egui::pos2(area.right() - 14.0, area.center().y);
                            let painter = ui.painter();
                            painter.line_segment([egui::pos2(corner.x, area.top()), corner], line);
                            painter
                                .line_segment([corner, egui::pos2(area.right(), corner.y)], line);
                        }
                        let name = format!(
                            "{} / {}",
                            sites::title(text(profile, "platform")),
                            text(profile, "username")
                        );
                        if ui.link(name).clicked() {
                            wanted = Some(text(profile, "url").to_owned());
                        }
                        if !step.why.is_empty() {
                            ui.add(egui::Label::new(egui::RichText::new(&step.why).weak()).wrap());
                        }
                    });
                }
            });
        if let Some(url) = wanted {
            self.filter = url;
        }
        ui.add_space(6.0);
    }

    fn show_unanswered(&self, ui: &mut egui::Ui, busy: bool) -> Option<Action> {
        if self.checks.is_empty() {
            if !self.rows.is_empty() {
                ui.weak(
                    "This search was saved by an older version, so its failed checks were not kept.",
                );
            }
            return None;
        }
        let mut failed: Vec<_> = self
            .checks
            .iter()
            .filter(|check| investigation::unanswered(check))
            .collect();
        if failed.is_empty() {
            return None;
        }
        failed.sort_by_key(|check| {
            (
                text(check, "platform").to_lowercase(),
                text(check, "username"),
            )
        });
        let repeatable = failed
            .iter()
            .filter(|check| investigation::retryable(check))
            .count();
        let mut action = None;
        egui::CollapsingHeader::new(format!("Couldn't check ({})", failed.len()))
            .id_salt("unanswered_checks")
            .default_open(true)
            .show(ui, |ui| {
                ui.label("These sites gave no answer. An account may still exist there.");
                if repeatable > 0 {
                    let button = egui::Button::new(format!("Try these again ({repeatable})"));
                    if ui.add_enabled(!busy, button).clicked() {
                        action = Some(Action::Retry);
                    }
                }
                egui::ScrollArea::vertical()
                    .id_salt("unanswered_list")
                    .max_height(170.0)
                    .show(ui, |ui| {
                        egui::Grid::new("unanswered_grid")
                            .striped(true)
                            .spacing([18.0, 4.0])
                            .show(ui, |ui| {
                                for check in failed {
                                    ui.label(text(check, "platform"));
                                    ui.label(text(check, "username"));
                                    ui.horizontal(|ui| {
                                        if investigation::retryable(check) {
                                            let button = egui::Button::new("Retry").small();
                                            if ui.add_enabled(!busy, button).clicked() {
                                                action = Some(Action::RetryOne(check.clone()));
                                            }
                                        }
                                        if investigation::window_helps(check) {
                                            let button =
                                                egui::Button::new("Check in a window").small();
                                            let clicked = ui
                                                .add_enabled(!busy, button)
                                                .on_hover_text(
                                                    "Opens the page in a browser window, where you \
                                                     can answer if the site asks whether you are a \
                                                     person.",
                                                )
                                                .clicked();
                                            if clicked {
                                                action = Some(Action::Window(
                                                    text(check, "platform").into(),
                                                    text(check, "username").into(),
                                                ));
                                            }
                                        } else if let Some(page) =
                                            investigation::page_to_open(check)
                                        {
                                            let clicked = ui
                                                .small_button("Open in browser window")
                                                .on_hover_text(
                                                    "Opens the page for you to look at. Vidocq \
                                                     does not read what it shows.",
                                                )
                                                .clicked();
                                            if clicked {
                                                action = Some(Action::Open(page));
                                            }
                                        }
                                    });
                                    let mut reason = investigation::describe(check).to_owned();
                                    if let Some(wait) = check["retry_after_seconds"].as_u64() {
                                        reason.push_str(&format!(
                                            ", try again in {} min",
                                            wait.div_ceil(60).max(1)
                                        ));
                                    }
                                    if let Some(problem) = check["window_problem"].as_str() {
                                        reason = problem.to_owned();
                                    }
                                    let label = ui.label(reason);
                                    if let Some(code) = check["http_status"].as_u64() {
                                        label.on_hover_text(format!(
                                            "Technical detail: HTTP {code}"
                                        ));
                                    }
                                    ui.weak(engine_label(text(check, "engine")));
                                    ui.end_row();
                                }
                            });
                    });
            });
        ui.add_space(6.0);
        action
    }

    fn show_matches(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        busy: bool,
        status: &mut String,
    ) -> Option<Action> {
        let filter = self.filter.trim().to_lowercase();
        let mut order: Vec<_> = (0..self.rows.len())
            .filter(|&index| {
                let row = &self.rows[index];
                (self.show_removed || !removed(row)) && matches_filter(row, &filter)
            })
            .collect();
        order.sort_by_key(|&index| text(&self.rows[index]["profile"], "platform").to_owned());
        if order.is_empty() {
            ui.label(if filter.is_empty() {
                "No accounts found."
            } else {
                "Nothing here contains that word."
            });
        }
        let mut edited = false;
        let mut action = None;
        for index in order {
            ui.push_id(index, |ui| {
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    let sign = (self.rows.len() > 1)
                        .then(|| (self.ties.sign(index), self.ties.clues(index)));
                    let leads = self.leads.get(index).map_or(&[][..], Vec::as_slice);
                    let small = text(&self.rows[index]["profile"]["picture"], "small");
                    let picture = if small.is_empty() {
                        None
                    } else {
                        if !self.pictures.contains_key(small) {
                            let loaded = picture::pixels(small).map(|(size, pixels)| {
                                let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
                                ui.ctx().load_texture("profile", image, Default::default())
                            });
                            self.pictures.insert(small.to_owned(), loaded);
                        }
                        self.pictures[small].clone()
                    };
                    ui.horizontal_top(|ui| {
                        if let Some(picture) = &picture {
                            ui.image((picture.id(), egui::vec2(56.0, 56.0)));
                        }
                        ui.vertical(|ui| {
                            let trust = self.trust.get(index).copied().unwrap_or_default();
                            let row = &mut self.rows[index];
                            let hidden = removed(row);
                            edited |= show_match(ui, row, trust, sign.as_ref());
                            // Hidden matches confirm nothing.
                            self.stale |= removed(row) != hidden;
                            if let Some(database) = database
                                && let Some(message) = show_proof(ui, database, &self.rows[index])
                            {
                                *status = message;
                            }
                            if let Some(database) = database
                                && !busy
                                && let Some(member) =
                                    people::Member::from_row(&self.rows[index], &self.checks)
                            {
                                let name = text(&self.rows[index]["profile"], "username");
                                if let Some(message) = people::menu(ui, database, &member, name) {
                                    *status = message;
                                }
                            }
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                        show_photos(ui, &self.rows[index]["profile"], &mut self.saving);
                        let button = ui.small_button("See old versions").on_hover_text(
                            "Looks for copies of this profile from earlier, kept by the Wayback Machine.",
                        );
                        if button.clicked() {
                            let link = text(&self.rows[index]["profile"], "url").to_owned();
                            action = Some(Action::OldPages(link));
                        }
                        let profile = &self.rows[index]["profile"];
                        if let Some(site) = posts::Site::find(text(profile, "platform"))
                            && ui
                                .small_button("Save follows")
                                .on_hover_text(
                                    "Opens the page that saves whom this profile follows and who follows it.",
                                )
                                .clicked()
                        {
                            let name = text(profile, "username").to_owned();
                            action = Some(Action::Follows(site, name));
                        }
                        if clips::has_clips(text(profile, "platform"))
                            && ui
                                .small_button("Save clips")
                                .on_hover_text(
                                    "Opens the page that lists the clips of this channel and saves their thumbnails.",
                                )
                                .clicked()
                        {
                            action = Some(Action::Clips(text(profile, "username").to_owned()));
                        }
                    });
                    if let Some(lead) = show_leads(ui, leads, busy) {
                        action = Some(Action::Follow(lead));
                    }
                });
            });
        }
        if edited {
            self.edited = Some(Instant::now());
        }
        action
    }
}

/// Offers to save a profile's public photos.
fn show_photos(ui: &mut egui::Ui, profile: &Value, saving: &mut Option<Saving>) {
    let (platform, username) = (text(profile, "platform"), text(profile, "username"));
    let Some(site) = sites::find(platform) else {
        return;
    };
    if site.photos.is_none() {
        return;
    }
    let button = egui::Button::new("Save photos").small();
    let clicked = ui
        .add_enabled(saving.is_none(), button)
        .on_hover_text(
            "Opens the profile in a browser window and saves the photos everyone can see. \
                 Do it again later to get only the new ones. The photos belong to the person who \
                 made them, so ask before you share them.",
        )
        .clicked();
    if clicked {
        *saving = Saving::start(ui.ctx(), site, username);
    }
}

/// How far saving photos is. It goes on while other results are open.
pub fn show_saving(
    ui: &mut egui::Ui,
    saving: &mut Option<Saving>,
    saved: &mut Option<SavedPhotos>,
    status: &mut String,
) {
    let Some(current) = saving else {
        if let Some(last) = saved
            && last.show(ui)
            && let Some(site) = last.site
        {
            status.clear();
            let folder = last.summary.folder.clone();
            *saving = Saving::run(ui.ctx(), site, &last.username, folder);
        }
        return;
    };
    // What the last run missed says nothing about this one.
    *saved = None;
    let mut done = None;
    while let Ok(step) = current.run.steps.try_recv() {
        match step {
            photos::Step::NeedsPerson => {
                current.line = "Look at the browser window that opened. The site wants to know that you are a person. If the question doesn't go away in a few seconds, a second, normal window opens. Answer it there, and close that window when the question is gone. Vidocq then goes on by itself. Or press \"That's enough\" to save only the photos found so far.".into();
            }
            photos::Step::NeedsLogin => {
                current.line = "Log in in the browser window that opened. Vidocq waits for you and goes on by itself.".into();
            }
            photos::Step::Found(count) => {
                current.line =
                    format!("Looking through the page. {count} {} so far…", current.noun);
            }
            photos::Step::Saved(count, all) => {
                current.looking = false;
                current.line = format!("Saving {count} of {all}…");
            }
            photos::Step::Highlight { number, all, photo } => {
                current.line = match photo {
                    0 => format!("Highlight {number}/{all}…"),
                    _ => format!("Highlight {number}/{all}, photo {photo}…"),
                };
            }
            photos::Step::Again(count) => {
                current.line = format!("Trying {count} missing {} again…", current.noun);
            }
            photos::Step::Done(result) => done = Some(result),
        }
    }
    let mut stop = false;
    ui.horizontal_wrapped(|ui| {
        ui.spinner();
        ui.label(&current.line);
        if current.looking && ui.small_button("That's enough, save these").clicked() {
            current.run.enough();
        }
        stop = ui.small_button("Stop").clicked();
    });
    match done {
        Some(Ok(summary)) => {
            *status = summary.describe(current.noun);
            if summary.new + summary.already > 0 {
                dialogs::show(&summary.folder);
            }
            *saved = Some(SavedPhotos {
                summary,
                site: current.site,
                username: current.username.clone(),
                noun: current.noun,
            });
            *saving = None;
        }
        Some(Err(problem)) => {
            *status = format!("The {} could not be saved. {problem}.", current.noun);
            *saving = None;
        }
        None if stop => {
            *status = "Stopped. Files that were already saved are still in the folder.".into();
            *saving = None;
        }
        None => {}
    }
}

fn show_leads(ui: &mut egui::Ui, leads: &[Trail], busy: bool) -> Option<Trail> {
    let mut follow = None;
    if !leads.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label("This profile mentions:");
            show_word(ui, Trust::Inferred);
            for lead in leads {
                let (label, help) = match lead {
                    Trail::Account(lead) => (
                        format!("Look up {} on {}", lead.username, lead.platform),
                        &*format!(
                            "Found on {}. It can be another account of the same person, or somebody else.",
                            lead.source
                        ),
                    ),
                    Trail::Name(name) => (
                        format!("Search for {name}"),
                        "Puts this name in the search box. It can be somebody else.",
                    ),
                    Trail::Website(host) => (
                        format!("Who runs {host}?"),
                        "Shows who registered this website and when.",
                    ),
                    Trail::Email(address) => (
                        format!("Check {address}"),
                        "Shows whether this is a throwaway address. Nobody gets an email.",
                    ),
                };
                let ready = !busy || !matches!(lead, Trail::Account(_));
                let button = ui.add_enabled(ready, egui::Button::new(label));
                if button.on_hover_text(help).clicked() {
                    follow = Some(lead.clone());
                }
            }
        });
    }
    follow
}

/// The short facts and numbers of a profile, each with its label.
pub fn facts(details: &Value) -> Vec<(&'static str, String)> {
    let texts = FACTS
        .into_iter()
        .map(|(key, label)| (label, text(details, key).to_owned()))
        .filter(|(_, value)| !value.is_empty());
    let counts = COUNTS
        .into_iter()
        .filter_map(|(key, label)| Some((label, grouped(details[key].as_u64()?))));
    texts.chain(counts).collect()
}

/// What the profile says about itself.
pub fn show_details(ui: &mut egui::Ui, details: &Value, trust: Trust) {
    let word = trust.word();
    let facts: Vec<_> = facts(details)
        .into_iter()
        .map(|(label, value)| format!("{label}: {value} ({word})"))
        .collect();
    if !facts.is_empty() {
        ui.add(egui::Label::new(facts.join("  ·  ")).wrap());
    }
    let bio = text(details, "bio");
    if !bio.is_empty() {
        ui.add(egui::Label::new(format!("Bio ({word}): {bio}")).wrap());
    }
    let links = details["links"].as_array();
    if let Some(links) = links.filter(|links| !links.is_empty()) {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Links ({word}):"));
            for link in links.iter().filter_map(Value::as_str) {
                ui.hyperlink_to(link, link);
            }
        });
    }
    for (source, links) in found_links(details) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Links on");
            ui.hyperlink_to(source, source);
            ui.label(format!("({word}):"));
            for link in links {
                ui.hyperlink_to(link, link);
            }
        });
    }
}

/// The links from other pages of the account, under the page that shows them.
pub fn found_links(details: &Value) -> Vec<(&str, Vec<&str>)> {
    let mut pages: Vec<(&str, Vec<&str>)> = Vec::new();
    for item in details["found_links"].as_array().into_iter().flatten() {
        let (url, source) = (text(item, "url"), text(item, "source"));
        match pages.iter_mut().find(|(page, _)| *page == source) {
            Some((_, links)) => links.push(url),
            None => pages.push((source, vec![url])),
        }
    }
    pages
}

pub fn show_trust(ui: &mut egui::Ui, trust: Trust) {
    ui.colored_label(trust_color(ui, trust), trust.label());
}

pub fn show_word(ui: &mut egui::Ui, trust: Trust) {
    ui.colored_label(trust_color(ui, trust), trust.word());
}

fn trust_color(ui: &egui::Ui, trust: Trust) -> egui::Color32 {
    match trust {
        Trust::Confirmed => super::good_color(ui),
        Trust::Inferred => super::caution_color(ui),
        Trust::Found => ui.visuals().weak_text_color(),
    }
}

fn show_match(
    ui: &mut egui::Ui,
    row: &mut Value,
    trust: Trust,
    sign: Option<&(Sign, Vec<String>)>,
) -> bool {
    let mut edited = false;
    let profile = &row["profile"];
    let details = &profile["details"];
    let url = text(profile, "url").to_owned();
    ui.horizontal_wrapped(|ui| {
        ui.strong(sites::title(text(profile, "platform")));
        ui.label(text(profile, "username"));
        let origin = match row["discovery_method"].as_str() {
            Some("handle_variant") => "similar spelling of",
            Some("linked_profile") => "linked from",
            _ => "",
        };
        if !origin.is_empty() {
            let seeds: Vec<_> = row["derived_from"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            ui.weak(format!("{origin} {}", seeds.join(", ")));
        }
        ui.hyperlink_to("Open page", &url);
        if ui.small_button("Copy link").clicked() {
            ui.ctx().copy_text(url.clone());
        }
    });
    show_trust(ui, trust);
    show_details(ui, details, trust);
    if let Some((sign, clues)) = sign {
        ui.horizontal_wrapped(|ui| {
            ui.label("Same person as another account here?");
            let (label, color, help) = match sign {
                Sign::Strong => (
                    "Strong sign",
                    super::good_color(ui),
                    "Two accounts link to each other. Only somebody with access to both can do \
                     that. It can still be partners, friends or a company.",
                ),
                Sign::Weak => (
                    "Weak sign",
                    super::caution_color(ui),
                    "Anyone can copy a name, a picture or a bio, or link to somebody else's account.",
                ),
                Sign::None => (
                    "No signs",
                    ui.visuals().weak_text_color(),
                    "Only the username matches. Many people can use the same one.",
                ),
            };
            ui.colored_label(color, label).on_hover_text(help);
            if !clues.is_empty() {
                show_word(ui, Trust::Inferred);
                ui.add(egui::Label::new(clues.join("  ·  ")).wrap());
            }
        });
    }
    if let Some(engines) = row["disputed_by"].as_array() {
        let engines: Vec<_> = engines
            .iter()
            .filter_map(Value::as_str)
            .map(engine_label)
            .collect();
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("Careful: {} found no account here.", engines.join(", ")),
        );
    }
    let found: Vec<_> = match row["evidence"].as_array() {
        Some(evidence) => evidence
            .iter()
            .map(|item| {
                let engine = engine_label(text(item, "engine"));
                match text(item, "checked_at") {
                    "" => engine.to_owned(),
                    time => format!(
                        "{engine} at {} UTC",
                        time.replace('T', " ").trim_end_matches('Z')
                    ),
                }
            })
            .collect(),
        None => row["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|source| engine_label(text(source, "name")).to_owned())
            .collect(),
    };
    ui.weak(format!("Found by {}", found.join(", ")));

    let current = text(&row["review"], "label").to_owned();
    let mut label = current.clone();
    let mut note = text(&row["review"], "note").to_owned();
    let hidden = removed(row);
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("review_label")
            .selected_text(label_name(&current))
            .show_ui(ui, |ui| {
                for (key, name) in LABELS {
                    ui.selectable_value(&mut label, key.to_owned(), name);
                }
            });
        let note_changed = ui
            .add(
                egui::TextEdit::singleline(&mut note)
                    .hint_text("Write a note")
                    .desired_width(300.0),
            )
            .changed();
        if note_changed || label != current {
            row["review"] = json!({"label":label,"note":note});
            edited = true;
        }
        if ui
            .small_button(if hidden { "Put back" } else { "Hide" })
            .clicked()
        {
            row["removed"] = json!(!hidden);
            edited = true;
        }
    });
    edited
}

/// A button per saved answer. Returns a message for the status bar.
fn show_proof(ui: &mut egui::Ui, database: &Connection, row: &Value) -> Option<String> {
    let item = row["evidence"].as_array()?.iter().find(|item| {
        let proof = &item["proof"];
        proof["sha256"].is_string() && proof.get("body").is_none()
    })?;
    let sha256 = text(&item["proof"], "sha256");
    let clicked = ui
        .small_button("Save proof")
        .on_hover_text(
            "Saves the page as Vidocq saw it when this account was found. \
             Useful if the account is deleted later.",
        )
        .clicked();
    if !clicked {
        return None;
    }
    let body = match history::proof(database, sha256) {
        Ok(body) => body,
        Err(error) => return Some(error),
    };
    let profile = &row["profile"];
    let name = format!(
        "Proof - {} - {} - {}",
        sites::title(text(profile, "platform")),
        text(profile, "username"),
        text(item, "checked_at").get(..10).unwrap_or_default()
    );
    // Saved as text, so opening it never runs a stranger's web page.
    let path = match dialogs::save("Text file", "txt", &name)? {
        Ok(path) => path,
        Err(error) => return Some(error),
    };
    Some(match export::write_bytes(&path, &body) {
        Ok(()) => format!("Proof saved, unchanged since it was found. Fingerprint: {sha256}"),
        Err(error) => format!("The proof could not be saved ({error})."),
    })
}

pub type Saved = (Vec<Value>, Vec<Value>);

/// The matches and checks of a saved search, if it still exists.
pub fn saved(database: &Connection, id: i64) -> Result<Option<Saved>, String> {
    match history::get(database, id).map_err(|error| error.to_string())? {
        Some(record) => Ok(Some((array(&record.results)?, array(&record.checks)?))),
        None => Ok(None),
    }
}

/// What an earlier run is compared with: its rows and checks, with each account's latest real
/// answer, so one failed check doesn't hide a later change.
#[allow(clippy::type_complexity)]
fn earlier(
    database: &Connection,
    person: Option<i64>,
    previous: Option<i64>,
    before: i64,
) -> Result<Option<(Vec<Value>, Vec<Value>)>, String> {
    let Some(previous) = previous else {
        return Ok(None);
    };
    let Some(person) = person else {
        return latest_answers(database, previous);
    };
    let searches = history::person_searches(database, person).map_err(|error| error.to_string())?;
    let mut runs = Vec::new();
    for (id, _) in searches.iter().filter(|(id, _)| *id < before) {
        runs.extend(saved(database, *id)?);
    }
    if runs.is_empty() {
        return Ok(None);
    }
    let (mut rows, mut checks) = (Vec::new(), Vec::new());
    let mut settled = BTreeSet::new();
    for (run_rows, run_checks) in &runs {
        let answered: BTreeSet<_> = run_checks
            .iter()
            .filter(|check| !investigation::unanswered(check))
            .map(investigation::account_key)
            .filter(|key| !settled.contains(key))
            .collect();
        rows.extend(
            run_rows
                .iter()
                .filter(|row| answered.contains(&investigation::account_key(&row["profile"])))
                .cloned(),
        );
        checks.extend(
            run_checks
                .iter()
                .filter(|check| answered.contains(&investigation::account_key(check)))
                .cloned(),
        );
        settled.extend(answered);
    }
    // Accounts that never gave an answer.
    checks.extend(
        runs[0]
            .1
            .iter()
            .filter(|check| !settled.contains(&investigation::account_key(check)))
            .cloned(),
    );
    Ok(Some((rows, checks)))
}

/// A saved search in which accounts without an answer have the one from the searches it repeats.
#[allow(clippy::type_complexity)]
fn latest_answers(
    database: &Connection,
    mut id: i64,
) -> Result<Option<(Vec<Value>, Vec<Value>)>, String> {
    let Some((mut rows, mut checks)) = saved(database, id)? else {
        return Ok(None);
    };
    let answered = |checks: &[Value]| -> BTreeSet<_> {
        let real = checks
            .iter()
            .filter(|check| !investigation::unanswered(check));
        real.map(investigation::account_key).collect()
    };
    let settled = answered(&checks);
    let mut waiting: BTreeSet<_> = checks.iter().map(investigation::account_key).collect();
    waiting.retain(|key| !settled.contains(key));
    while !waiting.is_empty() {
        let place = history::place(database, id).map_err(|error| error.to_string())?;
        // Always an older one, so this ends even in a damaged history.
        let older = place.and_then(|place| place.previous);
        let Some(older) = older.filter(|older| *older < id) else {
            break;
        };
        let Some((old_rows, old_checks)) = saved(database, older)? else {
            break;
        };
        let mut now = answered(&old_checks);
        now.retain(|key| waiting.remove(key));
        let of_row = |row: &Value| now.contains(&investigation::account_key(&row["profile"]));
        let of_check = |check: &Value| now.contains(&investigation::account_key(check));
        rows.retain(|row| !of_row(row));
        checks.retain(|check| !of_check(check));
        rows.extend(old_rows.into_iter().filter(of_row));
        checks.extend(old_checks.into_iter().filter(of_check));
        id = older;
    }
    Ok(Some((rows, checks)))
}

/// What changed in a saved search, or nothing when it was the first of its kind.
pub fn changes_in(database: &Connection, id: i64) -> Result<Option<Vec<Change>>, String> {
    let place = history::place(database, id)
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let (Some((old_rows, old_checks)), Some((rows, checks))) = (
        earlier(database, place.filed.person, place.previous, id)?,
        saved(database, id)?,
    ) else {
        return Ok(None);
    };
    Ok(Some(changes::compare(
        &old_rows,
        &old_checks,
        &rows,
        &checks,
    )))
}

pub fn show_change_list(ui: &mut egui::Ui, changes: &[Change]) {
    ui.strong("What changed since last time");
    if changes.is_empty() {
        ui.label("Nothing. Everything looks the same.");
    }
    for change in changes {
        let (word, color) = match change.kind {
            Kind::New => ("New", super::good_color(ui)),
            Kind::Renamed => ("Renamed", super::caution_color(ui)),
            Kind::Gone => ("Gone", ui.visuals().error_fg_color),
            Kind::Changed => ("Changed", super::caution_color(ui)),
            Kind::Unknown => ("Not sure", ui.visuals().weak_text_color()),
        };
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(color, word);
            show_word(ui, Trust::Found);
            ui.label(&change.text);
        });
    }
}

fn keep_reviews(rows: &mut [Value], reviewed: &[Value]) {
    for old in reviewed {
        if let Some(row) = rows
            .iter_mut()
            .find(|row| investigation::same_account(row, old))
        {
            for field in ["review", "removed"] {
                if let Some(value) = old.get(field) {
                    row[field] = value.clone();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(outcome: &str) -> SearchOutput {
        let rows = if outcome == "match" {
            vec![
                json!({"profile":{"platform":"github","username":"fixture","url":"https://github.com/fixture"},
                    "sources":[{"name":"native","version":"1"}]}),
            ]
        } else {
            Vec::new()
        };
        SearchOutput {
            rows,
            unavailable: 0,
            unfinished: 0,
            timed_out: false,
            checks: vec![
                json!({"engine":"native","platform":"GitHub","username":"fixture","outcome":outcome}),
            ],
        }
    }

    #[test]
    fn numbers_are_shown_with_the_other_facts() {
        let details = json!({"joined":"2015-02-03","followers":3512,"posts":0});
        assert_eq!(
            facts(&details),
            [
                ("Joined", "2015-02-03".to_owned()),
                ("Followers", "3,512".to_owned()),
                ("Posts", "0".to_owned()),
            ]
        );
        assert!(facts(&Value::Null).is_empty());
    }

    #[test]
    fn running_searches_keep_early_notes_and_survive_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let database = history::open(&temp.path().join("history.sqlite")).unwrap();
        let mut panel = ResultsPanel::default();
        panel
            .show_new(
                Some(&database),
                "old",
                output("not_found"),
                None,
                Filed::default(),
            )
            .unwrap();
        let old = panel.record().unwrap();

        panel.begin(Some(&database)).unwrap();
        panel.progress(output("match"));
        panel.rows[0]["review"] = json!({"label":"likely","note":"early"});
        panel.edited = Some(Instant::now());
        panel.flush(Some(&database)).unwrap();
        // Looking at an old search meanwhile must not lose or mix anything.
        panel.open(&database, old).unwrap();
        assert!(panel.rows.is_empty());
        panel.progress(output("match"));
        assert!(panel.rows.is_empty());
        panel
            .show_new(
                Some(&database),
                "new",
                output("match"),
                None,
                Filed::default(),
            )
            .unwrap();
        assert_eq!(panel.rows[0]["review"]["note"], "early");

        panel.begin(Some(&database)).unwrap();
        panel.progress(output("match"));
        let job = investigation::Job {
            engine: crate::Engine::Native,
            request: vidocq_core::SearchRequest {
                usernames: vec!["fixture".into()],
                platforms: vec!["GitHub".into(), "GitLab".into()],
                timeout_seconds: 5,
            },
            variants: crate::variants::Mode::Off,
            calibration: None,
            linked_from: None,
            window: false,
        };
        assert!(
            panel
                .keep_partial(
                    Some(&database),
                    "stopped",
                    std::slice::from_ref(&job),
                    Filed::default()
                )
                .unwrap()
        );
        assert_eq!(panel.rows.len(), 1);
        assert_eq!(panel.checks.len(), 2);
        assert_eq!(panel.checks[1]["outcome"], "unfinished");
        panel.begin(Some(&database)).unwrap();
        assert!(
            !panel
                .keep_partial(Some(&database), "none", &[job], Filed::default())
                .unwrap()
        );
        assert_eq!(history::list(&database).unwrap().len(), 3);
    }

    #[test]
    fn repeated_searches_show_changes_and_keep_notes_and_case() {
        let temp = tempfile::tempdir().unwrap();
        let database = history::open(&temp.path().join("history.sqlite")).unwrap();
        let case = history::add_case(&database, "Fictional case").unwrap();
        let mut panel = ResultsPanel::default();
        panel
            .show_new(
                Some(&database),
                "fixture",
                output("match"),
                None,
                Filed {
                    case: Some(case),
                    person: None,
                },
            )
            .unwrap();
        panel.rows[0]["review"] = json!({"label":"likely","note":"kept"});
        panel.edited = Some(Instant::now());
        panel.flush(Some(&database)).unwrap();
        let first = panel.record().unwrap();
        panel
            .show_new(
                Some(&database),
                "fixture",
                output("match"),
                Some(first),
                panel.filed(),
            )
            .unwrap();
        assert_eq!(panel.rows[0]["review"]["note"], "kept");
        assert!(panel.changes.is_empty());
        let second = panel.record().unwrap();
        panel
            .show_new(
                Some(&database),
                "fixture",
                output("not_found"),
                Some(second),
                Filed {
                    case: Some(case),
                    person: None,
                },
            )
            .unwrap();
        assert_eq!(panel.changes[0].kind, Kind::Gone);
        let third = panel.record().unwrap();
        let mut reopened = ResultsPanel::default();
        reopened.open(&database, third).unwrap();
        assert_eq!(reopened.changes[0].kind, Kind::Gone);
        assert_eq!(
            (reopened.filed().case, reopened.query()),
            (Some(case), "fixture")
        );
    }

    #[test]
    fn failed_checks_do_not_hide_a_later_change() {
        let temp = tempfile::tempdir().unwrap();
        let database = history::open(&temp.path().join("history.sqlite")).unwrap();
        let person = history::add_person(&database, "Fixture Person").unwrap();
        for person in [Some(person), None] {
            failed_checks_hide_nothing(&database, Filed { case: None, person });
        }
    }

    fn failed_checks_hide_nothing(database: &Connection, filed: Filed) {
        let mut panel = ResultsPanel::default();
        let mut previous = None;
        let mut searches = Vec::new();
        for outcome in ["match", "blocked", "blocked", "not_found", "not_found"] {
            panel
                .show_new(
                    Some(database),
                    "Fixture Person",
                    output(outcome),
                    previous,
                    filed,
                )
                .unwrap();
            previous = panel.record();
            searches.extend(previous);
        }
        let kinds: Vec<_> = searches
            .iter()
            .map(|id| {
                changes_in(database, *id)
                    .unwrap()
                    .map(|changes| changes.iter().map(|change| change.kind).collect::<Vec<_>>())
            })
            .collect();
        assert_eq!(
            kinds,
            [
                None,
                Some(vec![Kind::Unknown]),
                Some(vec![Kind::Unknown]),
                Some(vec![Kind::Gone]),
                Some(vec![])
            ]
        );
    }

    #[test]
    fn reviews_removals_and_retries_survive_reopening() {
        let temp = tempfile::tempdir().unwrap();
        let database = history::open(&temp.path().join("history.sqlite")).unwrap();
        let mut panel = ResultsPanel::default();
        panel
            .show_new(
                Some(&database),
                "fixture",
                output("blocked"),
                None,
                Filed::default(),
            )
            .unwrap();
        let first = panel.record();
        assert!(panel.summary().starts_with("0 matches · 1 couldn't"));

        // A second search is on screen when the first one's retry finishes.
        panel
            .show_new(
                Some(&database),
                "other",
                output("not_found"),
                None,
                Filed::default(),
            )
            .unwrap();
        panel
            .finish_retry(Some(&database), first, output("match"))
            .unwrap();
        assert_eq!(panel.record(), first);
        assert!(panel.summary().starts_with("1 match · 0 couldn't"));

        panel.rows[0]["review"] = json!({"label":"likely","note":"same bio"});
        panel.rows[0]["removed"] = json!(true);
        panel.edited = Some(Instant::now());
        panel.flush(Some(&database)).unwrap();
        let mut reopened = ResultsPanel::default();
        reopened.open(&database, first.unwrap()).unwrap();
        assert_eq!(reopened.rows[0]["review"]["note"], "same bio");
        assert!(reopened.summary().starts_with("0 matches"));
        assert!(matches_filter(&reopened.rows[0], "probably"));

        history::delete(&database, first.unwrap()).unwrap();
        reopened.edited = Some(Instant::now());
        assert!(reopened.flush(Some(&database)).is_err());
        assert_eq!(history::list(&database).unwrap().len(), 1);
    }
}
