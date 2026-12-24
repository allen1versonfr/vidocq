//! Opens photos and videos.
//!
//! JPEGs go through mozjpeg (the same decoder family Pillow uses, so shrunken decoding gives the same pixels).
//! HEIC photos and videos use the libheif and OpenCV/FFmpeg DLLs CleanSweep already ships, loaded when first needed;
//! without them those formats are skipped, as in the Python version. They're looked for next to this program, in its
//! `libs` folder, or in the folders listed in CLEANSWEEP_LIBS.

use crate::pil::{Filter, Img, Turn};
use libloading::Library;
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Where the photo and video decoders are. Only counts before the first of them is used.
pub fn set_library_folder(folder: PathBuf) {
    let _ = FOLDER.set(folder);
}

fn find_library(starts: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("CLEANSWEEP_LIBS")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    dirs.extend(FOLDER.get().cloned());
    if let Some(d) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(Path::parent)
    {
        dirs.push(d.join("libs"));
        dirs.push(d.into());
    }
    dirs.iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            n.starts_with(starts) && n.ends_with(".dll")
        })
}

fn load(starts: &str) -> Option<Library> {
    use libloading::os::windows as win;
    let p = std::path::absolute(find_library(starts)?).ok()?;
    // Its own dependencies are looked for beside it, never in the current folder.
    let flags = win::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | win::LOAD_LIBRARY_SEARCH_SYSTEM32;
    unsafe { win::Library::load_with_flags(p, flags) }
        .ok()
        .map(Into::into)
}

// ---------------------------------------------------------------- HEIC

#[repr(C)]
struct HeifError {
    code: c_int,
    sub: c_int,
    message: *const c_char,
}

type P = *mut c_void;

struct Heif {
    alloc: unsafe extern "C" fn() -> P,
    free: unsafe extern "C" fn(P),
    read: unsafe extern "C" fn(P, *const u8, usize, *const c_void) -> HeifError,
    primary: unsafe extern "C" fn(P, *mut P) -> HeifError,
    width: unsafe extern "C" fn(P) -> c_int,
    height: unsafe extern "C" fn(P) -> c_int,
    release_handle: unsafe extern "C" fn(P),
    decode: unsafe extern "C" fn(P, *mut P, c_int, c_int, *const c_void) -> HeifError,
    img_width: unsafe extern "C" fn(P, c_int) -> c_int,
    img_height: unsafe extern "C" fn(P, c_int) -> c_int,
    plane: unsafe extern "C" fn(P, c_int, *mut c_int) -> *const u8,
    release_img: unsafe extern "C" fn(P),
    _lib: Library,
}

fn heif() -> Option<&'static Heif> {
    static H: OnceLock<Option<Heif>> = OnceLock::new();
    H.get_or_init(|| unsafe {
        let l = load("libheif")?;
        macro_rules! f {
            ($n:literal) => {
                *l.get($n).ok()?
            };
        }
        let init: unsafe extern "C" fn(*const c_void) -> HeifError = f!(b"heif_init\0");
        if init(null()).code != 0 {
            return None;
        }
        Some(Heif {
            alloc: f!(b"heif_context_alloc\0"),
            free: f!(b"heif_context_free\0"),
            read: f!(b"heif_context_read_from_memory_without_copy\0"),
            primary: f!(b"heif_context_get_primary_image_handle\0"),
            width: f!(b"heif_image_handle_get_width\0"),
            height: f!(b"heif_image_handle_get_height\0"),
            release_handle: f!(b"heif_image_handle_release\0"),
            decode: f!(b"heif_decode_image\0"),
            img_width: f!(b"heif_image_get_width\0"),
            img_height: f!(b"heif_image_get_height\0"),
            plane: f!(b"heif_image_get_plane_readonly\0"),
            release_img: f!(b"heif_image_release\0"),
            _lib: l,
        })
    })
    .as_ref()
}

pub fn heif_available() -> bool {
    heif().is_some()
}

fn head(path: &Path) -> Option<[u8; 12]> {
    let mut b = [0u8; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut b).ok()?;
    Some(b)
}

fn heif_brand(b: &[u8]) -> bool {
    b.len() >= 12
        && &b[4..8] == b"ftyp"
        && [
            b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1",
            b"msf1",
        ]
        .iter()
        .any(|x| &b[8..12] == *x)
}

pub fn is_heif(path: &Path) -> bool {
    head(path).is_some_and(|b| heif_brand(&b))
}

/// (width, height, picture if `decode`)
fn read_heif(path: &Path, decode: bool) -> Option<(u32, u32, Option<Img>)> {
    let h = heif()?;
    let data = std::fs::read(path).ok()?;
    unsafe {
        struct Free<'a>(P, &'a unsafe extern "C" fn(P));
        impl Drop for Free<'_> {
            fn drop(&mut self) {
                unsafe { (self.1)(self.0) }
            }
        }
        let ctx = Free((h.alloc)(), &h.free);
        if (h.read)(ctx.0, data.as_ptr(), data.len(), null()).code != 0 {
            return None;
        }
        let mut handle = null_mut();
        if (h.primary)(ctx.0, &mut handle).code != 0 || handle.is_null() {
            return None;
        }
        let handle = Free(handle, &h.release_handle);
        let size = ((h.width)(handle.0) as u32, (h.height)(handle.0) as u32);
        if !decode {
            return Some((size.0, size.1, None));
        }
        const RGB: c_int = 1;
        const INTERLEAVED: c_int = 10;
        let mut img = null_mut();
        if (h.decode)(handle.0, &mut img, RGB, INTERLEAVED, null()).code != 0 || img.is_null() {
            return None;
        }
        let img = Free(img, &h.release_img);
        let (w, hh) = (
            (h.img_width)(img.0, INTERLEAVED) as usize,
            (h.img_height)(img.0, INTERLEAVED) as usize,
        );
        let mut stride = 0;
        let p = (h.plane)(img.0, INTERLEAVED, &mut stride);
        if p.is_null() || (stride as usize) < w * 3 {
            return None;
        }
        let mut d = Vec::with_capacity(w * hh * 3);
        for y in 0..hh {
            d.extend_from_slice(std::slice::from_raw_parts(
                p.add(y * stride as usize),
                w * 3,
            ));
        }
        Some((size.0, size.1, Some(Img::new(w, hh, 3, d))))
    }
}

// ---------------------------------------------------------------- photos

fn reader(path: &Path) -> Option<image::ImageReader<std::io::BufReader<std::fs::File>>> {
    let mut r = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    r.no_limits(); // big panoramas are fine: this is the user's own folder
    Some(r)
}

/// Width and height as stored (not turned upright), from the header only.
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    if is_heif(path) {
        return read_heif(path, false).map(|(w, h, _)| (w, h));
    }
    reader(path)?.into_dimensions().ok()
}

fn read_jpeg(path: &Path, side: Option<usize>, rgb: bool) -> Option<Img> {
    let data = std::fs::read(path).ok()?;
    // mozjpeg reports a damaged file by unwinding.
    catch_unwind(AssertUnwindSafe(|| {
        let mut j = mozjpeg::Decompress::new_mem(&data).ok()?;
        if let Some(s) = side {
            let fits = (j.width() / s).min(j.height() / s);
            j.scale(match fits {
                0 | 1 => 8,
                2 | 3 => 4,
                4..=7 => 2,
                _ => 1,
            });
        }
        use mozjpeg::ColorSpace::*;
        let (mut s, c) = match j.color_space() {
            JCS_GRAYSCALE => (j.grayscale().ok()?, 1),
            JCS_CMYK | JCS_YCCK => (j.to_colorspace(JCS_CMYK).ok()?, 4),
            JCS_YCbCr if !rgb => (j.grayscale().ok()?, 1),
            _ => (j.rgb().ok()?, 3),
        };
        let (w, h) = (s.width(), s.height());
        let d: Vec<u8> = s.read_scanlines::<u8>().ok()?;
        s.finish().ok()?;
        if c == 4 {
            // Cameras don't write these; Adobe programs do, with the inks stored inverted.
            let d = d
                .chunks_exact(4)
                .flat_map(|p| [0, 1, 2].map(|i| (p[i] as u32 * p[3] as u32 / 255) as u8))
                .collect();
            return Some(Img::new(w, h, 3, d));
        }
        Some(Img::new(w, h, c, d))
    }))
    .ok()
    .flatten()
}

/// The photo as stored. With `side`, a JPEG may be decoded at 1/2, 1/4 or 1/8 size, at least about `side` pixels.
fn open(path: &Path, side: Option<usize>, rgb: bool) -> Option<Img> {
    let _work = crate::activity::working("Reading the photo", path);
    let b = head(path)?;
    let img = if b.starts_with(&[0xff, 0xd8]) {
        read_jpeg(path, side, rgb)?
    } else if heif_brand(&b) {
        read_heif(path, true)?.2?
    } else {
        let p = catch_unwind(AssertUnwindSafe(|| reader(path)?.decode().ok()))
            .ok()
            .flatten()?;
        let (w, h) = (p.width() as usize, p.height() as usize);
        match p {
            image::DynamicImage::ImageLuma8(g) => Img::new(w, h, 1, g.into_raw()),
            p => Img::new(w, h, 3, p.into_rgb8().into_raw()),
        }
    };
    Some(match (rgb, img.c) {
        (true, 1) => Img::new(
            img.w,
            img.h,
            3,
            img.d.iter().flat_map(|v| [*v; 3]).collect(),
        ),
        (false, 3) => img.gray(),
        _ => img,
    })
}

/// The photo, upright (`orientation` is the EXIF tag).
pub fn photo(path: &Path, side: Option<usize>, orientation: u32, rgb: bool) -> Option<Img> {
    let mut g = open(path, side, rgb)?;
    let ops: &[Turn] = match orientation {
        2 => &[Turn::FlipLeftRight],
        3 => &[Turn::Rotate180],
        4 => &[Turn::FlipTopBottom],
        5 => &[Turn::FlipLeftRight, Turn::Rotate90],
        6 => &[Turn::Rotate270],
        7 => &[Turn::FlipLeftRight, Turn::Rotate270],
        8 => &[Turn::Rotate90],
        _ => &[],
    };
    for t in ops {
        g = g.turn(*t);
    }
    Some(g)
}

pub fn jpeg(img: &Img, quality: u8) -> Option<Vec<u8>> {
    let mut out = vec![];
    let color = if img.c == 3 {
        image::ExtendedColorType::Rgb8
    } else {
        image::ExtendedColorType::L8
    };
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode(&img.d, img.w as u32, img.h as u32, color)
        .ok()?;
    Some(out)
}

/// A whole photo the right way up, at most about `side` pixels.
pub fn picture(path: &Path, side: usize) -> Option<Img> {
    let img = photo(path, None, crate::meta::read(path).ok()?.orientation, true)?;
    Some(if img.w.max(img.h) > side {
        img.thumbnail(side)
    } else {
        img
    })
}

/// A JPEG preview at most `side` pixels, from a photo or a third of the way into a video.
pub fn thumbnail(path: &Path, side: usize) -> Option<Vec<u8>> {
    let img = if crate::meta::is_video(path) {
        let mut v = Video::open(path)?;
        let n = v.get(FRAME_COUNT).max(0.0);
        v.set(POS_FRAMES, (n / 3.0).floor());
        v.frame()?
    } else {
        photo(
            path,
            Some(side * 2),
            crate::meta::read(path).ok()?.orientation,
            true,
        )?
    };
    // A quick first shrink keeps the good-quality one cheap on huge pictures.
    let k = img.w.max(img.h) / (side * 3);
    let img = if k > 1 {
        img.resize(img.w / k, img.h / k, Filter::Box)
    } else {
        img
    };
    jpeg(&img.thumbnail(side), 85)
}

// ---------------------------------------------------------------- videos

const POS_MSEC: c_int = 0;
const POS_FRAMES: c_int = 1;
const FPS: c_int = 5;
const FRAME_COUNT: c_int = 7;

type OnFrame =
    unsafe extern "C" fn(c_int, *const u8, c_int, c_int, c_int, c_int, *mut c_void) -> c_int;

/// OpenCV's video plugin interface (opencv2/videoio plugin_capture_api.hpp), version 1.0.
#[repr(C)]
struct CaptureApi {
    valid_size: usize,
    min_api: c_uint,
    api: c_uint,
    version: [c_uint; 3],
    status: *const c_char,
    description: *const c_char,
    id: c_int,
    open: Option<unsafe extern "C" fn(*const c_char, c_int, *mut P) -> c_int>,
    release: Option<unsafe extern "C" fn(P) -> c_int>,
    get: Option<unsafe extern "C" fn(P, c_int, *mut f64) -> c_int>,
    set: Option<unsafe extern "C" fn(P, c_int, f64) -> c_int>,
    grab: Option<unsafe extern "C" fn(P) -> c_int>,
    retrieve: Option<unsafe extern "C" fn(P, c_int, OnFrame, *mut c_void) -> c_int>,
}

struct VideoLib {
    api: &'static CaptureApi,
    _lib: Library,
}
unsafe impl Send for VideoLib {}
unsafe impl Sync for VideoLib {}

fn video_lib() -> Option<&'static VideoLib> {
    static V: OnceLock<Option<VideoLib>> = OnceLock::new();
    V.get_or_init(|| unsafe {
        let l = load("opencv_videoio_ffmpeg")?;
        let init: unsafe extern "C" fn(c_int, c_int, *mut c_void) -> *const CaptureApi =
            *l.get(b"opencv_videoio_capture_plugin_init_v1\0").ok()?;
        let api = init(1, 0, null_mut()).as_ref()?;
        let whole = api.valid_size >= std::mem::size_of::<CaptureApi>()
            && api.open.is_some()
            && api.release.is_some()
            && api.get.is_some()
            && api.set.is_some()
            && api.grab.is_some()
            && api.retrieve.is_some();
        whole.then_some(VideoLib { api, _lib: l })
    })
    .as_ref()
}

pub fn video_available() -> bool {
    video_lib().is_some()
}

pub struct Video {
    api: &'static CaptureApi,
    h: P,
}

impl Drop for Video {
    fn drop(&mut self) {
        unsafe { self.api.release.unwrap()(self.h) };
    }
}

/// Blue, green, red to gray, as OpenCV rounds it.
fn bgr_gray(p: &[u8]) -> u8 {
    ((p[0] as u32 * 3735 + p[1] as u32 * 19235 + p[2] as u32 * 9798 + (1 << 14)) >> 15) as u8
}

struct Grab {
    gray: bool,
    img: Option<Img>,
}

unsafe extern "C" fn on_frame(
    _: c_int,
    data: *const u8,
    step: c_int,
    w: c_int,
    h: c_int,
    _: c_int,
    to: *mut c_void,
) -> c_int {
    let to = &mut *(to as *mut Grab);
    if data.is_null() || w <= 0 || h <= 0 || step < w * 3 {
        return -1;
    }
    let (w, h) = (w as usize, h as usize);
    let mut d = Vec::with_capacity(w * h * if to.gray { 1 } else { 3 });
    for y in 0..h {
        let row = std::slice::from_raw_parts(data.add(y * step as usize), w * 3);
        if to.gray {
            d.extend(row.chunks_exact(3).map(bgr_gray));
        } else {
            d.extend(row.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]));
        }
    }
    to.img = Some(Img {
        w,
        h,
        c: if to.gray { 1 } else { 3 },
        d,
    });
    0
}

impl Video {
    pub fn open(path: &Path) -> Option<Video> {
        let api = video_lib()?.api;
        let name = CString::new(path.to_str()?).ok()?;
        let mut h = null_mut();
        let ok = unsafe { api.open.unwrap()(name.as_ptr(), 0, &mut h) };
        (ok == 0 && !h.is_null()).then_some(Video { api, h })
    }
    fn get(&self, prop: c_int) -> f64 {
        let mut v = 0.0;
        unsafe { self.api.get.unwrap()(self.h, prop, &mut v) };
        v
    }
    fn set(&mut self, prop: c_int, v: f64) {
        unsafe { self.api.set.unwrap()(self.h, prop, v) };
    }
    fn next(&mut self, gray: bool) -> Option<Img> {
        let mut g = Grab { gray, img: None };
        unsafe {
            if self.api.grab.unwrap()(self.h) != 0 {
                return None;
            }
            self.api.retrieve.unwrap()(self.h, 0, on_frame, &mut g as *mut Grab as *mut c_void);
        }
        g.img
    }
    fn frame(&mut self) -> Option<Img> {
        self.next(false)
    }
    /// Length in seconds, by its frame count and rate.
    pub fn duration(&self) -> Option<f64> {
        let (fps, n) = (self.get(FPS), self.get(FRAME_COUNT).trunc());
        (fps > 0.0 && n > 0.0).then(|| n / fps)
    }
    /// Frames per second.
    pub fn rate(&self) -> f64 {
        self.get(FPS)
    }
    /// The next frame in color.
    pub fn color(&mut self) -> Option<Img> {
        self.frame()
    }
    /// Passes over the next frame without converting it. False at the end.
    pub fn skip(&mut self) -> bool {
        unsafe { self.api.grab.unwrap()(self.h) == 0 }
    }
    /// The moment of the frame that was read last, in seconds, if the file says so.
    pub fn at(&self) -> Option<f64> {
        let at = self.get(POS_MSEC) / 1000.0;
        (at.is_finite() && at > 0.0).then_some(at)
    }
    /// Goes to `t` seconds.
    pub fn seek(&mut self, t: f64) {
        self.set(POS_MSEC, t * 1000.0);
    }
    /// Passes over frames until the one at `t` seconds is next. False when that takes longer than `most`, or can't
    /// be done; then it has to be jumped to. Phones film at an uneven rate, where a jump lands on another frame than
    /// counting does. `even` turns false then, and this must not be used on the video any more.
    pub fn read_on(&mut self, t: f64, most: Duration, stop: &AtomicBool, even: &mut bool) -> bool {
        let (began, fps) = (Instant::now(), self.rate());
        let wanted = (t * fps + 0.5).floor();
        let mut before: Option<f64> = None;
        loop {
            // The number of the frame that comes next, by the clock of the video.
            let Some(next) = self.at().map(|at| at * fps + 1.0) else {
                return false;
            };
            if before.is_some_and(|before| (next - before - 1.0).abs() > 0.2) {
                *even = false;
                return false;
            }
            before = Some(next);
            if next >= wanted - 0.5 {
                return next <= wanted + 0.5;
            }
            if began.elapsed() > most || stop.load(Ordering::Relaxed) || !self.skip() {
                return false;
            }
        }
    }
    /// The next frame in gray.
    pub fn gray(&mut self) -> Option<Img> {
        self.next(true)
    }
    /// The grayscale frame at `t` seconds.
    pub fn gray_at(&mut self, t: f64) -> Option<Img> {
        self.set(POS_MSEC, t * 1000.0);
        self.next(true)
    }
}
