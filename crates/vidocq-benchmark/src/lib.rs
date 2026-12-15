use serde::Serialize;

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub eligible_confirmed: u64,
    pub eligible_active: u64,
    pub confirmed_found: u64,
    pub active_found: u64,
    pub uncertain_found: u64,
    pub unexpected: u64,
    pub trap_violations: u64,
}

#[derive(Debug, Serialize)]
pub struct Scores {
    pub overall_recall: Option<f64>,
    pub active_recall: Option<f64>,
    pub precision: Option<f64>,
    pub f1: Option<f64>,
    pub trap_violations: u64,
}

impl Counts {
    pub fn scores(&self) -> Scores {
        let overall_recall = ratio(self.confirmed_found, self.eligible_confirmed);
        let active_recall = ratio(self.active_found, self.eligible_active);
        let precision = ratio(self.confirmed_found, self.confirmed_found + self.unexpected);
        let f1 = precision.zip(overall_recall).map(|(precision, recall)| {
            if precision + recall == 0.0 {
                0.0
            } else {
                2.0 * precision * recall / (precision + recall)
            }
        });

        Scores {
            overall_recall,
            active_recall,
            precision,
            f1,
            trap_violations: self.trap_violations,
        }
    }
}

fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator != 0).then(|| numerator as f64 / denominator as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_targets_and_uncertain_matches_have_distinct_roles() {
        let scores = Counts {
            eligible_confirmed: 8,
            eligible_active: 4,
            confirmed_found: 2,
            active_found: 2,
            uncertain_found: 7,
            unexpected: 2,
            trap_violations: 1,
        }
        .scores();

        assert_eq!(scores.overall_recall, Some(0.25));
        assert_eq!(scores.active_recall, Some(0.5));
        assert_eq!(scores.precision, Some(0.5));
        assert_eq!(scores.trap_violations, 1);
    }

    #[test]
    fn missing_denominators_are_undefined() {
        let scores = Counts::default().scores();
        assert!(scores.overall_recall.is_none());
        assert!(scores.active_recall.is_none());
        assert!(scores.precision.is_none());
        assert!(scores.f1.is_none());
    }
}
