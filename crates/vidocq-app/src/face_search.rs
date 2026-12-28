//! The extra steps of a search for a picture from this computer: a second search with only the
//! largest face, and a look for that face on the pages that were found.

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use eframe::egui;
use image::{RgbImage, imageops};
use reqwest::{Url, blocking::Client, redirect::Policy};
use scraper::{Html, Selector};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    face_match::{self, Detector, Embedding},
    media,
    reverse_image::{self, BROWSER, Sighting},
};

/// How much is kept around the face, as a share of its width and height.
const MARGIN: f32 = 0.35;
const PAGES: usize = 20;
const PICTURES_PER_PAGE: usize = 30;
/// Smaller pictures are icons, or too small to compare faces.
const SMALLEST: u32 = 80;
const LARGEST_PAGE: u64 = 4 * 1024 * 1024;

pub const NO_MODELS: &str =
    "The face search needs the face models. Run Face match once to download them";
const NO_FACE: &str = "No face found in this picture, so only the full picture was searched";

pub struct FaceRun {
    /// What the face in the chosen picture looks like.
    pub source: Embedding,
    pub sightings: Result<Vec<Sighting>, String>,
}

/// Left, top, width and height of the face with its margin, kept inside the picture.
fn crop_area([l, t, r, b]: [f32; 4], width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let (pad_x, pad_y) = ((r - l) * MARGIN, (b - t) * MARGIN);
    let left = (l - pad_x).floor().clamp(0., width as f32) as u32;
    let top = (t - pad_y).floor().clamp(0., height as f32) as u32;
    let right = (r + pad_x).ceil().clamp(0., width as f32) as u32;
    let bottom = (b + pad_y).ceil().clamp(0., height as f32) as u32;
    (right > left && bottom > top).then(|| (left, top, right - left, bottom - top))
}

/// Searches again with only the largest face. An error says why there is no such search.
pub fn search_face(path: &Path) -> Result<FaceRun, String> {
    let mut detector = Detector::installed().ok_or(NO_MODELS)?;
    let image = face_match::decode(&reverse_image::picture(path)?).ok_or(NO_FACE)?;
    let face = detector
        .faces(&image)
        .and_then(|faces| faces.first().copied());
    let source = detector
        .embeddings(&image)
        .and_then(|faces| faces.into_iter().next());
    let (Some(face), Some(source)) = (face, source) else {
        return Err(NO_FACE.into());
    };
    let (x, y, width, height) = crop_area(face, image.width(), image.height()).ok_or(NO_FACE)?;
    let crop = imageops::crop_imm(&image, x, y, width, height).to_image();
    Ok(FaceRun {
        source,
        sightings: search_crop(&crop),
    })
}

fn search_crop(crop: &RgbImage) -> Result<Vec<Sighting>, String> {
    let unsaved = "The picture of the face could not be saved";
    let data = media::root().ok_or(unsaved)?.with_file_name("search");
    std::fs::create_dir_all(&data).map_err(|_| unsaved)?;
    // Removed again when this function ends.
    let file = tempfile::Builder::new()
        .suffix(".jpg")
        .tempfile_in(data)
        .map_err(|_| unsaved)?
        .into_temp_path();
    crop.save(&file).map_err(|_| unsaved)?;
    reverse_image::ask_file(&file)
}

/// The pages to visit, each once. The pages found with the face come first.
pub fn pages(face: &[Sighting], full: &[Sighting]) -> Vec<Sighting> {
    let mut seen = HashSet::new();
    face.iter()
        .chain(full)
        .filter(|sighting| seen.insert(sighting.page_url.as_str()))
        .take(PAGES)
        .cloned()
        .collect()
}

/// The addresses of the pictures on a page that may be large enough to show a face.
fn picture_urls(html: &str, page: &Url) -> Vec<Url> {
    let holders = Selector::parse(r#"meta[property="og:image"], img"#).expect("a fixed selector");
    let mut seen = HashSet::new();
    Html::parse_document(html)
        .select(&holders)
        .filter(|one| {
            ["width", "height"].iter().all(|side| {
                let size = one.attr(side).and_then(|size| size.parse::<u32>().ok());
                size.is_none_or(|size| size >= SMALLEST)
            })
        })
        // A page that loads pictures late keeps the real address in "data-src".
        .filter_map(|one| {
            ["content", "data-src", "src"]
                .iter()
                .find_map(|name| one.attr(name))
        })
        .filter_map(|link| page.join(link.trim()).ok())
        .filter(|url| url.scheme() == "https" && !url.path().ends_with(".svg"))
        .filter(|url| seen.insert(url.clone()))
        .take(PICTURES_PER_PAGE)
        .collect()
}

pub struct Match {
    pub path: PathBuf,
    pub page: Sighting,
    pub score: f32,
    pub preview: egui::ColorImage,
    pub texture: Option<egui::TextureHandle>,
}

pub struct Report {
    pub matches: Vec<Match>,
    pub visited: usize,
    pub unopened: usize,
}

#[derive(Clone, Default)]
pub struct Progress {
    pub line: Arc<Mutex<String>>,
    pub stopped: Arc<AtomicBool>,
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(BROWSER)
        .timeout(Duration::from_secs(20))
        .https_only(true)
        .redirect(Policy::limited(5))
        .build()
        .map_err(|error| error.to_string())
}

/// The text of a page and the address it ended up at.
fn page(client: &Client, address: &str) -> Option<(String, Url)> {
    let response = client.get(address).send().ok()?.error_for_status().ok()?;
    let url = response.url().clone();
    let mut bytes = Vec::new();
    response.take(LARGEST_PAGE).read_to_end(&mut bytes).ok()?;
    Some((String::from_utf8_lossy(&bytes).into_owned(), url))
}

fn best_score(faces: &[Embedding], source: &Embedding) -> f32 {
    faces
        .iter()
        .map(|face| face_match::similarity(face, source))
        .fold(0., f32::max)
}

/// Adds the picture to the folder and to its list, the way other saved pictures are kept.
fn keep(
    folder: &Path,
    list: &mut Vec<Value>,
    loaded: &media::Loaded,
    page: &Sighting,
    score: f32,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let digest = format!("{:x}", Sha256::digest(&loaded.bytes));
    let file = format!("{}.{}", &digest[..16], loaded.ending);
    media::write(folder, &file, &loaded.bytes)?;
    list.push(json!({
        "platform": "found",
        "username": page.domain,
        "file": file,
        "image_url": loaded.url.as_str(),
        "page_url": page.page_url,
        "score": score,
    }));
    let text = serde_json::to_vec_pretty(list).map_err(|error| error.to_string())?;
    media::write(folder, media::MANIFEST, &text)?;
    Ok(folder.join(file))
}

/// Visits the pages and saves the pictures whose faces look like the chosen one.
pub fn crawl(
    pages: Vec<Sighting>,
    source: Embedding,
    progress: &Progress,
) -> Result<Report, String> {
    let stopped = || progress.stopped.load(Ordering::Relaxed);
    let tell = |line: String| *progress.line.lock().unwrap() = line;
    tell("Loading face models…".into());
    let mut detector = Detector::installed().ok_or(NO_MODELS)?;
    let client = client()?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let folder = media::root()
        .ok_or("Vidocq has no data folder")?
        .join("_found")
        .join(stamp.to_string());
    let mut report = Report {
        matches: Vec::new(),
        visited: 0,
        unopened: 0,
    };
    let (mut list, mut seen) = (Vec::new(), HashSet::new());
    for (index, sighting) in pages.iter().enumerate() {
        if stopped() {
            break;
        }
        tell(format!("Looking at page {} of {}…", index + 1, pages.len()));
        let Some((html, address)) = page(&client, &sighting.page_url) else {
            report.unopened += 1;
            continue;
        };
        report.visited += 1;
        for url in picture_urls(&html, &address) {
            if stopped() {
                break;
            }
            if !seen.insert(url.clone()) {
                continue;
            }
            let Ok(loaded) = media::download(&client, url) else {
                continue;
            };
            let Some(image) = face_match::decode(&loaded.bytes)
                .filter(|image| image.width().min(image.height()) >= SMALLEST)
            else {
                continue;
            };
            let score = best_score(&detector.embeddings(&image).unwrap_or_default(), &source);
            if face_match::label(score).is_none() {
                continue;
            }
            let path = keep(&folder, &mut list, &loaded, sighting, score)?;
            let thumb = image::DynamicImage::ImageRgb8(image)
                .thumbnail(72, 72)
                .into_rgb8();
            report.matches.push(Match {
                path,
                page: sighting.clone(),
                score,
                preview: egui::ColorImage::from_rgb(
                    [thumb.width() as usize, thumb.height() as usize],
                    thumb.as_raw(),
                ),
                texture: None,
            });
        }
    }
    report.matches.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_face_gets_a_margin_inside_the_picture() {
        let area = crop_area([100., 200., 200., 300.], 1000, 1000);
        assert_eq!(area, Some((65, 165, 170, 170)));
        // A face at the edge, partly outside.
        let area = crop_area([-10., 0., 90., 100.], 100, 100);
        assert_eq!(area, Some((0, 0, 100, 100)));
        assert_eq!(crop_area([500., 500., 600., 600.], 100, 100), None);
    }

    #[test]
    fn pictures_are_found_on_a_page() {
        let html = r#"<meta property="og:image" content="/big.jpg">
            <img src="blank.gif" data-src="late.jpg"><img src="/big.jpg">
            <img src="icon.png" width="16"><img src="logo.svg">
            <img src="data:image/png;base64,AA"><img src="http://a.example/plain.jpg"><img>"#;
        let page = Url::parse("https://example.org/dir/page").unwrap();
        let found: Vec<String> = picture_urls(html, &page)
            .into_iter()
            .map(Into::into)
            .collect();
        assert_eq!(
            found,
            [
                "https://example.org/big.jpg",
                "https://example.org/dir/late.jpg"
            ]
        );
    }

    #[test]
    fn scores_are_banded_by_the_closest_face() {
        let mut source = [0.; 512];
        source[0] = 1.;
        let face = |score: f32| {
            let mut face = [0.; 512];
            face[0] = score;
            face[1] = (1. - score * score).sqrt();
            face
        };
        let band = |faces: &[Embedding]| face_match::label(best_score(faces, &source));
        assert_eq!(band(&[]), None);
        assert_eq!(band(&[face(0.3)]), None);
        assert_eq!(band(&[face(0.1), face(0.4)]), Some("Possible match"));
        assert_eq!(band(&[face(0.4), face(0.8)]), Some("Likely match"));
    }

    #[test]
    fn pages_are_visited_once_and_only_so_many() {
        let page = |number: usize| Sighting {
            title: String::new(),
            page_url: format!("https://example.org/{number}"),
            domain: "example.org".into(),
            thumbnail: None,
        };
        let full: Vec<_> = (0..30).map(page).collect();
        let found = pages(&[page(5)], &full);
        assert_eq!(found.len(), PAGES);
        assert_eq!(found[0], page(5));
        assert_eq!(found.iter().filter(|one| **one == page(5)).count(), 1);
    }
}
