//! The "Mentions" page: whom the saved posts of a profile tag or mention, whom Instagram
//! suggested next to it, and who shows up most in them. Nothing is asked on the web here.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use eframe::egui;

use super::{
    dialogs, highlights,
    location_trail::{self, Stop},
    media,
    posts::{Engaged, Manifest, Site},
};

const NOBODY: &str = "No tagged accounts were found in the saved posts.";
const NONE_SUGGESTED: &str = "No suggested accounts were saved with these posts. Only Instagram shows them, and not on every profile. Save the posts again to look for them.";
const NO_PLACES: &str =
    "No places were found. Only Instagram ones are read. Save the posts again to look for them.";
const ABOUT_PLACES: &str = "Places on the saved posts and on the stories saved by --watch-stories, oldest first. Posts by others that tag the profile are marked. A tag says what somebody picked, not where the phone was, and the day is the day it was posted.";
const NO_ENGAGEMENT: &str =
    "No other accounts were found in the saved posts. Save the posts again to look for comments.";

struct View {
    title: String,
    /// Usernames, each with the line that is shown for it.
    mentioned: Vec<(String, String)>,
    suggested: Vec<(String, String)>,
    engaged: Vec<(String, String)>,
    /// What the ranking was made from.
    sources: Vec<String>,
    /// Oldest first.
    trail: Vec<Stop>,
    /// Why some places are missing.
    trail_problem: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Tab {
    #[default]
    Mentioned,
    Suggested,
    Engagement,
    Places,
}

/// The day of each saved post by its ID, from file names such as "2026-01-31 CODE 2.jpg".
fn days(folder: &Path, days: &mut HashMap<String, String>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut words = stem.split(' ');
        if let (Some(day), Some(id)) = (words.next(), words.next())
            && day.len() == 10
            && day.starts_with(|first: char| first.is_ascii_digit())
        {
            days.insert(id.to_owned(), day.to_owned());
        }
    }
}

/// The geotags in the chosen folder and its partner, and the stickers of saved stories.
fn places(folder: &Path, chosen: &Manifest, data: Option<&Path>) -> (Vec<Stop>, Option<String>) {
    let (partner, is_tagged) = partner(folder);
    let mut stops = Vec::new();
    let mut problem = None;
    let mut add = |folder: &Path, manifest: &Manifest, tagged: bool| {
        let mut days_of = HashMap::new();
        days(folder, &mut days_of);
        stops.extend(manifest.places.iter().map(|(post, place)| Stop {
            day: days_of.get(post).cloned().unwrap_or_default(),
            place: place.clone(),
            from: match manifest.poster(post) {
                Some(poster) if tagged => format!("post by @{poster}"),
                _ => "post".into(),
            },
        }));
    };
    add(folder, chosen, is_tagged);
    if partner.join(media::MANIFEST).exists() {
        match Manifest::load(&partner) {
            Ok(other) if other.platform == chosen.platform && other.username == chosen.username => {
                add(&partner, &other, !is_tagged);
            }
            Ok(_) => {}
            Err(why) => problem = Some(why),
        }
    }
    if chosen.platform == "instagram"
        && let Some(data) = data
    {
        match highlights::watch::places(data, &chosen.username) {
            Ok(found) => stops.extend(found),
            Err(why) => problem = Some(why),
        }
    }
    (location_trail::trail(stops), problem)
}

/// "Instagram - name" and "Instagram - name tagged" lie next to each other. Returns the
/// other one, and whether the chosen one is the tagged one.
fn partner(folder: &Path) -> (PathBuf, bool) {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    match name.strip_suffix(" tagged") {
        Some(base) => (folder.with_file_name(base), true),
        None => (folder.with_file_name(format!("{name} tagged")), false),
    }
}

/// The places with coordinates, numbered as in the list and joined in that order.
fn sketch(ui: &mut egui::Ui, trail: &[Stop]) {
    let (numbers, at): (Vec<_>, Vec<_>) = trail
        .iter()
        .enumerate()
        .filter_map(|(index, stop)| Some((index + 1, stop.place.at?)))
        .unzip();
    if at.is_empty() {
        return;
    }
    let size = egui::vec2(ui.available_width().min(640.0), 260.0);
    let (area, painter) = ui.allocate_painter(size, egui::Sense::hover());
    let inside = area.rect.shrink(24.0);
    let points: Vec<_> = location_trail::project(&at, inside.width(), inside.height())
        .into_iter()
        .map(|(x, y)| inside.min + egui::vec2(x, y))
        .collect();
    let line = egui::Stroke::new(1.0_f32, ui.visuals().weak_text_color());
    painter.add(egui::Shape::line(points.clone(), line));
    // One dot for places on top of each other, with all their numbers.
    let mut dots: Vec<(egui::Pos2, Vec<String>)> = Vec::new();
    for (&point, number) in points.iter().zip(numbers) {
        match dots.iter_mut().find(|(dot, _)| dot.distance(point) < 12.0) {
            Some((_, here)) => here.push(number.to_string()),
            None => dots.push((point, vec![number.to_string()])),
        }
    }
    for (point, mut here) in dots {
        if here.len() > 3 {
            here.splice(2..here.len() - 1, ["…".to_owned()]);
        }
        painter.circle_filled(point, 4.0, ui.visuals().hyperlink_color);
        painter.text(
            point + egui::vec2(6.0, -6.0),
            egui::Align2::LEFT_BOTTOM,
            here.join(", "),
            egui::TextStyle::Small.resolve(ui.style()),
            ui.visuals().text_color(),
        );
    }
    ui.weak(
        "A sketch from the coordinates, north up. It has no streets; the links open a real map.",
    );
}

fn show_places(ui: &mut egui::Ui, view: &View) {
    if let Some(problem) = &view.trail_problem {
        ui.colored_label(ui.visuals().error_fg_color, problem);
    }
    if view.trail.is_empty() {
        ui.label(NO_PLACES);
        return;
    }
    ui.label(ABOUT_PLACES);
    egui::ScrollArea::vertical()
        .id_salt("location_trail")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            sketch(ui, &view.trail);
            for (index, stop) in view.trail.iter().enumerate() {
                let day = match stop.day.as_str() {
                    "" => "Day unknown",
                    day => day,
                };
                let line = format!(
                    "{}. {day} - {} ({})",
                    index + 1,
                    stop.place.name,
                    stop.from
                );
                match stop.place.at {
                    Some((lat, lng)) => {
                        ui.hyperlink_to(
                            line,
                            format!("https://www.openstreetmap.org/?mlat={lat}&mlon={lng}#map=15/{lat}/{lng}"),
                        );
                    }
                    None => {
                        ui.label(line);
                    }
                }
            }
        });
}

fn engaged_line(one: &Engaged) -> String {
    let posts = if one.posts == 1 { "post" } else { "posts" };
    let mut line = format!("@{} - {} {posts}", one.name, one.posts);
    let how: Vec<_> = [
        (one.named, "tagged or mentioned in"),
        (one.commented, "commented on"),
        (one.tagged, "tagged this profile in"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{what} {count}"))
    .collect();
    line += &format!(" ({})", how.join(", "));
    if let Some(day) = &one.newest {
        line += &format!(", newest {day}");
    }
    line
}

/// The ranking of the chosen folder together with its partner: "Instagram - name" and
/// "Instagram - name tagged" lie next to each other.
fn engagement(folder: &Path, chosen: &Manifest) -> (Vec<(String, String)>, Vec<String>) {
    let (partner, is_tagged) = partner(folder);
    let kind = |tagged| {
        if tagged {
            "posts that tag the profile"
        } else {
            "the profile's own posts"
        }
    };
    let mut days_of = HashMap::new();
    days(folder, &mut days_of);
    let mut sources = vec![format!("Looked through {}.", kind(is_tagged))];
    let mut other = Manifest::default();
    if !partner.join(media::MANIFEST).exists() {
        sources.push(format!(
            "No {} were found next to this folder.",
            kind(!is_tagged)
        ));
    } else {
        match Manifest::load(&partner) {
            Ok(found) if found.platform == chosen.platform && found.username == chosen.username => {
                days(&partner, &mut days_of);
                sources.push(format!("Also looked through {}.", kind(!is_tagged)));
                other = found;
            }
            Ok(_) => sources.push("The folder next to this one is of another profile.".into()),
            Err(problem) => sources.push(format!(
                "The folder next to this one was left out. {problem}"
            )),
        }
    }
    let (own, tagged) = if is_tagged {
        (&other, chosen)
    } else {
        (chosen, &other)
    };
    let (comments, posts) = own.comment_total();
    if posts > 0 {
        sources.push(format!(
            "Comments counted by the site: {comments}, on {posts} of the posts. Only some commenters' names are saved."
        ));
    }
    let lines = own
        .engagement(tagged, &days_of)
        .into_iter()
        .map(|one| {
            let line = engaged_line(&one);
            (one.name, line)
        })
        .collect();
    (lines, sources)
}

#[derive(Default)]
pub struct MentionsPage {
    /// Where the stories of --watch-stories are noted.
    data: Option<PathBuf>,
    /// The folder that was chosen last.
    folder: String,
    view: Option<Result<View, String>>,
    /// The list that is on screen.
    tab: Tab,
}

impl MentionsPage {
    pub fn new(data: Option<PathBuf>) -> Self {
        Self {
            data,
            ..Self::default()
        }
    }

    fn open(&mut self, folder: &Path) {
        self.folder = folder.to_string_lossy().into_owned();
        let data = self.data.as_deref();
        self.view = Some(Manifest::load(folder).map(|manifest| {
            let site = Site::find(&manifest.platform)
                .map_or(manifest.platform.as_str(), |site| site.name());
            let (engaged, sources) = engagement(folder, &manifest);
            let (trail, trail_problem) = places(folder, &manifest, data);
            View {
                trail,
                trail_problem,
                engaged,
                sources,
                title: format!("Mentions of {site} / {}", manifest.username),
                mentioned: manifest
                    .accounts()
                    .into_iter()
                    .map(|(name, count)| {
                        let posts = if count == 1 { "post" } else { "posts" };
                        let line = format!("@{name} - {count} {posts}");
                        (name, line)
                    })
                    .collect(),
                suggested: manifest
                    .suggested
                    .into_iter()
                    .map(|name| {
                        let line = format!("@{name}");
                        (name, line)
                    })
                    .collect(),
            }
        }));
    }

    /// Returns the username to search for, when one was clicked.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        ui.heading("Mentions");
        ui.label("Choose the folder with the saved posts of one profile, such as \"Instagram - username\".");
        if ui.button("Choose folder…").clicked()
            && let Some(folder) =
                dialogs::choose_folder("Which posts should be looked through?", &self.folder)
        {
            self.open(&folder);
        }
        let view = match self.view.as_ref()? {
            Ok(view) => view,
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                return None;
            }
        };
        ui.add_space(8.0);
        ui.heading(&view.title);
        ui.horizontal(|ui| {
            for (tab, label, accounts) in [
                (Tab::Mentioned, "Mentioned", &view.mentioned),
                (Tab::Suggested, "Suggested for you", &view.suggested),
                (Tab::Engagement, "Engagement", &view.engaged),
            ] {
                let label = format!("{label} ({})", accounts.len());
                ui.selectable_value(&mut self.tab, tab, label);
            }
            let label = format!("Places ({})", view.trail.len());
            ui.selectable_value(&mut self.tab, Tab::Places, label);
        });
        if self.tab == Tab::Places {
            show_places(ui, view);
            return None;
        }
        let (accounts, nobody, about) = match self.tab {
            Tab::Mentioned => (
                &view.mentioned,
                NOBODY,
                "Accounts this profile tagged or mentioned in its posts. Leads, not proof.",
            ),
            Tab::Suggested => (
                &view.suggested,
                NONE_SUGGESTED,
                "Accounts Instagram suggested on this profile. The choice can depend on the account you logged in with. Leads, not proof.",
            ),
            Tab::Engagement => (
                &view.engaged,
                NO_ENGAGEMENT,
                "Accounts that show up most in the saved posts: tagged, commenting, or tagging this profile. Likes are not saved. Leads, not proof.",
            ),
            Tab::Places => return None,
        };
        if self.tab == Tab::Engagement {
            for source in &view.sources {
                ui.weak(source);
            }
        }
        if accounts.is_empty() {
            ui.label(nobody);
            return None;
        }
        ui.label(about);
        ui.weak("Click a name to search for it on other sites.");
        let mut clicked = None;
        let height = ui.text_style_height(&egui::TextStyle::Body);
        egui::ScrollArea::vertical()
            .id_salt(("mentions_list", self.tab as u8))
            .auto_shrink([false, false])
            .show_rows(ui, height, accounts.len(), |ui, rows| {
                for (name, line) in &accounts[rows] {
                    if ui.link(line).clicked() {
                        clicked = Some(name.clone());
                    }
                }
            });
        clicked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the page once. Returns the clicked name and every text with its place.
    fn draw(
        page: &mut MentionsPage,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> (Option<String>, Vec<(String, egui::Rect)>) {
        let mut clicked = None;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 700.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                clicked = clicked.take().or(page.show(ui));
            });
        });
        let texts = output.shapes.into_iter().filter_map(|shape| {
            let egui::Shape::Text(text) = shape.shape else {
                return None;
            };
            Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
        });
        (clicked, texts.collect())
    }

    #[test]
    fn a_clicked_account_is_searched() {
        let root = tempfile::tempdir().unwrap();
        let manifest = r#"{"platform": "instagram", "username": "fixture",
            "mentions": {"a": ["friend", "zoe"], "b": ["zoe"]}}"#;
        std::fs::write(root.path().join("manifest.json"), manifest).unwrap();
        let ctx = egui::Context::default();
        let mut page = MentionsPage::default();
        page.open(root.path());
        // The first pass only measures.
        draw(&mut page, &ctx, Vec::new());
        let (_, texts) = draw(&mut page, &ctx, Vec::new());
        let place = |wanted: &str| {
            let found = texts.iter().find(|(text, _)| text == wanted);
            found.unwrap_or_else(|| panic!("{wanted}")).1
        };
        place("Mentions of Instagram / fixture");
        place("@friend - 1 post");
        let pos = place("@zoe - 2 posts").center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut clicked = None;
        for event in [egui::Event::PointerMoved(pos), button(true), button(false)] {
            clicked = clicked.or(draw(&mut page, &ctx, vec![event]).0);
        }
        assert_eq!(clicked.as_deref(), Some("zoe"));
    }

    #[test]
    fn suggested_accounts_have_a_list_of_their_own() {
        let root = tempfile::tempdir().unwrap();
        let manifest = r#"{"platform": "instagram", "username": "fixture",
            "mentions": {"a": ["friend"]}, "suggested": ["adam", "zoe"]}"#;
        std::fs::write(root.path().join("manifest.json"), manifest).unwrap();
        let ctx = egui::Context::default();
        let mut page = MentionsPage::default();
        page.open(root.path());
        let mut texts = |tab| {
            page.tab = tab;
            draw(&mut page, &ctx, Vec::new());
            let (_, texts) = draw(&mut page, &ctx, Vec::new());
            Vec::from_iter(texts.into_iter().map(|(text, _)| text))
        };
        let has = |texts: &[String], wanted: &str| texts.iter().any(|text| text == wanted);
        let mentioned = texts(Tab::Mentioned);
        assert!(has(&mentioned, "Mentioned (1)") && has(&mentioned, "Suggested for you (2)"));
        assert!(has(&mentioned, "@friend - 1 post") && !has(&mentioned, "@zoe"));
        let suggested = texts(Tab::Suggested);
        assert!(has(&suggested, "@adam") && has(&suggested, "@zoe"));
        assert!(!has(&suggested, "@friend - 1 post"));
    }

    #[test]
    fn engagement_joins_the_tagged_folder_and_dates_from_the_files() {
        let root = tempfile::tempdir().unwrap();
        let save = |folder: &str, file: &str, lists: &str| {
            let folder = root.path().join(folder);
            std::fs::create_dir(&folder).unwrap();
            let manifest =
                format!(r#"{{"platform": "instagram", "username": "fixture", {lists}}}"#);
            std::fs::write(folder.join("manifest.json"), manifest).unwrap();
            std::fs::write(folder.join(file), "").unwrap();
            folder
        };
        let own = save(
            "Instagram - fixture",
            "2026-01-05 a 2.jpg",
            r#""mentions": {"a": ["zoe"]}"#,
        );
        let tagged = save(
            "Instagram - fixture tagged",
            "2026-02-05 t.mp4",
            r#""posters": {"t": "zoe"}"#,
        );
        // Either folder of the two gives the same ranking.
        for folder in [own, tagged] {
            let mut page = MentionsPage::default();
            page.open(&folder);
            let view = page.view.unwrap().unwrap();
            assert_eq!(
                view.engaged[0].1,
                "@zoe - 2 posts (tagged or mentioned in 1, tagged this profile in 1), newest 2026-02-05"
            );
        }
    }

    #[test]
    fn places_of_posts_tagged_posts_and_stories_make_one_trail() {
        let root = tempfile::tempdir().unwrap();
        let save = |folder: &str, file: &str, text: String| {
            let folder = root.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(file), text).unwrap();
            folder
        };
        let manifest =
            |rest: &str| format!(r#"{{"platform": "instagram", "username": "fixture", {rest}}}"#);
        let own = save(
            "Instagram - fixture",
            "manifest.json",
            manifest(r#""places": {"a": {"name": "Pier", "at": [1.0, 2.0]}}"#),
        );
        save("Instagram - fixture", "2026-03-01 a.jpg", String::new());
        save(
            "Instagram - fixture tagged",
            "manifest.json",
            manifest(r#""posters": {"t": "zoe"}, "places": {"t": {"name": "Park"}}"#),
        );
        save(
            "Instagram - fixture tagged",
            "2026-01-01 t.jpg",
            String::new(),
        );
        save(
            "stories",
            "fixture.json",
            r#"{"items": [{"kind": "story", "id": "1", "media": "m", "sha256": "s",
                "file": "2026-02-01 story s.jpg", "first_seen": "2026-02-01T00:00:00Z",
                "place": {"name": "Cafe", "at": [1.1, 2.1]}}]}"#
                .into(),
        );
        let ctx = egui::Context::default();
        let mut page = MentionsPage::new(Some(root.path().to_owned()));
        page.open(&own);
        page.tab = Tab::Places;
        draw(&mut page, &ctx, Vec::new());
        let (_, texts) = draw(&mut page, &ctx, Vec::new());
        let lines: Vec<_> = texts
            .iter()
            .map(|(text, _)| text.as_str())
            .filter(|text| text.contains(". 20"))
            .collect();
        assert_eq!(
            lines,
            [
                "1. 2026-01-01 - Park (post by @zoe)",
                "2. 2026-02-01 - Cafe (story)",
                "3. 2026-03-01 - Pier (post)",
            ]
        );
    }

    #[test]
    fn posts_saved_before_mentions_say_that_there_are_none() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("TikTok - fixture");
        std::fs::create_dir(&folder).unwrap();
        let ctx = egui::Context::default();
        let mut page = MentionsPage::default();
        page.open(&folder);
        draw(&mut page, &ctx, Vec::new());
        let (_, texts) = draw(&mut page, &ctx, Vec::new());
        let has = |wanted: &str| texts.iter().any(|(text, _)| text == wanted);
        assert!(has("Mentions of TikTok / fixture") && has(NOBODY));
    }
}
