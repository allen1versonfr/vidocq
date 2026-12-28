//! The "Real name" page: public profiles and pages that may belong to a person.

use std::{cmp::Reverse, collections::HashSet, sync::mpsc::TryRecvError};

use eframe::egui;
use reqwest::Url;

use crate::{
    handle_ideas,
    leads::Trust,
    lookup, pivots, results,
    search_box::{self, Glance},
    seeds::{SEEDS, Seed},
    sites, variants,
    web::{self, Hit},
    website_page,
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

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The domain of a school's website, or nothing when the text is not one.
fn read_school(text: &str) -> String {
    let domain = website_page::domain(text).unwrap_or_default();
    let domain = domain.strip_prefix("www.").unwrap_or(&domain);
    if domain.contains('.') && domain.len() <= 100 {
        domain.to_owned()
    } else {
        String::new()
    }
}

/// What people-finder sites write before the names of relatives and other names.
const RELATED: [&str; 8] = [
    "related to",
    "related names",
    "relatives",
    "associated people",
    "family members",
    "also known as",
    "aka",
    "a.k.a.",
];

/// Words that are not part of a name, although these sites write many of them in capitals.
const NOT_NAMES: [&str; 47] = [
    "related",
    "to",
    "people",
    "person",
    "possible",
    "relative",
    "relatives",
    "family",
    "members",
    "associated",
    "associates",
    "names",
    "name",
    "named",
    "also",
    "known",
    "as",
    "aka",
    "of",
    "is",
    "are",
    "the",
    "with",
    "view",
    "see",
    "show",
    "more",
    "full",
    "profile",
    "profiles",
    "age",
    "aged",
    "born",
    "lives",
    "lived",
    "address",
    "addresses",
    "phone",
    "number",
    "email",
    "contact",
    "public",
    "records",
    "background",
    "report",
    "search",
    "results",
];

/// Small words inside a name, such as "Maria de la Cruz".
const PARTICLES: [&str; 26] = [
    "al", "bin", "bint", "da", "das", "de", "del", "della", "den", "der", "di", "do", "dos", "du",
    "el", "ibn", "la", "las", "le", "los", "ten", "ter", "van", "von", "y", "zu",
];

/// Words that show that a list of names is over, such as "in New York".
const TEXT: [&str; 34] = [
    "a", "at", "been", "by", "for", "from", "had", "has", "have", "he", "her", "his", "in", "it",
    "near", "not", "on", "other", "others", "she", "that", "their", "they", "this", "was", "we",
    "went", "were", "when", "where", "who", "whose", "you", "your",
];

fn name_word(word: &str) -> bool {
    word.starts_with(char::is_alphabetic)
        && word
            .chars()
            .all(|letter| letter.is_alphabetic() || matches!(letter, '\'' | '’' | '-'))
}

/// Whether a name may be one of a person. Many shops look like that too.
pub fn like_a_person(name: &str) -> bool {
    name.split_whitespace().count() >= 2 && name.split_whitespace().all(name_word)
}

/// The names in a list such as "Maria Khan, 34, and Mary A. Smith. Lives in Boston". Names in
/// small letters count too. Only the end of a name in capitals is seen by its capitals.
pub fn listed(text: &str) -> Vec<String> {
    let small = |word: &str| !word.starts_with(char::is_uppercase);
    let particle = |word: &str| PARTICLES.contains(&word.to_lowercase().as_str());
    let mut names = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    // Whether the name of this entry is over, and only an age or the like can follow.
    let mut over = false;
    let mut close = |run: &mut Vec<&str>| {
        // A longer run is text and not a name. "Le" can be a whole surname.
        let main = run.iter().filter(|word| !particle(word)).count();
        if run.len() >= 2 && (1..=4).contains(&main) {
            names.push(run.join(" "));
        }
        run.clear();
    };
    for word in text.split_whitespace() {
        let bare = word.trim_matches(|letter: char| !letter.is_alphanumeric());
        let bare = bare.trim_end_matches("'s").trim_end_matches("’s");
        let lower = bare.to_lowercase();
        let joins = bare.is_empty()
            || ["and", "or", "include", "includes", "including"].contains(&lower.as_str());
        if joins || word.starts_with('(') {
            close(&mut run);
            over = false;
        }
        let whole = run.len() >= 2 && run.last().is_some_and(|word| !small(word));
        let ordinary =
            small(bare) && !particle(bare) && (over || whole || TEXT.contains(&lower.as_str()));
        if NOT_NAMES.contains(&lower.as_str()) {
            over = !run.is_empty();
        } else if bare.contains(|letter: char| letter.is_ascii_digit()) {
            over = true;
        } else if name_word(bare) && !joins && !ordinary && !word.ends_with(':') {
            if !over {
                run.push(bare);
            }
        } else if !joins {
            // Normal text again, such as "in New York".
            break;
        }
        if word.ends_with([',', ';', '|', ')']) {
            close(&mut run);
            over = false;
        } else if word.ends_with(['.', '…', '!', '?'])
            && bare.chars().count() != 1
            && !["jr", "sr"].contains(&lower.as_str())
        {
            break;
        }
    }
    close(&mut run);
    names
}

/// Other names that people-finder pages show next to words such as "Related to".
/// A place such as "New York" in such a list is shown too: many places are also names of people.
fn related(texts: &[&str], own_name: &str) -> Vec<String> {
    let own = Person::read(own_name, "", "", "").ok();
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for text in texts {
        // Only ASCII letters change, so places in it are places in the text.
        let lower = text.to_ascii_lowercase();
        let mut starts: Vec<usize> = RELATED
            .iter()
            .flat_map(|phrase| lower.match_indices(phrase))
            .filter(|(start, phrase)| {
                // Not the end of "Osaka" or "unrelated to".
                !lower[..*start].ends_with(char::is_alphanumeric)
                    && !lower[start + phrase.len()..].starts_with(char::is_alphanumeric)
            })
            .map(|(start, phrase)| start + phrase.len())
            .collect();
        starts.sort_unstable();
        names.extend(starts.into_iter().flat_map(|start| listed(&text[start..])));
    }
    names.retain(|name| {
        !own.as_ref().is_some_and(|own| own.named_in(name)) && seen.insert(name.to_lowercase())
    });
    names
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Person {
    name: String,
    city: String,
    job: String,
    /// The name of a school, when it was not given as a website.
    school_name: String,
    /// The domain of a school's website, or empty.
    school: String,
    /// The username the search started from, or empty.
    handle: String,
}

impl Person {
    fn read(name: &str, city: &str, job: &str, school: &str) -> Result<Self, String> {
        let tidy = |text: &str| {
            let text = text.replace('"', " ");
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let domain = read_school(school);
        let school_name = if domain.is_empty() {
            tidy(school)
        } else {
            String::new()
        };
        let (name, city, job) = (tidy(name), tidy(city), tidy(job));
        let longest = [&name, &city, &job, &school_name].map(|text| text.len());
        Err(if name.is_empty() {
            "Type a name first."
        } else if name.contains('@') {
            "That looks like an email address or a username. Use the Email or Search page for it."
        } else if name.chars().any(|letter| letter.is_ascii_digit()) {
            "Names have no numbers in them. For a username, use the Search page."
        } else if words(&name).len() < 2 {
            "Type the first and the last name. For a username, use the Search page."
        } else if longest.into_iter().any(|length| length > 100) {
            "That's too long. Keep each box short."
        } else {
            return Ok(Self {
                name,
                city,
                job,
                school_name,
                school: domain,
                handle: String::new(),
            });
        }
        .into())
    }

    /// The city, job and school name that were filled in.
    fn details(&self) -> impl Iterator<Item = &str> {
        [&self.city, &self.job, &self.school_name]
            .into_iter()
            .map(String::as_str)
            .filter(|detail| !detail.is_empty())
    }

    fn queries(&self) -> Vec<String> {
        let quoted = format!("\"{}\"", self.name);
        let mut plain: Vec<_> = self
            .details()
            .map(|detail| format!("{quoted} {detail}"))
            .collect();
        if plain.is_empty() {
            plain.push(quoted);
        }
        let sites = PROFILE_SITES
            .map(|site| format!("site:{site}"))
            .join(" OR ");
        let mut queries: Vec<_> = plain
            .into_iter()
            .flat_map(|plain| [plain.clone(), format!("{plain} ({sites})")])
            .collect();
        if !self.school.is_empty() {
            let (name, school) = (&self.name, &self.school);
            let more = [
                format!("\"{name}\" site:{school}"),
                format!(
                    "\"{name}\" site:{school} (\"dean's list\" OR \"honor roll\" OR transcript OR GPA)"
                ),
                format!("\"{name}\" (\"dean's list\" OR \"honour roll\" OR \"honor roll\")"),
            ];
            // The user wants every school question to stay under 200 characters.
            queries.extend(more.into_iter().filter(|query| query.chars().count() < 200));
        }
        queries
    }

    fn on_school_site(&self, url: &str) -> bool {
        !self.school.is_empty() && web::is_on_site(url, &self.school)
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

    /// The city, job and school name that the text has, each on its own.
    fn details_in(&self, text: &str) -> Vec<String> {
        let text = words(text);
        self.details()
            .filter(|detail| {
                let detail = words(detail);
                !detail.is_empty() && detail.iter().all(|word| text.contains(word))
            })
            .map(str::to_owned)
            .collect()
    }

    /// Whether the text has the handle, or a part of it that says more than the name does.
    fn handle_in(&self, text: &str) -> bool {
        let (name, text) = (words(&self.name), words(text));
        // Short parts and numbers, such as "x" or "92", are on too many pages.
        let telling = |part: &String| {
            part.len() >= 3 && part.chars().any(char::is_alphabetic) && !name.contains(part)
        };
        let whole = words(&self.handle);
        (whole.iter().any(telling) && text.windows(whole.len()).any(|part| part == whole))
            || variants::tokens(&self.handle)
                .iter()
                .map(|token| token.to_lowercase())
                .any(|token| telling(&token) && text.contains(&token))
    }
}

struct Match {
    hit: Hit,
    /// The site and username, when the page is a profile.
    account: Option<(String, String)>,
    /// A site that lists people with their address, age and family.
    finder: bool,
    /// The city, job and school name that the page has.
    details: Vec<String>,
    handle: bool,
}

#[derive(Default)]
struct Answer {
    person: Person,
    matches: Vec<Match>,
    /// Pages that don't show the whole name.
    others: Vec<Hit>,
    seen: HashSet<String>,
    /// Why there may be more than this.
    problem: Option<String>,
}

impl Answer {
    fn add(&mut self, hits: Vec<Hit>) {
        for hit in hits {
            let account = Url::parse(&hit.url)
                .ok()
                .and_then(|url| sites::recognize(&url))
                .map(|(site, name)| (site.name.clone(), name));
            let key = match &account {
                Some((site, name)) => format!("{site} {}", name.to_lowercase()),
                None => web::page_key(&hit.url),
            };
            if !self.seen.insert(key) {
                continue;
            }
            let text = format!("{} {}", hit.title, hit.text);
            if self.person.named_in(&text) {
                self.matches.push(Match {
                    finder: web::is_people_finder(&hit.url),
                    hit,
                    account,
                    details: self.person.details_in(&text),
                    handle: self.person.handle_in(&text),
                });
            } else {
                self.others.push(hit);
            }
        }
        // Those with more of the city, job and school first, then those with the handle.
        // Otherwise the order of the search stays.
        self.matches
            .sort_by_key(|found| (Reverse(found.details.len()), !found.handle));
    }
}

/// What the user wants to do with a username or an email address on this page.
pub enum Next {
    /// Put the username into the search box.
    Suggest(String),
    /// Search for the username right away.
    Search(String),
    /// Check the address on the Email page.
    Email(String),
}

#[derive(Default)]
pub struct NamePage {
    name: String,
    city: String,
    job: String,
    school: String,
    /// The well-known person who was clicked, for their username.
    seed: Option<&'static Seed>,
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
        match self.person() {
            Ok(person) => {
                let repaint = ctx.clone();
                let queries = person.queries();
                self.search = Some(web::start(web::questions(&queries), move || {
                    repaint.request_repaint()
                }));
                self.answer = Some(Answer {
                    person,
                    ..Answer::default()
                });
            }
            Err(problem) => self.problem = problem,
        }
    }

    /// The person in the boxes.
    fn person(&self) -> Result<Person, String> {
        let mut person = Person::read(&self.name, &self.city, &self.job, &self.school)?;
        // The username is only theirs while the name is.
        if let Some(seed) = self.seed.filter(|seed| seed.name == person.name) {
            person.handle = seed.handle.into();
        }
        Ok(person)
    }

    /// Looks up a name that was typed into the search box, such as "Jane Doe, Boston".
    pub fn open(&mut self, ctx: &egui::Context, text: &str) {
        let (name, detail) = search_box::split_person(text);
        (self.name, self.city) = (name.to_owned(), detail.to_owned());
        // They were typed for somebody else.
        self.job.clear();
        self.school.clear();
        self.seed = None;
        self.start(ctx);
    }

    /// Starts over with a well-known person. Nothing is searched yet.
    fn fill(&mut self, seed: &'static Seed) {
        self.name = seed.name.into();
        self.seed = Some(seed);
        // They were typed for somebody else.
        self.city.clear();
        self.job.clear();
        self.school.clear();
        self.problem.clear();
    }

    pub fn glance(&self) -> Glance {
        let matches = self
            .answer
            .as_ref()
            .map_or(0, |answer| answer.matches.len());
        let busy = self.search.is_some();
        let text = match search_box::count(matches, "possible match", "possible matches") {
            _ if !self.problem.is_empty() => self.problem.clone(),
            Some(text) => format!("{text} on the web."),
            None if busy => String::new(),
            None => "No page was found with this name.".into(),
        };
        Glance {
            title: format!("Real name: {}", self.name),
            text,
            busy,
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
                Ok(web::Step::Part(engine, found)) => {
                    self.needs_person = false;
                    match found {
                        Ok(found) => answer.add(found),
                        Err(reason) => {
                            answer.problem = Some(format!("{}: {reason}", engine.name()));
                        }
                    }
                    continue;
                }
                Ok(web::Step::Done(done)) => done,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("The search stopped unexpectedly".into()),
            };
            self.search = None;
            if let Err(problem) = done {
                answer.problem = Some(problem);
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Next> {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui))
            .inner
    }

    fn contents(&mut self, ui: &mut egui::Ui) -> Option<Next> {
        ui.heading("Find someone by their real name");
        ui.label(
            "Vidocq searches the web for public profiles and pages with this name. A city, job or school helps to tell people with the same name apart. All three are optional.",
        );
        let mut enter = false;
        let boxes = [
            ("", &mut self.name, "First and last name"),
            ("City (optional)", &mut self.city, "e.g. Chicago"),
            ("Job (optional)", &mut self.job, "e.g. nurse"),
            (
                "School (optional)",
                &mut self.school,
                "Name or website, e.g. uic.edu",
            ),
        ];
        for (label, text, hint) in boxes {
            if !label.is_empty() {
                ui.label(label);
            }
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
        let mut chosen = None;
        let known = show_seeds(ui, &mut chosen).map(Next::Search);
        if let Some(seed) = chosen {
            self.fill(seed);
            // The boxes above were drawn with the old text.
            ui.ctx().request_repaint();
        }
        let idea = show_ideas(ui, &self.name).map(Next::Search);
        let email = show_emails(ui, &self.name, &read_school(&self.school)).map(Next::Email);
        let venmo = show_venmo(ui, &self.name).map(Next::Search);
        if let Ok(person) = Person::read(&self.name, "", "", "") {
            pivots::show(ui, pivots::name(&person.name));
        }
        let mut relative = None;
        let found = self
            .answer
            .as_ref()
            .and_then(|answer| show_answer(ui, answer, self.search.is_some(), &mut relative))
            .map(Next::Suggest);
        if let Some(name) = relative {
            self.name = name;
            self.start(ui.ctx());
        }
        known.or(idea).or(email).or(venmo).or(found)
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

/// Well-known people to start with. Returns the username that was clicked. `chosen` gets the
/// person whose name was clicked.
fn show_seeds(ui: &mut egui::Ui, chosen: &mut Option<&'static Seed>) -> Option<String> {
    let mut wanted = None;
    ui.add_space(6.0);
    egui::CollapsingHeader::new(format!("Well-known people ({})", SEEDS.len()))
        .id_salt("well_known_people")
        .show(ui, |ui| {
            ui.label("A place to start. Click a name to fill it in above, or a username to search for it.");
            for seed in &SEEDS {
                ui.horizontal_wrapped(|ui| {
                    if ui.link(seed.name).clicked() {
                        *chosen = Some(seed);
                    }
                    if ui.link(seed.handle).clicked() {
                        wanted = Some(seed.handle.to_owned());
                    }
                    ui.weak(seed.platform);
                });
            }
            ui.weak("Leads, not proof. Usernames change, and other sites can have somebody else under the same one.");
        });
    wanted
}

/// Usernames that the person may have. Returns the one that was clicked.
fn show_ideas(ui: &mut egui::Ui, name: &str) -> Option<String> {
    // Not for an email address or half a name.
    let person = Person::read(name, "", "", "").ok()?;
    let ideas = handle_ideas::ideas(&person.name);
    if ideas.is_empty() {
        return None;
    }
    let mut wanted = None;
    ui.add_space(6.0);
    egui::CollapsingHeader::new(format!("Handle ideas ({})", ideas.len()))
        .id_salt("handle_ideas")
        .default_open(true)
        .show(ui, |ui| {
            results::show_word(ui, Trust::Inferred);
            ui.label("Guesses from the name. None of them is proof. Click one to search for it.");
            for idea in ideas {
                ui.horizontal_wrapped(|ui| {
                    if ui.link(&idea.handle).clicked() {
                        wanted = Some(idea.handle);
                    }
                    ui.weak(idea.reason);
                });
            }
        });
    wanted
}

/// Addresses that the person may have at the school. Returns the one that was clicked.
fn show_emails(ui: &mut egui::Ui, name: &str, school: &str) -> Option<String> {
    // Not for an email address or half a name.
    let person = Person::read(name, "", "", "").ok()?;
    let emails = handle_ideas::email_ideas(&person.name, school);
    if emails.is_empty() {
        return None;
    }
    let mut wanted = None;
    ui.add_space(6.0);
    egui::CollapsingHeader::new(format!("Email guesses ({})", emails.len()))
        .id_salt("email_guesses")
        .default_open(true)
        .show(ui, |ui| {
            results::show_word(ui, Trust::Inferred);
            ui.label(format!(
                "Guesses at {school}. None of them is proof. Click one to check it on the Email page."
            ));
            for email in emails {
                if ui.link(&email).clicked() {
                    wanted = Some(email);
                }
            }
        });
    wanted
}

/// Venmo usernames that the person may have. Returns the one that was clicked.
fn show_venmo(ui: &mut egui::Ui, name: &str) -> Option<String> {
    // Not for an email address or half a name.
    let person = Person::read(name, "", "", "").ok()?;
    let ideas = handle_ideas::venmo_ideas(&person.name);
    if ideas.is_empty() {
        return None;
    }
    let mut wanted = None;
    ui.add_space(6.0);
    egui::CollapsingHeader::new(format!("Venmo guesses ({})", ideas.len()))
        .id_salt("venmo_guesses")
        .default_open(true)
        .show(ui, |ui| {
            results::show_word(ui, Trust::Inferred);
            ui.label("Venmo usernames are often the first and last name with a dash, sometimes with a number. Click one to search for it.");
            for idea in ideas {
                if ui.link(&idea).clicked() {
                    wanted = Some(idea);
                }
            }
            ui.weak("Guesses. A Venmo profile found under one of these is a lead, not proof.");
        });
    wanted
}

/// Names that people finders list next to the person. Returns the one that was clicked.
fn show_related(ui: &mut egui::Ui, answer: &Answer, searching: bool) -> Option<String> {
    let texts: Vec<&str> = answer
        .matches
        .iter()
        .filter(|found| found.finder)
        .flat_map(|found| [found.hit.title.as_str(), found.hit.text.as_str()])
        .collect();
    let names = related(&texts, &answer.person.name);
    if names.is_empty() {
        return None;
    }
    let mut wanted = None;
    ui.add_space(6.0);
    ui.strong(format!("Family or related names ({})", names.len()));
    results::show_word(ui, Trust::Inferred);
    ui.weak("Names that people-finder sites list next to this person. They can be wrong or out of date. Click one to search it.");
    for name in names {
        // Like the button, so a click doesn't cut off a search that is still running.
        if ui.add_enabled(!searching, egui::Link::new(&name)).clicked() {
            wanted = Some(name);
        }
    }
    wanted
}

/// Returns a username to look at. `relative` gets a real name to search for.
fn show_answer(
    ui: &mut egui::Ui,
    answer: &Answer,
    searching: bool,
    relative: &mut Option<String>,
) -> Option<String> {
    let mut wanted = None;
    ui.separator();
    if !answer.matches.is_empty() {
        ui.heading(format!("Possible matches for {}", answer.person.name));
        ui.colored_label(
            super::caution_color(ui),
            "Many people share a name. Open each one and compare the photo, city, job and school before you believe it.",
        );
    } else if !searching && answer.problem.is_none() {
        ui.heading(format!("Nothing found for {}", answer.person.name));
        ui.label("Check the spelling, or try it without the city, job or school. Many people can't be found this way.");
    }
    let (finders, rest): (Vec<_>, Vec<_>) = answer.matches.iter().partition(|found| found.finder);
    let (profiles, pages): (Vec<_>, Vec<_>) =
        rest.into_iter().partition(|found| found.account.is_some());
    for (title, list) in [
        ("Profiles", profiles),
        ("Other pages", pages),
        ("People finders", finders),
    ] {
        if list.is_empty() {
            continue;
        }
        ui.add_space(6.0);
        ui.strong(format!("{title} ({})", list.len()));
        if list[0].finder {
            ui.weak("These sites are often out of date and mix up people with the same name.");
        }
        for found in list {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                for detail in &found.details {
                    ui.colored_label(super::good_color(ui), format!("Also says \"{detail}\""));
                }
                if found.handle {
                    ui.colored_label(
                        super::good_color(ui),
                        format!("Also matches the username \"{}\"", answer.person.handle),
                    );
                }
                if answer.person.on_school_site(&found.hit.url) {
                    ui.weak("School website");
                }
                lookup::show_hit(ui, &found.hit);
                if let Some((_, name)) = &found.account {
                    let parts = handle_ideas::name_parts(&answer.person.name, name);
                    if !parts.is_empty() {
                        ui.weak(format!(
                            "The username has \"{}\" from the name in it.",
                            parts.join("\" and \"")
                        ));
                    }
                }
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
    *relative = show_related(ui, answer, searching);
    if !answer.others.is_empty() {
        let title = format!("Probably somebody else ({})", answer.others.len());
        ui.collapsing(title, |ui| {
            for hit in &answer.others {
                if answer.person.on_school_site(&hit.url) {
                    ui.weak("School website");
                }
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
    ui.weak("This list is not saved.");
    wanted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str, detail: &str) -> Person {
        Person::read(name, detail, "", "").unwrap()
    }

    #[test]
    fn a_first_and_last_name_is_needed() {
        for wrong in ["", " ", "sarah", "sarah@example.com", "sarah miller 92"] {
            assert!(Person::read(wrong, "", "", "").is_err(), "{wrong}");
        }
        let sarah = person("  Sarah   \"Miller\" ", " Denver ");
        assert_eq!(sarah.name, "Sarah Miller");
        let queries = sarah.queries();
        assert_eq!(queries[0], "\"Sarah Miller\" Denver");
        assert!(queries[1].contains("site:linkedin.com OR "));
        assert_eq!(person("Sarah Miller", "").queries()[0], "\"Sarah Miller\"");
    }

    #[test]
    fn a_school_is_read_as_a_plain_domain() {
        for (text, domain) in [
            ("https://www.uic.edu/students", "uic.edu"),
            ("  HTTP://UIC.edu ", "uic.edu"),
            ("cs.uic.edu/people?x=1", "cs.uic.edu"),
            ("", ""),
            ("uic", ""),
            ("www.edu", ""),
            ("University of Illinois", ""),
            ("uic.edu OR site:x.com", ""),
            ("\"uic\".edu", ""),
        ] {
            assert_eq!(read_school(text), domain, "{text}");
        }
        let longest = format!("{}edu.", "a.".repeat(48));
        assert_eq!(read_school(&longest).len(), 99);
        assert_eq!(read_school(&format!("aaa.{longest}")), "");
    }

    #[test]
    fn a_school_adds_questions_after_the_usual_ones() {
        let mut sarah = person("Sarah Miller", "Denver");
        let usual = sarah.queries();
        assert_eq!(usual.len(), 2);
        sarah.school = "uic.edu".into();
        let queries = sarah.queries();
        assert_eq!(queries[..2], usual);
        assert_eq!(
            queries[2..],
            [
                "\"Sarah Miller\" site:uic.edu",
                "\"Sarah Miller\" site:uic.edu (\"dean's list\" OR \"honor roll\" OR transcript OR GPA)",
                "\"Sarah Miller\" (\"dean's list\" OR \"honour roll\" OR \"honor roll\")",
            ]
        );
        let mut long = person(&format!("Sarah {}", "m".repeat(94)), "");
        long.school = format!("{}edu", "a.".repeat(48));
        let queries = long.queries();
        assert!(queries.len() > 2 && queries.len() <= 5);
        assert!(queries[2..].iter().all(|query| query.chars().count() < 200));
    }

    #[test]
    fn pages_of_the_school_are_recognized() {
        let mut sarah = person("Sarah Miller", "");
        assert!(!sarah.on_school_site("https://uic.edu/a"));
        sarah.school = "uic.edu".into();
        assert!(sarah.on_school_site("https://uic.edu/a"));
        assert!(sarah.on_school_site("https://today.uic.edu/deans-list"));
        assert!(!sarah.on_school_site("https://notuic.edu/a"));
        assert!(!sarah.on_school_site("https://example.org/?from=uic.edu"));
    }

    #[test]
    fn only_the_whole_name_counts() {
        let sarah = person("Sarah Miller", "Denver");
        assert!(sarah.named_in("SARAH MILLER - Teacher"));
        assert!(sarah.named_in("Sarah J. Miller"));
        assert!(!sarah.named_in("Sarah Millerson"));
        assert!(!sarah.named_in("Sarah Smith and Tom Miller"));
        assert_eq!(sarah.details_in("Lives in Denver, Colorado"), ["Denver"]);
        assert!(person("Sarah Miller", "").details_in("Denver").is_empty());
    }

    #[test]
    fn city_job_and_school_are_searched_and_found_on_their_own() {
        let sarah = Person::read("Sarah Miller", "Denver", "nurse", "Regis College").unwrap();
        let queries = sarah.queries();
        assert_eq!(queries.len(), 6);
        assert_eq!(
            [&queries[0], &queries[2], &queries[4]],
            [
                "\"Sarah Miller\" Denver",
                "\"Sarah Miller\" nurse",
                "\"Sarah Miller\" Regis College",
            ]
        );
        assert_eq!(sarah.details_in("A nurse in Boston"), ["nurse"]);
        assert_eq!(sarah.details_in("Denver"), ["Denver"]);
        assert!(sarah.details_in("Boston College").is_empty());
        let website = Person::read("Sarah Miller", "", "", "uic.edu").unwrap();
        assert_eq!(website.school, "uic.edu");
        assert!(website.details().next().is_none());
        assert_eq!(website.queries().len(), 5);
    }

    fn found(person: Person, texts: &[&str]) -> Vec<(String, bool)> {
        let mut answer = Answer {
            person,
            ..Answer::default()
        };
        let hits = texts.iter().enumerate().map(|(n, text)| Hit {
            title: "Sarah Miller".into(),
            url: format!("https://example.org/{n}"),
            text: (*text).into(),
            exact: false,
        });
        answer.add(hits.collect());
        let matches = answer.matches.into_iter();
        matches
            .map(|found| (found.hit.text, found.handle))
            .collect()
    }

    #[test]
    fn pages_with_the_handle_come_first_among_equals() {
        let texts = [
            "Teacher",
            "Goes by pixelfox",
            "Denver",
            "Denver, PixelFox_92",
        ];
        let mut sarah = person("Sarah Miller", "Denver");
        let plain = found(sarah.clone(), &texts);
        assert!(plain.iter().all(|(_, handle)| !handle));
        assert_eq!(
            plain.iter().map(|(text, _)| text).collect::<Vec<_>>(),
            [texts[2], texts[3], texts[0], texts[1]]
        );
        sarah.handle = "pixelfox_92".into();
        assert_eq!(
            found(sarah, &texts),
            [texts[3], texts[2], texts[1], texts[0]]
                .map(|text| (text.to_owned(), text.to_lowercase().contains("pixelfox")))
        );
    }

    #[test]
    fn parts_of_a_handle_that_say_nothing_are_not_counted() {
        let mut sarah = person("Sarah Miller", "");
        for handle in ["sarah_miller", "sarah-x-92", ""] {
            sarah.handle = handle.into();
            assert!(!sarah.handle_in("Sarah Miller, x, 92"), "{handle}");
        }
        sarah.handle = "sarahCodes".into();
        assert!(sarah.handle_in("She codes"));
        assert!(sarah.handle_in("@sarahcodes"));
        assert!(!sarah.handle_in("Sarah Miller"));
    }

    #[test]
    fn the_handle_of_a_well_known_person_stays_with_their_name() {
        let mut page = NamePage::default();
        page.fill(&SEEDS[0]);
        assert_eq!(page.person().unwrap().handle, SEEDS[0].handle);
        page.name = "Sarah Miller".into();
        assert!(page.person().unwrap().handle.is_empty());
    }

    #[test]
    fn related_names_are_read_from_people_finder_texts() {
        for (text, expected) in [
            (
                "Zoya Khan, 34. Related to: Maria Khan, Ahmed Khan",
                &["Maria Khan", "Ahmed Khan"][..],
            ),
            (
                "POSSIBLE RELATIVES: Mary Ann Smith, 61, Sinéad O'Brien-Lee and Ahmed Khan. Lives in New York",
                &["Mary Ann Smith", "Sinéad O'Brien-Lee", "Ahmed Khan"],
            ),
            (
                "Zoya Khan AKA Zoya Miller - Address & Phone Number",
                &["Zoya Miller"],
            ),
            (
                "Also known as Zoya R. Khan, Zoya Miller. Family Members: Tom A. Miller Jr. • Sam Lee",
                &["Zoya Miller", "Tom A Miller Jr", "Sam Lee"],
            ),
            (
                "Family members of Zoya Khan include Maria Khan (Age 60), Ahmed Khan Age 30 … View Profile",
                &["Maria Khan", "Ahmed Khan"],
            ),
            (
                "Related names Maria Khan View Full Profile. Associated people: Sam Lee | Ann Lee",
                &["Maria Khan", "Sam Lee", "Ann Lee"],
            ),
            ("Related to Maria Khan’s family", &["Maria Khan"]),
            (
                "Related to Maria Khan lives in New York, New Jersey",
                &["Maria Khan"],
            ),
            // Small letters are names too. One word and five words are none.
            (
                "Related to: Maria, Ana Maria Ruiz Soto, One Two Three Four Five, Sam Lee, maria khan",
                &["Ana Maria Ruiz Soto", "Sam Lee", "maria khan"],
            ),
            (
                "Related to: Maria de la Cruz, Ludwig van Beethoven, juan de la rosa and De La Cruz Ana",
                &[
                    "Maria de la Cruz",
                    "Ludwig van Beethoven",
                    "juan de la rosa",
                    "De La Cruz Ana",
                ],
            ),
            (
                "relatives: maria khan, 61, sam lee lives in new york, new jersey",
                &["maria khan", "sam lee"],
            ),
            (
                "aka maria khan who went to school, ann lee",
                &["maria khan"],
            ),
            (
                "Related to Maria Khan moved to Boston, Ann Lee",
                &["Maria Khan"],
            ),
            (
                "Related to Maria de la Cruz moved to Boston",
                &["Maria de la Cruz"],
            ),
            // Places can't be told from names.
            ("Related to: Sam Lee, New York", &["Sam Lee", "New York"]),
            ("Related to People Search. View Profile", &[]),
            ("Unrelated to Maria Khan. Born in Osaka Maria Khan", &[]),
            ("Maria Khan and Zoya Khan went to school", &[]),
            ("İİİ related to: Maria Khan", &["Maria Khan"]),
            ("Related to", &[]),
            ("", &[]),
        ] {
            assert_eq!(related(&[text], "Zoya Khan"), expected, "{text}");
        }
        assert_eq!(related(&["AKA Sam Lee"], ""), ["Sam Lee"]);
    }

    #[test]
    fn related_names_are_listed_once_and_all_of_them() {
        let texts = ["Related to: Sam Lee, MARIA KHAN", "AKA Maria Khan, Ann Lee"];
        assert_eq!(
            related(&texts, "Zoya Khan"),
            ["Sam Lee", "MARIA KHAN", "Ann Lee"]
        );
        let many: Vec<_> = (1..=40)
            .map(|n| format!("Sam L{}", "e".repeat(n)))
            .collect();
        let text = format!("Relatives: {}", many.join(", "));
        assert_eq!(related(&[&text], "Zoya Khan"), many);
    }

    #[test]
    fn owners_that_look_like_a_person_can_be_searched() {
        for name in ["Maria Khan", "Sinéad O'Brien-Lee", "Ludwig van Beethoven"] {
            assert!(like_a_person(name), "{name}");
        }
        for name in [
            "",
            "Maria",
            "Rolls-Royce",
            "Studio 54",
            "Khan & Sons",
            "Khan, Inc.",
        ] {
            assert!(!like_a_person(name), "{name}");
        }
    }

    #[test]
    fn answers_are_sorted_without_doubles_and_nothing_is_left_out() {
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
        answer.add(vec![
            hit(
                "Sarah Miller",
                "https://example.org/a",
                "Lives at 12 Old Oak Street, Boulder",
            ),
            hit("Tom Miller", "https://example.org/b", ""),
            hit("Sarah Miller, 34", "https://www.whitepages.com/x", ""),
        ]);
        answer.add(vec![
            hit("Sarah Miller", "https://example.org/a/", ""),
            hit(
                "Sarah Miller",
                "https://github.com/sarahm",
                "Coder in Denver",
            ),
            hit("Sarah Miller", "https://github.com/SarahM/", ""),
        ]);
        assert_eq!((answer.matches.len(), answer.others.len()), (3, 1));
        assert_eq!(
            answer.matches[0].account,
            Some(("GitHub".into(), "sarahm".into()))
        );
        assert_eq!(answer.matches[0].details, ["Denver"]);
        assert_eq!(
            answer.matches[1].hit.text,
            "Lives at 12 Old Oak Street, Boulder"
        );
        assert!(answer.matches[2].finder && !answer.matches[1].finder);
    }

    /// Clicks on a text of the page like a user does.
    fn click(ctx: &egui::Context, page: &mut NamePage, wanted: &str) -> Option<Next> {
        let mut next = None;
        let mut frame = |events| {
            let input = egui::RawInput {
                // High enough to show everything without scrolling.
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 4000.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| next = page.show(ui).or(next.take()));
            })
        };
        // A section needs some frames to finish opening.
        for _ in 0..20 {
            frame(vec![]);
        }
        let place = frame(vec![])
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == wanted => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{wanted} is not shown"));
        frame(vec![egui::Event::PointerMoved(place)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos: place,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            }]);
        }
        next
    }

    #[test]
    fn a_well_known_person_fills_the_name_and_the_username_starts_a_search() {
        let ctx = egui::Context::default();
        let mut page = NamePage {
            name: "Sarah Miller".into(),
            city: "Denver".into(),
            job: "nurse".into(),
            school: "uic.edu".into(),
            ..NamePage::default()
        };
        let title = format!("Well-known people ({})", SEEDS.len());
        assert!(click(&ctx, &mut page, &title).is_none());
        assert!(click(&ctx, &mut page, "Hasan Piker").is_none());
        assert_eq!(
            (&*page.name, &*page.city, &*page.job),
            ("Hasan Piker", "", "")
        );
        assert!(page.school.is_empty() && page.search.is_none());
        let next = click(&ctx, &mut page, "hasanabi");
        assert!(matches!(next, Some(Next::Search(handle)) if handle == "hasanabi"));
    }

    #[test]
    fn every_well_known_name_can_be_searched() {
        for seed in &SEEDS {
            assert_eq!(person(seed.name, "").name, seed.name);
        }
    }

    #[test]
    #[ignore = "opens a browser and searches the real web for a public figure"]
    fn live_name_search_finds_a_public_figure() {
        let mut page = NamePage {
            name: "Tim Berners-Lee".into(),
            city: "Oxford".into(),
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
            println!("{:?} {:?} {}", found.details, found.account, found.hit.url);
        }
        println!("problem: {:?}", answer.problem);
        assert!(answer.matches.len() > 3);
    }
}
