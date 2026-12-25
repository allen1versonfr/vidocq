//! The "Old pages" page: copies of a web page that the Wayback Machine kept.

use std::{io::Read, sync::mpsc, thread, time::Duration};

use eframe::egui;
use reqwest::{Url, blocking::Client};
use serde_json::Value;

use crate::sites;

const INDEX: &str = "https://web.archive.org/cdx/search/cdx";
const MAX_BYTES: u64 = 1024 * 1024;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// One kept copy.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Copy {
    /// Year, month, day and time as fourteen digits.
    pub time: String,
    pub page: String,
    /// The archive's fingerprint of the page. Empty when it wasn't asked for.
    pub digest: String,
}

impl Copy {
    fn address(&self) -> String {
        format!("https://web.archive.org/web/{}/{}", self.time, self.page)
    }

    fn day(&self) -> String {
        let month = self.time[4..6].parse::<usize>().unwrap_or(0);
        let name = MONTHS.get(month.wrapping_sub(1)).unwrap_or(&"");
        format!("{name} {}", self.time[6..8].trim_start_matches('0'))
    }
}

pub fn read_link(input: &str) -> Result<Url, String> {
    let input = input.trim();
    let address = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    Url::parse(&address)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|host| host.contains('.'))
                && url.username().is_empty()
                && url.password().is_none()
        })
        .ok_or_else(|| {
            "Paste the link of a page, for example https://github.com/github.".to_owned()
        })
}

/// The page and, for a known profile, its other addresses, such as twitter.com for X.
fn addresses(url: &Url) -> Vec<String> {
    let mut found = vec![url.to_string()];
    if let Some((site, username)) = sites::recognize(url) {
        found.extend(site.addresses(&username).iter().map(Url::to_string));
    }
    // The archive ignores these differences itself.
    let key = |address: &str| {
        address
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("www.")
            .trim_end_matches('/')
            .to_lowercase()
    };
    let mut seen = Vec::new();
    found.retain(|address| {
        let key = key(address);
        let new = !seen.contains(&key);
        seen.push(key);
        new
    });
    found
}

pub fn read_index(body: &[u8]) -> Option<Vec<Copy>> {
    if body.trim_ascii().is_empty() {
        return Some(Vec::new());
    }
    let rows: Vec<Vec<Value>> = serde_json::from_slice(body).ok()?;
    Some(
        rows.iter()
            .skip(1) // The first row names the columns.
            .filter_map(|row| {
                let time = row.first()?.as_str()?;
                let page = row.get(1)?.as_str()?;
                (time.len() == 14
                    && time.bytes().all(|byte| byte.is_ascii_digit())
                    && (page.starts_with("http://") || page.starts_with("https://")))
                .then(|| Copy {
                    time: time.to_owned(),
                    page: page.to_owned(),
                    digest: row.get(2).and_then(Value::as_str).unwrap_or("").to_owned(),
                })
            })
            .collect(),
    )
}

/// Why the archive could not be asked.
pub fn unreachable(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "The archive took too long to answer. Try again in a minute."
    } else {
        "The archive could not be reached. Check your internet connection and try again."
    }
    .into()
}

/// What an answer other than 200 means.
pub fn refusal(code: u16) -> String {
    match code {
        403 => "The archive doesn't show copies of this page.".into(),
        429 => "The archive is busy. Wait a few minutes and try again.".into(),
        code => format!("The archive has a problem right now (code {code}). Try again later."),
    }
}

/// Asks for the copies of one address. The options say which ones and what to tell about them.
pub fn ask(client: &Client, address: &str, options: &[(&str, &str)]) -> Result<Vec<Copy>, String> {
    let response = client
        .get(INDEX)
        .query(&[
            ("url", address),
            ("output", "json"),
            ("filter", "statuscode:200"),
        ])
        .query(options)
        .send()
        .map_err(|error| unreachable(&error))?;
    let code = response.status().as_u16();
    if code != 200 {
        return Err(refusal(code));
    }
    let mut body = Vec::new();
    response
        .take(MAX_BYTES)
        .read_to_end(&mut body)
        .map_err(|_| "The archive's answer was cut off. Try again.")?;
    read_index(&body)
        .ok_or_else(|| "The archive's answer could not be read. Try again later.".into())
}

/// Copies from newest to oldest, and what went wrong with some of the addresses.
pub type Answer = Result<(Vec<Copy>, Option<String>), String>;

fn look_up(url: &Url) -> Answer {
    let client = Client::builder()
        .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|error| error.to_string())?;
    gather(url, |address| {
        let options = [
            ("fl", "timestamp,original"),
            // One copy for each month.
            ("collapse", "timestamp:6"),
            ("limit", "600"),
        ];
        ask(&client, address, &options)
    })
}

/// Puts together what the archive has for all addresses of a page.
pub fn gather(url: &Url, ask: impl Fn(&str) -> Result<Vec<Copy>, String>) -> Answer {
    let (mut copies, mut problem, mut answered) = (Vec::new(), None, false);
    for address in addresses(url) {
        match ask(&address) {
            Ok(found) => {
                answered = true;
                copies.extend(found);
            }
            Err(error) => problem = Some(error),
        }
    }
    match problem {
        Some(problem) if !answered => Err(problem),
        problem => {
            copies.sort();
            copies.dedup();
            copies.reverse();
            Ok((copies, problem))
        }
    }
}

#[derive(Default)]
pub struct OldPages {
    input: String,
    /// The page that was asked about.
    asked: String,
    running: Option<mpsc::Receiver<Answer>>,
    answer: Option<Answer>,
}

impl OldPages {
    pub fn start(&mut self, ctx: &egui::Context, link: &str) {
        link.clone_into(&mut self.input);
        self.running = None;
        self.asked.clear();
        let url = match read_link(link) {
            Ok(url) => url,
            Err(problem) => {
                self.answer = Some(Err(problem));
                return;
            }
        };
        self.answer = None;
        self.asked = url.to_string();
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = sender.send(look_up(&url));
            ctx.request_repaint();
        });
        self.running = Some(receiver);
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(receiver) = &self.running {
            match receiver.try_recv() {
                Ok(answer) => {
                    self.answer = Some(answer);
                    self.running = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.answer = Some(Err("Something went wrong. Try again.".into()));
                    self.running = None;
                }
            }
        }
        ui.heading("What did a page look like before?");
        ui.label("Paste a link. Vidocq asks the Wayback Machine, a free library of old web pages, for copies. This can work even if the page is gone now.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("For example: https://github.com/github")
                .font(egui::TextStyle::Heading)
                .desired_width(520.0),
        );
        let mut go = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let button = egui::Button::new(egui::RichText::new("Find old copies").size(17.0))
            .min_size(egui::vec2(150.0, 36.0));
        go |= ui.add_enabled(self.running.is_none(), button).clicked();
        if go && self.running.is_none() {
            let link = self.input.clone();
            self.start(ui.ctx(), &link);
        }
        ui.weak("The link is sent to web.archive.org. The owner of the page is not told.");
        if self.running.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Asking the archive. This can take a minute…");
            });
        }
        let Some(answer) = &self.answer else {
            return;
        };
        ui.separator();
        match answer {
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
            }
            Ok((copies, problem)) => {
                if let Some(problem) = problem {
                    ui.colored_label(
                        super::caution_color(ui),
                        format!("Another address of this page could not be checked. {problem}"),
                    );
                }
                show_copies(ui, &self.asked, copies);
            }
        }
    }
}

fn show_copies(ui: &mut egui::Ui, asked: &str, copies: &[Copy]) {
    let (Some(newest), Some(oldest)) = (copies.first(), copies.last()) else {
        ui.label(format!("The archive has no copy of {asked}"));
        ui.label("That doesn't mean the page never existed. Most pages were never copied.");
        return;
    };
    ui.strong(asked);
    ui.label(
        "Click a date to open that copy in your browser. At most one copy per month is listed.",
    );
    ui.horizontal_wrapped(|ui| {
        ui.hyperlink_to("Open the oldest copy", oldest.address());
        ui.hyperlink_to("Open the newest copy", newest.address());
    });
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for year in copies.chunk_by(|left, right| left.time[..4] == right.time[..4]) {
                ui.add_space(6.0);
                ui.strong(&year[0].time[..4]);
                ui.horizontal_wrapped(|ui| {
                    for copy in year {
                        ui.hyperlink_to(copy.day(), copy.address())
                            .on_hover_text(&copy.page);
                    }
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_is_read_without_trusting_it() {
        let copies = read_index(
            br#"[["timestamp","original"],["20130305010203","http://example.org/me"],
                ["bad","http://example.org/"],["20140101000000","javascript:alert(1)"]]"#,
        )
        .unwrap();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].day(), "March 5");
        assert_eq!(
            copies[0].address(),
            "https://web.archive.org/web/20130305010203/http://example.org/me"
        );
        assert_eq!(read_index(b"[]"), Some(Vec::new()));
        assert_eq!(read_index(b"\n"), Some(Vec::new()));
        assert_eq!(read_index(b"<html>busy</html>"), None);
    }

    #[test]
    fn links_are_read_and_known_profiles_get_their_other_addresses() {
        assert!(read_link("github.com/github").is_ok());
        for wrong in ["", "alex", "file:///c:/x", "https://a:b@example.org"] {
            assert!(read_link(wrong).is_err(), "{wrong}");
        }
        let of = |link: &str| addresses(&read_link(link).unwrap());
        assert_eq!(of("https://example.org/me").len(), 1);
        assert!(
            of("https://x.com/fixture")
                .iter()
                .any(|address| address.contains("twitter.com/fixture"))
        );
    }

    #[test]
    #[ignore = "asks the real archive"]
    fn live_archive_has_old_copies_of_a_public_page() {
        let (copies, problem) = look_up(&read_link("https://github.com/github").unwrap()).unwrap();
        assert!(copies.len() > 12, "{copies:?} {problem:?}");
        assert!(copies.first() > copies.last());
    }
}
