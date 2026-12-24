//! The subfolders that CleanSweep leaves alone. They are not opened, compared or changed.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

use eframe::egui;
use engine::scan;

use super::cleansweep_page::danger_color;

pub struct LeftAlone {
    /// Complete paths, so every main folder has its own.
    folders: BTreeSet<PathBuf>,
    file: Option<PathBuf>,
    /// The main folder as it was typed, and where it really is.
    root: (String, Option<PathBuf>),
    /// Subfolders that were listed already.
    listed: HashMap<PathBuf, Vec<PathBuf>>,
    /// Ticked folders that are not there any more.
    lost: Vec<PathBuf>,
    open: bool,
    problem: String,
}

fn name(folder: &Path) -> String {
    folder
        .file_name()
        .unwrap_or(folder.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn subfolders(folder: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| entry.file_name() != scan::TRASH_NAME)
        .map(|entry| entry.path())
        .collect();
    found.sort_by_cached_key(|folder| name(folder).to_lowercase());
    found
}

impl LeftAlone {
    pub fn new(data: Option<&Path>) -> Self {
        let file = data.map(|data| data.join("left-alone.json"));
        let mut problem = String::new();
        let folders = match file.as_ref().map(std::fs::read) {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                // Never quietly: these folders would be scanned.
                problem = "The list of subfolders to leave alone can't be read. Tick them again before you scan.".into();
                BTreeSet::new()
            }),
            _ => BTreeSet::new(),
        };
        Self {
            folders,
            file,
            root: (String::new(), None),
            listed: HashMap::new(),
            lost: Vec::new(),
            open: false,
            problem,
        }
    }

    pub fn all(&self) -> Vec<PathBuf> {
        self.folders.iter().cloned().collect()
    }

    /// Notices another main folder, and folders that were moved or renamed.
    pub fn look(&mut self, main: &str) {
        let main = main.trim();
        let root = scan::check_folder(main, true).ok();
        self.listed.clear();
        self.lost = self
            .inside(root.as_deref())
            .filter(|folder| !folder.is_dir())
            .cloned()
            .collect();
        self.root = (main.to_owned(), root);
    }

    /// Whether a ticked folder can't be found. It may have another name now, and would be scanned.
    pub fn any_lost(&self) -> bool {
        !self.lost.is_empty()
    }

    /// The ticked ones in the main folder.
    fn inside<'a>(&'a self, root: Option<&'a Path>) -> impl Iterator<Item = &'a PathBuf> {
        self.folders
            .iter()
            .filter(move |folder| root.is_some_and(|root| folder.starts_with(root)))
            .filter(move |folder| Some(folder.as_path()) != root)
    }

    fn set(&mut self, folder: &Path, alone: bool) {
        if alone {
            // Whatever is inside goes along with it.
            self.folders.retain(|other| !other.starts_with(folder));
            self.folders.insert(folder.to_owned());
        } else {
            self.folders.remove(folder);
        }
        self.lost.retain(|lost| self.folders.contains(lost));
        self.problem.clear();
        if let Some(file) = &self.file {
            let saved = serde_json::to_vec(&self.folders)
                .map_err(std::io::Error::other)
                .and_then(|text| {
                    if let Some(data) = file.parent() {
                        std::fs::create_dir_all(data)?;
                    }
                    std::fs::write(file, text)
                });
            if let Err(error) = saved {
                self.problem = format!("Vidocq can't remember this for next time ({error})");
            }
        }
    }

    /// Returns whether something was changed.
    pub fn show(&mut self, ui: &mut egui::Ui, main: &str) -> bool {
        if self.root.0 != main.trim() {
            self.look(main);
        }
        let mut change = None;
        if !self.problem.is_empty() {
            ui.colored_label(danger_color(ui), &self.problem);
        }
        for lost in &self.lost {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    danger_color(ui),
                    format!(
                        "\"{}\" was left alone but isn't there any more. If you renamed or moved it, tick it below under its new name. Then press Forget it.",
                        name(lost)
                    ),
                );
                if ui.small_button("Forget it").clicked() {
                    change = Some((lost.clone(), false));
                }
            });
        }
        let Some(root) = self.root.1.clone() else {
            if let Some((folder, alone)) = change {
                self.set(&folder, alone);
                return true;
            }
            return false;
        };
        let chosen: Vec<_> = self
            .inside(Some(&root))
            .map(|folder| {
                let short = folder.strip_prefix(&root).unwrap_or(folder);
                short.to_string_lossy().into_owned()
            })
            .collect();
        ui.horizontal(|ui| {
            let label = match chosen.len() {
                0 => "Leave subfolders alone…".to_owned(),
                count => format!("Leave subfolders alone ({count})…"),
            };
            let button = ui
                .add(egui::Button::new(label).selected(self.open))
                .on_hover_text("Choose subfolders that CleanSweep should not look at or change.");
            if button.clicked() {
                self.open = !self.open;
                self.look(main);
            }
            if !chosen.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(chosen.join(", ")).weak()).truncate())
                    .on_hover_text(chosen.join("\n"));
            }
        });
        if self.open {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.label("Tick the subfolders to leave alone. CleanSweep doesn't open them, compare them or change anything in them.");
                egui::ScrollArea::vertical()
                    .id_salt("left_alone")
                    .max_height(210.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.show_inside(ui, &root, false, &mut change));
                if ui.button("Done").clicked() {
                    self.open = false;
                }
            });
        }
        let Some((folder, alone)) = change else {
            return false;
        };
        self.set(&folder, alone);
        true
    }

    fn show_inside(
        &mut self,
        ui: &mut egui::Ui,
        folder: &Path,
        covered: bool,
        change: &mut Option<(PathBuf, bool)>,
    ) {
        let inside = self
            .listed
            .entry(folder.to_owned())
            .or_insert_with(|| subfolders(folder))
            .clone();
        if inside.is_empty() {
            ui.weak("No subfolders in here");
        }
        for folder in inside {
            let ticked = self.folders.contains(&folder);
            let id = ui.make_persistent_id(&folder);
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
                .show_header(ui, |ui| {
                    let mut alone = covered || ticked;
                    let tick = egui::Checkbox::new(&mut alone, name(&folder));
                    let answer = ui.add_enabled(!covered, tick);
                    if answer
                        .on_disabled_hover_text(
                            "The folder around it is left alone, so this one is too.",
                        )
                        .changed()
                    {
                        *change = Some((folder.clone(), alone));
                    }
                })
                .body(|ui| self.show_inside(ui, &folder, covered || ticked, change));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticked_folders_are_remembered_and_lost_ones_are_noticed() {
        let base = tempfile::tempdir().unwrap();
        let (data, main) = (base.path().join("data"), base.path().join("main"));
        std::fs::create_dir_all(main.join("family/2020")).unwrap();
        std::fs::create_dir_all(main.join("work")).unwrap();
        let typed = main.to_string_lossy().into_owned();
        let mut list = LeftAlone::new(Some(&data));
        list.look(&typed);
        let root = list.root.1.clone().unwrap();
        list.set(&root.join("family/2020"), true);
        list.set(&root.join("family"), true);
        assert_eq!(list.all(), [root.join("family")]);

        let mut again = LeftAlone::new(Some(&data));
        again.look(&typed);
        assert_eq!(again.all(), [root.join("family")]);
        assert!(again.lost.is_empty());
        std::fs::rename(main.join("family"), main.join("home")).unwrap();
        again.look(&typed);
        assert_eq!(again.lost, [root.join("family")]);
        again.set(&root.join("family"), false);
        assert!(again.lost.is_empty() && again.all().is_empty());

        // Another main folder doesn't show them, and a damaged list is not hidden.
        list.look(&data.to_string_lossy());
        assert_eq!(list.inside(list.root.1.as_deref()).count(), 0);
        std::fs::write(data.join("left-alone.json"), "damaged").unwrap();
        assert!(!LeftAlone::new(Some(&data)).problem.is_empty());
    }

    /// Draws the list and presses the left mouse button on a text.
    fn press(list: &mut LeftAlone, ctx: &egui::Context, main: &str, wanted: &str) -> bool {
        let mut changed = false;
        let mut draw = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| changed |= list.show(ui, main));
            })
        };
        draw(vec![]);
        let spot = draw(vec![])
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == wanted => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{wanted} is not on screen"));
        draw(vec![egui::Event::PointerMoved(spot)]);
        for pressed in [true, false] {
            draw(vec![egui::Event::PointerButton {
                pos: spot,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        changed
    }

    #[test]
    fn folders_are_ticked_with_the_mouse() {
        let main = tempfile::tempdir().unwrap();
        for folder in ["family", "work", scan::TRASH_NAME] {
            std::fs::create_dir_all(main.path().join(folder)).unwrap();
        }
        let typed = main.path().to_string_lossy().into_owned();
        let ctx = egui::Context::default();
        let mut list = LeftAlone::new(None);
        assert!(!press(&mut list, &ctx, &typed, "Leave subfolders alone…"));
        assert!(list.open);
        assert!(press(&mut list, &ctx, &typed, "family"));
        let root = list.root.1.clone().unwrap();
        assert_eq!(list.all(), [root.join("family")]);
        assert_eq!(list.listed[&root].len(), 2);
        assert!(press(&mut list, &ctx, &typed, "work"));
        assert_eq!(list.all().len(), 2);
        assert!(press(&mut list, &ctx, &typed, "work"));
        press(&mut list, &ctx, &typed, "Leave subfolders alone (1)…");
        assert!(!list.open);
    }
}
