//! The "Email" page: is an address a throwaway one, and which web pages show it?

use std::{
    collections::HashSet,
    io::Read,
    sync::{LazyLock, mpsc::TryRecvError},
};

use eframe::egui;

use crate::{
    lookup,
    search_box::{self, Glance},
    web::{self, Findings},
};

static THROWAWAY: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let mut list = String::new();
    flate2::read::GzDecoder::new(&include_bytes!("../data/throwaway_email.txt.gz")[..])
        .read_to_string(&mut list)
        .expect("bundled list of throwaway email providers");
    list.lines().map(str::to_owned).collect()
});

#[derive(Debug, PartialEq)]
struct Email {
    /// The part before the @, without a "+shop" style ending.
    name: String,
    domain: String,
    throwaway: bool,
}

fn read(input: &str) -> Result<Email, String> {
    let input = input.trim();
    let input = input.strip_prefix("mailto:").unwrap_or(input);
    let Some((name, domain)) = input.rsplit_once('@') else {
        return Err("An email address needs an @ in it, like alex@example.com.".into());
    };
    let domain = domain.to_ascii_lowercase();
    let good_name = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&byte));
    let good_domain = domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if !good_name || !good_domain {
        return Err(
            "This doesn't look like an email address. Check it for typing mistakes.".into(),
        );
    }
    // Providers also hand out addresses below their own name, such as you@x.provider.com.
    let throwaway = domain
        .match_indices('.')
        .map(|(dot, _)| &domain[dot + 1..])
        .chain([domain.as_str()])
        .any(|part| THROWAWAY.contains(part));
    let name = name.split('+').next().unwrap_or_default().to_owned();
    Ok(Email {
        name,
        domain,
        throwaway,
    })
}

/// The name, the provider, and whether that gives out throwaway addresses.
pub fn parts(address: &str) -> Option<(String, String, bool)> {
    let email = read(address).ok()?;
    Some((email.name, email.domain, email.throwaway))
}

/// Whether the whole address is in the text, and not only the end of a longer one.
fn shown_in(text: &str, address: &str) -> bool {
    let (text, address) = (text.to_lowercase(), address.to_lowercase());
    let inside = |letter: char| letter.is_alphanumeric() || "._-+".contains(letter);
    text.match_indices(&address).any(|(at, _)| {
        let after = &text[at + address.len()..];
        !text[..at].chars().next_back().is_some_and(inside)
            && !after
                .chars()
                .next()
                .is_some_and(|next| next.is_alphanumeric() || next == '-')
    })
}

#[derive(Default)]
pub struct EmailPage {
    input: String,
    /// The address as typed, and what it says.
    answer: Option<(String, Result<Email, String>)>,
    search: Option<web::Search>,
    needs_person: bool,
    found: Findings,
}

impl EmailPage {
    /// Checks an address that was found elsewhere.
    pub fn open(&mut self, ctx: &egui::Context, address: String) {
        self.input = address;
        self.check(ctx);
    }

    fn check(&mut self, ctx: &egui::Context) {
        let typed = self.input.trim().trim_start_matches("mailto:").to_owned();
        let answer = read(&typed);
        self.search = None;
        self.needs_person = false;
        self.found = Findings::default();
        if answer.is_ok() {
            let repaint = ctx.clone();
            let query = format!("\"{}\"", typed.replace('"', " "));
            self.search = Some(web::start(web::questions(&[query]), move || {
                repaint.request_repaint();
            }));
        }
        self.answer = Some((typed, answer));
    }

    /// Runs on every frame, so the search also goes on while another page is open.
    pub fn poll(&mut self) {
        while let Some(search) = &self.search {
            let done = match search.steps.try_recv() {
                Ok(web::Step::NeedsPerson) => {
                    self.needs_person = true;
                    continue;
                }
                Ok(web::Step::Part(engine, mut answer)) => {
                    self.needs_person = false;
                    let address = self.answer.as_ref().map_or("", |(typed, _)| typed);
                    for hit in answer.iter_mut().flatten() {
                        let text = format!("{} {} {}", hit.title, hit.text, hit.url);
                        hit.exact = shown_in(&text, address);
                    }
                    self.found.add(engine, answer);
                    continue;
                }
                Ok(web::Step::Done(done)) => done,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("The search stopped unexpectedly".into()),
            };
            self.search = None;
            if let Err(reason) = done {
                self.found.stop(&reason);
            }
        }
    }

    pub fn glance(&self) -> Glance {
        let mut text = match &self.answer {
            Some((_, Ok(email))) if email.throwaway => "Throwaway address.".to_owned(),
            Some((_, Ok(_))) => "Not a known throwaway address.".to_owned(),
            Some((_, Err(problem))) => problem.clone(),
            None => String::new(),
        };
        let pages = self.found.hits.iter().filter(|hit| hit.exact).count();
        if let Some(pages) = search_box::count(pages, "web page shows it", "web pages show it") {
            text += &format!(" {pages}.");
        } else if self.search.is_none() && !self.found.asked.is_empty() {
            text += " No web page was found that clearly shows it.";
        }
        Glance {
            title: format!("Email: {}", self.input),
            text,
            busy: self.search.is_some(),
        }
    }

    fn show_web(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.strong("On the web");
        if self.search.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                if self.needs_person {
                    ui.colored_label(
                        super::caution_color(ui),
                        "Look at the browser window that opened. It wants to know that you are a person. Answer it there.",
                    );
                } else {
                    ui.label("Searching the web. A browser window opens and closes by itself.");
                }
            });
            if ui.button("Skip the rest of the web search").clicked() {
                self.search = None;
                self.found.stop("You skipped it");
            }
        }
        let done = self.search.is_none();
        if !done || !self.found.asked.is_empty() {
            lookup::show_hits(ui, &self.found.hits, "this email address", done);
        }
        for (source, reason) in &self.found.failed {
            ui.label(format!("Couldn't check {source}: {reason}."));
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
        ui.heading("What is known about this email?");
        ui.label("Vidocq searches the web for pages that show it, and tells you if it is a throwaway address that stops working after a few minutes.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("For example: alex@example.com")
                .font(egui::TextStyle::Heading)
                .desired_width(420.0),
        );
        let mut go = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let button = egui::Button::new(egui::RichText::new("Check it").size(17.0))
            .min_size(egui::vec2(130.0, 36.0));
        go |= ui.add(button).clicked();
        if go {
            self.check(ui.ctx());
        }
        ui.weak(
            "The address is sent to the search engines DuckDuckGo and Bing. Nobody gets an email.",
        );
        let (typed, answer) = self.answer.as_ref()?;
        ui.separator();
        let email = match answer {
            Ok(email) => email,
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                return None;
            }
        };
        ui.heading(typed);
        if email.throwaway {
            ui.colored_label(
                super::caution_color(ui),
                format!("Throwaway. {} gives out temporary addresses.", email.domain),
            );
            ui.label("Whoever used it probably didn't want to be reached later.");
        } else {
            ui.label(format!(
                "{} is not on the list of throwaway email websites.",
                email.domain
            ));
            ui.label("That doesn't prove the address is real or who owns it.");
        }
        ui.add_space(6.0);
        let mut wanted = None;
        ui.horizontal_wrapped(|ui| {
            if !email.name.is_empty()
                && ui
                    .button(format!("Search for the username \"{}\"", email.name))
                    .on_hover_text(
                        "People often use the same name on websites. It can also be somebody else.",
                    )
                    .clicked()
            {
                wanted = Some(email.name.clone());
            }
            if ui.button("Search Google for it").clicked() {
                lookup::web_search(ui, std::slice::from_ref(typed));
            }
        });
        self.show_web(ui);
        wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throwaway_providers_are_recognized() {
        for address in [
            "a@mailinator.com",
            "a@MAILINATOR.com",
            "a@inbox.mailinator.com",
        ] {
            assert!(read(address).unwrap().throwaway, "{address}");
        }
        for address in [
            "a@gmail.com",
            "a@example.com",
            "a@notmailinator.com.example",
        ] {
            assert!(!read(address).unwrap().throwaway, "{address}");
        }
    }

    #[test]
    fn only_the_whole_address_counts_on_a_web_page() {
        for text in ["Mail alex@example.com.", "<ALEX@example.com>"] {
            assert!(shown_in(text, "alex@example.com"), "{text}");
        }
        for text in ["jo.alex@example.com", "alex@example.community", ""] {
            assert!(!shown_in(text, "alex@example.com"), "{text}");
        }
    }

    #[test]
    fn addresses_are_read_and_mistakes_are_named() {
        let email = read(" mailto:alex.smith+shop@Example.com ").unwrap();
        assert_eq!(email.name, "alex.smith");
        assert_eq!(email.domain, "example.com");
        for wrong in [
            "",
            "alex",
            "alex@",
            "@example.com",
            "a b@example.com",
            "a@example",
            "a@-x.com",
            "a..b@example.com",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
