//! The "Watch list" page: usernames to keep an eye on, and what changed about them.

use std::path::PathBuf;

use eframe::egui;

use super::{
    clock,
    watch::{Checked, Item, Line, Round, Watch},
};

pub struct WatchPage {
    /// The app's own folder. Nothing when Windows doesn't name one.
    folder: Option<PathBuf>,
    watch: Watch,
    /// Set while the list is being checked.
    round: Option<Round>,
    /// Typed into the field for a new name.
    name: String,
    /// What is wrong with the typed name, or with saving the list.
    problem: String,
}

/// Older checks are folded up, because everything that is open is drawn on every frame.
const OPEN_CHECKS: usize = 20;

/// How many names there are and when they were checked.
fn headline(items: &[Item]) -> String {
    let names = match items.len() {
        1 => "1 watched name was".to_owned(),
        count => format!("{count} watched names were"),
    };
    match items.iter().map(|item| item.checked_at.as_str()).max() {
        // Times in this format sort like text.
        Some(last) if !last.is_empty() => {
            format!(
                "{names} last checked on {}.",
                last.get(..10).unwrap_or(last)
            )
        }
        _ => format!("{names} never checked."),
    }
}

impl WatchPage {
    pub fn new(folder: Option<PathBuf>) -> Self {
        Self {
            watch: folder.as_deref().map(Watch::load).unwrap_or_default(),
            folder,
            round: None,
            name: String::new(),
            problem: String::new(),
        }
    }

    fn save(&mut self) {
        self.problem = match self.folder.as_deref().map(|folder| self.watch.save(folder)) {
            Some(Ok(())) => String::new(),
            Some(Err(error)) => format!("The watch list could not be saved. {error}."),
            None => "The watch list can't be saved, because Vidocq has no folder on this computer."
                .into(),
        };
    }

    pub fn has(&self, query: &str) -> bool {
        self.watch.has(query)
    }

    /// Puts a saved search on the list, or takes it off when it is there.
    pub fn toggle(&mut self, item: Item) {
        if self.watch.has(&item.query) {
            self.watch.remove(&item.query);
        } else {
            self.watch.add(item);
        }
        self.save();
    }

    fn add_typed(&mut self) {
        let names = match super::read_names(&self.name) {
            Ok(names) => names,
            Err(problem) => {
                self.problem = problem;
                return;
            }
        };
        let mut added = false;
        for query in names {
            added |= self.watch.add(Item {
                query,
                ..Item::default()
            });
        }
        if added {
            self.name.clear();
            self.save();
        } else {
            self.problem = "This name is already on the list.".into();
        }
    }

    /// Starts going through the list. `next` gives the first one.
    pub fn begin(&mut self) {
        self.round = Some(Round::new(&self.watch, clock::now()));
    }

    pub fn checking(&self) -> bool {
        self.round.is_some()
    }

    /// The next search to check. Nothing when the list is done.
    pub fn next(&mut self) -> Option<Item> {
        let item = self.round.as_mut()?.next(&mut self.watch);
        if item.is_none() {
            self.round = None;
        }
        item
    }

    /// Takes in how the check from `next` ended, and saves it.
    pub fn finished(&mut self, result: Result<Checked, String>) {
        if let Some(round) = &self.round {
            round.finished(&mut self.watch, result);
            self.save();
        }
    }

    /// Leaves out what was not checked yet.
    pub fn stop(&mut self) {
        self.round = None;
    }

    /// The saved search of this one is gone, so the next check starts over.
    pub fn forget_record(&mut self, query: &str) {
        if let Some(item) = self.watch.item(query) {
            item.record = None;
        }
    }

    /// Returns true when the list should be checked now. `busy` is for any running search.
    pub fn show(&mut self, ui: &mut egui::Ui, busy: bool) -> bool {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui, busy))
            .inner
    }

    fn contents(&mut self, ui: &mut egui::Ui, busy: bool) -> bool {
        ui.heading("Watch list");
        if !self.watch.items.is_empty() {
            ui.label(headline(&self.watch.items));
        }
        ui.label("Nothing is checked by itself. When you press the button, Vidocq sends the usernames to the same sites as last time again, and to no others. A name you add here is searched for the first time then, on the sites that are ticked on the Search page.");
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .hint_text("Username")
                    .desired_width(240.0),
            );
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("Add").clicked() || enter {
                self.add_typed();
            }
        });
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        ui.add_space(6.0);
        if self.watch.items.is_empty() {
            ui.label("Nobody is on the list yet. Add a username above, or press \"Watch this search\" on the Results page.");
        }
        self.show_items(ui);
        let ready = !busy && !self.watch.items.is_empty();
        let check = ui
            .add_enabled(ready, egui::Button::new("Check watched now"))
            .clicked();
        if let Some(round) = &self.round {
            let (query, waiting) = round.progress();
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Checking {query}. {waiting} more after this. Stop below ends all of it."
                ));
            });
        } else if busy {
            ui.label("Another search is running. Wait for it to finish first.");
        }
        ui.add_space(8.0);
        self.show_feed(ui);
        check
    }

    fn show_items(&mut self, ui: &mut egui::Ui) {
        let mut remove = None;
        for item in &self.watch.items {
            ui.horizontal_wrapped(|ui| {
                ui.strong(&item.query);
                ui.weak(if item.checked_at.is_empty() {
                    "Not checked yet".to_owned()
                } else {
                    format!("Last checked: {}", item.checked_at)
                });
                if ui.button("Remove").clicked() {
                    remove = Some(item.query.clone());
                }
                if !item.problem.is_empty() {
                    ui.colored_label(super::caution_color(ui), &item.problem);
                }
            });
        }
        if let Some(query) = remove {
            self.watch.remove(&query);
            self.save();
        }
    }

    fn show_feed(&self, ui: &mut egui::Ui) {
        ui.heading("What changed");
        if self.watch.feed.is_empty() {
            ui.label("Nothing here yet. Changes show up after a check.");
        }
        let checks: Vec<_> = self.watch.feed.chunk_by(|a, b| a.at == b.at).collect();
        let (older, newest) = checks.split_at(checks.len().saturating_sub(OPEN_CHECKS));
        for check in newest.iter().rev() {
            show_check(ui, check);
        }
        if !older.is_empty() {
            egui::CollapsingHeader::new(format!("Older checks ({})", older.len()))
                .id_salt("older_checks")
                .show(ui, |ui| {
                    for check in older.iter().rev() {
                        show_check(ui, check);
                    }
                });
        }
    }
}

fn show_check(ui: &mut egui::Ui, check: &[Line]) {
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        ui.weak(format!("Checked: {}", check[0].at));
        for lines in check.chunk_by(|a, b| a.query == b.query) {
            ui.strong(&lines[0].query);
            for line in lines {
                ui.label(&line.text);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{NO_CHANGES, lines};

    fn item(query: &str, checked_at: &str) -> Item {
        Item {
            query: query.into(),
            checked_at: checked_at.into(),
            ..Item::default()
        }
    }

    /// Draws the page and returns every text with its place.
    fn draw(page: &mut WatchPage) -> Vec<(String, f32)> {
        draw_in(page, 900.0)
    }

    fn draw_in(page: &mut WatchPage, height: f32) -> Vec<(String, f32)> {
        let ctx = egui::Context::default();
        let mut texts = Vec::new();
        // The first pass only measures.
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, height),
                )),
                ..egui::RawInput::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(!page.show(ui, false));
                });
            });
            texts = output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.pos.y)),
                    _ => None,
                })
                .collect();
        }
        texts
    }

    #[test]
    fn the_top_line_says_when_names_were_checked() {
        assert_eq!(
            headline(&[
                item("a", "2026-01-02T03:04:05Z"),
                item("b", "2026-02-03T00:00:00Z"),
                item("c", "")
            ]),
            "3 watched names were last checked on 2026-02-03."
        );
        assert_eq!(
            headline(&[item("a", "")]),
            "1 watched name was never checked."
        );
    }

    #[test]
    fn typed_and_toggled_names_are_kept_on_disk() {
        let folder = tempfile::tempdir().unwrap();
        let open = || WatchPage::new(Some(folder.path().to_owned()));
        let mut page = open();
        page.name = "@Fixture".into();
        page.add_typed();
        assert!(page.name.is_empty() && page.problem.is_empty());
        assert!(open().has("fixture"));

        page.name = "fixture".into();
        page.add_typed();
        assert!(page.problem.contains("already"));
        page.name = "two words".into();
        page.add_typed();
        assert!(page.problem.contains("space"));

        page.toggle(item("other", "2026-01-02T03:04:05Z"));
        assert!(open().has("other"));
        page.toggle(item("OTHER", ""));
        assert!(!open().has("other") && open().has("fixture"));
    }

    #[test]
    fn a_check_is_saved_as_soon_as_it_ends() {
        let folder = tempfile::tempdir().unwrap();
        let mut page = WatchPage::new(Some(folder.path().to_owned()));
        page.toggle(item("fixture", ""));
        page.toggle(item("other", ""));
        page.begin();
        assert_eq!(page.next().unwrap().query, "fixture");
        page.finished(Ok(Checked {
            record: 3,
            at: "2026-01-02T03:04:05Z".into(),
            changes: Some(Vec::new()),
        }));
        let saved = Watch::load(folder.path());
        assert_eq!(saved.items[0].record, Some(3));
        assert_eq!(saved.feed[0].text, NO_CHANGES);
        assert!(page.next().is_some() && page.checking());
        assert!(page.next().is_none() && !page.checking());
    }

    #[test]
    fn the_newest_check_is_shown_first() {
        let mut page = WatchPage::new(None);
        let texts = draw(&mut page);
        assert!(texts.iter().any(|(text, _)| text.starts_with("Nobody is")));

        let mut broken = item("fixture", "2026-01-02T03:04:05Z");
        broken.problem = "Fictional problem".into();
        page.watch.add(broken);
        for at in ["2026-01-01T00:00:00Z", "2026-01-02T03:04:05Z"] {
            page.watch.append(lines(at, "fixture", Some(&[])));
        }
        let texts = draw(&mut page);
        let place = |wanted: &str| {
            let found = texts.iter().find(|(text, _)| text == wanted);
            found.unwrap_or_else(|| panic!("{wanted}")).1
        };
        place("Fictional problem");
        place(NO_CHANGES);
        assert!(place("Checked: 2026-01-02T03:04:05Z") < place("Checked: 2026-01-01T00:00:00Z"));
    }

    #[test]
    fn older_checks_are_folded_up_and_not_lost() {
        let mut page = WatchPage::new(None);
        for number in 0..OPEN_CHECKS + 3 {
            let at = format!("check {number}");
            page.watch.append(lines(&at, "fixture", Some(&[])));
        }
        // Only what is in the window is drawn, so make it tall enough for all of them.
        let texts = draw_in(&mut page, 9000.0);
        let shown = |wanted: &str| texts.iter().any(|(text, _)| text == wanted);
        assert!(shown("Older checks (3)"));
        assert!(shown("Checked: check 3") && !shown("Checked: check 2"));
    }
}
