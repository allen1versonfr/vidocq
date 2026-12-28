//! The "VSCO" page: looks at one VSCO profile and saves its public photos.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use eframe::egui;
use rusqlite::Connection;
use serde_json::{Value, json};
use vidocq_core::{SearchRequest, normalize_username};

use super::{
    Engine, SearchOutput, history,
    investigation::{self, Outcome},
    leads::Trust,
    people, picture,
    results::{self, SavedPhotos, Saving},
    sites::{self, Site},
    variants,
};

const NAME: &str = "VSCO";

fn site() -> &'static Site {
    sites::find(NAME).expect("VSCO is in the site list")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// The username in what was typed: a name, or a link to a profile.
fn read_name(input: &str) -> Result<String, String> {
    let input = input.trim();
    let link = input
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");
    let name = match link.strip_prefix("vsco.co/") {
        Some(rest) => rest.split(['/', '?', '#']).next().unwrap_or_default(),
        None if input.contains('/') => {
            return Err(
                "That is not a link to a VSCO profile. Type just the username, or paste a link \
                 that starts with vsco.co/"
                    .into(),
            );
        }
        None => input,
    };
    let name = normalize_username(name);
    if name.is_empty() {
        Err("Type a VSCO username first.".into())
    } else if name.contains(char::is_whitespace) {
        Err("Usernames have no spaces. Type one username.".into())
    } else if !site().valid(name) {
        Err("That doesn't look like a VSCO username. Check the spelling.".into())
    } else {
        Ok(name.to_owned())
    }
}

/// A look at a profile that is under way. Dropping it closes the window.
struct Running {
    result: mpsc::Receiver<Result<Outcome, String>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What VSCO said about one name.
struct Answer {
    username: String,
    row: Option<Value>,
    checks: Vec<Value>,
    picture: Option<egui::TextureHandle>,
    /// The search in History.
    saved: Option<i64>,
}

impl Answer {
    /// One line in plain words, and whether trying again could help.
    fn describe(&self) -> (String, bool) {
        let name = &self.username;
        if self.row.is_some() {
            return (format!("Found: {name} is on VSCO."), false);
        }
        let Some(check) = self.checks.first() else {
            return ("VSCO gave no answer.".into(), true);
        };
        if check["outcome"] == "not_found" {
            return (format!("Nobody on VSCO is called {name}."), false);
        }
        let reason = match text(check, "window_problem") {
            "" => investigation::describe(check),
            problem => problem,
        };
        (
            format!("Vidocq couldn't tell if {name} is on VSCO. {reason}."),
            investigation::retryable(check),
        )
    }
}

#[derive(Default)]
pub struct VscoPage {
    input: String,
    problem: String,
    running: Option<Running>,
    username: String,
    answer: Option<Answer>,
    saving: Option<Saving>,
    /// How saving photos ended.
    saved: String,
    missed: Option<SavedPhotos>,
}

impl VscoPage {
    pub fn busy(&self) -> bool {
        self.running.is_some() || self.saving.is_some()
    }

    fn look_up(&mut self, ctx: &egui::Context, username: String, timeout_seconds: u32) {
        let job = investigation::Job {
            engine: Engine::Native,
            request: SearchRequest {
                usernames: vec![username.clone()],
                platforms: vec![NAME.into()],
                timeout_seconds,
            },
            variants: variants::Mode::Off,
            calibration: None,
            linked_from: None,
            window: true,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, result) = mpsc::channel();
        let (stop, repaint) = (Arc::clone(&cancel), ctx.clone());
        thread::spawn(move || {
            let _ = sender.send(investigation::run(&[job], &stop, false, &|_| {}));
            repaint.request_repaint();
        });
        self.answer = None;
        self.saved.clear();
        self.username = username;
        self.running = Some(Running { result, cancel });
    }

    /// Runs on every frame, so the answer is also saved while another page is open.
    pub fn poll(&mut self, ctx: &egui::Context, database: Option<&Connection>) {
        let Some(running) = &self.running else {
            return;
        };
        let result = match running.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("The check stopped unexpectedly.".into()),
        };
        self.running = None;
        match result {
            Ok(outcome) => self.finish(ctx, database, outcome.output),
            Err(problem) => self.problem = problem,
        }
    }

    fn finish(
        &mut self,
        ctx: &egui::Context,
        database: Option<&Connection>,
        mut output: SearchOutput,
    ) {
        let mut saved = None;
        if let Some(database) = database {
            let kept = history::store_proofs(database, &mut output.rows).and_then(|()| {
                history::save(
                    database,
                    &self.username,
                    &json!(output.rows).to_string(),
                    &json!(output.checks).to_string(),
                )
                .map_err(|error| error.to_string())
            });
            match kept {
                Ok(id) => saved = Some(id),
                Err(error) => {
                    self.problem = format!("This could not be saved in History. {error}");
                }
            }
        }
        let row = output.rows.into_iter().next();
        let picture = row
            .as_ref()
            .and_then(|row| picture::pixels(text(&row["profile"]["picture"], "small")))
            .map(|(size, pixels)| {
                let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
                ctx.load_texture("vsco_profile", image, Default::default())
            });
        self.answer = Some(Answer {
            username: self.username.clone(),
            row,
            checks: output.checks,
            picture,
            saved,
        });
    }

    /// Forgets what is on screen, for example after history was replaced.
    pub fn detach(&mut self) {
        self.running = None;
        self.answer = None;
    }

    /// Returns a saved search the user wants to open.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        timeout_seconds: u32,
        status: &mut String,
    ) -> Option<i64> {
        let mut open = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("Look at a VSCO profile");
                ui.label("Type a VSCO username, or paste a link to the profile.");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("For example: alex-smith")
                        .font(egui::TextStyle::Heading)
                        .desired_width(360.0),
                );
                let enter =
                    field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let ready = !self.busy();
                let (mut look, mut save) = (enter && ready, false);
                ui.horizontal(|ui| {
                    let button = |label: &str| {
                        egui::Button::new(egui::RichText::new(label).size(17.0))
                            .min_size(egui::vec2(150.0, 36.0))
                    };
                    look |= ui.add_enabled(ready, button("Look it up")).clicked();
                    save = ui.add_enabled(ready, button("Save all photos")).clicked();
                });
                if look || save {
                    self.problem.clear();
                    match read_name(&self.input) {
                        Ok(name) if look => self.look_up(ui.ctx(), name, timeout_seconds),
                        Ok(name) => self.save_photos(ui.ctx(), &name),
                        Err(problem) => self.problem = problem,
                    }
                }
                if !self.problem.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.problem);
                }
                self.show_progress(ui);
                if self.answer.is_some() {
                    self.show_answer(ui, database, timeout_seconds, status, &mut open);
                }
                ui.add_space(12.0);
                ui.label("\"Look it up\" checks if the profile exists and shows its name, text and picture.");
                ui.label("\"Save all photos\" asks for a folder and saves every photo that everyone can see. If some are missed, they are listed here. Do it again later to get only the new ones.");
                ui.label("Both open a browser window. If VSCO asks whether you are a person, wait a few seconds: a second, normal window opens. Answer the question there, and close that window when the question is gone. Vidocq then goes on by itself.");
                ui.weak("Private photos, videos and journals are not saved. The photos belong to the person who made them, so ask before you share them.");
            });
        open
    }

    fn save_photos(&mut self, ctx: &egui::Context, username: &str) {
        if let Some(saving) = Saving::start(ctx, site(), username) {
            self.saved.clear();
            self.saving = Some(saving);
        }
    }

    fn show_progress(&mut self, ui: &mut egui::Ui) {
        if !self.saved.is_empty() {
            ui.strong(&self.saved);
        }
        results::show_saving(ui, &mut self.saving, &mut self.missed, &mut self.saved);
        if self.running.is_none() {
            return;
        }
        let mut stop = false;
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(format!(
                "Looking at {} in a browser window. Leave the window open: it closes by itself.",
                self.username
            ));
            stop = ui.small_button("Stop").clicked();
        });
        if stop {
            self.running = None;
            self.problem = "You stopped it.".into();
        }
    }

    fn show_answer(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        timeout_seconds: u32,
        status: &mut String,
        open: &mut Option<i64>,
    ) {
        let ready = !self.busy();
        let Some(answer) = &self.answer else {
            return;
        };
        let (line, again) = answer.describe();
        let (mut retry, mut save) = (false, false);
        ui.separator();
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            let Some(row) = &answer.row else {
                ui.strong(line);
                if again {
                    retry = ui
                        .add_enabled(ready, egui::Button::new("Try again"))
                        .clicked();
                }
                return;
            };
            ui.colored_label(super::good_color(ui), egui::RichText::new(line).strong());
            ui.horizontal_top(|ui| {
                if let Some(picture) = &answer.picture {
                    ui.image((picture.id(), egui::vec2(72.0, 72.0)));
                }
                ui.vertical(|ui| {
                    results::show_details(ui, &row["profile"]["details"], Trust::Found);
                });
            });
            ui.horizontal_wrapped(|ui| {
                let url = text(&row["profile"], "url");
                ui.hyperlink_to("Open page", url);
                if ui.button("Copy link").clicked() {
                    ui.ctx().copy_text(url.to_owned());
                }
                let button = egui::Button::new("Save all photos");
                save = ui.add_enabled(ready, button).clicked();
                if let Some(database) = database
                    && let Some(member) = people::Member::from_row(row, &answer.checks)
                    && let Some(message) = people::menu(ui, database, &member, &answer.username)
                {
                    *status = message;
                }
            });
            ui.weak(
                "This shows that an account with that name exists. It does not prove who owns it.",
            );
        });
        if let Some(id) = answer.saved.filter(|_| answer.row.is_some())
            && ui
                .link("Open it in Results, to write notes or save proof")
                .clicked()
        {
            *open = Some(id);
        }
        let username = answer.username.clone();
        if retry {
            self.problem.clear();
            self.look_up(ui.ctx(), username, timeout_seconds);
        } else if save {
            self.save_photos(ui.ctx(), &username);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_or_a_profile_link_is_understood() {
        for typed in [
            "fixture-name",
            " @fixture-name ",
            "vsco.co/fixture-name",
            "https://vsco.co/fixture-name/gallery",
            "https://www.vsco.co/fixture-name?share=1",
        ] {
            assert_eq!(read_name(typed).unwrap(), "fixture-name", "{typed}");
        }
        for typed in [
            "",
            "two names",
            "https://example.org/fixture-name",
            "https://vsco.co/",
            "na:me",
        ] {
            assert!(read_name(typed).is_err(), "{typed}");
        }
        assert!(site().photos.is_some());
    }

    #[test]
    fn the_answer_is_told_in_plain_words() {
        let answer = |row: Option<Value>, check: Value| {
            Answer {
                username: "fixture".into(),
                row,
                checks: vec![check],
                picture: None,
                saved: None,
            }
            .describe()
        };
        assert_eq!(
            answer(Some(json!({})), json!({"outcome":"match"})).0,
            "Found: fixture is on VSCO."
        );
        assert_eq!(
            answer(None, json!({"outcome":"not_found"})),
            ("Nobody on VSCO is called fixture.".into(), false)
        );
        let failed = json!({"outcome":"window_failed","window_problem":"The fixture broke"});
        assert_eq!(
            answer(None, failed),
            (
                "Vidocq couldn't tell if fixture is on VSCO. The fixture broke.".into(),
                true
            )
        );
    }

    #[test]
    fn an_answer_is_saved_in_history() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let mut page = VscoPage {
            username: "fixture".into(),
            ..VscoPage::default()
        };
        let output = SearchOutput {
            rows: Vec::new(),
            unavailable: 0,
            unfinished: 0,
            timed_out: false,
            checks: vec![json!({"platform":NAME,"username":"fixture","outcome":"not_found"})],
        };
        page.finish(&egui::Context::default(), Some(&database), output);
        let id = page.answer.unwrap().saved.unwrap();
        let record = history::get(&database, id).unwrap().unwrap();
        assert_eq!(record.usernames, "fixture");
        assert!(record.checks.contains("not_found"));
    }
}
