//! The "Following & followers" page: saves whom a profile follows and who follows it.

use std::{path::PathBuf, sync::mpsc};

use eframe::egui;

use super::{
    follow_history,
    follows::{self, List, Report, Run, Step},
    posts::Site,
    posts_page,
};

pub struct FollowsPage {
    input: String,
    site: Site,
    run: Option<Run>,
    /// How far it is.
    line: String,
    problem: String,
    report: Option<(Site, Report)>,
    /// Which of the lists is on screen.
    shown: usize,
    filter: String,
    /// Where the browser remembers that the user is signed in.
    logins: Option<PathBuf>,
}

/// The lists to choose from, with their names and whose dates go with them.
fn lists(report: &Report) -> Vec<(&'static str, List, &[String])> {
    let mut lists: Vec<(_, _, &[String])> = vec![
        ("Following", List::Following, &report.follows.following),
        ("Followers", List::Followers, &report.follows.followers),
    ];
    if let Some((_, changes)) = &report.since {
        lists.extend([
            (
                "Newly followed",
                List::Following,
                changes.followed.as_slice(),
            ),
            ("Unfollowed", List::Following, &changes.unfollowed),
            ("New followers", List::Followers, &changes.new_followers),
            ("Lost followers", List::Followers, &changes.lost_followers),
        ]);
    }
    lists
}

fn matching<'a>(names: &'a [String], filter: &str) -> Vec<&'a String> {
    let filter = filter.trim().trim_start_matches('@').to_lowercase();
    names.iter().filter(|name| name.contains(&filter)).collect()
}

impl FollowsPage {
    pub fn new(logins: Option<PathBuf>) -> Self {
        Self {
            input: String::new(),
            site: Site::Instagram,
            run: None,
            line: String::new(),
            problem: String::new(),
            report: None,
            shown: 0,
            filter: String::new(),
            logins,
        }
    }

    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    /// Fills in a profile from another page. Nothing starts by itself.
    pub fn open(&mut self, site: Site, username: String) {
        if !self.busy() {
            self.site = site;
            self.input = username;
            self.problem.clear();
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        let (site, name) = match posts_page::read(&self.input, self.site) {
            Ok(found) => found,
            Err(problem) => {
                self.problem = problem;
                return;
            }
        };
        self.site = site;
        let (Some(logins), Some(root)) = (self.logins.clone(), follows::root()) else {
            self.problem = "Vidocq has no folder on this computer to work in.".into();
            return;
        };
        self.report = None;
        self.line = "Opening the profile in a browser window…".into();
        let repaint = ctx.clone();
        self.run = Some(follows::start(site, name, logins, root, move || {
            repaint.request_repaint();
        }));
    }

    /// Takes in what the run has told since the last time, also while another page is open.
    pub fn poll(&mut self) {
        while let Some(run) = &self.run {
            let result = match run.steps.try_recv() {
                Ok(Step::NeedsPerson) => {
                    self.line = "Look at the browser window that opened. The site wants to know that you are a person. If a second, normal window opens, answer there and close it. Vidocq then goes on by itself.".into();
                    continue;
                }
                Ok(Step::NeedsLogin) => {
                    self.line = "Log in in the browser window that opened. Vidocq waits for you and goes on by itself.".into();
                    continue;
                }
                Ok(Step::Found(list, count)) => {
                    self.line = format!("Reading {}. {count} names so far…", list.name());
                    continue;
                }
                Ok(Step::Done(result)) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("Something went wrong".into()),
            };
            self.run = None;
            match result {
                Ok(report) => {
                    self.report = Some((self.site, *report));
                    self.shown = 0;
                    self.filter.clear();
                }
                Err(problem) => {
                    self.problem = format!("The lists could not be saved. {problem}.");
                }
            }
        }
    }

    /// `taken` says that saving posts uses the browser right now. Both share its login, and
    /// it can't be open twice.
    pub fn show(&mut self, ui: &mut egui::Ui, taken: bool) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui, taken));
    }

    fn contents(&mut self, ui: &mut egui::Ui, taken: bool) {
        ui.heading("Following & followers");
        ui.label("Pick the website and type the username.");
        let ready = !self.busy() && !taken;
        let mut enter = false;
        ui.add_enabled_ui(!self.busy(), |ui| {
            ui.horizontal(|ui| {
                for site in [Site::Instagram, Site::TikTok] {
                    let name = egui::RichText::new(site.name()).size(17.0);
                    ui.selectable_value(&mut self.site, site, name);
                }
            });
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Username, or a link to the profile")
                    .font(egui::TextStyle::Heading)
                    .desired_width(420.0),
            );
            enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        });
        if self.busy() {
            self.show_progress(ui);
        } else {
            let button = egui::Button::new(egui::RichText::new("Get follows").size(17.0))
                .min_size(egui::vec2(150.0, 36.0));
            if ui.add_enabled(ready, button).clicked() || ready && enter {
                self.start(ui.ctx());
            }
            if taken {
                ui.label("Vidocq is still busy with posts. Open the \"Instagram, TikTok\" page to see how far it is.");
            }
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        self.show_report(ui);
        ui.add_space(8.0);
        ui.colored_label(
            super::caution_color(ui),
            "Instagram and TikTok don't like this. They can lock or ban the account you log in with.",
        );
        ui.add_space(8.0);
        ui.label("1. A browser window opens. The first time, log in there with your own account. Vidocq never reads your password.");
        ui.label(
            "2. Leave the window open. It opens both lists and scrolls through them by itself.",
        );
        ui.label("3. Do it again later to see who is new and who is gone.");
        ui.weak(format!(
            "Lists of a private account are only saved when the site shows them to the account you log in with. Vidocq reads at most {} names of each list and keeps them only on this computer. Following somebody does not prove that two people know each other.",
            follows::MOST
        ));
    }

    fn show_progress(&self, ui: &mut egui::Ui) {
        let Some(run) = &self.run else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            if run.stopping() {
                ui.label("Stopping. The names found so far are kept…");
                return;
            }
            ui.label(&self.line);
            if ui.button("Stop").clicked() {
                run.stop();
            }
        });
    }

    fn show_report(&mut self, ui: &mut egui::Ui) {
        let Some((site, report)) = &self.report else {
            return;
        };
        ui.add_space(8.0);
        ui.strong(report.describe());
        ui.weak(match &report.since {
            Some((before, _)) => format!("@{}. Last time: {before}", report.follows.username),
            None => format!("@{}", report.follows.username),
        });
        for note in &report.notes {
            ui.colored_label(super::caution_color(ui), note);
        }
        let lists = lists(report);
        ui.horizontal_wrapped(|ui| {
            for (index, (label, _, names)) in lists.iter().enumerate() {
                let label = format!("{label} ({})", names.len());
                ui.selectable_value(&mut self.shown, index, label);
            }
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Search these names")
                .desired_width(260.0),
        );
        let Some(&(_, list, names)) = lists.get(self.shown) else {
            return;
        };
        let first_seen = &report.first_seen[usize::from(list == List::Followers)];
        let names = matching(names, &self.filter);
        if names.is_empty() {
            ui.label("No names here.");
            return;
        }
        let listed = super::sites::find(site.name()).expect("both sites are in the site list");
        let height = ui.text_style_height(&egui::TextStyle::Body);
        ui.group(|ui| {
            egui::ScrollArea::vertical()
                .id_salt(("follows_list", self.shown))
                .max_height(320.0)
                .auto_shrink([false, true])
                .show_rows(ui, height, names.len(), |ui, rows| {
                    for name in &names[rows] {
                        let label = follow_history::label(name, first_seen);
                        ui.hyperlink_to(label, listed.profile(name));
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follows::{Changes, Follows};

    #[test]
    fn changes_are_only_listed_after_an_earlier_run() {
        let mut report = Report {
            follows: Follows {
                following: vec!["fixture".into()],
                ..Follows::default()
            },
            since: None,
            first_seen: Default::default(),
            notes: Vec::new(),
            stopped: false,
        };
        assert_eq!(lists(&report).len(), 2);
        report.since = Some((String::new(), Changes::default()));
        assert_eq!(lists(&report).len(), 6);
    }

    #[test]
    fn names_are_searched_without_case_or_at_sign() {
        let names = ["first".to_owned(), "second".to_owned()];
        assert_eq!(matching(&names, " @FIR "), ["first"]);
        assert_eq!(matching(&names, "").len(), 2);
    }
}
