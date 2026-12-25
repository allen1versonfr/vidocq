//! Guesses which usernames a person may have, from their real name.

use std::collections::HashSet;

use crate::{email_page, variants};

const LIMIT: usize = 40;
const LONGEST: usize = 30;
const SUFFIXES: [&str; 5] = ["jr", "sr", "ii", "iii", "iv"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Idea {
    pub handle: String,
    /// How it was made, in plain words.
    pub reason: &'static str,
}

/// A lower-case letter without its accent. Empty for everything that has no place in a username.
fn plain(letter: char) -> &'static str {
    match letter {
        'à'..='å' | 'ā'..='ą' | 'ǎ' | 'ạ'..='ặ' => "a",
        'æ' => "ae",
        'ç' | 'ć'..='č' => "c",
        'ð' | 'ď'..='đ' => "d",
        'è'..='ë' | 'ē'..='ě' | 'ẹ'..='ệ' => "e",
        'ĝ'..='ģ' | 'ǧ' => "g",
        'ĥ'..='ħ' => "h",
        'ì'..='ï' | 'ĩ'..='ı' | 'ǐ' | 'ỉ'..='ị' => "i",
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ'..='ĸ' => "k",
        'ĺ'..='ł' => "l",
        'ñ' | 'ń'..='ŋ' => "n",
        'ò'..='ö' | 'ø' | 'ō'..='ő' | 'ơ' | 'ǒ' | 'ọ'..='ợ' => "o",
        'œ' => "oe",
        'ŕ'..='ř' => "r",
        'ś'..='š' | 'ș' => "s",
        'ß' => "ss",
        'ţ'..='ŧ' | 'ț' => "t",
        'þ' => "th",
        'ù'..='ü' | 'ũ'..='ų' | 'ư' | 'ǔ' | 'ụ'..='ự' => "u",
        'ŵ' | 'ẁ'..='ẅ' => "w",
        'ý' | 'ÿ' | 'ŷ' | 'ỳ'..='ỹ' => "y",
        'ź'..='ž' => "z",
        _ => "",
    }
}

/// The words of a name in plain small letters, without "Jr." and the like at the end.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = name
        .split_whitespace()
        .map(|word| {
            let mut result = String::new();
            for letter in word.chars().flat_map(char::to_lowercase) {
                if letter.is_ascii_alphanumeric() {
                    result.push(letter);
                } else {
                    result.push_str(plain(letter));
                }
            }
            result
        })
        .filter(|word| !word.is_empty())
        .collect();
    while words.len() > 1 && words.last().is_some_and(|w| SUFFIXES.contains(&w.as_str())) {
        words.pop();
    }
    words
}

/// Keeps the first of equal ones, in the same order. `name` itself is no idea.
fn tidy(name: &str, ideas: Vec<Idea>) -> Vec<Idea> {
    let mut seen = HashSet::from([name.to_ascii_lowercase()]);
    ideas
        .into_iter()
        .filter(|idea| {
            idea.handle.len() <= LONGEST
                && variants::usable(&idea.handle)
                && seen.insert(idea.handle.to_ascii_lowercase())
        })
        .take(LIMIT)
        .collect()
}

/// Likely usernames of somebody with this name, the most likely kinds first.
pub fn ideas(name: &str) -> Vec<Idea> {
    tidy(&words(name).join(" "), forms(name))
}

/// The same with doubles and names that are too short for a username.
fn forms(name: &str) -> Vec<Idea> {
    let words = words(name);
    let [first, middle @ .., last] = words.as_slice() else {
        // One word is a username already.
        return Vec::new();
    };
    // Words are never empty and only have ASCII letters and digits.
    let (f, l) = (&first[..1], &last[..1]);
    let mut ideas = Vec::new();
    let mut add = |parts: &[&str], separators: &[&str], reason| {
        for separator in separators {
            ideas.push(Idea {
                handle: parts.join(separator),
                reason,
            });
        }
    };
    add(
        &[first, last],
        &["", ".", "_", "-"],
        "first name and last name",
    );
    add(&[last, first], &["", ".", "_", "-"], "surname first");
    add(&[f, last], &[""], "first initial and last name");
    add(&[first, l], &[""], "first name and last initial");
    add(&[f, last], &[".", "_", "-"], "first initial and last name");
    add(&[last, f], &[".", "_", "-"], "last name and first initial");
    add(&[first], &[""], "first name only");
    add(&[last], &[""], "last name only");
    if let Some(middle) = middle.first() {
        let m = &middle[..1];
        add(
            &[first, m, last],
            &["", "."],
            "first name, middle initial and last name",
        );
        add(&[f, m, last], &["", "."], "both initials and last name");
    }
    ideas
}

/// Likely addresses of somebody with this name at a school, the most likely kinds first.
/// `school_domain` is a plain domain such as "uic.edu"; anything else gives nothing.
/// Addresses may be shorter than usernames, such as "bli" for Bo Li.
pub fn email_ideas(name: &str, school_domain: &str) -> Vec<String> {
    let words = words(name);
    let [first, .., last] = words.as_slice() else {
        return Vec::new();
    };
    let likely = [
        format!("{first}.{last}"),
        format!("{first}{last}"),
        format!("{first}_{last}"),
        format!("{}{last}", &first[..1]),
        first.clone(),
        last.clone(),
    ];
    let mut ideas = forms(name);
    let mut seen = HashSet::new();
    ideas.retain(|idea| seen.insert(idea.handle.clone()));
    ideas.sort_by_key(|idea| {
        let place = likely.iter().position(|handle| *handle == idea.handle);
        place.unwrap_or(likely.len())
    });
    ideas
        .into_iter()
        .map(|idea| format!("{}@{school_domain}", idea.handle))
        .filter(|address| email_page::parts(address).is_some())
        .collect()
}

/// Likely Venmo usernames of somebody with this name, the most likely ones first.
pub fn venmo_ideas(name: &str) -> Vec<String> {
    let words = words(name);
    let [first, .., last] = words.as_slice() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    [
        format!("{first}-{last}"),
        format!("{first}-{last}-1"),
        format!("{first}-{last}-2"),
        format!("{first}-{last}-3"),
        format!("{first}{last}"),
        format!("{first}{last}-1"),
        format!("{}{last}", &first[..1]),
        format!("{first}{}", &last[..1]),
    ]
    .into_iter()
    .filter(|handle| {
        handle.len() <= LONGEST && variants::usable(handle) && seen.insert(handle.clone())
    })
    .collect()
}

/// The words of the name that are in a username, such as "zoya" and "khan" in "zoyaurkhan".
/// Shorter words than three letters are in too many usernames to mean anything.
pub fn name_parts(name: &str, handle: &str) -> Vec<String> {
    let handle = handle.to_lowercase();
    let mut parts = words(name);
    let mut seen = HashSet::new();
    parts.retain(|word| word.len() >= 3 && handle.contains(word) && seen.insert(word.clone()));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handles(name: &str) -> Vec<String> {
        ideas(name).into_iter().map(|idea| idea.handle).collect()
    }

    #[test]
    fn a_first_and_last_name_give_all_forms_in_order_with_reasons() {
        let expected = [
            ("zoyakhan", "first name and last name"),
            ("zoya.khan", "first name and last name"),
            ("zoya_khan", "first name and last name"),
            ("zoya-khan", "first name and last name"),
            ("khanzoya", "surname first"),
            ("khan.zoya", "surname first"),
            ("khan_zoya", "surname first"),
            ("khan-zoya", "surname first"),
            ("zkhan", "first initial and last name"),
            ("zoyak", "first name and last initial"),
            ("z.khan", "first initial and last name"),
            ("z_khan", "first initial and last name"),
            ("z-khan", "first initial and last name"),
            ("khan.z", "last name and first initial"),
            ("khan_z", "last name and first initial"),
            ("khan-z", "last name and first initial"),
            ("zoya", "first name only"),
            ("khan", "last name only"),
        ];
        let found = ideas("Zoya Khan");
        let found: Vec<_> = found
            .iter()
            .map(|idea| (idea.handle.as_str(), idea.reason))
            .collect();
        assert_eq!(found, expected);
        assert_eq!(ideas("  zOYA   KHAN "), ideas("Zoya Khan"));
    }

    #[test]
    fn a_middle_name_only_adds_initial_forms() {
        let mut expected = handles("Zoya Khan");
        expected.extend(["zoyarkhan", "zoya.r.khan", "zrkhan", "z.r.khan"].map(String::from));
        assert_eq!(handles("Zoya R. Khan"), expected);
        assert_eq!(handles("Zoya Rahim Khan"), expected);
    }

    #[test]
    fn suffixes_accents_and_punctuation_are_left_out() {
        for name in [
            "Zoya Khan Jr.",
            "Zoya Khan III",
            "Zoya Khan, Sr",
            "Zóyà Khān",
        ] {
            assert_eq!(handles(name), handles("Zoya Khan"), "{name}");
        }
        for (name, handle) in [
            ("José Muñoz", "josemunoz"),
            ("Jose\u{301} Mun\u{303}oz", "josemunoz"),
            ("Jürgen Groß", "jurgengross"),
            ("Łukasz Żak", "lukaszzak"),
            ("İpek Işık", "ipekisik"),
            ("Đặng Nguyễn", "dangnguyen"),
            ("Søren Æbelø", "sorenaebelo"),
            ("Sinéad O'Brien-Lee", "sineadobrienlee"),
        ] {
            assert_eq!(handles(name)[0], handle, "{name}");
        }
    }

    #[test]
    fn too_short_and_too_long_ones_are_left_out() {
        // "boli" has four characters, "bo", "li", "bli" and "bol" have fewer.
        assert_eq!(
            handles("Bo Li"),
            [
                "boli", "bo.li", "bo_li", "bo-li", "libo", "li.bo", "li_bo", "li-bo", "b.li",
                "b_li", "b-li", "li.b", "li_b", "li-b"
            ]
        );
        let long = format!("Zoya {}", "k".repeat(28));
        let found = handles(&long);
        assert!(found.contains(&format!("z{}", "k".repeat(28))));
        assert!(found.iter().all(|handle| handle.len() <= LONGEST));
    }

    #[test]
    fn odd_input_gives_little_or_nothing() {
        for name in [
            "",
            " \n\t",
            "Zoya",
            "Jr.",
            "Zoya Jr",
            "12345 67890",
            "!!! ???",
            "@ #",
            "🙂 🙂",
            "Зоя Хан",
            "a b",
        ] {
            assert_eq!(handles(name), [""; 0], "{name}");
        }
        assert!(ideas(&"x".repeat(100_000)).is_empty());
        assert!(ideas(&"Zoya Khan ".repeat(10_000)).len() <= LIMIT);
    }

    #[test]
    fn equal_ones_are_listed_once_and_the_list_is_capped() {
        assert_eq!(
            handles("Khan Khan")
                .iter()
                .filter(|handle| *handle == "khankhan")
                .count(),
            1
        );
        let idea = |handle: &str, reason| Idea {
            handle: handle.into(),
            reason,
        };
        let same = vec![
            idea("Sample", "one"),
            idea("sAMPLE", "two"),
            idea("NAME", ""),
        ];
        assert_eq!(tidy("name", same), [idea("Sample", "one")]);
        let many: Vec<_> = (0..60).map(|n| idea(&format!("name{n}"), "")).collect();
        assert_eq!(tidy("", many.clone()), many[..40]);
    }

    #[test]
    fn a_name_and_a_school_give_addresses_with_the_likely_ones_first() {
        let expected = [
            "zoya.khan",
            "zoyakhan",
            "zoya_khan",
            "zkhan",
            "zoya",
            "khan",
            "zoya-khan",
            "khanzoya",
            "khan.zoya",
            "khan_zoya",
            "khan-zoya",
            "zoyak",
            "z.khan",
            "z_khan",
            "z-khan",
            "khan.z",
            "khan_z",
            "khan-z",
        ]
        .map(|name| format!("{name}@uic.edu"));
        assert_eq!(email_ideas("Zoya Khan", "uic.edu"), expected);
        let short = email_ideas("Bo Li", "uic.edu");
        for address in ["bli@uic.edu", "bo@uic.edu", "li@uic.edu", "bol@uic.edu"] {
            assert!(short.iter().any(|one| one == address), "{address}");
        }
    }

    #[test]
    fn addresses_are_valid_and_listed_once() {
        for name in ["Zoya Khan", "Khan Khan", "Zoya R. Khan Jr.", "J. O'Brien"] {
            let found = email_ideas(name, "uic.edu");
            assert!(!found.is_empty() && found.len() <= LIMIT, "{name}");
            assert_eq!(found.iter().collect::<HashSet<_>>().len(), found.len());
            for address in found {
                let local = address.strip_suffix("@uic.edu").unwrap();
                assert!(!local.starts_with('.') && !local.ends_with('.'));
                assert!(!local.contains(".."), "{address}");
            }
        }
        for (name, school) in [
            ("Zoya Khan", ""),
            ("Zoya Khan", "uic"),
            ("Zoya Khan", "uic edu"),
            ("Zoya", "uic.edu"),
            ("Зоя Хан", "uic.edu"),
            ("", "uic.edu"),
        ] {
            assert!(email_ideas(name, school).is_empty(), "{name} {school}");
        }
    }

    #[test]
    fn venmo_names_start_with_the_dashed_one() {
        let expected = [
            "zoya-khan",
            "zoya-khan-1",
            "zoya-khan-2",
            "zoya-khan-3",
            "zoyakhan",
            "zoyakhan-1",
            "zkhan",
            "zoyak",
        ];
        for name in ["Zoya Khan", " ZÓYA R. Khan Jr."] {
            assert_eq!(venmo_ideas(name), expected, "{name}");
        }
        // "bli" and "bol" are too short.
        assert_eq!(
            venmo_ideas("Bo Li"),
            ["bo-li", "bo-li-1", "bo-li-2", "bo-li-3", "boli", "boli-1"]
        );
        // Both the whole name and the first name with an initial.
        let found = venmo_ideas("Khan K");
        assert_eq!(found.iter().filter(|name| *name == "khank").count(), 1);
        for name in ["", "Zoya", "Зоя Хан", "12345 67890"] {
            assert!(venmo_ideas(name).is_empty(), "{name}");
        }
    }

    #[test]
    fn the_name_is_found_inside_a_username() {
        assert_eq!(name_parts("Zoya Khan", "zoyaurkhan"), ["zoya", "khan"]);
        assert_eq!(name_parts("Zóya R. Khan Jr.", "Real_KHAN_99"), ["khan"]);
        assert_eq!(name_parts("Khan Khan", "khan"), ["khan"]);
        assert!(name_parts("Bo Li", "boli").is_empty());
        assert!(name_parts("Zoya Khan", "sample").is_empty());
        assert!(name_parts("", "").is_empty());
    }
}
