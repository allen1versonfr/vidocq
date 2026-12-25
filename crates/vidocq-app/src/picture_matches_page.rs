//! The "Picture matches" page: accounts that have the same saved profile picture. Nothing is
//! asked on the web here.

use std::path::PathBuf;

use eframe::egui;

use super::{
    job::Job,
    media::{self, Group},
    sites,
};

const NO_MATCHES: &str =
    "No saved pictures match each other yet. Save pictures on the Results page first.";
const NOTHING_SAVED: &str = "No pictures were saved yet. Save pictures on the Results page first.";

#[derive(Default)]
pub struct PictureMatchesPage {
    scan: Job<Vec<Group>>,
}

impl PictureMatchesPage {
    fn start(&mut self, ctx: &egui::Context, root: Option<PathBuf>) {
        let Some(root) = root else {
            self.scan
                .fail("Vidocq has no folder on this computer to work in.".into());
            return;
        };
        self.scan.start(ctx, move || {
            if root.is_dir() {
                Ok(media::matches(&root))
            } else {
                Err(NOTHING_SAVED.into())
            }
        });
    }

    /// Returns the username to search for, when one was clicked.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui))
            .inner
    }

    fn contents(&mut self, ui: &mut egui::Ui) -> Option<String> {
        ui.heading("Picture matches");
        ui.label("Accounts whose saved profile pictures look the same. That is a lead, not proof — people reuse pictures.");
        if self.scan.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Comparing the saved pictures…");
            });
        } else if ui.button("Scan saved pictures").clicked() {
            self.start(ui.ctx(), media::root());
        }
        let groups = match self.scan.answer.as_ref()? {
            Ok(groups) => groups,
            Err(problem) => {
                ui.label(problem);
                return None;
            }
        };
        if groups.is_empty() {
            ui.label(NO_MATCHES);
            return None;
        }
        ui.weak("Click an account to search for its username on other sites.");
        let mut clicked = None;
        for group in groups {
            ui.add_space(8.0);
            ui.strong(format!(
                "Same picture in {} accounts:",
                group.accounts.len()
            ));
            for (platform, username) in &group.accounts {
                let label = format!("{} / {username}", sites::title(platform));
                if ui.link(label).clicked() {
                    clicked = Some(sites::short_name(platform, username).to_owned());
                }
            }
        }
        clicked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the page once. Returns the clicked name and every text with its place.
    fn draw(
        page: &mut PictureMatchesPage,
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
        let ctx = egui::Context::default();
        let mut page = PictureMatchesPage::default();
        page.scan.answer = Some(Ok(vec![Group {
            accounts: vec![
                ("bluesky".into(), "fixture.bsky.social".into()),
                ("instagram".into(), "other".into()),
            ],
            look: "look".into(),
        }]));
        // The first pass only measures.
        draw(&mut page, &ctx, Vec::new());
        let (_, texts) = draw(&mut page, &ctx, Vec::new());
        let place = |wanted: &str| {
            let found = texts.iter().find(|(text, _)| text == wanted);
            found.unwrap_or_else(|| panic!("{wanted} in {texts:?}")).1
        };
        place("Same picture in 2 accounts:");
        place("Instagram / other");
        let pos = place("Bluesky / fixture.bsky.social").center();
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
        assert_eq!(clicked.as_deref(), Some("fixture"));
    }

    #[test]
    fn without_matches_the_page_says_why() {
        let root = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        for (folder, expected) in [
            (root.path().to_owned(), NO_MATCHES),
            (root.path().join("missing"), NOTHING_SAVED),
        ] {
            let mut page = PictureMatchesPage::default();
            page.start(&ctx, Some(folder));
            while page.scan.busy() {
                std::thread::yield_now();
            }
            draw(&mut page, &ctx, Vec::new());
            let (_, texts) = draw(&mut page, &ctx, Vec::new());
            assert!(texts.iter().any(|(text, _)| text == expected), "{texts:?}");
        }
    }
}
