use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ObservationKey {
    pub case: String,
    pub platform: String,
    pub identifier: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Assessment {
    Correct,
    Incorrect,
    Uncertain,
}

impl Assessment {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Correct => "Correct",
            Self::Incorrect => "Incorrect",
            Self::Uncertain => "Uncertain",
        }
    }

    fn stored(self) -> &'static str {
        match self {
            Self::Correct => "correct",
            Self::Incorrect => "incorrect",
            Self::Uncertain => "uncertain",
        }
    }

    fn parse(value: &str) -> rusqlite::Result<Self> {
        match value {
            "correct" => Ok(Self::Correct),
            "incorrect" => Ok(Self::Incorrect),
            "uncertain" => Ok(Self::Uncertain),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Observation {
    pub key: ObservationKey,
    pub outcome: &'static str,
}

fn fixture_identifier(value: &str) -> bool {
    value.starts_with("fixture-")
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn fixture_case(value: &str) -> bool {
    (value.starts_with("fictional-") || value.starts_with("fixture-"))
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn observations(report: &Value) -> Result<(&str, Vec<Observation>), String> {
    if report["suite"] != "synthetic-account-replay-v1" {
        return Err("Feedback is available for fictional comparison results.".into());
    }
    let digest = report["dataset_sha256"]
        .as_str()
        .filter(|value| valid_digest(value))
        .ok_or("Missing answer-key fingerprint.")?;
    let cases = report["cases"]
        .as_array()
        .ok_or("Missing comparison cases.")?;
    let mut rows = BTreeMap::new();
    for case in cases {
        let id = case["id"]
            .as_str()
            .filter(|value| fixture_case(value))
            .ok_or("Expected a fictional case ID.")?;
        for (category, outcome) in [
            ("confirmed", "Confirmed"),
            ("unexpected", "Unexpected"),
            ("uncertain", "Uncertain"),
        ] {
            let results = case["matches"][category]
                .as_array()
                .ok_or("Missing comparison category.")?;
            for row in results {
                let platform = row["platform"]
                    .as_str()
                    .filter(|value| fixture_identifier(value))
                    .ok_or("Expected a fictional platform.")?;
                let identifier = row["identifier"]
                    .as_str()
                    .filter(|value| fixture_identifier(value))
                    .ok_or("Expected a fictional identifier.")?;
                let key = ObservationKey {
                    case: id.into(),
                    platform: platform.into(),
                    identifier: identifier.into(),
                };
                if rows.insert(key, outcome).is_some() {
                    return Err("Duplicate comparison observation.".into());
                }
            }
        }
    }
    Ok((
        digest,
        rows.into_iter()
            .map(|(key, outcome)| Observation { key, outcome })
            .collect(),
    ))
}

pub(crate) struct Review {
    pub assessment: Assessment,
    pub outcome: String,
    pub version: String,
    pub updated_at: String,
}

pub(crate) struct Store {
    db: Connection,
}

impl Store {
    pub(crate) fn open_default() -> Result<Self, String> {
        let root = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unavailable.")?;
        let folder = std::path::PathBuf::from(root).join("Vidocq");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        Self::open(&folder.join("fixture-feedback.sqlite")).map_err(|e| e.to_string())
    }

    fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS review (
            dataset_sha256 TEXT NOT NULL,
            case_id TEXT NOT NULL,
            platform TEXT NOT NULL,
            identifier TEXT NOT NULL,
            assessment TEXT NOT NULL CHECK (assessment IN ('correct','incorrect','uncertain')),
            outcome TEXT NOT NULL,
            version TEXT NOT NULL,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            PRIMARY KEY(dataset_sha256,case_id,platform,identifier)
        )",
        )?;
        Ok(Self { db })
    }

    pub(crate) fn list(&self, digest: &str) -> rusqlite::Result<BTreeMap<ObservationKey, Review>> {
        let mut stmt = self.db.prepare("SELECT case_id,platform,identifier,assessment,outcome,version,updated_at FROM review WHERE dataset_sha256=?1 ORDER BY case_id,platform,identifier")?;
        stmt.query_map([digest], |row| {
            let key = ObservationKey {
                case: row.get(0)?,
                platform: row.get(1)?,
                identifier: row.get(2)?,
            };
            let label: String = row.get(3)?;
            let review = Review {
                assessment: Assessment::parse(&label)?,
                outcome: row.get(4)?,
                version: row.get(5)?,
                updated_at: row.get(6)?,
            };
            Ok((key, review))
        })?
        .collect()
    }

    pub(crate) fn set(
        &self,
        digest: &str,
        observation: &Observation,
        assessment: Option<Assessment>,
    ) -> rusqlite::Result<()> {
        let key = &observation.key;
        if !valid_digest(digest)
            || !fixture_case(&key.case)
            || !fixture_identifier(&key.platform)
            || !fixture_identifier(&key.identifier)
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if let Some(assessment) = assessment {
            self.db.execute("INSERT INTO review (dataset_sha256,case_id,platform,identifier,assessment,outcome,version) VALUES (?1,?2,?3,?4,?5,?6,?7)
                ON CONFLICT(dataset_sha256,case_id,platform,identifier) DO UPDATE SET assessment=excluded.assessment,outcome=excluded.outcome,version=excluded.version,updated_at=CURRENT_TIMESTAMP",
                params![digest,key.case,key.platform,key.identifier,assessment.stored(),observation.outcome,env!("CARGO_PKG_VERSION")])?;
        } else {
            self.db.execute("DELETE FROM review WHERE dataset_sha256=?1 AND case_id=?2 AND platform=?3 AND identifier=?4",params![digest,key.case,key.platform,key.identifier])?;
        }
        Ok(())
    }
}

pub(crate) fn summary(
    digest: &str,
    rows: &[Observation],
    reviews: &BTreeMap<ObservationKey, Review>,
) -> Value {
    let mut still_present = 0;
    let mut absent = 0;
    let mut correct = 0;
    let mut uncertain = 0;
    let mut entries = Vec::new();
    let present_keys: BTreeSet<_> = rows.iter().map(|row| &row.key).collect();
    for (key, review) in reviews {
        let present = present_keys.contains(key);
        match review.assessment {
            Assessment::Incorrect if present => still_present += 1,
            Assessment::Incorrect => absent += 1,
            Assessment::Correct => correct += 1,
            Assessment::Uncertain => uncertain += 1,
        }
        entries.push(json!({"case_id":key.case,"platform":key.platform,"identifier":key.identifier,"assessment":review.assessment.stored(),"reviewed_outcome":review.outcome,"reviewed_version":review.version,"updated_at":review.updated_at,"present_in_latest_comparison":present}));
    }
    json!({"suite":"synthetic-feedback-v1","dataset_sha256":digest,"network_requests":0,"saved_reviews":reviews.len(),"correct":correct,"uncertain":uncertain,"incorrect_still_present":still_present,"incorrect_absent":absent,"reviews":entries})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        let key =
            serde_json::from_str(include_str!("../fixtures/benchmark-template.json")).unwrap();
        let observed =
            serde_json::from_str(include_str!("../fixtures/synthetic-observations.json")).unwrap();
        crate::benchmark::score_replay(&key, &observed).unwrap()
    }

    #[test]
    fn saved_feedback_survives_reopening_and_detects_resolved_flags() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("feedback.sqlite");
        let fixture = fixture();
        let (digest, rows) = observations(&fixture).unwrap();
        assert_eq!(rows.len(), 4);
        let incorrect = rows.iter().find(|row| row.outcome == "Unexpected").unwrap();
        {
            let store = Store::open(&path).unwrap();
            store
                .set(digest, incorrect, Some(Assessment::Incorrect))
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let reviews = store.list(digest).unwrap();
        assert_eq!(reviews[&incorrect.key].assessment, Assessment::Incorrect);
        assert_eq!(
            summary(digest, &rows, &reviews)["incorrect_still_present"],
            1
        );
        let next: Vec<_> = rows
            .iter()
            .filter(|row| row.key != incorrect.key)
            .cloned()
            .collect();
        assert_eq!(summary(digest, &next, &reviews)["incorrect_absent"], 1);
        store
            .set(digest, incorrect, Some(Assessment::Uncertain))
            .unwrap();
        assert_eq!(
            store.list(digest).unwrap()[&incorrect.key].assessment,
            Assessment::Uncertain
        );
        store.set(digest, incorrect, None).unwrap();
        assert!(store.list(digest).unwrap().is_empty());
    }

    #[test]
    fn feedback_rejects_live_or_nonfictional_observations() {
        let mut value = fixture();
        value["suite"] = json!("live");
        assert!(observations(&value).is_err());
        let mut value = fixture();
        value["cases"][0]["matches"]["confirmed"][0]["platform"] = json!("real-service");
        assert!(observations(&value).is_err());
    }
}
