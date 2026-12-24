use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use eframe::egui;
use serde_json::Value;

use super::Engine;

const SHERLOCK_DEFAULTS: [&str; 2] = ["GitHub", "Instagram"];

fn catalog(value: &Value) -> Result<Vec<String>, String> {
    let mut names: Vec<_> = value["platforms"]
        .as_array()
        .ok_or("Engine did not provide a platform catalog.")?
        .iter()
        .map(|name| {
            name.as_str()
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned)
                .ok_or("Invalid platform name in engine catalog.")
        })
        .collect::<Result<_, _>>()?;
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if names.is_empty() {
        return Err("Engine platform catalog is empty.".into());
    }
    Ok(names)
}

#[derive(Default)]
struct Selection {
    platforms: Vec<String>,
    checked: BTreeSet<String>,
}

impl Selection {
    fn with_defaults(platforms: Vec<String>, defaults: &[&str]) -> Self {
        let checked = platforms
            .iter()
            .filter(|platform| {
                defaults
                    .iter()
                    .any(|name| platform.eq_ignore_ascii_case(name))
            })
            .cloned()
            .collect();
        Self { platforms, checked }
    }

    fn selected(&self) -> Vec<String> {
        self.platforms
            .iter()
            .filter(|platform| self.checked.contains(*platform))
            .cloned()
            .collect()
    }
}

pub fn verify_catalogs(sherlock_health: &Value) -> Result<(), String> {
    let sherlock = Selection::with_defaults(catalog(sherlock_health)?, &SHERLOCK_DEFAULTS);
    if sherlock.selected().len() != 2 {
        return Err("Default Sherlock platform checkboxes failed validation.".into());
    }
    let native = PlatformPicker::new();
    if native.selected(Engine::Native).len() < 16 {
        return Err("Native platform catalog failed validation.".into());
    }
    if native.selected(Engine::Supplemental).len() != 4 {
        return Err("Supplemental API platform catalog failed validation.".into());
    }
    Ok(())
}

type CatalogReply = Result<Vec<String>, String>;

pub struct PlatformPicker {
    native: Selection,
    supplemental: Selection,
    sherlock: Selection,
    query: String,
    loaded: bool,
    pending: Option<mpsc::Receiver<CatalogReply>>,
    task: Option<thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    error: String,
}

impl PlatformPicker {
    pub fn new() -> Self {
        let platforms = catalog(&super::native::health()).unwrap_or_default();
        let native = Selection {
            checked: platforms.iter().cloned().collect(),
            platforms,
        };
        let platforms = catalog(&super::native::supplemental_health()).unwrap_or_default();
        let supplemental = Selection {
            checked: platforms.iter().cloned().collect(),
            platforms,
        };
        Self {
            native,
            supplemental,
            sherlock: Selection::default(),
            query: String::new(),
            loaded: false,
            pending: None,
            task: None,
            cancel: Arc::new(AtomicBool::new(false)),
            error: String::new(),
        }
    }

    fn selection(&self, engine: Engine) -> &Selection {
        match engine {
            Engine::Sherlock => &self.sherlock,
            Engine::Native => &self.native,
            Engine::Supplemental => &self.supplemental,
        }
    }

    fn selection_mut(&mut self, engine: Engine) -> &mut Selection {
        match engine {
            Engine::Sherlock => &mut self.sherlock,
            Engine::Native => &mut self.native,
            Engine::Supplemental => &mut self.supplemental,
        }
    }

    pub fn selected(&self, engine: Engine) -> Vec<String> {
        self.selection(engine).selected()
    }

    /// Leaves sites out of searches until they are ticked again.
    pub fn untick(&mut self, names: &[&str]) {
        for name in names {
            self.native.checked.remove(*name);
        }
    }

    fn request(&mut self, ctx: &egui::Context) {
        self.error.clear();
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        self.pending = Some(receiver);
        self.task = Some(thread::spawn(move || {
            let result = Engine::Sherlock
                .health(&cancel)
                .and_then(|value| catalog(&value));
            let _ = sender.send(result);
            repaint.request_repaint();
        }));
    }

    pub fn show(&mut self, ui: &mut egui::Ui, engine: Engine) {
        ui.label("Websites to ask:");
        if let Some(receiver) = &self.pending {
            let reply = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Catalog request stopped.".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = reply {
                self.pending = None;
                if let Some(task) = self.task.take() {
                    let _ = task.join();
                }
                match result {
                    Ok(platforms) => {
                        self.sherlock = Selection::with_defaults(platforms, &SHERLOCK_DEFAULTS);
                        self.loaded = true;
                    }
                    Err(error) => self.error = error,
                }
            }
        }
        if engine == Engine::Sherlock && !self.loaded {
            if self.pending.is_none() && self.error.is_empty() {
                self.request(ui.ctx());
            }
            if self.pending.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Getting Sherlock's list of sites…");
                });
            } else {
                ui.label("Sherlock's list of sites could not be loaded.");
                if ui.button("Try again").clicked() {
                    self.request(ui.ctx());
                }
            }
            return;
        }

        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Find a site")
                .desired_width(260.0),
        );
        let filter = self.query.trim().to_lowercase();
        let selection = self.selection_mut(engine);
        let visible: Vec<_> = selection
            .platforms
            .iter()
            .filter(|platform| platform.to_lowercase().contains(&filter))
            .cloned()
            .collect();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Tick all").clicked() {
                selection
                    .checked
                    .extend(selection.platforms.iter().cloned());
            }
            if ui.button("Untick all").clicked() {
                selection.checked.clear();
            }
            ui.label(format!(
                "{} of {} ticked",
                selection.checked.len(),
                selection.platforms.len()
            ));
        });
        let height = (ui.available_height() - 38.0).clamp(70.0, 230.0);
        egui::ScrollArea::vertical()
            .id_salt("supported_platforms")
            .max_height(height)
            .show(ui, |ui| {
                egui::Grid::new("platform_checkboxes")
                    .num_columns(3)
                    .spacing([20.0, 4.0])
                    .show(ui, |ui| {
                        for (index, platform) in visible.iter().enumerate() {
                            let mut checked = selection.checked.contains(platform);
                            if ui.checkbox(&mut checked, platform).changed() {
                                if checked {
                                    selection.checked.insert(platform.clone());
                                } else {
                                    selection.checked.remove(platform);
                                }
                            }
                            if index % 3 == 2 {
                                ui.end_row();
                            }
                        }
                    });
                if visible.is_empty() {
                    ui.label("No site with that name.");
                }
            });
    }
}

impl Drop for PlatformPicker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn platform_selection_only_contains_catalog_names() {
        let names = catalog(&json!({"platforms":["reddit","GitHub","github"]})).unwrap();
        let mut selection = Selection::with_defaults(names, &["GitHub", "Reddit", "Missing"]);
        assert_eq!(selection.selected(), ["GitHub", "reddit"]);
        selection.checked.clear();
        assert!(selection.selected().is_empty());
        assert!(catalog(&json!({"platforms":[]})).is_err());
    }
}
