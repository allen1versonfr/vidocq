use std::{
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use reqwest::{Url, blocking::Client, header::HeaderMap, redirect::Policy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use vidocq_core::{FoundLink, Picture, ProfileDetails, SearchRequest};

use crate::{
    clock, harvest, picture, profile_details,
    sites::{self, Kind, Send, Site},
    web::Window,
};

const CONNECT_SECONDS: u64 = 5;
const REQUEST_SECONDS: u64 = 12;
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
/// The longest a search waits when a site asks for a pause.
const MAX_WAIT_SECONDS: u64 = 20;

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

fn youtube_outcome(username: &str, html: &str) -> &'static str {
    static HANDLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""vanityChannelUrl"\s*:\s*"https?://www\.youtube\.com/@([^"/]+)""#)
            .unwrap()
    });
    let mut handles = HANDLE.captures_iter(html).map(|found| found[1].to_owned());
    let named = handles
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(username))
        && handles.all(|other| other.eq_ignore_ascii_case(username));
    let document = scraper::Html::parse_document(html);
    let meta = scraper::Selector::parse("meta[property]").unwrap();
    let channel = document.select(&meta).any(|item| {
        item.value().attr("property") == Some("og:url")
            && item.value().attr("content").is_some_and(|url| {
                url.strip_prefix("https://www.youtube.com/channel/UC")
                    .is_some_and(|id| id.len() == 22)
            })
    });
    if named && channel {
        "match"
    } else {
        "indeterminate"
    }
}

fn public_profile_outcome(site: &Site, username: &str, html: &str) -> &'static str {
    let document = scraper::Html::parse_document(html);
    let meta = scraper::Selector::parse("meta[property]").unwrap();
    let canonical = scraper::Selector::parse("link[rel=canonical]").unwrap();
    let expected = site.addresses(username);
    let same_profile = |value: &str| {
        Url::parse(value).is_ok_and(|url| {
            let path = url.path().trim_end_matches('/');
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && expected.iter().any(|expected| {
                    url.host_str() == expected.host_str()
                        && site.same_name(path, expected.path().trim_end_matches('/'))
                })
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
    let titles = properties("og:title");
    let titled = all_match(&titles, &|title| mentions(title, username));
    if all_match(&properties("og:type"), &|value| {
        site.page_type.iter().any(|kind| kind == value)
    }) && all_match(&properties("og:url"), &same_profile)
        && (canonical_urls.is_empty() || canonical_matches)
        && (names.is_empty() || named)
        && !site.evidence.is_empty()
        && site.evidence.iter().all(|kind| match kind.as_str() {
            "username" => named,
            "canonical" => canonical_matches,
            "title" => titled,
            _ => false,
        })
    {
        "match"
    } else {
        "indeterminate"
    }
}

/// Whether the text holds exactly this "@name".
fn mentions(text: &str, username: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '@' | '_' | '-' | '.')))
        .filter_map(|word| word.strip_prefix('@'))
        .any(|name| name.eq_ignore_ascii_case(username))
}

fn telegram_outcome(username: &str, html: &str) -> &'static str {
    let document = scraper::Html::parse_document(html);
    let app = scraper::Selector::parse(r#"meta[name="twitter:app:url:iphone"]"#).unwrap();
    let title = scraper::Selector::parse(".tgme_page_title").unwrap();
    let stand_in = scraper::Selector::parse(".tgme_page_icon").unwrap();
    let mut addresses = document.select(&app).map(|item| {
        item.value()
            .attr("content")
            .and_then(|address| address.strip_prefix("tg://resolve?domain="))
            .is_some_and(|name| name.eq_ignore_ascii_case(username))
    });
    if addresses.next() != Some(true) || !addresses.all(|same| same) {
        return "indeterminate";
    }
    let titled = document
        .select(&title)
        .any(|item| !item.text().collect::<String>().trim().is_empty());
    // A free name gets the same page without a title and with Telegram's own icon.
    match (titled, document.select(&stand_in).next().is_some()) {
        (true, _) => "match",
        (false, true) => "not_found",
        _ => "indeterminate",
    }
}

fn feed_outcome(site: &Site, username: &str, feed: &str) -> &'static str {
    let owner = profile_details::feed_field(feed, "link")
        .and_then(|address| Url::parse(&address).ok())
        .and_then(|address| site.account_in(&address));
    if owner.is_some_and(|name| site.same_name(&name, username)) {
        "match"
    } else {
        "indeterminate"
    }
}

fn supplemental_sites() -> Vec<&'static Site> {
    sites::all()
        .iter()
        .filter(|site| site.supplemental)
        .collect()
}

pub fn health() -> Value {
    health_catalog(sites::names(sites::all()))
}

pub fn supplemental_health() -> Value {
    health_catalog(sites::names(supplemental_sites()))
}

fn health_catalog(platforms: Vec<String>) -> Value {
    json!({
        "platforms": platforms,
        "network_policy": {
            "connect_timeout_cap_seconds": CONNECT_SECONDS,
            "total_request_timeout_cap_seconds": REQUEST_SECONDS,
            "automatic_retries": 1,
            "automatic_retry_condition": "site_requested_wait",
            "requested_wait_cap_seconds": MAX_WAIT_SECONDS,
            "made_up_username_control": true,
            "follows_redirects": false
        }
    })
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
    site: &'static Site,
    username: &str,
    content_type: Option<&str>,
    bytes: &[u8],
) -> &'static str {
    if bytes.len() as u64 > site.body_limit() {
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
        let appropriate = if site.kind == Kind::Feed {
            matches!(mime, "application/rss+xml" | "application/xml" | "text/xml")
        } else if site.html() {
            matches!(mime, "text/html" | "application/xhtml+xml")
        } else {
            mime == "application/json"
                || mime.ends_with("+json")
                || site.media.iter().any(|accepted| accepted == mime)
        };
        if !appropriate {
            return "indeterminate";
        }
    }
    if site.kind == Kind::Json {
        return serde_json::from_slice::<Value>(bytes)
            .map_or("indeterminate", |body| site.decode(username, &body));
    }
    let Ok(html) = std::str::from_utf8(bytes) else {
        return "indeterminate";
    };
    if site.says_missing(username, html) {
        return "not_found";
    }
    match site.kind {
        Kind::Telegram => telegram_outcome(username, html),
        Kind::Feed => feed_outcome(site, username, html),
        Kind::Instagram => instagram_outcome(username, html),
        Kind::Tiktok => tiktok_outcome(username, html),
        Kind::Youtube => youtube_outcome(username, html),
        Kind::Page if site.page_names(username, html) => "match",
        Kind::Page => "indeterminate",
        Kind::OpenGraph | Kind::Json => public_profile_outcome(site, username, html),
    }
}

fn status_outcome(site: &Site, username: &str, code: u16, headers: &HeaderMap) -> &'static str {
    if headers
        .get("cf-mitigated")
        .is_some_and(|value| value == "challenge")
    {
        return "blocked";
    }
    match code {
        _ if site.missing_status.contains(&code) => "not_found",
        _ if site.refused_status.contains(&code) => "blocked",
        300..=399
            if (site.kind == Kind::Instagram || site.name == "Threads")
                && headers
                    .get("location")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|location| site.endpoint(username).join(location).ok())
                    .is_some_and(|url| {
                        url.path().starts_with("/accounts/login")
                            || url.path().starts_with("/login")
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
        401 | 403 if site.credential.is_some() => "authentication_required",
        401 | 403 | 407 | 451 | 999 => "blocked",
        408 | 500..=599 => "unavailable",
        _ => "indeterminate",
    }
}

fn matched_details(site: &Site, bytes: &[u8]) -> Option<ProfileDetails> {
    if site.html() {
        profile_details::from_html(&site.name, std::str::from_utf8(bytes).ok()?)
    } else {
        profile_details::from_json(site, &serde_json::from_slice(bytes).ok()?)
    }
}

/// How long the site asked us to stay away.
fn requested_wait(headers: &HeaderMap, now: u64) -> Option<u64> {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    number("retry-after").or_else(|| {
        // Only an epoch value is unambiguous; some sites send seconds in this header.
        number("x-ratelimit-reset")
            .filter(|reset| *reset >= now)
            .map(|reset| reset - now)
    })
}

struct Probe {
    outcome: &'static str,
    code: Option<u16>,
    details: Option<ProfileDetails>,
    picture: Option<Url>,
    proof: Option<Value>,
    /// Seconds the site asked us to wait.
    wait: Option<u64>,
    /// Why the browser window could not be used.
    reason: Option<String>,
}

impl Probe {
    fn without_response(outcome: &'static str) -> Self {
        Self {
            outcome,
            code: None,
            details: None,
            picture: None,
            proof: None,
            wait: None,
            reason: None,
        }
    }
}

fn probe(client: &Client, site: &'static Site, username: &str) -> Probe {
    if !site.valid(username) {
        return Probe::without_response("unsupported_username");
    }
    let address = site.endpoint(username);
    let mut request = match site.question(username) {
        Some(question) => client
            .post(address)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(question),
        None => client.get(address),
    }
    .query(&site.detail_query);
    if let Some(credential) = &site.credential {
        let value = std::env::var(&credential.env).unwrap_or_default();
        if value.trim().is_empty() {
            return Probe::without_response("authentication_required");
        }
        request = match credential.send {
            Send::Bearer => request.bearer_auth(value),
            Send::Query => request.query(&[(&credential.name, value)]),
            Send::Header => request.header(&credential.name, value),
        };
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return Probe::without_response("request_timeout"),
        Err(_) => return Probe::without_response("network_error"),
    };
    let code = response.status().as_u16();
    let headers = response.headers().clone();
    let mut details = None;
    let mut picture = None;
    let mut proof = None;
    let challenged = headers
        .get("cf-mitigated")
        .is_some_and(|value| value == "challenge");
    let mut outcome = status_outcome(site, username, code, &headers);
    if !challenged && (code == 200 || site.explains(code)) {
        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        let mut bytes = Vec::new();
        match response.take(site.body_limit() + 1).read_to_end(&mut bytes) {
            Ok(_) if code == 200 => {
                outcome = decode_response(site, username, content_type, &bytes);
                if outcome == "match" {
                    details = matched_details(site, &bytes);
                    if let Ok(body) = std::str::from_utf8(&bytes) {
                        picture = profile_details::picture(site, body);
                        proof = Some(json!({"sha256":format!("{:x}", Sha256::digest(&bytes)),
                            "media_type":content_type.unwrap_or_default(),"body":body}));
                    }
                }
            }
            Ok(_) => {
                if let Some(stated) = serde_json::from_slice(&bytes)
                    .ok()
                    .and_then(|body| site.stated_outcome(code, &body))
                {
                    outcome = stated;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                outcome = "request_timeout";
            }
            Err(_) => outcome = "network_error",
        }
    }
    let wait = matches!(outcome, "rate_limited" | "unavailable")
        .then(|| requested_wait(&headers, clock::unix()))
        .flatten();
    Probe {
        outcome,
        code: Some(code),
        details,
        picture,
        proof,
        wait,
        reason: None,
    }
}

/// Sleeps in short steps so Cancel stays responsive. Returns false when cancelled.
fn pause(seconds: u64, cancel: &AtomicBool) -> bool {
    let until = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < until {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    !cancel.load(Ordering::Relaxed)
}

/// Checks one site, one request at a time, for the whole search.
struct Visitor<'a> {
    site: &'static Site,
    cancel: &'a AtomicBool,
    send: &'a dyn Fn(&str) -> Probe,
    fetch_picture: &'a dyn Fn(Url) -> Option<Picture>,
    /// Links from the other pages of an account, given its name and ID.
    harvest: &'a dyn Fn(&str, Option<&str>) -> Vec<FoundLink>,
    /// Set after the site keeps asking for a pause: no more requests before then.
    closed_until: Option<Instant>,
    /// Outcome of asking the site about a made-up username.
    control: Option<&'static str>,
}

impl Visitor<'_> {
    /// Repeats a request once if the site named an acceptable pause.
    fn ask(&mut self, username: &str) -> Probe {
        if !self.site.valid(username) {
            return Probe::without_response("unsupported_username");
        }
        if let Some(until) = self.closed_until {
            let left = until.saturating_duration_since(Instant::now()).as_secs();
            if left > 0 {
                return Probe {
                    wait: Some(left),
                    ..Probe::without_response("rate_limited")
                };
            }
        }
        let mut probe = (self.send)(username);
        if let Some(wait) = probe.wait
            && wait <= MAX_WAIT_SECONDS
            && pause(wait, self.cancel)
        {
            probe = (self.send)(username);
        }
        self.closed_until = probe
            .wait
            .and_then(|wait| Instant::now().checked_add(Duration::from_secs(wait)));
        probe
    }

    fn check(&mut self, username: &str) -> (Value, Option<Value>) {
        let site = self.site;
        let username = &site.full_name(username);
        let started = Instant::now();
        let checked_at = clock::now();
        let mut probe = self.ask(username);
        let mut check = json!({"platform":site.name,"username":username,
            "checked_at":checked_at,"source_url":site.endpoint_text(username)});
        if probe.outcome == "match" {
            // A site that also claims a made-up name cannot support this match.
            let control = match self.control {
                Some(control) => control,
                None => {
                    let control = match self.ask(&site.full_name(&made_up_name())).outcome {
                        "match" => "failed",
                        "not_found" => "passed",
                        _ => "unclear",
                    };
                    // An unclear answer may be temporary, so ask again for the next match.
                    if control != "unclear" {
                        self.control = Some(control);
                    }
                    control
                }
            };
            check["control"] = json!(control);
            if control == "failed" {
                probe.outcome = "indeterminate";
                check["reliability_reason"] = json!("matched_made_up_username");
            }
        }
        check["outcome"] = json!(probe.outcome);
        check["http_status"] = json!(probe.code);
        check["elapsed_seconds"] = json!(started.elapsed().as_secs_f64());
        if let Some(wait) = probe.wait {
            check["retry_after_seconds"] = json!(wait);
        }
        if let Some(reason) = probe.reason.take() {
            check["window_problem"] = json!(reason);
        }
        let profile = (probe.outcome == "match").then(|| {
            let picture = probe.picture.take().and_then(self.fetch_picture);
            let id = probe.details.as_ref().and_then(|d| d.account_id.as_deref());
            let found_links = (self.harvest)(username, id);
            if !found_links.is_empty() {
                probe.details.get_or_insert_default().found_links = found_links;
            }
            json!({"platform":site.name,"username":username,"url":site.profile(username),
                "details":probe.details,"picture":picture,"proof":probe.proof})
        });
        (check, profile)
    }
}

/// A random name that nobody is expected to have registered.
fn made_up_name() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let mut value = RandomState::new().build_hasher().finish();
    let mut name = String::from("zq");
    for _ in 0..12 {
        name.push(char::from(
            b"abcdefghijkmnpqrstuvwxyz23456789"[(value % 32) as usize],
        ));
        value /= 32;
    }
    name
}

/// Inspect one supplied response artifact. This never requests a remote resource.
pub(crate) fn review_capture(capture: &Value) -> Result<Value, String> {
    let field = |name: &str| {
        capture[name]
            .as_str()
            .ok_or_else(|| format!("Missing {name}."))
    };
    let platform_name = field("platform")?;
    let platform = sites::find(platform_name);
    let extra = crate::offline_sources::PROVIDERS
        .iter()
        .copied()
        .find(|provider| provider.name().eq_ignore_ascii_case(platform_name));
    let source = Url::parse(field("source_url")?).map_err(|_| "Invalid response source URL.")?;
    let identifier = if let Some(platform) = platform {
        let username = field("username")?;
        if !platform.valid(username) || source != platform.endpoint(username) {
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
    if body.len() as u64 > platform.map_or(MAX_RESPONSE_BYTES, Site::body_limit) {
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
        } else if !challenge
            && platform.explains(status)
            && let Some(stated) = serde_json::from_str(body)
                .ok()
                .and_then(|body| platform.stated_outcome(status, &body))
        {
            stated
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

fn synthetic_capture(platform: &str, username: &str, content_type: &str, body: &str) -> Value {
    let source = sites::find(platform).map(|site| site.endpoint_text(username));
    json!({"platform":platform,"username":username,"source_url":source,"http_status":200,"content_type":content_type,"body":body})
}

pub(crate) fn sample_capture() -> Value {
    synthetic_capture(
        "GitHub",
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
                "GitHub",
                user,
                "application/json",
                r#"{"login":"fixture-account"}"#,
            ),
            "indeterminate",
        ),
        (
            "wrong media type",
            synthetic_capture(
                "GitHub",
                user,
                "text/plain",
                r#"{"login":"fixture-account","id":123}"#,
            ),
            "indeterminate",
        ),
        (
            "single exact API row",
            synthetic_capture(
                "GitLab",
                user,
                "application/json",
                r#"[{"username":"fixture-account","id":123}]"#,
            ),
            "match",
        ),
        (
            "ambiguous API rows",
            synthetic_capture(
                "GitLab",
                user,
                "application/json",
                r#"[{"username":"fixture-account","id":123},{"username":"other-fixture","id":999}]"#,
            ),
            "indeterminate",
        ),
        (
            "explicit empty API results",
            synthetic_capture("GitLab", user, "application/json", "[]"),
            "not_found",
        ),
        (
            "Twitch profile evidence",
            synthetic_capture("Twitch", "fixture_account", "text/html", twitch),
            "match",
        ),
        (
            "conflicting Twitch URLs",
            synthetic_capture("Twitch", "fixture_account", "text/html", &twitch_conflict),
            "indeterminate",
        ),
        (
            "Spotify canonical evidence",
            synthetic_capture("Spotify", user, "text/html", spotify),
            "match",
        ),
        (
            "conflicting canonical links",
            synthetic_capture("Spotify", user, "text/html", &spotify_conflict),
            "indeterminate",
        ),
        (
            "Instagram structural evidence",
            synthetic_capture("Instagram", "fixture_account", "text/html", instagram),
            "match",
        ),
        (
            "conflicting Instagram metadata",
            synthetic_capture(
                "Instagram",
                "fixture_account",
                "text/html",
                &instagram_conflict,
            ),
            "indeterminate",
        ),
        (
            "TikTok exact payload",
            synthetic_capture("TikTok", "fixture_account", "text/html", tiktok),
            "match",
        ),
        (
            "duplicate TikTok payloads",
            synthetic_capture("TikTok", "fixture_account", "text/html", &tiktok_duplicate),
            "indeterminate",
        ),
        ("challenge status header", challenge, "blocked"),
        (
            "challenge page",
            synthetic_capture(
                "GitHub",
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
                "GitHub",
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

fn client(request: &SearchRequest) -> Result<Client, String> {
    let timeout = u64::from(request.timeout_seconds).max(1);
    Client::builder()
        .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(timeout.min(CONNECT_SECONDS)))
        .timeout(Duration::from_secs(timeout.min(REQUEST_SECONDS)))
        .redirect(Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

/// Repeats checks in a browser window, for sites that only answer a real visitor.
pub fn search_in_window(
    request: &SearchRequest,
    cancel: &AtomicBool,
    emit: Emit,
) -> Result<Value, String> {
    let client = client(request)?;
    let (mut checks, mut profiles) = (Vec::new(), Vec::new());
    for name in &request.platforms {
        let site = sites::find(name)
            .filter(|site| site.windowed())
            .ok_or("This site can't be checked in a window.")?;
        let window = std::cell::RefCell::new(None);
        let send =
            |username: &str| visit_in_window(&mut window.borrow_mut(), site, username, cancel);
        let mut visitor = Visitor {
            site,
            cancel,
            send: &send,
            // The site may only hand the picture to the window that was let in.
            fetch_picture: &|url| {
                let bytes = window
                    .borrow_mut()
                    .as_mut()?
                    .load(url.as_str(), picture::MAX_BYTES as usize)
                    .ok()?;
                picture::from_bytes(url, &bytes)
            },
            harvest: &|username, id| harvest::collect(&client, site, username, id),
            closed_until: None,
            control: None,
        };
        for username in &request.usernames {
            let (mut check, profile) = visitor.check(username);
            if cancel.load(Ordering::Relaxed) {
                return Err("Search cancelled.".into());
            }
            check["method"] = json!("browser_window");
            emit(&check, profile.as_ref());
            checks.push(check);
            profiles.extend(profile);
        }
    }
    let unavailable = checks
        .iter()
        .filter(|check| !matches!(check["outcome"].as_str(), Some("match" | "not_found")))
        .count();
    Ok(json!({"profiles":profiles,"checks":checks,"unavailable":unavailable}))
}

fn visit_in_window(
    window: &mut Option<Window>,
    site: &'static Site,
    username: &str,
    cancel: &AtomicBool,
) -> Probe {
    let url = site.endpoint(username);
    let visit = match window {
        Some(window) => window.go(url.as_str()),
        None => Window::open(url.as_str(), cancel).map(|opened| *window = Some(opened)),
    }
    .and_then(|()| match window {
        Some(window) => window.settle(cancel, &|| {}),
        None => Err(String::new()),
    });
    match visit {
        Ok(visit) => read_visit(site, username, visit.code, &visit.html),
        Err(reason) => {
            // A window that was closed or got stuck is opened anew next time.
            *window = None;
            Probe {
                reason: Some(reason),
                ..Probe::without_response("window_failed")
            }
        }
    }
}

/// Reads a page the way the browser shows it.
fn read_visit(site: &'static Site, username: &str, code: u16, html: &str) -> Probe {
    let mut probe = Probe {
        code: Some(code),
        ..Probe::without_response(status_outcome(site, username, code, &HeaderMap::new()))
    };
    if code != 200 {
        // A visitor the site let in can take this at its word.
        if matches!(code, 404 | 410) {
            probe.outcome = "not_found";
        }
        return probe;
    }
    // The browser wraps a structured answer in a page of its own.
    let answer = (!site.html()).then(|| {
        let text = scraper::Selector::parse("pre").unwrap();
        scraper::Html::parse_document(html)
            .select(&text)
            .next()
            .map(|text| text.text().collect::<String>())
    });
    let (html, media) = match &answer {
        Some(Some(json)) => (json.as_str(), "application/json"),
        _ => (html, "text/html"),
    };
    let bytes = html.as_bytes();
    probe.outcome = decode_response(site, username, Some(media), bytes);
    if probe.outcome == "match" {
        probe.details = matched_details(site, bytes);
        probe.picture = profile_details::picture(site, html);
        probe.proof = Some(json!({"sha256":format!("{:x}", Sha256::digest(bytes)),
            "media_type":media,"body":html}));
    }
    probe
}

/// Receives each check, and the profile when it matched, as soon as it is known.
pub type Emit<'a> = &'a (dyn Fn(&Value, Option<&Value>) + Sync);

pub fn search(request: &SearchRequest, cancel: &AtomicBool, emit: Emit) -> Result<Value, String> {
    search_catalog(request, cancel, sites::all().iter().collect(), emit)
}

pub fn supplemental_search(
    request: &SearchRequest,
    cancel: &AtomicBool,
    emit: Emit,
) -> Result<Value, String> {
    search_catalog(request, cancel, supplemental_sites(), emit)
}

fn search_catalog(
    request: &SearchRequest,
    cancel: &AtomicBool,
    catalog: Vec<&'static Site>,
    emit: Emit,
) -> Result<Value, String> {
    let requested = |site: &Site| {
        request
            .platforms
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&site.name))
    };
    if request.platforms.iter().any(|name| {
        !catalog
            .iter()
            .any(|site| name.eq_ignore_ascii_case(&site.name))
    }) {
        return Err("Selected platform is unsupported by this engine.".into());
    }
    let selected: Vec<_> = catalog
        .into_iter()
        .filter(|site| request.platforms.is_empty() || requested(site))
        .collect();
    let client = client(request)?;

    // Each site gets its own thread, so a slow site never holds up the others.
    let results = thread::scope(|scope| {
        let handles: Vec<_> = selected
            .into_iter()
            .map(|site| {
                let client = &client;
                scope.spawn(move || {
                    let send = |username: &str| probe(client, site, username);
                    let fetch = |url| picture::fetch(client, url);
                    let harvest = |username: &str, id: Option<&str>| {
                        harvest::collect(client, site, username, id)
                    };
                    let mut visitor = Visitor {
                        site,
                        cancel,
                        send: &send,
                        fetch_picture: &fetch,
                        harvest: &harvest,
                        closed_until: None,
                        control: None,
                    };
                    let mut found = Vec::new();
                    for username in &request.usernames {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let result = visitor.check(username);
                        // A check interrupted by Cancel has not really been answered.
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        emit(&result.0, result.1.as_ref());
                        found.push(result);
                    }
                    found
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().map_err(|_| "Native check failed."))
            .collect::<Result<Vec<_>, _>>()
    })?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Search cancelled.".into());
    }
    let (checks, profiles): (Vec<_>, Vec<_>) = results.into_iter().flatten().unzip();
    let profiles: Vec<_> = profiles.into_iter().flatten().collect();
    let unavailable = checks
        .iter()
        .filter(|check| !matches!(check["outcome"].as_str(), Some("match" | "not_found")))
        .count();
    Ok(json!({"profiles":profiles,"checks":checks,"unavailable":unavailable}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn site(name: &str) -> &'static Site {
        sites::find(name).unwrap()
    }

    fn answer(outcome: &'static str, wait: Option<u64>) -> Probe {
        Probe {
            wait,
            ..Probe::without_response(outcome)
        }
    }

    /// Runs checks against scripted answers and returns them with the names asked for.
    fn visit(names: &[&str], reply: &dyn Fn(usize, &str) -> Probe) -> (Vec<Value>, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let send = |name: &str| {
            asked.borrow_mut().push(name.to_owned());
            reply(asked.borrow().len(), name)
        };
        let cancel = AtomicBool::new(false);
        let mut visitor = Visitor {
            site: site("GitHub"),
            cancel: &cancel,
            send: &send,
            fetch_picture: &|_| None,
            harvest: &|_, _| Vec::new(),
            closed_until: None,
            control: None,
        };
        let checks = names.iter().map(|name| visitor.check(name).0).collect();
        (checks, asked.into_inner())
    }

    #[test]
    fn a_site_that_claims_made_up_names_is_not_believed() {
        let (checks, asked) = visit(&["one", "two"], &|_, _| answer("match", None));
        assert!(
            checks
                .iter()
                .all(|check| check["outcome"] == "indeterminate"
                    && check["reliability_reason"] == "matched_made_up_username")
        );
        assert_eq!(asked.len(), 3, "the made-up name is asked once");

        let (checks, _) = visit(&["one"], &|_, name| {
            answer(if name == "one" { "match" } else { "not_found" }, None)
        });
        assert_eq!(checks[0]["outcome"], "match");
        assert_eq!(checks[0]["control"], "passed");
        let (checks, _) = visit(&["one"], &|_, name| {
            answer(if name == "one" { "match" } else { "blocked" }, None)
        });
        assert_eq!(checks[0]["outcome"], "match");
        assert_eq!(checks[0]["control"], "unclear");
        assert_ne!(made_up_name(), made_up_name());
    }

    #[test]
    fn a_page_seen_in_a_window_is_read_like_any_other() {
        let vsco = site("VSCO");
        let page = |name: &str| {
            format!(
                r#"<html><head><meta property="og:title" content="Fixture Person"><meta property="og:type" content="profile">
                <meta property="og:url" content="https://vsco.co/{name}/gallery"><meta property="profile:username" content="{name}">
                <link rel="canonical" href="https://vsco.co/{name}/gallery"></head></html>"#
            )
        };
        assert_ne!(
            read_visit(vsco, "fixture", 200, &page("somebody")).outcome,
            "match"
        );
        assert_eq!(read_visit(vsco, "fixture", 404, "").outcome, "not_found");
        assert_eq!(read_visit(vsco, "fixture", 403, "").outcome, "blocked");
        let found = read_visit(vsco, "fixture", 200, &page("fixture"));
        assert_eq!(found.outcome, "match");
        assert!(found.details.is_some() && found.proof.is_some());
    }

    #[test]
    fn bare_names_are_completed_where_the_site_needs_it() {
        let asked = RefCell::new(Vec::new());
        let send = |name: &str| {
            asked.borrow_mut().push(name.to_owned());
            answer(
                if asked.borrow().len() == 1 {
                    "match"
                } else {
                    "not_found"
                },
                None,
            )
        };
        let cancel = AtomicBool::new(false);
        let mut visitor = Visitor {
            site: site("Bluesky"),
            cancel: &cancel,
            send: &send,
            fetch_picture: &|_| None,
            harvest: &|_, _| Vec::new(),
            closed_until: None,
            control: None,
        };
        let (check, profile) = visitor.check("fixture");
        assert_eq!(check["username"], "fixture.bsky.social");
        assert_eq!(
            profile.unwrap()["url"],
            "https://bsky.app/profile/fixture.bsky.social"
        );
        visitor.check("example.org");
        let asked = asked.into_inner();
        assert!(asked[1].ends_with(".bsky.social"));
        assert_eq!(asked[2], "example.org");
        // Both spellings count as the same planned check.
        let short = json!({"platform":"Bluesky","username":"fixture"});
        assert_eq!(
            crate::investigation::account_key(&check),
            crate::investigation::account_key(&short)
        );
    }

    #[test]
    fn requested_pauses_are_honored_once_then_the_site_is_left_alone() {
        let (checks, asked) = visit(&["one"], &|count, _| {
            if count == 1 {
                answer("rate_limited", Some(0))
            } else {
                answer("not_found", None)
            }
        });
        assert_eq!(checks[0]["outcome"], "not_found");
        assert_eq!(asked, ["one", "one"]);

        let (checks, asked) = visit(&["one", "two"], &|_, _| answer("rate_limited", Some(3_000)));
        assert_eq!(
            asked,
            ["one"],
            "a long pause is reported instead of waited out"
        );
        assert_eq!(checks[1]["outcome"], "rate_limited");
        assert!(checks[1]["retry_after_seconds"].as_u64().unwrap() > 2_900);

        let mut headers = HeaderMap::new();
        assert_eq!(requested_wait(&headers, 1_000), None);
        headers.insert("x-ratelimit-reset", "1060".parse().unwrap());
        assert_eq!(requested_wait(&headers, 1_000), Some(60));
        headers.insert("retry-after", "5".parse().unwrap());
        assert_eq!(requested_wait(&headers, 1_000), Some(5));
    }

    #[test]
    fn youtube_requires_the_requested_handle() {
        let page = r#"<meta property="og:url" content="https://www.youtube.com/channel/UCabcdefghijklmnopqrstuv"><script>{"vanityChannelUrl":"http://www.youtube.com/@Fixture"}</script>"#;
        assert_eq!(youtube_outcome("fixture", page), "match");
        assert_eq!(youtube_outcome("other", page), "indeterminate");
        assert_eq!(
            youtube_outcome("fixture", "<title>Before you continue</title>"),
            "indeterminate"
        );
    }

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
            (site("Twitch"), "https://www.twitch.tv/example"),
            (site("Spotify"), "https://open.spotify.com/user/example"),
            (site("VSCO"), "https://vsco.co/example/gallery"),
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

    fn read(name: &str, username: &str, media: &str, body: &str) -> &'static str {
        decode_response(site(name), username, Some(media), body.as_bytes())
    }

    #[test]
    fn telegram_tells_taken_from_free_names() {
        let page = |inner: &str| {
            format!(
                r#"<meta name="twitter:app:url:iphone" content="tg://resolve?domain=fixture">{inner}"#
            )
        };
        let taken = page(r#"<div class="tgme_page_title"><span>Fixture Person</span></div>"#);
        let free = page(r#"<div class="tgme_page_icon"></div>"#);
        assert_eq!(read("Telegram", "Fixture", "text/html", &taken), "match");
        assert_eq!(
            read("Telegram", "other", "text/html", &taken),
            "indeterminate"
        );
        assert_eq!(read("Telegram", "fixture", "text/html", &free), "not_found");
        assert_eq!(
            read("Telegram", "fixture", "text/html", &page("")),
            "indeterminate"
        );
    }

    #[test]
    fn feeds_must_belong_to_the_requested_account() {
        let feed = r#"<?xml version="1.0"?><rss><channel><title><![CDATA[Stories by Fix &amp; Co on Medium]]></title>
            <link>https://medium.com/@fixture?source=rss-1</link><item><link>https://medium.com/@other</link></item></channel></rss>"#;
        assert_eq!(read("Medium", "fixture", "text/xml", feed), "match");
        assert_eq!(read("Medium", "other", "text/xml", feed), "indeterminate");
        assert_eq!(
            read("Medium", "fixture", "text/html", feed),
            "indeterminate"
        );
        let details = matched_details(site("Medium"), feed.as_bytes()).unwrap();
        assert_eq!(details.display_name.as_deref(), Some("Fix & Co"));
        assert!(!site("Medium").windowed());
    }

    #[test]
    fn page_checks_need_the_exact_account() {
        let page = |kind: &str, url: &str, title: &str| {
            format!(
                r#"<meta property="og:type" content="{kind}"><meta property="og:url" content="{url}">
                <meta property="og:title" content="{title}"><link rel="canonical" href="{url}">"#
            )
        };
        for (name, kind, url, title) in [
            (
                "Threads",
                "profile",
                "https://www.threads.com/@fixture",
                "Fix (@fixture) • Threads",
            ),
            (
                "Venmo",
                "summary_large_image",
                "https://account.venmo.com/u/fixture",
                "Fix | @fixture",
            ),
            (
                "Snapchat",
                "website",
                "https://www.snapchat.com/@fixture",
                "Fix on Snapchat",
            ),
            (
                "Pinterest",
                "profile",
                "https://www.pinterest.com/fixture/",
                "Fix (fixture) - Profile | Pinterest",
            ),
            (
                "LinkedIn",
                "profile",
                "https://www.linkedin.com/in/fixture",
                "Fix | LinkedIn",
            ),
        ] {
            let html = page(kind, url, title);
            assert_eq!(read(name, "fixture", "text/html", &html), "match", "{name}");
            assert_eq!(
                read(name, "other", "text/html", &html),
                "indeterminate",
                "{name}"
            );
            let details = matched_details(site(name), html.as_bytes()).unwrap();
            assert_eq!(details.display_name.as_deref(), Some("Fix"), "{name}");
        }
        // Another name that only starts the same.
        let html = page(
            "profile",
            "https://www.threads.com/@fixture",
            "Fix (@fixture2)",
        );
        assert_eq!(
            read("Threads", "fixture", "text/html", &html),
            "indeterminate"
        );
        let missing = r#"<script>{"[[\"username\",\"fixture\"]]":{"fetching":false,"error":{"message":"404 - x"}}}</script>"#;
        assert_eq!(
            read("Pinterest", "fixture", "text/html", missing),
            "not_found"
        );
        assert_eq!(
            read("Pinterest", "other", "text/html", missing),
            "indeterminate"
        );
    }

    #[test]
    fn added_apis_name_the_account() {
        let archive = r#"{"result":{"identifier":"@fixture","mediatype":"account"}}"#;
        assert_eq!(
            read("Archive.org", "Fixture", "application/json", archive),
            "match"
        );
        assert!(
            site("Archive.org")
                .endpoint("Fixture")
                .path()
                .contains("@fixture")
        );
        let missing = r#"{"error":"Couldn't locate item '@fixture'"}"#;
        assert_eq!(
            read("Archive.org", "fixture", "application/json", missing),
            "not_found"
        );
        let reddit = r#"{"kind":"t2","data":{"name":"fixture","created_utc":951782400.0}}"#;
        assert_eq!(
            read("Reddit", "other", "application/json", reddit),
            "indeterminate"
        );
        // The browser shows the same answer inside a page.
        let shown = format!("<html><body><pre>{reddit}</pre></body></html>");
        let found = read_visit(site("Reddit"), "fixture", 200, &shown);
        assert_eq!(found.outcome, "match");
        assert_eq!(found.details.unwrap().joined.as_deref(), Some("2000-02-29"));
        let blocked = read_visit(site("Reddit"), "fixture", 200, "<html>blocked</html>");
        assert_eq!(blocked.outcome, "indeterminate");
        assert_eq!(
            status_outcome(site("LinkedIn"), "fixture", 429, &HeaderMap::new()),
            "blocked"
        );
    }

    #[test]
    #[ignore = "asks the real sites"]
    fn live_added_sites_know_a_real_account_from_a_made_up_one() {
        let mut wrong = Vec::new();
        for name in [
            "Kick",
            "Substack",
            "Archive.org",
            "Telegram",
            "Pinterest",
            "Linktree",
            "Venmo",
            "Reddit",
            "Snapchat",
            "Letterboxd",
            "LinkedIn",
            "Medium",
            "Threads",
            "PayPal.Me",
            "Revolut",
            "eToro",
            "StreamElements",
            "Streamlabs",
            "DonationAlerts",
            "Tinder",
            "LINE",
            "OK.ru",
            "Zhihu",
            "GETTR",
            "Boosty",
            "TwitCasting",
            "BitChute",
            "Steemit",
            "Neocities",
            "Bio Site",
            "Bio Link",
            "mssg.me",
            "FACEIT",
            "Game Jolt",
            "Habbo.es",
            "BandLab",
            "stats.fm",
            "Peerlist",
            "Codementor",
            "iNaturalist",
            "Vivino",
            "Zomato",
        ] {
            let request = SearchRequest {
                usernames: vec![site(name).known.clone(), made_up_name()],
                platforms: vec![name.into()],
                timeout_seconds: 12,
            };
            let answer = search(&request, &AtomicBool::new(false), &|_, _| {}).unwrap();
            let outcome = |index: usize| answer["checks"][index]["outcome"].as_str().unwrap();
            println!(
                "{name}: {} / {} (control {}) {}",
                outcome(0),
                outcome(1),
                answer["checks"][0]["control"],
                answer["profiles"][0]["details"]
            );
            if outcome(1) == "match" || matches!(outcome(0), "not_found" | "indeterminate") {
                wrong.push(name);
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn a_page_must_name_the_account_and_no_other() {
        let line = site("LINE");
        let page = |name: &str| format!("<img src=\"https://qr.example/gs/M_{name}_GW.png\">");
        let read =
            |body: &str| decode_response(line, "fixture", Some("text/html"), body.as_bytes());
        assert_eq!(read(&page("Fixture")), "match");
        assert_eq!(read(&page("fixture_two")), "indeterminate");
        assert_eq!(read(&(page("fixture") + &page("other"))), "indeterminate");
        assert_eq!(read("<title>Add LINE friend</title>"), "indeterminate");
        let paypal = site("PayPal.Me");
        for (body, outcome) in [
            (r#"{"paypalmeSlugName":"fixture"}"#, "match"),
            (
                r#"<meta property="og:title" content="Get your very own PayPal.Me link" />"#,
                "not_found",
            ),
        ] {
            assert_eq!(
                decode_response(paypal, "fixture", Some("text/html"), body.as_bytes()),
                outcome
            );
        }
    }

    #[test]
    fn posted_questions_and_stated_absences_are_read() {
        assert_eq!(
            site("BitChute").question("fixture").as_deref(),
            Some(r#"{"channel_id":"fixture"}"#)
        );
        assert_eq!(site("GitHub").question("fixture"), None);
        for (name, status, body) in [
            (
                "DonationAlerts",
                202,
                json!({"message":"User id fixture does not exist"}),
            ),
            ("GETTR", 400, json!({"error":{"code":"E_USER_NOTFOUND"}})),
            (
                "Steemit",
                200,
                json!({"user":"No account found","status":"404"}),
            ),
        ] {
            assert_eq!(site(name).stated_outcome(status, &body), Some("not_found"));
        }
    }

    #[test]
    fn new_api_checks_validate_returned_identifiers() {
        assert_eq!(
            site("Bluesky").decode(
                "example.test",
                &json!({"handle":"example.test", "did":"did:plc:fixture"})
            ),
            "match"
        );
        assert_eq!(
            site("Bluesky").decode(
                "example.test",
                &json!({"handle":"other.test", "did":"did:plc:fixture"})
            ),
            "indeterminate"
        );
        assert!(!site("Bluesky").valid("example"));
        assert!(site("Bluesky").valid("example.test"));
        assert_eq!(
            site("X").decode(
                "fixture",
                &json!({"data":{"username":"fixture","id":"123"}})
            ),
            "match"
        );
        assert_eq!(
            site("X").decode("fixture", &json!({"data":{"username":"other","id":"123"}})),
            "indeterminate"
        );
        assert_eq!(
            site("Last.fm").decode("fixture", &json!({"error":10})),
            "authentication_required"
        );
        assert_eq!(
            site("Last.fm").decode("fixture", &json!({"error":29})),
            "rate_limited"
        );
        assert_eq!(
            site("Last.fm").decode(
                "fixture",
                &json!({"user":{"name":"fixture","url":"https://www.last.fm/user/fixture"}})
            ),
            "match"
        );
        assert_eq!(
            site("Steam").decode(
                "fixture",
                &json!({"response":{"success":1,"steamid":"12345678901234567"}})
            ),
            "match"
        );
        assert_eq!(
            site("Steam").decode(
                "fixture",
                &json!({"response":{"success":42,"message":"No match"}})
            ),
            "not_found"
        );
        assert_eq!(
            site("Steam").decode(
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
            site("GitHub").decode("Example", &json!({"login":"example", "id":7})),
            "match"
        );
        assert_eq!(
            site("GitHub").decode("Example", &json!({"login":"different"})),
            "indeterminate"
        );
        assert_eq!(site("GitLab").decode("Example", &json!([])), "not_found");
        assert_eq!(
            site("GitLab").decode("Example", &json!([{"username":"example2"}])),
            "indeterminate"
        );
        assert_eq!(
            site("Hacker News").decode("Example", &json!({"id":"example"})),
            "indeterminate"
        );
        assert_eq!(
            site("Hacker News").decode("Example", &Value::Null),
            "not_found"
        );
        assert!(!site("GitHub").valid("example/other"));
        assert!(!site("GitHub").valid(".."));
    }

    #[test]
    fn supplemental_apis_require_exact_returned_account_identifiers() {
        for platform in [site("Codeberg"), site("Gitea")] {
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
            site("DEV Community").decode("Fixture", &json!({"username":"fixture","id":9})),
            "match"
        );
        assert_eq!(
            site("DEV Community").decode("Fixture", &json!({"username":"other","id":9})),
            "indeterminate"
        );
        assert_eq!(
            site("Wikipedia").decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Fixture","userid":42}]}})
            ),
            "match"
        );
        assert_eq!(
            site("Wikipedia").decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Fixture","missing":""}]}})
            ),
            "not_found"
        );
        assert_eq!(
            site("Wikipedia").decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Fixture","invalid":""}]}})
            ),
            "unsupported_username"
        );
        assert_eq!(
            site("Wikipedia").decode(
                "Fixture",
                &json!({"query":{"users":[{"name":"Other","userid":42}]}})
            ),
            "indeterminate"
        );
    }
}
