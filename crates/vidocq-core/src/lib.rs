use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, Serialize)]
pub struct SearchRequest {
    pub usernames: Vec<String>,
    pub platforms: Vec<String>,
    pub timeout_seconds: u32,
}

/// Public, self-described fields returned with a matched profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joined: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Url>,
    /// Links from other pages of the account, such as its panels and video descriptions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub found_links: Vec<FoundLink>,
    /// Numbers the profile shows. None means that they were not read, which is not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub followers: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub following: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posts: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub likes: Option<u64>,
    /// None means that the site did not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
}

/// A link and the page that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct FoundLink {
    pub url: Url,
    pub source: Url,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProfileMatch {
    pub platform: String,
    pub username: String,
    pub url: Url,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<ProfileDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
}

/// A profile picture reduced to a small copy and a fingerprint of its overall look.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Picture {
    pub url: Url,
    pub hash: String,
    /// Base64 JPEG.
    pub small: String,
}

/// Exactly what the site answered when the match was found.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Proof {
    pub sha256: String,
    pub media_type: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct EngineSource {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Discovery {
    pub profile: ProfileMatch,
    pub identity_status: IdentityStatus,
    pub sources: BTreeSet<EngineSource>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityStatus {
    Unverified,
}

#[derive(Debug)]
pub enum SearchError {
    Cancelled,
    Engine(String),
}

pub trait DiscoveryEngine: Send + Sync {
    fn source(&self) -> EngineSource;

    fn search(
        &self,
        request: &SearchRequest,
        cancelled: &AtomicBool,
        emit: &mut dyn FnMut(ProfileMatch),
    ) -> Result<(), SearchError>;
}

/// Whether two URLs are known spellings of the same profile address.
pub fn same_profile(first: &Url, second: &Url) -> bool {
    profile_key(first) == profile_key(second)
}

fn profile_key(url: &Url) -> String {
    let mut canonical = url.clone();
    canonical.set_fragment(None);
    let retained: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| !key.starts_with("utm_") && key != "igsh")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if url.query_pairs().count() != retained.len() {
        canonical.set_query(None);
        if !retained.is_empty() {
            canonical.query_pairs_mut().extend_pairs(retained);
        }
    }

    let host = url.host_str().unwrap_or_default();
    let path = url.path().trim_end_matches('/');
    let handle = path
        .strip_prefix('/')
        .filter(|handle| !handle.is_empty() && !handle.contains('/'));
    if let Some(handle) = handle {
        let platform = match host {
            "twitter.com" | "www.twitter.com" | "x.com" | "www.x.com" => Some("x"),
            "github.com" | "www.github.com" => Some("github"),
            "instagram.com" | "www.instagram.com" => Some("instagram"),
            _ => None,
        };
        if let Some(platform) = platform {
            return format!(
                "{platform}:{}?{}",
                handle.to_ascii_lowercase(),
                canonical.query().unwrap_or_default()
            );
        }
    }

    canonical.into()
}

pub fn normalize_username(username: &str) -> &str {
    username.trim().trim_start_matches('@')
}

pub fn normalize_discoveries(
    matches: impl IntoIterator<Item = (ProfileMatch, EngineSource)>,
    seeds: &[Url],
) -> Vec<Discovery> {
    let seed_keys: BTreeSet<_> = seeds.iter().map(profile_key).collect();
    let mut discoveries = BTreeMap::new();
    for (mut profile, source) in matches {
        if !matches!(profile.url.scheme(), "http" | "https")
            || profile.url.host_str().is_none()
            || !profile.url.username().is_empty()
            || profile.url.password().is_some()
        {
            continue;
        }

        let key = profile_key(&profile.url);
        if seed_keys.contains(&key) {
            continue;
        }

        profile.username = normalize_username(&profile.username).to_owned();
        profile.platform = match profile.platform.trim().to_ascii_lowercase().as_str() {
            "twitter" => "x".to_owned(),
            name => name.to_owned(),
        };
        let discovery = discoveries.entry(key).or_insert_with(|| Discovery {
            profile,
            identity_status: IdentityStatus::Unverified,
            sources: BTreeSet::new(),
        });
        discovery.sources.insert(source);
    }
    discoveries.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(url: &str, engine: &str) -> (ProfileMatch, EngineSource) {
        (
            ProfileMatch {
                platform: "Twitter".into(),
                username: "@Example".into(),
                url: Url::parse(url).unwrap(),
                details: None,
                picture: None,
                proof: None,
            },
            EngineSource {
                name: engine.into(),
                version: "1".into(),
            },
        )
    }

    #[test]
    fn aliases_deduplicate_and_preserve_provenance() {
        let matches = [
            found("https://twitter.com/Example/?utm_source=test", "first"),
            found("https://x.com/example", "second"),
        ];
        let discoveries = normalize_discoveries(matches, &[]);
        assert_eq!(discoveries.len(), 1);
        assert_eq!(discoveries[0].sources.len(), 2);
        assert_eq!(discoveries[0].profile.username, "Example");
    }

    #[test]
    fn equivalent_seed_cannot_count_as_a_discovery() {
        let matches = [found("https://x.com/example/", "first")];
        let seeds = [Url::parse("https://twitter.com/Example").unwrap()];
        assert!(normalize_discoveries(matches, &seeds).is_empty());
    }

    #[test]
    fn unknown_hosts_preserve_case_and_identity_query() {
        let matches = [
            found("https://example.org/Profile?id=1", "first"),
            found("https://example.org/profile?id=1", "first"),
            found("https://example.org/Profile?id=2", "first"),
        ];
        assert_eq!(normalize_discoveries(matches, &[]).len(), 3);
    }
}
