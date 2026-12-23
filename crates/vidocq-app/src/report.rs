//! A report anyone can read: one web page that needs no other files and loads nothing.

use serde_json::Value;

use crate::{changes::Change, investigation, leads, phone_lookup, phone_page, results, sites};

pub struct Section {
    pub title: String,
    pub created: String,
    pub rows: Vec<Value>,
    pub checks: Vec<Value>,
    pub changes: Vec<Change>,
}

pub struct PhoneSection {
    pub report: phone_lookup::Report,
    pub note: String,
    /// Accounts in saved searches that contain the number.
    pub mentions: Vec<String>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn anchor(url: &str) -> String {
    let safe = escape(url);
    if url.starts_with("https://") || url.starts_with("http://") {
        format!("<a href=\"{safe}\" rel=\"noreferrer\">{safe}</a>")
    } else {
        safe
    }
}

const STYLE: &str = "body{font:16px/1.5 'Segoe UI',sans-serif;max-width:820px;margin:32px auto;\
padding:0 16px;color:#1c1c1c}h1{margin-bottom:0}h2{margin-top:40px;border-bottom:1px solid #bbb}\
.card{border:1px solid #bbb;border-radius:6px;padding:12px 16px;margin:12px 0;break-inside:avoid}\
.card h3{margin:0 0 6px}.card img{float:right;border-radius:6px}.soft{color:#5c5c5c;font-size:14px}\
.note{background:#fff6d6;padding:6px 10px;border-radius:4px}table{border-collapse:collapse;width:100%}\
td,th{text-align:left;padding:4px 10px 4px 0;border-bottom:1px solid #ddd;vertical-align:top}\
a,.code{overflow-wrap:anywhere}";

pub fn page(
    title: &str,
    notes: &str,
    made: &str,
    sections: &[Section],
    phones: &[PhoneSection],
) -> String {
    let mut out = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         img-src data:; style-src 'unsafe-inline'\"><title>{0}</title><style>{STYLE}</style>\
         </head><body><h1>{0}</h1><p class=\"soft\">Made with Vidocq {1} on {2}</p>\
         <p><b>How to read this:</b> \"Found\" means an account with that name exists on the site. \
         It does not prove who owns it.</p>",
        escape(title),
        env!("CARGO_PKG_VERSION"),
        escape(made)
    );
    if !notes.trim().is_empty() {
        out += &format!(
            "<p class=\"note\">{}</p>",
            escape(notes.trim()).replace('\n', "<br>")
        );
    }
    for section in sections {
        push_section(&mut out, section);
    }
    for phone in phones {
        push_phone(&mut out, phone);
    }
    out + "</body></html>"
}

fn push_section(out: &mut String, section: &Section) {
    // Notes and hints refer to other matches, so compute hints before leaving out hidden rows.
    let rows: Vec<_> = section
        .rows
        .iter()
        .filter(|row| row["removed"] != true)
        .cloned()
        .collect();
    let clues = leads::clues(&rows);
    let failed: Vec<_> = section
        .checks
        .iter()
        .filter(|check| investigation::unanswered(check))
        .collect();
    let absent = section
        .checks
        .iter()
        .filter(|check| check["outcome"] == "not_found")
        .count();
    *out += &format!(
        "<h2>Search: {}</h2><p class=\"soft\">Searched on {}</p><p><b>{} found</b> · \
         {} couldn't be checked · {absent} not there</p>",
        escape(&section.title),
        escape(&section.created),
        rows.len(),
        failed.len()
    );
    if !section.changes.is_empty() {
        *out += "<h3>What changed since the search before</h3><ul>";
        for change in &section.changes {
            *out += &format!("<li>{}</li>", escape(&change.text));
        }
        *out += "</ul>";
    }
    for (row, clues) in rows.iter().zip(clues) {
        push_match(out, row, &clues);
    }
    if !failed.is_empty() {
        *out += "<h3>Couldn't be checked</h3><p class=\"soft\">An account may still exist here.\
                 </p><table><tr><th>Site</th><th>Name</th><th>Why</th></tr>";
        for check in failed {
            *out += &format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                escape(text(check, "platform")),
                escape(text(check, "username")),
                escape(investigation::describe(check))
            );
        }
        *out += "</table>";
    }
}

fn push_phone(out: &mut String, phone: &PhoneSection) {
    let report = &phone.report;
    *out += &format!(
        "<h2>Phone number: {}</h2><p class=\"soft\">Looked up on {}</p>",
        escape(&report.facts.international),
        escape(&report.checked_at.replace('T', " ").replace('Z', " UTC"))
    );
    if !phone.note.trim().is_empty() {
        *out += &format!(
            "<p class=\"note\">{}</p>",
            escape(phone.note.trim()).replace('\n', "<br>")
        );
    }
    *out += "<div class=\"card\"><h3>Who has it</h3>";
    for owner in &report.owners {
        *out += &format!(
            "<p><b>{}</b> {}<br>{} ({})</p>",
            escape(&owner.name),
            escape(&owner.about),
            anchor(&owner.url),
            escape(&owner.source)
        );
    }
    for mention in &phone.mentions {
        *out += &format!(
            "<p><b>{}</b> has this number in the profile or in the notes.</p>",
            escape(mention)
        );
    }
    if report.owners.is_empty() && phone.mentions.is_empty() {
        *out += "<p>No owner was found.</p>";
    }
    *out +=
        "<p class=\"soft\">Numbers change hands. A listing can be out of date.</p></div><table>";
    for (label, value) in phone_page::rows(report) {
        *out += &format!("<tr><th>{label}</th><td>{}</td></tr>", escape(&value));
    }
    *out += "</table><p class=\"soft\">Place and phone company are where the number started. \
             People can move and keep their number.</p>";
    if let Some(complaints) = report.complaints.as_ref().filter(|sum| sum.count > 0) {
        *out += &format!(
            "<p><b>Spam complaints (United States):</b> {} Scammers can fake the number people \
             see, so the real owner may be innocent.</p>",
            escape(&phone_page::complaint_line(complaints))
        );
    }
    if !report.asked.is_empty() {
        *out += &format!("<p>Asked: {}.</p>", escape(&report.asked.join(", ")));
    }
    for (source, reason) in &report.failed {
        *out += &format!(
            "<p>Couldn't check {}: {}.</p>",
            escape(source),
            escape(reason)
        );
    }
}

fn push_match(out: &mut String, row: &Value, clues: &[String]) {
    let (profile, details) = (&row["profile"], &row["profile"]["details"]);
    *out += "<div class=\"card\">";
    let small = text(&profile["picture"], "small");
    if !small.is_empty()
        && small
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    {
        *out += &format!("<img alt=\"Profile picture\" src=\"data:image/jpeg;base64,{small}\">");
    }
    *out += &format!(
        "<h3>{} / {}</h3>{}",
        escape(sites::title(text(profile, "platform"))),
        escape(text(profile, "username")),
        anchor(text(profile, "url"))
    );
    for (key, label) in results::FACTS.into_iter().chain([("bio", "Bio")]) {
        let value = text(details, key);
        if !value.is_empty() {
            *out += &format!("<br><b>{label}:</b> {}", escape(value));
        }
    }
    let links: Vec<_> = details["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(anchor)
        .collect();
    if !links.is_empty() {
        *out += &format!("<br><b>Links:</b> {}", links.join(", "));
    }
    if !clues.is_empty() {
        *out += &format!(
            "<br><b>Hints (not proof):</b> {}",
            escape(&clues.join(" · "))
        );
    }
    if row["disputed_by"].is_array() {
        *out += "<br><b>Careful:</b> another search tool found no account here.";
    }
    let review = &row["review"];
    let label = results::label_name(text(review, "label"));
    let note = text(review, "note");
    if !note.is_empty() || !text(review, "label").is_empty() {
        *out += &format!(
            "<p class=\"note\"><b>{}</b> {}</p>",
            escape(label),
            escape(note)
        );
    }
    *out += "<p class=\"soft\">";
    for item in row["evidence"].as_array().into_iter().flatten() {
        *out += &format!(
            "Found by {} at {} UTC. ",
            results::engine_label(text(item, "engine")),
            escape(&text(item, "checked_at").replace('T', " ").replace('Z', ""))
        );
        let fingerprint = text(&item["proof"], "sha256");
        if !fingerprint.is_empty() {
            *out += &format!(
                "<br><span class=\"code\">Fingerprint of the saved copy (SHA-256): {}</span><br>",
                escape(fingerprint)
            );
        }
    }
    *out += "</p></div>";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::Kind;
    use serde_json::json;

    #[test]
    fn reports_escape_strangers_text_and_leave_out_hidden_matches() {
        let row = |username: &str, removed: bool| {
            json!({"profile":{"platform":"github","username":username,
                "url":format!("https://github.com/{username}"),
                "details":{"bio":"<script>alert(1)</script>","links":["https://example.org/?a=1&b=2"]},
                "picture":{"small":"\"><script>"}},
                "review":{"label":"likely","note":"same <b>hat</b>"},"removed":removed,
                "evidence":[{"engine":"native","checked_at":"2025-01-02T03:04:05Z",
                    "proof":{"sha256":"abc123"}}]})
        };
        let page = page(
            "Report",
            "line one\nline <two>",
            "today",
            &[Section {
                title: "fixture".into(),
                created: "2025-01-02".into(),
                rows: vec![row("shown", false), row("hidden", true)],
                checks: vec![
                    json!({"platform":"GitLab","username":"shown","outcome":"blocked"}),
                    json!({"platform":"Scratch","username":"shown","outcome":"not_found"}),
                ],
                changes: vec![Change {
                    kind: Kind::New,
                    text: "a & b".into(),
                }],
            }],
            &[PhoneSection {
                report: phone_lookup::Report {
                    facts: crate::phone::facts("202 555 0100", "US").unwrap(),
                    owners: vec![phone_lookup::Owner {
                        name: "<script>Bakery".into(),
                        url: "javascript:alert(1)".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                note: "shop & cafe".into(),
                mentions: Vec::new(),
            }],
        );
        assert!(!page.contains("<script"));
        assert!(!page.contains("hidden"));
        assert!(!page.contains("href=\"javascript"));
        for expected in [
            "GitHub / shown",
            "same &lt;b&gt;hat",
            "Probably them",
            "abc123",
            "1 found",
            "1 couldn't",
            "1 not there",
            "a &amp; b",
            "line one<br>line &lt;two&gt;",
            "2025-01-02 03:04:05 UTC",
            "&lt;script&gt;Bakery",
            "shop &amp; cafe",
            "Washington D.C.",
        ] {
            assert!(page.contains(expected), "{expected}");
        }
    }
}
