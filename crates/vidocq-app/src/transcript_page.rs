//! The "Transcript search" page: lists the moments in a video where some words are said.

use std::sync::mpsc;

use eframe::egui;
use reqwest::Url;

use super::{
    transcript::{self, Match, Run},
    video_frame, video_frame_page,
};

/// What was asked, so that the answer still fits when the fields are changed.
struct Asked {
    url: Url,
    words: String,
}

fn headline(count: usize, words: &str) -> String {
    match count {
        0 => "The words were not found in the transcript.".into(),
        1 => format!("Found 1 mention of {words}."),
        _ => format!("Found {count} mentions of {words}."),
    }
}

/// The match as it is listed, such as `0:48:40 — "…"`.
fn label(found: &Match) -> String {
    let time = video_frame::time_text(found.seconds as f64);
    format!("{time} — \"{}\"", found.text)
}

#[derive(Default)]
pub struct TranscriptPage {
    link: String,
    /// None until the user types here. Until then it follows the search box.
    words: Option<String>,
    language: String,
    run: Option<(Asked, Run)>,
    problem: String,
    found: Option<(Asked, Vec<Match>)>,
}

impl TranscriptPage {
    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    fn start(&mut self, ctx: &egui::Context, words: &str) {
        let repaint = ctx.clone();
        let started = video_frame_page::read(&self.link).and_then(|url| {
            let language = transcript::language(&self.language)?;
            let run = transcript::start(url.clone(), words, language, move || {
                repaint.request_repaint();
            })?;
            let words = words.trim().to_owned();
            Ok((Asked { url, words }, run))
        });
        match started {
            Ok(run) => {
                self.problem.clear();
                self.run = Some(run);
            }
            Err(problem) => self.problem = format!("{problem}."),
        }
    }

    /// Takes in the answer, also while another page is open.
    pub fn poll(&mut self) {
        let Some((_, run)) = &self.run else {
            return;
        };
        let result = match run.answer.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Something went wrong".into()),
        };
        let asked = self.run.take().map(|(asked, _)| asked);
        self.found = None;
        match result {
            Ok(matches) => self.found = asked.map(|asked| (asked, matches)),
            Err(problem) => self.problem = format!("{problem}."),
        }
    }

    /// `searched` is what the search box of the app holds.
    pub fn show(&mut self, ui: &mut egui::Ui, searched: &str) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui, searched));
    }

    fn contents(&mut self, ui: &mut egui::Ui, searched: &str) {
        ui.heading("Transcript search");
        ui.label("Paste the link to the video and type the name or words you want to find in it.");
        let ready = !self.busy();
        let first = searched.lines().find(|line| !line.trim().is_empty());
        let mut words = match &self.words {
            Some(words) => words.clone(),
            None => first.unwrap_or_default().trim().to_owned(),
        };
        let mut enter = false;
        let mut field = |text: &mut String, hint: &str, width: f32| {
            let field = ui.add_enabled(
                ready,
                egui::TextEdit::singleline(text)
                    .hint_text(hint)
                    .font(egui::TextStyle::Heading)
                    .desired_width(width),
            );
            enter |= field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            field.changed()
        };
        field(&mut self.link, "Link to the video", 420.0);
        if field(&mut words, "Words to look for, such as a name", 420.0) {
            self.words = Some(words.clone());
        }
        field(&mut self.language, "Language: en", 200.0);
        if ready {
            let button = egui::Button::new(egui::RichText::new("Find in transcript").size(17.0))
                .min_size(egui::vec2(150.0, 36.0));
            if ui.add(button).clicked() || enter {
                self.start(ui.ctx(), &words);
            }
        } else {
            self.show_progress(ui);
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        self.show_found(ui);
        ui.add_space(8.0);
        ui.weak("The link is opened by yt-dlp, which must be on this computer. Only the subtitles are downloaded, and they are deleted again. Automatic subtitles often spell names wrong, so try other spellings too. The language is a short code, such as en, es or de.");
    }

    fn show_progress(&mut self, ui: &mut egui::Ui) {
        let mut stop = false;
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label("Getting the subtitles…");
            stop = ui.button("Stop").clicked();
        });
        if stop {
            self.stop();
        }
    }

    fn stop(&mut self) {
        self.run = None;
        self.problem = match self.found {
            Some(_) => "Stopped. The list below is from the search before.".into(),
            None => "Stopped.".into(),
        };
    }

    fn show_found(&self, ui: &mut egui::Ui) {
        let Some((asked, matches)) = &self.found else {
            return;
        };
        ui.add_space(8.0);
        ui.strong(headline(matches.len(), &asked.words));
        if matches.is_empty() {
            return;
        }
        ui.weak("Click a line to open the video at that moment. Links that are not from YouTube open at the start.");
        for found in matches {
            ui.hyperlink_to(label(found), transcript::link_at(&asked.url, found.seconds));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    #[test]
    fn answers_are_said_plainly() {
        assert_eq!(
            headline(0, "Anna"),
            "The words were not found in the transcript."
        );
        assert_eq!(headline(1, "Anna"), "Found 1 mention of Anna.");
        assert_eq!(headline(3, "Anna"), "Found 3 mentions of Anna.");
        for (seconds, expected) in [
            (2920, "0:48:40 — \"it was Anna\""),
            (3723, "1:02:03 — \"it was Anna\""),
        ] {
            let text = "it was Anna".into();
            assert_eq!(label(&Match { seconds, text }), expected);
        }
    }

    #[test]
    fn stopping_ends_the_run_and_keeps_the_list() {
        let asked = || Asked {
            url: Url::parse("https://youtu.be/jNQXAC9IVRw").unwrap(),
            words: "Anna".into(),
        };
        let (_sender, answer) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let run = Run {
            answer,
            cancel: Arc::clone(&cancel),
        };
        let mut page = TranscriptPage {
            run: Some((asked(), run)),
            found: Some((asked(), Vec::new())),
            ..Default::default()
        };
        page.poll();
        assert!(page.busy());
        page.stop();
        assert!(!page.busy() && page.found.is_some());
        assert!(cancel.load(Ordering::Relaxed));
    }
}
