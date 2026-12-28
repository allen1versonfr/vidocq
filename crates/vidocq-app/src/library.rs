//! The History page: past searches, grouped into cases.

use std::path::Path;

use eframe::egui;
use rusqlite::Connection;

use crate::{
    changes, clock, dialogs, export,
    history::{self, Case, Kind, Lookup, Summary},
    lookup,
    redact::{self, Redaction},
    report, results, username_web,
};

pub enum Action {
    Open(i64),
    OpenLookup(Kind, i64),
    /// A saved search was deleted.
    Deleted(i64),
    /// All history was replaced from a backup.
    Replaced,
    /// Searches from now on go into this case.
    SearchIn(i64),
}

#[derive(Default)]
pub struct LibraryPanel {
    new_case: String,
    /// Deleting always takes a second click.
    confirm_search: Option<i64>,
    confirm_case: Option<i64>,
    restore: Option<std::path::PathBuf>,
}

pub fn section(database: &Connection, id: i64, title: &str) -> Result<report::Section, String> {
    let load = |id| results::saved(database, id);
    let place = history::place(database, id)
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let (rows, checks) = load(id)?.ok_or("This saved search no longer exists.")?;
    let changes = match place.previous.map(load).transpose()?.flatten() {
        Some((old_rows, old_checks)) => changes::compare(&old_rows, &old_checks, &rows, &checks),
        None => Vec::new(),
    };
    Ok(report::Section {
        title: title.to_owned(),
        created: place.created,
        rows,
        checks,
        changes,
        web: username_web::saved(database, id)?,
    })
}

/// Asks for a place, writes the report there and opens it.
pub fn save_report(
    database: &Connection,
    title: &str,
    notes: &str,
    searches: &[(i64, String)],
    lookups: &[&Lookup],
    hide: Option<(&history::Person, &Redaction)>,
) -> Option<String> {
    let sections: Result<Vec<_>, _> = searches
        .iter()
        .map(|(id, title)| section(database, *id, title))
        .collect();
    let sections = match sections {
        Ok(sections) => sections,
        Err(error) => return Some(error),
    };
    let lookups: Result<Vec<_>, _> = lookups
        .iter()
        .map(|lookup| lookup::section(database, lookup))
        .collect();
    let lookups = match lookups {
        Ok(lookups) => lookups,
        Err(error) => return Some(error),
    };
    let made = clock::now().replace('T', " ").replace('Z', " UTC");
    let page = report::page(title, notes, &made, &sections, &lookups);
    let (page, title) = match hide {
        Some((person, hide)) => {
            match redact::apply(database, person, hide, page, title.to_owned()) {
                Ok(redacted) => redacted,
                Err(error) => return Some(error),
            }
        }
        None => (page, title.to_owned()),
    };
    let path = match dialogs::save("Report (web page)", "html", &title)? {
        Ok(path) => path,
        Err(error) => return Some(error),
    };
    Some(match export::write_bytes(&path, page.as_bytes()) {
        Ok(()) => {
            dialogs::show(&path);
            "Report saved and opened.".into()
        }
        Err(error) => format!("The report could not be saved ({error})."),
    })
}

impl LibraryPanel {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: &mut Connection,
        busy: bool,
        status: &mut String,
    ) -> Option<Action> {
        ui.heading("History");
        ui.label(
            "Every search, phone number and address is saved here by itself, only on this computer. Click one to open it.",
        );
        let mut action = None;
        let (searches, cases) = match (history::summaries(database), history::cases(database)) {
            (Ok(searches), Ok(cases)) => (searches, cases),
            (Err(error), _) | (_, Err(error)) => {
                ui.label(error.to_string());
                return None;
            }
        };
        let lookups = match history::all_lookups(database) {
            Ok(lookups) => lookups,
            Err(error) => {
                ui.label(error.to_string());
                return None;
            }
        };
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.new_case)
                    .hint_text("Name for a new case")
                    .desired_width(240.0),
            );
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let name = self.new_case.trim().to_owned();
            let button = ui.add_enabled(!name.is_empty(), egui::Button::new("Make a case"));
            if button.clicked() || (enter && !name.is_empty()) {
                match history::add_case(database, &name) {
                    Ok(_) => self.new_case.clear(),
                    Err(error) => *status = error.to_string(),
                }
            }
        });
        ui.label("A case is a folder for searches that belong together.");
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for case in &cases {
                    let inside: Vec<_> = searches
                        .iter()
                        .filter(|search| search.case == Some(case.id))
                        .collect();
                    let numbers: Vec<_> = lookups
                        .iter()
                        .filter(|lookup| lookup.case == Some(case.id))
                        .collect();
                    let count = inside.len() + numbers.len();
                    egui::CollapsingHeader::new(
                        egui::RichText::new(format!("{} ({count})", case.name)).strong(),
                    )
                    .id_salt(("case", case.id))
                    .default_open(true)
                    .show(ui, |ui| {
                        if let Some(id) =
                            self.show_case(ui, database, case, &inside, &numbers, status)
                        {
                            action = Some(Action::SearchIn(id));
                        }
                        for search in &inside {
                            action = self
                                .show_search(ui, database, search, &cases, status)
                                .or(action.take());
                        }
                        for lookup in &numbers {
                            action =
                                show_lookup(ui, database, lookup, &cases, status).or(action.take());
                        }
                    });
                }
                let loose_numbers: Vec<_> = lookups
                    .iter()
                    .filter(|lookup| !cases.iter().any(|case| Some(case.id) == lookup.case))
                    .collect();
                let loose: Vec<_> = searches
                    .iter()
                    .filter(|search| !cases.iter().any(|case| Some(case.id) == search.case))
                    .collect();
                if !cases.is_empty() && !(loose.is_empty() && loose_numbers.is_empty()) {
                    ui.add_space(8.0);
                    ui.strong("Not in a case");
                }
                for search in loose {
                    action = self
                        .show_search(ui, database, search, &cases, status)
                        .or(action.take());
                }
                for lookup in loose_numbers {
                    action = show_lookup(ui, database, lookup, &cases, status).or(action.take());
                }
                if searches.is_empty() && lookups.is_empty() {
                    ui.label("Nothing here yet. Your first search will show up here.");
                }
                ui.add_space(16.0);
                ui.separator();
                if self.show_backup(ui, database, busy, status) {
                    action = Some(Action::Replaced);
                }
            });
        action
    }

    fn show_case(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        case: &Case,
        inside: &[&Summary],
        lookups: &[&Lookup],
        status: &mut String,
    ) -> Option<i64> {
        let mut chosen = None;
        let mut edited = case.clone();
        let notes = ui.add(
            egui::TextEdit::multiline(&mut edited.notes)
                .hint_text("Notes about this case")
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("New search in this case").clicked() {
                chosen = Some(case.id);
            }
            let button = egui::Button::new("Save report");
            if ui
                .add_enabled(!inside.is_empty() || !lookups.is_empty(), button)
                .clicked()
            {
                let searches: Vec<_> = inside
                    .iter()
                    .rev()
                    .map(|search| (search.id, search.usernames.clone()))
                    .collect();
                if let Some(message) = save_report(
                    database,
                    &format!("Vidocq case - {}", case.name),
                    &case.notes,
                    &searches,
                    lookups,
                    None,
                ) {
                    *status = message;
                }
            }
            ui.menu_button("Rename", |ui| {
                ui.text_edit_singleline(&mut edited.name);
                if ui.button("Done").clicked() {
                    ui.close_menu();
                }
            });
            if self.confirm_case == Some(case.id) {
                ui.label("Delete this case? Its searches stay in your history.");
                if ui.button("Yes, delete").clicked() {
                    self.confirm_case = None;
                    if let Err(error) = history::delete_case(database, case.id) {
                        *status = error.to_string();
                    }
                }
                if ui.button("No, keep it").clicked() {
                    self.confirm_case = None;
                }
            } else if ui.button("Delete case").clicked() {
                self.confirm_case = Some(case.id);
            }
        });
        if (notes.changed() || edited.name != case.name)
            && !edited.name.trim().is_empty()
            && let Err(error) = history::update_case(database, &edited)
        {
            *status = error.to_string();
        }
        chosen
    }

    fn show_search(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        search: &Summary,
        cases: &[Case],
        status: &mut String,
    ) -> Option<Action> {
        let mut action = None;
        ui.push_id(search.id, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.link(&search.usernames).clicked() {
                    action = Some(Action::Open(search.id));
                }
                ui.weak(&search.created);
                if self.confirm_search == Some(search.id) {
                    ui.label("Delete this search and its notes?");
                    if ui.small_button("Yes, delete").clicked() {
                        self.confirm_search = None;
                        match history::delete(database, search.id) {
                            Ok(()) => action = Some(Action::Deleted(search.id)),
                            Err(error) => *status = error.to_string(),
                        }
                    }
                    if ui.small_button("No, keep it").clicked() {
                        self.confirm_search = None;
                    }
                    return;
                }
                if !cases.is_empty()
                    && let Some(case) = case_menu(ui, cases, search.case)
                    && let Err(error) = history::set_case(database, search.id, case)
                {
                    *status = error.to_string();
                }
                if ui.small_button("Delete").clicked() {
                    self.confirm_search = Some(search.id);
                }
            });
        });
        action
    }

    /// Returns true when the history was replaced.
    fn show_backup(
        &mut self,
        ui: &mut egui::Ui,
        database: &mut Connection,
        busy: bool,
        status: &mut String,
    ) -> bool {
        let mut replaced = false;
        ui.collapsing("Backup", |ui| {
            ui.label("Save a copy of your whole history, or bring one back.");
            ui.horizontal(|ui| {
                if ui.button("Save a backup").clicked()
                    && let Some(path) =
                        dialogs::save("Vidocq backup", "sqlite", "Vidocq history backup")
                {
                    *status = path
                        .and_then(|path| history::backup(database, &path))
                        .map_or_else(|error| error, |()| "Backup saved.".into());
                }
                let button = egui::Button::new("Bring back a backup");
                if ui.add_enabled(!busy, button).clicked() {
                    self.restore = dialogs::open("Vidocq backup", "sqlite");
                }
            });
            let Some(path) = self.restore.clone() else {
                return;
            };
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            ui.colored_label(
                super::caution_color(ui),
                format!(
                    "This replaces your history with \"{name}\". What you have now is saved \
                     next to it first, so you can go back."
                ),
            );
            ui.horizontal(|ui| {
                let button = egui::Button::new("Yes, replace my history");
                if ui.add_enabled(!busy, button).clicked() {
                    self.restore = None;
                    match restore(database, &path) {
                        Ok(message) => {
                            *status = message;
                            replaced = true;
                        }
                        Err(error) => *status = error,
                    }
                }
                if ui.button("No, keep it").clicked() {
                    self.restore = None;
                }
            });
        });
        replaced
    }
}

/// Deleting it is done on its own page.
fn show_lookup(
    ui: &mut egui::Ui,
    database: &Connection,
    lookup: &Lookup,
    cases: &[Case],
    status: &mut String,
) -> Option<Action> {
    let kind = lookup.kind;
    ui.push_id((lookup::noun(kind), lookup.id), |ui| {
        ui.horizontal_wrapped(|ui| {
            let open = ui.link(&lookup.name).clicked();
            ui.weak(&lookup.created);
            if !cases.is_empty()
                && let Some(case) = case_menu(ui, cases, lookup.case)
                && let Err(error) = history::set_lookup_case(database, kind, lookup.id, case)
            {
                *status = error.to_string();
            }
            open.then_some(Action::OpenLookup(kind, lookup.id))
        })
        .inner
    })
    .inner
}

fn restore(database: &mut Connection, source: &Path) -> Result<String, String> {
    let recovery = source.with_file_name(format!("Vidocq before restore {}.sqlite", clock::unix()));
    let count = history::restore(database, source, &recovery)?;
    Ok(format!(
        "Brought back {count} searches. Your earlier history was saved as \"{}\".",
        recovery.file_name().unwrap_or_default().to_string_lossy()
    ))
}

/// Returns the newly chosen case, where an inner `None` means no case.
pub fn case_menu(ui: &mut egui::Ui, cases: &[Case], current: Option<i64>) -> Option<Option<i64>> {
    let name = cases
        .iter()
        .find(|case| Some(case.id) == current)
        .map_or("No case", |case| case.name.as_str());
    let mut chosen = current;
    egui::ComboBox::from_id_salt("case_menu")
        .selected_text(name)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut chosen, None, "No case");
            for case in cases {
                ui.selectable_value(&mut chosen, Some(case.id), &case.name);
            }
        });
    (chosen != current).then_some(chosen)
}
