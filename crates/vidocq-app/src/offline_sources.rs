use reqwest::Url;
use serde_json::{Value, json};
use vidocq_benchmark::Counts;

/// Additional response formats accepted only by the offline artifact reviewer.
#[derive(Clone, Copy)]
pub(crate) enum Provider {
    YouTubeChannel,
    StackOverflow,
    GitHubOrganization,
    MastodonInstance,
}

pub(crate) const PROVIDERS: [Provider; 4] = [
    Provider::YouTubeChannel,
    Provider::StackOverflow,
    Provider::GitHubOrganization,
    Provider::MastodonInstance,
];

fn positive_id(value: &Value) -> bool {
    value.as_u64().is_some_and(|id| id > 0)
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|value| !value.trim().is_empty())
}

fn ascii_identifier(input: &str) -> bool {
    !input.is_empty()
        && input.len() <= 100
        && input
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn domain(input: &str) -> bool {
    input.len() <= 253
        && input.contains('.')
        && input.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

impl Provider {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::YouTubeChannel => "YouTube channel",
            Self::StackOverflow => "Stack Overflow",
            Self::GitHubOrganization => "GitHub organization",
            Self::MastodonInstance => "Mastodon instance",
        }
    }

    pub(crate) fn source_matches(self, source: &Url, identifier: &str) -> bool {
        if source.scheme() != "https"
            || !source.username().is_empty()
            || source.password().is_some()
            || source.port().is_some()
            || source.fragment().is_some()
        {
            return false;
        }
        let query: Vec<_> = source.query_pairs().collect();
        match self {
            Self::YouTubeChannel => {
                identifier.len() == 24
                    && identifier.starts_with("UC")
                    && ascii_identifier(identifier)
                    && matches!(
                        source.host_str(),
                        Some("www.googleapis.com" | "youtube.googleapis.com")
                    )
                    && source.path() == "/youtube/v3/channels"
                    && query.len() == 2
                    && query
                        .iter()
                        .any(|(key, value)| key == "id" && value == identifier)
                    && query.iter().any(|(key, value)| {
                        key == "part"
                            && matches!(
                                value.as_ref(),
                                "id" | "snippet" | "id,snippet" | "snippet,id"
                            )
                    })
            }
            Self::StackOverflow => {
                identifier
                    .parse::<u64>()
                    .is_ok_and(|id| id > 0 && id.to_string() == identifier)
                    && source.host_str() == Some("api.stackexchange.com")
                    && source.path() == format!("/2.3/users/{identifier}")
                    && query.len() == 1
                    && query[0].0 == "site"
                    && query[0].1 == "stackoverflow"
            }
            Self::GitHubOrganization => {
                ascii_identifier(identifier)
                    && source.host_str() == Some("api.github.com")
                    && source
                        .path()
                        .eq_ignore_ascii_case(&format!("/orgs/{identifier}"))
                    && source.query().is_none()
            }
            Self::MastodonInstance => {
                domain(identifier)
                    && source
                        .host_str()
                        .is_some_and(|host| host.eq_ignore_ascii_case(identifier))
                    && source.path() == "/api/v2/instance"
                    && source.query().is_none()
            }
        }
    }

    pub(crate) fn decode(self, identifier: &str, body: &Value, source: &Url) -> &'static str {
        // Error envelopes are distinct from an empty, valid response.
        if body.get("error").is_some()
            || body.get("error_id").is_some()
            || body.get("errors").is_some()
        {
            return "indeterminate";
        }
        let matched = match self {
            Self::YouTubeChannel => {
                if body["kind"] != "youtube#channelListResponse" {
                    return "indeterminate";
                }
                let Some(items) = body["items"].as_array() else {
                    return "indeterminate";
                };
                if items.is_empty() && body["pageInfo"]["totalResults"].as_u64() == Some(0) {
                    return "not_found";
                }
                matches!(items.as_slice(), [item] if item["kind"] == "youtube#channel" && item["id"].as_str() == Some(identifier))
            }
            Self::StackOverflow => {
                let Some(items) = body["items"].as_array() else {
                    return "indeterminate";
                };
                if body["has_more"].as_bool() != Some(false) {
                    return "indeterminate";
                }
                if items.is_empty() {
                    return "not_found";
                }
                let Ok(id) = identifier.parse::<u64>() else {
                    return "indeterminate";
                };
                matches!(items.as_slice(), [item] if item["user_id"].as_u64() == Some(id)
                && item["link"].as_str().and_then(|value| Url::parse(value).ok()).is_some_and(|url| {
                    url.scheme() == "https" && url.host_str() == Some("stackoverflow.com") && url.username().is_empty()
                        && url.password().is_none() && url.port().is_none() && url.query().is_none() && url.fragment().is_none()
                        && url.path_segments().is_some_and(|mut parts| parts.next() == Some("users") && parts.next() == Some(identifier))
                }))
            }
            Self::GitHubOrganization => {
                body["type"] == "Organization"
                    && positive_id(&body["id"])
                    && body["login"]
                        .as_str()
                        .is_some_and(|login| login.eq_ignore_ascii_case(identifier))
                    && body["url"]
                        .as_str()
                        .and_then(|value| Url::parse(value).ok())
                        .is_some_and(|url| &url == source)
            }
            Self::MastodonInstance => {
                body["domain"]
                    .as_str()
                    .is_some_and(|host| host.eq_ignore_ascii_case(identifier))
                    && nonempty(&body["title"])
                    && nonempty(&body["version"])
            }
        };
        if matched { "match" } else { "indeterminate" }
    }
}

pub(crate) fn fixture_report() -> Result<Value, String> {
    const CHANNEL: &str = "UCfixture000000000000000";
    let examples = [
        (
            Provider::YouTubeChannel,
            CHANNEL,
            format!("https://www.googleapis.com/youtube/v3/channels?part=id&id={CHANNEL}"),
            json!({"kind":"youtube#channelListResponse","items":[{"kind":"youtube#channel","id":CHANNEL}]}),
        ),
        (
            Provider::StackOverflow,
            "123",
            "https://api.stackexchange.com/2.3/users/123?site=stackoverflow".into(),
            json!({"has_more":false,"items":[{"user_id":123,"link":"https://stackoverflow.com/users/123/fixture"}]}),
        ),
        (
            Provider::GitHubOrganization,
            "fixture-org",
            "https://api.github.com/orgs/fixture-org".into(),
            json!({"type":"Organization","id":123,"login":"fixture-org","url":"https://api.github.com/orgs/fixture-org"}),
        ),
        (
            Provider::MastodonInstance,
            "fixture.invalid",
            "https://fixture.invalid/api/v2/instance".into(),
            json!({"domain":"fixture.invalid","title":"Fixture","version":"4.5.0"}),
        ),
    ];
    let mut counts = Counts::default();
    let mut results = Vec::new();
    let mut correct = 0;
    for (provider, identifier, source, body) in examples {
        let capture = |body: Value, status: u16, media: &str| json!({"platform":provider.name(),"identifier":identifier,"source_url":source,"http_status":status,"content_type":media,"body":body.to_string()});
        let mut mixed = body.clone();
        mixed["error"] = json!({"message":"synthetic error"});
        let mut wrong = body.clone();
        match provider {
            Provider::YouTubeChannel => wrong["items"][0]["id"] = json!("UCwrong"),
            Provider::StackOverflow => wrong["items"][0]["user_id"] = json!(999),
            Provider::GitHubOrganization => wrong["type"] = json!("User"),
            Provider::MastodonInstance => wrong["domain"] = json!("other.invalid"),
        }
        for (name, capture, expected) in [
            (
                "exact supplied identifier",
                capture(body.clone(), 200, "application/json"),
                "match",
            ),
            (
                "conflicting or wrong identifier",
                capture(wrong, 200, "application/json"),
                "indeterminate",
            ),
            (
                "error envelope containing identity",
                capture(mixed, 200, "application/json"),
                "indeterminate",
            ),
            (
                "unexpected content type",
                capture(body.clone(), 200, "text/plain"),
                "indeterminate",
            ),
            (
                "rate limiting",
                capture(body.clone(), 429, "application/json"),
                "rate_limited",
            ),
            (
                "unavailable service",
                capture(body, 503, "application/json"),
                "unavailable",
            ),
        ] {
            let report = crate::native::review_capture(&capture)?;
            let observed = report["outcome"].as_str().unwrap_or_default();
            correct += usize::from(observed == expected);
            if expected == "match" {
                counts.eligible_confirmed += 1;
                counts.eligible_active += 1;
            }
            if observed == "match" {
                if expected == "match" {
                    counts.confirmed_found += 1;
                    counts.active_found += 1;
                } else {
                    counts.unexpected += 1;
                }
            }
            results.push(json!({"platform":provider.name(),"case":name,"expected":expected,"observed":observed}));
        }
    }
    Ok(
        json!({"suite":"synthetic-native-supplied-platforms-v1","application_version":env!("CARGO_PKG_VERSION"),"cases":results.len(),"correct_cases":correct,"counts":counts,"scores":counts.scores(),"results":results,"network_requests":0}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_platform_fixtures_pass() {
        let report = fixture_report().unwrap();
        assert_eq!(report["cases"], 24);
        assert_eq!(report["correct_cases"], report["cases"]);
        assert_eq!(report["scores"]["precision"], 1.0);
    }

    #[test]
    fn captures_reject_credentials_wrong_paths_and_hosts() {
        let source = Url::parse("https://fixture.invalid/api/v2/instance").unwrap();
        assert!(Provider::MastodonInstance.source_matches(&source, "fixture.invalid"));
        assert!(!Provider::MastodonInstance.source_matches(&source, "other.invalid"));
        for address in [
            "https://user:secret@api.github.com/orgs/fixture",
            "https://api.github.com/orgs/fixture?token=fixture",
            "https://api.github.com.evil.invalid/orgs/fixture",
            "https://api.github.com/users/fixture",
        ] {
            assert!(
                !Provider::GitHubOrganization
                    .source_matches(&Url::parse(address).unwrap(), "fixture")
            );
        }
        let source = Url::parse(
            "https://api.stackexchange.com/2.3/users/123?site=stackoverflow&key=fixture",
        )
        .unwrap();
        assert!(!Provider::StackOverflow.source_matches(&source, "123"));
    }
}
