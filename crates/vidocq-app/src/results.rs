//! The Results page: matches with their public details, reviewer notes and unanswered checks.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use eframe::egui;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::{
    SearchOutput, export, history, investigation,
    leads::{self, Lead},
};

const LABELS: [(&str, &str); 4] = [
    ("", "Not reviewed"),
    ("checked", "Checked"),
    ("likely", "Likely"),
    ("ruled_out", "Ruled out"),
];
const SAVE_DELAY: Duration = Duration::from_millis(800);

pub fn engine_label(name: &str) -> &'static str {
    match name {
        "native" => "Native Rust",
        "supplemental_api" => "Supplemental API",
        "sherlock" => "Sherlock",
        _ => "Unknown",
    }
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
    let label = text(&row["review"], "label");
    let label = LABELS
        .iter()
        .find(|(key, _)| *key == label)
        .map_or("", |(_, name)| name);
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

/// Something the reviewer asked for that needs the network.
pub enum Action {
    Retry,
    Follow(Lead),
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
    record: Option<i64>,
    rows: Vec<Value>,
    checks: Vec<Value>,
    filter: String,
    descending: bool,
    show_removed: bool,
    export_path: String,
    edited: Option<Instant>,
    running: Running,
    /// Per row, refreshed when rows or checks change.
    leads: Vec<Vec<Lead>>,
    clues: Vec<Vec<String>>,
    stale: bool,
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
        format!("{matches} {noun} · {unanswered} couldn't be checked · {absent} not found")
    }

    /// Clears the page for a search whose results will arrive one by one.
    pub fn begin(&mut self, database: Option<&Connection>) -> Result<(), String> {
        let previous = self.flush(database);
        self.rows.clear();
        self.checks.clear();
        self.record = None;
        self.running = Running::OnScreen;
        self.stale = true;
        previous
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
        self.show_new(database, query, output).map(|()| true)
    }

    /// Shows a new search and saves it to history.
    pub fn show_new(
        &mut self,
        database: Option<&Connection>,
        query: &str,
        mut output: SearchOutput,
    ) -> Result<(), String> {
        // Labels and notes written while the search was running.
        for live in self.take_running().0 {
            if let Some(row) = output
                .rows
                .iter_mut()
                .find(|row| investigation::same_account(row, &live))
            {
                for field in ["review", "removed"] {
                    if let Some(value) = live.get(field) {
                        row[field] = value.clone();
                    }
                }
            }
        }
        // A problem saving the previous page must not hide the new results.
        let previous = self.flush(database);
        self.rows = output.rows;
        self.checks = output.checks;
        self.record = None;
        self.stale = true;
        if let Some(database) = database {
            let id = history::save(
                database,
                query,
                &json!(self.rows).to_string(),
                &json!(self.checks).to_string(),
            )
            .map_err(|error| error.to_string())?;
            self.record = Some(id);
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
        if matches!(self.running, Running::OnScreen) {
            let (rows, checks) = self.take_running();
            self.running = Running::Aside(rows, checks);
        }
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
    }

    pub fn flush(&mut self, database: Option<&Connection>) -> Result<(), String> {
        // Edits made during a search are saved together with it.
        if self.edited.take().is_none() || matches!(self.running, Running::OnScreen) {
            return Ok(());
        }
        let (Some(database), Some(id)) = (database, self.record) else {
            return Err("Changes to these results are not saved in history.".into());
        };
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

    fn export(&self, kind: &str) -> String {
        let path = Path::new(self.export_path.trim());
        let rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| !removed(row))
            .cloned()
            .collect();
        match kind {
            "json" => export::write(path, &rows, false),
            "csv" => export::write(path, &rows, true),
            _ => export::write_checks(path, &self.checks),
        }
        .map(|()| "Results exported.".into())
        .unwrap_or_else(|error| error.to_string())
    }

    pub fn show(&mut self, ui: &mut egui::Ui, busy: bool, status: &mut String) -> Option<Action> {
        if std::mem::take(&mut self.stale) {
            self.leads = leads::suggest(&self.rows, &self.checks);
            self.clues = leads::clues(&self.rows);
        }
        ui.heading("Profile matches");
        ui.weak("A match means the username exists there. It does not prove who owns it.");
        ui.label(self.summary());
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Filter by site, name, bio, note or label"),
            );
            let order = if self.descending {
                "Platform Z–A"
            } else {
                "Platform A–Z"
            };
            if ui.button(order).clicked() {
                self.descending = !self.descending;
            }
            let hidden = self.rows.iter().filter(|row| removed(row)).count();
            if hidden > 0 {
                ui.checkbox(&mut self.show_removed, format!("Show removed ({hidden})"));
            }
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.export_path).hint_text("New export file path"),
            );
            for (label, kind) in [
                ("Export JSON", "json"),
                ("Export CSV", "csv"),
                ("Export all checks (CSV)", "checks"),
            ] {
                if ui
                    .add_enabled(
                        !self.export_path.trim().is_empty()
                            && (kind != "checks" || !self.checks.is_empty()),
                        egui::Button::new(label),
                    )
                    .clicked()
                {
                    *status = self.export(kind);
                }
            }
        });
        ui.separator();
        let mut action = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.show_unanswered(ui, busy) {
                    action = Some(Action::Retry);
                }
                if let Some(lead) = self.show_matches(ui, busy) {
                    action = Some(Action::Follow(lead));
                }
            });
        action
    }

    fn show_unanswered(&self, ui: &mut egui::Ui, busy: bool) -> bool {
        if self.checks.is_empty() {
            if !self.rows.is_empty() {
                ui.weak(
                    "This search was saved by an older version, so its failed checks were not kept.",
                );
            }
            return false;
        }
        let mut failed: Vec<_> = self
            .checks
            .iter()
            .filter(|check| investigation::unanswered(check))
            .collect();
        if failed.is_empty() {
            return false;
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
        let mut retry = false;
        egui::CollapsingHeader::new(format!("Couldn't check ({})", failed.len()))
            .id_salt("unanswered_checks")
            .default_open(true)
            .show(ui, |ui| {
                ui.weak("These are not \"no account\" answers. An account may still exist here.");
                if repeatable > 0 {
                    retry = ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(format!("Retry these ({repeatable})")),
                        )
                        .clicked();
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
                                    let mut reason = investigation::describe(check).to_owned();
                                    if let Some(code) = check["http_status"].as_u64() {
                                        reason.push_str(&format!(" (HTTP {code})"));
                                    }
                                    if let Some(wait) = check["retry_after_seconds"].as_u64() {
                                        reason.push_str(&format!(
                                            ", try again in {} min",
                                            wait.div_ceil(60).max(1)
                                        ));
                                    }
                                    ui.label(reason);
                                    ui.weak(engine_label(text(check, "engine")));
                                    ui.end_row();
                                }
                            });
                    });
            });
        ui.add_space(6.0);
        retry
    }

    fn show_matches(&mut self, ui: &mut egui::Ui, busy: bool) -> Option<Lead> {
        let filter = self.filter.trim().to_lowercase();
        let mut order: Vec<_> = (0..self.rows.len())
            .filter(|&index| {
                let row = &self.rows[index];
                (self.show_removed || !removed(row)) && matches_filter(row, &filter)
            })
            .collect();
        order.sort_by_key(|&index| text(&self.rows[index]["profile"], "platform").to_owned());
        if self.descending {
            order.reverse();
        }
        if order.is_empty() {
            ui.label("No matches to show.");
        }
        let mut edited = false;
        let mut follow = None;
        for index in order {
            ui.push_id(index, |ui| {
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    let clues = self.clues.get(index).map_or(&[][..], Vec::as_slice);
                    let leads = self.leads.get(index).map_or(&[][..], Vec::as_slice);
                    edited |= show_match(ui, &mut self.rows[index], clues);
                    if let Some(lead) = show_leads(ui, leads, busy) {
                        follow = Some(lead);
                    }
                });
            });
        }
        if edited {
            self.edited = Some(Instant::now());
        }
        follow
    }
}

fn show_leads(ui: &mut egui::Ui, leads: &[Lead], busy: bool) -> Option<Lead> {
    let mut follow = None;
    if !leads.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label("This profile also links to:");
            for lead in leads {
                let button =
                    egui::Button::new(format!("Check {} / {}", lead.platform, lead.username));
                if ui.add_enabled(!busy, button).clicked() {
                    follow = Some(lead.clone());
                }
            }
        });
    }
    follow
}

fn show_match(ui: &mut egui::Ui, row: &mut Value, clues: &[String]) -> bool {
    let mut edited = false;
    let profile = &row["profile"];
    let details = &profile["details"];
    let url = text(profile, "url").to_owned();
    ui.horizontal_wrapped(|ui| {
        ui.strong(text(profile, "platform"));
        ui.label(text(profile, "username"));
        let origin = match row["discovery_method"].as_str() {
            Some("handle_variant") => "variant of",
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
        ui.hyperlink_to("Open", &url);
        if ui.small_button("Copy URL").clicked() {
            ui.ctx().copy_text(url.clone());
        }
    });
    let mut facts = Vec::new();
    for (key, label) in [
        ("display_name", "Name"),
        ("location", "Says they are in"),
        ("joined", "Joined"),
        ("account_id", "Account ID"),
    ] {
        let value = text(details, key);
        if !value.is_empty() {
            facts.push(format!("{label}: {value}"));
        }
    }
    if !facts.is_empty() {
        ui.add(egui::Label::new(facts.join("  ·  ")).wrap());
    }
    let bio = text(details, "bio");
    if !bio.is_empty() {
        ui.add(egui::Label::new(format!("Bio: {bio}")).wrap());
    }
    let links = details["links"].as_array();
    if let Some(links) = links.filter(|links| !links.is_empty()) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Links:");
            for link in links.iter().filter_map(Value::as_str) {
                ui.hyperlink_to(link, link);
            }
        });
    }
    if !clues.is_empty() {
        ui.add(egui::Label::new(format!("Hints (not proof): {}", clues.join("  ·  "))).wrap());
    }
    if let Some(engines) = row["disputed_by"].as_array() {
        let engines: Vec<_> = engines
            .iter()
            .filter_map(Value::as_str)
            .map(engine_label)
            .collect();
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!(
                "Engines disagree: {} found no account here.",
                engines.join(", ")
            ),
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
            .selected_text(
                LABELS
                    .iter()
                    .find(|(key, _)| *key == current)
                    .map_or("Not reviewed", |(_, name)| name),
            )
            .show_ui(ui, |ui| {
                for (key, name) in LABELS {
                    ui.selectable_value(&mut label, key.to_owned(), name);
                }
            });
        let note_changed = ui
            .add(
                egui::TextEdit::singleline(&mut note)
                    .hint_text("Your note")
                    .desired_width(300.0),
            )
            .changed();
        if note_changed || label != current {
            row["review"] = json!({"label":label,"note":note});
            edited = true;
        }
        if ui
            .small_button(if hidden { "Put back" } else { "Remove" })
            .clicked()
        {
            row["removed"] = json!(!hidden);
            edited = true;
        }
    });
    edited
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
    fn running_searches_keep_early_notes_and_survive_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let database = history::open(&temp.path().join("history.sqlite")).unwrap();
        let mut panel = ResultsPanel::default();
        panel
            .show_new(Some(&database), "old", output("not_found"))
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
            .show_new(Some(&database), "new", output("match"))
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
        };
        assert!(
            panel
                .keep_partial(Some(&database), "stopped", std::slice::from_ref(&job))
                .unwrap()
        );
        assert_eq!(panel.rows.len(), 1);
        assert_eq!(panel.checks.len(), 2);
        assert_eq!(panel.checks[1]["outcome"], "unfinished");
        panel.begin(Some(&database)).unwrap();
        assert!(!panel.keep_partial(Some(&database), "none", &[job]).unwrap());
        assert_eq!(history::list(&database).unwrap().len(), 3);
    }

    #[test]
    fn reviews_removals_and_retries_survive_reopening() {
        let temp = tempfile::tempdir().unwrap();
        let database = history::open(&temp.path().join("history.sqlite")).unwrap();
        let mut panel = ResultsPanel::default();
        panel
            .show_new(Some(&database), "fixture", output("blocked"))
            .unwrap();
        let first = panel.record();
        assert!(panel.summary().starts_with("0 matches · 1 couldn't"));

        // A second search is on screen when the first one's retry finishes.
        panel
            .show_new(Some(&database), "other", output("not_found"))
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
        assert!(matches_filter(&reopened.rows[0], "likely"));

        history::delete(&database, first.unwrap()).unwrap();
        reopened.edited = Some(Instant::now());
        assert!(reopened.flush(Some(&database)).is_err());
        assert_eq!(history::list(&database).unwrap().len(), 1);
    }
}
