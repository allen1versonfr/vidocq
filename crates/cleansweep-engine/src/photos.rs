//! Look-alike photos: the same picture resized, re-saved, turned, framed, edited or cropped.
//!
//! Two picture hashes and the shape have to agree first, then a block-by-block comparison has to agree too, so
//! screenshots sharing a layout and memes on one template don't match. The thresholds are PruneGuard's, tuned on
//! about 600 distinct images and 1,000 copies.

use crate::cache::Cache;
use crate::cropmatch::{self, Rect};
use crate::cv::Points;
use crate::decode;
use crate::meta::Meta;
use crate::pil::{zip, Filter, Img, Turn};
use crate::scan::{Pile, Places};
use crate::union::Union;
use crate::{par_progress, Progress};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

const NEAR_PH_MAX: u32 = 10; // 64-bit DCT hash: at most this many bits apart
const NEAR_DH_MAX: u32 = 40; // 256-bit gradient hash
const NEAR_ASPECT: f64 = 0.03;
const PIXEL_SIZE: usize = 192;
const GRID: usize = PIXEL_SIZE / 8;
const PIXEL_MAX: u8 = 6;
const BORDER_TOL: u8 = 24; // a border row or column: every pixel within this of the corner colour
const EDIT_BAD_MAX: usize = 3; // edited copies: blocks (of 576) allowed to disagree
const MARK_MAX: usize = 24; // a watermark, in 8x8 blocks of the 24x24 grid
const MARK_EDGE: usize = 5;
const MARK_LONG: usize = 10;
const MARK_SHORT: usize = 6;
const CROP_EDIT_MAX: u8 = 16; // edited crops, once their colours are matched
const OVERLAP_MIN: f64 = 0.7; // copies that each cut a different area must still share this much
const STRONG_INLIERS: usize = 150;
const GRAIN_BAD_MAX: usize = 24;
const GRAIN_DIFF_MAX: f64 = 24.0;
const SAME_MOMENT_MAX: usize = 30; // photos with one date taken, above which the small-crop search skips them

/// How copies differ, in the order they're listed on screen.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum How {
    SamePixels,
    Resaved,
    Cropped,
    Rotated,
    Mirrored,
    Borders,
    Edited,
}
use How::*;
type Hows = BTreeSet<How>;

pub fn label(how: &Hows) -> String {
    let text = |h: &How| match h {
        SamePixels => "same pixels, only the file info differs",
        Resaved => "resized or re-saved",
        Cropped => "cropped",
        Rotated => "rotated",
        Mirrored => "mirrored",
        Borders => "borders added or cut",
        Edited => "colours, brightness or a small mark edited",
    };
    let parts: Vec<_> = how
        .iter()
        .filter(|h| how.len() == 1 || **h != SamePixels)
        .map(text)
        .collect();
    if parts.is_empty() {
        text(&Resaved).into()
    } else {
        parts.join(", ")
    }
}

/// The pile a set belongs in: by what needs the closest look.
fn pile(how: &Hows) -> Pile {
    let any = |of: &[How]| of.iter().any(|h| how.contains(h));
    if any(&[Edited, Borders]) {
        Pile::Edited
    } else if any(&[Cropped]) {
        Pile::Cropped
    } else if any(&[Rotated, Mirrored]) {
        Pile::Turned
    } else {
        Pile::Resized
    }
}

// ---------------------------------------------------------------- pictures and hashes

/// The box left after cutting plain borders (bars, frames), judged from two corners. None to leave it alone: when it
/// would cut away over 60% (a dark photo isn't a border) or only a hairline.
fn trim_box(g: &Img) -> Option<[usize; 4]> {
    let (w, h) = (g.w, g.h);
    let mut b = [0, 0, w, h];
    for (cx, cy) in [(0, 0), (w - 1, h - 1)] {
        let bg = g.d[cy.clamp(b[1], b[3] - 1) * w + cx.clamp(b[0], b[2] - 1)];
        let mut n = [usize::MAX, usize::MAX, 0, 0];
        for y in b[1]..b[3] {
            let row = &g.d[y * w + b[0]..y * w + b[2]];
            let Some(first) = row.iter().position(|v| v.abs_diff(bg) > BORDER_TOL) else {
                continue;
            };
            let last = row
                .iter()
                .rposition(|v| v.abs_diff(bg) > BORDER_TOL)
                .unwrap();
            n = [
                n[0].min(b[0] + first),
                n[1].min(y),
                n[2].max(b[0] + last + 1),
                y + 1,
            ];
        }
        if n[3] > 0 {
            b = n;
        }
    }
    if (((b[2] - b[0]) * (b[3] - b[1])) as f64) < 0.4 * (w * h) as f64 {
        return None;
    }
    let (fw, fh) = (w as f64, h as f64);
    let hairline = b[0] as f64 <= fw * 0.015
        && b[1] as f64 <= fh * 0.015
        && b[2] as f64 >= fw * 0.985
        && b[3] as f64 >= fh * 0.985;
    (!hairline).then_some(b)
}

/// The picture upright with plain borders cut, at about `side` pixels, and the share of the image that was left.
fn trimmed(path: &Path, side: usize, orientation: u32, rgb: bool) -> Option<(Img, f64)> {
    let g = decode::photo(path, Some(side * 2), orientation, rgb)?;
    if g.w == 0 || g.h == 0 {
        return None;
    }
    match trim_box(&g.gray()) {
        None => Some((g, 1.0)),
        Some([x0, y0, x1, y1]) => {
            let kept = ((x1 - x0) * (y1 - y0)) as f64 / (g.w * g.h) as f64;
            Some((g.crop(x0, y0, x1, y1), kept))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Hash {
    dct: u64,
    grad: [u64; 4],
    aspect: f64,
}

/// One hash for the picture as it is, then one for each way it can be turned or flipped (Turn::ALL's order), so a
/// photo rotated in an editor or mirrored by a selfie camera still matches.
pub type Hashes = Vec<Hash>;

fn hash(g: &Img) -> Hash {
    static DCT: std::sync::LazyLock<Vec<[f64; 32]>> = std::sync::LazyLock::new(|| {
        let f = |u: usize, x: usize| (std::f64::consts::PI * ((2 * x + 1) * u) as f64 / 64.0).cos();
        (0..8).map(|u| std::array::from_fn(|x| f(u, x))).collect()
    });
    let a = g.resize(32, 32, Filter::Lanczos);
    let mut co = vec![];
    for row in DCT.iter() {
        let line: Vec<f64> = (0..32)
            .map(|x| (0..32).map(|y| row[y] * a.d[y * 32 + x] as f64).sum())
            .collect();
        co.extend(
            DCT.iter()
                .map(|c| c.iter().zip(&line).map(|(c, v)| c * v).sum::<f64>()),
        );
    }
    let mut s = co[1..].to_vec();
    s.sort_by(f64::total_cmp);
    let dct = co.iter().fold(0, |k, v| k << 1 | (*v > s[31]) as u64);
    let d = g.resize(17, 16, Filter::Lanczos);
    let mut grad = [0u64; 4];
    for i in 0..256 {
        let at = i / 16 * 17 + i % 16;
        grad[i / 64] |= ((d.d[at] > d.d[at + 1]) as u64) << (i % 64);
    }
    Hash {
        dct,
        grad,
        aspect: g.w as f64 / g.h as f64,
    }
}

fn looks_alike(a: &Hash, b: &Hash) -> bool {
    (a.aspect / b.aspect - 1.0).abs() <= NEAR_ASPECT
        && (a.dct ^ b.dct).count_ones() <= NEAR_PH_MAX
        && a.grad
            .iter()
            .zip(&b.grad)
            .map(|(x, y)| (x ^ y).count_ones())
            .sum::<u32>()
            <= NEAR_DH_MAX
}

/// The hashes (None if unreadable or nearly blank: those would all look alike) and the pixels inside any frame.
fn hashes(path: &Path, m: &Meta) -> (Option<Hashes>, Option<u64>) {
    if m.full_pixels() == 0 {
        return (None, None);
    }
    let Some((g, kept)) = trimmed(path, 128, m.orientation, false) else {
        return (None, None);
    };
    let inner = (kept < 1.0).then(|| (m.full_pixels() as f64 * kept) as u64);
    let s = g.resize(32, 32, Filter::Lanczos);
    if std_dev(s.d.iter().map(|v| *v as f64)) < 6.0 {
        return (None, inner);
    }
    let mut out = vec![hash(&g)];
    out.extend(Turn::ALL.map(|t| hash(&g.turn(t))));
    (Some(out), inner)
}

// ---------------------------------------------------------------- comparing two pictures

fn std_dev(v: impl Iterator<Item = f64> + Clone) -> f64 {
    let (n, sum) = v.clone().fold((0.0, 0.0), |(n, s), x| (n + 1.0, s + x));
    let mean = sum / n;
    (v.map(|x| (x - mean) * (x - mean)).sum::<f64>() / n).sqrt()
}

/// The biggest difference in any small block. Each pixel only needs a match within one pixel of the same spot, so
/// resizing and re-encoding barely register, while different text, faces or captions stand out.
fn block_diff(a: &Img, b: &Img) -> u8 {
    let (a, b) = (&a.gray(), &b.gray());
    let miss = |x: &Img, y: &Img| {
        zip(
            &zip(x, &y.max3(), u8::saturating_sub),
            &zip(&y.min3(), x, u8::saturating_sub),
            u8::max,
        )
    };
    let d = zip(&miss(a, b), &miss(b, a), u8::max);
    d.resize(24, 24, Filter::Box).d.into_iter().max().unwrap()
}

fn correlation(x: &[f64], y: &[f64]) -> f64 {
    let (sx, sy) = (std_dev(x.iter().copied()), std_dev(y.iter().copied()));
    if sx.max(sy) < 4.0 {
        return 1.0; // plain in both
    }
    if sx.min(sy) < 1.5 {
        return -1.0; // detail in one, plain in the other
    }
    let n = x.len() as f64;
    let (mx, my) = (x.iter().sum::<f64>() / n, y.iter().sum::<f64>() / n);
    x.iter()
        .zip(y)
        .map(|(a, b)| (a - mx) * (b - my))
        .sum::<f64>()
        / n
        / (sx * sy)
}

/// The 8x8 blocks (0-575) of two 192x192 colour pictures that don't share the same shapes. Brightness, contrast and
/// colour edits keep every block's shapes; a moved subject, a caption or a different photo doesn't.
fn edited_blocks(a: &Img, b: &Img) -> Vec<usize> {
    let block = |i: usize| {
        (0..64).map(move |k| ((i / GRID * 8 + k / 8) * PIXEL_SIZE + i % GRID * 8 + k % 8) * 3)
    };
    let lum = |g: &Img, i: usize| -> Vec<f64> {
        block(i)
            .map(|p| g.d[p] as f64 * 0.299 + g.d[p + 1] as f64 * 0.587 + g.d[p + 2] as f64 * 0.114)
            .collect()
    };
    let clipped = |v: u8| v >= 245 || v <= 8;
    (0..GRID * GRID)
        .filter(|&i| {
            if correlation(&lum(a, i), &lum(b, i)) >= 0.6 {
                return false;
            }
            !(0..3).any(|c| {
                // Leave out pixels the edit pushed to pure white or black in only one copy.
                let (x, y): (Vec<f64>, Vec<f64>) = block(i)
                    .map(|p| (a.d[p + c], b.d[p + c]))
                    .filter(|(x, y)| clipped(*x) == clipped(*y))
                    .map(|(x, y)| (x as f64, y as f64))
                    .unzip();
                x.len() >= 16 && correlation(&x, &y) >= 0.6
            })
        })
        .collect()
}

/// Differences that look like a username or watermark added to one copy: one small patch near an edge, plus at most
/// EDIT_BAD_MAX stray blocks. A caption across the width, a sticker in the middle or a moved subject doesn't fit.
fn watermark_only(bad: &[usize]) -> bool {
    if bad.is_empty() || bad.len() > MARK_MAX + EDIT_BAD_MAX {
        return false;
    }
    let near_edge: Vec<(usize, usize)> = bad
        .iter()
        .map(|i| (i / GRID, i % GRID))
        .filter(|(r, c)| *[*r, *c, GRID - 1 - r, GRID - 1 - c].iter().min().unwrap() < MARK_EDGE)
        .collect();
    [(MARK_SHORT, MARK_LONG), (MARK_LONG, MARK_SHORT)]
        .iter()
        .any(|(tall, wide)| {
            (0..=GRID - tall).any(|r0| {
                (0..=GRID - wide).any(|c0| {
                    let n = near_edge
                        .iter()
                        .filter(|(r, c)| (r0..r0 + tall).contains(r) && (c0..c0 + wide).contains(c))
                        .count();
                    n <= MARK_MAX && bad.len() - n <= EDIT_BAD_MAX
                })
            })
        })
}

/// Off the outermost ring, where a pixel of difference in how each copy was cut shows as a strip of mismatches.
fn inner(bad: Vec<usize>) -> Vec<usize> {
    let ok = 1..GRID - 1;
    bad.into_iter()
        .filter(|i| ok.contains(&(i / GRID)) && ok.contains(&(i % GRID)))
        .collect()
}

fn small_edit(bad: &[usize]) -> bool {
    bad.len() <= EDIT_BAD_MAX || watermark_only(bad)
}

/// `src` with each colour channel remapped so its values are spread like `like`'s.
fn colours_like(src: &Img, like: &Img) -> Img {
    let n = src.w * src.h;
    let mut out = src.clone();
    for c in 0..3 {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|i| src.d[i * 3 + c]);
        let mut target: Vec<u8> = (0..n).map(|i| like.d[i * 3 + c]).collect();
        target.sort_unstable();
        for (i, v) in order.into_iter().zip(target) {
            out.d[i * 3 + c] = v;
        }
    }
    out
}

/// Lined-up pictures that differ only in grain (one denoised or sharpened).
fn grain_only(a: &Img, b: &Img) -> bool {
    let (a, b) = (a.gaussian_blur(2.0), b.gaussian_blur(2.0));
    if inner(edited_blocks(&a, &b)).len() > GRAIN_BAD_MAX {
        return false;
    }
    let (a, b) = (colours_like(&a, &b).gray(), b.gray());
    inner((0..GRID * GRID).collect()).into_iter().all(|i| {
        let (r, c) = (i / GRID * 8, i % GRID * 8);
        let sum: u32 = (0..64)
            .map(|k| (r + k / 8) * PIXEL_SIZE + c + k % 8)
            .map(|p| a.d[p].abs_diff(b.d[p]) as u32)
            .sum();
        sum as f64 / 64.0 <= GRAIN_DIFF_MAX
    })
}

type Found = Option<(u8, Hows)>;

fn cut(g: &Img, b: &Rect) -> Option<Img> {
    let f = |v: f64, n: usize| (v * n as f64).round_ties_even().clamp(0.0, n as f64) as usize;
    let (x0, y0, x1, y1) = (f(b[0], g.w), f(b[1], g.h), f(b[2], g.w), f(b[3], g.h));
    (x1 > x0 && y1 > y0).then(|| g.crop(x0, y0, x1, y1))
}

/// Do the region `box_a` of photo a and `box_b` of photo b show the same picture? Covers crops (box_a the whole of a)
/// and copies that each cut a slightly different area.
fn compare_region(
    pa: &Path,
    ma: &Meta,
    box_a: &Rect,
    pb: &Path,
    mb: &Meta,
    box_b: &Rect,
    strong: bool,
) -> Found {
    // Loaded big enough that the region still has about twice PIXEL_SIZE pixels of detail.
    let side = |b: &Rect| {
        let s = (b[2] - b[0]).min(b[3] - b[1]).max(0.01);
        ((PIXEL_SIZE * 2) as f64 / s).round_ties_even().min(6000.0) as usize
    };
    let a = cut(
        &decode::photo(pa, Some(side(box_a) * 2), ma.orientation, true)?,
        box_a,
    )?;
    let b = decode::photo(pb, Some(side(box_b) * 2), mb.orientation, true)?;
    let b = cut(&b, &cropmatch::refine(&a.gray(), &b.gray(), box_b))?;
    // A small crop has little detail of its own: compare at half its size at most, so grain and JPEG noise (which a
    // big photo averages away when shrunk) don't count.
    let n = (a.w.min(a.h).min(b.w).min(b.h) / 2).min(PIXEL_SIZE).max(48);
    let fit = |g: Img| {
        g.resize(n, n, Filter::Box)
            .resize(PIXEL_SIZE, PIXEL_SIZE, Filter::Bilinear)
    };
    let (a, b) = (fit(a), fit(b));
    let diff = block_diff(&a, &b);
    if diff <= PIXEL_MAX {
        return Some((diff, Hows::new()));
    }
    // Brightness or colour edited. A small crop, blurred up to size, would pass the shape check by chance, so it gets
    // the region's colours and must then line up nearly as closely as an unedited one.
    if n == PIXEL_SIZE
        && (small_edit(&inner(edited_blocks(&a, &b))) || strong && grain_only(&a, &b))
    {
        return Some((diff, [Edited].into()));
    }
    let diff = block_diff(&colours_like(&a, &b), &b);
    (diff <= CROP_EDIT_MAX).then(|| (diff, [Edited].into()))
}

/// Shrink both to the same size (p1 turned by `turn`) and compare block by block, then with brightness evened out.
fn compare_photos(p1: &Path, m1: &Meta, p2: &Path, m2: &Meta, turn: Option<Turn>) -> Found {
    let (mut a, kept1) = trimmed(p1, PIXEL_SIZE, m1.orientation, true)?;
    let (b, kept2) = trimmed(p2, PIXEL_SIZE, m2.orientation, true)?;
    if let Some(t) = turn {
        a = a.turn(t);
    }
    let a = a.resize(PIXEL_SIZE, PIXEL_SIZE, Filter::Box);
    let b = b.resize(PIXEL_SIZE, PIXEL_SIZE, Filter::Box);
    let mut how: Hows = match turn {
        None => [].into(),
        Some(Turn::FlipLeftRight) => [Mirrored].into(),
        Some(Turn::Rotate90 | Turn::Rotate180 | Turn::Rotate270) => [Rotated].into(),
        Some(_) => [Rotated, Mirrored].into(),
    };
    let diff = block_diff(&a, &b);
    if diff > PIXEL_MAX {
        if !small_edit(&edited_blocks(&a, &b)) {
            return None;
        }
        how.insert(Edited);
    }
    if (kept1 < 1.0) != (kept2 < 1.0) || (kept1 - kept2).abs() > 0.03 {
        how.insert(Borders);
    }
    if m1.full_pixels() != m2.full_pixels() {
        how.insert(Resaved);
    }
    if how.is_empty() {
        // Compared as stored, so one saved sideways with a "turn me" flag counts as re-saved.
        let same = decode::photo(p1, None, 1, true)? == decode::photo(p2, None, 1, true)?;
        how.insert(if same { SamePixels } else { Resaved });
    }
    Some((diff, how))
}

// ---------------------------------------------------------------- finding them

/// Sets of matching pictures, with the worst difference inside each and how its copies differ.
#[derive(Default)]
struct Sets {
    of: Union,
    seen: HashMap<usize, (u8, Hows)>,
}

impl Sets {
    fn join(&mut self, a: usize, b: usize, r: (u8, Hows)) {
        let (ra, rb) = (self.of.find(a), self.of.find(b));
        let mut e = self.seen.remove(&ra).unwrap_or_default();
        if ra != rb {
            let f = self.seen.remove(&rb).unwrap_or_default();
            e = (e.0.max(f.0), &e.1 | &f.1);
        }
        self.of.join(ra, rb);
        self.seen.insert(rb, (e.0.max(r.0), &e.1 | &r.1));
    }
}

/// What lining up one pair of photos found.
enum Crop {
    /// (result, is a / b wholly inside the other, share of a / b that both show)
    Aligned((u8, Hows), bool, bool, f64, f64),
    /// By template, with a (true) or b as the small one: (result, share of the big one it shows)
    Placed(bool, Option<((u8, Hows), f64)>),
    No,
}

pub struct SimilarPhotos {
    pub files: Vec<usize>,
    pub diff: u8,
    pub how: String,
    pub pile: Pile,
}

/// Groups of look-alike photos among `images` (indexes into `files` and `meta`). Also fills in what the pictures show
/// (meta's picture_pixels and shown).
pub fn find_similar(
    images: &[usize],
    files: &Places,
    names: &[String],
    meta: &mut [Meta],
    progress: Progress,
    cache: Option<&Cache>,
) -> Vec<SimilarPhotos> {
    let found = par_progress(progress, "Fingerprinting photos", images, |&i| {
        if let Some(v) =
            cache.and_then(|c| c.get_json::<(Option<Hashes>, Option<u64>)>(&files[i], "rs-photo1"))
        {
            return v;
        }
        let v = hashes(&files[i], &meta[i]);
        if let Some(c) = cache {
            c.put_json(&files[i], "rs-photo1", &v);
        }
        v
    });
    let mut feats: Vec<(usize, Hashes)> = vec![];
    for (&i, (h, inner)) in images.iter().zip(found) {
        if inner.is_some() {
            meta[i].picture_pixels = inner;
        }
        if let Some(h) = h {
            feats.push((i, h));
        }
    }

    // Two hashes at most 10 bits apart must agree exactly on at least one of 11 chunks. Every photo is filed as it is;
    // each is then looked up turned every way, so a turned copy finds its original.
    let chunk = |h: u64, c: usize| match c {
        9 => (h >> 54) & 31,
        10 => (h >> 59) & 31,
        c => (h >> (c * 6)) & 63,
    };
    let mut filed: Vec<Vec<usize>> = vec![vec![]; 11 * 64];
    for (n, (_, h)) in feats.iter().enumerate() {
        for c in 0..11 {
            filed[c * 64 + chunk(h[0].dct, c) as usize].push(n);
        }
    }
    let hits: Vec<Vec<(usize, usize)>> = feats
        .par_iter()
        .enumerate()
        .map(|(a, (_, h))| {
            let mut out = vec![];
            for (t, ha) in h.iter().enumerate() {
                let mut near: Vec<usize> = (0..11)
                    .flat_map(|c| &filed[c * 64 + chunk(ha.dct, c) as usize])
                    .copied()
                    .filter(|b| *b != a)
                    .collect();
                near.sort_unstable();
                near.dedup();
                out.extend(
                    near.into_iter()
                        .filter(|b| looks_alike(ha, &feats[*b].1[0]))
                        .map(|b| (t, b)),
                );
            }
            out
        })
        .collect();
    let ordered = |a: usize, b: usize| if names[a] < names[b] { (a, b) } else { (b, a) };
    let mut pairs: HashMap<(usize, usize), Option<Turn>> = HashMap::new(); // how to turn a to match b; "as is" wins
    for (n, hits) in hits.into_iter().enumerate() {
        let a = feats[n].0;
        for (t, b) in hits {
            let b = feats[b].0;
            if t == 0 {
                pairs.insert(ordered(a, b), None);
            } else if !pairs.contains_key(&(a, b)) && !pairs.contains_key(&(b, a)) {
                pairs.insert((a, b), Some(Turn::ALL[t - 1]));
            }
        }
    }
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_by_key(|((a, b), _)| (&names[*a], &names[*b]));
    let results = par_progress(
        progress,
        "Checking look-alike photos",
        &pairs,
        |&((a, b), turn)| compare_photos(&files[a], &meta[a], &files[b], &meta[b], turn),
    );
    let mut sets = Sets::default();
    for (((a, b), _), r) in pairs.into_iter().zip(results) {
        if let Some(r) = r {
            sets.join(a, b, r);
        }
    }

    // Crops: one picture cut out of another never matches as a whole, so line photos up by their ORB points.
    let points: Vec<Option<Points>> =
        par_progress(progress, "Looking for cropped photos", &feats, |(i, _)| {
            if let Some(v) = cache.and_then(|c| c.get_points(&files[*i], "rs-orb1")) {
                return v.into_iter().next();
            }
            let p = decode::photo(
                &files[*i],
                Some(cropmatch::SIDE * 2),
                meta[*i].orientation,
                false,
            )
            .and_then(|g| cropmatch::features(&g));
            if let Some(c) = cache {
                c.put_points(&files[*i], "rs-orb1", p.as_slice());
            }
            p
        });
    let with: Vec<usize> = (0..feats.len()).filter(|n| points[*n].is_some()).collect();
    let orb: HashMap<usize, &Points> = with
        .iter()
        .map(|n| (feats[*n].0, points[*n].as_ref().unwrap()))
        .collect();
    let listed: Vec<Vec<&Points>> = with
        .iter()
        .map(|n| vec![points[*n].as_ref().unwrap()])
        .collect();

    // Photos taken at the same moment (within 2 s) also get the slower template search, which finds crops of any size:
    // gallery apps and editors keep the date taken when they crop.
    let mut timed: Vec<(f64, usize)> = feats
        .iter()
        .filter_map(|(i, _)| Some((meta[*i].taken?, *i)))
        .collect();
    timed.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| names[a.1].cmp(&names[b.1]))
    });
    let mut same_time = HashSet::new();
    for (n, (t, a)) in timed.iter().enumerate() {
        let near: Vec<_> = timed[n + 1..]
            .iter()
            .take(SAME_MOMENT_MAX)
            .filter(|(t2, _)| t2 - t <= 2.0)
            .collect();
        // Dozens at one moment is a bulk import that reset dates, not a shoot.
        if near.len() < SAME_MOMENT_MAX {
            same_time.extend(near.into_iter().map(|(_, b)| ordered(*a, *b)));
        }
    }
    let tick = |done| progress("Comparing photo details", done, listed.len());
    let mut cands: HashSet<(usize, usize)> = cropmatch::candidates(&listed, &tick)
        .into_iter()
        .map(|(a, b)| ordered(feats[with[a]].0, feats[with[b]].0))
        .collect();
    cands.extend(&same_time);
    let mut cands: Vec<_> = cands
        .into_iter()
        .filter(|(a, b)| sets.of.find(*a) != sets.of.find(*b))
        .collect();
    cands.sort_by_key(|(a, b)| (&names[*a], &names[*b]));

    let check = |a: usize, b: usize, meta: &[Meta]| -> Crop {
        if let (Some(pa), Some(pb)) = (orb.get(&a), orb.get(&b)) {
            if let Some((t, n)) = cropmatch::align(pa, pb) {
                if let Some((box_a, box_b)) = cropmatch::overlap(&t, pa.size, pb.size) {
                    let (sa, sb) = (cropmatch::share(&box_a), cropmatch::share(&box_b));
                    let (ia, ib) = (sa >= 0.97, sb >= 0.97);
                    // Most of both pictures, or one inside the other: overlapping halves of a panorama share far less.
                    if (ia || ib || sa.min(sb) >= OVERLAP_MIN) && sa.min(sb) >= cropmatch::CROP_MIN
                    {
                        let strong = n >= STRONG_INLIERS;
                        if let Some(r) = compare_region(
                            &files[a], &meta[a], &box_a, &files[b], &meta[b], &box_b, strong,
                        ) {
                            return Crop::Aligned(r, ia, ib, sa, sb);
                        }
                    }
                }
            }
        }
        if !same_time.contains(&(a, b)) {
            return Crop::No;
        }
        let a_small = meta[a].pixels() <= meta[b].pixels();
        let (s, g) = if a_small { (a, b) } else { (b, a) };
        let r = (|| {
            let small = decode::photo(&files[s], Some(1200), meta[s].orientation, false)?;
            let big = decode::photo(
                &files[g],
                Some(cropmatch::TEMPLATE_SIDE * 2),
                meta[g].orientation,
                false,
            )?;
            let at = cropmatch::place_by_template(&small, &big)?;
            let whole = [0.0, 0.0, 1.0, 1.0];
            let (d, mut how) =
                compare_region(&files[s], &meta[s], &whole, &files[g], &meta[g], &at, false)?;
            how.insert(Cropped);
            Some(((d, how), cropmatch::share(&at)))
        })();
        Crop::Placed(a_small, r)
    };
    // Checked a batch at a time on all cores, then applied in order. Pairs an earlier match already joined are skipped.
    let total = cands.len();
    let batch = rayon::current_num_threads() * 2;
    for (n, some) in cands.chunks(batch).enumerate() {
        progress("Checking cropped photos", (n * batch + 1).min(total), total);
        let todo: Vec<_> = some
            .iter()
            .copied()
            .filter(|(a, b)| sets.of.find(*a) != sets.of.find(*b))
            .collect();
        let done: Vec<Crop> = todo.par_iter().map(|(a, b)| check(*a, *b, meta)).collect();
        for ((a, b), mut r) in todo.into_iter().zip(done) {
            if sets.of.find(a) == sets.of.find(b) {
                continue;
            }
            // A match applied just now can change which of the two shows more.
            if matches!(r, Crop::Placed(was, _) if was != (meta[a].pixels() <= meta[b].pixels())) {
                r = check(a, b, meta);
            }
            let mut shows = |small: usize, big: usize, share: f64| {
                let px = (meta[big].pixels() as f64 * share) as u64;
                meta[small].shown = Some(meta[small].shown.map_or(px, |s| s.min(px)));
            };
            match r {
                Crop::Aligned((d, mut how), ia, ib, sa, sb) => {
                    // Same framing, lined up: resized or re-saved. Otherwise at least one copy was cut.
                    how.insert(if ia && ib { Resaved } else { Cropped });
                    if ia != ib {
                        if ia {
                            shows(a, b, sb)
                        } else {
                            shows(b, a, sa)
                        }
                    }
                    sets.join(a, b, (d, how));
                }
                Crop::Placed(a_small, Some((r, share))) => {
                    let (s, g) = if a_small { (a, b) } else { (b, a) };
                    shows(s, g, share);
                    sets.join(s, g, r);
                }
                _ => {}
            }
        }
    }
    let ids: Vec<usize> = feats.iter().map(|f| f.0).collect();
    sets.of
        .groups(&ids)
        .into_iter()
        .map(|(root, files)| {
            let (diff, how) = sets.seen.get(&root).cloned().unwrap_or_default();
            SimilarPhotos {
                files,
                diff,
                how: label(&how),
                pile: pile(&how),
            }
        })
        .collect()
}
