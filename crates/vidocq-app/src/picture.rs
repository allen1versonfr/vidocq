//! Compares profile pictures by their overall look. It recognises copies of one image,
//! never the people in it.

use std::io::{Cursor, Read};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageReader, Limits, Rgba, RgbaImage, imageops};
use reqwest::{Url, blocking::Client};
use vidocq_core::Picture;

pub const MAX_BYTES: u64 = 3 * 1024 * 1024;
const SMALL_SIDE: u32 = 64;
/// Bits out of 128 that resizing and recompressing may change.
const SAME_WITHIN: u32 = 10;
/// How far the average color may drift, per channel.
const COLOR_WITHIN: u8 = 14;

pub fn fetch(client: &Client, url: Url) -> Option<Picture> {
    let response = client.get(url.clone()).send().ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let mut bytes = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    from_bytes(url, &bytes)
}

pub fn from_bytes(url: Url, bytes: &[u8]) -> Option<Picture> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let (hash, small) = summarize(bytes)?;
    Some(Picture { url, hash, small })
}

/// Opens a picture, unless it is broken or unreasonably large.
pub fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(5_000);
    limits.max_image_height = Some(5_000);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

/// Only the look fingerprint, for a file of any size.
pub fn look(bytes: &[u8]) -> Option<String> {
    summarize(bytes).map(|(look, _)| look)
}

/// The look fingerprint and a small copy. Blank pictures have no usable look.
fn summarize(bytes: &[u8]) -> Option<(String, String)> {
    let picture = decode(bytes)?.to_rgba8();
    // Sites fill transparent areas differently, so settle on white.
    let mut flat = RgbaImage::from_pixel(picture.width(), picture.height(), Rgba([255; 4]));
    imageops::overlay(&mut flat, &picture, 0, 0);
    let flat = DynamicImage::ImageRgba8(flat);

    let look = fingerprint(&flat)?;
    let mut small = Cursor::new(Vec::new());
    flat.resize_to_fill(SMALL_SIDE, SMALL_SIDE, imageops::FilterType::Triangle)
        .to_rgb8()
        .write_to(&mut small, image::ImageFormat::Jpeg)
        .ok()?;
    Some((look, STANDARD.encode(small.into_inner())))
}

fn fingerprint(flat: &DynamicImage) -> Option<String> {
    let gray = flat
        .resize_exact(9, 9, imageops::FilterType::Triangle)
        .to_luma8();
    let (low, high) = gray
        .pixels()
        .fold((u8::MAX, u8::MIN), |(low, high), pixel| {
            (low.min(pixel[0]), high.max(pixel[0]))
        });
    if high - low < 12 {
        return None;
    }
    let mut look = 0u128;
    for y in 0..8 {
        for x in 0..8 {
            let here = gray.get_pixel(x, y)[0];
            look = look << 1 | u128::from(here > gray.get_pixel(x + 1, y)[0]);
            look = look << 1 | u128::from(here > gray.get_pixel(x, y + 1)[0]);
        }
    }
    let average = flat
        .resize_exact(1, 1, imageops::FilterType::Triangle)
        .to_rgb8();
    let [red, green, blue] = average.get_pixel(0, 0).0;
    Some(format!("{look:032x}{red:02x}{green:02x}{blue:02x}"))
}

/// Whether one small copy shows the middle of the other. For use when `same_look` fails.
pub fn cropped_look_match(first_small: &str, second_small: &str) -> bool {
    let open = |small| {
        let (size, raw) = pixels(small)?;
        RgbaImage::from_raw(size[0] as u32, size[1] as u32, raw).map(DynamicImage::ImageRgba8)
    };
    let (Some(first), Some(second)) = (open(first_small), open(second_small)) else {
        return false;
    };
    // shortcut: only center crops at these sizes, try a sliding window if users report offset crops.
    let within = |whole: &DynamicImage, other: &DynamicImage| {
        let Some(wanted) = fingerprint(other) else {
            return false;
        };
        [100, 90, 80, 70].into_iter().any(|percent| {
            let (width, height) = (
                whole.width() * percent / 100,
                whole.height() * percent / 100,
            );
            let (x, y) = ((whole.width() - width) / 2, (whole.height() - height) / 2);
            fingerprint(&whole.crop_imm(x, y, width, height))
                .is_some_and(|look| same_look(&look, &wanted))
        })
    };
    within(&first, &second) || within(&second, &first)
}

pub fn same_look(first: &str, second: &str) -> bool {
    let parts = |look: &str| {
        let shape = u128::from_str_radix(look.get(..32)?, 16).ok()?;
        let color = u32::from_str_radix(look.get(32..)?, 16).ok()?;
        Some((shape, color.to_be_bytes()))
    };
    match (parts(first), parts(second)) {
        (Some((first, tint)), Some((second, other_tint))) => {
            (first ^ second).count_ones() <= SAME_WITHIN
                && tint
                    .iter()
                    .zip(other_tint)
                    .all(|(a, b)| a.abs_diff(b) <= COLOR_WITHIN)
        }
        _ => false,
    }
}

/// Pixels of a stored small copy, for showing it on screen.
pub fn pixels(small: &str) -> Option<([usize; 2], Vec<u8>)> {
    let bytes = STANDARD.decode(small).ok()?;
    let picture = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?;
    let size = [picture.width() as usize, picture.height() as usize];
    (size[0] <= 256 && size[1] <= 256).then(|| (size, picture.to_rgba8().into_raw()))
}

#[cfg(test)]
pub fn sample(seed: u32) -> (String, String) {
    summarize(&drawing(seed, 200, image::ImageFormat::Png)).unwrap()
}

#[cfg(test)]
pub fn drawing(seed: u32, side: u32, format: image::ImageFormat) -> Vec<u8> {
    let picture = image::RgbImage::from_fn(side, side, |x, y| {
        let (column, row) = (x * 6 / side, y * 6 / side);
        let value = (column * 37 + row * 91 + seed * (column * row + 13)) * 57 % 256;
        image::Rgb([value as u8, (value * 3 % 256) as u8, 90])
    });
    let mut bytes = Cursor::new(Vec::new());
    picture.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_match_after_resizing_and_different_pictures_do_not() {
        let look = |bytes: &[u8]| summarize(bytes).unwrap().0;
        let original = look(&drawing(1, 400, image::ImageFormat::Png));
        let copy = look(&drawing(1, 96, image::ImageFormat::Jpeg));
        assert!(same_look(&original, &copy));
        for seed in 2..8 {
            assert!(!same_look(
                &original,
                &look(&drawing(seed, 200, image::ImageFormat::Png))
            ));
        }
        assert!(!same_look("", ""));
    }

    #[test]
    fn center_crops_match_and_different_pictures_do_not() {
        let original = drawing(1, 400, image::ImageFormat::Png);
        let mut cropped = Cursor::new(Vec::new());
        decode(&original)
            .unwrap()
            .crop_imm(40, 40, 320, 320)
            .write_to(&mut cropped, image::ImageFormat::Png)
            .unwrap();
        let (look, small) = summarize(&original).unwrap();
        let (cropped_look, cropped_small) = summarize(&cropped.into_inner()).unwrap();
        assert!(!same_look(&look, &cropped_look));
        assert!(cropped_look_match(&small, &cropped_small));
        assert!(cropped_look_match(&cropped_small, &small));
        for seed in 2..8 {
            assert!(!cropped_look_match(&sample(seed).1, &small));
            assert!(!cropped_look_match(&sample(seed).1, &cropped_small));
        }
        assert!(!cropped_look_match("", ""));
    }

    #[test]
    fn blank_and_broken_pictures_are_ignored() {
        let mut blank = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(50, 50, image::Rgb([200, 200, 200]))
            .write_to(&mut blank, image::ImageFormat::Png)
            .unwrap();
        assert!(summarize(&blank.into_inner()).is_none());
        assert!(summarize(b"not a picture").is_none());
        let (_, small) = sample(1);
        assert_eq!(pixels(&small).unwrap().0, [64, 64]);
        assert!(pixels("AAAA").is_none());
    }
}
