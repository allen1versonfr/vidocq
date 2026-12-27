//! Links that open a name, phone number or US address on people-search sites. Vidocq itself
//! sends these sites nothing; the browser does, and only when a link is clicked.

use eframe::egui;
use reqwest::Url;

use crate::address_lookup::Place;

pub type Links = Vec<(&'static str, String)>;

/// Words joined by dashes. Nothing else gets into the path of an address.
fn slug(text: &str) -> String {
    text.split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn query(page: &str, pairs: &[(&str, &str)]) -> String {
    Url::parse_with_params(page, pairs)
        .expect("fixed address")
        .into()
}

pub fn name(name: &str) -> Links {
    let slug = slug(name);
    if slug.is_empty() {
        return Vec::new();
    }
    let true_people = query(
        "https://www.truepeoplesearch.com/results",
        &[("name", name.trim())],
    );
    vec![
        ("TruePeopleSearch", true_people),
        (
            "FastPeopleSearch",
            format!(
                "https://www.fastpeoplesearch.com/name/{}",
                slug.to_lowercase()
            ),
        ),
        (
            "Whitepages",
            format!("https://www.whitepages.com/name/{slug}"),
        ),
        ("ThatsThem", format!("https://thatsthem.com/name/{slug}")),
    ]
}

/// Only for numbers of the United States and Canada, given as +12025550100.
pub fn phone(number: &str) -> Links {
    let Some(digits) = number
        .strip_prefix("+1")
        .filter(|digits| digits.len() == 10 && digits.bytes().all(|byte| byte.is_ascii_digit()))
    else {
        return Vec::new();
    };
    let dashed = format!("{}-{}-{}", &digits[..3], &digits[3..6], &digits[6..]);
    let true_people = query(
        "https://www.truepeoplesearch.com/resultphone",
        &[("phoneno", &dashed)],
    );
    vec![
        ("TruePeopleSearch", true_people),
        (
            "FastPeopleSearch",
            format!("https://www.fastpeoplesearch.com/{dashed}"),
        ),
        (
            "Whitepages",
            format!("https://www.whitepages.com/phone/1-{dashed}"),
        ),
        ("ThatsThem", format!("https://thatsthem.com/phone/{dashed}")),
        (
            "USPhoneBook",
            format!("https://www.usphonebook.com/{dashed}"),
        ),
    ]
}

/// Only for a house in the United States whose state is known.
pub fn address(place: &Place) -> Links {
    let state = place.region_code.strip_prefix("US-").unwrap_or_default();
    if [&place.number, &place.road, &place.city]
        .iter()
        .any(|part| part.is_empty())
        || state.is_empty()
    {
        return Vec::new();
    }
    let street = format!("{} {}", place.number, place.road);
    let town = format!("{}, {state}", place.city);
    let true_people = query(
        "https://www.truepeoplesearch.com/resultaddress",
        &[("streetaddress", &street), ("citystatezip", &town)],
    );
    let (street, town) = (slug(&street), slug(&town));
    vec![
        ("TruePeopleSearch", true_people),
        (
            "FastPeopleSearch",
            format!(
                "https://www.fastpeoplesearch.com/address/{}_{}",
                street.to_lowercase(),
                town.to_lowercase()
            ),
        ),
        (
            "Whitepages",
            format!("https://www.whitepages.com/address/{street}/{town}"),
        ),
        (
            "ThatsThem",
            format!("https://thatsthem.com/address/{street}-{town}"),
        ),
    ]
}

/// Shows nothing when there is no link to offer.
pub fn show(ui: &mut egui::Ui, links: Links) {
    if links.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.collapsing("Open on people-search sites", |ui| {
        ui.label("These open in your browser and send the site what is in the link. Their records are often out of date or about somebody else.");
        ui.horizontal_wrapped(|ui| {
            for (site, url) in links {
                ui.hyperlink_to(site, url);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_hold_only_what_was_given_in_safe_form() {
        let url = |links: &Links, index: usize| links[index].1.clone();
        let jane = name(" Jane  O'Doe/?x=1 ");
        assert_eq!(
            url(&jane, 2),
            "https://www.whitepages.com/name/Jane-O-Doe-x-1"
        );
        assert!(url(&jane, 0).ends_with("?name=Jane++O%27Doe%2F%3Fx%3D1"));
        assert!(name(" - ").is_empty());

        let number = phone("+12025550100");
        assert_eq!(
            url(&number, 1),
            "https://www.fastpeoplesearch.com/202-555-0100"
        );
        assert!(phone("+442071838750").is_empty());
        assert!(phone("+1202").is_empty());

        let mut place = Place {
            number: "350".into(),
            road: "5th Avenue".into(),
            city: "New York".into(),
            region_code: "US-NY".into(),
            ..Place::default()
        };
        assert_eq!(
            url(&address(&place), 2),
            "https://www.whitepages.com/address/350-5th-Avenue/New-York-NY"
        );
        place.region_code = "CA-ON".into();
        assert!(address(&place).is_empty());
    }
}
