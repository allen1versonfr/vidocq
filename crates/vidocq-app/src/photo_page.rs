//! The "Photo" page: what a photo file says about where, when and with what it was taken.
//! The file is only read on this computer.

use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};

use eframe::egui;
use exif::{DateTime, Exif, In, Reader, Tag, Value};
use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::{clock, dialogs};

const MAX_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, Default, PartialEq)]
struct Facts {
    /// What the fact is, and what the photo says.
    lines: Vec<(&'static str, String)>,
    /// North and east, in degrees.
    place: Option<(f64, f64)>,
}

fn words(exif: &Exif, tag: Tag) -> Option<String> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let Value::Ascii(parts) = &field.value else {
        return None;
    };
    let text: String = parts
        .iter()
        .map(|part| String::from_utf8_lossy(part))
        .collect::<Vec<_>>()
        .join(" ");
    let text: String = text
        .chars()
        .filter(|letter| !letter.is_control())
        .take(200)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn date(exif: &Exif, tag: Tag) -> Option<String> {
    let time = DateTime::from_ascii(words(exif, tag)?.as_bytes()).ok()?;
    // Cameras write zeros when nobody has set their clock.
    (time.year > 0 && (1..=12).contains(&time.month) && (1..=31).contains(&time.day)).then(|| {
        format!(
            "{:04}-{:02}-{:02} at {:02}:{:02}",
            time.year, time.month, time.day, time.hour, time.minute
        )
    })
}

/// Degrees, minutes and seconds as one number. `minus` is the letter for south or west.
fn degrees(exif: &Exif, tag: Tag, side: Tag, minus: &str, most: f64) -> Option<f64> {
    let Value::Rational(parts) = &exif.get_field(tag, In::PRIMARY)?.value else {
        return None;
    };
    let part = |index: usize| match parts.get(index) {
        // Some programs leave out the seconds or write them as 0/0.
        Some(part) if part.denom != 0 => Some(part.to_f64()),
        _ if index > 0 => Some(0.0),
        _ => None,
    };
    let size = part(0)? + part(1)? / 60.0 + part(2)? / 3600.0;
    let side = words(exif, side)?;
    (size <= most).then_some(if side.eq_ignore_ascii_case(minus) {
        -size
    } else {
        size
    })
}

fn read(exif: &Exif) -> Facts {
    let mut lines = Vec::new();
    let mut add = |name, text: Option<String>| {
        if let Some(text) = text {
            lines.push((name, text));
        }
    };
    let taken = date(exif, Tag::DateTimeOriginal).or_else(|| date(exif, Tag::DateTimeDigitized));
    let saved = date(exif, Tag::DateTime).filter(|saved| taken.as_ref() != Some(saved));
    add("Taken", taken);
    add("Last changed", saved);
    let (make, model) = (words(exif, Tag::Make), words(exif, Tag::Model));
    add(
        "Camera or phone",
        match (make, model) {
            (Some(make), Some(model))
                if !model.to_lowercase().starts_with(&make.to_lowercase()) =>
            {
                Some(format!("{make} {model}"))
            }
            (make, model) => model.or(make),
        },
    );
    add("Lens", words(exif, Tag::LensModel));
    add(
        "Serial number of the camera",
        words(exif, Tag::BodySerialNumber),
    );
    add("Owner of the camera", words(exif, Tag::CameraOwnerName));
    add("Photographer", words(exif, Tag::Artist));
    add("Copyright", words(exif, Tag::Copyright));
    add("Description", words(exif, Tag::ImageDescription));
    add("Program", words(exif, Tag::Software));
    let north = degrees(exif, Tag::GPSLatitude, Tag::GPSLatitudeRef, "S", 90.0);
    let east = degrees(exif, Tag::GPSLongitude, Tag::GPSLongitudeRef, "W", 180.0);
    Facts {
        lines,
        // Exactly 0, 0 is what broken programs write, a spot in the open sea.
        place: north.zip(east).filter(|place| *place != (0.0, 0.0)),
    }
}

fn open(path: &Path) -> Result<Facts, String> {
    let unreadable = "This file could not be opened. Is it still there?";
    let file = File::open(path).map_err(|_| unreadable)?;
    let info = file.metadata().map_err(|_| unreadable)?;
    if !info.is_file() {
        return Err("Choose one photo, not a folder.".into());
    }
    if info.len() > MAX_BYTES {
        return Err("This file is too big to be a normal photo.".into());
    }
    let answer = Reader::new()
        .continue_on_error(true)
        .read_from_container(&mut BufReader::new(file))
        .or_else(|error| error.distill_partial_result(|_| {}));
    match answer {
        Ok(exif) => Ok(read(&exif)),
        Err(exif::Error::NotFound(_)) => Ok(Facts::default()),
        Err(exif::Error::InvalidFormat("Unknown image format")) => Err(
            "Vidocq can't read this kind of file. It reads JPG, PNG, WebP, HEIC and TIFF photos."
                .into(),
        ),
        Err(_) => Err("The hidden details in this file are damaged and can't be read.".into()),
    }
}

/// Search pages make pictures smaller than this themselves.
const COPY_SIDE: u32 = 1_600;

/// Pages that take a picture with Ctrl+V.
const SEARCHES: [(&str, &str); 3] = [
    ("Google", "https://www.google.com/?olud"),
    ("TinEye", "https://tineye.com/"),
    ("Yandex", "https://yandex.com/images/"),
];

/// The picture itself, upright and without the hidden details of the file.
fn copy(path: &Path) -> Option<egui::ColorImage> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    // The usual limits of the library apply, so a broken file can't fill the memory.
    let mut decoder = reader.into_decoder().ok()?;
    let turn = decoder.orientation().ok()?;
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    if picture.width().max(picture.height()) > COPY_SIDE {
        picture = picture.thumbnail(COPY_SIDE, COPY_SIDE);
    }
    picture.apply_orientation(turn);
    let size = [picture.width() as usize, picture.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        &picture.to_rgba8(),
    ))
}

#[derive(Default)]
pub struct PhotoPage {
    path: Option<PathBuf>,
    /// What to do after a search page was opened.
    next: String,
    /// The name of the photo, and what it says.
    answer: Option<(String, Result<Facts, String>)>,
}

impl PhotoPage {
    fn load(&mut self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.answer = Some((name.into_owned(), open(path)));
        self.path = Some(path.to_owned());
        self.next.clear();
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Where and when was a photo taken?");
        ui.label("Photos can carry hidden details, such as the place, the date and the phone. Vidocq shows them to you.");
        let button = egui::Button::new(egui::RichText::new("Choose a photo…").size(17.0))
            .min_size(egui::vec2(150.0, 36.0));
        if ui.add(button).clicked()
            && let Some(path) = dialogs::photo()
        {
            self.load(&path);
        }
        let dropped = ui.input(|input| {
            let file = input.raw.dropped_files.first()?;
            file.path.clone()
        });
        if let Some(path) = dropped {
            self.load(&path);
        }
        ui.weak("Or drag a photo onto this window. It stays on your computer.");
        if let Some((name, answer)) = &self.answer {
            ui.separator();
            ui.heading(name);
            match answer {
                Ok(facts) => show_facts(ui, facts),
                Err(problem) => {
                    ui.colored_label(ui.visuals().error_fg_color, problem);
                }
            }
        }
        ui.separator();
        ui.strong("Is this photo somewhere else on the internet?");
        self.show_searches(ui);
    }

    fn show_searches(&mut self, ui: &mut egui::Ui) {
        let Some(path) = &self.path else {
            ui.label("Choose a photo first. Then Vidocq can help you search for it.");
            return;
        };
        ui.label(
            "Click one. Vidocq copies the photo and opens the website. Then press Ctrl+V there.",
        );
        ui.horizontal_wrapped(|ui| {
            for (name, page) in SEARCHES {
                if !ui.button(format!("Search with {name}")).clicked() {
                    continue;
                }
                self.next = match copy(path) {
                    Some(picture) => {
                        ui.ctx().copy_image(picture);
                        format!("The photo is copied. Now press Ctrl+V on the {name} page.")
                    }
                    None => format!(
                        "Vidocq can't copy this kind of photo. Drag the file onto the {name} page instead."
                    ),
                };
                ui.ctx().open_url(egui::OpenUrl::new_tab(page));
            }
        });
        if !self.next.is_empty() {
            ui.strong(&self.next);
        }
        ui.weak("Nothing is sent until you press Ctrl+V. Then that website gets the photo, but not the hidden details in the file.");
    }
}

fn show_facts(ui: &mut egui::Ui, facts: &Facts) {
    if facts.lines.is_empty() && facts.place.is_none() {
        ui.label("There are no hidden details in this photo.");
        ui.label("That is normal for photos from social media and for screenshots. Those websites take the details out. Try to get the original photo.");
        return;
    }
    if let Some((north, east)) = facts.place {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Place:");
            ui.label(format!("{north:.5}, {east:.5}"));
            ui.hyperlink_to(
                "Show on a map",
                format!("https://www.openstreetmap.org/?mlat={north:.6}&mlon={east:.6}#map=16/{north:.6}/{east:.6}"),
            );
        });
    } else {
        ui.label("The photo doesn't say where it was taken.");
    }
    for (name, text) in &facts.lines {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("{name}:"));
            ui.label(text);
        });
    }
    let today = clock::now();
    if facts
        .lines
        .iter()
        .any(|(name, text)| *name == "Taken" && text[..10] > today[..10])
    {
        ui.colored_label(
            super::caution_color(ui),
            "The date is in the future, so the clock of the camera was wrong or somebody changed it.",
        );
    }
    ui.weak("Anybody can change these details, and a camera's clock can be wrong. Treat them as a hint, not as proof.");
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use exif::{Field, Rational, experimental::Writer};

    use super::*;

    fn ascii(tag: Tag, text: &str) -> Field {
        Field {
            tag,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![text.as_bytes().to_vec()]),
        }
    }

    fn angle(tag: Tag, parts: [(u32, u32); 3]) -> Field {
        let parts = parts.map(|(num, denom)| Rational { num, denom });
        Field {
            tag,
            ifd_num: In::PRIMARY,
            value: Value::Rational(parts.to_vec()),
        }
    }

    fn facts(fields: &[Field]) -> Facts {
        let mut writer = Writer::new();
        for field in fields {
            writer.push_field(field);
        }
        let mut file = Cursor::new(Vec::new());
        writer.write(&mut file, false).unwrap();
        let photo = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(photo.path(), file.into_inner()).unwrap();
        open(photo.path()).unwrap()
    }

    #[test]
    fn a_copy_is_upright_and_small() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("photo.jpg");
        let mut jpeg = Vec::new();
        image::RgbImage::new(2_000, 1_000)
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        std::fs::write(&path, &jpeg).unwrap();
        assert_eq!(copy(&path).unwrap().size, [1_600, 800]);
        // The camera was held on its side.
        let mut writer = Writer::new();
        let side = Field {
            tag: Tag::Orientation,
            ifd_num: In::PRIMARY,
            value: Value::Short(vec![6]),
        };
        writer.push_field(&side);
        let mut exif = Cursor::new(b"Exif\0\0".to_vec());
        exif.set_position(6);
        let mut details = Cursor::new(Vec::new());
        writer.write(&mut details, false).unwrap();
        exif.get_mut().extend(details.into_inner());
        let exif = exif.into_inner();
        let length = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        let turned = [&jpeg[..2], &[0xFF, 0xE1], &length, &exif, &jpeg[2..]].concat();
        std::fs::write(&path, turned).unwrap();
        assert_eq!(copy(&path).unwrap().size, [800, 1_600]);
        std::fs::write(&path, b"not a photo").unwrap();
        assert!(copy(&path).is_none());
    }

    #[test]
    fn place_date_and_camera_are_read() {
        let facts = facts(&[
            ascii(Tag::Make, "Fixture"),
            ascii(Tag::Model, "Phone 9"),
            ascii(Tag::DateTimeOriginal, "2013:03:05 10:11:12"),
            ascii(Tag::GPSLatitudeRef, "S"),
            angle(Tag::GPSLatitude, [(33, 1), (30, 1), (0, 0)]),
            ascii(Tag::GPSLongitudeRef, "E"),
            angle(Tag::GPSLongitude, [(151, 1), (0, 1), (36, 1)]),
        ]);
        assert_eq!(facts.lines[0], ("Taken", "2013-03-05 at 10:11".into()));
        assert_eq!(
            facts.lines[1],
            ("Camera or phone", "Fixture Phone 9".into())
        );
        let (north, east) = facts.place.unwrap();
        assert!((north + 33.5).abs() < 1e-9 && (east - 151.01).abs() < 1e-9);
    }

    #[test]
    fn empty_and_impossible_details_are_left_out() {
        let empty = [(0, 1), (0, 1), (0, 1)];
        let facts = facts(&[
            ascii(Tag::DateTimeOriginal, "0000:00:00 00:00:00"),
            ascii(Tag::Model, "  "),
            ascii(Tag::GPSLatitudeRef, "N"),
            angle(Tag::GPSLatitude, empty),
            ascii(Tag::GPSLongitudeRef, "E"),
            angle(Tag::GPSLongitude, empty),
        ]);
        assert_eq!(facts, Facts::default());
    }

    #[test]
    fn photos_without_details_and_other_files_are_told_apart() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("plain.jpg");
        image::RgbImage::new(4, 4).save(&path).unwrap();
        assert_eq!(open(&path).unwrap(), Facts::default());
        std::fs::write(&path, "just text").unwrap();
        assert!(open(&path).unwrap_err().contains("kind of file"));
        assert!(open(folder.path()).is_err());
        assert!(open(&folder.path().join("gone.jpg")).is_err());
    }
}
