//! Hides what should not leave the computer. Works on the finished page only: nothing saved
//! is changed, and every section stays where it was.

use std::{collections::BTreeSet, io::Cursor};

use base64::{Engine, engine::general_purpose::STANDARD};
use eframe::egui;
use image::{Rgb, RgbImage};
use regex::{Captures, Regex};
use rusqlite::Connection;
use serde_json::Value;

use crate::{
    face_match,
    history::{self, Person},
    leads, lookup,
    people::{self, Member},
    phone, report, results,
};

#[derive(Clone, Copy, Default)]
pub struct Redaction {
    pub identity: bool,
    pub faces: bool,
    pub notes: bool,
    pub paths: bool,
    pub urls: bool,
}

impl Redaction {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.collapsing("Hide before sharing", |ui| {
            ui.checkbox(
                &mut self.identity,
                "Name, usernames, phone numbers, addresses and emails",
            );
            ui.checkbox(&mut self.faces, "Faces in pictures")
                .on_hover_text(
                    "Pictures are blacked out completely until Face match has been used once \
                     on this computer.",
                );
            ui.checkbox(&mut self.notes, "Your notes");
            ui.checkbox(&mut self.paths, "Folders and files on this computer");
            ui.checkbox(&mut self.urls, "Web links");
            ui.weak(
                "Applies to Export dossier and Save report on this page. Read the file before \
                 you send it: a nickname Vidocq doesn't know stays in.",
            );
        });
    }

    fn any(&self) -> bool {
        self.identity || self.faces || self.notes || self.paths || self.urls
    }
}

/// What to look for and what to write instead.
#[derive(Default)]
struct Terms {
    patterns: Vec<(String, String)>,
    seen: BTreeSet<String>,
    accounts: usize,
}

impl Terms {
    /// A name or handle, also when written with other or no separators.
    fn add(&mut self, term: &str, label: &str) -> bool {
        let term = report::escape(term.trim().trim_start_matches('@'));
        let parts: Vec<String> = term
            .split(|c: char| c.is_whitespace() || "._-".contains(c))
            .filter(|part| !part.is_empty())
            .map(regex::escape)
            .collect();
        if term.chars().count() < 2 || parts.is_empty() || !self.seen.insert(term.to_lowercase()) {
            return false;
        }
        let mut pattern = parts.join(r"(?:[\s._+\-]|%20)*");
        // A short one inside a longer word is usually just that word.
        if term.chars().count() < 5 {
            pattern = format!(r"\b{pattern}\b");
        }
        self.patterns.push((pattern, label.to_owned()));
        true
    }

    fn handle(&mut self, username: &str) {
        let label = format!("Account {}", self.accounts + 1);
        self.accounts += usize::from(self.add(username, &label));
    }

    /// A phone number however it is punctuated, with or without the country code.
    fn phone(&mut self, number: &str) {
        let national = phone::facts(number, "US").map_or_else(|_| number.into(), |f| f.national);
        let digits: Vec<String> = national
            .chars()
            .filter(char::is_ascii_digit)
            .skip_while(|c| *c == '0')
            .map(String::from)
            .collect();
        if digits.len() > 4 {
            let pattern = format!(
                r"(?:\+?\d{{1,3}}[\s.\-]*)?\(?0?{}",
                digits.join(r"[\s().\-]*")
            );
            self.patterns.push((pattern, "[phone]".into()));
        }
    }

    /// One pass over all terms, so a label is never redacted again.
    fn matcher(&mut self) -> Result<Regex, String> {
        // Emails go first, then the longest, so a part never wins over the whole.
        self.patterns
            .sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        self.patterns.insert(
            0,
            (r"[\w.+\-]+@[\w\-]+(?:\.[\w\-]+)+".into(), "[email]".into()),
        );
        let all: Vec<String> = self
            .patterns
            .iter()
            .map(|(p, _)| format!("({p})"))
            .collect();
        Regex::new(&format!("(?i){}", all.join("|"))).map_err(|error| error.to_string())
    }
}

/// The person's own details, and the notes written about them.
fn collect(database: &Connection, person: &Person) -> Result<(Terms, Vec<String>), String> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut terms = Terms::default();
    let mut notes = vec![person.notes.clone()];
    terms.add(&person.name, "Subject");
    for word in person.name.split_whitespace() {
        if word.chars().count() > 2 {
            terms.add(word, "Subject");
        }
    }
    let members = people::members(person)?;
    let search = history::person_searches(database, person.id)
        .map_err(|error| error.to_string())?
        .first()
        .map(|(id, _)| results::saved(database, *id))
        .transpose()?
        .flatten();
    let (rows, checks) = search.unwrap_or_default();
    for row in &rows {
        terms.add(&text(&row["profile"]["details"]["display_name"]), "Subject");
        notes.push(text(&row["review"]["note"]));
    }
    for member in &members {
        match member {
            Member::Name { name } => terms.handle(name),
            Member::Account { username, .. } => terms.handle(username),
            Member::Phone { number } => terms.phone(number),
            Member::Address { address } => {
                terms.add(address, "[address]");
                for part in address.split(',').filter(|part| part.trim().len() > 4) {
                    terms.add(part, "[address]");
                }
            }
        }
    }
    for row in &rows {
        terms.handle(&text(&row["profile"]["username"]));
    }
    for lead in leads::mentioned(&rows, &checks) {
        terms.handle(&lead.username);
    }
    for saved in history::all_lookups(database).map_err(|error| error.to_string())? {
        let wanted = lookup::member(saved.kind, &saved.name);
        if members.iter().any(|member| member.same(&wanted)) {
            notes.push(saved.note);
        }
    }
    notes.retain(|note| !note.trim().is_empty());
    Ok((terms, notes))
}

/// The picture with the faces blacked out, or all of it when they can't be looked for.
fn cover(bytes: &[u8], faces: &mut impl FnMut(&RgbImage) -> Option<Vec<[f32; 4]>>) -> String {
    let mut image = face_match::decode(bytes).unwrap_or_else(|| RgbImage::new(96, 96));
    match faces(&image) {
        Some(found) => {
            for [left, top, right, bottom] in found {
                let (x, y) = ((right - left) * 0.2, (bottom - top) * 0.2);
                // Casting a negative float gives 0.
                for row in (top - y) as u32..((bottom + y) as u32).min(image.height()) {
                    for column in (left - x) as u32..((right + x) as u32).min(image.width()) {
                        image.put_pixel(column, row, Rgb([0; 3]));
                    }
                }
            }
        }
        None => image.fill(0),
    }
    let mut jpeg = Cursor::new(Vec::new());
    // Writing to memory only fails for sizes JPEG can't hold; then there is no picture.
    if image.write_to(&mut jpeg, image::ImageFormat::Jpeg).is_err() {
        return String::new();
    }
    STANDARD.encode(jpeg.into_inner())
}

/// What leaves the computer: the page and the name suggested for the file.
pub fn apply(
    database: &Connection,
    person: &Person,
    hide: &Redaction,
    page: String,
    title: String,
) -> Result<(String, String), String> {
    let mut detector = None;
    apply_with(database, person, hide, page, title, |image| {
        detector
            .get_or_insert_with(face_match::Detector::installed)
            .as_mut()
            .and_then(|detector| detector.faces(image))
    })
}

fn apply_with(
    database: &Connection,
    person: &Person,
    hide: &Redaction,
    page: String,
    title: String,
    mut faces: impl FnMut(&RgbImage) -> Option<Vec<[f32; 4]>>,
) -> Result<(String, String), String> {
    if !hide.any() {
        return Ok((page, title));
    }
    let regex = |pattern: &str| Regex::new(pattern).map_err(|error| error.to_string());
    let (mut terms, notes) = collect(database, person)?;
    let matcher = terms.matcher()?;
    let paths = regex(r#"(?:\b[A-Za-z]:[\\/]|\\\\|(?i:file://)|(?:^|\s)/(?:home|Users)/)[^\n]*"#)?;
    let urls = regex(r"(?i)\b(?:https?://|www\.)\S+")?;
    let picture = regex(r"data:image/\w+;base64,([A-Za-z0-9+/=]+)")?;
    let parts = regex(r"<[^>]*>|[^<]+")?;

    let scrub = |text: &str| {
        let mut text = text.to_owned();
        if hide.paths {
            text = paths
                .replace_all(&text, " [local path hidden]")
                .into_owned();
        }
        if hide.urls {
            text = urls.replace_all(&text, "[link hidden]").into_owned();
        }
        if hide.identity {
            text = matcher
                .replace_all(&text, |found: &Captures| {
                    let index = (1..found.len()).find(|i| found.get(*i).is_some());
                    index.map_or(String::new(), |i| terms.patterns[i - 1].1.clone())
                })
                .into_owned();
        }
        text
    };

    let mut page = page;
    if hide.notes {
        // Only inside note boxes, so a short note can't eat words elsewhere.
        let boxes = regex(r#"(?s)<p class="note">.*?</p>"#)?;
        page = boxes
            .replace_all(&page, |found: &Captures| {
                notes.iter().fold(found[0].to_owned(), |text, note| {
                    let note = report::escape(note.trim());
                    text.replace(&note.replace('\n', "<br>"), "[note removed]")
                        .replace(&note, "[note removed]")
                })
            })
            .into_owned();
    }

    let mut out = String::with_capacity(page.len());
    let mut style = false;
    for part in parts.find_iter(&page).map(|part| part.as_str()) {
        if !part.starts_with('<') {
            out += &if style { part.to_owned() } else { scrub(part) };
            continue;
        }
        style = part.starts_with("<style");
        // A link would carry the address that its text no longer shows.
        if (hide.identity || hide.urls) && (part.starts_with("<a ") || part == "</a>") {
            continue;
        }
        if hide.faces && part.starts_with("<img") {
            out += &picture.replace(part, |found: &Captures| {
                let bytes = STANDARD.decode(&found[1]).unwrap_or_default();
                format!("data:image/jpeg;base64,{}", cover(&bytes, &mut faces))
            });
            continue;
        }
        out += part;
        if part == "<body>" {
            out += "<p class=\"soft\"><b>Redacted copy.</b> Some details are hidden. \
                    Fingerprints (SHA-256) are of the originals.</p>";
        }
    }
    Ok((out, scrub(&title)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_redacted_copy_keeps_the_structure_and_leaves_the_data_alone() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let id = history::add_person(&database, "Jane Roe").unwrap();
        for member in [
            Member::Name {
                name: "janehandle".into(),
            },
            Member::Phone {
                number: "+12025550100".into(),
            },
        ] {
            people::add(&database, id, &member).unwrap();
        }
        let mut person = history::person(&database, id).unwrap().unwrap();
        person.notes = "secret <plan>".into();
        history::update_person(&database, &person).unwrap();

        let mut picture = Cursor::new(Vec::new());
        RgbImage::from_pixel(32, 32, Rgb([255; 3]))
            .write_to(&mut picture, image::ImageFormat::Png)
            .unwrap();
        let picture = STANDARD.encode(picture.into_inner());
        let page = format!(
            "<style>.note{{}}</style><body><h1>Jane Roe</h1><h2>Subject</h2>\
             <p class=\"note\">secret &lt;plan&gt;</p>\
             <a href=\"https://x.com/janehandle\">https://x.com/janehandle</a>\
             <p>JaneRoe, jane-roe, @JaneHandle, (202) 555-0100, j@example.org</p>\
             <p>C:\\Users\\Jane Roe\\x.png</p><img src=\"data:image/png;base64,{picture}\">"
        );
        let all = Redaction {
            identity: true,
            faces: true,
            notes: true,
            paths: true,
            urls: true,
        };
        let (out, title) = apply_with(
            &database,
            &person,
            &all,
            page.clone(),
            "Dossier - Jane Roe".into(),
            |_| None,
        )
        .unwrap();
        assert_eq!(title, "Dossier - Subject");
        for gone in [
            "Jane",
            "jane",
            "secret",
            "0100",
            "example.org",
            "x.com",
            "C:",
            "<a ",
            &picture,
        ] {
            assert!(!out.contains(gone), "{gone}: {out}");
        }
        for kept in [
            "<style>.note{}</style>",
            "<h1>Subject</h1><h2>Subject</h2>",
            "[note removed]",
            "Subject, Subject, @Account 1, [phone], [email]",
            "[link hidden]",
            "[local path hidden]",
            "data:image/jpeg;base64,",
        ] {
            assert!(out.contains(kept), "{kept}: {out}");
        }

        let none = Redaction::default();
        let same = apply_with(&database, &person, &none, page.clone(), "t".into(), |_| {
            None
        });
        assert_eq!(same.unwrap().0, page);
        assert_eq!(history::person(&database, id).unwrap().unwrap(), person);
        assert_eq!(
            json!(people::members(&person).unwrap())[0]["name"],
            "janehandle"
        );
    }

    #[test]
    fn only_the_face_is_blacked_out() {
        let mut png = Cursor::new(Vec::new());
        RgbImage::from_pixel(100, 100, Rgb([255; 3]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let covered = cover(&png.into_inner(), &mut |_| Some(vec![[0., 0., 40., 40.]]));
        let image = face_match::decode(&STANDARD.decode(covered).unwrap()).unwrap();
        assert!(image.get_pixel(20, 20)[0] < 30);
        assert!(image.get_pixel(80, 80)[0] > 220);
    }
}
