//! The "Mentions" page: whom the saved posts of a profile tag or mention. Nothing is asked
//! on the web here.

use std::path::Path;

use eframe::egui;

use super::{
    dialogs,
    posts::{Manifest, Site},
};

const NOBODY: &str = "No tagged accounts were found in the saved posts.";

struct View {
    title: String,
    /// With the number of posts that name each.
    accounts: Vec<(String, usize)>,
}

#[derive(Default)]
pub struct MentionsPage {
    /// The folder that was chosen last.
    folder: String,
    view: Option<Result<View, String>>,
}

impl MentionsPage {
    fn open(&mut self, folder: &Path) {
        self.folder = folder.to_string_lossy().into_owned();
        self.view = Some(Manifest::load(folder).map(|manifest| {
            let site = Site::find(&manifest.platform)
                .map_or(manifest.platform.as_str(), |site| site.name());
            View {
                title: format!("Mentions of {site} / {}", manifest.username),
                accounts: manifest.accounts(),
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
        if view.accounts.is_empty() {
            ui.label(NOBODY);
            return None;
        }
        ui.label("Accounts this profile tagged or mentioned in its posts. Leads, not proof.");
        ui.weak("Click a name to search for it on other sites.");
        let mut clicked = None;
        let height = ui.text_style_height(&egui::TextStyle::Body);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, height, view.accounts.len(), |ui, rows| {
                for (name, count) in &view.accounts[rows] {
                    let posts = if *count == 1 { "post" } else { "posts" };
                    if ui.link(format!("@{name} - {count} {posts}")).clicked() {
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
