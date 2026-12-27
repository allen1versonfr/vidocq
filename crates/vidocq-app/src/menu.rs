//! What the menu on the left lists, and the choice to show the expert pages.

use std::{
    fs,
    path::{Path, PathBuf},
};

use eframe::egui;
use serde_json::Value;

use super::Page;

/// The pages for everyday use, under a heading that says what they are for.
const EVERYDAY: [(&str, &[(Page, &str)]); 4] = [
    (
        "Look up",
        &[
            (Page::Search, "Search"),
            (Page::Results, "Results"),
            (Page::Name, "Real name"),
            (Page::Phone, "Phone number"),
            (Page::Email, "Email"),
            (Page::Address, "Address"),
            (Page::Website, "Website"),
            (Page::Photo, "Photo"),
            (Page::Car, "Car"),
            (Page::Bitcoin, "Bitcoin"),
            (Page::Posts, "Instagram, TikTok"),
            (Page::Vsco, "VSCO"),
            (Page::OldPages, "Old pages"),
        ],
    ),
    (
        "Saved",
        &[(Page::People, "People"), (Page::History, "History")],
    ),
    ("Clean up", &[(Page::CleanSweep, "CleanSweep")]),
    (
        "App",
        &[
            (Page::SiteCheck, "Test all sites"),
            (Page::Settings, "Settings"),
        ],
    ),
];

/// Pages few people need, with what each is for.
type Extra = (Page, &'static str, &'static str);

const MORE: [Extra; 14] = [
    (
        Page::Watch,
        "Watch list",
        "Checks the usernames you keep an eye on again when you ask, and shows only what changed.",
    ),
    (
        Page::Follows,
        "Following & followers",
        "Saves whom an Instagram or TikTok profile follows and who follows it, and shows what changed.",
    ),
    (
        Page::Friends,
        "Friend edges",
        "Shows who follows each other, from the lists saved on the Following & followers page.",
    ),
    (
        Page::PersonGraph,
        "Person graph",
        "Draws the accounts found for a saved person, and lists whom they follow in common.",
    ),
    (
        Page::BrokerReport,
        "Import a report",
        "Turns a report from a people-search site into leads that you can look up.",
    ),
    (
        Page::Mentions,
        "Mentions",
        "Shows whom the saved posts of an Instagram or TikTok profile tag or mention, and where Instagram ones were posted from.",
    ),
    (
        Page::Clips,
        "Twitch clips",
        "Lists the public clips of a Twitch channel and saves their thumbnails.",
    ),
    (
        Page::VideoFrame,
        "Frame from a video",
        "Saves the picture at one moment of a video on the web.",
    ),
    (
        Page::Transcript,
        "Transcript search",
        "Finds the moments in a video where a name or other words are said.",
    ),
    (
        Page::ReverseImage,
        "Reverse image search",
        "Asks Yandex which web pages show a picture.",
    ),
    (
        Page::PictureMatches,
        "Picture matches",
        "Finds accounts that have the same saved profile picture.",
    ),
    (
        Page::ProfileLinks,
        "BeReal and Venmo links",
        "Checks if a BeReal or Venmo link someone gave you looks right.",
    ),
    (
        Page::Affiliations,
        "Schools and groups",
        "Keeps track of papers people gave you about a school or group.",
    ),
    (
        Page::Diagnostics,
        "App health",
        "Shows if the app itself is running well.",
    ),
];

/// Pages that need a specially written file or are for developers.
const EXPERT: [Extra; 5] = [
    (
        Page::Directory,
        "Business records",
        "Looks up a business in a records file you already have.",
    ),
    (
        Page::AccountEvidence,
        "Account records",
        "Shows dated records about one account from a file you already have.",
    ),
    (
        Page::Association,
        "Compare two accounts",
        "Compares two accounts using an evidence file you already have.",
    ),
    (
        Page::Benchmarks,
        "Accuracy scores",
        "For developers: scores from accuracy tests.",
    ),
    (
        Page::TestRunner,
        "Offline tests",
        "For developers: tests that use made-up data.",
    ),
];

/// The name of a page, for the log.
pub fn name(page: Page) -> &'static str {
    let everyday = EVERYDAY.iter().flat_map(|(_, pages)| pages.iter());
    let known = everyday.map(|(target, label)| (*target, *label));
    let more = MORE.iter().chain(&EXPERT);
    known
        .chain(more.map(|(target, label, _)| (*target, *label)))
        .find(|(target, _)| *target == page)
        .map_or("Other", |(_, label)| label)
}

/// What an unusual page is for, shown at its top.
pub fn purpose(page: Page) -> Option<&'static str> {
    MORE.iter()
        .chain(&EXPERT)
        .find(|(extra, ..)| *extra == page)
        .map(|(.., purpose)| *purpose)
}

pub struct Menu {
    data: Option<PathBuf>,
    expert: bool,
    problem: String,
}

fn choice_file(data: &Path) -> PathBuf {
    data.join("menu.json")
}

impl Menu {
    pub fn new(data: Option<PathBuf>) -> Self {
        let expert = data
            .as_ref()
            .and_then(|folder| fs::read(choice_file(folder)).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|choice| choice["expert"].as_bool())
            .unwrap_or(false);
        Self {
            data,
            expert,
            problem: String::new(),
        }
    }

    fn set_expert(&mut self, expert: bool) {
        self.expert = expert;
        self.problem.clear();
        let saved = self.data.as_ref().map(|folder| {
            fs::write(
                choice_file(folder),
                serde_json::json!({ "expert": expert }).to_string(),
            )
        });
        if let Some(Err(error)) = saved {
            self.problem = format!("This choice could not be saved. {error}");
        }
    }

    /// An expert page opened another way, such as from the command line, is listed too.
    fn lists_expert(&self, page: Page) -> bool {
        self.expert || EXPERT.iter().any(|(extra, ..)| *extra == page)
    }

    pub fn show(&self, ui: &mut egui::Ui, page: &mut Page) {
        for (heading, pages) in EVERYDAY {
            ui.add_space(9.0);
            ui.weak(heading);
            for (target, label) in pages {
                ui.selectable_value(page, *target, *label);
            }
        }
        ui.add_space(9.0);
        group(ui, "More tools", &MORE, page);
        if self.lists_expert(*page) {
            group(ui, "Expert pages", &EXPERT, page);
        }
    }

    pub fn show_setting(&mut self, ui: &mut egui::Ui) {
        let mut expert = self.expert;
        if ui.checkbox(&mut expert, "Show expert pages").changed() {
            self.set_expert(expert);
        }
        ui.weak(
            "Adds pages for developers and for special record files. Most people never need them.",
        );
        if !self.problem.is_empty() {
            ui.label(&self.problem);
        }
    }
}

fn group(ui: &mut egui::Ui, heading: &str, pages: &[Extra], page: &mut Page) {
    let inside = pages.iter().any(|(extra, ..)| extra == page);
    egui::CollapsingHeader::new(heading)
        .open(inside.then_some(true))
        .show(ui, |ui| {
            for (target, label, _) in pages {
                ui.selectable_value(page, *target, *label);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expert_pages_are_hidden_until_switched_on_and_the_choice_is_kept() {
        let folder = tempfile::tempdir().unwrap();
        let data = Some(folder.path().to_owned());
        let mut menu = Menu::new(data.clone());
        assert!(!menu.lists_expert(Page::Search));
        menu.set_expert(true);
        assert!(Menu::new(data.clone()).lists_expert(Page::Search));
        fs::write(choice_file(folder.path()), b"damaged").unwrap();
        assert!(!Menu::new(data).lists_expert(Page::Search));
    }

    #[test]
    fn an_open_expert_page_is_always_listed() {
        assert!(Menu::new(None).lists_expert(Page::Benchmarks));
    }

    #[test]
    fn extra_pages_say_what_they_are_for() {
        assert!(purpose(Page::Diagnostics).is_some());
        assert!(purpose(Page::TestRunner).is_some());
        assert!(purpose(Page::Search).is_none());
    }
}
