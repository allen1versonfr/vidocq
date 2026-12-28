//! The "People" page: everything that belongs to one person, checked in one go.

use std::{sync::mpsc, thread, time::Duration};

use eframe::egui;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vidocq_core::normalize_username;

use crate::{
    address_lookup, alts,
    changes::Change,
    dossier,
    history::{self, Kind, Person},
    investigation,
    leads::{self, Lead},
    library, lookup,
    phone::{self, Facts},
    phone_lookup, phone_page,
    redact::Redaction,
    results, sites,
};

/// Something the user says belongs to a person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Member {
    /// Looked for on every site.
    Name { name: String },
    /// One account on one site.
    Account {
        platform: String,
        username: String,
        url: String,
        engine: String,
        /// Added from the alt accounts, and the user has not said yet that it belongs here.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lead: bool,
    },
    /// In standard form, such as +12025550100.
    Phone { number: String },
    /// In the one-line form of the address page.
    Address { address: String },
}

impl Member {
    /// The account in a results row, asked by the engine that can ask again.
    pub fn from_row(row: &Value, checks: &[Value]) -> Option<Self> {
        let profile = &row["profile"];
        let platform = profile["platform"].as_str()?;
        let username = sites::short_name(platform, profile["username"].as_str()?).to_owned();
        let (platform, engine) = match sites::find(platform) {
            Some(site) => (site.name.clone(), "native".to_owned()),
            None => {
                let key = investigation::account_key(profile);
                let check = checks.iter().find(|check| {
                    check["outcome"] == "match" && investigation::account_key(check) == key
                })?;
                (
                    check["platform"].as_str()?.to_owned(),
                    check["engine"].as_str()?.to_owned(),
                )
            }
        };
        Some(Self::Account {
            platform,
            username,
            url: profile["url"].as_str().unwrap_or_default().to_owned(),
            engine,
            lead: false,
        })
    }

    /// An account that may belong to a person. The row needs no check of its own.
    pub fn alt(row: &Value, checks: &[Value]) -> Self {
        let text = |key: &str| row["profile"][key].as_str().unwrap_or_default().to_owned();
        let mut member = Self::from_row(row, checks).unwrap_or_else(|| {
            let found = Lead {
                platform: text("platform"),
                username: text("username"),
                source: String::new(),
            };
            Self::from_lead(&found, checks)
        });
        if let Self::Account { lead, .. } = &mut member {
            *lead = true;
        }
        member
    }

    /// An account that a profile mentions.
    fn from_lead(lead: &Lead, checks: &[Value]) -> Self {
        let username = sites::short_name(&lead.platform, &lead.username).to_owned();
        let (platform, url, engine) = match sites::find(&lead.platform) {
            Some(site) => (
                site.name.clone(),
                site.profile(&site.full_name(&username)),
                "native",
            ),
            None => {
                let key = investigation::account_key(
                    &json!({"platform":lead.platform,"username":username}),
                );
                let engine = checks
                    .iter()
                    .find(|check| investigation::account_key(check) == key)
                    .and_then(|check| check["engine"].as_str());
                (
                    lead.platform.clone(),
                    String::new(),
                    engine.unwrap_or("sherlock"),
                )
            }
        };
        Self::Account {
            platform,
            username,
            url,
            engine: engine.to_owned(),
            lead: false,
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Name { name: a }, Self::Name { name: b }) => a.eq_ignore_ascii_case(b),
            (
                Self::Account {
                    platform: a,
                    username: x,
                    ..
                },
                Self::Account {
                    platform: b,
                    username: y,
                    ..
                },
            ) => a.eq_ignore_ascii_case(b) && x.eq_ignore_ascii_case(y),
            _ => self == other,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Name { name } => format!("Username {name}, on every site"),
            Self::Account {
                platform,
                username,
                lead,
                ..
            } => {
                let lead = if *lead { " (lead)" } else { "" };
                format!("{username} on {platform}{lead}")
            }
            Self::Phone { number } => format!("Phone number {number}"),
            Self::Address { address } => format!("Address {address}"),
        }
    }
}

pub fn members(person: &Person) -> Result<Vec<Member>, String> {
    serde_json::from_str(&person.members)
        .map_err(|_| format!("What was saved for {} is damaged.", person.name))
}

/// Returns false when the person already has it.
pub fn add(database: &Connection, person: i64, member: &Member) -> Result<bool, String> {
    let person = history::person(database, person)
        .map_err(|error| error.to_string())?
        .ok_or("This person was deleted.")?;
    let mut all = members(&person)?;
    if all.iter().any(|other| other.same(member)) {
        return Ok(false);
    }
    all.push(member.clone());
    store(database, person.id, &all)?;
    Ok(true)
}

/// What a search offers for a new person: the accounts it found and those they mention.
pub fn from_search(rows: &[Value], checks: &[Value]) -> (Vec<Member>, Vec<Member>) {
    let found = rows
        .iter()
        .filter(|row| row["removed"] != true)
        .filter_map(|row| Member::from_row(row, checks))
        .collect();
    let mentioned = leads::mentioned(rows, checks)
        .iter()
        .map(|lead| Member::from_lead(lead, checks))
        .collect();
    (found, mentioned)
}

/// Makes a person who has all of this, or nobody when something fails. Returns the person
/// and how many things were added.
pub fn build(
    database: &Connection,
    name: &str,
    members: &[Member],
) -> Result<(i64, usize), String> {
    let transaction = database
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    let person = history::add_person(&transaction, name).map_err(|error| error.to_string())?;
    let mut added = 0;
    for member in members {
        added += usize::from(add(&transaction, person, member)?);
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok((person, added))
}

fn store(database: &Connection, person: i64, members: &[Member]) -> Result<(), String> {
    history::set_members(database, person, &json!(members).to_string())
        .map_err(|error| error.to_string())
}

/// Names of the people that something was added to.
pub fn with(database: &Connection, wanted: &Member) -> Vec<String> {
    let has = |person: &Person| {
        members(person).is_ok_and(|members| members.iter().any(|member| member.same(wanted)))
    };
    history::people(database)
        .unwrap_or_default()
        .into_iter()
        .filter(has)
        .map(|person| person.name)
        .collect()
}

/// A button that files something under a person. Returns a message for the status bar.
pub fn menu(
    ui: &mut egui::Ui,
    database: &Connection,
    member: &Member,
    new_name: &str,
) -> Option<String> {
    let mut message = None;
    ui.menu_button("Add to a person", |ui| {
        let people = match history::people(database) {
            Ok(people) => people,
            Err(error) => {
                ui.label(error.to_string());
                return;
            }
        };
        let mut chosen = None;
        for person in people {
            if ui.button(&person.name).clicked() {
                chosen = Some(Ok((person.id, person.name)));
            }
        }
        if ui.button(format!("New person: {new_name}")).clicked() {
            chosen = Some(history::add_person(database, new_name).map(|id| (id, new_name.into())));
        }
        if let Some(chosen) = chosen {
            ui.close_menu();
            message = Some(
                match chosen
                    .map_err(|error| error.to_string())
                    .and_then(|(id, name)| Ok((add(database, id, member)?, name)))
                {
                    Ok((true, name)) => format!("Added to {name}. See People in the menu."),
                    Ok((false, name)) => format!("{name} already has this."),
                    Err(error) => error,
                },
            );
        }
    });
    message
}

/// Every account question a full check asks. `everywhere` lists the sites each engine
/// asks about a plain username.
pub fn questions(members: &[Member], everywhere: &[(String, Vec<String>)]) -> Vec<Value> {
    let ask = |engine: &str, platform: &str, username: &str| json!({"engine":engine,"platform":platform,"username":username});
    let mut questions = Vec::new();
    for member in members {
        match member {
            Member::Name { name } => {
                for (engine, platforms) in everywhere {
                    questions.extend(platforms.iter().map(|platform| ask(engine, platform, name)));
                }
            }
            Member::Account {
                platform,
                username,
                engine,
                ..
            } => questions.push(ask(engine, platform, username)),
            Member::Phone { .. } | Member::Address { .. } => {}
        }
    }
    questions
}

/// Reads what was typed: a profile link is one account, anything else a username.
fn read_account(input: &str) -> Result<Member, String> {
    let input = input.trim();
    if input.contains([',', ';', '\n']) {
        return Err("Add one at a time.".into());
    }
    // Also explains anything that can't be a username.
    let name = crate::read_names(input)?.remove(0);
    if !input.contains('/') {
        return Ok(Member::Name {
            name: normalize_username(&name).to_owned(),
        });
    }
    let (site, username) =
        crate::linked_account(input).ok_or("Vidocq doesn't know this website.")?;
    let username = sites::short_name(&site.name, &username).to_owned();
    Ok(Member::Account {
        url: site.profile(&site.full_name(&username)),
        platform: site.name.clone(),
        username,
        engine: "native".into(),
        lead: false,
    })
}

pub enum Action {
    /// Check the accounts of this person. The rest is already on its way.
    Check(Person, Vec<Member>),
    OpenSearch(i64),
    OpenLookup(Kind, i64),
}

enum Question {
    Phone(Facts),
    Address(String),
}

enum Answer {
    Phone(phone_lookup::Report),
    Address(address_lookup::Report),
}

/// The latest answers about one person, read once and not on every frame.
struct Overview {
    person: i64,
    search: Option<(i64, String)>,
    changes: Option<Vec<Change>>,
}

pub struct PeoplePanel {
    open: Option<i64>,
    new_name: String,
    input: String,
    region: &'static str,
    find_country: String,
    problem: String,
    confirm_delete: bool,
    overview: Option<Overview>,
    /// Finished lookups of phone numbers and addresses.
    running: Option<mpsc::Receiver<Answer>>,
    alts: alts::AltsPanel,
    /// What to leave out of exported files. The person on screen stays as saved.
    redaction: Redaction,
}

impl Default for PeoplePanel {
    fn default() -> Self {
        Self {
            open: None,
            new_name: String::new(),
            input: String::new(),
            region: "US",
            find_country: String::new(),
            problem: String::new(),
            confirm_delete: false,
            overview: None,
            running: None,
            alts: alts::AltsPanel::default(),
            redaction: Redaction::default(),
        }
    }
}

impl PeoplePanel {
    /// Reads the latest answers again.
    pub fn refresh(&mut self) {
        self.overview = None;
    }

    /// History was replaced: nothing on screen or on its way belongs to it.
    pub fn detach(&mut self) {
        *self = Self::default();
    }

    /// Asks one after another, because the public sources refuse visitors who ask a
    /// lot at once.
    fn ask(&mut self, ctx: &egui::Context, questions: Vec<Question>) {
        if questions.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        thread::spawn(move || {
            for (index, question) in questions.into_iter().enumerate() {
                if index > 0 {
                    // The map allows one question per second.
                    thread::sleep(Duration::from_millis(1100));
                }
                let answer = match question {
                    Question::Phone(facts) => phone_lookup::start(facts, || {})
                        .iter()
                        .last()
                        .map(Answer::Phone),
                    Question::Address(address) => {
                        Some(Answer::Address(address_lookup::again(&address)))
                    }
                };
                if answer.is_some_and(|answer| sender.send(answer).is_err()) {
                    return;
                }
                repaint.request_repaint();
            }
            drop(sender);
            repaint.request_repaint();
        });
        self.running = Some(receiver);
    }

    /// Runs on every frame, so answers are also saved while another page is open.
    pub fn poll(&mut self, database: Option<&Connection>) {
        while let Some(receiver) = &self.running {
            let kept = match (receiver.try_recv(), database) {
                (Ok(Answer::Phone(report)), Some(database)) => {
                    lookup::keep(database, report).map(|_| ())
                }
                (Ok(Answer::Address(report)), Some(database)) => {
                    lookup::keep(database, report).map(|_| ())
                }
                (Ok(_), None) => Ok(()),
                (Err(mpsc::TryRecvError::Empty), _) => return,
                (Err(mpsc::TryRecvError::Disconnected), _) => {
                    self.running = None;
                    Ok(())
                }
            };
            if let Err(error) = kept {
                self.problem = error;
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        busy: bool,
        status: &mut String,
    ) -> Option<Action> {
        let Some(database) = database else {
            ui.heading("People");
            ui.label("Your history could not be opened, so people can't be saved.");
            return None;
        };
        let person = self
            .open
            .and_then(|id| history::person(database, id).ok().flatten());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match person {
                Some(person) => self.show_person(ui, database, person, busy, status),
                None => {
                    self.show_list(ui, database);
                    None
                }
            })
            .inner
    }

    /// Opens this person, or the list of all people.
    pub fn go_to(&mut self, person: Option<i64>) {
        self.open = person;
        self.overview = None;
        self.confirm_delete = false;
        self.problem.clear();
        self.input.clear();
        self.alts = alts::AltsPanel::default();
    }

    fn show_list(&mut self, ui: &mut egui::Ui, database: &Connection) {
        ui.heading("People");
        ui.label(
            "Many people have several usernames, second accounts, phone numbers and \
             addresses. Keep them together here, then check them all with one click.",
        );
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.new_name)
                    .hint_text("Name of the person")
                    .desired_width(260.0),
            );
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let name = self.new_name.trim().to_owned();
            let button = ui.add_enabled(!name.is_empty(), egui::Button::new("Add this person"));
            if button.clicked() || (enter && !name.is_empty()) {
                match history::add_person(database, &name) {
                    Ok(id) => {
                        self.new_name.clear();
                        self.go_to(Some(id));
                    }
                    Err(error) => self.problem = error.to_string(),
                }
            }
        });
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        ui.separator();
        let people = match history::people(database) {
            Ok(people) => people,
            Err(error) => {
                ui.label(error.to_string());
                return;
            }
        };
        if people.is_empty() {
            ui.label("Nobody here yet. Type a name above. Any name works, it's only for you.");
        }
        for person in people {
            ui.push_id(person.id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.link(&person.name).clicked() {
                        self.go_to(Some(person.id));
                    }
                    ui.weak(match members(&person).map(|members| members.len()) {
                        Ok(0) => "nothing added yet".to_owned(),
                        Ok(1) => "1 thing saved".to_owned(),
                        Ok(count) => format!("{count} things saved"),
                        Err(problem) => problem,
                    });
                });
            });
        }
    }

    fn show_person(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        person: Person,
        busy: bool,
        status: &mut String,
    ) -> Option<Action> {
        if ui.button("Back to all people").clicked() {
            self.go_to(None);
            return None;
        }
        ui.heading(&person.name);
        if ui
            .button("Export dossier")
            .on_hover_text("Saves a report on this person as one web page, to give to a client.")
            .clicked()
            && let Some(message) = dossier::save(database, &person, &self.redaction)
        {
            *status = message;
        }
        self.redaction.show(ui);
        let mut members = match members(&person) {
            Ok(members) => members,
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                self.show_edit(ui, database, &person, status);
                return None;
            }
        };
        ui.strong("What belongs to this person");
        if members.is_empty() {
            ui.label(
                "Nothing yet. Add a username, a profile link or a phone number below. You can \
                 add an address from the Address page.",
            );
        }
        let mut remove = None;
        let mut settle = None;
        for (index, member) in members.iter().enumerate() {
            ui.push_id(("member", index), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(member.describe());
                    if let Member::Account { url, lead, .. } = member {
                        ui.hyperlink_to("Open page", url);
                        if *lead {
                            results::show_word(ui, leads::Trust::Inferred);
                            if ui.small_button("Belongs to this person").clicked() {
                                settle = Some(index);
                            }
                        }
                    }
                    if ui.small_button("Remove").clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(Member::Account { lead, .. }) = settle.map(|index| &mut members[index]) {
            *lead = false;
        }
        if let Some(index) = remove {
            members.remove(index);
        }
        if remove.or(settle).is_some()
            && let Err(error) = store(database, person.id, &members)
        {
            *status = error;
        }
        self.show_add(ui, database, &person);
        ui.add_space(8.0);

        let mut action = None;
        let looking = self.running.is_some();
        let ready = !busy && !looking && !members.is_empty();
        let button = egui::Button::new(egui::RichText::new("Check everything now").size(17.0))
            .min_size(egui::vec2(190.0, 36.0));
        if ui.add_enabled(ready, button).clicked() {
            self.problem.clear();
            let questions = members
                .iter()
                .filter_map(|member| match member {
                    Member::Phone { number } => {
                        phone::facts(number, self.region).ok().map(Question::Phone)
                    }
                    Member::Address { address } => Some(Question::Address(address.clone())),
                    _ => None,
                })
                .collect();
            self.ask(ui.ctx(), questions);
            action = Some(Action::Check(person.clone(), members.clone()));
        }
        if busy || looking {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking. You can keep using the other pages.");
            });
        } else {
            ui.label(
                "Looks for every username on all sites, looks at every account again, and looks \
                 up every phone number and address. Do it again any time to see what changed.",
            );
        }
        ui.separator();
        match self.alts.show(ui, database, &person, &members, busy) {
            Some(alts::Next::Add(member)) => {
                *status = match add(database, person.id, &member) {
                    Ok(true) => format!("Added {} to {}.", member.describe(), person.name),
                    Ok(false) => format!("{} already has this.", person.name),
                    Err(error) => error,
                };
            }
            Some(alts::Next::Check(all)) => action = Some(Action::Check(person.clone(), all)),
            None => {}
        }
        self.show_latest(ui, database, &person, &members, status, &mut action);
        ui.add_space(10.0);
        self.show_edit(ui, database, &person, status);
        action
    }

    fn show_add(&mut self, ui: &mut egui::Ui, database: &Connection, person: &Person) {
        // Only a number needs a country.
        let number = self.input.chars().any(|c| c.is_ascii_digit())
            && !self.input.chars().any(char::is_alphabetic);
        let (mut name, mut phone) = (false, false);
        ui.horizontal_wrapped(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Username, profile link or phone number")
                    .desired_width(300.0),
            );
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let filled = !self.input.trim().is_empty();
            if number {
                phone = ui.button("Add as phone number").clicked() || enter;
                name = ui.button("Add as username").clicked();
            } else {
                let button = ui.add_enabled(filled, egui::Button::new("Add"));
                name = button.clicked() || (enter && filled);
            }
        });
        if number {
            ui.horizontal(|ui| {
                ui.label("Country of the phone number:");
                phone_page::country_menu(ui, &mut self.region, &mut self.find_country);
            });
        }
        if name || phone {
            let member = if phone {
                phone::facts(&self.input, self.region).map(|facts| Member::Phone {
                    number: facts.number,
                })
            } else {
                read_account(&self.input)
            };
            match member.and_then(|member| add(database, person.id, &member)) {
                Ok(true) => {
                    self.input.clear();
                    self.problem.clear();
                }
                Ok(false) => self.problem = "You already added this one.".into(),
                Err(problem) => self.problem = problem,
            }
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
    }

    fn show_latest(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        person: &Person,
        members: &[Member],
        status: &mut String,
        action: &mut Option<Action>,
    ) {
        if self
            .overview
            .as_ref()
            .is_none_or(|overview| overview.person != person.id)
        {
            let search = history::person_searches(database, person.id)
                .unwrap_or_default()
                .into_iter()
                .next();
            let changes = search
                .as_ref()
                .and_then(|(id, _)| results::changes_in(database, *id).ok().flatten());
            self.overview = Some(Overview {
                person: person.id,
                search,
                changes,
            });
        }
        let overview = self.overview.as_ref().unwrap();
        let lookups: Vec<_> = history::all_lookups(database)
            .unwrap_or_default()
            .into_iter()
            .filter(|lookup| {
                let wanted = lookup::member(lookup.kind, &lookup.name);
                members.iter().any(|member| member.same(&wanted))
            })
            .collect();
        if overview.search.is_none() && lookups.is_empty() {
            return;
        }
        ui.separator();
        if let Some((id, when)) = &overview.search {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Accounts");
                ui.weak(format!("checked {when}"));
                if ui.button("See all accounts found").clicked() {
                    *action = Some(Action::OpenSearch(*id));
                }
            });
            match &overview.changes {
                Some(changes) => results::show_change_list(ui, changes),
                None => {
                    ui.label("Check again later and Vidocq shows what changed.");
                }
            }
            ui.weak(
                "A username can belong to someone else on another site. Found the right account? \
                 Press \"Add to a person\" next to it in the results.",
            );
        }
        for lookup in &lookups {
            ui.add_space(6.0);
            ui.push_id((lookup::noun(lookup.kind), lookup.id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(lookup::member(lookup.kind, &lookup.name).describe());
                    ui.weak(format!("checked {}", lookup.created));
                    if ui.button("See everything about it").clicked() {
                        *action = Some(Action::OpenLookup(lookup.kind, lookup.id));
                    }
                });
                lookup::show_saved_changes(ui, lookup);
            });
        }
        ui.add_space(6.0);
        if ui.button("Save report").clicked() {
            let list: Vec<_> = members.iter().map(Member::describe).collect();
            let notes = format!("{}\n\n{}", list.join("\n"), person.notes);
            let searches: Vec<_> = overview
                .search
                .iter()
                .map(|(id, _)| (*id, person.name.clone()))
                .collect();
            let lookups: Vec<_> = lookups.iter().collect();
            let title = format!("Vidocq report - {}", person.name);
            let hide = Some((person, &self.redaction));
            if let Some(message) =
                library::save_report(database, &title, &notes, &searches, &lookups, hide)
            {
                *status = message;
            }
        }
    }

    fn show_edit(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        person: &Person,
        status: &mut String,
    ) {
        let mut edited = person.clone();
        let notes = ui.add(
            egui::TextEdit::multiline(&mut edited.notes)
                .hint_text("Notes about this person")
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            ui.menu_button("Rename", |ui| {
                ui.text_edit_singleline(&mut edited.name);
                if ui.button("Done").clicked() {
                    ui.close_menu();
                }
            });
            if !self.confirm_delete {
                self.confirm_delete = ui.button("Delete person").clicked();
                return;
            }
            ui.label("Delete this person? Everything you looked up stays in your history.");
            if ui.button("Yes, delete").clicked() {
                match history::delete_person(database, person.id) {
                    Ok(()) => self.go_to(None),
                    Err(error) => *status = error.to_string(),
                }
            }
            if ui.button("No, keep it").clicked() {
                self.confirm_delete = false;
            }
        });
        if (notes.changed() || edited.name != person.name)
            && !edited.name.trim().is_empty()
            && let Err(error) = history::update_person(database, &edited)
        {
            *status = error.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_becomes_the_right_kind_of_thing() {
        assert_eq!(
            read_account(" @alex_smith "),
            Ok(Member::Name {
                name: "alex_smith".into()
            })
        );
        let link = read_account("https://github.com/fixture").unwrap();
        assert_eq!(link.describe(), "fixture on GitHub");
        assert!(read_account("two names").is_err());
        assert!(read_account("one,two").is_err());
        assert!(read_account("https://example.org/fixture").is_err());
        assert!(read_account("").is_err());
    }

    #[test]
    fn a_check_asks_names_everywhere_and_accounts_only_on_their_site() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let id = history::add_person(&database, "Fixture Person").unwrap();
        let name = Member::Name {
            name: "fixture".into(),
        };
        let row = json!({"profile":{"platform":"some forum","username":"alt","url":"https://example.org/alt"}});
        let checks = [
            json!({"engine":"sherlock","platform":"Some Forum","username":"alt","outcome":"match"}),
        ];
        let alt = Member::from_row(&row, &checks).unwrap();
        let phone = Member::Phone {
            number: "+12025550100".into(),
        };
        let address = Member::Address {
            address: "70 Example Street".into(),
        };
        for member in [&name, &alt, &phone, &address] {
            assert!(add(&database, id, member).unwrap());
            assert!(!add(&database, id, member).unwrap());
        }
        let person = history::person(&database, id).unwrap().unwrap();
        let everywhere = [("native".into(), vec!["GitHub".into(), "GitLab".into()])];
        let questions = questions(&members(&person).unwrap(), &everywhere);
        assert_eq!(questions.len(), 3);
        assert_eq!(questions[2]["platform"], "Some Forum");
        let jobs = investigation::repeat_jobs(&questions, 5, None);
        assert_eq!(jobs.len(), 2);
        assert_eq!(with(&database, &phone), ["Fixture Person"]);
        assert_eq!(with(&database, &address), ["Fixture Person"]);
        let other = Member::Phone {
            number: "+12025550101".into(),
        };
        assert!(with(&database, &other).is_empty());
    }

    #[test]
    fn a_search_becomes_one_person_with_the_mentioned_accounts() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let row = |platform: &str, username: &str, bio: &str| {
            json!({"profile":{"platform":platform,"username":username,
                "url":format!("https://example.invalid/{username}"),"details":{"bio":bio}}})
        };
        let mut hidden = row("gitlab", "hidden", "snap: not_this");
        hidden["removed"] = json!(true);
        let rows = [
            row("github", "fixture", "ig: kim.example and kim@example.org"),
            // The same account in other capitals.
            row(
                "GitHub",
                "Fixture",
                "https://bsky.app/profile/kim.bsky.social",
            ),
            // No check says which engine can ask again.
            row("some forum", "fixture", ""),
            hidden,
        ];
        let (found, mentioned) = from_search(&rows, &[]);
        assert_eq!((found.len(), mentioned.len()), (2, 2));
        let all = [found, mentioned].concat();
        let (id, added) = build(&database, "Fixture Person", &all).unwrap();
        assert_eq!(added, 3);
        let person = history::person(&database, id).unwrap().unwrap();
        let members = members(&person).unwrap();
        let names: Vec<_> = members.iter().map(Member::describe).collect();
        assert_eq!(
            names,
            [
                "fixture on GitHub",
                "kim.example on Instagram",
                "kim on Bluesky"
            ]
        );
        let Member::Account { url, engine, .. } = &members[2] else {
            panic!("not an account");
        };
        assert_eq!(url, "https://bsky.app/profile/kim.bsky.social");
        assert_eq!(engine, "native");
    }

    #[test]
    fn a_mention_on_an_unlisted_site_uses_the_engine_that_checked_it() {
        let lead = Lead {
            platform: "Some Forum".into(),
            username: "alt".into(),
            source: String::new(),
        };
        let engine = |checks: &[Value]| match Member::from_lead(&lead, checks) {
            Member::Account { engine, .. } => engine,
            _ => panic!("not an account"),
        };
        let check = json!({"engine":"supplemental_api","platform":"some forum","username":"alt"});
        assert_eq!(engine(&[check]), "supplemental_api");
        assert_eq!(engine(&[]), "sherlock");
    }
}
