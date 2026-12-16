use std::{
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use reqwest::{Url, blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use vidocq_core::SearchRequest;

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
}

const PLATFORMS: [Platform; 5] = [
    Platform::GitHub,
    Platform::GitLab,
    Platform::HackerNews,
    Platform::Instagram,
    Platform::TikTok,
];

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::HackerNews => "Hacker News",
            Self::Instagram => "Instagram",
            Self::TikTok => "TikTok",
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
            Self::Instagram | Self::TikTok => Url::parse(&self.profile(username)).unwrap(),
        }
    }

    fn profile(self, username: &str) -> String {
        match self {
            Self::GitHub => format!("https://github.com/{username}"),
            Self::GitLab => format!("https://gitlab.com/{username}"),
            Self::HackerNews => format!("https://news.ycombinator.com/user?id={username}"),
            Self::Instagram => format!("https://www.instagram.com/{username}/"),
            Self::TikTok => format!("https://www.tiktok.com/@{username}"),
        }
    }

    fn decode(self, input: &str, body: &Value) -> &'static str {
        let login = match self {
            Self::GitHub => body["login"].as_str(),
            Self::GitLab => {
                let Some(rows) = body.as_array() else {
                    return "indeterminate";
                };
                if rows.is_empty() {
                    return "not_found";
                }
                return if rows.iter().any(|row| {
                    row["username"]
                        .as_str()
                        .is_some_and(|username| username.eq_ignore_ascii_case(input))
                }) {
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
            Self::Instagram | Self::TikTok => return "indeterminate",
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
    let mut url = None;
    let mut label = None;
    for item in document.select(&selector) {
        let attrs = item.value();
        match attrs.attr("property") {
            Some("og:url") => {
                url = attrs
                    .attr("content")
                    .and_then(|value| Url::parse(value).ok())
            }
            Some("og:title") => label = attrs.attr("content"),
            _ => {}
        }
    }
    let expected = format!("/{username}/");
    let handle = format!("(@{})", username.to_ascii_lowercase());
    if url.is_some_and(|url| {
        url.scheme() == "https"
            && matches!(url.host_str(), Some("instagram.com" | "www.instagram.com"))
            && url.path().eq_ignore_ascii_case(&expected)
    }) && label.is_some_and(|label| label.to_ascii_lowercase().contains(&handle))
    {
        "match"
    } else {
        "indeterminate"
    }
}

fn tiktok_outcome(username: &str, html: &str) -> &'static str {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("script#__UNIVERSAL_DATA_FOR_REHYDRATION__").unwrap();
    let Some(payload) = document.select(&selector).next() else {
        return "indeterminate";
    };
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

fn valid(username: &str) -> bool {
    !matches!(username, "" | "." | "..")
        && username.len() <= 100
        && username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub fn health() -> Value {
    json!({
        "platforms": PLATFORMS.map(Platform::name),
        "network_policy": {
            "connect_timeout_cap_seconds": CONNECT_SECONDS,
            "total_request_timeout_cap_seconds": REQUEST_SECONDS,
            "automatic_retries": 0,
            "follows_redirects": false
        }
    })
}

fn probe(client: &Client, platform: Platform, username: &str) -> (&'static str, Option<u16>) {
    if !valid(username) {
        return ("unsupported_username", None);
    }
    if matches!(platform, Platform::Instagram)
        && (username.len() > 30 || username.starts_with(['.', '-']) || username.contains('-'))
    {
        return ("unsupported_username", None);
    }
    let response = client.get(platform.endpoint(username)).send();
    let response = match response {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return ("request_timeout", None),
        Err(_) => return ("network_error", None),
    };
    let code = response.status().as_u16();
    let outcome = match code {
        200 => {
            let maximum = if matches!(platform, Platform::Instagram | Platform::TikTok) {
                2 * 1024 * 1024
            } else {
                MAX_RESPONSE_BYTES
            };
            let mut bytes = Vec::new();
            match response.take(maximum + 1).read_to_end(&mut bytes) {
                Ok(_) if bytes.len() as u64 <= maximum => match platform {
                    Platform::Instagram => std::str::from_utf8(&bytes)
                        .map_or("indeterminate", |html| instagram_outcome(username, html)),
                    Platform::TikTok => std::str::from_utf8(&bytes)
                        .map_or("indeterminate", |html| tiktok_outcome(username, html)),
                    _ => serde_json::from_slice::<Value>(&bytes)
                        .map_or("indeterminate", |body| platform.decode(username, &body)),
                },
                Ok(_) => "indeterminate",
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => "request_timeout",
                Err(_) => "network_error",
            }
        }
        404 if matches!(
            platform,
            Platform::GitHub | Platform::Instagram | Platform::TikTok
        ) =>
        {
            "not_found"
        }
        410 if matches!(platform, Platform::Instagram) => "not_found",
        300..=399
            if matches!(platform, Platform::Instagram)
                && response
                    .headers()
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
        403 if response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|value| value == "0")
            || response.headers().contains_key("retry-after") =>
        {
            "rate_limited"
        }
        401 | 403 | 407 | 451 | 999 => "blocked",
        408 | 500..=599 => "unavailable",
        _ => "indeterminate",
    };
    (outcome, Some(code))
}

pub fn search(request: &SearchRequest, cancel: &AtomicBool) -> Result<Value, String> {
    let selected: Vec<_> = PLATFORMS
        .into_iter()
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
        return Err(
            "Native Rust supports GitHub, GitLab, Hacker News, Instagram, and TikTok.".into(),
        );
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
                        let (outcome, code) = probe(client, platform, username);
                        (platform, outcome, code, started.elapsed())
                    })
                })
                .collect();
            for handle in handles {
                let (platform, outcome, code, elapsed) =
                    handle.join().map_err(|_| "Native check failed.")?;
                checks.push(json!({"platform":platform.name(),"username":username,
                    "outcome":outcome,"http_status":code,"elapsed_seconds":elapsed.as_secs_f64()}));
                if outcome == "match" {
                    profiles.push(json!({"platform":platform.name(),"username":username,
                        "url":platform.profile(username)}));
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
            Platform::GitHub.decode("Example", &json!({"login":"example"})),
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
}
