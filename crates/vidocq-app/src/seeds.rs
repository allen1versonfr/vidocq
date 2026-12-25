//! Well-known people with their main username, as a place to start a search.

pub struct Seed {
    pub name: &'static str,
    pub handle: &'static str,
    /// The name of the site in `sites.json`.
    pub platform: &'static str,
}

const fn seed(name: &'static str, handle: &'static str, platform: &'static str) -> Seed {
    Seed {
        name,
        handle,
        platform,
    }
}

/// Each was compared with the site itself and with Wikidata on 2026-12-25.
pub const SEEDS: [Seed; 13] = [
    seed("Addison Rae", "addisonre", "TikTok"),
    seed("Bella Poarch", "bellapoarch", "TikTok"),
    seed("Charli D'Amelio", "charlidamelio", "TikTok"),
    seed("Cristiano Ronaldo", "cristiano", "Instagram"),
    seed("Dwayne Johnson", "therock", "Instagram"),
    seed("Gordon Ramsay", "gordonramsayofficial", "TikTok"),
    seed("Hasan Piker", "hasanabi", "Twitch"),
    seed("Ibai Llanos", "ibai", "Twitch"),
    seed("Kai Cenat", "kaicenat", "Twitch"),
    seed("Khaby Lame", "khaby.lame", "TikTok"),
    seed("Lionel Messi", "leomessi", "Instagram"),
    seed("Selena Gomez", "selenagomez", "Instagram"),
    seed("Zach King", "zachking", "TikTok"),
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::sites;

    #[test]
    fn every_seed_is_complete_and_listed_once() {
        let (mut names, mut handles) = (HashSet::new(), HashSet::new());
        for seed in &SEEDS {
            let Seed {
                name,
                handle,
                platform,
            } = seed;
            assert!(!name.trim().is_empty());
            let site = sites::find(platform).unwrap_or_else(|| panic!("{name}: {platform}"));
            assert!(site.valid(handle), "{name}: {handle}");
            assert!(names.insert(name.to_lowercase()), "{name} is there twice");
            assert!(
                handles.insert(handle.to_lowercase()),
                "{handle} is there twice"
            );
        }
    }
}
