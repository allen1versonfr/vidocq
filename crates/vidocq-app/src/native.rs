use std::{
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use reqwest::{Url, blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use vidocq_core::{ProfileDetails, SearchRequest};

use crate::{clock, profile_details};

const CONNECT_SECONDS: u64 = 5;
const REQUEST_SECONDS: u64 = 12;
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy)]
enum Platform {
    GitHub,
    GitLab,
    HackerNews,
    Instagram,
    TikTok,
    Codeberg,
    Gitea,
    DevCommunity,
    Wikipedia,
    Vsco,
    Twitch,
    Spotify,
    Bluesky,
    X,
    LastFm,
    Steam,
}

const PLATFORMS: [Platform; 16] = [
    Platform::GitHub,
    Platform::GitLab,
    Platform::HackerNews,
    Platform::Instagram,
    Platform::TikTok,
    Platform::Codeberg,
    Platform::Gitea,
    Platform::DevCommunity,
    Platform::Wikipedia,
    Platform::Vsco,
    Platform::Twitch,
    Platform::Spotify,
    Platform::Bluesky,
    Platform::X,
    Platform::LastFm,
    Platform::Steam,
];

const API_PLATFORMS: [Platform; 4] = [
    Platform::Codeberg,
    Platform::Gitea,
    Platform::DevCommunity,
    Platform::Wikipedia,
];

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::HackerNews => "Hacker News",
            Self::Instagram => "Instagram",
            Self::TikTok => "TikTok",
            Self::Codeberg => "Codeberg",
            Self::Gitea => "Gitea",
            Self::DevCommunity => "DEV Community",
            Self::Wikipedia => "Wikipedia",
            Self::Vsco => "VSCO",
            Self::Twitch => "Twitch",
            Self::Spotify => "Spotify",
            Self::Bluesky => "Bluesky",
            Self::X => "X",
            Self::LastFm => "Last.fm",
            Self::Steam => "Steam",
        }
    }

    fn endpoint(self, username: &str) -> Url {
        match self {
            Self::GitHub => {
                Url::parse(&format!("https://api.github.com/users/{username}")).unwrap()
            }
            Self::GitLab => {
                Url::parse_with_params("https://gitlab.com/api/v4/users", [("username", username)])
                    .unwrap()
            }
            Self::HackerNews => Url::parse(&format!(
                "https://hacker-news.firebaseio.com/v0/user/{username}.json"
            ))
            .unwrap(),
            Self::Instagram | Self::TikTok | Self::Vsco | Self::Twitch | Self::Spotify => {
                Url::parse(&self.profile(username)).unwrap()
            }
            Self::Bluesky => Url::parse_with_params(
                "https://public.api.bsky.app/xrpc/app.bsky.actor.getProfile",
                [("actor", username)],
            )
            .unwrap(),
            Self::X => {
                Url::parse(&format!("https://api.x.com/2/users/by/username/{username}")).unwrap()
            }
            Self::LastFm => Url::parse_with_params(
                "https://ws.audioscrobbler.com/2.0/",
                [
                    ("method", "user.getinfo"),
                    ("user", username),
                    ("format", "json"),
                ],
            )
            .unwrap(),
            Self::Steam => Url::parse_with_params(
                "https://api.steampowered.com/ISteamUser/ResolveVanityURL/v1/",
                [("vanityurl", username), ("url_type", "1")],
            )
            .unwrap(),
            Self::Codeberg => {
                Url::parse(&format!("https://codeberg.org/api/v1/users/{username}")).unwrap()
            }
            Self::Gitea => {
                Url::parse(&format!("https://gitea.com/api/v1/users/{username}")).unwrap()
            }
            Self::DevCommunity => {
                Url::parse_with_params("https://dev.to/api/users/by_username", [("url", username)])
                    .unwrap()
            }
            Self::Wikipedia => Url::parse_with_params(
                "https://en.wikipedia.org/w/api.php",
                [
                    ("action", "query"),
                    ("list", "users"),
                    ("ususers", username),
                    ("format", "json"),
                ],
            )
            .unwrap(),
        }
    }

    fn profile(self, username: &str) -> String {
        match self {
            Self::GitHub => format!("https://github.com/{username}"),
            Self::GitLab => format!("https://gitlab.com/{username}"),
            Self::HackerNews => format!("https://news.ycombinator.com/user?id={username}"),
            Self::Instagram => format!("https://www.instagram.com/{username}/"),
            Self::TikTok => format!("https://www.tiktok.com/@{username}"),
            Self::Codeberg => format!("https://codeberg.org/{username}"),
            Self::Gitea => format!("https://gitea.com/{username}"),
            Self::DevCommunity => format!("https://dev.to/{username}"),
            Self::Wikipedia => format!("https://en.wikipedia.org/wiki/User:{username}"),
            Self::Vsco => format!("https://vsco.co/{username}/gallery"),
            Self::Twitch => format!("https://www.twitch.tv/{username}"),
            Self::Spotify => format!("https://open.spotify.com/user/{username}"),
            Self::Bluesky => format!("https://bsky.app/profile/{username}"),
            Self::X => format!("https://x.com/{username}"),
            Self::LastFm => format!("https://www.last.fm/user/{username}"),
            Self::Steam => format!("https://steamcommunity.com/id/{username}"),
        }
    }

    fn decode(self, input: &str, body: &Value) -> &'static str {
        let login = match self {
            Self::GitHub => {
                if !body["id"].as_u64().is_some_and(|id| id > 0) {
                    return "indeterminate";
                }
                body["login"].as_str()
            }
            Self::GitLab => {
                let Some(rows) = body.as_array() else {
                    return "indeterminate";
                };
                if rows.is_empty() {
                    return "not_found";
                }
                return if rows.len() == 1
                    && rows[0]["id"].as_u64().is_some_and(|id| id > 0)
                    && rows[0]["username"]
                        .as_str()
                        .is_some_and(|username| username.eq_ignore_ascii_case(input))
                {
                    "match"
                } else {
                    "indeterminate"
                };
            }
            Self::HackerNews => {
                if body.is_null() {
                    return "not_found";
                }
                return if body["id"].as_str() == Some(input) {
                    "match"
                } else {
                    "indeterminate"
                };
            }
            Self::Instagram | Self::TikTok | Self::Vsco | Self::Twitch | Self::Spotify => {
                return "indeterminate";
            }
            Self::Bluesky => {
                return if body["did"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("did:"))
                    && body["handle"]
                        .as_str()
                        .is_some_and(|handle| handle.eq_ignore_ascii_case(input))
                {
                    "match"
                } else {
                    "indeterminate"
                };
            }
            Self::X => {
                return if body["data"]["id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                    && body["data"]["username"]
                        .as_str()
                        .is_some_and(|handle| handle.eq_ignore_ascii_case(input))
                {
                    "match"
                } else {
                    "indeterminate"
                };
            }
            Self::LastFm => {
                return match body["error"].as_u64() {
                    Some(29) => "rate_limited",
                    Some(4 | 10 | 26) => "authentication_required",
                    Some(6)
                        if body["message"].as_str().is_some_and(|message| {
                            message.eq_ignore_ascii_case("User not found")
                        }) =>
                    {
                        "not_found"
                    }
                    None if body["user"]["name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(input))
                        && body["user"]["url"]
                            .as_str()
                            .and_then(|url| Url::parse(url).ok())
                            .is_some_and(|url| {
                                matches!(url.host_str(), Some("last.fm" | "www.last.fm"))
                                    && matches!(url.scheme(), "https" | "http")
                                    && url.username().is_empty()
                                    && url.password().is_none()
                                    && url.port().is_none()
                                    && url.query().is_none()
                                    && url.fragment().is_none()
                                    && url
                                        .path()
                                        .trim_end_matches('/')
                                        .eq_ignore_ascii_case(&format!("/user/{input}"))
                            }) =>
                    {
                        "match"
                    }
                    _ => "indeterminate",
                };
            }
            Self::Steam => {
                return match body["response"]["success"].as_u64() {
                    Some(1)
                        if body["response"]["steamid"].as_str().is_some_and(|id| {
                            id.len() == 17 && id.bytes().all(|b| b.is_ascii_digit())
                        }) =>
                    {
                        "match"
                    }
                    Some(42)
                        if body["response"]["message"]
                            .as_str()
                            .is_some_and(|message| message.eq_ignore_ascii_case("No match")) =>
                    {
                        "not_found"
                    }
                    _ => "indeterminate",
                };
            }
            Self::Codeberg | Self::Gitea | Self::DevCommunity => {
                let key = if matches!(self, Self::DevCommunity) {
                    "username"
                } else {
                    "login"
                };
                return if body["id"].as_u64().is_some_and(|id| id > 0)
                    && body[key]
                        .as_str()
                        .is_some_and(|login| login.eq_ignore_ascii_case(input))
                {
                    "match"
                } else {
                    "indeterminate"
                };
            }
            Self::Wikipedia => {
                let Some(users) = body["query"]["users"].as_array() else {
                    return "indeterminate";
                };
                let [user] = users.as_slice() else {
                    return "indeterminate";
                };
                if user.get("invalid").is_some() {
                    return "unsupported_username";
                }
                if user.get("missing").is_some() {
                    return "not_found";
                }
                return if user["userid"].as_u64().is_some_and(|id| id > 0)
                    && user["name"].as_str() == Some(input)
                {
                    "match"
                } else {
                    "indeterminate"
                };
            }
        };
        if login.is_some_and(|login| login.eq_ignore_ascii_case(input)) {
            "match"
        } else {
            "indeterminate"
        }
    }
}

fn instagram_outcome(username: &str, html: &str) -> &'static str {
    static PROFILE_ID: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r#""profile_id"\s*:\s*"\d+""#).unwrap());
    if !PROFILE_ID.is_match(html) {
        return "indeterminate";
    }
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("meta[property]").unwrap();
    let expected = format!("/{username}/");
    let handle = format!("(@{})", username.to_ascii_lowercase());
    let mut urls = Vec::new();
    let mut titles = Vec::new();
    for item in document.select(&selector) {
        let attrs = item.value();
        match attrs.attr("property") {
            Some("og:url") => urls.push(attrs.attr("content")),
            Some("og:title") => titles.push(attrs.attr("content")),
            _ => {}
        }
    }
    if !urls.is_empty()
        && urls.iter().all(|value| {
            value
                .and_then(|value| Url::parse(value).ok())
                .is_some_and(|url| {
                    url.scheme() == "https"
                        && matches!(url.host_str(), Some("instagram.com" | "www.instagram.com"))
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.port().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                        && url.path().eq_ignore_ascii_case(&expected)
                })
        })
        && !titles.is_empty()
        && titles
            .iter()
            .all(|title| title.is_some_and(|label| label.to_ascii_lowercase().contains(&handle)))
    {
        "match"
    } else {
        "indeterminate"
    }
}

fn tiktok_outcome(username: &str, html: &str) -> &'static str {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("script#__UNIVERSAL_DATA_FOR_REHYDRATION__").unwrap();
    let mut payloads = document.select(&selector);
    let Some(payload) = payloads.next() else {
        return "indeterminate";
    };
    if payloads.next().is_some() {
        return "indeterminate";
    }
    let Ok(data) = serde_json::from_str::<Value>(&payload.inner_html()) else {
        return "indeterminate";
    };
    let detail = &data["__DEFAULT_SCOPE__"]["webapp.user-detail"];
    let user = &detail["userInfo"]["user"];
    match detail["statusCode"].as_u64() {
        Some(0)
            if user["uniqueId"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(username))
                && user["id"].as_str().is_some_and(|id| {
                    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
                }) =>
        {
            "match"
        }
        Some(10221) if user.is_null() => "not_found",
        _ => "indeterminate",
    }
}

fn public_profile_outcome(platform: Platform, username: &str, html: &str) -> &'static str {
    let document = scraper::Html::parse_document(html);
    let meta = scraper::Selector::parse("meta[property]").unwrap();
    let canonical = scraper::Selector::parse("link[rel=canonical]").unwrap();
    let expected = Url::parse(&platform.profile(username)).unwrap();
    let same_profile = |value: &str| {
        Url::parse(value).is_ok_and(|url| {
            let path = url.path().trim_end_matches('/');
            let intended = expected.path().trim_end_matches('/');
            url.scheme() == "https"
                && url.host_str() == expected.host_str()
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && match platform {
                    Platform::Spotify => path == intended,
                    Platform::Vsco => {
                        path.eq_ignore_ascii_case(intended)
                            || path.eq_ignore_ascii_case(&format!("/{username}"))
                    }
                    _ => path.eq_ignore_ascii_case(intended),
                }
        })
    };
    let properties = |name: &str| {
        document
            .select(&meta)
            .filter(|element| element.value().attr("property") == Some(name))
            .map(|element| element.value().attr("content"))
            .collect::<Vec<_>>()
    };
    let all_match = |values: &[Option<&str>], test: &dyn Fn(&str) -> bool| {
        !values.is_empty() && values.iter().all(|value| value.is_some_and(test))
    };
    let mut names = properties("og:profile:username");
    names.extend(properties("profile:username"));
    let named = all_match(&names, &|value| value.eq_ignore_ascii_case(username));
    let canonical_urls = document
        .select(&canonical)
        .map(|element| element.value().attr("href"))
        .collect::<Vec<_>>();
    let canonical_matches = all_match(&canonical_urls, &same_profile);
    if all_match(&properties("og:type"), &|value| value == "profile")
        && all_match(&properties("og:url"), &same_profile)
        && (canonical_urls.is_empty() || canonical_matches)
        && (names.is_empty() || named)
        && match platform {
            Platform::Twitch => named,
            Platform::Spotify => canonical_matches,
            Platform::Vsco => named && canonical_matches,
            _ => false,
        }
    {
        "match"
    } else {
        "indeterminate"
    }
}

fn platform_valid(platform: Platform, username: &str) -> bool {
    if !valid(username) {
        return false;
    }
    match platform {
        Platform::Instagram => {
            username.len() <= 30 && !username.starts_with('.') && !username.contains('-')
        }
        Platform::Bluesky => {
            username.contains('.')
                && username.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && label.as_bytes()[0].is_ascii_alphanumeric()
                        && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                        && label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
        }
        Platform::X | Platform::Twitch => {
            username.len()
                <= if matches!(platform, Platform::X) {
                    15
                } else {
                    25
                }
                && username
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        }
        _ => true,
    }
}

fn valid(username: &str) -> bool {
    !matches!(username, "" | "." | "..")
        && username.len() <= 100
        && username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub fn health() -> Value {
    health_catalog(&PLATFORMS)
}

pub fn supplemental_health() -> Value {
    health_catalog(&API_PLATFORMS)
}

fn health_catalog(platforms: &[Platform]) -> Value {
    json!({
        "platforms": platforms.iter().map(|platform|platform.name()).collect::<Vec<_>>(),
        "network_policy": {
            "connect_timeout_cap_seconds": CONNECT_SECONDS,
            "total_request_timeout_cap_seconds": REQUEST_SECONDS,
            "automatic_retries": 0,
            "follows_redirects": false
        }
    })
}

fn html_platform(platform: Platform) -> bool {
    matches!(
        platform,
        Platform::Instagram
            | Platform::TikTok
            | Platform::Vsco
            | Platform::Twitch
            | Platform::Spotify
    )
}

fn body_limit(platform: Platform) -> u64 {
    if html_platform(platform) {
        2 * 1024 * 1024
    } else {
        MAX_RESPONSE_BYTES
    }
}

// A challenge or an error page cannot establish profile existence or absence.
fn challenge_outcome(html: &str) -> Option<&'static str> {
    let document = scraper::Html::parse_document(html);
    let titles = scraper::Selector::parse("title").unwrap();
    for title in document.select(&titles) {
        let value = title.text().collect::<String>().trim().to_ascii_lowercase();
        match value.as_str() {
            "too many requests" | "rate limit exceeded" => return Some("rate_limited"),
            "just a moment..."
            | "checking your browser"
            | "access denied"
            | "verify you are human" => return Some("blocked"),
            "service unavailable" | "temporarily unavailable" => return Some("unavailable"),
            _ => {}
        }
    }
    let challenge =
        scraper::Selector::parse("form#challenge-form, #cf-challenge-running, #cf-please-wait")
            .unwrap();
    document.select(&challenge).next().map(|_| "blocked")
}

fn decode_response(
    platform: Platform,
    username: &str,
    content_type: Option<&str>,
    bytes: &[u8],
) -> &'static str {
    if bytes.len() as u64 > body_limit(platform) {
        return "indeterminate";
    }
    let mime = content_type.map(|value| {
        value
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    });
    let looks_html = mime
        .as_deref()
        .is_some_and(|value| matches!(value, "text/html" | "application/xhtml+xml"))
        || std::str::from_utf8(bytes).is_ok_and(|value| value.trim_start().starts_with('<'));
    if looks_html
        && let Ok(html) = std::str::from_utf8(bytes)
        && let Some(outcome) = challenge_outcome(html)
    {
        return outcome;
    }
    if let Some(mime) = mime.as_deref() {
        let appropriate = if html_platform(platform) {
            matches!(mime, "text/html" | "application/xhtml+xml")
        } else {
            mime == "application/json" || mime.ends_with("+json")
        };
        if !appropriate {
            return "indeterminate";
        }
    }
    match platform {
        Platform::Instagram => std::str::from_utf8(bytes)
            .map_or("indeterminate", |html| instagram_outcome(username, html)),
        Platform::TikTok => std::str::from_utf8(bytes)
            .map_or("indeterminate", |html| tiktok_outcome(username, html)),
        Platform::Vsco | Platform::Twitch | Platform::Spotify => std::str::from_utf8(bytes)
            .map_or("indeterminate", |html| {
                public_profile_outcome(platform, username, html)
            }),
        _ => serde_json::from_slice::<Value>(bytes)
            .map_or("indeterminate", |body| platform.decode(username, &body)),
    }
}

fn status_outcome(
    platform: Platform,
    username: &str,
    code: u16,
    headers: &reqwest::header::HeaderMap,
) -> &'static str {
    if headers
        .get("cf-mitigated")
        .is_some_and(|value| value == "challenge")
    {
        return "blocked";
    }
    match code {
        404 if matches!(
            platform,
            Platform::GitHub
                | Platform::Instagram
                | Platform::TikTok
                | Platform::Codeberg
                | Platform::Gitea
                | Platform::DevCommunity
        ) =>
        {
            "not_found"
        }
        410 if matches!(platform, Platform::Instagram) => "not_found",
        300..=399
            if matches!(platform, Platform::Instagram)
                && headers
                    .get("location")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|location| platform.endpoint(username).join(location).ok())
                    .is_some_and(|url| {
                        url.path().starts_with("/accounts/login")
                            || url.path().starts_with("/challenge/")
                    }) =>
        {
            "blocked"
        }
        429 => "rate_limited",
        403 if headers
            .get("x-ratelimit-remaining")
            .is_some_and(|value| value == "0")
            || headers.contains_key("retry-after") =>
        {
            "rate_limited"
        }
        401 | 403 if matches!(platform, Platform::X | Platform::LastFm | Platform::Steam) => {
            "authentication_required"
        }
        401 | 403 | 407 | 451 | 999 => "blocked",
        408 | 500..=599 => "unavailable",
        _ => "indeterminate",
    }
}

fn matched_details(platform: Platform, bytes: &[u8]) -> Option<ProfileDetails> {
    if html_platform(platform) {
        profile_details::from_html(platform.name(), std::str::from_utf8(bytes).ok()?)
    } else {
        profile_details::from_json(platform.name(), &serde_json::from_slice(bytes).ok()?)
    }
}

type Probe = (&'static str, Option<u16>, Option<ProfileDetails>);

fn probe(client: &Client, platform: Platform, username: &str) -> Probe {
    if !platform_valid(platform, username) {
        return ("unsupported_username", None, None);
    }
    let request = client.get(platform.endpoint(username));
    // Optional profile fields, kept out of `endpoint` so saved captures stay valid.
    let request = match platform {
        Platform::X => request.query(&[("user.fields", "created_at,description,location,url")]),
        Platform::Wikipedia => request.query(&[("usprop", "registration")]),
        _ => request,
    };
    let credential = match platform {
        Platform::X => Some("VIDOCQ_X_BEARER_TOKEN"),
        Platform::LastFm => Some("VIDOCQ_LASTFM_API_KEY"),
        Platform::Steam => Some("VIDOCQ_STEAM_API_KEY"),
        _ => None,
    };
    let request = if let Some(name) = credential {
        let Ok(value) = std::env::var(name) else {
            return ("authentication_required", None, None);
        };
        if value.trim().is_empty() {
            return ("authentication_required", None, None);
        }
        match platform {
            Platform::X => request.bearer_auth(value),
            Platform::LastFm => request.query(&[("api_key", value)]),
            Platform::Steam => request.header("x-webapi-key", value),
            _ => request,
        }
    } else {
        request
    };
    let response = request.send();
    let response = match response {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return ("request_timeout", None, None),
        Err(_) => return ("network_error", None, None),
    };
    let code = response.status().as_u16();
    let headers = response.headers();
    let mut details = None;
    let outcome = if code == 200
        && !headers
            .get("cf-mitigated")
            .is_some_and(|value| value == "challenge")
    {
        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let mut bytes = Vec::new();
        match response
            .take(body_limit(platform) + 1)
            .read_to_end(&mut bytes)
        {
            Ok(_) => {
                let outcome = decode_response(platform, username, content_type.as_deref(), &bytes);
                if outcome == "match" {
                    details = matched_details(platform, &bytes);
                }
                outcome
            }
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => "request_timeout",
            Err(_) => "network_error",
        }
    } else {
        status_outcome(platform, username, code, headers)
    };
    (outcome, Some(code), details)
}

/// Inspect one supplied response artifact. This never requests a remote resource.
pub(crate) fn review_capture(capture: &Value) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    let field = |name: &str| {
        capture[name]
            .as_str()
            .ok_or_else(|| format!("Missing {name}."))
    };
    let platform_name = field("platform")?;
    let platform = PLATFORMS
        .iter()
        .copied()
        .find(|platform| platform.name().eq_ignore_ascii_case(platform_name));
    let extra = crate::offline_sources::PROVIDERS
        .iter()
        .copied()
        .find(|provider| provider.name().eq_ignore_ascii_case(platform_name));
    let source = Url::parse(field("source_url")?).map_err(|_| "Invalid response source URL.")?;
    let identifier = if let Some(platform) = platform {
        let username = field("username")?;
        if !platform_valid(platform, username) || source != platform.endpoint(username) {
            return Err("Source URL must match the exact supported native response endpoint, with credentials removed.".into());
        }
        username
    } else if let Some(provider) = extra {
        let identifier = field("identifier")?;
        if !provider.source_matches(&source, identifier) {
            return Err("Source URL does not match the supplied identifier or includes unsupported parameters or credentials.".into());
        }
        identifier
    } else {
        return Err("Unsupported native response platform.".into());
    };
    let status = capture["http_status"]
        .as_u64()
        .filter(|status| (100..=999).contains(status))
        .ok_or("Missing or invalid HTTP status.")? as u16;
    let content_type = field("content_type")?;
    let body = field("body")?;
    if body.len() as u64 > platform.map_or(MAX_RESPONSE_BYTES, body_limit) {
        return Err("Response body exceeds the native size limit.".into());
    }
    let mut headers = reqwest::header::HeaderMap::new();
    for name in [
        "location",
        "retry-after",
        "x-ratelimit-remaining",
        "cf-mitigated",
    ] {
        if let Some(value) = capture["headers"][name].as_str() {
            let value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| "Invalid response header.")?;
            headers.insert(reqwest::header::HeaderName::from_static(name), value);
        }
    }
    let challenge = headers
        .get("cf-mitigated")
        .is_some_and(|value| value == "challenge");
    let outcome = if let Some(platform) = platform {
        if status == 200 && !challenge {
            decode_response(platform, identifier, Some(content_type), body.as_bytes())
        } else {
            status_outcome(platform, identifier, status, &headers)
        }
    } else if let Some(provider) = extra {
        let media = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if challenge {
            "blocked"
        } else {
            match status {
                429 => "rate_limited",
                401 | 403 => "blocked",
                408 | 500..=599 => "unavailable",
                200 if media == "application/json" || media.ends_with("+json") => {
                    serde_json::from_str::<Value>(body).map_or("indeterminate", |body| {
                        provider.decode(identifier, &body, &source)
                    })
                }
                200 if media == "text/html" => challenge_outcome(body).unwrap_or("indeterminate"),
                _ => "indeterminate",
            }
        }
    } else {
        unreachable!()
    };

    Ok(
        json!({"platform":platform_name,"source_url":source.as_str(),"http_status":status,"content_type":content_type,"outcome":outcome,"body_sha256":format!("{:x}", Sha256::digest(body.as_bytes())),"network_requests":0,"evidence_method":"supplied_response_review"}),
    )
}

fn synthetic_capture(platform: Platform, username: &str, content_type: &str, body: &str) -> Value {
    json!({"platform":platform.name(),"username":username,"source_url":platform.endpoint(username).as_str(),"http_status":200,"content_type":content_type,"body":body})
}

pub(crate) fn sample_capture() -> Value {
    synthetic_capture(
        Platform::GitHub,
        "fixture-account",
        "application/json",
        r#"{"login":"fixture-account","id":123}"#,
    )
}

pub(crate) fn fixture_report() -> Result<Value, String> {
    let user = "fixture-account";
    let twitch = r#"<meta property="og:type" content="profile"><meta property="og:url" content="https://www.twitch.tv/fixture_account"><meta property="og:profile:username" content="fixture_account">"#;
    let twitch_conflict = format!(
        r#"{twitch}<meta property="og:url" content="https://www.twitch.tv/other_fixture">"#
    );
    let spotify = r#"<meta property="og:type" content="profile"><meta property="og:url" content="https://open.spotify.com/user/fixture-account"><link rel="canonical" href="https://open.spotify.com/user/fixture-account">"#;
    let spotify_conflict = format!(
        r#"{spotify}<link rel="canonical" href="https://open.spotify.com/user/other-fixture">"#
    );
    let instagram = r#"<meta property="og:url" content="https://www.instagram.com/fixture_account/"><meta property="og:title" content="Fixture (@fixture_account)"><script>{"profile_id":"123"}</script>"#;
    let instagram_conflict = format!(
        r#"<meta property="og:url" content="https://www.instagram.com/other_fixture/">{instagram}"#
    );
    let tiktok = r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">{"__DEFAULT_SCOPE__":{"webapp.user-detail":{"statusCode":0,"userInfo":{"user":{"uniqueId":"fixture_account","id":"123"}}}}}</script>"#;
    let tiktok_duplicate = format!("{tiktok}{tiktok}");
    let mut rate = sample_capture();
    rate["http_status"] = json!(429);
    let mut challenge = sample_capture();
    challenge["headers"] = json!({"cf-mitigated":"challenge"});
    let fixtures = [
        ("structured account identity", sample_capture(), "match"),
        (
            "missing stable account ID",
            synthetic_capture(
                Platform::GitHub,
                user,
                "application/json",
                r#"{"login":"fixture-account"}"#,
            ),
            "indeterminate",
        ),
        (
            "wrong media type",
            synthetic_capture(
                Platform::GitHub,
                user,
                "text/plain",
                r#"{"login":"fixture-account","id":123}"#,
            ),
            "indeterminate",
        ),
        (
            "single exact API row",
            synthetic_capture(
                Platform::GitLab,
                user,
                "application/json",
                r#"[{"username":"fixture-account","id":123}]"#,
            ),
            "match",
        ),
        (
            "ambiguous API rows",
            synthetic_capture(
                Platform::GitLab,
                user,
                "application/json",
                r#"[{"username":"fixture-account","id":123},{"username":"other-fixture","id":999}]"#,
            ),
            "indeterminate",
        ),
        (
            "explicit empty API results",
            synthetic_capture(Platform::GitLab, user, "application/json", "[]"),
            "not_found",
        ),
        (
            "Twitch profile evidence",
            synthetic_capture(Platform::Twitch, "fixture_account", "text/html", twitch),
            "match",
        ),
        (
            "conflicting Twitch URLs",
            synthetic_capture(
                Platform::Twitch,
                "fixture_account",
                "text/html",
                &twitch_conflict,
            ),
            "indeterminate",
        ),
        (
            "Spotify canonical evidence",
            synthetic_capture(Platform::Spotify, user, "text/html", spotify),
            "match",
        ),
        (
            "conflicting canonical links",
            synthetic_capture(Platform::Spotify, user, "text/html", &spotify_conflict),
            "indeterminate",
        ),
        (
            "Instagram structural evidence",
            synthetic_capture(
                Platform::Instagram,
                "fixture_account",
                "text/html",
                instagram,
            ),
            "match",
        ),
        (
            "conflicting Instagram metadata",
            synthetic_capture(
                Platform::Instagram,
                "fixture_account",
                "text/html",
                &instagram_conflict,
            ),
            "indeterminate",
        ),
        (
            "TikTok exact payload",
            synthetic_capture(Platform::TikTok, "fixture_account", "text/html", tiktok),
            "match",
        ),
        (
            "duplicate TikTok payloads",
            synthetic_capture(
                Platform::TikTok,
                "fixture_account",
                "text/html",
                &tiktok_duplicate,
            ),
            "indeterminate",
        ),
        ("challenge status header", challenge, "blocked"),
        (
            "challenge page",
            synthetic_capture(
                Platform::GitHub,
                user,
                "text/html",
                "<title>Just a moment...</title>",
            ),
            "blocked",
        ),
        ("rate-limited response", rate, "rate_limited"),
        (
            "soft rate limit",
            synthetic_capture(
                Platform::GitHub,
                user,
                "text/html",
                "<title>Too Many Requests</title>",
            ),
            "rate_limited",
        ),
    ];
    let mut counts = vidocq_benchmark::Counts::default();
    let mut results = Vec::new();
    let mut correct = 0;
    for (name, capture, expected) in fixtures {
        let result = review_capture(&capture)?;
        let observed = result["outcome"].as_str().unwrap_or_default();
        correct += usize::from(observed == expected);
        if expected == "match" {
            counts.eligible_confirmed += 1;
            counts.eligible_active += 1;
        }
        if observed == "match" {
            if observed == expected {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
        results.push(json!({"case":name,"expected":expected,"observed":observed}));
    }
    Ok(
        json!({"suite":"synthetic-native-response-evidence-v1","application_version":env!("CARGO_PKG_VERSION"),"cases":results.len(),"correct_cases":correct,"counts":counts,"scores":counts.scores(),"results":results,"network_requests":0}),
    )
}

pub fn search(request: &SearchRequest, cancel: &AtomicBool) -> Result<Value, String> {
    search_catalog(request, cancel, &PLATFORMS)
}

pub fn supplemental_search(request: &SearchRequest, cancel: &AtomicBool) -> Result<Value, String> {
    search_catalog(request, cancel, &API_PLATFORMS)
}

fn search_catalog(
    request: &SearchRequest,
    cancel: &AtomicBool,
    platforms: &[Platform],
) -> Result<Value, String> {
    let selected: Vec<_> = platforms
        .iter()
        .copied()
        .filter(|platform| {
            request.platforms.is_empty()
                || request
                    .platforms
                    .iter()
                    .any(|requested| requested.eq_ignore_ascii_case(platform.name()))
        })
        .collect();
    if request.platforms.iter().any(|requested| {
        !selected
            .iter()
            .any(|platform| requested.eq_ignore_ascii_case(platform.name()))
    }) {
        return Err("Selected platform is unsupported by this engine.".into());
    }
    let timeout = u64::from(request.timeout_seconds).max(1);
    let client = Client::builder()
        .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(timeout.min(CONNECT_SECONDS)))
        .timeout(Duration::from_secs(timeout.min(REQUEST_SECONDS)))
        .redirect(Policy::none())
        .build()
        .map_err(|error| error.to_string())?;

    let mut profiles = Vec::new();
    let mut checks = Vec::new();
    let mut unavailable = 0;
    for username in &request.usernames {
        if cancel.load(Ordering::Relaxed) {
            return Err("Search cancelled.".into());
        }
        thread::scope(|scope| {
            let handles: Vec<_> = selected
                .iter()
                .map(|&platform| {
                    let client = &client;
                    scope.spawn(move || {
                        let started = Instant::now();
                        let checked_at = clock::now();
                        let result = probe(client, platform, username);
                        (platform, result, checked_at, started.elapsed())
                    })
                })
                .collect();
            for handle in handles {
                let (platform, (outcome, code, details), checked_at, elapsed) =
                    handle.join().map_err(|_| "Native check failed.")?;
                checks.push(json!({"platform":platform.name(),"username":username,
                    "outcome":outcome,"http_status":code,"elapsed_seconds":elapsed.as_secs_f64(),
                    "checked_at":checked_at,"source_url":platform.endpoint(username).as_str()}));
                if outcome == "match" {
                    profiles.push(json!({"platform":platform.name(),"username":username,
                        "url":platform.profile(username),"details":details}));
                } else if outcome != "not_found" {
                    unavailable += 1;
                }
            }
            Ok::<_, &str>(())
        })?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Search cancelled.".into());
    }
    Ok(json!({"profiles":profiles,"checks":checks,"unavailable":unavailable}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_fixture_and_source_binding() {
        let report = fixture_report().unwrap();
        assert_eq!(report["correct_cases"], report["cases"]);
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
        let mut capture = sample_capture();
        capture["source_url"] = json!("https://example.invalid/fixture-account");
        assert!(review_capture(&capture).is_err());
        let report = review_capture(&sample_capture()).unwrap();
        assert_eq!(report["body_sha256"].as_str().unwrap().len(), 64);
        assert!(report.get("body").is_none());
        assert_eq!(report["network_requests"], 0);
    }

    #[test]
    fn public_profiles_require_exact_structural_evidence() {
        for (platform, url) in [
            (Platform::Twitch, "https://www.twitch.tv/example"),
            (Platform::Spotify, "https://open.spotify.com/user/example"),
            (Platform::Vsco, "https://vsco.co/example/gallery"),
        ] {
            let html = format!(
                r#"<meta property="og:type" content="profile">
<meta property="og:url" content="{url}">
<meta property="og:profile:username" content="example">
<link rel="canonical" href="{url}">"#
            );
            assert_eq!(public_profile_outcome(platform, "example", &html), "match");
            assert_eq!(
                public_profile_outcome(platform, "other", &html),
                "indeterminate"
            );
            assert_eq!(
                public_profile_outcome(platform, "example", "<title>Login</title>"),
                "indeterminate"
            );
            let wrong_host = html.replace(url, "https://example.org/example");
            assert_eq!(
                public_profile_outcome(platform, "example", &wrong_host),
                "indeterminate"
            );
        }
    }

    #[test]
    fn new_api_checks_validate_returned_identifiers() {
        assert_eq!(
            Platform::Bluesky.decode(
                "example.test",
                &json!({"handle":"example.test", "did":"did:plc:fixture"})
            ),
            "match"
        );
        assert_eq!(
            Platform::Bluesky.decode(
                "example.test",
                &json!({"handle":"other.test", "did":"did:plc:fixture"})
            ),
            "indeterminate"
        );
        assert!(!platform_valid(Platform::Bluesky, "example"));
        assert!(platform_valid(Platform::Bluesky, "example.test"));
        assert_eq!(
            Platform::X.decode(
                "fixture",
                &json!({"data":{"username":"fixture","id":"123"}})
            ),
            "match"
        );
        assert_eq!(
            Platform::X.decode("fixture", &json!({"data":{"username":"other","id":"123"}})),
            "indeterminate"
        );
        assert_eq!(
            Platform::LastFm.decode("fixture", &json!({"error":10})),
            "authentication_required"
        );
        assert_eq!(
            Platform::LastFm.decode("fixture", &json!({"error":29})),
            "rate_limited"
        );
        assert_eq!(
            Platform::LastFm.decode(
                "fixture",
                &json!({"user":{"name":"fixture","url":"https://www.last.fm/user/fixture"}})
            ),
            "match"
        );
        assert_eq!(
            Platform::Steam.decode(
                "fixture",
                &json!({"response":{"success":1,"steamid":"12345678901234567"}})
            ),
            "match"
        );
        assert_eq!(
            Platform::Steam.decode(
                "fixture",
                &json!({"response":{"success":42,"message":"No match"}})
            ),
            "not_found"
        );
        assert_eq!(
            Platform::Steam.decode(
                "fixture",
                &json!({"response":{"success":1,"steamid":"invalid"}})
            ),
            "indeterminate"
        );
    }

    #[test]
    fn tiktok_validates_handle_and_missing_profile_status() {
        let profile = r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">
{"__DEFAULT_SCOPE__":{"webapp.user-detail":{"statusCode":0,"userInfo":{"user":{"uniqueId":"example","id":"123"}}}}}
</script>"#;
        let missing = r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">
{"__DEFAULT_SCOPE__":{"webapp.user-detail":{"statusCode":10221}}}
</script>"#;
        assert_eq!(tiktok_outcome("Example", profile), "match");
        assert_eq!(tiktok_outcome("different", profile), "indeterminate");
        assert_eq!(tiktok_outcome("example", missing), "not_found");
        assert_eq!(
            tiktok_outcome("example", "<title>TikTok</title>"),
            "indeterminate"
        );
    }

    #[test]
    fn instagram_requires_exact_profile_metadata() {
        let page = r#"<meta property="og:url" content="https://www.instagram.com/example/">
<meta property="og:title" content="Example (&#064;example)">
<script>{"profile_id":"123"}</script>"#;
        assert_eq!(instagram_outcome("example", page), "match");
        assert_eq!(instagram_outcome("different", page), "indeterminate");
        assert_eq!(
            instagram_outcome("example", "<title>Instagram</title>"),
            "indeterminate"
        );
    }

    #[test]
    fn only_exact_platform_identities_count() {
        assert_eq!(
            Platform::GitHub.decode("Example", &json!({"login":"example", "id":7})),
            "match"
        );
        assert_eq!(
            Platform::GitHub.decode("Example", &json!({"login":"different"})),
            "indeterminate"
        );
        assert_eq!(Platform::GitLab.decode("Example", &json!([])), "not_found");
        assert_eq!(
            Platform::GitLab.decode("Example", &json!([{"username":"example2"}])),
            "indeterminate"
        );
        assert_eq!(
            Platform::HackerNews.decode("Example", &json!({"id":"example"})),
            "indeterminate"
        );
        assert_eq!(
            Platform::HackerNews.decode("Example", &Value::Null),
            "not_found"
        );
        assert!(!valid("example/other"));
        assert!(!valid(".."));
    }

    #[test]
    fn supplemental_apis_require_exact_returned_account_identifiers() {
        for platform in [Platform::Codeberg, Platform::Gitea] {
            assert_eq!(
                platform.decode("Fixture", &json!({"login":"fixture","id":7})),
                "match"
            );
            assert_eq!(
                platform.decode("Fixture", &json!({"login":"fixture"})),
                "indeterminate"
            );
            assert_eq!(
                platform.decode("Fixture", &json!({"login":"other","id":7})),
                "indeterminate"
            );
        }
        assert_eq!(
            Platform::DevCommunity.decode("Fixture", &json!({"username":"fixture","id":9})),
            "match"
        );
        assert_eq!(
            Platform::DevCommunity.decode("Fixture", &json!({"username":"other","id":9})),
            "indeterminate"
        );
        assert_eq!(
            Platform::Wikipedia.decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Fixture","userid":42}]}})
            ),
            "match"
        );
        assert_eq!(
            Platform::Wikipedia.decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Fixture","missing":""}]}})
            ),
            "not_found"
        );
        assert_eq!(
            Platform::Wikipedia.decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Fixture","invalid":""}]}})
            ),
            "unsupported_username"
        );
        assert_eq!(
            Platform::Wikipedia.decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Other","userid":42}]}})
            ),
            "indeterminate"
        );
    }
}
