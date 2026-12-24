//! Web pages that name a username: forums, comments, old profiles and other places that no
//! list of sites covers.

use std::sync::mpsc::TryRecvError;

use eframe::egui;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    history, lookup,
    web::{self, Findings, Hit},
};

/// More would keep the browser window open for minutes.
const NAMES: usize = 3;

/// What is saved with a search.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pages {
    pub hits: Vec<Hit>,
    pub asked: Vec<String>,
    pub failed: Vec<(String, String)>,
    /// Usernames there was no room for.
    pub left_out: Vec<String>,
}

/// Whether the whole username is in the text, and not only a part of a longer one.
fn names(text: &str, username: &str) -> bool {
    let (text, username) = (text.to_lowercase(), username.to_lowercase());
    let inside = |letter: char| letter.is_alphanumeric() || matches!(letter, '_' | '-');
    !username.is_empty()
        && text.match_indices(&username).any(|(at, _)| {
            let (before, after) = (&text[..at], &text[at + username.len()..]);
            !before.chars().next_back().is_some_and(inside)
                && !after.chars().next().is_some_and(inside)
        })
}

/// The name alone mostly gives the best known pages. The others lead to smaller places.
fn queries(username: &str) -> [String; 3] {
    let name = format!("\"{}\"", username.replace('"', " "));
    [
        name.clone(),
        format!("{name} profile"),
        format!("{name} forum comments"),
    ]
}

struct Running {
    search: web::Search,
    usernames: Vec<String>,
    left_out: Vec<String>,
    found: Findings,
    needs_person: bool,
    /// The saved search it belongs to, once that is saved.
    record: Option<i64>,
}

impl Running {
    fn pages(&self) -> Pages {
        Pages {
            hits: self.found.hits.clone(),
            asked: self.found.asked.clone(),
            failed: self.found.failed.clone(),
            left_out: self.left_out.clone(),
        }
    }
}

#[derive(Default)]
pub struct UsernameWeb {
    running: Option<Running>,
    /// Finished before the search itself was saved.
    waiting: Option<Pages>,
    /// The pages of one saved search.
    shown: Option<(i64, Pages)>,
}

impl UsernameWeb {
    pub fn start(&mut self, ctx: &egui::Context, database: Option<&Connection>, all: &[String]) {
        // What was found so far stays with the earlier search.
        let _ = self.stop("Another search was started", database);
        self.waiting = None;
        let (usernames, left_out) = all.split_at(all.len().min(NAMES));
        let queries: Vec<_> = usernames.iter().flat_map(|name| queries(name)).collect();
        if queries.is_empty() {
            return;
        }
        let repaint = ctx.clone();
        self.running = Some(Running {
            search: web::start(web::questions(&queries), move || repaint.request_repaint()),
            usernames: usernames.to_vec(),
            left_out: left_out.to_vec(),
            found: Findings::default(),
            needs_person: false,
            record: None,
        });
    }

    /// Lets go of pages whose search never got saved, so the next one doesn't take them over.
    pub fn forget_unsaved(&mut self) {
        self.running = self.running.take().filter(|one| one.record.is_some());
        self.waiting = None;
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// The search itself is saved now, so the pages can be saved with it.
    pub fn attach(&mut self, database: Option<&Connection>, record: i64) -> Result<(), String> {
        if let Some(running) = self.running.as_mut().filter(|one| one.record.is_none()) {
            running.record = Some(record);
        }
        match self.waiting.take() {
            Some(pages) => self.keep(database, record, pages),
            None => Ok(()),
        }
    }

    fn keep(
        &mut self,
        database: Option<&Connection>,
        record: i64,
        pages: Pages,
    ) -> Result<(), String> {
        let text = json!(pages).to_string();
        self.shown = Some((record, pages));
        match database {
            Some(database) => history::set_web(database, record, &text)
                .map_err(|error| format!("The web pages could not be saved. {error}")),
            None => Ok(()),
        }
    }

    /// Runs on every frame, so the pages are also saved while another page is open.
    pub fn poll(&mut self, database: Option<&Connection>) -> Result<(), String> {
        while let Some(running) = &mut self.running {
            match running.search.steps.try_recv() {
                Ok(web::Step::NeedsPerson) => running.needs_person = true,
                Ok(web::Step::Part(engine, mut answer)) => {
                    running.needs_person = false;
                    for hit in answer.iter_mut().flatten() {
                        let text = format!("{} {} {}", hit.title, hit.text, hit.url);
                        hit.exact = running.usernames.iter().any(|name| names(&text, name));
                    }
                    running.found.add(engine, answer);
                }
                Ok(web::Step::Done(Ok(()))) => return self.end(database),
                Ok(web::Step::Done(Err(reason))) => return self.stop(&reason, database),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    return self.stop("The check stopped unexpectedly", database);
                }
            }
        }
        Ok(())
    }

    /// Ends it early and keeps what was found.
    fn stop(&mut self, reason: &str, database: Option<&Connection>) -> Result<(), String> {
        if let Some(running) = &mut self.running {
            running.found.stop(reason);
        }
        self.end(database)
    }

    fn end(&mut self, database: Option<&Connection>) -> Result<(), String> {
        let Some(running) = self.running.take() else {
            return Ok(());
        };
        let pages = running.pages();
        match running.record {
            Some(record) => self.keep(database, record, pages),
            None => {
                self.waiting = Some(pages);
                Ok(())
            }
        }
    }

    /// The saved search was deleted, or all of history was replaced.
    pub fn detach(&mut self) {
        *self = Self::default();
    }

    /// Shows the pages of the search on screen, which has no record while it still runs.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        record: Option<i64>,
    ) -> Result<(), String> {
        // Another saved search may be on screen while this one goes on.
        let here = self
            .running
            .as_ref()
            .filter(|running| running.record == record);
        if let Some(running) = here {
            ui.add_space(8.0);
            ui.heading("On the web");
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                if running.needs_person {
                    ui.colored_label(
                        super::caution_color(ui),
                        "Look at the browser window that opened. It wants to know that you are a person. Answer it there.",
                    );
                } else {
                    ui.label("Searching the web for pages with this username. A browser window opens and closes by itself.");
                }
            });
            let stop = ui.button("Skip the rest of the web search").clicked();
            show_pages(ui, &running.found.hits, false);
            if stop {
                return self.stop("You skipped it", database);
            }
            return Ok(());
        }
        let pages = match (&self.waiting, record, database) {
            (Some(pages), None, _) => pages,
            (_, Some(id), Some(database)) => {
                if self.shown.as_ref().is_none_or(|(shown, _)| *shown != id) {
                    self.shown = Some((id, saved(database, id)?));
                }
                &self.shown.as_ref().unwrap().1
            }
            _ => match &self.shown {
                Some((shown, pages)) if Some(*shown) == record => pages,
                _ => return Ok(()),
            },
        };
        if pages.asked.is_empty() && pages.failed.is_empty() {
            return Ok(());
        }
        ui.add_space(8.0);
        ui.heading("On the web");
        if !pages.asked.is_empty() {
            show_pages(ui, &pages.hits, true);
        }
        for (source, reason) in &pages.failed {
            ui.label(format!("Couldn't check {source}: {reason}."));
        }
        if !pages.left_out.is_empty() {
            ui.label(format!(
                "Only the first {NAMES} usernames were searched on the web. Search for these on their own: {}.",
                pages.left_out.join(", ")
            ));
        }
        Ok(())
    }
}

/// Folded up, so a long list doesn't push the accounts off the screen.
fn show_pages(ui: &mut egui::Ui, hits: &[Hit], done: bool) {
    if hits.is_empty() {
        lookup::show_hits(ui, hits, "this username", done);
        return;
    }
    let title = match hits.len() {
        1 => "1 web page found. Click to see it".to_owned(),
        count => format!("{count} web pages found. Click to see them"),
    };
    egui::CollapsingHeader::new(title)
        .id_salt("username_pages")
        .show(ui, |ui| {
            lookup::show_hits(ui, hits, "this username", done);
        });
}

/// The pages saved with a search. Searches made by earlier versions have none.
pub fn saved(database: &Connection, record: i64) -> Result<Pages, String> {
    let text = history::web(database, record).map_err(|error| error.to_string())?;
    if text.is_empty() {
        return Ok(Pages::default());
    }
    serde_json::from_str(&text).map_err(|_| "The saved web pages are damaged.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whole_username_counts() {
        for text in [
            "Posts by Fixture_99",
            "https://example.org/u/fixture_99",
            "thanks @fixture_99!",
            "https://fixture_99.example.org/",
        ] {
            assert!(names(text, "fixture_99"), "{text}");
        }
        for text in ["fixture_991", "my_fixture_99", "fixture 99", ""] {
            assert!(!names(text, "fixture_99"), "{text}");
        }
        // Small letters of some alphabets take more room than capital ones.
        assert!(names("İİ fixture", "fixture"));
        assert!(!names("anything", ""));
    }

    #[test]
    fn pages_are_saved_with_their_search_whichever_ends_first() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let id = history::save(&database, "fixture", "[]", "[]").unwrap();
        assert_eq!(saved(&database, id).unwrap(), Pages::default());
        let pages = Pages {
            hits: vec![Hit::default()],
            asked: vec!["Bing".into()],
            ..Pages::default()
        };
        let mut panel = UsernameWeb {
            waiting: Some(pages.clone()),
            ..UsernameWeb::default()
        };
        panel.attach(Some(&database), id).unwrap();
        assert_eq!(saved(&database, id).unwrap(), pages);
        assert!(panel.waiting.is_none());
        panel.waiting = Some(pages.clone());
        panel.forget_unsaved();
        // A search without web pages must not take over those of another one.
        let other = history::save(&database, "other", "[]", "[]").unwrap();
        panel.attach(Some(&database), other).unwrap();
        assert_eq!(saved(&database, other).unwrap(), Pages::default());
        // A copy keeps them too.
        let copy = folder.path().join("copy.sqlite");
        history::backup(&database, &copy).unwrap();
        history::delete(&database, id).unwrap();
        let mut database = database;
        history::restore(&mut database, &copy, &folder.path().join("before.sqlite")).unwrap();
        assert_eq!(saved(&database, id).unwrap(), pages);
    }
}
