//! The dossier of one person, for a client: a single web page with a source, a time and a
//! confidence label on what it says. It needs no other files and loads nothing.

use std::{collections::BTreeSet, path::Path};

use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    clock, dialogs, export,
    history::{self, Person},
    leads::{self, Trust},
    library, lookup, media, old_pictures,
    people::{self, Member},
    redact::{self, Redaction},
    report::{anchor, escape},
    results, sites,
};

const STYLE: &str = "body{font:15px/1.55 'Segoe UI',sans-serif;max-width:860px;margin:40px auto;\
padding:0 20px;color:#1d2127}h1{margin:0;font-size:30px}h2{margin:44px 0 12px;font-size:21px;\
border-bottom:2px solid #1d2127;padding-bottom:4px}h3{margin:0 0 6px;font-size:17px}\
.card{border:1px solid #d5d9e0;border-radius:8px;padding:14px 18px;margin:12px 0;\
break-inside:avoid}table{border-collapse:collapse;width:100%}td,th{text-align:left;\
padding:6px 12px 6px 0;border-bottom:1px solid #e3e6ea;vertical-align:top}th{font-size:13px;\
color:#5b626d}.soft{color:#5b626d;font-size:13px}.note{background:#f4f5f7;padding:10px 14px;\
border-radius:6px}a,.code{overflow-wrap:anywhere}figure{display:inline-block;margin:10px 14px 0 0;\
max-width:240px;vertical-align:top;break-inside:avoid}figure img{max-width:100%;border-radius:6px}\
.badge{display:inline-block;font-size:12px;font-weight:600;padding:1px 9px;border-radius:10px;\
border:1px solid;white-space:nowrap}.confirmed{color:#176a37;background:#e7f4ec}\
.found{color:#1c4f8a;background:#e8f0fa}.inferred{color:#805500;background:#fdf3da}\
.manual{color:#5b626d;background:#f4f5f7}@media print{body{margin:0}a{color:inherit}}";

const BY_HAND: &str = "<span class=\"badge manual\">Added by hand</span>";

fn key(platform: &str, username: &str) -> (String, String) {
    leads::folded(&json!({"platform":platform,"username":username}))
}

fn badge(trust: Trust) -> &'static str {
    match trust {
        Trust::Confirmed => "<span class=\"badge confirmed\">Confirmed</span>",
        Trust::Found => "<span class=\"badge found\">Found</span>",
        Trust::Inferred => "<span class=\"badge inferred\">Inferred</span>",
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn utc(time: &str) -> String {
    time.replace('T', " ").replace('Z', " UTC")
}

/// When the account was last seen. Rows without evidence only have the time of the search.
fn seen(row: &Value, searched: &str) -> String {
    let latest = row["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| text(item, "checked_at"))
        .max()
        .unwrap_or_default();
    if latest.is_empty() {
        format!("{searched} (time of the search)")
    } else {
        utc(latest)
    }
}

fn note(text: &str) -> String {
    format!(
        "<p class=\"note\">{}</p>",
        escape(text.trim()).replace('\n', "<br>")
    )
}

fn figure(out: &mut String, bytes: &[u8], file: &str, caption: &str) {
    let kind = match file.rsplit('.').next() {
        Some("png") => "png",
        Some("webp") => "webp",
        Some("gif") => "gif",
        _ => "jpeg",
    };
    *out += &format!(
        "<figure><img alt=\"Saved picture\" src=\"data:image/{kind};base64,{}\">\
         <figcaption class=\"soft\">{caption}</figcaption></figure>",
        STANDARD.encode(bytes)
    );
}

/// The current and older profile pictures that were saved, only if unchanged since then.
fn pictures(out: &mut String, root: &Path, platform: &str, username: &str, trust: &str) {
    let unchanged = |folder: &Path, file: &str, sha256: &str| {
        std::fs::read(folder.join(file))
            .ok()
            .filter(|bytes| format!("{:x}", Sha256::digest(bytes)) == sha256)
    };
    let folder = media::folder(root, platform, username);
    if let Some(saved) = media::saved(&folder)
        && let Some(bytes) = unchanged(&folder, &saved.file, &saved.sha256)
    {
        let caption = format!(
            "{trust} Profile picture<br>Saved {}<br>Source: {}<br>\
             <span class=\"code\">SHA-256 {}</span>",
            escape(&utc(&saved.fetched_at)),
            anchor(&saved.image_url),
            escape(&saved.sha256)
        );
        figure(out, &bytes, &saved.file, &caption);
    }
    let folder = media::folder(&root.join(old_pictures::FOLDER), platform, username);
    for entry in old_pictures::entries(&folder) {
        let Some(bytes) = unchanged(&folder, &entry.file, &entry.sha256) else {
            continue;
        };
        let time = &entry.snapshot_time;
        let day = match (time.get(..4), time.get(4..6), time.get(6..8)) {
            (Some(year), Some(month), Some(day)) => format!("{year}-{month}-{day}"),
            _ => time.clone(),
        };
        let caption = format!(
            "{trust} Older profile picture<br>Archived {}<br>Source: {}<br>\
             <span class=\"code\">SHA-256 {}</span>",
            escape(&day),
            anchor(&entry.snapshot_url),
            escape(&entry.sha256)
        );
        figure(out, &bytes, &entry.file, &caption);
    }
}

struct Account<'a> {
    platform: &'a str,
    username: &'a str,
    url: &'a str,
    trust: Option<Trust>,
    row: Option<&'a Value>,
}

/// The whole page. `root` is the folder of saved pictures and `made` the time of the export.
pub fn page(
    database: &Connection,
    person: &Person,
    root: Option<&Path>,
    made: &str,
) -> Result<String, String> {
    let members = people::members(person)?;
    // shortcut: only the latest check, as on the person's page; merge older checks if a
    // client needs accounts that have since disappeared.
    let search = history::person_searches(database, person.id)
        .map_err(|error| error.to_string())?
        .first()
        .map(|(id, _)| library::section(database, *id, &person.name))
        .transpose()?;
    let rows = search.as_ref().map_or(&[][..], |search| &search.rows);
    let searched = search.as_ref().map_or("", |search| &search.created);
    let shown: Vec<Value> = rows
        .iter()
        .filter(|row| row["removed"] != true)
        .cloned()
        .collect();
    let lead = |wanted: &(String, String)| {
        members.iter().any(|member| {
            matches!(member, Member::Account { platform, username, lead: true, .. }
                if key(platform, username) == *wanted)
        })
    };

    let mut accounts = Vec::new();
    let mut known = BTreeSet::new();
    for (row, trust) in shown.iter().zip(leads::trust(&shown)) {
        let profile = &row["profile"];
        let key = leads::folded(profile);
        let trust = if trust != Trust::Confirmed && lead(&key) {
            Trust::Inferred
        } else {
            trust
        };
        known.insert(key);
        accounts.push(Account {
            platform: text(profile, "platform"),
            username: text(profile, "username"),
            url: text(profile, "url"),
            trust: Some(trust),
            row: Some(row),
        });
    }
    // What the investigator hid in the results stays out.
    known.extend(
        rows.iter()
            .filter(|row| row["removed"] == true)
            .map(|row| leads::folded(&row["profile"])),
    );
    for member in &members {
        if let Member::Account {
            platform,
            username,
            url,
            lead,
            ..
        } = member
            && known.insert(key(platform, username))
        {
            accounts.push(Account {
                platform,
                username,
                url,
                trust: lead.then_some(Trust::Inferred),
                row: None,
            });
        }
    }

    let mut out = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         img-src data:; style-src 'unsafe-inline'\"><title>Dossier: {0}</title>\
         <style>{STYLE}</style></head><body><p class=\"soft\">DOSSIER</p><h1>{0}</h1>\
         <p class=\"soft\">Prepared {1} with Vidocq {2}</p><div class=\"card\">\
         <h3>Confidence labels</h3><p>{3} Another matched account links to it or names it.</p>\
         <p>{4} It exists under this name at the source given. That alone does not prove who \
         owns it.</p><p>{5} Worked out from things in common. Not established.</p>\
         <p>{BY_HAND} Entered by the investigator and not verified by a check.</p></div>",
        escape(&person.name),
        escape(&utc(made)),
        env!("CARGO_PKG_VERSION"),
        badge(Trust::Confirmed),
        badge(Trust::Found),
        badge(Trust::Inferred),
    );

    out += "<h2>Subject</h2><table><tr><th>Detail</th><th>Value</th><th>Confidence</th>\
            <th>Source</th><th>When</th></tr>";
    let line =
        |out: &mut String, detail: &str, value: &str, badge: &str, source: &str, when: &str| {
            *out += &format!(
                "<tr><td>{detail}</td><td>{}</td><td>{badge}</td><td>{source}</td><td>{}</td></tr>",
                escape(value),
                escape(when)
            );
        };
    let by_hand = "Investigator";
    let unknown = "Not recorded";
    line(
        &mut out,
        "Name on file",
        &person.name,
        BY_HAND,
        by_hand,
        unknown,
    );
    for member in &members {
        let (detail, value) = match member {
            Member::Name { name } => ("Username", name),
            Member::Phone { number } => ("Phone number", number),
            Member::Address { address } => ("Address", address),
            Member::Account { .. } => continue,
        };
        line(&mut out, detail, value, BY_HAND, by_hand, unknown);
    }
    for account in &accounts {
        let (Some(row), Some(trust)) = (account.row, account.trust) else {
            continue;
        };
        for (key, detail) in [
            ("display_name", "Name shown"),
            ("location", "Location"),
            ("email", "Email"),
        ] {
            let value = text(&row["profile"]["details"], key);
            if !value.is_empty() {
                let when = seen(row, searched);
                line(
                    &mut out,
                    detail,
                    value,
                    badge(trust),
                    &anchor(account.url),
                    &when,
                );
            }
        }
    }
    out += "</table>";
    if !person.notes.trim().is_empty() {
        out += "<h3>Investigator's notes</h3>";
        out += &note(&person.notes);
    }

    out += &format!("<h2>Accounts and handles ({})</h2>", accounts.len());
    if accounts.is_empty() {
        out += "<p>No accounts are on file.</p>";
    }
    for account in &accounts {
        let label = account.trust.map_or(BY_HAND, badge);
        out += &format!(
            "<div class=\"card\"><h3>{} / {} {label}</h3>Source: {}",
            escape(sites::title(account.platform)),
            escape(account.username),
            anchor(account.url)
        );
        let Some(row) = account.row else {
            out += "<p class=\"soft\">Not in the latest check, so there is no time of \
                    observation.</p></div>";
            continue;
        };
        let details = &row["profile"]["details"];
        out += &format!(
            "<p class=\"soft\">Observed {}</p>",
            escape(&seen(row, searched))
        );
        let bio = ("Bio", text(details, "bio").to_owned());
        for (name, value) in results::facts(details).into_iter().chain([bio]) {
            if !value.is_empty() {
                out += &format!("<b>{name}:</b> {} {label}<br>", escape(&value));
            }
        }
        for link in details["links"].as_array().into_iter().flatten() {
            if let Some(link) = link.as_str() {
                out += &format!("<b>Link on the profile:</b> {} {label}<br>", anchor(link));
            }
        }
        for (source, links) in results::found_links(details) {
            let links: Vec<_> = links.into_iter().map(anchor).collect();
            out += &format!(
                "<b>Links on</b> {}: {} {label}<br>",
                anchor(source),
                links.join(", ")
            );
        }
        if row["disputed_by"].is_array() {
            out += "<b>Disputed:</b> another search tool found no account here.<br>";
        }
        let review = &row["review"];
        let (verdict, comment) = (text(review, "label"), text(review, "note"));
        if !verdict.is_empty() || !comment.is_empty() {
            out += &note(&format!(
                "Investigator: {} {comment}",
                results::label_name(verdict)
            ));
        }
        for item in row["evidence"].as_array().into_iter().flatten() {
            out += &format!(
                "<p class=\"soft\">Checked {} by {}",
                escape(&utc(text(item, "checked_at"))),
                escape(results::engine_label(text(item, "engine")))
            );
            let fingerprint = text(&item["proof"], "sha256");
            if !fingerprint.is_empty() {
                out += &format!(
                    "<br><span class=\"code\">Saved copy of the page, SHA-256 {}</span>",
                    escape(fingerprint)
                );
            }
            out += "</p>";
        }
        out += "</div>";
    }

    out += "<h2>Findings</h2>";
    let mut findings = false;
    if let Some(search) = &search {
        if !search.changes.is_empty() {
            findings = true;
            out += "<div class=\"card\"><h3>Changes since the check before</h3><ul>";
            for change in &search.changes {
                out += &format!("<li>{} {}</li>", badge(Trust::Found), escape(&change.text));
            }
            out += &format!(
                "</ul><p class=\"soft\">Source: comparison of two checks, the later on {}</p></div>",
                escape(searched)
            );
        }
        for hit in &search.web.hits {
            findings = true;
            out += &format!(
                "<div class=\"card\">{} <b>{}</b><br>{}<br>Source: {}\
                 <p class=\"soft\">Web search of {}</p></div>",
                badge(Trust::of_hit(hit.exact)),
                escape(&hit.title),
                escape(&hit.text),
                anchor(&hit.url),
                escape(searched)
            );
        }
    }
    for saved in history::all_lookups(database).map_err(|error| error.to_string())? {
        let wanted = lookup::member(saved.kind, &saved.name);
        if !members.iter().any(|member| member.same(&wanted)) {
            continue;
        }
        findings = true;
        let section = lookup::section(database, &saved)?;
        let when = escape(&utc(&section.checked_at));
        out += &format!(
            "<div class=\"card\"><h3>{}</h3><p class=\"soft\">Looked up {when}</p>",
            escape(&section.title)
        );
        if !section.note.trim().is_empty() {
            out += &note(&section.note);
        }
        for owner in &section.listing.owners {
            out += &format!(
                "<p>{} <b>{}</b> {}<br>Source: {}, {} ({when})</p>",
                badge(Trust::Found),
                escape(&owner.name),
                escape(&owner.about),
                escape(&owner.source),
                anchor(&owner.url)
            );
        }
        for hit in &section.listing.web {
            out += &format!(
                "<p>{} <b>{}</b> {}<br>Source: {} ({when})</p>",
                badge(Trust::of_hit(hit.exact)),
                escape(&hit.title),
                escape(&hit.text),
                anchor(&hit.url)
            );
        }
        for mention in &section.mentions {
            out += &format!(
                "<p>{} Mentioned by {}<br>Source: saved search ({when})</p>",
                badge(Trust::Found),
                escape(mention)
            );
        }
        out += "<table>";
        for (label, value) in &section.rows {
            out += &format!(
                "<tr><th>{label}</th><td>{}</td><td>{}</td></tr>",
                escape(value),
                badge(Trust::Inferred)
            );
        }
        out += &format!(
            "</table><p class=\"soft\">Table source: worked out by Vidocq ({when}). \
             A public listing can be out of date.</p></div>"
        );
    }
    if !findings {
        out += "<p>Nothing beyond the accounts above.</p>";
    }

    let mut saved = String::new();
    if let Some(root) = root {
        for account in &accounts {
            let mut these = String::new();
            let label = account.trust.map_or(BY_HAND, badge);
            pictures(&mut these, root, account.platform, account.username, label);
            if !these.is_empty() {
                saved += &format!(
                    "<div class=\"card\"><h3>{} / {}</h3>{these}</div>",
                    escape(sites::title(account.platform)),
                    escape(account.username)
                );
            }
        }
    }
    if !saved.is_empty() {
        out += "<h2>Saved pictures</h2>";
        out += &saved;
    }

    let failed = search.as_ref().map_or(0, |search| {
        search
            .checks
            .iter()
            .filter(|check| crate::investigation::unanswered(check))
            .count()
    });
    if failed > 0 {
        out += &format!(
            "<h2>Limits</h2><p>{failed} checks gave no answer in the latest search, so an \
             account may exist that is not listed here.</p>"
        );
    }
    Ok(out + "</body></html>")
}

/// Asks for a place, writes the dossier there and opens it. Returns a message for the status bar.
pub fn save(database: &Connection, person: &Person, hide: &Redaction) -> Option<String> {
    let root = media::root();
    let page = match page(database, person, root.as_deref(), &clock::now()) {
        Ok(page) => page,
        Err(error) => return Some(error),
    };
    let title = format!("Vidocq dossier - {}", person.name);
    let (page, title) = match redact::apply(database, person, hide, page, title) {
        Ok(redacted) => redacted,
        Err(error) => return Some(error),
    };
    let path = match dialogs::save("Dossier (web page)", "html", &title)? {
        Ok(path) => path,
        Err(error) => return Some(error),
    };
    Some(match export::write_bytes(&path, page.as_bytes()) {
        Ok(()) => {
            dialogs::show(&path);
            "Dossier saved and opened.".into()
        }
        Err(error) => format!("The dossier could not be saved ({error})."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dossier_has_sections_sources_times_and_labels() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let id = history::add_person(&database, "<Fixture> Person").unwrap();
        let account = |username: &str, lead: bool| Member::Account {
            platform: "GitHub".into(),
            username: username.into(),
            url: format!("https://github.com/{username}"),
            engine: "native".into(),
            lead,
        };
        for member in [
            Member::Name {
                name: "fixturehandle".into(),
            },
            account("maybe", true),
            account("typed", false),
            account("hidden", false),
        ] {
            people::add(&database, id, &member).unwrap();
        }
        let row = |username: &str| {
            json!({"profile":{"platform":"github","username":username,
                "url":format!("https://github.com/{username}"),
                "details":{"display_name":"Fix <Ture>","email":"fix@example.org",
                    "bio":format!("bio of {username}")}},
                "evidence":[{"engine":"native","checked_at":"2025-01-02T03:04:05Z",
                    "proof":{"sha256":"abc123"}}]})
        };
        let mut linked = row("linked");
        linked["discovery_method"] = json!("linked_profile");
        let mut hidden = row("hidden");
        hidden["removed"] = json!(true);
        let rows = json!([row("plain"), linked, row("maybe"), hidden]).to_string();
        let search = history::save(&database, "fixture", &rows, "[]").unwrap();
        history::set_person(&database, search, Some(id)).unwrap();

        let pictures = folder.path().join("pictures");
        let saved = media::folder(&pictures, "github", "plain");
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(saved.join("profile.png"), b"picture").unwrap();
        let manifest = json!({"platform":"github","username":"plain",
            "profile_url":"https://github.com/plain","image_url":"https://example.org/p.png",
            "fetched_at":"2025-02-03T04:05:06Z","file":"profile.png",
            "sha256":format!("{:x}", Sha256::digest(b"picture")),"look":""});
        std::fs::write(saved.join(media::MANIFEST), manifest.to_string()).unwrap();

        let person = history::person(&database, id).unwrap().unwrap();
        let html = page(&database, &person, Some(&pictures), "2025-03-04T05:06:07Z").unwrap();
        for expected in [
            "&lt;Fixture&gt; Person",
            "<h2>Subject</h2>",
            "<h2>Accounts and handles (4)</h2>",
            "<h2>Findings</h2>",
            "<h2>Saved pictures</h2>",
            "fixturehandle",
            "Fix &lt;Ture&gt;",
            "fix@example.org",
            "https://github.com/plain",
            "2025-01-02 03:04:05 UTC",
            "2025-02-03 04:05:06 UTC",
            "2025-03-04 05:06:07 UTC",
            "https://example.org/p.png",
            "data:image/png;base64,",
            "abc123",
            "bio of plain <span class=\"badge found\">Found</span>",
            "bio of linked <span class=\"badge confirmed\">Confirmed</span>",
            "bio of maybe <span class=\"badge inferred\">Inferred</span>",
            "GitHub / plain <span class=\"badge found\">Found</span>",
            "GitHub / linked <span class=\"badge confirmed\">Confirmed</span>",
            "GitHub / maybe <span class=\"badge inferred\">Inferred</span>",
            "GitHub / typed <span class=\"badge manual\">Added by hand</span>",
        ] {
            assert!(html.contains(expected), "{expected}");
        }
        assert!(!html.contains("github.com/hidden"));
        assert!(!html.contains("<Ture>"));

        // A picture that changed after it was saved is no evidence.
        std::fs::write(saved.join("profile.png"), b"other").unwrap();
        let html = page(&database, &person, Some(&pictures), "2025-03-04T05:06:07Z").unwrap();
        assert!(!html.contains("data:image"));
    }
}
