//! The "Real name" page: public profiles and pages that may belong to a person.

use std::{
    collections::HashSet,
    sync::{LazyLock, mpsc::TryRecvError},
};

use eframe::egui;
use regex::Regex;
use reqwest::Url;

use crate::{
    lookup, sites,
    web::{self, Hit},
};

/// Where people use their real name.
const PROFILE_SITES: [&str; 6] = [
    "linkedin.com",
    "facebook.com",
    "instagram.com",
    "x.com",
    "tiktok.com",
    "github.com",
];

/// A house number and a street. Vidocq doesn't show where people live.
static HOME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b\d{1,6}[a-z]?\s+(?:[\p{L}\d.'-]+\s+){1,4}(?:street|st|avenue|ave|road|rd|drive|dr|lane|ln|court|ct|boulevard|blvd|place|pl|way|terrace|ter|circle|cir|close|crescent)\b\.?",
    )
    .expect("fixed pattern")
});

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Person {
    name: String,
    /// A city, job or school.
    detail: String,
}

impl Person {
    fn read(name: &str, detail: &str) -> Result<Self, String> {
        let tidy = |text: &str| {
            let text = text.replace('"', " ");
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let (name, detail) = (tidy(name), tidy(detail));
        Err(if name.is_empty() {
            "Type a name first."
        } else if name.contains('@') {
            "That looks like an email address or a username. Use the Email or Search page for it."
        } else if name.chars().any(|letter| letter.is_ascii_digit()) {
            "Names have no numbers in them. For a username, use the Search page."
        } else if words(&name).len() < 2 {
            "Type the first and the last name. For a username, use the Search page."
        } else if name.len() > 100 || detail.len() > 100 {
            "That's too long. Type one name, and one thing you know about the person."
        } else {
            return Ok(Self { name, detail });
        }
        .into())
    }

    fn queries(&self) -> Vec<String> {
        let plain = format!("\"{}\" {}", self.name, self.detail);
        let plain = plain.trim_end();
        let sites = PROFILE_SITES.map(|site| format!("site:{site}"));
        vec![
            plain.to_owned(),
            format!("{plain} ({})", sites.join(" OR ")),
        ]
    }

    /// The whole name, also with one more name or letter in the middle.
    fn named_in(&self, text: &str) -> bool {
        let (name, text) = (words(&self.name), words(text));
        let whole = text.windows(name.len()).any(|part| part == name);
        whole
            || (name.len() == 2
                && text
                    .windows(3)
                    .any(|part| part[0] == name[0] && part[2] == name[1]))
    }

    fn detail_in(&self, text: &str) -> bool {
        let text = words(text);
        let detail = words(&self.detail);
        !detail.is_empty() && detail.iter().all(|word| text.contains(word))
    }
}

struct Match {
    hit: Hit,
    /// The site and username, when the page is a profile.
    account: Option<(String, String)>,
    detail: bool,
}

#[derive(Default)]
struct Answer {
    person: Person,
    matches: Vec<Match>,
    /// Pages that don't show the whole name.
    others: Vec<Hit>,
    /// Pages of sites that list private people.
    hidden: usize,
    seen: HashSet<String>,
    /// Why there may be more than this.
    problem: Option<String>,
}

impl Answer {
    fn add(&mut self, found: web::Found) {
        self.hidden += found.hidden;
        for mut hit in found.hits {
            let account = Url::parse(&hit.url)
                .ok()
                .and_then(|url| sites::recognize(&url))
                .map(|(site, name)| (site.name.clone(), name));
            let key = match &account {
                Some((site, name)) => format!("{site} {}", name.to_lowercase()),
                None => hit.url.trim_end_matches('/').to_owned(),
            };
            if !self.seen.insert(key) {
                continue;
            }
            let text = format!("{} {}", hit.title, hit.text);
            for shown in [&mut hit.title, &mut hit.text] {
                *shown = HOME.replace_all(shown, "[address left out]").into_owned();
            }
            if self.person.named_in(&text) {
                self.matches.push(Match {
                    hit,
                    account,
                    detail: self.person.detail_in(&text),
                });
            } else {
                self.others.push(hit);
            }
        }
        // Those with the city or job first. Otherwise the order of the search stays.
        self.matches.sort_by_key(|found| !found.detail);
    }
}

#[derive(Default)]
pub struct NamePage {
    name: String,
    detail: String,
    problem: String,
    search: Option<web::Search>,
    needs_person: bool,
    answer: Option<Answer>,
}

impl NamePage {
    fn start(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        self.answer = None;
        self.needs_person = false;
        match Person::read(&self.name, &self.detail) {
            Ok(person) => {
                let repaint = ctx.clone();
                let queries = person.queries();
                self.search = Some(web::start_all(queries, move || repaint.request_repaint()));
                self.answer = Some(Answer {
                    person,
                    ..Answer::default()
                });
            }
            Err(problem) => self.problem = problem,
        }
    }

    /// Runs on every frame, so the search also goes on while another page is open.
    pub fn poll(&mut self) {
        while let (Some(search), Some(answer)) = (&self.search, &mut self.answer) {
            let done = match search.steps.try_recv() {
                Ok(web::Step::NeedsPerson) => {
                    self.needs_person = true;
                    continue;
                }
                Ok(web::Step::Part(found)) => {
                    self.needs_person = false;
                    answer.add(found);
                    continue;
                }
                Ok(web::Step::Done(found)) => found,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("The search stopped unexpectedly".into()),
            };
            self.search = None;
            match done {
                Ok(found) => answer.add(found),
                Err(problem) => answer.problem = Some(problem),
            }
        }
    }

    /// Returns a username the user wants to search for.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui))
            .inner
    }

    fn contents(&mut self, ui: &mut egui::Ui) -> Option<String> {
        ui.heading("Find someone by their real name");
        ui.label("Vidocq searches the web for public profiles and pages with this name.");
        let mut enter = false;
        let boxes = [
            (&mut self.name, "First and last name"),
            (&mut self.detail, "City, job or school (if you know it)"),
        ];
        for (text, hint) in boxes {
            let field = ui.add(
                egui::TextEdit::singleline(text)
                    .hint_text(hint)
                    .font(egui::TextStyle::Heading)
                    .desired_width(420.0),
            );
            enter |= field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        }
        let button = egui::Button::new(egui::RichText::new("Find them").size(17.0))
            .min_size(egui::vec2(130.0, 36.0));
        let ready = self.search.is_none();
        if (ui.add_enabled(ready, button).clicked() || enter) && ready {
            self.start(ui.ctx());
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        if self.search.is_some() {
            self.show_progress(ui);
        }
        let answer = self.answer.as_ref()?;
        show_answer(ui, answer, self.search.is_some())
    }

    fn show_progress(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            if self.needs_person {
                ui.colored_label(
                    super::caution_color(ui),
                    "Look at the browser window that opened. It wants to know that you are a person. Answer it there, or press Stop to keep only what was found so far.",
                );
            } else {
                ui.label("Searching. A browser window opens and closes by itself.");
            }
        });
        if ui.button("Stop").clicked() {
            self.search = None;
            if let Some(answer) = &mut self.answer {
                answer.problem = Some("You stopped it".into());
            }
        }
    }
}

fn show_answer(ui: &mut egui::Ui, answer: &Answer, searching: bool) -> Option<String> {
    let mut wanted = None;
    ui.separator();
    if !answer.matches.is_empty() {
        ui.heading(format!("Possible matches for {}", answer.person.name));
        ui.colored_label(
            super::caution_color(ui),
            "Many people share a name. Open each one and compare the photo, city and job before you believe it.",
        );
    } else if !searching && answer.problem.is_none() {
        ui.heading(format!("Nothing found for {}", answer.person.name));
        ui.label("Check the spelling, or try it without the city or job. Many people can't be found this way.");
    }
    let (profiles, pages): (Vec<_>, Vec<_>) = answer
        .matches
        .iter()
        .partition(|found| found.account.is_some());
    for (title, list) in [("Profiles", profiles), ("Other pages", pages)] {
        if list.is_empty() {
            continue;
        }
        ui.add_space(6.0);
        ui.strong(format!("{title} ({})", list.len()));
        for found in list {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                if found.detail {
                    ui.colored_label(
                        super::good_color(ui),
                        format!("Also says \"{}\"", answer.person.detail),
                    );
                }
                lookup::show_hit(ui, &found.hit);
                if let Some((site, name)) = &found.account
                    && ui
                        .button(format!("Search for the username \"{name}\""))
                        .on_hover_text(format!(
                            "This is the name on {site}. See which other sites have it too."
                        ))
                        .clicked()
                {
                    wanted = Some(name.clone());
                }
            });
        }
    }
    if !answer.others.is_empty() {
        let title = format!("Probably somebody else ({})", answer.others.len());
        ui.collapsing(title, |ui| {
            for hit in &answer.others {
                lookup::show_hit(ui, hit);
            }
        });
    }
    if let Some(problem) = &answer.problem {
        ui.colored_label(
            super::caution_color(ui),
            format!("The search didn't finish, so there may be more. {problem}."),
        );
    }
    if answer.hidden > 0 {
        ui.weak(format!(
            "Left out: {} from sites that list where private people live.",
            match answer.hidden {
                1 => "1 page".to_owned(),
                count => format!("{count} pages"),
            }
        ));
    }
    ui.weak("This list is not saved.");
    wanted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str, detail: &str) -> Person {
        Person::read(name, detail).unwrap()
    }

    #[test]
    fn a_first_and_last_name_is_needed() {
        for wrong in ["", " ", "sarah", "sarah@example.com", "sarah miller 92"] {
            assert!(Person::read(wrong, "").is_err(), "{wrong}");
        }
        let sarah = person("  Sarah   \"Miller\" ", " Denver ");
        assert_eq!(sarah.name, "Sarah Miller");
        let queries = sarah.queries();
        assert_eq!(queries[0], "\"Sarah Miller\" Denver");
        assert!(queries[1].contains("site:linkedin.com OR "));
        assert_eq!(person("Sarah Miller", "").queries()[0], "\"Sarah Miller\"");
    }

    #[test]
    fn only_the_whole_name_counts() {
        let sarah = person("Sarah Miller", "Denver");
        assert!(sarah.named_in("SARAH MILLER - Teacher"));
        assert!(sarah.named_in("Sarah J. Miller"));
        assert!(!sarah.named_in("Sarah Millerson"));
        assert!(!sarah.named_in("Sarah Smith and Tom Miller"));
        assert!(sarah.detail_in("Lives in Denver, Colorado"));
        assert!(!person("Sarah Miller", "").detail_in("Denver"));
    }

    #[test]
    fn answers_are_sorted_without_doubles_or_home_addresses() {
        let hit = |title: &str, url: &str, text: &str| Hit {
            title: title.into(),
            url: url.into(),
            text: text.into(),
            exact: false,
        };
        let mut answer = Answer {
            person: person("Sarah Miller", "Denver"),
            ..Answer::default()
        };
        answer.add(web::Found {
            hits: vec![
                hit(
                    "Sarah Miller",
                    "https://example.org/a",
                    "Lives at 12 Old Oak Street, Boulder",
                ),
                hit("Tom Miller", "https://example.org/b", ""),
            ],
            hidden: 1,
        });
        answer.add(web::Found {
            hits: vec![
                hit("Sarah Miller", "https://example.org/a/", ""),
                hit(
                    "Sarah Miller",
                    "https://github.com/sarahm",
                    "Coder in Denver",
                ),
                hit("Sarah Miller", "https://github.com/SarahM/", ""),
            ],
            hidden: 0,
        });
        assert_eq!(answer.matches.len(), 2);
        assert_eq!((answer.others.len(), answer.hidden), (1, 1));
        assert_eq!(
            answer.matches[0].account,
            Some(("GitHub".into(), "sarahm".into()))
        );
        assert!(answer.matches[0].detail);
        assert_eq!(
            answer.matches[1].hit.text,
            "Lives at [address left out], Boulder"
        );
    }

    #[test]
    #[ignore = "opens a browser and searches the real web for a public figure"]
    fn live_name_search_finds_a_public_figure() {
        let mut page = NamePage {
            name: "Tim Berners-Lee".into(),
            detail: "Oxford".into(),
            ..NamePage::default()
        };
        page.start(&egui::Context::default());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while page.search.is_some() && std::time::Instant::now() < end {
            page.poll();
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let answer = page.answer.unwrap();
        for found in &answer.matches {
            println!("{} {:?} {}", found.detail, found.account, found.hit.url);
        }
        println!("problem: {:?}", answer.problem);
        assert!(answer.matches.len() > 3);
    }
}
