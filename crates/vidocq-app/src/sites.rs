//! The native engine's site list. Sites are described in `sites.json`; adding one with a
//! structured API usually needs no code.

use std::{borrow::Borrow, collections::BTreeMap, sync::LazyLock};

use regex::Regex;
use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Json,
    Instagram,
    Tiktok,
    OpenGraph,
    Youtube,
    Telegram,
    /// The feed of what an account publishes.
    Feed,
    /// A page that names its account in `page_name`.
    Page,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IdFormat {
    /// A positive JSON number.
    Number,
    Digits,
    Did,
    Steam,
    /// Any nonempty string.
    Text,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Id {
    pub path: String,
    format: IdFormat,
}

/// A condition on one value of the response. Paths are JSON pointers.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    path: String,
    #[serde(default)]
    exists: bool,
    /// Null, an empty list or an empty object.
    #[serde(default)]
    empty: bool,
    #[serde(default)]
    equals: Vec<Value>,
    contains: Option<String>,
}

impl Condition {
    fn holds(&self, body: &Value) -> bool {
        let Some(value) = body.pointer(&self.path) else {
            return false;
        };
        let is_empty = value.is_null()
            || value.as_array().is_some_and(Vec::is_empty)
            || value.as_object().is_some_and(serde_json::Map::is_empty);
        (self.exists || self.empty || !self.equals.is_empty() || self.contains.is_some())
            && (!self.empty || is_empty)
            && (self.equals.is_empty()
                || self
                    .equals
                    .iter()
                    .any(|expected| match (expected.as_str(), value.as_str()) {
                        (Some(expected), Some(value)) => expected.eq_ignore_ascii_case(value),
                        _ => expected == value,
                    }))
            && self.contains.as_ref().is_none_or(|part| {
                value
                    .as_str()
                    .is_some_and(|value| value.to_lowercase().contains(part))
            })
    }
}

/// An outcome the site states explicitly, checked before looking for a profile.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    #[serde(default = "ok")]
    status: u16,
    when: Vec<Condition>,
    outcome: String,
}

fn ok() -> u16 {
    200
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Send {
    Bearer,
    Query,
    Header,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub env: String,
    pub send: Send,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinedFormat {
    #[default]
    Text,
    Unix,
    UnixMs,
}

/// Where the public numbers of a profile are. An empty path is not read.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CountPaths {
    pub followers: String,
    pub following: String,
    /// What the account published: posts, videos, repositories and so on.
    pub posts: String,
    /// Likes the account received, not the ones it gave.
    pub likes: String,
}

/// Where the public profile fields are. `*` in a link path visits every list item.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DetailPaths {
    pub name: Vec<String>,
    pub bio: String,
    /// The bio is HTML rather than plain text.
    pub html: bool,
    pub location: Vec<String>,
    pub joined: String,
    pub joined_format: JoinedFormat,
    pub links: Vec<String>,
    pub picture: String,
    /// Address prefix to the path of a bare username on that site.
    pub handles: BTreeMap<String, String>,
    pub counts: CountPaths,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub name: String,
    #[serde(default)]
    pub kind: Kind,
    /// Also offered by the supplemental engine.
    #[serde(default)]
    pub supplemental: bool,
    request: String,
    /// Sent as JSON where the site only answers posted questions.
    post: Option<String>,
    profile: String,
    /// Other addresses of the same profile.
    #[serde(default)]
    aliases: Vec<String>,
    username: Option<String>,
    /// Completes a bare name where the site needs a longer handle.
    #[serde(default)]
    default_suffix: String,
    /// A public account expected to exist, used to test the site.
    pub known: String,
    #[serde(default)]
    pub case_sensitive: bool,
    /// The site only finds names written in small letters.
    #[serde(default)]
    lowercase: bool,
    /// Status codes that mean the account does not exist.
    #[serde(default)]
    pub missing_status: Vec<u16>,
    /// Status codes this site uses to turn visitors away.
    #[serde(default)]
    pub refused_status: Vec<u16>,
    /// Text on an ordinary page that says this account does not exist.
    missing_text: Option<String>,
    /// The structured answer can also be read in a browser window.
    #[serde(default)]
    window: bool,
    #[serde(default = "body_limit")]
    body_limit_kb: u64,
    /// Media types accepted in addition to the usual one.
    #[serde(default)]
    pub media: Vec<String>,
    /// Optional fields, kept out of `request` so saved captures stay valid.
    #[serde(default)]
    pub detail_query: Vec<(String, String)>,
    pub credential: Option<Credential>,
    #[serde(default)]
    rules: Vec<Rule>,
    #[serde(default)]
    require: Vec<Condition>,
    /// A list that must hold exactly one entry.
    single: Option<String>,
    identity: Option<String>,
    pub id: Option<Id>,
    /// A returned address that must be this profile's.
    profile_url: Option<String>,
    /// Accepted `og:type` values of a profile page.
    #[serde(default = "profile_type")]
    pub page_type: Vec<String>,
    /// Page metadata that must name the account.
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub details: DetailPaths,
    /// Addresses of the photos on a profile page, for sites whose photos can be saved.
    pub photos: Option<String>,
    /// Captures the account a page belongs to.
    page_name: Option<String>,
    #[serde(skip)]
    username_pattern: Option<Regex>,
    #[serde(skip)]
    page_name_pattern: Option<Regex>,
}

fn profile_type() -> Vec<String> {
    vec!["profile".into()]
}

fn body_limit() -> u64 {
    256
}

static SITES: LazyLock<Vec<Site>> =
    LazyLock::new(|| parse(include_str!("sites.json")).expect("bundled site list"));

fn parse(text: &str) -> Result<Vec<Site>, String> {
    let mut sites: Vec<Site> = serde_json::from_str(text).map_err(|error| error.to_string())?;
    for site in &mut sites {
        site.username_pattern = site
            .username
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(|error| error.to_string())?;
        site.page_name_pattern = site
            .page_name
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(|error| error.to_string())?;
    }
    Ok(sites)
}

pub fn all() -> &'static [Site] {
    &SITES
}

pub fn find(name: &str) -> Option<&'static Site> {
    SITES
        .iter()
        .find(|site| site.name.eq_ignore_ascii_case(name))
}

impl Site {
    /// Usernames are restricted to URL-safe characters by `valid`.
    pub fn endpoint(&self, username: &str) -> Url {
        let username = if self.lowercase {
            &username.to_ascii_lowercase()
        } else {
            username
        };
        Url::parse(&self.request.replace("{}", username)).expect("site request address")
    }

    pub fn question(&self, username: &str) -> Option<String> {
        self.post.as_ref().map(|body| body.replace("{}", username))
    }

    /// Whether the page names this account and no other.
    pub fn page_names(&self, username: &str, page: &str) -> bool {
        self.page_name_pattern.as_ref().is_some_and(|pattern| {
            let mut names = pattern.captures_iter(page).map(|found| {
                found
                    .get(1)
                    .is_some_and(|name| self.same_name(name.as_str(), username))
            });
            names.next() == Some(true) && names.all(|same| same)
        })
    }

    /// The request address for records, also for names that were never requested.
    pub fn endpoint_text(&self, username: &str) -> String {
        if self.valid(username) {
            self.endpoint(username).into()
        } else {
            self.request.clone()
        }
    }

    pub fn profile(&self, username: &str) -> String {
        self.profile.replace("{}", username)
    }

    pub fn addresses(&self, username: &str) -> Vec<Url> {
        std::iter::once(&self.profile)
            .chain(&self.aliases)
            .filter_map(|address| Url::parse(&address.replace("{}", username)).ok())
            .collect()
    }

    pub fn html(&self) -> bool {
        self.kind != Kind::Json
    }

    /// Whether a visit in a browser window can be read.
    pub fn windowed(&self) -> bool {
        self.window || (self.html() && self.kind != Kind::Feed)
    }

    pub fn says_missing(&self, username: &str, page: &str) -> bool {
        self.missing_text
            .as_ref()
            .is_some_and(|text| page.contains(&text.replace("{}", username)))
    }

    pub fn body_limit(&self) -> u64 {
        self.body_limit_kb * 1024
    }

    /// The handle the site expects: "name" becomes "name.bsky.social" on Bluesky.
    pub fn full_name(&self, name: &str) -> String {
        if name.is_empty() || name.contains('.') {
            name.to_owned()
        } else {
            format!("{name}{}", self.default_suffix)
        }
    }

    pub fn valid(&self, username: &str) -> bool {
        !matches!(username, "" | "." | "..")
            && username.len() <= 100
            && username
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            && self
                .username_pattern
                .as_ref()
                .is_none_or(|pattern| pattern.is_match(username))
    }

    pub fn same_name(&self, returned: &str, username: &str) -> bool {
        if self.case_sensitive {
            returned == username
        } else {
            returned.eq_ignore_ascii_case(username)
        }
    }

    /// Whether an error status can still carry a readable answer.
    pub fn explains(&self, status: u16) -> bool {
        status != 200 && self.rules.iter().any(|rule| rule.status == status)
    }

    pub fn stated_outcome(&self, status: u16, body: &Value) -> Option<&str> {
        self.rules
            .iter()
            .find(|rule| {
                rule.status == status && rule.when.iter().all(|condition| condition.holds(body))
            })
            .map(|rule| rule.outcome.as_str())
    }

    pub fn decode(&self, username: &str, body: &Value) -> &str {
        if let Some(outcome) = self.stated_outcome(200, body) {
            return outcome;
        }
        let single = self.single.as_ref().is_none_or(|path| {
            body.pointer(path)
                .and_then(Value::as_array)
                .is_some_and(|rows| rows.len() == 1)
        });
        let identity = self.identity.as_ref().is_none_or(|path| {
            body.pointer(path)
                .and_then(Value::as_str)
                .is_some_and(|name| self.same_name(name.trim_start_matches('@'), username))
        });
        let id = self.id.as_ref().is_none_or(|id| {
            let Some(value) = body.pointer(&id.path) else {
                return false;
            };
            let text = value.as_str().unwrap_or_default();
            let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
            match id.format {
                IdFormat::Number => value.as_u64().is_some_and(|id| id > 0),
                IdFormat::Digits => digits,
                IdFormat::Did => text.starts_with("did:"),
                IdFormat::Steam => digits && text.len() == 17,
                IdFormat::Text => !text.is_empty(),
            }
        });
        let address = self.profile_url.as_ref().is_none_or(|path| {
            body.pointer(path)
                .and_then(Value::as_str)
                .and_then(|address| Url::parse(address).ok())
                .is_some_and(|address| self.is_profile(&address, username))
        });
        let required = self.require.iter().all(|condition| condition.holds(body));
        let evidence = self.identity.is_some() || self.id.is_some();
        if evidence && single && identity && id && address && required {
            "match"
        } else {
            "indeterminate"
        }
    }

    fn is_profile(&self, address: &Url, username: &str) -> bool {
        matches!(address.scheme(), "http" | "https")
            && address.username().is_empty()
            && address.password().is_none()
            && address.port().is_none()
            && address.fragment().is_none()
            && self
                .account_in(address)
                .is_some_and(|name| self.same_name(&name, username))
            && (self.profile.contains('?') || address.query().is_none())
    }

    pub fn account_in(&self, url: &Url) -> Option<String> {
        std::iter::once(&self.profile)
            .chain(&self.aliases)
            .find_map(|template| {
                let query = template.contains('?');
                let address = address_key(url, query)?;
                let template = Url::parse(&template.replace("{}", PLACE)).ok()?;
                let template = address_key(&template, query)?;
                let (prefix, suffix) = template.split_once(PLACE)?;
                // Host and fixed path parts are compared without case.
                let head = address.get(..prefix.len())?;
                let rest = &address[prefix.len()..];
                let tail = rest.len().checked_sub(suffix.len())?;
                if !head.eq_ignore_ascii_case(prefix)
                    || !rest.get(tail..)?.eq_ignore_ascii_case(suffix)
                {
                    return None;
                }
                let name = &rest[..tail];
                self.valid(name).then(|| name.to_owned())
            })
    }
}

/// Stands for the username in an address. Small letters, because host names lose their case.
const PLACE: &str = "vidocqplace";

fn address_key(url: &Url, with_query: bool) -> Option<String> {
    let host = url.host_str()?;
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .unwrap_or(host);
    let mut key = format!("{host}{}", url.path().trim_end_matches('/'));
    if with_query {
        key.push('?');
        key.push_str(url.query()?);
    }
    Some(key)
}

/// Page names that look like usernames in an address but are not accounts.
const RESERVED: [&str; 46] = [
    "about",
    "account",
    "addstickers",
    "apps",
    "blog",
    "channel",
    "contact",
    "discover",
    "docs",
    "events",
    "explore",
    "features",
    "games",
    "groups",
    "help",
    "home",
    "i",
    "ideas",
    "intent",
    "jobs",
    "join",
    "joinchat",
    "legal",
    "login",
    "news",
    "notifications",
    "orgs",
    "p",
    "playlist",
    "pricing",
    "privacy",
    "proxy",
    "redirect",
    "reel",
    "results",
    "search",
    "settings",
    "share",
    "signup",
    "sponsors",
    "tag",
    "tags",
    "terms",
    "today",
    "topics",
    "watch",
];

/// The site and username behind a link, when the link is a profile on a listed site.
pub fn recognize(url: &Url) -> Option<(&'static Site, String)> {
    SITES.iter().find_map(|site| {
        site.account_in(url)
            .filter(|name| !RESERVED.contains(&name.to_ascii_lowercase().as_str()))
            // The ID of a YouTube channel can't be looked up as a handle.
            .filter(|name| {
                site.kind != Kind::Youtube || name.len() != 24 || !name.starts_with("UC")
            })
            .map(|name| (site, name))
    })
}

/// The site's own spelling of a stored platform name.
pub fn title(platform: &str) -> &str {
    find(platform).map_or(platform, |site| &site.name)
}

/// Undoes `full_name`, so both spellings of an account compare as equal.
pub fn short_name<'a>(platform: &str, name: &'a str) -> &'a str {
    let Some(suffix) = find(platform).map(|site| site.default_suffix.as_str()) else {
        return name;
    };
    name.len()
        .checked_sub(suffix.len())
        .filter(|&start| start > 0 && !suffix.is_empty() && name.is_char_boundary(start))
        .filter(|&start| name[start..].eq_ignore_ascii_case(suffix) && !name[..start].contains('.'))
        .map_or(name, |start| &name[..start])
}

pub fn names<S: Borrow<Site>>(sites: impl IntoIterator<Item = S>) -> Vec<String> {
    sites
        .into_iter()
        .map(|site| site.borrow().name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn bundled_sites_are_complete_and_unambiguous() {
        let mut seen = BTreeSet::new();
        for site in all() {
            assert!(seen.insert(site.name.to_lowercase()), "{}", site.name);
            assert!(site.name.is_ascii());
            for template in [&site.request, &site.profile]
                .into_iter()
                .chain(&site.aliases)
            {
                assert_eq!(template.matches("{}").count(), 1, "{}", site.name);
                assert!(template.starts_with("https://"));
            }
            let name = site.full_name("abcdefgh1234xy");
            assert_eq!(short_name(&site.name, &name), "abcdefgh1234xy");
            assert!(site.valid(&site.known), "{}", site.name);
            assert!(site.valid(&name), "{}", site.name);
            assert_eq!(
                recognize(&Url::parse(&site.profile(&name)).unwrap()).map(|(s, n)| (&s.name, n)),
                Some((&site.name, name)),
            );
            assert_eq!(site.kind == Kind::Page, site.page_name.is_some());
            assert!(!site.page_names("abcdefgh1234xy", ""), "{}", site.name);
            if site.kind == Kind::Json {
                assert!(
                    site.identity.is_some() || site.id.is_some(),
                    "{}",
                    site.name
                );
                // An empty answer is never proof that an account exists.
                assert_ne!(
                    site.decode("abcdefgh1234xy", &serde_json::json!({})),
                    "match"
                );
            }
        }
        // The original sites must stay available.
        for name in [
            "GitHub",
            "GitLab",
            "Hacker News",
            "Instagram",
            "TikTok",
            "Codeberg",
            "Gitea",
            "DEV Community",
            "Wikipedia",
            "VSCO",
            "Twitch",
            "Spotify",
            "Bluesky",
            "X",
            "Last.fm",
            "Steam",
        ] {
            assert!(find(name).is_some(), "{name}");
        }
        assert_eq!(all().iter().filter(|site| site.supplemental).count(), 4);
    }

    #[test]
    fn count_paths_are_optional_and_checked() {
        let paths: DetailPaths =
            serde_json::from_str(r#"{"counts":{"followers":"/followers"}}"#).unwrap();
        assert_eq!(paths.counts.followers, "/followers");
        assert_eq!(paths.counts.posts, "");
        assert!(serde_json::from_str::<DetailPaths>(r#"{"counts":{"fans":"/fans"}}"#).is_err());
        for site in all() {
            let counts = &site.details.counts;
            for path in [
                &counts.followers,
                &counts.following,
                &counts.posts,
                &counts.likes,
            ] {
                assert!(path.is_empty() || path.starts_with('/'), "{}", site.name);
                // Only structured answers are read for numbers.
                assert!(path.is_empty() || !site.html(), "{}", site.name);
            }
        }
    }

    #[test]
    fn links_are_recognized_only_as_direct_profiles() {
        let name = |url: &str| {
            recognize(&Url::parse(url).unwrap()).map(|(site, name)| (site.name.as_str(), name))
        };
        assert_eq!(
            name("https://GitHub.com/Fixture/"),
            Some(("GitHub", "Fixture".into()))
        );
        assert_eq!(
            name("http://www.twitter.com/fixture?s=20"),
            Some(("X", "fixture".into()))
        );
        assert_eq!(
            name("https://Fixture.mssg.me/"),
            Some(("mssg.me", "fixture".into()))
        );
        assert_eq!(
            name("https://fixture.neocities.org"),
            Some(("Neocities", "fixture".into()))
        );
        assert_eq!(
            name("https://news.ycombinator.com/user?id=fixture"),
            Some(("Hacker News", "fixture".into()))
        );
        assert_eq!(
            name("https://mastodon.social/@fixture"),
            Some(("Mastodon (mastodon.social)", "fixture".into()))
        );
        for youtube in ["@fixture", "fixture", "c/fixture", "user/fixture"] {
            assert_eq!(
                name(&format!("https://www.youtube.com/{youtube}")),
                Some(("YouTube", "fixture".into()))
            );
        }
        for other in [
            "https://github.com/fixture/repository",
            "https://github.com/sponsors",
            "https://github.com/",
            "https://example.org/fixture",
            "https://news.ycombinator.com/item?id=1",
            "https://www.mssg.me/",
            "https://boosty.to/pricing",
            "https://www.youtube.com/UCabcdefghijklmnopqrstuv",
            "https://www.youtube.com/playlist?list=1",
        ] {
            assert_eq!(name(other), None, "{other}");
        }
    }

    #[test]
    fn error_answers_are_read_only_where_the_site_explains_them() {
        let site = find("Codeforces").unwrap();
        assert!(site.explains(400) && !site.explains(500));
        let body = serde_json::json!({"status":"FAILED","comment":"handles: User with handle a not found"});
        assert_eq!(site.stated_outcome(400, &body), Some("not_found"));
        assert_eq!(
            site.stated_outcome(400, &serde_json::json!({"comment":"busy"})),
            None
        );
    }
}
