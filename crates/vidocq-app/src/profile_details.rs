//! Reads the public profile fields that accompany an already verified match.

use reqwest::Url;
use serde_json::Value;
use vidocq_core::ProfileDetails;

use crate::clock;

const TEXT_LIMIT: usize = 500;
const LINK_LIMIT: usize = 10;

/// Profile text is written by strangers: drop control and text-direction characters and bound it.
pub fn text(value: &str) -> Option<String> {
    let clean: String = value
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    let mut short: String = clean.chars().take(TEXT_LIMIT).collect();
    if short.len() < clean.len() {
        short.push('…');
    }
    Some(short)
}

fn string(value: &Value) -> Option<String> {
    value.as_str().and_then(text)
}

fn id(value: &Value) -> Option<String> {
    value
        .as_u64()
        .map(|id| id.to_string())
        .or_else(|| string(value))
}

/// Only web links are kept, because the results page makes them clickable.
fn link(value: &str) -> Option<Url> {
    let value = value.trim();
    if value.is_empty() || value.len() > 2_000 || value.contains(char::is_whitespace) {
        return None;
    }
    let url = if value.contains("://") {
        Url::parse(value)
    } else {
        Url::parse(&format!("https://{value}"))
    }
    .ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| host.contains('.'))
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn account_link(prefix: &str, value: &Value) -> Option<Url> {
    let handle = value.as_str()?.trim().trim_start_matches('@');
    (!handle.is_empty()
        && handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then(|| link(&format!("{prefix}{handle}")))
    .flatten()
}

fn plain(html: &str) -> Option<String> {
    let fragment = scraper::Html::parse_fragment(html);
    text(&fragment.root_element().text().collect::<Vec<_>>().join(" "))
}

fn html_links(html: &str) -> Vec<Url> {
    let selector = scraper::Selector::parse("a[href]").unwrap();
    scraper::Html::parse_fragment(html)
        .select(&selector)
        .filter_map(|anchor| anchor.value().attr("href").and_then(link))
        .collect()
}

/// ISO timestamps keep their date; platforms with another written format keep their own text.
fn joined(value: &Value) -> Option<String> {
    let value = string(value)?;
    match value.get(..10) {
        Some(date) if crate::account_evidence::valid_date(date) => Some(date.to_owned()),
        _ => Some(value),
    }
}

fn joined_unix(value: &Value) -> Option<String> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|seconds| (1..=32_503_680_000).contains(seconds))
        .map(clock::date)
}

fn finish(mut details: ProfileDetails) -> Option<ProfileDetails> {
    let mut unique = Vec::new();
    for url in details.links {
        if !unique.contains(&url) && unique.len() < LINK_LIMIT {
            unique.push(url);
        }
    }
    details.links = unique;
    (details != ProfileDetails::default()).then_some(details)
}

/// Fields from a structured API response. `platform` is the native engine's platform name.
pub fn from_json(platform: &str, body: &Value) -> Option<ProfileDetails> {
    let links = |values: &[&Value]| {
        values
            .iter()
            .filter_map(|value| value.as_str().and_then(link))
            .collect::<Vec<_>>()
    };
    let details = match platform {
        "GitHub" => ProfileDetails {
            account_id: id(&body["id"]),
            display_name: string(&body["name"]),
            bio: string(&body["bio"]),
            location: string(&body["location"]),
            joined: joined(&body["created_at"]),
            links: links(&[&body["blog"]])
                .into_iter()
                .chain(account_link("https://x.com/", &body["twitter_username"]))
                .collect(),
        },
        "GitLab" => ProfileDetails {
            account_id: id(&body[0]["id"]),
            display_name: string(&body[0]["name"]),
            ..Default::default()
        },
        "Hacker News" => {
            let about = body["about"].as_str().unwrap_or_default();
            ProfileDetails {
                bio: plain(about),
                joined: joined_unix(&body["created"]),
                links: html_links(about),
                ..Default::default()
            }
        }
        "Codeberg" | "Gitea" => ProfileDetails {
            account_id: id(&body["id"]),
            display_name: string(&body["full_name"]),
            bio: string(&body["description"]),
            location: string(&body["location"]),
            joined: joined(&body["created"]),
            links: links(&[&body["website"]]),
        },
        "DEV Community" => ProfileDetails {
            account_id: id(&body["id"]),
            display_name: string(&body["name"]),
            bio: string(&body["summary"]),
            location: string(&body["location"]),
            joined: joined(&body["joined_at"]),
            links: links(&[&body["website_url"]])
                .into_iter()
                .chain(account_link(
                    "https://github.com/",
                    &body["github_username"],
                ))
                .chain(account_link("https://x.com/", &body["twitter_username"]))
                .collect(),
        },
        "Wikipedia" => {
            let user = &body["query"]["users"][0];
            ProfileDetails {
                account_id: id(&user["userid"]),
                joined: joined(&user["registration"]),
                ..Default::default()
            }
        }
        "Bluesky" => ProfileDetails {
            account_id: id(&body["did"]),
            display_name: string(&body["displayName"]),
            bio: string(&body["description"]),
            joined: joined(&body["createdAt"]),
            ..Default::default()
        },
        "X" => {
            let user = &body["data"];
            ProfileDetails {
                account_id: id(&user["id"]),
                display_name: string(&user["name"]),
                bio: string(&user["description"]),
                location: string(&user["location"]),
                joined: joined(&user["created_at"]),
                links: links(&[&user["url"]]),
            }
        }
        "Last.fm" => ProfileDetails {
            display_name: string(&body["user"]["realname"]),
            location: string(&body["user"]["country"]).filter(|country| country != "None"),
            joined: joined_unix(&body["user"]["registered"]["unixtime"]),
            ..Default::default()
        },
        "Steam" => ProfileDetails {
            account_id: id(&body["response"]["steamid"]),
            ..Default::default()
        },
        _ => return None,
    };
    finish(details)
}

/// Fields from a public profile page.
pub fn from_html(platform: &str, html: &str) -> Option<ProfileDetails> {
    let document = scraper::Html::parse_document(html);
    if platform == "TikTok" {
        let selector =
            scraper::Selector::parse("script#__UNIVERSAL_DATA_FOR_REHYDRATION__").unwrap();
        let data: Value =
            serde_json::from_str(&document.select(&selector).next()?.inner_html()).ok()?;
        let user = &data["__DEFAULT_SCOPE__"]["webapp.user-detail"]["userInfo"]["user"];
        return finish(ProfileDetails {
            account_id: id(&user["id"]),
            display_name: string(&user["nickname"]),
            bio: string(&user["signature"]),
            joined: joined_unix(&user["createTime"]),
            links: user["bioLink"]["link"]
                .as_str()
                .and_then(link)
                .into_iter()
                .collect(),
            ..Default::default()
        });
    }
    let property = |name: &str| {
        let selector = scraper::Selector::parse("meta[property]").unwrap();
        document
            .select(&selector)
            .find(|item| item.value().attr("property") == Some(name))
            .and_then(|item| item.value().attr("content"))
            .map(str::to_owned)
    };
    let title = property("og:title").unwrap_or_default();
    // Page titles read "Name (@handle) • Instagram photos and videos", "Name - Twitch" and so on.
    let name = match platform {
        "Instagram" => title.split(" (@").next().filter(|name| *name != title),
        "Twitch" => title.strip_suffix(" - Twitch"),
        _ => Some(title.as_str()),
    };
    finish(ProfileDetails {
        display_name: name.and_then(text),
        // Instagram and Spotify descriptions are generated page text, not something the user wrote.
        bio: matches!(platform, "Twitch" | "VSCO")
            .then(|| property("og:description"))
            .flatten()
            .and_then(|value| text(&value)),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structured_profiles_keep_self_described_fields() {
        let details = from_json(
            "GitHub",
            &json!({"id":7,"login":"fixture","name":"Fixture Person","bio":"Line one\nline two",
                "location":"Nowhere","created_at":"2015-02-03T04:05:06Z","blog":"example.org",
                "twitter_username":"fixture_x","email":"private@example.org"}),
        )
        .unwrap();
        assert_eq!(details.account_id.as_deref(), Some("7"));
        assert_eq!(details.bio.as_deref(), Some("Line one line two"));
        assert_eq!(details.joined.as_deref(), Some("2015-02-03"));
        assert_eq!(
            details.links.iter().map(Url::as_str).collect::<Vec<_>>(),
            ["https://example.org/", "https://x.com/fixture_x"]
        );
        assert!(
            !serde_json::to_string(&details)
                .unwrap()
                .contains("private@")
        );

        let news = from_json(
            "Hacker News",
            &json!({"id":"fixture","created":951782400,
                "about":"Hi &amp; bye<p><a href=\"https:&#x2F;&#x2F;example.org&#x2F;me\">me</a>"}),
        )
        .unwrap();
        assert_eq!(news.bio.as_deref(), Some("Hi & bye me"));
        assert_eq!(news.joined.as_deref(), Some("2000-02-29"));
        assert_eq!(news.links[0].as_str(), "https://example.org/me");
    }

    #[test]
    fn untrusted_text_and_links_are_bounded() {
        assert_eq!(text("a\u{202e}b\u{0}c").as_deref(), Some("abc"));
        assert_eq!(text(" \n "), None);
        assert_eq!(text(&"é".repeat(900)).unwrap().chars().count(), 501);
        for unsafe_link in [
            "javascript://example.org/%0aalert(1)",
            "file:///c:/windows",
            "https://user:pass@example.org",
            "not a link",
            "localhost",
        ] {
            assert_eq!(link(unsafe_link), None, "{unsafe_link}");
        }
        assert!(from_json("GitHub", &json!({"blog":"","name":null})).is_none());
    }

    #[test]
    fn page_metadata_yields_names_without_generated_text() {
        let details = from_html(
            "Instagram",
            r#"<meta property="og:title" content="Fixture Person (@fixture) • Instagram photos"><meta property="og:description" content="10 Followers">"#,
        )
        .unwrap();
        assert_eq!(details.display_name.as_deref(), Some("Fixture Person"));
        assert_eq!(details.bio, None);
        let details = from_html(
            "TikTok",
            r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">{"__DEFAULT_SCOPE__":{"webapp.user-detail":{"userInfo":{"user":{"id":"9","nickname":"Fix","signature":"Hello","bioLink":{"link":"example.org"}}}}}}</script>"#,
        )
        .unwrap();
        assert_eq!(details.bio.as_deref(), Some("Hello"));
        assert_eq!(details.links.len(), 1);
    }
}
