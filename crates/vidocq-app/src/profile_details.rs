//! Reads the public profile fields that accompany an already verified match.

use reqwest::Url;
use serde_json::Value;
use vidocq_core::ProfileDetails;

use crate::{
    clock,
    sites::{JoinedFormat, Kind, Site},
};

const TEXT_LIMIT: usize = 500;
/// No profile has more of anything. A larger number is an ID or a mistake.
const COUNT_LIMIT: u64 = 10_000_000_000;
/// The numbers of a profile and what they are called on screen.
pub const COUNTS: [(&str, &str); 4] = [
    ("followers", "Followers"),
    ("following", "Following"),
    ("posts", "Posts"),
    ("likes", "Likes"),
];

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

/// A number that a profile shows. Some sites write it as text.
fn count(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|count| *count <= COUNT_LIMIT)
}

/// Only web links are kept, because the results page makes them clickable.
pub fn link(value: &str) -> Option<Url> {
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
        && url.host_str().is_some_and(|host| {
            host.rsplit_once('.')
                .is_some_and(|(_, end)| end.len() > 1 && !end.bytes().all(|b| b.is_ascii_digit()))
        })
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

/// The text of a piece of markup, at full length.
pub fn plain_text(html: &str) -> String {
    let fragment = scraper::Html::parse_fragment(html);
    fragment.root_element().text().collect()
}

fn plain(html: &str) -> Option<String> {
    // Only block tags separate words; inline tags can split one word or address.
    let spaced = html.replace("<p", " <p").replace("<br", " <br");
    let shown = plain_text(&spaced);
    // Wattpad escapes its markup twice.
    if shown.contains("</") && shown.len() < html.len() {
        return plain(&shown);
    }
    text(&shown)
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

fn joined_unix(value: &Value, per_second: i64) -> Option<String> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|time| time as i64))
        .or_else(|| value.as_str()?.parse().ok())
        .map(|time| time / per_second)
        .filter(|seconds| (1..=32_503_680_000).contains(seconds))
        .map(clock::date)
}

fn finish(mut details: ProfileDetails) -> Option<ProfileDetails> {
    let mut unique = Vec::new();
    for url in details.links {
        if !unique.contains(&url) {
            unique.push(url);
        }
    }
    details.links = unique;
    (details != ProfileDetails::default()).then_some(details)
}

/// A field of the feed itself, not of something published in it.
pub fn feed_field(feed: &str, name: &str) -> Option<String> {
    let head = feed.split("<item").next()?;
    let (_, rest) = head.split_once(&format!("<{name}>"))?;
    let value = rest.split_once(&format!("</{name}>"))?.0.trim();
    let value = value
        .strip_prefix("<![CDATA[")
        .and_then(|value| value.strip_suffix("]]>"))
        .unwrap_or(value);
    plain(value)
}

/// The address of the profile picture, unless it is a site's stand-in image.
pub fn picture(site: &Site, body: &str) -> Option<Url> {
    let address = if site.kind == Kind::Feed {
        feed_field(body, "url")?
    } else if site.html() {
        let tiktok = regex::Regex::new(r#""avatarLarger":("[^"]+")"#).unwrap();
        match tiktok.captures(body) {
            Some(found) if site.name == "TikTok" => serde_json::from_str(&found[1]).ok()?,
            _ => {
                let selector = scraper::Selector::parse(r#"meta[property="og:image"]"#).unwrap();
                scraper::Html::parse_document(body)
                    .select(&selector)
                    .next()?
                    .value()
                    .attr("content")?
                    .to_owned()
            }
        }
    } else if site.details.picture.is_empty() {
        return None;
    } else {
        serde_json::from_str::<Value>(body)
            .ok()?
            .pointer(&site.details.picture)?
            .as_str()?
            .to_owned()
    };
    let url = link(&address)?;
    let path = url.path().to_lowercase();
    let stand_in = [
        "missing",
        "default",
        "no-title",
        "no-avatar",
        "noavatar",
        "pplogo",
    ]
    .iter()
    .any(|word| path.contains(word));
    (url.scheme() == "https" && !stand_in).then_some(url)
}

/// Every value a path reaches; a `*` step visits each list item.
fn values<'a>(body: &'a Value, path: &str) -> Vec<&'a Value> {
    match path.split_once("/*") {
        None => body.pointer(path).into_iter().collect(),
        Some((list, rest)) => body
            .pointer(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|item| values(item, rest))
            .collect(),
    }
}

/// Fields from a structured API response, found where the site list says they are.
pub fn from_json(site: &Site, body: &Value) -> Option<ProfileDetails> {
    let paths = &site.details;
    let at = |path: &str| {
        (!path.is_empty())
            .then(|| body.pointer(path))
            .flatten()
            .unwrap_or(&Value::Null)
    };
    let joined_text = |paths: &[String], separator: &str| {
        let parts: Vec<_> = paths.iter().filter_map(|path| string(at(path))).collect();
        (!parts.is_empty()).then(|| parts.join(separator))
    };
    let mut links = Vec::new();
    for value in paths.links.iter().flat_map(|path| values(body, path)) {
        let Some(value) = value.as_str() else {
            continue;
        };
        if value.contains('<') {
            links.extend(html_links(value));
        } else {
            // Some profiles keep several addresses in one text field.
            let words: Vec<_> = value.split_whitespace().collect();
            links.extend(
                words
                    .iter()
                    // In running text only a written-out address is certainly a link.
                    .filter(|word| words.len() == 1 || word.contains("://"))
                    .filter_map(|word| link(word)),
            );
        }
    }
    for (prefix, path) in &paths.handles {
        links.extend(account_link(prefix, at(path)));
    }
    let bio = at(&paths.bio);
    finish(ProfileDetails {
        account_id: site.id.as_ref().and_then(|field| id(at(&field.path))),
        display_name: joined_text(&paths.name, " "),
        bio: if paths.html {
            bio.as_str().and_then(plain)
        } else {
            string(bio)
        },
        // Last.fm writes "None" when no country is set.
        location: joined_text(&paths.location, ", ").filter(|place| place != "None"),
        email: string(at("/email")).filter(|email| email.contains('@')),
        joined: match paths.joined_format {
            JoinedFormat::Text => joined(at(&paths.joined)),
            JoinedFormat::Unix => joined_unix(at(&paths.joined), 1),
            JoinedFormat::UnixMs => joined_unix(at(&paths.joined), 1_000),
        },
        links,
        found_links: Vec::new(),
        followers: count(at(&paths.counts.followers)),
        following: count(at(&paths.counts.following)),
        posts: count(at(&paths.counts.posts)),
        likes: count(at(&paths.counts.likes)),
        private: None,
    })
}

/// Fields from a public profile page.
pub fn from_html(platform: &str, html: &str) -> Option<ProfileDetails> {
    if matches!(platform, "Medium" | "Letterboxd") {
        let title = feed_field(html, "title")?;
        let name = match platform {
            "Medium" => title
                .strip_prefix("Stories by ")
                .and_then(|name| name.strip_suffix(" on Medium")),
            _ => title.strip_prefix("Letterboxd - "),
        };
        return finish(ProfileDetails {
            display_name: name.and_then(text),
            ..Default::default()
        });
    }
    let document = scraper::Html::parse_document(html);
    if platform == "Linktree" {
        let selector = scraper::Selector::parse("script#__NEXT_DATA__").unwrap();
        let data: Value =
            serde_json::from_str(&document.select(&selector).next()?.inner_html()).ok()?;
        let page = &data["props"]["pageProps"];
        return finish(ProfileDetails {
            account_id: id(&page["account"]["id"]),
            display_name: string(&page["account"]["pageTitle"]),
            bio: string(&page["account"]["description"]),
            links: [&page["socialLinks"], &page["links"]]
                .into_iter()
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(|item| item["url"].as_str().and_then(link))
                .collect(),
            ..Default::default()
        });
    }
    if platform == "TikTok" {
        let selector =
            scraper::Selector::parse("script#__UNIVERSAL_DATA_FOR_REHYDRATION__").unwrap();
        let data: Value =
            serde_json::from_str(&document.select(&selector).next()?.inner_html()).ok()?;
        let info = &data["__DEFAULT_SCOPE__"]["webapp.user-detail"]["userInfo"];
        let user = &info["user"];
        return finish(ProfileDetails {
            account_id: id(&user["id"]),
            display_name: string(&user["nickname"]),
            bio: string(&user["signature"]),
            joined: joined_unix(&user["createTime"], 1),
            links: user["bioLink"]["link"]
                .as_str()
                .and_then(link)
                .into_iter()
                .collect(),
            followers: count(&info["stats"]["followerCount"]),
            private: user["privateAccount"].as_bool(),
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
        "Threads" => title.split(" (@").next().filter(|name| *name != title),
        "Pinterest" => title.rsplit_once(" (").map(|(name, _)| name),
        "Venmo" => title.rsplit_once(" | @").map(|(name, _)| name),
        "Snapchat" => title.strip_suffix(" on Snapchat"),
        "LinkedIn" => title.strip_suffix(" | LinkedIn"),
        "PayPal.Me" => title
            .strip_prefix("Pay ")
            .and_then(|name| name.strip_suffix(" using PayPal.Me")),
        "Tinder" => title.split(" (@").next().filter(|name| *name != title),
        "OK.ru" => title.strip_suffix(" | OK.RU"),
        "Zomato" => title.strip_suffix(" | Zomato"),
        "Neocities" => title.strip_prefix("Neocities - "),
        "Bio Site" => title.strip_suffix(" — Bio Sites"),
        "Peerlist" => title.strip_suffix(" • Peerlist"),
        "Codementor" => title.rsplit_once(" - ").map(|(name, _)| name),
        // Every page has the same title.
        "LINE" => None,
        "Twitch" => title.strip_suffix(" - Twitch"),
        "YouTube" => title.strip_suffix(" - YouTube").or(Some(title.as_str())),
        _ => Some(title.as_str()),
    };
    finish(ProfileDetails {
        display_name: name.and_then(text),
        // Instagram and Spotify descriptions are generated page text, not something the user wrote.
        bio: matches!(platform, "Telegram" | "Twitch" | "VSCO" | "YouTube")
            .then(|| property("og:description"))
            .flatten()
            .and_then(|value| text(&value)),
        links: if matches!(platform, "Bio Site" | "Bio Link") {
            html_links(html)
        } else {
            Vec::new()
        },
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::find;
    use serde_json::json;

    #[test]
    fn structured_profiles_keep_self_described_fields() {
        let details = from_json(
            find("GitHub").unwrap(),
            &json!({"id":7,"login":"fixture","name":"Fixture Person","bio":"Line one\nline two",
                "location":"Nowhere","created_at":"2015-02-03T04:05:06Z","blog":"example.org",
                "twitter_username":"fixture_x","email":"fixture@example.org"}),
        )
        .unwrap();
        assert_eq!(details.account_id.as_deref(), Some("7"));
        assert_eq!(details.bio.as_deref(), Some("Line one line two"));
        assert_eq!(details.joined.as_deref(), Some("2015-02-03"));
        assert_eq!(
            details.links.iter().map(Url::as_str).collect::<Vec<_>>(),
            ["https://example.org/", "https://x.com/fixture_x"]
        );
        assert_eq!(details.email.as_deref(), Some("fixture@example.org"));

        let news = from_json(
            find("Hacker News").unwrap(),
            &json!({"id":"fixture","created":951782400,
                "about":"Hi &amp; bye<p><a href=\"https:&#x2F;&#x2F;example.org&#x2F;me\">me</a>"}),
        )
        .unwrap();
        assert_eq!(news.bio.as_deref(), Some("Hi & bye me"));
        assert_eq!(news.joined.as_deref(), Some("2000-02-29"));
        assert_eq!(news.links[0].as_str(), "https://example.org/me");
    }

    #[test]
    fn listed_paths_reach_lists_and_joined_fields() {
        let keybase = from_json(
            find("Keybase").unwrap(),
            &json!({"them":[{"id":"a1","basics":{"ctime":951782400},"proofs_summary":{"all":[
                {"service_url":"https://twitter.com/fixture"},{"service_url":"https://github.com/fixture"}]}}]}),
        )
        .unwrap();
        assert_eq!(keybase.links.len(), 2);
        assert_eq!(keybase.joined.as_deref(), Some("2000-02-29"));
        let codeforces = from_json(
            find("Codeforces").unwrap(),
            &json!({"result":[{"firstName":"Fix","lastName":"Ture","country":"Nowhere"}]}),
        )
        .unwrap();
        assert_eq!(codeforces.display_name.as_deref(), Some("Fix Ture"));
        assert_eq!(codeforces.location.as_deref(), Some("Nowhere"));
        let mastodon = from_json(
            find("Mastodon (fosstodon.org)").unwrap(),
            &json!({"fields":[{"value":"<a href=\"https://example.org/me\">me</a>"},{"value":"she/her"}]}),
        )
        .unwrap();
        assert_eq!(mastodon.links.len(), 1);
    }

    #[test]
    fn public_numbers_are_read_where_the_site_list_says() {
        let read = |site, body| from_json(find(site).unwrap(), &body);
        let github = read(
            "GitHub",
            json!({"followers":3512,"following":" 750 ","public_repos":0}),
        )
        .unwrap();
        assert_eq!(github.followers, Some(3_512));
        assert_eq!(github.following, Some(750));
        assert_eq!(github.posts, Some(0));
        assert_eq!(github.likes, None);

        let bluesky = read(
            "Bluesky",
            json!({"followersCount":3,"followsCount":2,"postsCount":1}),
        )
        .unwrap();
        assert_eq!(
            (bluesky.followers, bluesky.following, bluesky.posts),
            (Some(3), Some(2), Some(1))
        );
        let wattpad = read("Wattpad", json!({"votesReceived":9})).unwrap();
        assert_eq!(wattpad.likes, Some(9));
        // A site without count paths ignores numbers.
        assert!(read("GitLab", json!([{"followers":5}])).is_none());
    }

    #[test]
    fn unusable_numbers_are_left_out() {
        for value in [
            json!(null),
            json!(-1),
            json!(1.5),
            json!(true),
            json!([1]),
            json!(""),
            json!("-1"),
            json!("3,512"),
            json!("12K"),
            json!(10_000_000_001_u64),
            json!("99999999999999999999999"),
        ] {
            assert_eq!(count(&value), None, "{value}");
        }
        assert_eq!(count(&json!(10_000_000_000_u64)), Some(10_000_000_000));
    }

    #[test]
    fn details_saved_without_numbers_load_and_stay_the_same() {
        let old = json!({"account_id":"7","bio":"hello"});
        let details: ProfileDetails = serde_json::from_value(old.clone()).unwrap();
        assert_eq!((details.followers, details.posts), (None, None));
        assert_eq!(serde_json::to_value(details).unwrap(), old);
    }

    #[test]
    fn markup_does_not_split_words() {
        assert_eq!(
            plain("<p>See <span>https://</span><span>example.org</span></p><p>Bye</p>").as_deref(),
            Some("See https://example.org Bye")
        );
        assert_eq!(
            plain("&lt;b&gt;Hello&lt;/b&gt; there").as_deref(),
            Some("Hello there")
        );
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
            "N.A.",
            "http://192.168.0.1/admin",
        ] {
            assert_eq!(link(unsafe_link), None, "{unsafe_link}");
        }
        assert!(from_json(find("GitHub").unwrap(), &json!({"blog":"","name":null})).is_none());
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
            r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">{"__DEFAULT_SCOPE__":{"webapp.user-detail":{"userInfo":{"user":{"id":"9","nickname":"Fix","signature":"Hello","bioLink":{"link":"example.org"},"privateAccount":true},"stats":{"followerCount":12}}}}}</script>"#,
        )
        .unwrap();
        assert_eq!((details.private, details.followers), (Some(true), Some(12)));
        assert_eq!(details.bio.as_deref(), Some("Hello"));
        assert_eq!(details.links.len(), 1);
        let anchors: String = (0..12)
            .map(|n| format!(r#"<a href="https://x.com/fixture{n}">X</a>"#))
            .collect();
        let details = from_html(
            "Bio Site",
            &format!(
                r##"<a href="#main">Skip</a><a href="mailto:a@example.org">Mail</a>{anchors}"##
            ),
        )
        .unwrap();
        assert_eq!(details.links.len(), 12);
    }
}
