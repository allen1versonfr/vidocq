//! The "Phone number" page: one box in, everything Vidocq can find out.

use std::sync::mpsc;

use eframe::egui;
use rusqlite::Connection;

use crate::{
    address_lookup, clock,
    history::{Kind, Lookup},
    lookup::{self, Card, Shared},
    phone::{self, Facts},
    phone_lookup::{self, Report},
    pivots,
    search_box::Glance,
    sources::Listing,
};

impl lookup::Report for Report {
    const KIND: Kind = Kind::Phone;

    fn name(&self) -> &str {
        &self.facts.number
    }

    fn title(&self) -> String {
        format!("Phone number: {}", self.facts.international)
    }

    fn listing(&self) -> &Listing {
        &self.listing
    }

    fn listing_mut(&mut self) -> &mut Listing {
        &mut self.listing
    }

    fn checked_at(&self) -> &str {
        &self.checked_at
    }

    fn renew(self, old: &Self) -> Self {
        Self::renew(self, old)
    }

    fn mentioned_in(&self, text: &str) -> bool {
        self.facts.mentioned_in(text)
    }

    fn rows(&self) -> Vec<(&'static str, String)> {
        let facts = &self.facts;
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

    fn remarks(&self) -> Vec<String> {
        let mut remarks = vec![STARTED.to_owned()];
        if let Some(complaints) = self.complaints.as_ref().filter(|sum| sum.count > 0) {
            remarks.push(format!(
                "Spam complaints (United States): {} {FAKED}",
                complaint_line(complaints)
            ));
        }
        remarks
    }

    fn shared_with(&self, note: &str, other: &Lookup) -> Option<Shared> {
        let address: address_lookup::Report = lookup::read(other).ok()?;
        lookup::shared(self, note, &address, &other.note)
    }
}

const STARTED: &str =
    "Place and phone company are where the number started. People can move and keep their number.";
const FAKED: &str = "Scammers can fake the number you see, so the real owner may be innocent.";

/// Usual spellings for a web search.
fn search_words(facts: &Facts) -> Vec<String> {
    facts.spellings().into_iter().take(7).collect()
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

/// What the user wants to open from this page.
pub enum Next {
    /// A saved search.
    Open(i64),
    /// Look for this person on the "Real name" page.
    Name(String),
    /// A saved address.
    Address(i64),
}

pub struct PhonePage {
    input: String,
    region: &'static str,
    find_country: String,
    running: Option<mpsc::Receiver<Report>>,
    card: Card<Report>,
    compare: [String; 2],
}

impl Default for PhonePage {
    fn default() -> Self {
        Self {
            input: String::new(),
            region: "US",
            find_country: String::new(),
            running: None,
            card: Card::default(),
            compare: Default::default(),
        }
    }
}

impl PhonePage {
    pub fn region(&self) -> &'static str {
        self.region
    }

    pub fn choose_country(&mut self, ui: &mut egui::Ui) {
        country_menu(ui, &mut self.region, &mut self.find_country);
    }

    /// Looks up a number that was typed into the search box, and files it in a case.
    pub fn find(
        &mut self,
        ctx: &egui::Context,
        database: Option<&Connection>,
        number: String,
        case: Option<i64>,
    ) {
        self.detach();
        self.input = number;
        self.card.file_in = case;
        self.look_up(ctx, database);
    }

    pub fn glance(&self) -> Glance {
        self.card.glance(&self.input, self.busy())
    }

    fn look_up(&mut self, ctx: &egui::Context, database: Option<&Connection>) {
        let facts = match phone::facts(&self.input, self.region) {
            Ok(facts) => facts,
            Err(problem) => {
                self.card.problem = problem;
                return;
            }
        };
        self.card.begin(
            database,
            Report {
                facts: facts.clone(),
                checked_at: clock::now(),
                ..Report::default()
            },
        );
        self.card.search_web(ctx, &facts.queries());
        let repaint = ctx.clone();
        self.running = Some(phone_lookup::start(facts, move || {
            repaint.request_repaint();
        }));
    }

    /// Runs on every frame, so a lookup is also saved while another page is open.
    pub fn poll(&mut self, database: Option<&Connection>) {
        self.card.poll(database);
        let Some(receiver) = &self.running else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok(report) => self.card.report = Some(report),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        self.running = None;
        self.card.finish(database);
    }

    fn busy(&self) -> bool {
        self.running.is_some() || self.card.searching()
    }

    /// Shows a saved number again.
    pub fn open(&mut self, database: &Connection, id: i64) {
        self.running = None;
        self.card.open(database, id);
        if let Some(report) = &self.card.report {
            self.input.clone_from(&report.facts.international);
        }
    }

    /// Forgets what is on screen, for example after history was replaced.
    pub fn detach(&mut self) {
        *self = Self {
            region: self.region,
            ..Self::default()
        };
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
    ) -> Option<Next> {
        let mut open = None;
        let mut name = None;
        let mut address = None;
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
                go |= ui.add_enabled(!self.busy(), button).clicked();
                if go && !self.busy() {
                    self.look_up(ui.ctx(), database);
                }
                if !self.card.problem.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.card.problem);
                }
                if self.card.report.is_some() {
                    address = self.show_report(ui, database, status, &mut open, &mut name);
                } else {
                    ui.label("Looking it up sends the number to the search engines DuckDuckGo and Bing, Wikidata, OpenStreetMap and, for American numbers, the US government's list of unwanted calls. Nobody gets a call or a message.");
                }
                ui.add_space(12.0);
                let busy = self.busy();
                if let (Some(id), Some(database)) =
                    (self.card.show_saved(ui, database, busy, status), database)
                {
                    self.open(database, id);
                }
                self.show_compare(ui);
            });
        open.map(Next::Open)
            .or(name.map(Next::Name))
            .or(address.map(Next::Address))
    }

    /// Returns a saved address the user wants to open.
    fn show_report(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
        open: &mut Option<i64>,
        name: &mut Option<String>,
    ) -> Option<i64> {
        let report = self.card.report.clone()?;
        let facts = &report.facts;
        let busy = self.busy();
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
            let anybody = self.card.show_owners(ui, open, Some(name));
            if anybody {
                ui.weak("Numbers change hands. Check that the page is up to date.");
            } else if !busy {
                if report.listing.asked.is_empty() {
                    ui.label("No source could be asked. Check your internet connection and try again.");
                } else {
                    ui.label("The free lists Vidocq asks don't name an owner. They mostly know bigger businesses.");
                }
                if !report.listing.web.is_empty() {
                    ui.label("Look at the web pages below. People and shops often put their number on a website.");
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Search Google for it").clicked() {
                    lookup::web_search(ui, &search_words(facts));
                }
                if ui.button("Copy number").clicked() {
                    ui.ctx().copy_text(facts.number.clone());
                }
            });
        });
        pivots::show(ui, pivots::phone(&facts.number));
        self.card.show_web(ui, database);
        if !busy {
            self.card.show_changes(ui);
        }
        self.card.show_facts(ui);
        ui.weak(STARTED);

        if let Some(complaints) = &report.complaints {
            ui.add_space(6.0);
            ui.strong("Spam complaints (United States)");
            if complaints.count == 0 {
                ui.label("Nobody complained to the US government about this number.");
            } else {
                ui.colored_label(super::caution_color(ui), complaint_line(complaints));
                ui.weak(FAKED);
            }
        }
        let address = if busy {
            None
        } else {
            self.card.show_hints(ui, database)
        };
        if !busy && self.card.show_failed(ui) {
            self.input.clone_from(&facts.international);
            self.look_up(ui.ctx(), database);
        }
        self.card.show_filing(ui, database, busy, status);
        address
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

fn complaint_line(complaints: &phone_lookup::Complaints) -> String {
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

    #[test]
    fn web_search_covers_the_usual_spellings() {
        let words = search_words(&phone::facts("202 555 0100", "US").unwrap());
        for expected in ["+12025550100", "202-555-0100"] {
            assert!(words.iter().any(|word| word == expected), "{words:?}");
        }
    }
}
