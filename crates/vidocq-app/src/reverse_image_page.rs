//! The "Reverse image search" page: lists the web pages that show a picture.

use std::{
    path::PathBuf,
    sync::{atomic::Ordering, mpsc},
    time::Duration,
};

use eframe::egui;

use super::{
    dialogs,
    face_match::{self, Embedding},
    face_search::{self, FaceRun, Progress, Report},
    job::Job,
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

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Full,
    Face,
}

#[derive(Default)]
pub struct ReverseImagePage {
    input: String,
    run: Option<Run>,
    /// The picture of the last search.
    asked: String,
    problem: String,
    sightings: Option<Vec<Sighting>>,
    /// The second search, with only the face. Stays empty for an address.
    face: Job<FaceRun>,
    tab: Tab,
    crawl: Job<Report>,
    progress: Progress,
    /// Read again whenever the page is opened, because other pages save pictures.
    saved: Option<Vec<SavedPicture>>,
}

impl ReverseImagePage {
    pub fn busy(&self) -> bool {
        self.run.is_some() || self.face.running() || self.crawl.running()
    }

    /// Forgets the last search and everything that came after it.
    fn clear(&mut self) {
        self.progress.stopped.store(true, Ordering::Relaxed);
        self.progress = Progress::default();
        self.run = None;
        self.face = Job::default();
        self.crawl = Job::default();
        self.tab = Tab::Full;
        self.sightings = None;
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
        self.clear();
        self.asked = self.input.trim().to_owned();
        let repaint = ctx.clone();
        self.run = Some(reverse_image::start(address, move || {
            repaint.request_repaint();
        }));
    }

    fn start_file(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.problem.clear();
        self.clear();
        self.asked = path.display().to_string();
        let picture = path.clone();
        self.face
            .start(ctx, move || face_search::search_face(&picture));
        let repaint = ctx.clone();
        self.run = Some(reverse_image::start_file(path, move || {
            repaint.request_repaint();
        }));
    }

    /// Takes in the answer, also while another page is open.
    pub fn poll(&mut self, open: bool) {
        if !open {
            self.saved = None;
        }
        self.face.busy();
        // A look through the pages may have saved pictures.
        if self.crawl.running() && !self.crawl.busy() {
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
        ui.label("Paste the address of a picture on the web, or choose a file on this computer.");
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
            if ui.button("Choose file…").clicked()
                && let Some(path) = dialogs::photo()
            {
                self.start_file(ui.ctx(), path);
            }
        } else if !self.crawl.running() {
            self.show_progress(ui);
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        self.show_results(ui);
        self.show_matches(ui);
        self.show_saved(ui);
        ui.add_space(8.0);
        ui.weak("Yandex, a Russian search engine, gets the address, or the whole file you choose, including details stored in it such as where it was taken. A face found in a chosen file is sent to Yandex too. No login is needed. Vidocq doesn't save the answer, only the pictures it finds with the same face.");
    }

    fn show_progress(&mut self, ui: &mut egui::Ui) {
        let mut stop = false;
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label("Asking Yandex about the picture…");
            stop = ui.button("Stop").clicked();
        });
        if stop {
            self.clear();
            self.problem = "Stopped.".into();
        }
    }

    fn show_results(&mut self, ui: &mut egui::Ui) {
        if self.face.running() || self.face.answer.is_some() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Full, "Full picture");
                ui.selectable_value(&mut self.tab, Tab::Face, "Face");
            });
        }
        let sightings = match self.tab {
            Tab::Full => self.sightings.as_ref(),
            Tab::Face => match &self.face.answer {
                Some(Ok(FaceRun {
                    sightings: Ok(sightings),
                    ..
                })) => Some(sightings),
                Some(Ok(FaceRun {
                    sightings: Err(problem),
                    ..
                }))
                | Some(Err(problem)) => {
                    ui.weak(format!("{problem}."));
                    None
                }
                None => {
                    ui.weak("Looking for a face…");
                    None
                }
            },
        };
        if let Some(sightings) = sightings {
            self.show_sightings(ui, sightings);
        }
    }

    fn show_sightings(&self, ui: &mut egui::Ui, sightings: &[Sighting]) {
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

    /// The face of the chosen file and the pages that can be looked at for it.
    fn to_visit(&self) -> Option<(Embedding, Vec<Sighting>)> {
        let Some(Ok(face)) = &self.face.answer else {
            return None;
        };
        let pages = face_search::pages(
            face.sightings.as_deref().unwrap_or_default(),
            self.sightings.as_deref().unwrap_or_default(),
        );
        (!pages.is_empty()).then_some((face.source, pages))
    }

    fn show_matches(&mut self, ui: &mut egui::Ui) {
        if self.crawl.running() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(self.progress.line.lock().unwrap().as_str());
                // What was found so far is still shown.
                if ui.button("Stop").clicked() {
                    self.progress.stopped.store(true, Ordering::Relaxed);
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(150));
            return;
        }
        if self.run.is_none()
            && !self.face.running()
            && let Some((source, pages)) = self.to_visit()
        {
            ui.add_space(8.0);
            let button = format!(
                "Look for this face on {} {}",
                pages.len(),
                if pages.len() == 1 { "page" } else { "pages" }
            );
            if ui.button(button).clicked() {
                self.progress = Progress::default();
                let progress = self.progress.clone();
                self.crawl.start(ui.ctx(), move || {
                    face_search::crawl(pages, source, &progress)
                });
                return;
            }
        }
        let report = match &mut self.crawl.answer {
            Some(Ok(report)) => report,
            Some(Err(problem)) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("{problem}."));
                return;
            }
            None => return,
        };
        ui.add_space(8.0);
        ui.strong("Pictures with a similar face");
        ui.label(format!(
            "{} matches · {} pages looked at · {} couldn't be opened",
            report.matches.len(),
            report.visited,
            report.unopened
        ));
        ui.weak("Similarity measures how alike the faces look. Check the pictures yourself.");
        egui::ScrollArea::vertical()
            .id_salt("matches")
            .max_height(360.0)
            .auto_shrink([false, true])
            .show_rows(ui, 76., report.matches.len(), |ui, rows| {
                for found in &mut report.matches[rows] {
                    ui.horizontal(|ui| {
                        let texture = found.texture.get_or_insert_with(|| {
                            let preview = found.preview.clone();
                            ui.ctx()
                                .load_texture("found_face", preview, Default::default())
                        });
                        let image = egui::Image::new(&*texture).sense(egui::Sense::click());
                        if ui.add_sized([72., 72.], image).clicked() {
                            dialogs::show(&found.path);
                        }
                        ui.vertical(|ui| {
                            ui.strong(face_match::label(found.score).unwrap_or_default());
                            ui.hyperlink_to(&found.page.title, &found.page.page_url);
                            ui.weak(&found.page.domain);
                        });
                    });
                }
            });
    }

    fn show_saved(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        ui.strong("Or pick a picture saved by Vidocq");
        let ready = !self.busy();
        let saved = self.saved.get_or_insert_with(|| {
            media::root().map_or_else(Vec::new, |root| reverse_image::saved(&root))
        });
        if saved.is_empty() {
            ui.weak("There are none yet. Save pictures in the results saves some.");
            return;
        }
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
    fn a_face_brings_tabs_and_a_look_through_the_pages() {
        let ctx = egui::Context::default();
        let sighting = Sighting {
            title: "Fixture page".into(),
            page_url: "https://example.org/page".into(),
            domain: "example.org".into(),
            thumbnail: None,
        };
        let mut page = ReverseImagePage {
            saved: Some(Vec::new()),
            ..ReverseImagePage::default()
        };
        page.face.answer = Some(Ok(FaceRun {
            source: [0.; 512],
            sightings: Ok(vec![sighting]),
        }));
        let mut drawn = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| page.show(ui));
            });
            drawn = format!("{:?}", output.shapes);
        }
        for text in ["Full picture", "Face", "Look for this face on 1 page"] {
            assert!(drawn.contains(text), "{text}");
        }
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
