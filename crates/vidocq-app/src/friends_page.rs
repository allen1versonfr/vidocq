//! The "Friend edges" page: who follows each other, read from the saved follow lists.
//! Nothing is asked on the web here.

use std::path::Path;

use eframe::egui;

use super::{
    follow_history::{self, Diff, FirstSeen, History},
    follows::{self, Follows, List, SavedProfile},
    posts::Site,
};

const NOTHING_SAVED: &str =
    "Save the following and followers lists first, on the Following & followers page.";

/// What is on screen about one profile.
struct View {
    incomplete: bool,
    mutual: Vec<String>,
    /// The profile follows them, but they don't follow back.
    following_only: Vec<String>,
    /// They follow the profile, but it doesn't follow back.
    followers_only: Vec<String>,
    /// What changed in each list at the newest run, and when its names were first seen.
    changes: Vec<(&'static str, Diff, FirstSeen)>,
}

impl View {
    fn new(follows: &Follows, history: &History) -> Self {
        let (following_only, followers_only) = follows::one_way(follows);
        Self {
            incomplete: follows.incomplete(),
            mutual: follows::mutual(follows),
            following_only,
            followers_only,
            changes: [List::Following, List::Followers]
                .into_iter()
                .filter_map(|list| {
                    Some((list.name(), history.diff(list)?, history.first_seen(list)))
                })
                .collect(),
        }
    }
}

/// What was read from the disk.
struct Loaded {
    /// The newest first.
    profiles: Vec<SavedProfile>,
    /// Which of them is on screen.
    shown: usize,
    /// Nothing when its file is gone or damaged.
    view: Option<View>,
}

impl Loaded {
    /// Shows the wanted profile, or else the newest one.
    fn read(root: &Path, wanted: Option<&SavedProfile>) -> Self {
        let profiles = follows::list(root);
        let same = |profile: &SavedProfile| {
            wanted.is_some_and(|wanted| {
                (&wanted.platform, &wanted.username) == (&profile.platform, &profile.username)
            })
        };
        let shown = profiles.iter().position(same).unwrap_or(0);
        let view = profiles
            .get(shown)
            .and_then(|profile| follows::saved(root, &profile.platform, &profile.username))
            .map(|follows| {
                // A damaged history shows no changes. The next run says what is wrong.
                let history = follow_history::load(root, &follows.platform, &follows.username);
                View::new(&follows, &history.unwrap_or_default())
            });
        Self {
            profiles,
            shown,
            view,
        }
    }
}

#[derive(Default)]
pub struct FriendsPage {
    wanted: Option<SavedProfile>,
    /// Read again whenever the page is opened, because another page saves the lists.
    loaded: Option<Loaded>,
}

fn title(profile: &SavedProfile) -> String {
    let site = Site::find(&profile.platform).map_or(profile.platform.as_str(), |site| site.name());
    format!("{site} / {}", profile.username)
}

fn headline(friends: usize) -> String {
    match friends {
        0 => "Friends: no accounts follow each other here.".into(),
        1 => "Friends: 1 account and this profile follow each other. It is likely a real-life friend, not proof.".into(),
        _ => format!(
            "Friends: {friends} accounts follow each other here. They are likely real-life friends, not proof."
        ),
    }
}

/// Lists the names. Returns the one that was clicked.
fn show_names(
    ui: &mut egui::Ui,
    id: &str,
    names: &[String],
    first_seen: &FirstSeen,
) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let mut clicked = None;
    let height = ui.text_style_height(&egui::TextStyle::Body);
    ui.group(|ui| {
        egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height(320.0)
            .auto_shrink([false, true])
            .show_rows(ui, height, names.len(), |ui, rows| {
                for name in &names[rows] {
                    if ui.link(follow_history::label(name, first_seen)).clicked() {
                        clicked = Some(name.clone());
                    }
                }
            });
    });
    clicked
}

impl View {
    fn show(&self, ui: &mut egui::Ui) -> Option<String> {
        ui.label(headline(self.mutual.len()));
        if self.incomplete {
            ui.colored_label(
                super::caution_color(ui),
                "This list is incomplete, so some friends may be missing.",
            );
        }
        if !self.mutual.is_empty() {
            ui.weak("Click a name to search for it on other sites.");
        }
        let undated = FirstSeen::new();
        let friend = show_names(ui, "friends", &self.mutual, &undated);
        ui.add_space(6.0);
        let one_way = egui::CollapsingHeader::new("One-way")
            .id_salt("one_way")
            .show(ui, |ui| {
                if self.incomplete {
                    ui.label(
                        "Some of these may follow each other after all, because names are missing.",
                    );
                }
                ui.label(format!("Follows them only: {}", self.following_only.len()));
                let following = show_names(ui, "following_only", &self.following_only, &undated);
                ui.label(format!("Followers only: {}", self.followers_only.len()));
                following.or(show_names(
                    ui,
                    "followers_only",
                    &self.followers_only,
                    &undated,
                ))
            });
        let changes = egui::CollapsingHeader::new("Changes")
            .id_salt("changes")
            .show(ui, |ui| self.show_changes(ui));
        friend
            .or(one_way.body_returned.flatten())
            .or(changes.body_returned.flatten())
    }

    fn show_changes(&self, ui: &mut egui::Ui) -> Option<String> {
        if self.changes.is_empty() {
            ui.label("No earlier run to compare with yet.");
        }
        let mut clicked = None;
        for (list, diff, first_seen) in &self.changes {
            ui.strong(format!("Under {list}, from {} to {}", diff.from, diff.to));
            for (what, names) in [("New", &diff.followed), ("Gone", &diff.unfollowed)] {
                ui.label(format!("{what}: {}", names.len()));
                let id = format!("{what} {list}");
                clicked = clicked.or(show_names(ui, &id, names, first_seen));
            }
        }
        clicked
    }
}

impl FriendsPage {
    /// Forgets the lists while another page is open.
    pub fn poll(&mut self, open: bool) {
        if !open {
            self.loaded = None;
        }
    }

    /// Returns the username to search for, when one was clicked.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let root = follows::root();
        self.show_from(ui, root.as_deref())
    }

    fn show_from(&mut self, ui: &mut egui::Ui, root: Option<&Path>) -> Option<String> {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui, root))
            .inner
    }

    fn contents(&mut self, ui: &mut egui::Ui, root: Option<&Path>) -> Option<String> {
        ui.heading("Friend edges");
        let Some(root) = root else {
            ui.label("Vidocq has no folder on this computer to work in.");
            return None;
        };
        let wanted = self.wanted.as_ref();
        let loaded = self
            .loaded
            .get_or_insert_with(|| Loaded::read(root, wanted));
        let Some(profile) = loaded.profiles.get(loaded.shown) else {
            ui.label(NOTHING_SAVED);
            return None;
        };
        let mut shown = loaded.shown;
        ui.horizontal(|ui| {
            ui.label("Saved profile");
            egui::ComboBox::from_id_salt("saved_follows")
                .width(280.0)
                .selected_text(title(profile))
                .show_ui(ui, |ui| {
                    for (index, profile) in loaded.profiles.iter().enumerate() {
                        ui.selectable_value(&mut shown, index, title(profile));
                    }
                });
        });
        ui.add_space(8.0);
        ui.heading(title(profile));
        ui.weak(format!("Lists saved: {}", profile.fetched_at));
        let clicked = match &loaded.view {
            Some(view) => view.show(ui),
            None => {
                ui.label(NOTHING_SAVED);
                None
            }
        };
        if shown != loaded.shown {
            self.wanted = Some(loaded.profiles[shown].clone());
            self.loaded = None;
            ui.ctx().request_repaint();
        }
        clicked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follows(username: &str, fetched_at: &str) -> Follows {
        Follows {
            platform: "instagram".into(),
            username: username.into(),
            fetched_at: fetched_at.into(),
            following: vec!["both".into(), "idol".into()],
            followers: vec!["Both".into(), "fan".into()],
            ..Follows::default()
        }
    }

    /// Draws the page once. Returns the clicked name and every text with its place.
    fn draw(
        page: &mut FriendsPage,
        ctx: &egui::Context,
        root: &Path,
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
                clicked = clicked.take().or(page.show_from(ui, Some(root)));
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

    fn has(texts: &[(String, egui::Rect)], wanted: &str) -> bool {
        texts.iter().any(|(text, _)| text == wanted)
    }

    #[test]
    fn the_number_of_friends_is_told_in_plain_words() {
        assert_eq!(
            headline(12),
            "Friends: 12 accounts follow each other here. They are likely real-life friends, not proof."
        );
        assert!(headline(1).contains("1 account and") && headline(1).contains("not proof"));
        assert!(headline(0).contains("no accounts"));
    }

    #[test]
    fn without_saved_lists_the_page_says_what_to_do() {
        let root = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut page = FriendsPage::default();
        draw(&mut page, &ctx, root.path(), Vec::new());
        let (_, texts) = draw(&mut page, &ctx, root.path(), Vec::new());
        assert!(has(&texts, NOTHING_SAVED));
    }

    #[test]
    fn a_clicked_friend_is_searched() {
        let root = tempfile::tempdir().unwrap();
        let mut partial = follows("fixture", "2026-01-01T00:00:00Z");
        partial.followers_partial = true;
        follows::save(root.path(), &partial).unwrap();
        let ctx = egui::Context::default();
        let mut page = FriendsPage::default();
        // The first pass only measures.
        draw(&mut page, &ctx, root.path(), Vec::new());
        let (clicked, texts) = draw(&mut page, &ctx, root.path(), Vec::new());
        assert_eq!(clicked, None);
        assert!(has(&texts, "Instagram / fixture"));
        assert!(has(
            &texts,
            "This list is incomplete, so some friends may be missing."
        ));
        assert!(has(&texts, "One-way") && !has(&texts, "@idol"));

        let (_, place) = texts.iter().find(|(text, _)| text == "@both").unwrap();
        let pos = place.center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut clicked = None;
        for event in [egui::Event::PointerMoved(pos), button(true), button(false)] {
            clicked = clicked.or(draw(&mut page, &ctx, root.path(), vec![event]).0);
        }
        assert_eq!(clicked.as_deref(), Some("both"));
    }

    #[test]
    fn the_newest_profile_is_shown_until_another_is_chosen() {
        let root = tempfile::tempdir().unwrap();
        follows::save(root.path(), &follows("older", "2026-01-01T00:00:00Z")).unwrap();
        follows::save(root.path(), &follows("newer", "2026-02-01T00:00:00Z")).unwrap();
        let first = Loaded::read(root.path(), None);
        assert_eq!(first.profiles[first.shown].username, "newer");
        let view = first.view.unwrap();
        assert_eq!(view.mutual, ["both"]);
        assert_eq!(view.following_only, ["idol"]);
        assert_eq!(view.followers_only, ["fan"]);
        assert!(!view.incomplete);

        let second = Loaded::read(root.path(), Some(&first.profiles[1]));
        assert_eq!(second.profiles[second.shown].username, "older");
    }

    #[test]
    fn lists_are_read_again_when_the_page_is_opened_again() {
        let root = tempfile::tempdir().unwrap();
        let mut page = FriendsPage {
            loaded: Some(Loaded::read(root.path(), None)),
            ..FriendsPage::default()
        };
        page.poll(true);
        assert!(page.loaded.is_some());
        page.poll(false);
        assert!(page.loaded.is_none());
    }
}
