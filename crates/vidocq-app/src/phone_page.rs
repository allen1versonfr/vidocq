//! The "Phone number" page: one box in, everything Vidocq can find out.

use std::sync::mpsc;

use eframe::egui;
use rusqlite::Connection;
use serde_json::Value;

use crate::{
    clock, dialogs, export,
    history::{self, Phone},
    library, people,
    phone::{self, Facts},
    phone_lookup::{self, Report},
    report,
};

/// A saved search whose results or notes contain the number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub search: i64,
    pub place: String,
}

fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(fields) => fields.values().for_each(|item| strings(item, out)),
        _ => {}
    }
}

pub fn mentions(database: &Connection, facts: &Facts) -> Result<Vec<Mention>, String> {
    let mut found = Vec::new();
    for search in history::list(database).map_err(|error| error.to_string())? {
        let rows: Vec<Value> = serde_json::from_str(&search.results).unwrap_or_default();
        for row in rows.iter().filter(|row| row["removed"] != true) {
            let profile = &row["profile"];
            let mut texts = Vec::new();
            strings(&profile["details"], &mut texts);
            strings(&row["review"]["note"], &mut texts);
            if texts.iter().any(|text| facts.mentioned_in(text)) {
                found.push(Mention {
                    search: search.id,
                    place: format!(
                        "{} / {}",
                        crate::sites::title(profile["platform"].as_str().unwrap_or_default()),
                        profile["username"].as_str().unwrap_or_default()
                    ),
                });
            }
        }
    }
    Ok(found)
}

/// What a report page shows about one saved number.
pub fn section(database: &Connection, phone: &Phone) -> Result<report::PhoneSection, String> {
    let report: Report = serde_json::from_str(&phone.report)
        .map_err(|_| "This saved phone number is damaged and can't be opened.")?;
    Ok(report::PhoneSection {
        mentions: mentions(database, &report.facts)?
            .into_iter()
            .map(|mention| mention.place)
            .collect(),
        report,
        note: phone.note.clone(),
    })
}

fn save_report(database: &Connection, phone: &Phone) -> Option<String> {
    let title = format!("Vidocq report - {}", phone.number);
    let section = match section(database, phone) {
        Ok(section) => section,
        Err(error) => return Some(error),
    };
    let made = clock::now().replace('T', " ").replace('Z', " UTC");
    let page = report::page(&title, "", &made, &[], &[section]);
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

/// A web search for every usual spelling of the number.
fn web_search(facts: &Facts) -> String {
    let mut words = Vec::new();
    for spelling in facts.spellings().into_iter().take(5) {
        words.push(format!("\"{spelling}\""));
    }
    reqwest::Url::parse_with_params("https://www.google.com/search", [("q", words.join(" OR "))])
        .map_or_else(|_| "https://www.google.com".into(), Into::into)
}

pub fn country_menu(ui: &mut egui::Ui, region: &mut &'static str, find: &mut String) {
    let current = phone::country(region).map_or("", |country| country.name);
    egui::ComboBox::from_id_salt("phone_country")
        .selected_text(current)
        .width(200.0)
        .height(320.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            ui.add(egui::TextEdit::singleline(find).hint_text("Find a country"));
            let wanted = find.trim().to_lowercase();
            for country in phone::COUNTRIES.iter() {
                if !country.name.to_lowercase().contains(&wanted) {
                    continue;
                }
                let label = format!("{} (+{})", country.name, country.code);
                if ui
                    .selectable_label(*region == country.region, label)
                    .clicked()
                {
                    *region = country.region;
                    find.clear();
                    ui.memory_mut(egui::Memory::close_popup);
                }
            }
        });
}

/// Saves a finished lookup on top of the one before.
pub fn keep(database: &Connection, report: Report) -> Result<(Phone, Report), String> {
    let old = saved(database, &report.facts.number)?
        .and_then(|phone| serde_json::from_str(&phone.report).ok())
        .unwrap_or_default();
    let report = report.renew(&old);
    let text = serde_json::json!(report).to_string();
    let phone = history::save_phone(database, &report.facts.number, &text)
        .map_err(|error| format!("This could not be saved. {error}"))?;
    Ok((phone, report))
}

fn saved(database: &Connection, number: &str) -> Result<Option<Phone>, String> {
    let phones = history::phones(database).map_err(|error| error.to_string())?;
    Ok(phones.into_iter().find(|phone| phone.number == number))
}

/// Never says "nothing changed" about a source that gave no answer.
fn unchanged(report: &Report) -> String {
    let failed: Vec<_> = report
        .failed
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    if report.asked.is_empty() {
        "This number couldn't be checked this time. What you see is from before.".into()
    } else if failed.is_empty() {
        "Nothing changed since last time.".into()
    } else {
        format!(
            "No changes found, but {} couldn't be checked.",
            failed.join(" and ")
        )
    }
}

/// What the latest lookup found out compared with the one before.
pub fn show_changes(ui: &mut egui::Ui, report: &Report) {
    match report.changes.as_deref() {
        None => {}
        Some([]) => {
            ui.label(unchanged(report));
        }
        Some(changes) => {
            ui.strong("What changed since last time");
            for change in changes {
                ui.colored_label(super::caution_color(ui), change);
            }
        }
    }
}

pub struct PhonePage {
    input: String,
    region: &'static str,
    find_country: String,
    problem: String,
    running: Option<mpsc::Receiver<Report>>,
    report: Option<Report>,
    /// The saved copy of what is on screen.
    saved: Option<i64>,
    note: String,
    mentions: Vec<Mention>,
    /// People this number was added to.
    people: Vec<String>,
    confirm_delete: Option<i64>,
    compare: [String; 2],
}

impl Default for PhonePage {
    fn default() -> Self {
        Self {
            input: String::new(),
            region: "US",
            find_country: String::new(),
            problem: String::new(),
            running: None,
            report: None,
            saved: None,
            note: String::new(),
            mentions: Vec::new(),
            people: Vec::new(),
            confirm_delete: None,
            compare: Default::default(),
        }
    }
}

impl PhonePage {
    fn look_up(&mut self, ctx: &egui::Context, database: Option<&Connection>) {
        self.problem.clear();
        let facts = match phone::facts(&self.input, self.region) {
            Ok(facts) => facts,
            Err(problem) => {
                self.problem = problem;
                return;
            }
        };
        self.report = Some(Report {
            facts: facts.clone(),
            checked_at: clock::now(),
            ..Report::default()
        });
        self.note.clear();
        self.saved = None;
        // An earlier lookup of this number stays as it is until the new one is done.
        match database.map(|database| saved(database, &facts.number)) {
            Some(Ok(Some(phone))) => {
                self.saved = Some(phone.id);
                self.note = phone.note;
            }
            Some(Ok(None)) => self.save(database),
            Some(Err(error)) => self.problem = error,
            None => {}
        }
        self.find_mentions(database);
        let repaint = ctx.clone();
        self.running = Some(phone_lookup::start(facts, move || {
            repaint.request_repaint();
        }));
    }

    fn find_mentions(&mut self, database: Option<&Connection>) {
        self.mentions.clear();
        self.people.clear();
        if let (Some(database), Some(report)) = (database, &self.report) {
            self.people = people::with_phone(database, &report.facts.number);
            match mentions(database, &report.facts) {
                Ok(found) => self.mentions = found,
                Err(error) => self.problem = error,
            }
        }
    }

    fn save(&mut self, database: Option<&Connection>) {
        let (Some(database), Some(report)) = (database, &self.report) else {
            return;
        };
        match keep(database, report.clone()) {
            Ok((phone, report)) => {
                self.saved = Some(phone.id);
                self.note = phone.note;
                self.report = Some(report);
            }
            Err(error) => self.problem = error,
        }
    }

    /// Runs on every frame, so a lookup is also saved while another page is open.
    pub fn poll(&mut self, database: Option<&Connection>) {
        let Some(receiver) = &self.running else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok(report) => self.report = Some(report),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        self.running = None;
        // Deleted while the sources were still answering: leave it deleted.
        if self.saved.is_some() {
            self.save(database);
        }
    }

    /// Shows a saved number again.
    pub fn open(&mut self, database: &Connection, id: i64) {
        self.running = None;
        self.problem.clear();
        let phone = history::phones(database)
            .map_err(|error| error.to_string())
            .and_then(|phones| {
                phones
                    .into_iter()
                    .find(|phone| phone.id == id)
                    .ok_or_else(|| "This number was deleted.".into())
            });
        let opened = phone.and_then(|phone| {
            serde_json::from_str::<Report>(&phone.report)
                .map(|report| (phone, report))
                .map_err(|_| "This saved phone number is damaged and can't be opened.".into())
        });
        match opened {
            Ok((phone, report)) => {
                self.input = report.facts.international.clone();
                self.saved = Some(phone.id);
                self.note = phone.note;
                self.report = Some(report);
                self.find_mentions(Some(database));
            }
            Err(problem) => self.problem = problem,
        }
    }

    /// Forgets what is on screen, for example after history was replaced.
    pub fn detach(&mut self) {
        *self = Self {
            region: self.region,
            ..Self::default()
        };
    }

    /// Returns a saved search the user wants to open.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
    ) -> Option<i64> {
        let mut open = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("Who has this phone number?");
                ui.label("Type a number any way you like. Vidocq looks for who it belongs to and what is known about it.");
                let mut go = false;
                ui.horizontal(|ui| {
                    country_menu(ui, &mut self.region, &mut self.find_country);
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.input)
                            .hint_text("For example: 202-555-0100")
                            .font(egui::TextStyle::Heading)
                            .desired_width(300.0),
                    );
                    go = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                });
                let button = egui::Button::new(egui::RichText::new("Look it up").size(17.0))
                    .min_size(egui::vec2(130.0, 36.0));
                go |= ui.add_enabled(self.running.is_none(), button).clicked();
                if go && self.running.is_none() {
                    self.look_up(ui.ctx(), database);
                }
                if !self.problem.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.problem);
                }
                if self.report.is_some() {
                    self.show_report(ui, database, status, &mut open);
                } else {
                    ui.label("Looking it up sends the number to Wikidata, OpenStreetMap and, for American numbers, the US government's list of unwanted calls. Nobody gets a call or a message.");
                }
                ui.add_space(12.0);
                self.show_saved(ui, database, status);
                self.show_compare(ui);
            });
        open
    }

    fn show_report(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
        open: &mut Option<i64>,
    ) {
        let Some(report) = self.report.clone() else {
            return;
        };
        let facts = &report.facts;
        ui.separator();
        ui.horizontal(|ui| {
            ui.heading(&facts.international);
            if self.running.is_some() {
                ui.spinner();
                ui.label("Asking public sources…");
            }
        });

        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.strong("Who has it");
            for owner in &report.owners {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        super::good_color(ui),
                        egui::RichText::new(&owner.name).strong(),
                    );
                    if !owner.about.is_empty() {
                        ui.label(&owner.about);
                    }
                    ui.hyperlink_to(format!("See it on {}", owner.source), &owner.url);
                });
            }
            for mention in &self.mentions {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        super::good_color(ui),
                        egui::RichText::new(&mention.place).strong(),
                    );
                    ui.label("has this number in the profile or in your notes.");
                    if ui.link("Open that search").clicked() {
                        *open = Some(mention.search);
                    }
                });
            }
            for name in &self.people {
                ui.label(format!("You added this number to {name}, under People."));
            }
            let nobody = report.owners.is_empty()
                && self.mentions.is_empty()
                && self.people.is_empty();
            if nobody && self.running.is_none() {
                if report.asked.is_empty() {
                    ui.label("No source could be asked. Check your internet connection and try again.");
                } else {
                    ui.label("No public list names an owner. That is normal for a private person's number.");
                }
                ui.label("Try the web search below. People and shops often put their number on a website.");
            } else if !nobody {
                ui.weak("Numbers change hands. Check that the page is up to date.");
            }
            ui.horizontal(|ui| {
                if ui.button("Search the web for it").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(web_search(facts)));
                }
                if ui.button("Copy number").clicked() {
                    ui.ctx().copy_text(facts.number.clone());
                }
            });
        });

        if self.running.is_none() {
            show_changes(ui, &report);
        }
        ui.add_space(6.0);
        ui.strong("About the number");
        egui::Grid::new("phone_facts")
            .num_columns(2)
            .show(ui, |ui| {
                for (label, value) in rows(&report) {
                    ui.label(label);
                    ui.label(value);
                    ui.end_row();
                }
            });
        ui.weak("Place and phone company are where the number started. People can move and keep their number.");

        if let Some(complaints) = &report.complaints {
            ui.add_space(6.0);
            ui.strong("Spam complaints (United States)");
            if complaints.count == 0 {
                ui.label("Nobody complained to the US government about this number.");
            } else {
                ui.colored_label(super::caution_color(ui), complaint_line(complaints));
                ui.weak("Scammers can fake the number you see, so the real owner may be innocent.");
            }
        }
        if !report.failed.is_empty() && self.running.is_none() {
            ui.add_space(6.0);
            ui.strong("Couldn't check");
            for (source, reason) in &report.failed {
                ui.label(format!("{source}: {reason}."));
            }
            if ui.button("Try again").clicked() {
                self.input = facts.international.clone();
                self.look_up(ui.ctx(), database);
            }
        }

        let (Some(database), Some(id)) = (database, self.saved) else {
            return;
        };
        ui.add_space(6.0);
        let note = ui.add(
            egui::TextEdit::multiline(&mut self.note)
                .hint_text("Write a note")
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        if note.changed()
            && let Err(error) = history::set_phone_note(database, id, &self.note)
        {
            *status = error.to_string();
        }
        let phones = history::phones(database).unwrap_or_default();
        let Some(phone) = phones.iter().find(|phone| phone.id == id) else {
            return;
        };
        ui.horizontal(|ui| {
            let button = egui::Button::new("Save report");
            if ui.add_enabled(self.running.is_none(), button).clicked()
                && let Some(message) = save_report(database, phone)
            {
                *status = message;
            }
            let member = people::Member::Phone {
                number: phone.number.clone(),
            };
            if let Some(message) = people::menu(ui, database, &member, &phone.number) {
                *status = message;
                self.people = people::with_phone(database, &phone.number);
            }
            let cases = history::cases(database).unwrap_or_default();
            if !cases.is_empty()
                && let Some(case) = library::case_menu(ui, &cases, phone.case)
                && let Err(error) = history::set_phone_case(database, id, case)
            {
                *status = error.to_string();
            }
        });
    }

    fn show_saved(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
    ) {
        let Some(database) = database else {
            return;
        };
        let phones = match history::phones(database) {
            Ok(phones) => phones,
            Err(error) => {
                ui.label(error.to_string());
                return;
            }
        };
        if phones.is_empty() {
            return;
        }
        ui.separator();
        ui.strong("Numbers you looked up");
        for phone in &phones {
            ui.push_id(("phone", phone.id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let button = egui::Link::new(&phone.number);
                    if ui.add_enabled(self.running.is_none(), button).clicked() {
                        self.open(database, phone.id);
                    }
                    ui.weak(&phone.created);
                    if self.confirm_delete != Some(phone.id) {
                        if ui.small_button("Delete").clicked() {
                            self.confirm_delete = Some(phone.id);
                        }
                        return;
                    }
                    ui.label("Delete this number and its note?");
                    if ui.small_button("Yes, delete").clicked() {
                        self.confirm_delete = None;
                        match history::delete_phone(database, phone.id) {
                            Ok(()) if self.saved == Some(phone.id) => self.detach(),
                            Ok(()) => {}
                            Err(error) => *status = error.to_string(),
                        }
                    }
                    if ui.small_button("No, keep it").clicked() {
                        self.confirm_delete = None;
                    }
                });
            });
        }
    }

    fn show_compare(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.collapsing("Are two numbers the same?", |ui| {
            for text in &mut self.compare {
                ui.add(egui::TextEdit::singleline(text).hint_text("Phone number"));
            }
            if self.compare.iter().any(|text| text.trim().is_empty()) {
                return;
            }
            let [left, right] = &self.compare;
            match (
                phone::facts(left, self.region),
                phone::facts(right, self.region),
            ) {
                (Ok(left), Ok(right)) if left.number == right.number => {
                    ui.strong("Yes, this is the same number.");
                }
                (Ok(_), Ok(_)) => {
                    ui.strong("No, these are different numbers.");
                }
                (Err(problem), _) | (_, Err(problem)) => {
                    ui.label(problem);
                }
            }
        });
    }
}

pub fn rows(report: &Report) -> Vec<(&'static str, String)> {
    let facts = &report.facts;
    let mut rows = vec![("Country", facts.country.clone())];
    for (label, value) in [
        ("Place", &facts.area),
        ("First phone company", &facts.carrier),
        ("Extension", &facts.extension),
    ] {
        if let Some(value) = value {
            rows.push((label, value.clone()));
        }
    }
    rows.push(("Kind", facts.kind.clone()));
    rows.push(("Calling from the same country", facts.national.clone()));
    rows.push(("Calling from another country", facts.international.clone()));
    rows
}

pub fn complaint_line(complaints: &phone_lookup::Complaints) -> String {
    let mut line = format!(
        "{} {} about unwanted calls or messages, the latest on {}.",
        complaints.count,
        if complaints.count == 1 {
            "complaint"
        } else {
            "complaints"
        },
        complaints.latest
    );
    if !complaints.kinds.is_empty() {
        line += &format!(" Kind: {}.", complaints.kinds.join(", "));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_searches_that_contain_the_number_are_found() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let row = |username: &str, bio: &str, note: &str, removed: bool| {
            json!({"profile":{"platform":"github","username":username,"details":{"bio":bio}},
                "review":{"note":note},"removed":removed})
        };
        let results = json!([
            row("in_bio", "Call (202) 555-0100", "", false),
            row("in_note", "", "gave me 202.555.0100", false),
            row("hidden", "202-555-0100", "", true),
            row("other", "202-555-0101", "", false)
        ]);
        let id = history::save(&database, "fixture", &results.to_string(), "[]").unwrap();
        let facts = phone::facts("202 555 0100", "US").unwrap();
        let found = mentions(&database, &facts).unwrap();
        let places: Vec<_> = found.iter().map(|mention| mention.place.as_str()).collect();
        assert_eq!(places, ["GitHub / in_bio", "GitHub / in_note"]);
        assert_eq!(found[0].search, id);
    }

    #[test]
    fn an_unanswered_lookup_is_not_called_unchanged() {
        let report = |asked: &[&str], failed: &[&str]| Report {
            asked: asked.iter().map(ToString::to_string).collect(),
            failed: failed
                .iter()
                .map(|name| (name.to_string(), "Could not connect".into()))
                .collect(),
            ..Report::default()
        };
        assert!(unchanged(&report(&[], &["Wikidata"])).contains("couldn't be checked"));
        assert!(unchanged(&report(&["Wikidata"], &["OpenStreetMap"])).contains("OpenStreetMap"));
        assert!(unchanged(&report(&["Wikidata"], &[])).starts_with("Nothing changed"));
    }

    #[test]
    fn web_search_covers_the_usual_spellings() {
        let url = web_search(&phone::facts("202 555 0100", "US").unwrap());
        assert!(url.starts_with("https://www.google.com/search?q="));
        assert!(
            url.contains("%2B12025550100") && url.contains("202-555-0100"),
            "{url}"
        );
    }
}
