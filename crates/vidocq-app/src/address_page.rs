//! The "Address" page: one box in, everything Vidocq can find out.

use std::{sync::mpsc, thread};

use eframe::egui;
use rusqlite::Connection;

use crate::{
    address::AddressPanel,
    address_lookup::{self, Place, Report},
    clock,
    history::{Kind, Lookup},
    lookup::{self, Card, Shared},
    phone_lookup, pivots,
    search_box::Glance,
    sources::Listing,
    web::Hit,
};

impl lookup::Report for Report {
    const KIND: Kind = Kind::Address;

    fn name(&self) -> &str {
        &self.place.address
    }

    fn title(&self) -> String {
        format!("Address: {}", self.place.address)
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
        self.place.mentioned_in(text)
    }

    fn shown_on(&self, hit: &Hit) -> bool {
        self.place.shown_in(&format!("{} {}", hit.title, hit.text))
            || self.place.shown_in(&hit.url.replace("%20", " "))
    }

    /// Other towns have streets with the same name.
    fn comes_first(&self, hit: &Hit) -> bool {
        self.place
            .in_town(&format!("{} {} {}", hit.title, hit.text, hit.url))
    }

    fn rows(&self) -> Vec<(&'static str, String)> {
        let place = &self.place;
        let mut kind = place.kind.clone();
        if let Some(first) = kind.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        [
            ("What it is", kind),
            ("Built", place.built.clone()),
            ("Phone number", place.phone.clone()),
            ("Website", place.website.clone()),
            ("Neighborhood", place.area.clone()),
            ("City", place.city.clone()),
            ("County", place.county.clone()),
            ("State or region", place.region.clone()),
            ("Postal code", place.postcode.clone()),
            ("Country", place.country.clone()),
            ("Map position", place.position.clone()),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .collect()
    }

    fn remarks(&self) -> Vec<String> {
        let mut remarks = vec!["The map and the company registers do not say who lives at a private address. Pages from the web search may, and can be out of date.".into()];
        remarks.extend(warning(&self.place).map(str::to_owned));
        remarks
    }

    fn shared_with(&self, note: &str, other: &Lookup) -> Option<Shared> {
        let phone: phone_lookup::Report = lookup::read(other).ok()?;
        lookup::shared(&phone, &other.note, self, note)
    }
}

fn warning(place: &Place) -> Option<&'static str> {
    if place.url.is_empty() {
        Some("The map doesn't know this address. Check the spelling, and add the city and country.")
    } else if place.number.is_empty() {
        Some("The map doesn't know a house number here, only the street or place.")
    } else if place.unmapped {
        Some(
            "The map knows this street, but not this house number. Everything below was looked up with the number you typed.",
        )
    } else {
        None
    }
}

enum Step {
    /// The typed address fits several places.
    Choose(Vec<Place>),
    Found(Box<Place>),
    Done(Box<Report>),
}

/// What the user wants to open from this page.
pub enum Next {
    /// A saved search.
    Open(i64),
    /// A saved phone number.
    Phone(i64),
}

#[derive(Default)]
pub struct AddressPage {
    input: String,
    /// Left out of the lookup, such as "Apt 4".
    unit: Option<String>,
    choices: Vec<Place>,
    running: Option<mpsc::Receiver<Step>>,
    card: Card<Report>,
    compare: AddressPanel,
}

impl AddressPage {
    fn run(&mut self, ctx: &egui::Context, work: impl FnOnce(&dyn Fn(Step)) + Send + 'static) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        thread::spawn(move || {
            work(&|step| {
                let _ = sender.send(step);
                repaint.request_repaint();
            });
            drop(sender);
            repaint.request_repaint();
        });
        self.running = Some(receiver);
    }

    /// Looks up an address that was typed into the search box, and files it in a case.
    pub fn find(&mut self, ctx: &egui::Context, address: String, case: Option<i64>) {
        self.input = address;
        self.look_up(ctx);
        self.card.file_in = case;
    }

    pub fn glance(&self) -> Glance {
        let mut glance = self.card.glance(&self.input, self.busy());
        if !self.choices.is_empty() {
            glance.text = format!(
                "The map knows {} places like this. Open it and pick the right one.",
                self.choices.len()
            );
        }
        glance
    }

    fn look_up(&mut self, ctx: &egui::Context) {
        self.choices.clear();
        self.unit = None;
        self.card = Card::default();
        let input = self.input.trim().to_owned();
        self.card.problem = if input.is_empty() {
            "Type an address first.".into()
        } else if input.len() > 300 {
            "That's too long for one address. Type one address at a time.".into()
        } else if !input.chars().any(char::is_alphabetic) {
            "Add the street and the city, not only numbers.".into()
        } else {
            String::new()
        };
        if !self.card.problem.is_empty() {
            return;
        }
        self.unit = address_lookup::split_unit(&input).1;
        self.run(ctx, move |send| match address_lookup::find(&input) {
            // The web search can still find it.
            Err(reason) => {
                let place = Place::typed(&input);
                let mut report = Report::unreachable(&place.address, reason);
                report.place = place.clone();
                send(Step::Found(Box::new(place)));
                send(Step::Done(Box::new(report)));
            }
            Ok(places) if places.len() > 1 => send(Step::Choose(places)),
            Ok(places) => {
                let place = places.into_iter().next();
                examine(place.unwrap_or_else(|| Place::typed(&input)), send);
            }
        });
    }

    /// Looks up the address on screen again.
    fn again(&mut self, ctx: &egui::Context, database: Option<&Connection>) {
        let Some(report) = self.card.report.clone() else {
            return;
        };
        let address = report.place.address.clone();
        let queries = report.place.queries(self.unit.as_deref());
        self.card.begin(database, report);
        self.card.search_web(ctx, &queries);
        self.run(ctx, move |send| {
            send(Step::Done(Box::new(address_lookup::again(&address))));
        });
    }

    /// Runs on every frame, so a lookup is also saved while another page is open.
    pub fn poll(&mut self, ctx: &egui::Context, database: Option<&Connection>) {
        self.card.poll(database);
        while let Some(receiver) = &self.running {
            match receiver.try_recv() {
                Ok(Step::Choose(places)) => self.choices = places,
                Ok(Step::Found(place)) => {
                    let queries = place.queries(self.unit.as_deref());
                    let report = Report {
                        listing: Listing {
                            owners: place.names.clone(),
                            ..Listing::default()
                        },
                        place: *place,
                        checked_at: clock::now(),
                    };
                    self.card.begin(database, report);
                    self.card.search_web(ctx, &queries);
                }
                Ok(Step::Done(report)) => {
                    self.card.report = Some(*report);
                    self.card.finish(database);
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.running = None,
            }
        }
    }

    fn busy(&self) -> bool {
        self.running.is_some() || self.card.searching()
    }

    /// Shows a saved address again.
    pub fn open(&mut self, database: &Connection, id: i64) {
        self.running = None;
        self.choices.clear();
        self.unit = None;
        self.card.open(database, id);
        if let Some(report) = &self.card.report {
            self.input.clone_from(&report.place.address);
        }
    }

    /// Forgets what is on screen, for example after history was replaced.
    pub fn detach(&mut self) {
        *self = Self::default();
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
    ) -> Option<Next> {
        let mut open = None;
        let mut phone = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let busy = self.busy();
                ui.heading("What is at this address?");
                ui.label("Type an address the way you would write it on a letter. Vidocq looks for what is there and who uses it.");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("For example: 350 5th Ave, New York")
                        .font(egui::TextStyle::Heading)
                        .desired_width(560.0),
                );
                let enter = field.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let button = egui::Button::new(egui::RichText::new("Look it up").size(17.0))
                    .min_size(egui::vec2(130.0, 36.0));
                let clicked = ui.add_enabled(!busy, button).clicked();
                if (clicked || enter) && !busy {
                    self.look_up(ui.ctx());
                }
                if !self.card.problem.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.card.problem);
                }
                if busy && self.card.report.is_none() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for it on the map…");
                    });
                }
                self.show_choices(ui);
                if self.card.report.is_some() {
                    phone = self.show_report(ui, database, status, &mut open);
                } else if self.choices.is_empty() {
                    ui.label("Looking it up sends the address to OpenStreetMap and the search engines DuckDuckGo and Bing, and the building to Wikidata and the GLEIF company register. Nobody there is told.");
                }
                ui.add_space(12.0);
                if let (Some(id), Some(database)) =
                    (self.card.show_saved(ui, database, busy, status), database)
                {
                    self.open(database, id);
                }
                ui.add_space(8.0);
                ui.collapsing("Are two addresses the same?", |ui| self.compare.show(ui));
            });
        open.map(Next::Open).or(phone.map(Next::Phone))
    }

    fn show_choices(&mut self, ui: &mut egui::Ui) {
        if self.choices.is_empty() {
            return;
        }
        ui.strong("Which one do you mean?");
        let mut chosen = None;
        for (index, place) in self.choices.iter().enumerate() {
            let area = if place.region.is_empty() || place.country_code == "us" {
                String::new()
            } else {
                format!(" ({})", place.region)
            };
            if ui.button(format!("{}{area}", place.address)).clicked() {
                chosen = Some(index);
            }
        }
        ui.label("Not in the list? Add the city and country, then try again.");
        if let Some(index) = chosen {
            let place = self.choices.swap_remove(index);
            self.choices.clear();
            self.input.clone_from(&place.address);
            self.run(ui.ctx(), move |send| examine(place, send));
        }
    }

    /// Returns a saved phone number the user wants to open.
    fn show_report(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        status: &mut String,
        open: &mut Option<i64>,
    ) -> Option<i64> {
        let place = self.card.report.as_ref()?.place.clone();
        let busy = self.busy();
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.heading(&place.address);
            if self.running.is_some() {
                ui.spinner();
                ui.label("Asking public sources…");
            }
        });
        if let Some(unit) = &self.unit {
            ui.label(format!(
                "Maps only know the whole building. The web search also looks for \"{unit}\"."
            ));
        }
        if let Some(warning) = warning(&place) {
            ui.colored_label(super::caution_color(ui), warning);
        }
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.strong("Who is there");
            let anybody = self.card.show_owners(ui, open, None);
            if anybody {
                ui.weak("Businesses move. Check that the page is up to date.");
            } else if !busy {
                ui.label("The free lists Vidocq asks don't name a business here.");
                if self
                    .card
                    .report
                    .as_ref()
                    .is_some_and(|report| !report.listing.web.is_empty())
                {
                    ui.label("Look at the web pages below.");
                }
                ui.label("The map and the company registers don't say who lives at a private address. Pages under \"On the web\" may.");
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("See it on Google Maps").clicked() {
                    lookup::browse(
                        ui,
                        "https://www.google.com/maps/search/?api=1",
                        "query",
                        &place.address,
                    );
                }
                if ui.button("Search Google for it").clicked() {
                    let street = format!("{} {}", place.number, place.road);
                    let mut words = vec![place.address.clone()];
                    if !place.number.is_empty() {
                        words.push(format!("{street}, {}", place.city));
                        words.push(format!("{street} {}", place.city));
                    }
                    lookup::web_search(ui, &words);
                }
                if ui.button("Copy address").clicked() {
                    ui.ctx().copy_text(place.address.clone());
                }
            });
        });
        pivots::show(ui, pivots::address(&place));
        self.card.show_web(ui, database);
        if !busy {
            self.card.show_changes(ui);
        }
        self.card.show_facts(ui);
        if !place.url.is_empty() {
            ui.horizontal(|ui| {
                ui.hyperlink_to("See it on OpenStreetMap", &place.url);
                ui.weak("Map data © OpenStreetMap contributors");
            });
        }
        let phone = if busy {
            None
        } else {
            self.card.show_hints(ui, database)
        };
        if !busy && self.card.show_failed(ui) {
            self.again(ui.ctx(), database);
        }
        self.card.show_filing(ui, database, busy, status);
        phone
    }
}

fn examine(place: Place, send: &dyn Fn(Step)) {
    send(Step::Found(Box::new(place.clone())));
    send(Step::Done(Box::new(address_lookup::examine(place))));
}
