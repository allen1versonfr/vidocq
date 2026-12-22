use std::{collections::BTreeSet, path::Path};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub struct Calibration {
    suspect: BTreeSet<String>,
    pub digest: String,
}

fn platform(name: &Value) -> Option<String> {
    name.as_str()
        .filter(|name| !name.trim().is_empty())
        .map(|name| name.trim().to_lowercase())
}

impl Calibration {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err("Calibration file is too large.".into());
        }
        let data: Value =
            serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
                .map_err(|error| error.to_string())?;
        let suspect = suspect_platforms(&data)?;
        Ok(Self {
            suspect,
            digest: format!("{:x}", Sha256::digest(&bytes)),
        })
    }

    pub fn count(&self) -> usize {
        self.suspect.len()
    }

    pub fn apply(&self, reply: &mut Value) -> Result<(), String> {
        let checks = reply["checks"]
            .as_array_mut()
            .ok_or("Invalid engine checks.")?;
        let mut downgraded = 0;
        let mut rejected = BTreeSet::new();
        for check in checks {
            if check["outcome"] == "match"
                && let Some(platform) = platform(&check["platform"])
                && self.suspect.contains(&platform)
                && let Some(username) = check["username"].as_str()
            {
                rejected.insert((platform, username.to_lowercase()));
                check["outcome"] = json!("indeterminate");
                check["reliability_reason"] = json!("matched_all_control_handles");
                downgraded += 1;
            }
        }
        let profiles = reply["profiles"]
            .as_array_mut()
            .ok_or("Invalid engine profiles.")?;
        profiles.retain(|profile| {
            let Some(platform) = platform(&profile["platform"]) else {
                return true;
            };
            let Some(username) = profile["username"].as_str() else {
                return true;
            };
            !rejected.contains(&(platform, username.to_lowercase()))
        });
        let unavailable = reply["unavailable"]
            .as_u64()
            .ok_or("Invalid engine availability count.")?;
        reply["unavailable"] = json!(unavailable + downgraded);
        Ok(())
    }
}

fn suspect_platforms(data: &Value) -> Result<BTreeSet<String>, String> {
    if data["policy"] != "three-independent-random-control-handles" {
        return Err("Unsupported calibration policy.".into());
    }
    let results = data["results"]
        .as_array()
        .ok_or("Calibration results are missing.")?;
    if results.len() != 3 {
        return Err("Calibration requires three independent control handles.".into());
    }
    let mut handles = BTreeSet::new();
    let mut suspect: Option<BTreeSet<String>> = None;
    let mut catalog: Option<BTreeSet<String>> = None;
    for result in results {
        let handle = result["control"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or("Invalid control handle.")?;
        if !handles.insert(handle.to_lowercase()) {
            return Err("Calibration control handles must be distinct.".into());
        }
        let checks = result["checks"]
            .as_array()
            .ok_or("Calibration checks are missing.")?;
        let mut sites = BTreeSet::new();
        let mut matches = BTreeSet::new();
        for check in checks {
            let platform = platform(&check["platform"]).ok_or("Invalid calibration platform.")?;
            if check["username"].as_str() != Some(handle)
                || !sites.insert(platform.clone())
                || !check["outcome"].is_string()
            {
                return Err("Calibration contains an invalid or duplicate control check.".into());
            }
            if check["outcome"] == "match" {
                matches.insert(platform);
            }
        }
        if sites.is_empty() || catalog.as_ref().is_some_and(|previous| previous != &sites) {
            return Err("Control runs must cover the same nonempty catalog.".into());
        }
        catalog = Some(sites);
        suspect = Some(match suspect {
            Some(previous) => previous.intersection(&matches).cloned().collect(),
            None => matches,
        });
    }
    Ok(suspect.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_must_agree_and_filter_retains_other_profiles() {
        let data = json!({"policy":"three-independent-random-control-handles","results":[
            {"control":"fake1","checks":[{"platform":"Unreliable","username":"fake1","outcome":"match"},{"platform":"Other","username":"fake1","outcome":"match"}]},
            {"control":"fake2","checks":[{"platform":"Unreliable","username":"fake2","outcome":"match"},{"platform":"Other","username":"fake2","outcome":"not_found"}]},
            {"control":"fake3","checks":[{"platform":"Unreliable","username":"fake3","outcome":"match"},{"platform":"Other","username":"fake3","outcome":"match"}]}
        ]});
        let suspect = suspect_platforms(&data).unwrap();
        assert_eq!(suspect, BTreeSet::from(["unreliable".to_owned()]));
        let calibration = Calibration {
            suspect,
            digest: "test".into(),
        };
        let mut reply = json!({"unavailable":0,"checks":[
            {"platform":"Unreliable","username":"fixture","outcome":"match"},
            {"platform":"Other","username":"fixture","outcome":"match"}
        ],"profiles":[
            {"platform":"Unreliable","username":"fixture","url":"https://example.invalid/fixture"},
            {"platform":"Other","username":"fixture","url":"https://example.invalid/fixture"}
        ]});
        calibration.apply(&mut reply).unwrap();
        assert_eq!(reply["profiles"].as_array().unwrap().len(), 1);
        assert_eq!(reply["profiles"][0]["platform"], "Other");
        assert_eq!(reply["checks"][0]["outcome"], "indeterminate");
        assert_eq!(reply["unavailable"], 1);
    }
}
