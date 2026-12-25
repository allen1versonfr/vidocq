//! The "Reverse image search" page: lists the web pages that show a picture.

use std::sync::mpsc;

use eframe::egui;

use super::{
    media,
    reverse_image::{self, Run, SavedPicture, Sighting},
};

fn headline(count: usize) -> String {
    match count {
        0 => "Yandex found no pages with this picture.".into(),
        1 => "Found 1 page that shows this picture".into(),
        _ => format!("Found {count} pages that show this picture"),
    }
}

#[derive(Default)]
pub struct ReverseImagePage {
    input: String,
    run: Option<Run>,
    /// The picture of the last search.
    asked: String,
    problem: String,
    sightings: Option<Vec<Sighting>>,
    /// Read again whenever the page is opened, because other pages save pictures.
    saved: Option<Vec<SavedPicture>>,
}

impl ReverseImagePage {
    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        let address = match reverse_image::search_url(&self.input) {
            Ok(address) => address,
            Err(problem) => {
                self.problem = format!("{problem}.");
                return;
            }
        };
        self.sightings = None;
        self.asked = self.input.trim().to_owned();
        let repaint = ctx.clone();
        self.run = Some(reverse_image::start(address, move || {
            repaint.request_repaint();
        }));
    }

    /// Takes in the answer, also while another page is open.
    pub fn poll(&mut self, open: bool) {
        if !open {
            self.saved = None;
        }
        let Some(run) = &self.run else {
            return;
        };
        let result = match run.answer.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Something went wrong".into()),
        };
        self.run = None;
        match result {
            Ok(sightings) => self.sightings = Some(sightings),
            Err(problem) => self.problem = format!("{problem}."),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui));
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        ui.heading("Reverse image search");
        ui.label("Paste the address of a picture on the web.");
        let ready = !self.busy();
        let field = ui.add_enabled(
            ready,
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("https://example.org/picture.jpg")
                .font(egui::TextStyle::Heading)
                .desired_width(420.0),
        );
        let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if ready {
            let button = egui::Button::new(egui::RichText::new("Search").size(17.0))
                .min_size(egui::vec2(150.0, 36.0));
            if ui.add(button).clicked() || enter {
                self.start(ui.ctx());
            }
        } else {
            self.show_progress(ui);
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        self.show_sightings(ui);
        self.show_saved(ui);
        ui.add_space(8.0);
        ui.weak("The address is sent to Yandex, a Russian search engine, which opens the picture itself. No login is needed. Vidocq doesn't save the answer.");
    }

    fn show_progress(&mut self, ui: &mut egui::Ui) {
        let mut stop = false;
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label("Asking Yandex about the picture…");
            stop = ui.button("Stop").clicked();
        });
        if stop {
            self.run = None;
            self.problem = "Stopped.".into();
        }
    }

    fn show_sightings(&self, ui: &mut egui::Ui) {
        let Some(sightings) = &self.sightings else {
            return;
        };
        ui.add_space(8.0);
        ui.strong(headline(sightings.len()));
        ui.add(egui::Label::new(egui::RichText::new(&self.asked).weak()).truncate());
        if sightings.is_empty() {
            return;
        }
        ui.colored_label(
            super::caution_color(ui),
            "Yandex also lists pages with pictures that only look alike. Open a page to be sure.",
        );
        ui.group(|ui| {
            egui::ScrollArea::vertical()
                .id_salt("sightings")
                .max_height(360.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for sighting in sightings {
                        ui.horizontal_wrapped(|ui| {
                            ui.hyperlink_to(&sighting.title, &sighting.page_url);
                            ui.weak(&sighting.domain);
                            if let Some(thumbnail) = &sighting.thumbnail {
                                ui.hyperlink_to("Small copy", thumbnail).on_hover_text(
                                    "Opens Yandex's small copy of the picture on that page.",
                                );
                            }
                        });
                    }
                });
        });
    }

    fn show_saved(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        ui.strong("Or pick a picture saved by Vidocq");
        let saved = self.saved.get_or_insert_with(|| {
            media::root().map_or_else(Vec::new, |root| reverse_image::saved(&root))
        });
        if saved.is_empty() {
            ui.weak("There are none yet. Save pictures in the results saves some.");
            return;
        }
        let ready = self.run.is_none();
        let mut chosen = None;
        ui.group(|ui| {
            let height = ui.spacing().interact_size.y;
            egui::ScrollArea::vertical()
                .id_salt("saved_pictures")
                .max_height(260.0)
                .auto_shrink([false, true])
                .show_rows(ui, height, saved.len(), |ui, rows| {
                    for picture in &saved[rows] {
                        ui.horizontal(|ui| {
                            let button = ui.add_enabled(ready, egui::Button::new("Search"));
                            if button.clicked() {
                                chosen = Some(picture.image_url.clone());
                            }
                            ui.add(egui::Label::new(&picture.label).truncate());
                        });
                    }
                });
        });
        ui.weak("Yandex opens the address the picture came from, not the file on this computer. Some addresses stop working after a while, and an old one can show a newer picture by now. Frames from videos have no address, so they are not listed.");
        if let Some(address) = chosen {
            self.input = address;
            self.start(ui.ctx());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_is_told_in_plain_words() {
        assert_eq!(headline(0), "Yandex found no pages with this picture.");
        assert_eq!(headline(1), "Found 1 page that shows this picture");
        assert_eq!(headline(12), "Found 12 pages that show this picture");
    }

    #[test]
    fn a_wrong_address_starts_nothing() {
        let mut page = ReverseImagePage {
            input: "not an address".into(),
            ..ReverseImagePage::default()
        };
        page.start(&egui::Context::default());
        assert!(!page.busy() && page.problem.ends_with('.'));
    }

    #[test]
    fn results_and_saved_pictures_are_drawn_together() {
        let sighting = Sighting {
            title: "Fixture page".into(),
            page_url: "https://example.org/page".into(),
            domain: "example.org".into(),
            thumbnail: Some("https://example.org/small.jpg".into()),
        };
        let picture = SavedPicture {
            label: "github / fixture / profile.png".into(),
            image_url: "https://example.org/a.png".into(),
        };
        let mut page = ReverseImagePage {
            sightings: Some(vec![sighting]),
            saved: Some(vec![picture]),
            ..ReverseImagePage::default()
        };
        let ctx = egui::Context::default();
        let mut drawn = String::new();
        // The first pass only measures.
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| page.show(ui));
            });
            drawn = format!("{:?}", output.shapes);
        }
        for text in [
            "Found 1 page",
            "Fixture page",
            "github / fixture / profile.png",
        ] {
            assert!(drawn.contains(text), "{text}");
        }
        // Drawing must not start a search.
        assert!(!page.busy());
    }

    #[test]
    fn the_answer_is_taken_in_while_another_page_is_open() {
        let (sender, answer) = mpsc::channel();
        let mut page = ReverseImagePage {
            run: Some(Run { answer }),
            saved: Some(Vec::new()),
            ..ReverseImagePage::default()
        };
        page.poll(true);
        assert!(page.busy() && page.saved.is_some());
        sender.send(Ok(Vec::new())).unwrap();
        page.poll(false);
        assert!(!page.busy() && page.saved.is_none());
        assert_eq!(page.sightings, Some(Vec::new()));
    }
}
