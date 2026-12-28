//! What the "Phone number" and "Address" pages have in common: showing, saving and
//! reporting what public sources say.

use std::sync::mpsc::TryRecvError;

use eframe::egui;
use rusqlite::Connection;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    address_lookup,
    history::{self, Kind, Lookup},
    leads::Trust,
    library, name_page, people, phone_lookup, report, results,
    search_box::{self, Glance},
    sources::{Listing, Owner},
    web::{self, Findings, Hit},
};

pub trait Report: Clone + Default + Serialize + DeserializeOwned {
    const KIND: Kind;
    /// Saved lookups are told apart by this.
    fn name(&self) -> &str;
    fn title(&self) -> String;
    fn listing(&self) -> &Listing;
    fn listing_mut(&mut self) -> &mut Listing;
    fn checked_at(&self) -> &str;
    fn renew(self, old: &Self) -> Self;
    fn mentioned_in(&self, text: &str) -> bool;
    /// Whether a page that the web search found is clearly about this. Its address counts
    /// too, such as /homes/70-example-st.
    fn shown_on(&self, hit: &Hit) -> bool {
        self.mentioned_in(&format!("{} {}", hit.title, hit.text)) || self.mentioned_in(&hit.url)
    }
    /// Whether a page should be shown before others that are just as clear.
    fn comes_first(&self, _: &Hit) -> bool {
        false
    }
    fn rows(&self) -> Vec<(&'static str, String)>;
    /// Further sentences for a report page.
    fn remarks(&self) -> Vec<String>;
    /// The address this has in common with a saved lookup of the other kind.
    /// `note` is what the user wrote about this one.
    fn shared_with(&self, note: &str, other: &Lookup) -> Option<Shared>;
}

/// "number" or "address", for sentences.
pub fn noun(kind: Kind) -> &'static str {
    match kind {
        Kind::Phone => "number",
        Kind::Address => "address",
    }
}

pub fn member(kind: Kind, name: &str) -> people::Member {
    match kind {
        Kind::Phone => people::Member::Phone {
            number: name.into(),
        },
        Kind::Address => people::Member::Address {
            address: name.into(),
        },
    }
}

/// A saved search whose results or notes contain what was looked up.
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

fn mentions(database: &Connection, report: &impl Report) -> Result<Vec<Mention>, String> {
    let mut found = Vec::new();
    for search in history::list(database).map_err(|error| error.to_string())? {
        let rows: Vec<Value> = serde_json::from_str(&search.results).unwrap_or_default();
        for row in rows.iter().filter(|row| row["removed"] != true) {
            let profile = &row["profile"];
            let mut texts = Vec::new();
            strings(&profile["details"], &mut texts);
            strings(&row["review"]["note"], &mut texts);
            if texts.iter().any(|text| report.mentioned_in(text)) {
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

/// Where a phone lookup shows an address that was looked up too, or the other way round.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shared {
    /// Names, web pages and notes that show it.
    seen: Vec<String>,
    /// Other towns have streets with the same name.
    town: bool,
}

impl Shared {
    fn add(&mut self, place: String, town: bool) {
        if !self.seen.contains(&place) {
            self.seen.push(place);
        }
        self.town |= town;
    }
}

/// Compares everything that was saved with both. Whole web pages are never saved, only their
/// titles, previews and links.
pub fn shared(
    phone: &phone_lookup::Report,
    phone_note: &str,
    address: &address_lookup::Report,
    address_note: &str,
) -> Option<Shared> {
    let mut found = Shared::default();
    let place = &address.place;
    let named = |owner: &Owner| format!("{} on {}", owner.name, owner.source);
    for owner in &phone.listing.owners {
        let about = format!("{}, {}", owner.name, owner.about);
        if place.shown_in(&owner.name) || place.shown_in(&owner.about) {
            found.add(named(owner), place.in_town(&about));
        }
    }
    if place.shown_in(phone_note) {
        found.add("your note on the number".into(), place.in_town(phone_note));
    }
    // A damaged copy can be without its number.
    let known = !phone.facts.number.is_empty();
    // What was saved with the address is about that town already.
    if known {
        if phone.mentioned_in(&place.phone) {
            found.add("the map, as the phone number there".into(), true);
        }
        for owner in &address.listing.owners {
            if phone.mentioned_in(&owner.name) || phone.mentioned_in(&owner.about) {
                found.add(named(owner), true);
            }
        }
        if phone.mentioned_in(address_note) {
            found.add("your note on the address".into(), true);
        }
    }
    let by_number = phone.listing.web.iter().filter(|hit| address.shown_on(hit));
    let by_address = address.listing.web.iter();
    let by_address = by_address.filter(|hit| known && phone.shown_on(hit));
    let mut hits: Vec<_> = by_number.chain(by_address).collect();
    hits.sort_by_key(|hit| !hit.exact);
    for hit in hits {
        let unsure = if hit.exact {
            ""
        } else {
            " (maybe about something else)"
        };
        found.add(format!("{}{unsure}", hit.title), address.comes_first(hit));
    }
    (!found.seen.is_empty()).then_some(found)
}

/// A saved lookup of the other kind that may be about the same place.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hint {
    lookup: i64,
    name: String,
    created: String,
    shared: Shared,
}

/// Those that name the same town come first.
fn hints<R: Report>(database: &Connection, report: &R) -> Result<Vec<Hint>, String> {
    let other = match R::KIND {
        Kind::Phone => Kind::Address,
        Kind::Address => Kind::Phone,
    };
    let note = saved(database, R::KIND, report.name())?.map_or_else(String::new, |own| own.note);
    let mut found: Vec<_> = history::lookups(database, other)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter_map(|lookup| {
            Some(Hint {
                shared: report.shared_with(&note, &lookup)?,
                lookup: lookup.id,
                name: lookup.name,
                created: lookup.created,
            })
        })
        .collect();
    found.sort_by_key(|hint| !hint.shared.town);
    Ok(found)
}

pub fn read<R: Report>(lookup: &Lookup) -> Result<R, String> {
    serde_json::from_str(&lookup.report).map_err(|_| {
        format!(
            "This saved {} is damaged and can't be opened.",
            noun(R::KIND)
        )
    })
}

/// What a report page shows about one saved lookup.
pub fn section(database: &Connection, lookup: &Lookup) -> Result<report::LookupSection, String> {
    fn of<R: Report>(
        database: &Connection,
        lookup: &Lookup,
    ) -> Result<report::LookupSection, String> {
        let report: R = read(lookup)?;
        Ok(report::LookupSection {
            title: report.title(),
            checked_at: report.checked_at().into(),
            note: lookup.note.clone(),
            mentions: mentions(database, &report)?
                .into_iter()
                .map(|mention| mention.place)
                .collect(),
            rows: report.rows(),
            remarks: report.remarks(),
            listing: report.listing().clone(),
        })
    }
    match lookup.kind {
        Kind::Phone => of::<phone_lookup::Report>(database, lookup),
        Kind::Address => of::<address_lookup::Report>(database, lookup),
    }
}

/// The latest changes of a saved lookup, shown on the page of a person.
pub fn show_saved_changes(ui: &mut egui::Ui, lookup: &Lookup) {
    let listing = match lookup.kind {
        Kind::Phone => read::<phone_lookup::Report>(lookup).map(|report| report.listing),
        Kind::Address => read::<address_lookup::Report>(lookup).map(|report| report.listing),
    };
    match listing {
        Ok(listing) => show_changes(ui, &listing, noun(lookup.kind)),
        Err(problem) => {
            ui.label(problem);
        }
    }
}

fn saved(database: &Connection, kind: Kind, name: &str) -> Result<Option<Lookup>, String> {
    let lookups = history::lookups(database, kind).map_err(|error| error.to_string())?;
    Ok(lookups.into_iter().find(|lookup| lookup.name == name))
}

/// Saves a finished lookup on top of the one before.
pub fn keep<R: Report>(database: &Connection, report: R) -> Result<(Lookup, R), String> {
    let old = saved(database, R::KIND, report.name())?
        .and_then(|lookup| read(&lookup).ok())
        .unwrap_or_default();
    let report = report.renew(&old);
    let text = json!(report).to_string();
    let lookup = history::save_lookup(database, R::KIND, report.name(), &text)
        .map_err(|error| format!("This could not be saved. {error}"))?;
    Ok((lookup, report))
}

fn lookup_time(checked_at: &str) -> String {
    checked_at.replace('T', " ").replace('Z', " UTC")
}

/// Never says "nothing changed" about a source that gave no answer.
fn unchanged(listing: &Listing, noun: &str) -> String {
    let failed: Vec<_> = listing
        .failed
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    if listing.asked.is_empty() {
        format!("This {noun} couldn't be checked this time. What you see is from before.")
    } else if failed.is_empty() {
        "Nothing changed since last time.".into()
    } else {
        format!(
            "No changes found, but {} couldn't be checked.",
            failed.join(" and ")
        )
    }
}

fn show_changes(ui: &mut egui::Ui, listing: &Listing, noun: &str) {
    match listing.changes.as_deref() {
        None => {}
        Some([]) => {
            ui.label(unchanged(listing, noun));
        }
        Some(changes) => {
            ui.strong("What changed since last time");
            for change in changes {
                ui.horizontal_wrapped(|ui| {
                    results::show_word(ui, Trust::Found);
                    ui.colored_label(super::caution_color(ui), change);
                });
            }
        }
    }
}

/// One lookup on screen, together with its saved copy.
pub struct Card<R> {
    pub report: Option<R>,
    pub problem: String,
    /// What is on screen was saved earlier, and nothing was asked since.
    old: bool,
    /// The saved copy of what is on screen.
    saved: Option<i64>,
    note: String,
    mentions: Vec<Mention>,
    hints: Vec<Hint>,
    /// How many changes the database had seen when the hints were made.
    hints_at: Option<u64>,
    /// People this was added to.
    people: Vec<String>,
    confirm_delete: Option<i64>,
    web: Option<web::Search>,
    /// The search page asks whether a person is there.
    needs_person: bool,
    /// What the web search said, until the other sources are done too.
    found: Option<Findings>,
    /// The other sources are done.
    done: bool,
    /// The case this goes into as soon as it is saved.
    pub file_in: Option<i64>,
}

impl<R> Default for Card<R> {
    fn default() -> Self {
        Self {
            report: None,
            problem: String::new(),
            old: false,
            saved: None,
            note: String::new(),
            mentions: Vec::new(),
            hints: Vec::new(),
            hints_at: None,
            people: Vec::new(),
            confirm_delete: None,
            web: None,
            needs_person: false,
            found: None,
            done: false,
            file_in: None,
        }
    }
}

impl<R: Report> Card<R> {
    /// Shows a lookup that is still running.
    pub fn begin(&mut self, database: Option<&Connection>, report: R) {
        let case = self.file_in;
        *self = Self::default();
        // An earlier lookup stays as it is until the new one is done.
        match database.map(|database| saved(database, R::KIND, report.name())) {
            Some(Ok(Some(lookup))) => {
                self.saved = Some(lookup.id);
                self.note = lookup.note;
                self.report = Some(report);
            }
            Some(Ok(None)) => {
                self.report = Some(report);
                self.save(database);
            }
            Some(Err(error)) => {
                self.report = Some(report);
                self.problem = error;
            }
            None => self.report = Some(report),
        }
        if let (Some(database), Some(id), Some(_)) = (database, self.saved, case)
            && let Err(error) = history::set_lookup_case(database, R::KIND, id, case)
        {
            self.problem = error.to_string();
        }
        self.find_mentions(database);
    }

    pub fn search_web(&mut self, ctx: &egui::Context, queries: &[String]) {
        let repaint = ctx.clone();
        let questions = web::questions(queries);
        self.found = Some(Findings::default());
        self.web = Some(web::start(questions, move || repaint.request_repaint()));
    }

    /// What was found so far, in one line. `typed` is used until there is a report.
    pub fn glance(&self, typed: &str, busy: bool) -> Glance {
        let kind = match R::KIND {
            Kind::Phone => "Phone number",
            Kind::Address => "Address",
        };
        let Some(report) = &self.report else {
            return Glance {
                title: format!("{kind}: {typed}"),
                text: self.problem.clone(),
                busy,
            };
        };
        let listing = report.listing();
        let hits = self
            .found
            .as_ref()
            .map_or(&listing.web, |found| &found.hits);
        let exact = hits.iter().filter(|hit| hit.exact).count();
        let mut found: Vec<_> = listing
            .owners
            .iter()
            .take(3)
            .map(|owner| owner.name.clone())
            .collect();
        found.extend(search_box::count(
            exact,
            "web page shows it",
            "web pages show it",
        ));
        let text = match found.is_empty() {
            false => format!("{}.", found.join(" · ")),
            true if busy => String::new(),
            true => "Nothing found that clearly shows it.".into(),
        };
        Glance {
            title: report.title(),
            text,
            busy,
        }
    }

    pub fn searching(&self) -> bool {
        self.web.is_some()
    }

    /// Runs on every frame, so a lookup is also saved while another page is open.
    pub fn poll(&mut self, database: Option<&Connection>) {
        while let Some(search) = &self.web {
            match search.steps.try_recv() {
                Ok(web::Step::NeedsPerson) => self.needs_person = true,
                Ok(web::Step::Part(engine, mut answer)) => {
                    self.needs_person = false;
                    if let (Ok(hits), Some(report)) = (&mut answer, &self.report) {
                        for hit in hits {
                            hit.exact = report.shown_on(hit);
                        }
                    }
                    self.found.get_or_insert_default().add(engine, answer);
                }
                Ok(web::Step::Done(done)) => self.end_web(done, database),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.end_web(Err("The check stopped unexpectedly".into()), database);
                }
            }
        }
    }

    /// What was found before a problem is kept.
    fn end_web(&mut self, done: Result<(), String>, database: Option<&Connection>) {
        self.web = None;
        self.needs_person = false;
        if let Err(reason) = done {
            self.found.get_or_insert_default().stop(&reason);
        }
        self.settle(database);
    }

    /// The other sources are done.
    pub fn finish(&mut self, database: Option<&Connection>) {
        self.done = true;
        self.settle(database);
    }

    /// Saves once, when everything is done, so changes are only compared once.
    fn settle(&mut self, database: Option<&Connection>) {
        if !self.done || self.web.is_some() {
            return;
        }
        self.done = false;
        if let (Some(mut found), Some(report)) = (self.found.take(), &mut self.report) {
            found.hits.sort_by_key(|hit| !report.comes_first(hit));
            let listing = report.listing_mut();
            if !found.asked.is_empty() {
                listing.web = found.hits;
                listing.web_hidden = 0;
            }
            listing.asked.extend(found.asked);
            listing.failed.extend(found.failed);
        }
        // Deleted while the sources were still answering: leave it deleted.
        if self.saved.is_some() {
            self.save(database);
        }
    }

    /// The pages that the web search found.
    pub fn show_web(&mut self, ui: &mut egui::Ui, database: Option<&Connection>) {
        if self.web.is_some() {
            ui.add_space(6.0);
            ui.strong("On the web");
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                if self.needs_person {
                    ui.colored_label(
                        super::caution_color(ui),
                        "Look at the browser window that opened. It wants to know that you are a person. Answer it there.",
                    );
                } else {
                    ui.label("Searching the web. A browser window opens for up to a minute and closes by itself. Pages show up here as they are found.");
                }
            });
            if ui.button("Skip the rest of the web search").clicked() {
                self.end_web(Err("You skipped it".into()), database);
            } else if let Some(found) = &self.found {
                show_hits(ui, &found.hits, &format!("this {}", noun(R::KIND)), false);
            }
            return;
        }
        let Some(listing) = self.report.as_ref().map(|report| report.listing()) else {
            return;
        };
        if self.found.is_some() || !(listing.searched() || !listing.web.is_empty()) {
            return;
        }
        ui.add_space(6.0);
        ui.strong("On the web");
        show_hits(ui, &listing.web, &format!("this {}", noun(R::KIND)), true);
        // Lookups saved by versions before 0.41 left these out.
        if listing.web_hidden > 0 {
            ui.weak(format!(
                "{} left out from sites that list private people.",
                match listing.web_hidden {
                    1 => "1 page was".to_owned(),
                    count => format!("{count} pages were"),
                }
            ));
        }
    }

    fn save(&mut self, database: Option<&Connection>) {
        let (Some(database), Some(report)) = (database, &self.report) else {
            return;
        };
        match keep(database, report.clone()) {
            Ok((lookup, report)) => {
                self.saved = Some(lookup.id);
                self.note = lookup.note;
                self.report = Some(report);
            }
            Err(error) => self.problem = error,
        }
    }

    fn find_mentions(&mut self, database: Option<&Connection>) {
        self.mentions.clear();
        self.people.clear();
        if let (Some(database), Some(report)) = (database, &self.report) {
            self.people = people::with(database, &member(R::KIND, report.name()));
            match mentions(database, report) {
                Ok(found) => self.mentions = found,
                Err(error) => self.problem = error,
            }
        }
    }

    /// Shows a saved lookup again.
    pub fn open(&mut self, database: &Connection, id: i64) {
        let opened = history::lookups(database, R::KIND)
            .map_err(|error| error.to_string())
            .and_then(|lookups| {
                lookups
                    .into_iter()
                    .find(|lookup| lookup.id == id)
                    .ok_or_else(|| format!("This {} was deleted.", noun(R::KIND)))
            })
            .and_then(|lookup| Ok((read(&lookup)?, lookup)));
        *self = Self::default();
        match opened {
            Ok((report, lookup)) => {
                self.old = true;
                self.saved = Some(lookup.id);
                self.note = lookup.note;
                self.report = Some(report);
                self.find_mentions(Some(database));
            }
            Err(problem) => self.problem = problem,
        }
    }

    /// Everybody connected to it. Returns whether there was anybody.
    /// With `search`, names of people have a button that puts them there.
    pub fn show_owners(
        &self,
        ui: &mut egui::Ui,
        open: &mut Option<i64>,
        mut search: Option<&mut Option<String>>,
    ) -> bool {
        const FIRST: usize = 12;
        let Some(report) = &self.report else {
            return false;
        };
        let mut show = |ui: &mut egui::Ui, owner: &crate::sources::Owner| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    super::good_color(ui),
                    egui::RichText::new(&owner.name).strong(),
                );
                results::show_word(ui, Trust::Found);
                if !owner.about.is_empty() {
                    ui.label(&owner.about);
                }
                ui.hyperlink_to(format!("See it on {}", owner.source), &owner.url);
                if let Some(search) = &mut search
                    && name_page::like_a_person(&owner.name)
                    && ui.button("Search this name").clicked()
                {
                    **search = Some(owner.name.clone());
                }
            });
        };
        let owners = &report.listing().owners;
        for owner in owners.iter().take(FIRST) {
            show(ui, owner);
        }
        if owners.len() > FIRST {
            ui.collapsing(format!("Show {} more", owners.len() - FIRST), |ui| {
                for owner in &owners[FIRST..] {
                    show(ui, owner);
                }
            });
        }
        if !report.listing().cut.is_empty() {
            ui.label("There are more than Vidocq can show. Many companies share this address.");
        }
        let noun = noun(R::KIND);
        for mention in &self.mentions {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    super::good_color(ui),
                    egui::RichText::new(&mention.place).strong(),
                );
                results::show_word(ui, Trust::Found);
                ui.label(format!("has this {noun} in the profile or in your notes."));
                if ui.link("Open that search").clicked() {
                    *open = Some(mention.search);
                }
            });
        }
        for name in &self.people {
            ui.label(format!("You added this {noun} to {name}, under People."));
        }
        !(owners.is_empty() && self.mentions.is_empty() && self.people.is_empty())
    }

    pub fn show_changes(&self, ui: &mut egui::Ui) {
        if let Some(report) = &self.report {
            show_changes(ui, report.listing(), noun(R::KIND));
        }
    }

    pub fn show_facts(&self, ui: &mut egui::Ui) {
        let Some(report) = &self.report else {
            return;
        };
        ui.add_space(6.0);
        ui.strong(format!("About the {}", noun(R::KIND)));
        egui::Grid::new("lookup_facts")
            .num_columns(3)
            .show(ui, |ui| {
                for (label, value) in report.rows() {
                    ui.label(label);
                    if value.starts_with("https://") || value.starts_with("http://") {
                        ui.hyperlink(value);
                    } else {
                        ui.label(value);
                    }
                    results::show_word(ui, Trust::Inferred);
                    ui.end_row();
                }
            });
    }

    /// Saved lookups of the other kind with the same address. Returns one the user wants to open.
    pub fn show_hints(&mut self, ui: &mut egui::Ui, database: Option<&Connection>) -> Option<i64> {
        let (Some(database), Some(report)) = (database, &self.report) else {
            return None;
        };
        // Nothing is left out here. Every saved change, a typed note too, reads all lookups of
        // the other kind again, because any of them can hold a new match. That costs time
        // only with thousands of lookups.
        let now = Some(database.total_changes());
        if self.hints_at != now {
            self.hints_at = now;
            match hints(database, report) {
                Ok(found) => self.hints = found,
                Err(error) => self.problem = error,
            }
        }
        if self.hints.is_empty() {
            return None;
        }
        let mut open = None;
        ui.add_space(6.0);
        ui.strong(match R::KIND {
            Kind::Phone => "From your saved addresses",
            Kind::Address => "From your saved phone numbers",
        });
        ui.weak("Maybe the same place. Leads, not proof.");
        for hint in &self.hints {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    super::good_color(ui),
                    egui::RichText::new(&hint.name).strong(),
                );
                results::show_word(ui, Trust::Inferred);
                ui.weak(format!("looked up {}", hint.created));
                if ui.link("Open").clicked() {
                    open = Some(hint.lookup);
                }
            });
            ui.label(format!("Shown in: {}", hint.shared.seen.join(" · ")));
            if !hint.shared.town {
                ui.weak("The town is not confirmed. Other towns can have the same street.");
            }
        }
        open
    }

    /// Returns true when the user wants to try again.
    pub fn show_failed(&self, ui: &mut egui::Ui) -> bool {
        let Some(report) = &self.report else {
            return false;
        };
        let failed = &report.listing().failed;
        if failed.is_empty() {
            return false;
        }
        ui.add_space(6.0);
        if self.old {
            ui.strong("Couldn't check last time");
            ui.label(format!(
                "You are looking at a saved answer from {}. Nothing was asked just now. Press \
                 \"Try again\" to ask now.",
                lookup_time(report.checked_at())
            ));
        } else {
            ui.strong("Couldn't check");
        }
        for (source, reason) in failed {
            ui.label(format!("{source}: {reason}."));
        }
        ui.button("Try again").clicked()
    }

    /// The note, report, person and case of the saved copy.
    pub fn show_filing(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        busy: bool,
        status: &mut String,
    ) {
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
            && let Err(error) = history::set_lookup_note(database, R::KIND, id, &self.note)
        {
            *status = error.to_string();
        }
        let lookups = history::lookups(database, R::KIND).unwrap_or_default();
        let Some(lookup) = lookups.iter().find(|lookup| lookup.id == id) else {
            return;
        };
        ui.horizontal(|ui| {
            let button = egui::Button::new("Save report");
            if ui.add_enabled(!busy, button).clicked() {
                let title = format!("Vidocq report - {}", lookup.name);
                if let Some(message) =
                    library::save_report(database, &title, "", &[], &[lookup], None)
                {
                    *status = message;
                }
            }
            let member = member(R::KIND, &lookup.name);
            if let Some(message) = people::menu(ui, database, &member, &lookup.name) {
                *status = message;
                self.people = people::with(database, &member);
            }
            let cases = history::cases(database).unwrap_or_default();
            if !cases.is_empty()
                && let Some(case) = library::case_menu(ui, &cases, lookup.case)
                && let Err(error) = history::set_lookup_case(database, R::KIND, id, case)
            {
                *status = error.to_string();
            }
        });
    }

    /// The list of earlier lookups. Returns one the user wants to open.
    pub fn show_saved(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        busy: bool,
        status: &mut String,
    ) -> Option<i64> {
        let database = database?;
        let lookups = match history::lookups(database, R::KIND) {
            Ok(lookups) => lookups,
            Err(error) => {
                ui.label(error.to_string());
                return None;
            }
        };
        if lookups.is_empty() {
            return None;
        }
        let mut open = None;
        ui.separator();
        ui.strong(match R::KIND {
            Kind::Phone => "Numbers you looked up",
            Kind::Address => "Addresses you looked up",
        });
        for lookup in &lookups {
            ui.push_id(("lookup", lookup.id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let link = egui::Link::new(&lookup.name);
                    if ui.add_enabled(!busy, link).clicked() {
                        open = Some(lookup.id);
                    }
                    ui.weak(&lookup.created);
                    if self.confirm_delete != Some(lookup.id) {
                        if ui.small_button("Delete").clicked() {
                            self.confirm_delete = Some(lookup.id);
                        }
                        return;
                    }
                    ui.label(format!("Delete this {} and its note?", noun(R::KIND)));
                    if ui.small_button("Yes, delete").clicked() {
                        self.confirm_delete = None;
                        match history::delete_lookup(database, R::KIND, lookup.id) {
                            Ok(()) if self.saved == Some(lookup.id) => *self = Self::default(),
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
        open
    }
}

/// Pages of the web search: first those that clearly show what was looked up.
pub fn show_hits(ui: &mut egui::Ui, hits: &[Hit], what: &str, done: bool) {
    let (exact, others): (Vec<_>, Vec<_>) = hits.iter().partition(|hit| hit.exact);
    if !exact.is_empty() {
        ui.label(format!("{} {what}:", pages(exact.len())));
        ui.weak("Anyone can write a web page. Open it to check.");
    } else if done {
        ui.label(format!("No page was found that clearly shows {what}."));
    }
    for hit in &exact {
        if web::is_people_finder(&hit.url) {
            ui.weak("People finder, often out of date:");
        }
        show_hit(ui, hit);
    }
    if !others.is_empty() {
        let title = format!("Other pages, maybe about something else ({})", others.len());
        egui::CollapsingHeader::new(title)
            .id_salt("other_pages")
            .show(ui, |ui| {
                for hit in &others {
                    show_hit(ui, hit);
                }
            });
    }
}

fn pages(count: usize) -> String {
    match count {
        1 => "1 page that shows".into(),
        count => format!("{count} pages that show"),
    }
}

pub fn show_hit(ui: &mut egui::Ui, hit: &Hit) {
    ui.horizontal_wrapped(|ui| {
        results::show_word(ui, Trust::of_hit(hit.exact));
        ui.hyperlink_to(&hit.title, &hit.url);
    });
    let site = reqwest::Url::parse(&hit.url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default();
    ui.weak(site.trim_start_matches("www."));
    if !hit.text.is_empty() {
        ui.label(&hit.text);
    }
    ui.add_space(4.0);
}

/// Opens a web search for any of these spellings in the browser.
pub fn web_search(ui: &egui::Ui, spellings: &[String]) {
    let words: Vec<_> = spellings
        .iter()
        .map(|text| format!("\"{}\"", text.replace('"', " ")))
        .collect();
    browse(
        ui,
        "https://www.google.com/search",
        "q",
        &words.join(" OR "),
    );
}

pub fn browse(ui: &egui::Ui, page: &str, key: &str, value: &str) {
    if let Ok(url) = reqwest::Url::parse_with_params(page, [(key, value)]) {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone;

    #[test]
    fn saved_searches_that_contain_it_are_found() {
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
            row("other", "202-555-0101", "Shop at 70 Example St.", false)
        ]);
        let id = history::save(&database, "fixture", &results.to_string(), "[]").unwrap();
        let places = |found: Vec<Mention>| -> Vec<_> {
            assert!(found.iter().all(|mention| mention.search == id));
            found.into_iter().map(|mention| mention.place).collect()
        };
        let number = phone_lookup::Report {
            facts: phone::facts("202 555 0100", "US").unwrap(),
            ..Default::default()
        };
        assert_eq!(
            places(mentions(&database, &number).unwrap()),
            ["GitHub / in_bio", "GitHub / in_note"]
        );
        let address = address_lookup::Report {
            place: address_lookup::Place {
                number: "70".into(),
                road: "Example Street".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            places(mentions(&database, &address).unwrap()),
            ["GitHub / other"]
        );
    }

    fn saved_address(database: &Connection, typed: &str, city: &str) -> Lookup {
        let mut place = address_lookup::Place::typed(typed);
        place.city = city.into();
        let report = address_lookup::Report {
            place,
            ..Default::default()
        };
        keep(database, report).unwrap().0
    }

    fn number_at(about: &str) -> phone_lookup::Report {
        phone_lookup::Report {
            facts: phone::facts("202 555 0100", "US").unwrap(),
            listing: Listing {
                owners: vec![crate::sources::Owner {
                    name: "Fixture Bakery".into(),
                    about: about.into(),
                    source: "OpenStreetMap".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_number_and_an_address_at_the_same_place_hint_at_each_other() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let far = saved_address(&database, "350 Fifth Ave., Othertown", "Othertown");
        let near = saved_address(&database, "350 5TH AVENUE, Sampletown", "Sampletown");
        saved_address(&database, "351 5th Avenue, Sampletown", "Sampletown");
        saved_address(&database, "5th Avenue, Sampletown", "Sampletown");
        history::save_lookup(&database, Kind::Address, "damaged", "{").unwrap();

        let number = number_at("bakery, 350 5th Ave, Sampletown");
        let found = hints(&database, &number).unwrap();
        let ids: Vec<_> = found.iter().map(|hint| hint.lookup).collect();
        assert_eq!(ids, [near.id, far.id]);
        assert_eq!(found[0].name, "350 5TH AVENUE, Sampletown");
        assert_eq!(found[0].shared.seen, ["Fixture Bakery on OpenStreetMap"]);
        assert!(found[0].shared.town && !found[1].shared.town);

        let address: address_lookup::Report = read(&near).unwrap();
        assert!(hints(&database, &address).unwrap().is_empty());
        let (phone, _) = keep(&database, number).unwrap();
        let back = hints(&database, &address).unwrap();
        assert_eq!((back.len(), back[0].lookup), (1, phone.id));

        for about in ["", "bakery", "bakery, 1350 5th Ave, Sampletown"] {
            let found = hints(&database, &number_at(about)).unwrap();
            assert!(found.is_empty(), "{about}");
        }
    }

    #[test]
    fn web_pages_that_may_be_about_something_else_come_last_and_say_so() {
        let mut number = number_at("");
        number.listing.web = vec![Hit {
            title: "Fixture page".into(),
            text: "Lives at 70 Example St, Sampletown".into(),
            ..Hit::default()
        }];
        let address = address_lookup::Report {
            place: address_lookup::Place::typed("70 Example Street, Sampletown"),
            ..Default::default()
        };
        let seen = |number: &_| shared(number, "", &address, "").unwrap().seen;
        let unsure = "Fixture page (maybe about something else)";
        assert_eq!(seen(&number), [unsure]);
        let sure = Hit {
            title: "Sure page".into(),
            exact: true,
            ..number.listing.web[0].clone()
        };
        number.listing.web.push(sure);
        assert_eq!(seen(&number), ["Sure page", unsure]);
    }

    #[test]
    fn notes_and_what_was_saved_with_the_address_are_compared_too() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let lookup = saved_address(&database, "70 Example Street, Sampletown", "Sampletown");
        let (phone, number) = keep(&database, number_at("")).unwrap();
        let mut address: address_lookup::Report = read(&lookup).unwrap();
        assert!(hints(&database, &number).unwrap().is_empty());

        let note = |kind, id, text| history::set_lookup_note(&database, kind, id, text).unwrap();
        // Both pages show the same, whichever of the two has the note.
        let both = |address: &address_lookup::Report| {
            let there = hints(&database, &number).unwrap().remove(0).shared;
            let back = hints(&database, address).unwrap().remove(0).shared;
            assert_eq!(there, back);
            there
        };
        note(Kind::Phone, phone.id, "lives at 70 Example St");
        let found = both(&address);
        assert_eq!(found.seen, ["your note on the number"]);
        assert!(!found.town);
        note(Kind::Phone, phone.id, "");
        note(Kind::Address, lookup.id, "call 202-555-0100");
        let found = both(&address);
        assert_eq!(found.seen, ["your note on the address"]);
        assert!(found.town);
        note(Kind::Address, lookup.id, "");

        address.place.phone = "+1 202 555 0100".into();
        address.listing.owners = vec![Owner {
            name: "Fixture Shop".into(),
            about: "Phone (202) 555-0100".into(),
            source: "Fixture register".into(),
            ..Owner::default()
        }];
        address.listing.web = vec![Hit {
            title: "Fixture list".into(),
            text: "202.555.0100".into(),
            exact: true,
            ..Hit::default()
        }];
        // What a source says is only taken over when it answered.
        address.listing.asked = [crate::sources::STREET_MAP, web::Engine::Bing.name()]
            .map(str::to_owned)
            .into();
        let (_, address) = keep(&database, address).unwrap();
        assert_eq!(
            both(&address).seen,
            [
                "the map, as the phone number there",
                "Fixture Shop on Fixture register",
                "Fixture list"
            ]
        );
        // A damaged copy without a number matches nothing.
        let empty = phone_lookup::Report::default();
        assert_eq!(shared(&empty, "", &address, "202 555 0100"), None);
    }

    #[test]
    fn hints_appear_as_soon_as_the_address_is_saved_and_take_no_room_before() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let mut card = Card {
            report: Some(number_at("bakery, 70 Example St, Sampletown")),
            ..Card::default()
        };
        let mut height = || {
            let mut used = 0.0;
            let _ = egui::Context::default().run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let top = ui.cursor().top();
                    card.show_hints(ui, Some(&database));
                    used = ui.cursor().top() - top;
                });
            });
            used
        };
        assert_eq!(height(), 0.0);
        saved_address(&database, "70 Example Street, Sampletown", "Sampletown");
        assert!(height() > 0.0);
    }

    #[test]
    fn an_unanswered_lookup_is_not_called_unchanged() {
        let listing = |asked: &[&str], failed: &[&str]| Listing {
            asked: asked.iter().map(ToString::to_string).collect(),
            failed: failed
                .iter()
                .map(|name| (name.to_string(), "Could not connect".into()))
                .collect(),
            ..Listing::default()
        };
        let line = |asked, failed| unchanged(&listing(asked, failed), "number");
        assert!(line(&[], &["Wikidata"]).contains("couldn't be checked"));
        assert!(line(&["Wikidata"], &["OpenStreetMap"]).contains("OpenStreetMap"));
        assert!(line(&["Wikidata"], &[]).starts_with("Nothing changed"));
    }

    fn findings(hits: Vec<Hit>) -> Findings {
        let mut found = Findings::default();
        found.add(web::Engine::DuckDuckGo, Ok(hits.clone()));
        found.add(web::Engine::Bing, Ok(hits));
        found
    }

    #[test]
    fn an_old_problem_is_not_shown_as_a_new_one() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let mut report = address_lookup::Report {
            checked_at: "2026-12-23T19:00:00Z".into(),
            ..Default::default()
        };
        report.place.address = "70 Example Street".into();
        report.listing.failed = vec![("Bing".into(), "Fixture".into())];
        let (lookup, _) = keep(&database, report.clone()).unwrap();
        let mut card = Card::<address_lookup::Report>::default();
        card.open(&database, lookup.id);
        assert!(card.old);
        // Asking again starts clean: the old problem is gone, from the screen and the copy.
        report.listing.failed.clear();
        card.begin(Some(&database), report);
        assert!(!card.old);
        card.found = Some(findings(Vec::new()));
        card.finish(Some(&database));
        card.open(&database, lookup.id);
        assert!(card.report.unwrap().listing.failed.is_empty());
    }

    #[test]
    fn a_new_lookup_keeps_the_note_and_the_earlier_answers_until_it_is_done() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let report = |asked: &[&str]| address_lookup::Report {
            place: address_lookup::Place {
                address: "70 Example Street".into(),
                ..Default::default()
            },
            listing: Listing {
                asked: asked.iter().map(ToString::to_string).collect(),
                ..Default::default()
            },
            ..Default::default()
        };
        let (lookup, _) = keep(&database, report(&["OpenStreetMap"])).unwrap();
        history::set_lookup_note(&database, Kind::Address, lookup.id, "made up").unwrap();
        let mut card = Card::default();
        card.begin(Some(&database), report(&[]));
        assert_eq!(card.note, "made up");
        let stored = saved(&database, Kind::Address, "70 Example Street");
        assert_eq!(stored.unwrap().unwrap().report, lookup.report);
        card.found = Some(findings(vec![Hit::default()]));
        card.finish(Some(&database));
        let listing = card.report.unwrap().listing;
        assert_eq!(listing.changes, Some(Vec::new()));
        assert_eq!((listing.web.len(), listing.web_hidden), (1, 0));
        assert!(listing.searched());
    }
}
