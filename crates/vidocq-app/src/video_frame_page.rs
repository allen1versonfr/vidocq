//! The "Frame from a video" page: saves the picture at one moment of a video.

use std::sync::mpsc;

use eframe::egui;
use reqwest::Url;

use super::{
    dialogs, media,
    video_frame::{self, Run, Saved, Step},
};

/// The link to the video. It can be pasted without "https://".
pub(crate) fn read(input: &str) -> Result<Url, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Paste the link to the video first".into());
    }
    let link = match input.split_once("://") {
        Some(_) => input.to_owned(),
        None => format!("https://{input}"),
    };
    Url::parse(&link)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .filter(|url| url.host_str().is_some_and(|host| host.contains('.')))
        .filter(|_| !input.contains(char::is_whitespace))
        .ok_or_else(|| "That is not a link to a video. Copy it from the browser".into())
}

#[derive(Default)]
pub struct VideoFramePage {
    link: String,
    time: String,
    run: Option<Run>,
    /// What it is doing now.
    line: String,
    problem: String,
    saved: Option<Saved>,
    picture: Option<egui::TextureHandle>,
}

impl VideoFramePage {
    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        let wanted = read(&self.link)
            .and_then(|url| video_frame::parse_time(&self.time).map(|seconds| (url, seconds)));
        let (url, seconds) = match wanted {
            Ok(wanted) => wanted,
            Err(problem) => {
                self.problem = format!("{problem}.");
                return;
            }
        };
        let Some(root) = media::root() else {
            self.problem = "Vidocq has no folder on this computer to work in.".into();
            return;
        };
        self.saved = None;
        self.picture = None;
        self.line = "Looking for the video…".into();
        let repaint = ctx.clone();
        self.run = Some(video_frame::start(url, seconds, root, move || {
            repaint.request_repaint();
        }));
    }

    /// Takes in what the run has told since the last time, also while another page is open.
    pub fn poll(&mut self) {
        while let Some(run) = &self.run {
            let result = match run.steps.try_recv() {
                Ok(Step::Line(line)) => {
                    self.line = line;
                    continue;
                }
                Ok(Step::Done(result)) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("Something went wrong".into()),
            };
            self.run = None;
            match result {
                Ok(saved) => self.saved = Some(saved),
                Err(problem) => self.problem = format!("{problem}."),
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui));
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        ui.heading("Frame from a video");
        ui.label("Paste the link to the video and type the time you want the picture from.");
        let ready = !self.busy();
        let mut enter = false;
        for (text, hint, width) in [
            (&mut self.link, "Link to the video", 420.0),
            (&mut self.time, "Time, such as 48:40", 200.0),
        ] {
            let field = ui.add_enabled(
                ready,
                egui::TextEdit::singleline(text)
                    .hint_text(hint)
                    .font(egui::TextStyle::Heading)
                    .desired_width(width),
            );
            enter |= field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        }
        if ready {
            let button = egui::Button::new(egui::RichText::new("Save frame").size(17.0))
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
        self.show_saved(ui);
        ui.add_space(8.0);
        ui.weak("The link is opened by yt-dlp, and ffmpeg takes the picture. Both must be on this computer. Only a few seconds around the time are downloaded, or the whole video if the site can't send a part and it is at most 60 minutes long. The picture is kept only on this computer, and the video is deleted again.");
    }

    fn show_progress(&mut self, ui: &mut egui::Ui) {
        let mut stop = false;
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(&self.line);
            stop = ui.button("Stop").clicked();
        });
        if stop {
            self.run = None;
            self.problem = "Stopped. Nothing was saved.".into();
        }
    }

    fn show_saved(&mut self, ui: &mut egui::Ui) {
        let Some(saved) = &mut self.saved else {
            return;
        };
        if let Some((size, pixels)) = saved.small.take() {
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
            self.picture = Some(
                ui.ctx()
                    .load_texture("video_frame", image, Default::default()),
            );
        }
        ui.add_space(8.0);
        ui.strong(format!("Saved the picture at {}.", saved.time));
        if !saved.title.is_empty() {
            ui.label(format!("Video: {}", saved.title));
        }
        ui.weak(saved.path.display().to_string());
        if ui.button("Show in folder").clicked() {
            dialogs::show_in_folder(&saved.path);
        }
        if let Some(picture) = &self.picture {
            ui.add(egui::Image::new(picture).max_width(ui.available_width().min(640.0)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_links_are_accepted() {
        for input in [
            "https://www.youtube.com/watch?v=abc",
            " youtu.be/abc ",
            "http://example.org/a.mp4",
        ] {
            assert!(read(input).is_ok(), "{input}");
        }
        for input in [
            "",
            "graduation",
            "two words.com",
            "file:///C:/a.mp4",
            "--exec=calc",
            "ytsearch://abc.d",
        ] {
            assert!(read(input).is_err(), "{input}");
        }
    }
}
