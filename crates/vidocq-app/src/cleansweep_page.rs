//! The "CleanSweep" page: finds copies of photos and videos in the subfolders of a folder,
//! and removes the ones the user doesn't want to keep.
//!
//! It has its own data and shares nothing with searches, History or cases.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use eframe::egui;
use engine::{activity, decode, scan, session::Session};
use serde_json::{Value, json};

use super::{
    app_log, cleansweep_folders::LeftAlone, cleansweep_viewer as viewer, decoders, dialogs,
};

const PREVIEW: usize = 420;
const CARD: f32 = 278.0;
/// Previews kept in memory.
const MOST_PREVIEWS: usize = 300;

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn number(value: &Value, key: &str) -> u64 {
    value[key].as_u64().unwrap_or(0)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

/// The subfolder and the name in it.
pub fn place(file: &Value) -> String {
    format!("{}\\{}", text(file, "sub"), text(file, "inner"))
}

fn size(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1024.0 {
            return match unit {
                "B" => format!("{bytes} B"),
                _ if size < 10.0 => format!("{size:.1} {unit}"),
                _ => format!("{size:.0} {unit}"),
            };
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

/// Minutes and seconds.
pub fn clock(seconds: f64) -> String {
    let all = seconds.max(0.0).round() as u64;
    let (hours, minutes, seconds) = (all / 3600, all / 60 % 60, all % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn plural(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn copies(count: u64) -> String {
    plural(count, "copy", "copies")
}

fn date(value: &Value) -> String {
    match value.as_f64() {
        Some(time) if time != 0.0 => engine::dates::when(time),
        _ => "unknown".into(),
    }
}

fn set_name(set: &Value) -> String {
    let alike = if set["kind"] == "exact" {
        "Identical"
    } else {
        "Look-alike"
    };
    let media = match text(set, "media") {
        "video" => "videos",
        "image" => "photos",
        _ => "files",
    };
    format!("{alike} {media}")
}

fn set_state(set: &Value, dry: bool) -> &'static str {
    match set["result"].as_str() {
        Some("merged") if dry => "Would merge",
        Some("merged") => "Merged",
        Some(_) => "Skipped",
        None if set["live"] != true => "Done",
        None => "",
    }
}

/// The file that keeps CleanSweep busy, once it takes a while.
fn show_file(ui: &mut egui::Ui) {
    if let Some(now) = activity::now().first()
        && now.time > Duration::from_secs(2)
    {
        ui.label(app_log::describe(now));
    }
    ui.ctx().request_repaint_after(Duration::from_millis(500));
}

fn is_open(set: &Value) -> bool {
    set["live"] == true && set["result"].is_null()
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Welcome,
    Scanning,
    Nothing,
    Sets,
    Summary,
}

/// Work that may take a while, such as moving large files.
enum Job {
    Merge,
    MergeAll,
}

struct Running {
    job: Job,
    result: mpsc::Receiver<Result<(), String>>,
    thread: thread::JoinHandle<()>,
}

enum Preview {
    Loading,
    Ready(egui::TextureHandle),
    Missing,
}

struct Previews {
    known: HashMap<String, Preview>,
    sender: mpsc::Sender<(String, Option<egui::ColorImage>)>,
    finished: mpsc::Receiver<(String, Option<egui::ColorImage>)>,
}

impl Default for Previews {
    fn default() -> Self {
        let (sender, finished) = mpsc::channel();
        Self {
            known: HashMap::new(),
            sender,
            finished,
        }
    }
}

impl Previews {
    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok((path, picture)) = self.finished.try_recv() {
            let preview = match picture {
                Some(picture) => {
                    Preview::Ready(ctx.load_texture("preview", picture, Default::default()))
                }
                None => Preview::Missing,
            };
            self.known.insert(path, preview);
        }
    }

    fn get(&mut self, ctx: &egui::Context, path: &str) -> &Preview {
        if !self.known.contains_key(path) {
            if self.known.len() >= MOST_PREVIEWS {
                self.known
                    .retain(|_, preview| matches!(preview, Preview::Loading));
            }
            let (wanted, sender, ctx) = (path.to_owned(), self.sender.clone(), ctx.clone());
            thread::spawn(move || {
                let picture = decode::thumbnail(Path::new(&wanted), PREVIEW)
                    .and_then(|bytes| image::load_from_memory(&bytes).ok())
                    .map(|picture| {
                        let picture = picture.to_rgb8();
                        let size = [picture.width() as usize, picture.height() as usize];
                        egui::ColorImage::from_rgb(size, &picture)
                    });
                let _ = sender.send((wanted, picture));
                ctx.request_repaint();
            });
            self.known.insert(path.to_owned(), Preview::Loading);
        }
        &self.known[path]
    }
}

pub struct CleanSweepPage {
    /// CleanSweep's own folder, for its choices and what it knows about files.
    data: Option<PathBuf>,
    /// Where the decoders are unpacked.
    parts: Option<PathBuf>,
    licenses: Option<PathBuf>,
    folder: String,
    left_alone: LeftAlone,
    automatic: bool,
    all_files: bool,
    similar: bool,
    dry: bool,
    session: Arc<Session>,
    view: View,
    problem: String,
    overview: Value,
    current: usize,
    group: Value,
    keep: String,
    /// All sets, for the automatic list.
    groups: Vec<Value>,
    summary: Value,
    asking: bool,
    /// The set in the list that should be scrolled to.
    reveal: bool,
    preparing: Option<mpsc::Receiver<Result<Option<PathBuf>, String>>>,
    running: Option<Running>,
    previews: Previews,
    viewer: Option<viewer::Viewer>,
}

impl Drop for CleanSweepPage {
    fn drop(&mut self) {
        // A merge is finished properly before the program ends.
        if let Some(running) = self.running.take() {
            let _ = running.thread.join();
        }
    }
}

impl CleanSweepPage {
    pub fn new(local_data: Option<PathBuf>) -> Self {
        let data = local_data.as_ref().map(|folder| folder.join("CleanSweep"));
        let settings = data.as_deref().map(read_settings).unwrap_or_default();
        Self {
            parts: local_data.map(|folder| folder.join("Vidocq").join("decoders")),
            left_alone: LeftAlone::new(data.as_deref()),
            data,
            licenses: None,
            folder: text(&settings, "folder").to_owned(),
            automatic: settings["mode"] == "auto",
            all_files: settings["all_files"] == true,
            similar: settings["similar"] != false,
            dry: true,
            // Tests of the built program keep their files out of the real Recycle Bin.
            session: Arc::new(Session::new(
                std::env::var_os("CLEANSWEEP_NO_BIN").is_none(),
            )),
            view: View::Welcome,
            problem: String::new(),
            overview: Value::Null,
            current: 0,
            group: Value::Null,
            keep: String::new(),
            groups: Vec::new(),
            summary: Value::Null,
            asking: false,
            reveal: false,
            preparing: None,
            running: None,
            previews: Previews::default(),
            viewer: None,
        }
    }

    /// Whether files are being looked at or moved.
    pub fn busy(&self) -> bool {
        self.view == View::Scanning || self.running.is_some()
    }

    fn scan(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        self.viewer = None;
        if let Err(problem) = scan::check_folder(self.folder.trim(), self.all_files) {
            self.problem = problem;
            return;
        }
        self.left_alone.look(&self.folder);
        if self.left_alone.any_lost() {
            self.problem = "Not scanned yet: a subfolder to leave alone can't be found.".into();
            return;
        }
        if let Some(data) = &self.data {
            self.save_settings(data);
        }
        self.view = View::Scanning;
        let (sender, preparing) = mpsc::channel();
        let (parts, ctx) = (self.parts.clone(), ctx.clone());
        thread::spawn(move || {
            let folder = parts.map_or(Ok(None), |parts| decoders::unpack(&parts));
            let _ = sender.send(folder);
            ctx.request_repaint();
        });
        self.preparing = Some(preparing);
    }

    fn save_settings(&self, data: &Path) {
        let mut settings = read_settings(data);
        if !settings.is_object() {
            settings = json!({});
        }
        settings["folder"] = json!(self.folder.trim());
        settings["mode"] = json!(if self.automatic { "auto" } else { "review" });
        settings["all_files"] = json!(self.all_files);
        settings["similar"] = json!(self.similar);
        // Only a convenience for next time, so a problem here is no reason to stop.
        let _ = std::fs::create_dir_all(data)
            .and_then(|()| std::fs::write(data.join("settings.json"), settings.to_string()));
    }

    /// Runs on every frame, so a scan goes on while another page is open.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.previews.receive(ctx);
        if let Some(preparing) = &self.preparing {
            match preparing.try_recv() {
                Ok(parts) => {
                    self.preparing = None;
                    self.start_session(parts);
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.preparing = None;
                    self.start_session(Err("The scan could not be prepared.".into()));
                }
            }
        }
        if self.view == View::Scanning {
            let status = self.session.status();
            match text(&status, "state") {
                "scanning" => ctx.request_repaint_after(Duration::from_millis(150)),
                "done" => self.scanned(),
                _ => {
                    self.problem = format!("The scan didn't finish. {}", text(&status, "error"));
                    self.view = View::Welcome;
                }
            }
        }
        let Some(running) = &self.running else {
            return;
        };
        let result = match running.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("It stopped unexpectedly.".into()),
        };
        if let Some(running) = self.running.take() {
            let _ = running.thread.join();
            self.refresh();
            match (running.job, result) {
                (Job::Merge, Ok(())) => self.next(),
                (Job::MergeAll, Ok(())) => self.finish(),
                (Job::Merge, Err(problem)) => {
                    self.problem = problem;
                    self.open(self.current);
                }
                (Job::MergeAll, Err(problem)) => self.problem = problem,
            }
        }
    }

    fn start_session(&mut self, parts: Result<Option<PathBuf>, String>) {
        match parts {
            Ok(Some(folder)) => {
                self.licenses = Some(folder.join(decoders::LICENSES));
                decode::set_library_folder(folder);
            }
            Ok(None) => {}
            // Everything else still works.
            Err(problem) => self.problem = problem,
        }
        let root = match scan::check_folder(self.folder.trim(), self.all_files) {
            Ok(root) => root,
            Err(problem) => {
                self.problem = problem;
                self.view = View::Welcome;
                return;
            }
        };
        self.previews.known.clear();
        self.session.set_dry_run(self.dry);
        let cache = self.data.as_ref().map(|data| data.join("cache.db"));
        self.session.start(
            root,
            self.all_files,
            self.similar,
            self.left_alone.all(),
            cache,
        );
    }

    fn scanned(&mut self) {
        self.current = 0;
        self.refresh();
        if list(&self.overview, "sets").is_empty() {
            self.view = View::Nothing;
        } else {
            self.open(0);
        }
    }

    /// Reads the sets again after something changed.
    fn refresh(&mut self) {
        match self.session.overview() {
            Ok(overview) => self.overview = overview,
            Err(problem) => self.problem = problem,
        }
        let count = list(&self.overview, "sets").len();
        self.groups = (0..count)
            .filter_map(|index| self.session.group(index).ok())
            .collect();
    }

    fn open(&mut self, index: usize) {
        self.view = View::Sets;
        self.current = index;
        self.reveal = true;
        self.viewer = None;
        self.group = self.groups.get(index).cloned().unwrap_or_default();
        self.keep = list(&self.group, "files")
            .iter()
            .find(|file| file["suggested"] == true)
            .map(|file| text(file, "path").to_owned())
            .unwrap_or_default();
    }

    /// The next set that still needs a decision, or the end.
    fn next(&mut self) {
        let sets = list(&self.overview, "sets");
        match (self.current + 1..sets.len()).find(|&index| is_open(&sets[index])) {
            Some(index) => self.open(index),
            None => self.finish(),
        }
    }

    fn finish(&mut self) {
        self.summary = self.session.summary();
        self.viewer = None;
        self.view = View::Summary;
    }

    /// Whether this set still has copies to choose from.
    fn undecided(&self) -> bool {
        list(&self.group, "files").len() >= 2
    }

    fn run(
        &mut self,
        ctx: &egui::Context,
        job: Job,
        work: impl FnOnce(&Session) -> Result<(), String> + Send + 'static,
    ) {
        self.problem.clear();
        let (sender, result) = mpsc::channel();
        let (session, ctx) = (Arc::clone(&self.session), ctx.clone());
        let thread = thread::spawn(move || {
            let _ = sender.send(work(&session));
            ctx.request_repaint();
        });
        self.running = Some(Running {
            job,
            result,
            thread,
        });
    }

    fn merge(&mut self, ctx: &egui::Context) {
        if self.undecided() && !self.keep.is_empty() && !self.busy() {
            let (index, keep) = (self.current, self.keep.clone());
            self.run(ctx, Job::Merge, move |session| {
                session.merge(index, &keep).map(drop)
            });
        }
    }

    fn skip(&mut self) {
        if self.undecided() && !self.busy() {
            self.problem.clear();
            self.session.skip(self.current);
            self.refresh();
            self.next();
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.heading("CleanSweep");
        self.show_choices(ctx, ui);
        if !self.problem.is_empty() {
            ui.colored_label(danger_color(ui), &self.problem);
        }
        if self.running.is_some() {
            show_file(ui);
        }
        let slow = list(&self.overview, "slow");
        if !slow.is_empty() && matches!(self.view, View::Nothing | View::Sets | View::Summary) {
            let names: Vec<_> = slow.iter().filter_map(Value::as_str).collect();
            ui.label(format!(
                "{} took too long to read, so Vidocq only looked for identical copies of them, not for similar ones.",
                plural(slow.len() as u64, "video", "videos")
            ))
            .on_hover_text(names.join("\n"));
        }
        ui.separator();
        match self.view {
            View::Welcome => show_welcome(ui, self.licenses.as_deref()),
            View::Scanning => self.show_scanning(ui),
            View::Nothing => {
                ui.strong("No duplicates here");
                ui.label(format!(
                    "Checked {} in {}. Every photo and video is there only once.",
                    plural(number(&self.overview, "files"), "file", "files"),
                    plural(number(&self.overview, "folders"), "subfolder", "subfolders"),
                ));
            }
            View::Sets if self.automatic => self.show_automatic(ctx, ui),
            View::Sets => self.show_review(ctx, ui),
            View::Summary => self.show_summary(ctx, ui),
        }
        if let Some(mut open) = self.viewer.take()
            && open.show(ctx, list(&self.group, "files"), &mut self.keep)
        {
            self.viewer = Some(open);
        }
    }

    fn show_choices(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let ready = !self.busy();
        let mut start = false;
        ui.add_enabled_ui(ready, |ui| {
            ui.horizontal(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.folder)
                        .hint_text("The folder that holds your subfolders")
                        .desired_width((ui.available_width() - 230.0).clamp(150.0, 560.0)),
                );
                start = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if ui.button("Choose folder…").clicked()
                    && let Some(folder) =
                        dialogs::choose_folder("Which folder holds your photos?", &self.folder)
                {
                    self.folder = folder.to_string_lossy().into_owned();
                }
                start |= ui
                    .button(egui::RichText::new("Scan").strong())
                    .clicked();
            });
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut self.automatic, false, "Review each set");
                ui.radio_value(&mut self.automatic, true, "Merge identical ones automatically");
                ui.separator();
                ui.checkbox(&mut self.similar, "Look-alikes too")
                    .on_hover_text(
                        "Also finds crops, smaller copies, rotated photos, watermarks and shortened videos. \
                         They are never removed unless you choose to. Counts from the next scan.",
                    );
                ui.checkbox(&mut self.all_files, "All kinds of files")
                    .on_hover_text("Also finds identical documents, music and so on. Counts from the next scan.");
                ui.separator();
                if ui
                    .checkbox(&mut self.dry, "Dry run")
                    .on_hover_text("Shows what would happen without touching any file.")
                    .changed()
                {
                    self.session.set_dry_run(self.dry);
                    self.asking = false;
                    if matches!(self.view, View::Sets | View::Summary) {
                        self.refresh();
                        if self.view == View::Sets {
                            self.open(self.current);
                        } else {
                            self.finish();
                        }
                    }
                }
            });
            if self.left_alone.show(ui, &self.folder) && self.view != View::Welcome {
                // The sets on screen may hold files that must be left alone now.
                self.view = View::Welcome;
                self.viewer = None;
                self.problem = "Press Scan again, now that the subfolders to leave alone have changed.".into();
            }
        });
        if !self.dry {
            ui.colored_label(
                danger_color(ui),
                "Dry run is off: merging really removes the extra copies.",
            );
        }
        if start && ready {
            self.scan(ctx);
        }
    }

    fn show_scanning(&self, ui: &mut egui::Ui) {
        let status = self.session.status();
        let (stage, done, total) = if self.preparing.is_some() {
            ("Getting ready", 0, 0)
        } else {
            (
                text(&status, "stage"),
                number(&status, "done"),
                number(&status, "total"),
            )
        };
        ui.strong(format!("{stage}…"));
        let share = if total > 0 {
            done as f32 / total as f32
        } else {
            0.0
        };
        ui.add(egui::ProgressBar::new(share).desired_width(420.0));
        if total > 0 {
            ui.label(format!("{done} of {total}"));
        }
        show_file(ui);
        ui.weak("You can use the other pages while this runs. Big files take longer.");
        ui.add_space(6.0);
        if self.preparing.is_none() && ui.button("Stop").clicked() {
            self.session.stop();
        }
        ui.add_space(6.0);
        ui.label("Stuck? Press this and paste it where you ask for help:");
        app_log::show(ui);
    }

    fn show_review(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        self.keys(ctx);
        let mut chosen = None;
        egui::SidePanel::left("cleansweep_sets")
            .resizable(false)
            .exact_width(215.0)
            .show_inside(ui, |ui| chosen = self.show_sets(ui));
        egui::TopBottomPanel::bottom("cleansweep_actions")
            .show_inside(ui, |ui| self.show_actions(ctx, ui));
        egui::CentralPanel::default().show_inside(ui, |ui| self.show_set(ctx, ui));
        if let Some(index) = chosen {
            self.problem.clear();
            self.open(index);
        }
    }

    fn show_sets(&mut self, ui: &mut egui::Ui) -> Option<usize> {
        let mut chosen = None;
        let sets = list(&self.overview, "sets");
        ui.label(format!(
            "{}, {} in identical copies",
            plural(sets.len() as u64, "set", "sets"),
            size(number(&self.overview, "exact_bytes"))
        ));
        let reveal = std::mem::take(&mut self.reveal);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (index, set) in sets.iter().enumerate() {
                    let answer = show_set_entry(ui, index, set, index == self.current, self.dry);
                    if reveal && index == self.current {
                        answer.scroll_to_me(None);
                    }
                    if answer.clicked() {
                        chosen = Some(index);
                    }
                }
            });
        chosen
    }

    fn show_actions(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let open = self.undecided() && !self.busy();
        ui.horizontal_wrapped(|ui| {
            let label = if self.dry { "Merge (dry run)" } else { "Merge" };
            let mut label = egui::RichText::new(label).strong();
            if !self.dry {
                label = label.color(danger_color(ui));
            }
            if ui.add_enabled(open, egui::Button::new(label)).clicked() {
                self.merge(ctx);
            }
            if ui.add_enabled(open, egui::Button::new("Skip")).clicked() {
                self.skip();
            }
            let back = self.current > 0 && !self.busy();
            if ui.add_enabled(back, egui::Button::new("Back")).clicked() {
                self.open(self.current - 1);
            }
            if ui
                .add_enabled(!self.busy(), egui::Button::new("Finish"))
                .clicked()
            {
                self.finish();
            }
            if self.running.is_some() {
                ui.spinner();
            }
        });
        ui.weak("Keys: 1-9 choose, Enter merge, S skip, B back, V view");
    }

    fn keys(&mut self, ctx: &egui::Context) {
        use egui::Key;
        // Keys typed into a field, or meant for a button, are not for this.
        if self.viewer.is_some() || self.busy() || ctx.memory(|memory| memory.focused().is_some()) {
            return;
        }
        let plain = ctx.input(|input| input.modifiers.is_none());
        let pressed = |key| plain && ctx.input(|input| input.key_pressed(key));
        let files = list(&self.group, "files");
        let digits = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        let chosen = digits
            .iter()
            .zip(files)
            .find(|(key, _)| pressed(**key))
            .map(|(_, file)| text(file, "path").to_owned());
        if let Some(path) = chosen {
            self.keep = path;
        }
        if pressed(Key::V) && !files.is_empty() {
            let kept = files
                .iter()
                .position(|file| text(file, "path") == self.keep);
            self.viewer = Some(viewer::Viewer::new(kept.unwrap_or(0)));
        } else if pressed(Key::Enter) {
            self.merge(ctx);
        } else if pressed(Key::S) {
            self.skip();
        } else if pressed(Key::B) && self.current > 0 {
            self.open(self.current - 1);
        }
    }

    fn show_set(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let undecided = self.undecided();
        let count = list(&self.overview, "sets").len();
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Set {} of {count}", self.current + 1));
            if self.group["kind"] == "exact" {
                ui.label("Identical");
            } else {
                ui.colored_label(super::caution_color(ui), "Look-alike: check before merging");
            }
        });
        ui.label(if undecided {
            text(&self.group, "note")
        } else {
            "Already handled: only one copy is left here."
        });
        let (mut keep, mut view) = (None, None);
        egui::ScrollArea::vertical()
            .id_salt(("cleansweep_cards", self.current))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let gap = ui.spacing().item_spacing.x;
                let across = ((ui.available_width() + gap) / (CARD + gap)).max(1.0) as usize;
                let files: Vec<_> = list(&self.group, "files").iter().enumerate().collect();
                for row in files.chunks(across) {
                    ui.horizontal_top(|ui| {
                        for &(index, file) in row {
                            let kept = text(file, "path") == self.keep;
                            let preview = self.previews.get(ctx, text(file, "path"));
                            let card = Card {
                                index,
                                file,
                                kept,
                                undecided,
                            };
                            match card.show(ui, preview) {
                                Some(Choice::Keep) => keep = Some(text(file, "path").to_owned()),
                                Some(Choice::View) => view = Some(index),
                                None => {}
                            }
                        }
                    });
                }
            });
        if let Some(path) = keep {
            self.keep = path;
        }
        if let Some(index) = view {
            self.viewer = Some(viewer::Viewer::new(index));
        }
    }

    fn show_automatic(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let sets = list(&self.overview, "sets");
        let extra = number(&self.overview, "exact_copies");
        let left = sets
            .iter()
            .any(|set| set["kind"] == "exact" && is_open(set));
        ui.strong(format!(
            "{} in {}",
            plural(extra, "identical copy", "identical copies"),
            plural(number(&self.overview, "exact_sets"), "set", "sets")
        ));
        let similar = number(&self.overview, "similar_sets");
        if similar > 0 {
            ui.label(format!(
                "{} are listed too, but never merged here. Choose \"Review each set\" for those.",
                plural(similar, "look-alike set", "look-alike sets")
            ));
        }
        ui.label("The copy in the oldest subfolder is kept.");
        let mut start = false;
        ui.horizontal(|ui| {
            let ready = left && !self.busy();
            if self.asking {
                ui.label(format!("Send {} to the Recycle Bin?", copies(extra)));
                let yes = egui::RichText::new("Yes, remove them").color(danger_color(ui));
                start = ui.add_enabled(ready, egui::Button::new(yes)).clicked();
                if ui.button("No").clicked() {
                    self.asking = false;
                }
            } else if self.dry {
                start = ui
                    .add_enabled(
                        ready,
                        egui::Button::new("Show what would be removed (dry run)"),
                    )
                    .clicked();
            } else {
                let label = egui::RichText::new(format!("Remove {}…", copies(extra)))
                    .color(danger_color(ui));
                if ui.add_enabled(ready, egui::Button::new(label)).clicked() {
                    self.asking = true;
                }
            }
            if ui
                .add_enabled(!self.busy(), egui::Button::new("Finish"))
                .clicked()
            {
                self.finish();
            }
            if self.running.is_some() {
                ui.spinner();
            }
        });
        if start {
            self.asking = false;
            self.run(ctx, Job::MergeAll, |session| {
                session.merge_all_exact().map(drop)
            });
        }
        let sets = list(&self.overview, "sets");
        // The kept copy of each set comes first.
        egui::ScrollArea::vertical()
            .id_salt("cleansweep_automatic")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (set, group) in sets.iter().zip(&self.groups) {
                    show_automatic_set(ui, set, group, self.dry);
                }
            });
    }

    fn show_summary(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let summary = &self.summary;
        let dry = summary["dry"] == true;
        let (moved, recycled) = (number(summary, "moved"), number(summary, "recycled"));
        ui.label(
            egui::RichText::new(format!(
                "{} {} ({})",
                if dry { "Would remove" } else { "Removed" },
                copies(moved),
                size(number(summary, "freed"))
            ))
            .size(18.0)
            .strong(),
        );
        for line in describe_summary(summary) {
            ui.label(line);
        }
        let (mut back, mut again) = (false, false);
        ui.horizontal_wrapped(|ui| {
            if !dry && recycled > 0 && ui.button("Open the Recycle Bin").clicked() {
                dialogs::show(Path::new("shell:RecycleBinFolder"));
            }
            if !dry && summary["trash_exists"] == true && ui.button("Open _duplicates").clicked() {
                dialogs::show(Path::new(text(summary, "trash")));
            }
            back = ui.button("Back to the sets").clicked();
            again = ui.button("Scan again").clicked();
        });
        ui.collapsing("What happened, file by file", |ui| {
            let lines = list(summary, "lines");
            if lines.is_empty() {
                ui.label("Nothing yet.");
            }
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show_rows(ui, height, lines.len(), |ui, rows| {
                    for line in &lines[rows] {
                        let line = egui::Label::new(line.as_str().unwrap_or_default());
                        ui.add(line.extend());
                    }
                });
        });
        if back {
            let sets = list(&self.overview, "sets");
            self.open(sets.iter().position(is_open).unwrap_or(0));
        }
        if again {
            self.scan(ctx);
        }
    }
}

/// Red that can be read on a button too.
pub fn danger_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(255, 145, 135)
    } else {
        egui::Color32::from_rgb(165, 20, 20)
    }
}

fn read_settings(data: &Path) -> Value {
    std::fs::read_to_string(data.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn show_welcome(ui: &mut egui::Ui, licenses: Option<&Path>) {
    ui.strong("Find the doubles in your photo folders");
    ui.label("Choose the folder that holds your subfolders, then press Scan.");
    ui.label("When a photo is in two subfolders, the older subfolder keeps it. The copy that stays gets the earliest date of all its copies.");
    ui.label("Extra copies go to the Recycle Bin, so you can get them back.");
    ui.weak("Everything happens on this computer. CleanSweep has nothing to do with your searches and cases.");
    if let Some(licenses) = licenses
        && ui.link("Licenses of the photo and video parts").clicked()
    {
        dialogs::show(licenses);
    }
}

fn describe_summary(summary: &Value) -> Vec<String> {
    let moved = number(summary, "moved");
    let aside = moved - number(summary, "recycled").min(moved);
    let mut lines = Vec::new();
    if summary["dry"] == true {
        lines.push(format!(
            "This was a dry run, so nothing was removed. {} would be merged.",
            plural(number(summary, "merged"), "set", "sets")
        ));
        lines.push("Switch off Dry run to do it for real.".into());
    } else if moved == 0 {
        lines.push("Nothing has been merged yet.".into());
    } else {
        if number(summary, "recycled") > 0 {
            lines.push("They are in the Recycle Bin, so you can get any of them back. The space is free once you empty it.".into());
        }
        if aside > 0 {
            lines.push(format!(
                "{} on a drive without a Recycle Bin went to {}. Delete that folder once you have checked it.",
                copies(aside),
                text(summary, "trash")
            ));
        }
    }
    if number(summary, "skipped") > 0 {
        lines.push(format!(
            "{} skipped.",
            plural(number(summary, "skipped"), "set", "sets")
        ));
    }
    lines
}

fn show_automatic_set(ui: &mut egui::Ui, set: &Value, group: &Value, dry: bool) {
    let exact = set["kind"] == "exact";
    let decided = Some(&group["result"])
        .filter(|result| result["action"] == "merged")
        .map(|result| text(result, "keep"));
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if exact {
            ui.strong(set_name(set));
        } else {
            ui.colored_label(super::caution_color(ui), set_name(set));
        }
        ui.weak(text(group, "note"));
        ui.label(set_state(set, dry));
    });
    for (index, file) in list(group, "files").iter().enumerate() {
        let keep = match decided {
            Some(path) => text(file, "path") == path,
            None if exact => index == 0,
            None => file["suggested"] == true,
        };
        let role = match (exact, keep) {
            (true, true) => "Keep",
            (true, false) => "Remove",
            (false, true) => "Suggested",
            (false, false) => "Check",
        };
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            if keep {
                ui.colored_label(super::good_color(ui), role);
            } else {
                ui.label(role);
            }
            ui.label(place(file));
            ui.weak(size(number(file, "size")));
        });
    }
}

/// One set in the list on the left.
fn show_set_entry(
    ui: &mut egui::Ui,
    index: usize,
    set: &Value,
    selected: bool,
    dry: bool,
) -> egui::Response {
    let visuals = ui.visuals();
    let (fill, color) = if selected {
        (visuals.selection.bg_fill, visuals.selection.stroke.color)
    } else if set["live"] == true {
        (egui::Color32::TRANSPARENT, visuals.text_color())
    } else {
        (egui::Color32::TRANSPARENT, visuals.weak_text_color())
    };
    let subs: Vec<_> = list(set, "subs").iter().filter_map(Value::as_str).collect();
    let state = match set_state(set, dry) {
        "" => String::new(),
        state => format!(": {state}"),
    };
    let lines = [
        egui::RichText::new(format!("Set {}{state}", index + 1)).strong(),
        egui::RichText::new(set_name(set)),
        egui::RichText::new(text(set, "first")),
        egui::RichText::new(subs.join(", ")),
    ];
    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(3)
        .inner_margin(6);
    let entry = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 1.0;
        for line in lines {
            let line = line.size(13.0).color(color);
            ui.add(egui::Label::new(line).truncate().selectable(false));
        }
    });
    let area = entry.response.rect;
    ui.interact(area, ui.id().with(("set", index)), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

enum Choice {
    Keep,
    View,
}

/// One copy, with what helps to decide.
struct Card<'a> {
    index: usize,
    file: &'a Value,
    kept: bool,
    undecided: bool,
}

impl Card<'_> {
    fn show(&self, ui: &mut egui::Ui, preview: &Preview) -> Option<Choice> {
        let mut choice = None;
        let mut frame = egui::Frame::group(ui.style());
        if self.kept && self.undecided {
            frame.stroke = egui::Stroke::new(2.0_f32, super::good_color(ui));
        }
        let layout = egui::Layout::top_down(egui::Align::Min);
        ui.allocate_ui_with_layout(egui::vec2(CARD, 0.0), layout, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(CARD - 16.0);
                if self.show_preview(ui, preview) {
                    choice = Some(Choice::View);
                }
                if self.undecided {
                    let label = format!("{}. Keep this", self.index + 1);
                    ui.horizontal(|ui| {
                        if ui.radio(self.kept, label).clicked() {
                            choice = Some(Choice::Keep);
                        }
                        if self.kept {
                            ui.colored_label(super::good_color(ui), "Stays");
                        } else {
                            ui.weak("Will be removed");
                        }
                    });
                }
                self.show_facts(ui);
                ui.horizontal(|ui| {
                    if ui.small_button("View").clicked() {
                        choice = Some(Choice::View);
                    }
                    if ui.small_button("Show in folder").clicked() {
                        dialogs::show_in_folder(Path::new(text(self.file, "path")));
                    }
                });
            });
        });
        choice
    }

    /// Returns whether it was clicked.
    fn show_preview(&self, ui: &mut egui::Ui, preview: &Preview) -> bool {
        let space = egui::vec2(ui.available_width(), 180.0);
        let (area, answer) = ui.allocate_exact_size(space, egui::Sense::click());
        ui.painter()
            .rect_filled(area, 4.0, ui.visuals().extreme_bg_color);
        let words = match preview {
            Preview::Ready(texture) => {
                let size = texture.size_vec2();
                let size = size * (area.width() / size.x).min(area.height() / size.y);
                // Copies that go are a little dimmer than the one that stays.
                let tint = if self.kept || !self.undecided {
                    egui::Color32::WHITE
                } else {
                    egui::Color32::from_gray(170)
                };
                egui::Image::new((texture.id(), size))
                    .tint(tint)
                    .paint_at(ui, egui::Rect::from_center_size(area.center(), size));
                ""
            }
            Preview::Loading => "Loading…",
            Preview::Missing => "No preview",
        };
        ui.painter().text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            words,
            egui::FontId::proportional(14.0),
            ui.visuals().text_color(),
        );
        answer
            .on_hover_text("Look at it full size")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }

    fn show_facts(&self, ui: &mut egui::Ui) {
        let file = self.file;
        ui.horizontal_wrapped(|ui| {
            ui.strong(text(file, "sub"));
            if file["oldest_sub"] == true {
                ui.colored_label(super::good_color(ui), "oldest subfolder");
            }
        });
        ui.add(egui::Label::new(text(file, "inner")).truncate())
            .on_hover_text(text(file, "path"));
        for (name, value) in facts(file) {
            ui.horizontal_wrapped(|ui| {
                ui.weak(name);
                ui.label(value);
            });
        }
    }
}

fn facts(file: &Value) -> Vec<(&'static str, String)> {
    let mut facts = vec![("Size", size(number(file, "size")))];
    if number(file, "width") > 0 {
        let mut pixels = format!("{} x {}", number(file, "width"), number(file, "height"));
        if file["bars"] == true {
            pixels += if file["kind"] == "video" {
                " with black bars"
            } else {
                " with a border"
            };
        }
        if file["cropped"] == true {
            pixels += ", cropped";
        }
        if file["sharpest"] == true {
            pixels += ", sharpest";
        }
        facts.push(("Pixels", pixels));
    }
    if let Some(length) = file["duration"].as_f64().filter(|length| *length > 0.0) {
        facts.push(("Length", clock(length)));
    }
    facts.push(("Taken", date(&file["taken"])));
    if !text(file, "camera").is_empty() {
        facts.push(("Camera", text(file, "camera").to_owned()));
    }
    facts.push(("Changed", date(&file["mtime"])));
    // The day is enough here.
    let day = date(&file["sub_date"]).chars().take(10).collect();
    facts.push(("Subfolder's oldest", day));
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(folder: &Path, name: &str, seed: u32) {
        std::fs::create_dir_all(folder).unwrap();
        image::RgbImage::from_fn(64, 48, |x, y| {
            image::Rgb([(x * seed) as u8, (y * 5) as u8, (x * y) as u8])
        })
        .save(folder.join(name))
        .unwrap();
    }

    /// Runs the page without a window until it has nothing left to do.
    fn settle(page: &mut CleanSweepPage, ctx: &egui::Context) {
        for _ in 0..600 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                page.poll(ctx);
                egui::CentralPanel::default().show(ctx, |ui| page.show(ctx, ui));
            });
            if !page.busy() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("the page is still busy");
    }

    fn page(base: &Path, automatic: bool) -> CleanSweepPage {
        let library = base.join("library");
        photo(&library.join("old"), "a.png", 3);
        photo(&library.join("old"), "b.png", 7);
        for (from, to) in [("a.png", "copy.png"), ("b.png", "again.png")] {
            std::fs::create_dir_all(library.join("new")).unwrap();
            std::fs::copy(library.join("old").join(from), library.join("new").join(to)).unwrap();
        }
        let mut page = CleanSweepPage::new(Some(base.join("data")));
        // The real Recycle Bin is not for tests.
        page.session = Arc::new(Session::new(false));
        page.folder = library.to_string_lossy().into_owned();
        page.automatic = automatic;
        page
    }

    fn files(base: &Path, folder: &str) -> usize {
        std::fs::read_dir(base.join("library").join(folder)).map_or(0, |files| files.count())
    }

    #[test]
    fn sets_are_reviewed_and_nothing_moves_in_a_dry_run() {
        let base = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut page = page(base.path(), false);
        page.scan(&ctx);
        assert!(page.busy());
        settle(&mut page, &ctx);
        assert_eq!(page.problem, "");
        assert_eq!(list(&page.overview, "sets").len(), 2);
        page.merge(&ctx);
        settle(&mut page, &ctx);
        assert_eq!(page.current, 1);
        page.skip();
        settle(&mut page, &ctx);
        assert!(page.view == View::Summary);
        assert_eq!(number(&page.summary, "merged"), 1);
        assert_eq!(number(&page.summary, "skipped"), 1);
        assert_eq!(
            (files(base.path(), "old"), files(base.path(), "new")),
            (2, 2)
        );

        // For real, keeping the copy that was not suggested.
        page.dry = false;
        page.session.set_dry_run(false);
        page.refresh();
        page.open(0);
        let other = list(&page.group, "files")
            .iter()
            .find(|file| file["suggested"] != true)
            .unwrap();
        page.keep = text(other, "path").to_owned();
        page.merge(&ctx);
        settle(&mut page, &ctx);
        assert!(Path::new(&text(&page.groups[0]["files"][0], "path")).is_file());
        assert_eq!(files(base.path(), "old") + files(base.path(), "new"), 3);
        assert!(base.path().join("library/_duplicates").is_dir());

        // The choices are still there next time.
        let again = CleanSweepPage::new(Some(base.path().join("data")));
        assert_eq!(again.folder, page.folder);
        assert!(again.dry && again.similar && !again.automatic);
    }

    #[test]
    fn identical_copies_are_merged_together() {
        let base = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut page = page(base.path(), true);
        page.dry = false;
        page.scan(&ctx);
        settle(&mut page, &ctx);
        page.run(&ctx, Job::MergeAll, |session| {
            session.merge_all_exact().map(drop)
        });
        settle(&mut page, &ctx);
        assert!(page.view == View::Summary);
        assert_eq!(number(&page.summary, "moved"), 2);
        assert_eq!(
            (files(base.path(), "old"), files(base.path(), "new")),
            (2, 0)
        );
    }

    #[test]
    fn folders_that_are_left_alone_are_never_touched() {
        let base = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut page = page(base.path(), true);
        page.dry = false;
        let library = base.path().join("library");
        // Once more in a folder of its own, and inside a folder that is scanned.
        for folder in ["mine", "old/deep"] {
            std::fs::create_dir_all(library.join(folder)).unwrap();
            for name in ["1.png", "2.png"] {
                std::fs::copy(library.join("old/a.png"), library.join(folder).join(name)).unwrap();
            }
        }
        let root = scan::check_folder(&page.folder, false).unwrap();
        let list = json!([root.join("mine"), root.join("old").join("deep")]);
        std::fs::create_dir_all(base.path().join("data/CleanSweep")).unwrap();
        std::fs::write(
            base.path().join("data/CleanSweep/left-alone.json"),
            list.to_string(),
        )
        .unwrap();
        page.left_alone = LeftAlone::new(Some(&base.path().join("data/CleanSweep")));
        page.scan(&ctx);
        settle(&mut page, &ctx);
        assert_eq!(number(&page.overview, "files"), 4);
        page.run(&ctx, Job::MergeAll, |session| {
            session.merge_all_exact().map(drop)
        });
        settle(&mut page, &ctx);
        assert_eq!(number(&page.summary, "moved"), 2);
        assert_eq!(files(base.path(), "mine"), 2);
        assert_eq!(files(base.path(), "old/deep"), 2);

        // Under another name it would no longer be left alone, so nothing starts.
        std::fs::rename(library.join("mine"), library.join("ours")).unwrap();
        page.scan(&ctx);
        assert!(!page.busy() && page.problem.contains("can't be found"));
    }

    #[test]
    fn a_wrong_folder_is_explained() {
        let base = tempfile::tempdir().unwrap();
        let mut page = CleanSweepPage::new(Some(base.path().join("data")));
        page.folder = base.path().join("nowhere").to_string_lossy().into_owned();
        page.scan(&egui::Context::default());
        assert!(!page.busy());
        assert!(page.problem.contains("doesn't exist"));
    }

    #[test]
    fn numbers_are_easy_to_read() {
        assert_eq!(size(900), "900 B");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(25 * 1024 * 1024), "25 MB");
        assert_eq!(clock(65.2), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(copies(1), "1 copy");
        assert_eq!(copies(2), "2 copies");
        assert_eq!(date(&Value::Null), "unknown");
    }
}
