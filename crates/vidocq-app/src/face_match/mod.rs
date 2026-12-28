//! Compare a person's locally saved profile pictures with faces in saved photos.
mod inference;
mod models;

use crate::{dialogs, job::Job, media, picture};
use eframe::egui;
use image::RgbImage;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

pub type Embedding = [f32; 512];

pub fn similarity(a: &Embedding, b: &Embedding) -> f32 {
    let dot = |a: &Embedding, b: &Embedding| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let length = (dot(a, a) * dot(b, b)).sqrt();
    if length > 0. && length.is_finite() {
        (dot(a, b) / length).clamp(-1., 1.)
    } else {
        0.
    }
}

pub fn label(score: f32) -> Option<&'static str> {
    if score >= 0.45 {
        Some("Likely match")
    } else if score >= 0.35 {
        Some("Possible match")
    } else {
        None
    }
}

fn cache_key(path: &Path, modified: std::time::SystemTime) -> String {
    let mut hash = Sha256::new();
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(
        modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_le_bytes(),
    );
    format!("{:x}", hash.finalize())
}

// One atomic file per image, including zero-face results. The directory versions the models and preprocessing.
fn cached(path: &Path) -> Option<Vec<Embedding>> {
    let bytes = fs::read(path).ok()?;
    let (rows, trailing) = bytes.as_chunks::<{ 512 * 4 }>();
    if !trailing.is_empty() {
        return None;
    }
    Some(
        rows.iter()
            .map(|row| {
                std::array::from_fn(|i| {
                    f32::from_le_bytes(row[4 * i..4 * i + 4].try_into().unwrap())
                })
            })
            .collect(),
    )
}

fn save(path: &Path, faces: &[Embedding]) -> std::io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let bytes: Vec<u8> = faces
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    tmp.write_all(&bytes)?;
    tmp.persist(path)?;
    Ok(())
}

#[derive(Clone, Default)]
struct Progress {
    line: Arc<Mutex<String>>,
    stopped: Arc<AtomicBool>,
}
impl Progress {
    fn set(&self, line: String) {
        *self.line.lock().unwrap() = line
    }
    fn check(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::Relaxed) {
            Err("Scan cancelled.".into())
        } else {
            Ok(())
        }
    }
}

struct Hit {
    path: PathBuf,
    score: f32,
    preview: egui::ColorImage,
    texture: Option<egui::TextureHandle>,
}

struct Report {
    hits: Vec<Hit>,
    skipped: usize,
    checked: usize,
    references: usize,
}

fn collect(root: &Path, progress: &Progress) -> Result<(Vec<PathBuf>, usize), String> {
    let mut todo = vec![root.to_owned()];
    let mut files = Vec::new();
    let mut skipped = 0;
    while let Some(dir) = todo.pop() {
        progress.check()?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if dir == root => return Err(format!("Cannot read {}: {e}", dir.display())),
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        for entry in entries {
            progress.check()?;
            let Ok(entry) = entry else {
                skipped += 1;
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                skipped += 1;
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                todo.push(path)
            } else if kind.is_file()
                && path
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|ext| {
                        matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "jpg" | "jpeg" | "png" | "webp"
                        )
                    })
            {
                files.push(path);
            }
        }
    }
    Ok((files, skipped))
}

/// The SCRFD detector, only when Face match already downloaded it: an export never downloads.
pub struct Detector(inference::Models);

impl Detector {
    pub fn installed() -> Option<Self> {
        let dir = media::root()?.with_file_name("faces");
        let files = [
            "onnxruntime-1.23.2.dll",
            "scrfd_10g_bnkps.onnx",
            "glintr100.onnx",
        ];
        if !files.iter().all(|file| dir.join(file).is_file()) {
            return None;
        }
        models::load(&dir, &Progress::default()).ok().map(Self)
    }

    /// Left, top, right and bottom of each face.
    pub fn faces(&mut self, image: &RgbImage) -> Option<Vec<[f32; 4]>> {
        self.0.boxes(image)
    }

    /// What each face looks like, in the order of `faces`.
    pub fn embeddings(&mut self, image: &RgbImage) -> Option<Vec<Embedding>> {
        self.0.embeddings(image, &Progress::default()).ok()
    }
}

fn read(path: &Path) -> Option<RgbImage> {
    decode(&fs::read(path).ok()?)
}

/// Turned upright, as the camera meant it.
pub fn decode(bytes: &[u8]) -> Option<RgbImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(512 * 1024 * 1024);
    limits.max_image_height = Some(16000);
    limits.max_image_width = Some(16000);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    use image::ImageDecoder;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    Some(image.into_rgb8())
}

struct Scan<'a> {
    models: inference::Models,
    cache: PathBuf,
    progress: &'a Progress,
}

impl Scan<'_> {
    fn file(&mut self, path: &Path) -> Result<Option<Vec<Embedding>>, String> {
        let Some(time) = fs::metadata(path).and_then(|m| m.modified()).ok() else {
            return Ok(None);
        };
        let key = self.cache.join(cache_key(path, time));
        if let Some(faces) = cached(&key) {
            return Ok(Some(faces));
        }
        let Some(img) = read(path) else {
            return Ok(None);
        };
        let faces = self.models.embeddings(&img, self.progress)?;
        self.progress.check()?;
        save(&key, &faces).map_err(|e| format!("Cannot save face data: {e}"))?;
        Ok(Some(faces))
    }
}

#[derive(Clone)]
pub struct Profile {
    pub folder: PathBuf,
    pub small: Option<String>,
}

fn scan(profiles: Vec<Profile>, folder: PathBuf, progress: &Progress) -> Result<Report, String> {
    let pictures = media::root().ok_or("Vidocq has no data folder.")?;
    let dir = pictures.with_file_name("faces");
    progress.set("Finding saved pictures…".into());
    let (mut files, mut skipped) = collect(&folder, progress)?;
    let mut references = Vec::new();
    for profile in profiles {
        let path = ["jpg", "jpeg", "png", "webp", "gif"]
            .into_iter()
            .map(|suffix| profile.folder.join(format!("profile.{suffix}")))
            .find(|path| path.is_file());
        if let Some(path) = &path {
            files.retain(|file| file != path)
        }
        if path.is_some() || profile.small.is_some() {
            references.push((path, profile.small))
        }
    }
    if references.is_empty() {
        return Err("Save profile pictures for this person in the search results first.".into());
    }
    if files.is_empty() {
        return Err("No JPEG, PNG or WebP pictures to compare in this folder.".into());
    }
    let models = models::load(&dir, progress)?;
    let cache = dir.join("antelopev2-v2");
    fs::create_dir_all(&cache).map_err(|e| format!("Cannot create the face cache: {e}"))?;
    let mut scan = Scan {
        models,
        cache,
        progress,
    };
    let mut examples = Vec::new();
    for (i, (path, small)) in references.iter().enumerate() {
        progress.check()?;
        progress.set(format!(
            "Checking profile picture {} of {}…",
            i + 1,
            references.len()
        ));
        let mut faces = match path {
            Some(path) => scan.file(path)?.unwrap_or_default(),
            None => Vec::new(),
        };
        if faces.is_empty()
            && let Some((size, bytes)) = small.as_deref().and_then(picture::pixels)
            && let Some(image) = image::RgbaImage::from_raw(size[0] as u32, size[1] as u32, bytes)
        {
            faces = scan.models.embeddings(
                &image::DynamicImage::ImageRgba8(image).into_rgb8(),
                progress,
            )?;
        }
        // Only the largest face in a group avatar represents this account.
        if let Some(face) = faces.into_iter().next() {
            examples.push(face)
        }
    }
    if examples.is_empty() {
        return Err(
            "No face found in the profile pictures. Save a clearer profile picture and try again."
                .into(),
        );
    }
    let mut hits = Vec::new();
    for (i, path) in files.iter().enumerate() {
        progress.check()?;
        progress.set(format!("Checking picture {} of {}…", i + 1, files.len()));
        let Some(faces) = scan.file(path)? else {
            skipped += 1;
            continue;
        };
        let score = faces
            .iter()
            .flat_map(|face| {
                examples
                    .iter()
                    .map(move |example| similarity(face, example))
            })
            .fold(0., f32::max);
        if label(score).is_some() {
            let Some(image) = read(path) else {
                skipped += 1;
                continue;
            };
            let thumb = image::DynamicImage::ImageRgb8(image)
                .thumbnail(72, 72)
                .into_rgb8();
            let preview = egui::ColorImage::from_rgb(
                [thumb.width() as usize, thumb.height() as usize],
                thumb.as_raw(),
            );
            hits.push(Hit {
                path: path.clone(),
                score,
                preview,
                texture: None,
            });
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.path.cmp(&b.path)));
    Ok(Report {
        hits,
        skipped,
        checked: files.len(),
        references: examples.len(),
    })
}

pub struct Faces {
    profiles: Vec<Profile>,
    folder: PathBuf,
    job: Job<Report>,
    progress: Progress,
}

impl Drop for Faces {
    fn drop(&mut self) {
        self.progress.stopped.store(true, Ordering::Relaxed)
    }
}

impl Faces {
    pub fn new(profiles: Vec<Profile>, folder: PathBuf) -> Self {
        Self {
            profiles,
            folder,
            job: Job::default(),
            progress: Progress::default(),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.label("Compare the largest face in each profile picture with faces in this folder and its subfolders. Pictures stay on this computer.");
        ui.weak("First use downloads about 356 MB. InsightFace models are for non-commercial research only.");
        ui.label(self.folder.display().to_string());
        if self.job.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(self.progress.line.lock().unwrap().as_str());
                if ui.button("Cancel").clicked() {
                    self.progress.stopped.store(true, Ordering::Relaxed);
                    self.job.fail("Scan cancelled.".into());
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(150));
            return;
        }
        ui.horizontal(|ui| {
            if ui.button("Choose folder…").clicked()
                && let Some(path) = dialogs::choose_folder(
                    "Where are the saved pictures?",
                    &self.folder.to_string_lossy(),
                )
            {
                self.folder = path;
                self.job.answer = None;
            }
            if ui.button("Scan pictures").clicked() {
                self.progress = Progress::default();
                let progress = self.progress.clone();
                let profiles = self.profiles.clone();
                let folder = self.folder.clone();
                self.job
                    .start(ui.ctx(), move || scan(profiles, folder, &progress));
            }
        });
        match &mut self.job.answer {
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
            }
            Some(Ok(report)) => report.show(ui),
            None => {}
        }
    }
}

impl Report {
    fn show(&mut self, ui: &mut egui::Ui) {
        ui.label(format!(
            "{} matches · {} pictures · {} profile faces · {} skipped",
            self.hits.len(),
            self.checked,
            self.references,
            self.skipped
        ));
        ui.weak("Similarity measures how alike the faces look. Check the pictures yourself.");
        egui::ScrollArea::vertical().show_rows(ui, 76., self.hits.len(), |ui, range| {
            for hit in &mut self.hits[range] {
                ui.horizontal(|ui| {
                    let texture = hit.texture.get_or_insert_with(|| {
                        ui.ctx()
                            .load_texture("face_match", hit.preview.clone(), Default::default())
                    });
                    let image = egui::Image::new(&*texture).sense(egui::Sense::click());
                    let clicked = ui.add_sized([72., 72.], image).clicked();
                    ui.vertical(|ui| {
                        ui.strong(format!(
                            "{} · {:.1}% similarity",
                            label(hit.score).unwrap(),
                            100. * hit.score
                        ));
                        let name = hit.path.file_name().unwrap_or_default().to_string_lossy();
                        if ui
                            .link(name)
                            .on_hover_text(hit.path.display().to_string())
                            .clicked()
                            || clicked
                        {
                            dialogs::show(&hit.path)
                        }
                    });
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cosine_is_independent_of_scale() {
        let mut a = [0.; 512];
        let mut b = a;
        a[0] = 3.;
        b[511] = 4.;
        assert_eq!(similarity(&a, &b), 0.);
        b[0] = 3.;
        assert!((similarity(&a, &b) - 0.6).abs() < 1e-6);
        assert!(similarity(&a, &[-1.; 512]).is_sign_negative());
        assert_eq!(similarity(&a, &[0.; 512]), 0.);
    }
    #[test]
    fn thresholds_are_inclusive() {
        assert_eq!(label(0.3499), None);
        assert_eq!(label(0.35), Some("Possible match"));
        assert_eq!(label(0.4499), Some("Possible match"));
        assert_eq!(label(0.45), Some("Likely match"));
    }
    #[test]
    fn cache_depends_on_path_and_subsecond_modification_time() {
        let a = Path::new("one/photo.jpg");
        let time = UNIX_EPOCH + Duration::from_secs(42);
        assert_eq!(cache_key(a, time), cache_key(a, time));
        assert_ne!(
            cache_key(a, time),
            cache_key(Path::new("two/photo.jpg"), time)
        );
        assert_ne!(
            cache_key(a, time),
            cache_key(a, time + Duration::from_millis(1))
        );
    }
    #[test]
    fn cache_round_trips_many_faces_and_no_faces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let faces = [[0.1; 512], [-0.2; 512]];
        save(&path, &faces).unwrap();
        assert_eq!(cached(&path).unwrap(), faces);
        save(&path, &[]).unwrap();
        assert!(cached(&path).unwrap().is_empty());
    }
}
