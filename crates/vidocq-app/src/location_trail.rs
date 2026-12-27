//! Where the saved posts and stories of an Instagram profile say they were made, oldest
//! first. Nothing is asked on the web here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The geotag of a post, or the location sticker of a story.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Place {
    pub name: String,
    /// Latitude and longitude, when the site sent them.
    #[serde(default)]
    pub at: Option<(f64, f64)>,
}

impl Place {
    /// Reads one post or story item as Instagram sends it.
    pub fn read(item: &Value) -> Option<Self> {
        [&item["story_locations"][0]["location"], &item["location"]]
            .into_iter()
            .find_map(|location| {
                let name = location["name"].as_str()?.trim();
                let lat = location["lat"].as_f64().filter(|lat| lat.abs() <= 90.0);
                let lng = location["lng"].as_f64().filter(|lng| lng.abs() <= 180.0);
                (!name.is_empty()).then(|| Self {
                    name: name.to_owned(),
                    at: lat.zip(lng),
                })
            })
    }
}

/// One place on one day.
#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    /// "2026-01-31". Empty when no saved file tells it.
    pub day: String,
    pub place: Place,
    /// What it was read from, such as "post" or "story".
    pub from: String,
}

/// Oldest first, undated ones at the end. The same place from the same kind of source is
/// listed once a day.
pub fn trail(mut stops: Vec<Stop>) -> Vec<Stop> {
    let key = |stop: &Stop| {
        (
            stop.day.is_empty(),
            stop.day.clone(),
            stop.place.name.clone(),
            stop.from.clone(),
        )
    };
    stops.sort_by_key(key);
    stops.dedup_by_key(|stop| key(stop));
    stops
}

/// Fits the coordinates into a box of `width` by `height`, north up and in proportion.
/// Longitudes are narrowed by the latitude, as on the ground.
// shortcut: a flat sketch, a trail that crosses the date line is drawn the long way round.
pub fn project(at: &[(f64, f64)], width: f32, height: f32) -> Vec<(f32, f32)> {
    let mean = at.iter().map(|(lat, _)| lat).sum::<f64>() / at.len().max(1) as f64;
    let flat: Vec<_> = at
        .iter()
        .map(|(lat, lng)| (lng * mean.to_radians().cos(), -lat))
        .collect();
    let span = |values: &mut dyn Iterator<Item = f64>| {
        values.fold((f64::MAX, f64::MIN), |(low, high), value| {
            (low.min(value), high.max(value))
        })
    };
    let (left, right) = span(&mut flat.iter().map(|point| point.0));
    let (top, bottom) = span(&mut flat.iter().map(|point| point.1));
    // Never closer than about a hundred meters, so one place alone sits in the middle.
    let scale = (f64::from(width) / (right - left).max(0.001))
        .min(f64::from(height) / (bottom - top).max(0.001));
    flat.iter()
        .map(|(x, y)| {
            (
                width / 2.0 + ((x - (left + right) / 2.0) * scale) as f32,
                height / 2.0 + ((y - (top + bottom) / 2.0) * scale) as f32,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn geotags_and_stickers_are_read() {
        let place = |name: &str, at| {
            Some(Place {
                name: name.into(),
                at,
            })
        };
        let pier = json!({"name": " Pier ", "lat": 1.5, "lng": -2});
        assert_eq!(
            Place::read(&json!({"location": pier})),
            place("Pier", Some((1.5, -2.0)))
        );
        assert_eq!(
            Place::read(&json!({"story_locations": [{"location": pier}]})),
            place("Pier", Some((1.5, -2.0)))
        );
        // The older format has no coordinates, and odd ones are not kept.
        for odd in [
            json!({"name": "Pier"}),
            json!({"name": "Pier", "lat": 91, "lng": 0}),
            json!({"name": "Pier", "lat": "1", "lng": "2"}),
        ] {
            assert_eq!(Place::read(&json!({"location": odd})), place("Pier", None));
        }
        for nothing in [
            json!({}),
            json!({"location": null, "story_locations": []}),
            json!({"location": {"name": "  ", "lat": 1, "lng": 2}}),
            json!({"story_locations": "odd"}),
        ] {
            assert_eq!(Place::read(&nothing), None, "{nothing}");
        }
    }

    #[test]
    fn stops_are_merged_oldest_first() {
        let stop = |day: &str, name: &str, from: &str| Stop {
            day: day.into(),
            place: Place {
                name: name.into(),
                at: None,
            },
            from: from.into(),
        };
        let merged = trail(vec![
            stop("", "Lost", "post"),
            stop("2026-02-01", "Pier", "story"),
            stop("2026-01-01", "Park", "post"),
            stop("2026-02-01", "Pier", "story"),
            stop("2026-02-01", "Pier", "post"),
        ]);
        assert_eq!(
            merged,
            [
                stop("2026-01-01", "Park", "post"),
                stop("2026-02-01", "Pier", "post"),
                stop("2026-02-01", "Pier", "story"),
                stop("", "Lost", "post"),
            ]
        );
    }

    #[test]
    fn coordinates_fit_the_box_north_up() {
        let points = project(&[(0.0, 0.0), (1.0, 2.0)], 200.0, 200.0);
        assert!(points[0].0 < points[1].0 && points[0].1 > points[1].1);
        for (x, y) in points {
            assert!((-0.1..=200.1).contains(&x) && (-0.1..=200.1).contains(&y));
        }
        assert_eq!(project(&[(5.0, 5.0)], 100.0, 60.0), [(50.0, 30.0)]);
        assert!(project(&[], 100.0, 60.0).is_empty());
    }
}
