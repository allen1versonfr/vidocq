//! A report anyone can read: one web page that needs no other files and loads nothing.

use serde_json::Value;

use crate::{
    changes::Change, investigation, leads, results, sites, sources::Listing, username_web::Pages,
    web::Hit,
};

pub struct Section {
    pub title: String,
    pub created: String,
    pub rows: Vec<Value>,
    pub checks: Vec<Value>,
    pub changes: Vec<Change>,
    pub web: Pages,
}

/// One phone number or address.
pub struct LookupSection {
    pub title: String,
    pub checked_at: String,
    pub note: String,
    /// Accounts in saved searches that contain it.
    pub mentions: Vec<String>,
    pub rows: Vec<(&'static str, String)>,
    pub remarks: Vec<String>,
    pub listing: Listing,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn anchor(url: &str) -> String {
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
    lookups: &[LookupSection],
) -> String {
    let mut out = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         img-src data:; style-src 'unsafe-inline'\"><title>{0}</title><style>{STYLE}</style>\
         </head><body><h1>{0}</h1><p class=\"soft\">Made with Vidocq {1} on {2}</p>\
         <p><b>How to read this:</b> \"Found\" means a site or page shows it, such as an account \
         with that name. It does not prove who owns it. \"Confirmed\" means another matched \
         account links to it or names it. \"Inferred\" is a guess.</p>",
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
    for lookup in lookups {
        push_lookup(&mut out, lookup);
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
    let ties = leads::ties(&rows);
    let trust = leads::trust(&rows);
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
            *out += &format!("<li>{} <i>Found</i></li>", escape(&change.text));
        }
        *out += "</ul>";
    }
    for (index, row) in rows.iter().enumerate() {
        push_match(out, row, trust[index], ties.sign(index), &ties.clues(index));
    }
    if !section.web.hits.is_empty() {
        *out += "<h3>On the web</h3><p class=\"soft\">Pages found for the username. It can be \
                 somebody else with the same one.</p>";
        push_hits(out, &section.web.hits);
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

/// First the pages that clearly show what was looked up, then the others.
fn push_hits(out: &mut String, hits: &[Hit]) {
    for exact in [true, false] {
        let mut list = hits.iter().filter(|hit| hit.exact == exact).peekable();
        if !exact && list.peek().is_some() {
            *out += "<h3>Other pages, maybe about something else</h3>";
        }
        for hit in list {
            *out += &format!(
                "<p><i>{}</i> <b>{}</b> {}<br>{} (web page)</p>",
                leads::Trust::of_hit(hit.exact).word(),
                escape(&hit.title),
                escape(&hit.text),
                anchor(&hit.url)
            );
        }
    }
}

fn push_lookup(out: &mut String, lookup: &LookupSection) {
    let listing = &lookup.listing;
    *out += &format!(
        "<h2>{}</h2><p class=\"soft\">Looked up on {}</p>",
        escape(&lookup.title),
        escape(&lookup.checked_at.replace('T', " ").replace('Z', " UTC"))
    );
    if !lookup.note.trim().is_empty() {
        *out += &format!(
            "<p class=\"note\">{}</p>",
            escape(lookup.note.trim()).replace('\n', "<br>")
        );
    }
    *out += "<div class=\"card\"><h3>What public sources say</h3>";
    for owner in &listing.owners {
        *out += &format!(
            "<p><i>Found</i> <b>{}</b> {}<br>{} ({})</p>",
            escape(&owner.name),
            escape(&owner.about),
            anchor(&owner.url),
            escape(&owner.source)
        );
    }
    for mention in &lookup.mentions {
        *out += &format!(
            "<p><i>Found</i> <b>{}</b> mentions this in the profile or in the notes.</p>",
            escape(mention)
        );
    }
    push_hits(out, &listing.web);
    if listing.owners.is_empty()
        && lookup.mentions.is_empty()
        && !listing.web.iter().any(|hit| hit.exact)
    {
        *out += "<p>Nobody was found.</p>";
    }
    *out += "<p class=\"soft\">A listing can be out of date.</p></div><table>";
    for (label, value) in &lookup.rows {
        *out += &format!(
            "<tr><th>{label}</th><td>{}</td><td><i>Inferred</i></td></tr>",
            escape(value)
        );
    }
    *out += "</table>";
    for remark in &lookup.remarks {
        *out += &format!("<p class=\"soft\">{}</p>", escape(remark));
    }
    if !listing.asked.is_empty() {
        *out += &format!("<p>Asked: {}.</p>", escape(&listing.asked.join(", ")));
    }
    for source in &listing.cut {
        *out += &format!(
            "<p>{} has more names than are shown here.</p>",
            escape(source)
        );
    }
    for (source, reason) in &listing.failed {
        *out += &format!(
            "<p>Couldn't check {}: {}.</p>",
            escape(source),
            escape(reason)
        );
    }
}

fn push_match(
    out: &mut String,
    row: &Value,
    trust: leads::Trust,
    sign: leads::Sign,
    clues: &[String],
) {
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
        "<h3>{} / {}</h3><b>{}</b><br>{}",
        escape(sites::title(text(profile, "platform"))),
        escape(text(profile, "username")),
        trust.label(),
        anchor(text(profile, "url"))
    );
    let bio = ("Bio", text(details, "bio").to_owned());
    let word = trust.word();
    for (label, value) in results::facts(details).into_iter().chain([bio]) {
        if !value.is_empty() {
            *out += &format!("<br><b>{label}:</b> {} <i>{word}</i>", escape(&value));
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
        *out += &format!("<br><b>Links:</b> {} <i>{word}</i>", links.join(", "));
    }
    for (source, links) in results::found_links(details) {
        let links: Vec<_> = links.into_iter().map(anchor).collect();
        *out += &format!(
            "<br><b>Links on</b> {}: {} <i>{word}</i>",
            anchor(source),
            links.join(", ")
        );
    }
    if !clues.is_empty() {
        *out += &format!(
            "<br><b>Same person as another account here?</b> {} (a hint, not proof): {} <i>Inferred</i>",
            if sign == leads::Sign::Strong {
                "Strong sign"
            } else {
                "Weak sign"
            },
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
                "details":{"bio":"<script>alert(1)</script>","links":["https://example.org/?a=1&b=2"],
                    "found_links":[{"url":"https://x.com/fixture","source":"https://github.com/fixture/page"}]},
                "picture":{"small":"\"><script>"}},
                "review":{"label":"likely","note":"same <b>hat</b>"},"removed":removed,
                "evidence":[{"engine":"native","checked_at":"2025-01-02T03:04:05Z",
                    "proof":{"sha256":"abc123"}}]})
        };
        let mut linked = row("linked", false);
        linked["discovery_method"] = json!("linked_profile");
        let page = page(
            "Report",
            "line one\nline <two>",
            "today",
            &[Section {
                title: "fixture".into(),
                created: "2025-01-02".into(),
                rows: vec![row("shown", false), row("hidden", true), linked],
                checks: vec![
                    json!({"platform":"GitLab","username":"shown","outcome":"blocked"}),
                    json!({"platform":"Scratch","username":"shown","outcome":"not_found"}),
                ],
                changes: vec![Change {
                    kind: Kind::New,
                    text: "a & b".into(),
                }],
                web: Pages {
                    hits: vec![
                        Hit {
                            title: "<script>Forum".into(),
                            url: "https://example.org/forum".into(),
                            exact: true,
                            ..Hit::default()
                        },
                        Hit {
                            title: "Less certain page".into(),
                            ..Hit::default()
                        },
                    ],
                    ..Pages::default()
                },
            }],
            &[LookupSection {
                title: "Phone number: +1 202-555-0100".into(),
                checked_at: "2025-01-02T03:04:05Z".into(),
                note: "shop & cafe".into(),
                mentions: Vec::new(),
                rows: vec![("Place", "Washington D.C.".into())],
                remarks: Vec::new(),
                listing: Listing {
                    owners: vec![crate::sources::Owner {
                        name: "<script>Bakery".into(),
                        url: "javascript:alert(1)".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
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
            "2 found",
            "Found by username",
            "Confirmed by a link from another account",
            "1 couldn't",
            "1 not there",
            "a &amp; b",
            "line one<br>line &lt;two&gt;",
            "2025-01-02 03:04:05 UTC",
            "&lt;script&gt;Bakery",
            "shop &amp; cafe",
            "Washington D.C.",
            "&lt;script&gt;Forum",
            "Less certain page",
            "https://github.com/fixture/page",
            "https://x.com/fixture",
            "&lt;/script&gt; <i>Found</i>",
            "&lt;/script&gt; <i>Confirmed</i>",
            "a &amp; b <i>Found</i>",
            "<i>Found</i> <b>&lt;script&gt;Forum",
            "<i>Inferred</i> <b>Less certain page",
            "<i>Found</i> <b>&lt;script&gt;Bakery",
            "Washington D.C.</td><td><i>Inferred</i>",
        ] {
            assert!(page.contains(expected), "{expected}");
        }
    }
}
