//! The "Twitch clips" page: lists the clips of a channel and saves their thumbnails.

use std::sync::mpsc;

use eframe::egui;
use reqwest::Url;
use vidocq_core::normalize_username;

use super::{
    clips::{self, Listing, Run, Step, Summary},
    media, sites,
};

/// The channel name in what was typed: a link, or just the name.
fn read(input: &str) -> Result<String, String> {
    let input = input.trim();
    let name = if input.contains('/') {
        let link = match input.split_once("://") {
            Some(_) => input.to_owned(),
            None => format!("https://{input}"),
        };
        let account = Url::parse(&link)
            .ok()
            .and_then(|url| sites::recognize(&url))
            .filter(|(site, _)| clips::has_clips(&site.name));
        account
            .ok_or("That is not a link to a Twitch channel. Type just the name, or paste the link to the channel.")?
            .1
    } else {
        normalize_username(input).to_owned()
    };
    if name.is_empty() {
        return Err("Type a channel name first.".into());
    }
    let listed = sites::find("Twitch").expect("Twitch is in the site list");
    if !listed.valid(&name) {
        return Err("That doesn't look like a channel name on Twitch. Check the spelling.".into());
    }
    Ok(name.to_lowercase())
}

/// Puts commas in a number: "4,754,869".
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Clips can have an empty title.
fn title(title: &str) -> &str {
    if title.is_empty() { "No title" } else { title }
}

#[derive(Default)]
pub struct ClipsPage {
    input: String,
    run: Option<Run>,
    /// The channel of the last run.
    login: String,
    /// How far it is.
    line: String,
    problem: String,
    listing: Option<Listing>,
    summary: Option<Summary>,
}

impl ClipsPage {
    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    /// Fills in a channel from another page. Nothing starts by itself.
    pub fn open(&mut self, username: String) {
        if !self.busy() {
            self.input = username;
            self.problem.clear();
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        let login = match read(&self.input) {
            Ok(login) => login,
            Err(problem) => {
                self.problem = problem;
                return;
            }
        };
        let Some(root) = media::root() else {
            self.problem = "Vidocq has no folder on this computer to work in.".into();
            return;
        };
        self.listing = None;
        self.summary = None;
        self.line = "Asking Twitch for the clips…".into();
        self.login.clone_from(&login);
        let repaint = ctx.clone();
        self.run = Some(clips::start(login, root, move || {
            repaint.request_repaint();
        }));
    }

    /// Takes in what the run has told since the last time, also while another page is open.
    pub fn poll(&mut self) {
        while let Some(run) = &self.run {
            let result = match run.steps.try_recv() {
                Ok(Step::Listed(listing)) => {
                    self.listing = Some(listing);
                    continue;
                }
                Ok(Step::Saved(count, all)) => {
                    self.line = format!("Saving {count}/{all} thumbnails…");
                    continue;
                }
                Ok(Step::Done(result)) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("Something went wrong".into()),
            };
            self.run = None;
            match result {
                Ok(summary) => self.summary = Some(summary),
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
        ui.heading("Twitch clips");
        ui.label("Type the name of the channel.");
        let ready = !self.busy();
        let field = ui.add_enabled(
            ready,
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("Channel name, or a link to the channel")
                .font(egui::TextStyle::Heading)
                .desired_width(420.0),
        );
        let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if ready {
            let button = egui::Button::new(egui::RichText::new("Get clips").size(17.0))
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
        self.show_summary(ui);
        self.show_clips(ui);
        ui.add_space(8.0);
        ui.weak(format!(
            "The name is sent to Twitch. No login is needed. Vidocq gets the {} most watched clips at most, and Twitch may stop after the first 100. Vidocq keeps their thumbnails and details only on this computer. The videos are not saved. Anybody can make a clip of a channel, so the titles are often not by its owner.",
            clips::MOST
        ));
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
            self.problem = "Stopped. Thumbnails that were already saved are kept.".into();
        }
    }

    fn show_summary(&self, ui: &mut egui::Ui) {
        let Some(summary) = &self.summary else {
            return;
        };
        ui.add_space(8.0);
        ui.strong(summary.describe());
        ui.weak(format!("Folder: {}", summary.folder.display()));
        if summary.missed.is_empty() {
            return;
        }
        ui.colored_label(super::caution_color(ui), "These thumbnails are missing:");
        egui::ScrollArea::vertical()
            .id_salt("missed_thumbnails")
            .max_height(160.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for missed in &summary.missed {
                    ui.horizontal_wrapped(|ui| {
                        ui.hyperlink_to(title(&missed.title), &missed.link);
                        ui.weak(&missed.why);
                    });
                }
            });
    }

    fn show_clips(&self, ui: &mut egui::Ui) {
        let Some(listing) = &self.listing else {
            return;
        };
        ui.add_space(8.0);
        ui.weak(format!("@{}. Clips: {}", self.login, listing.clips.len()));
        if listing.more {
            ui.colored_label(
                super::caution_color(ui),
                "The channel has more clips than Twitch listed here. These are the most watched ones.",
            );
        }
        ui.group(|ui| {
            egui::ScrollArea::both()
                .id_salt("clips_list")
                .max_height(360.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new("clips")
                        .striped(true)
                        .num_columns(4)
                        .show(ui, |ui| {
                            for heading in ["Date", "Length", "Views", "Title"] {
                                ui.strong(heading);
                            }
                            ui.end_row();
                            for clip in &listing.clips {
                                ui.label(clip.day());
                                ui.label(clip.length());
                                ui.label(grouped(clip.views));
                                ui.hyperlink_to(title(&clip.title), &clip.url);
                                ui.end_row();
                            }
                        });
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_links_are_read() {
        for input in [
            "Fixture_1",
            " @fixture_1 ",
            "https://www.twitch.tv/fixture_1",
            "twitch.tv/Fixture_1/",
        ] {
            assert_eq!(read(input).unwrap(), "fixture_1", "{input}");
        }
        for input in [
            "",
            "@",
            "two words",
            "dot.ted",
            "https://www.instagram.com/fixture/",
            "https://clips.twitch.tv/Fixture",
        ] {
            assert!(read(input).is_err(), "{input}");
        }
    }

    #[test]
    fn views_are_easy_to_read() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(4_754_869), "4,754,869");
    }

    #[test]
    fn a_channel_from_another_page_is_filled_in_but_not_started() {
        let mut page = ClipsPage {
            problem: "old".into(),
            ..ClipsPage::default()
        };
        page.open("fixture".into());
        assert_eq!((page.input.as_str(), page.busy()), ("fixture", false));
        assert!(page.problem.is_empty());
    }
}
