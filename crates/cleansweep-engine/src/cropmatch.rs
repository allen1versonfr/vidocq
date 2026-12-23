//! Cropped copies: one picture cut out of another, then maybe resized or re-saved. Photos sharing many ORB points are
//! lined up, and the area both show is then compared like any look-alike (photos.rs).

use crate::cv::{self, Mat, Points, Searcher, Similarity};
use crate::pil::Img;
use rayon::prelude::*;
use std::collections::HashMap;

pub const SIDE: usize = 640;
const FEATURES: usize = 400;
/// Descriptor bits sampled by each lookup table: points agreeing on all 18, in any table, are a hint.
const LSH: [[usize; 18]; 6] = [
    [
        225, 150, 189, 218, 70, 204, 33, 229, 208, 74, 255, 13, 217, 126, 140, 1, 55, 164,
    ],
    [
        131, 207, 152, 212, 35, 189, 28, 168, 82, 240, 149, 52, 113, 248, 11, 9, 112, 39,
    ],
    [
        89, 129, 239, 47, 216, 38, 221, 163, 118, 204, 0, 173, 48, 151, 66, 210, 132, 242,
    ],
    [
        158, 36, 78, 250, 154, 201, 114, 111, 14, 98, 144, 55, 245, 93, 149, 94, 99, 143,
    ],
    [
        120, 229, 131, 211, 162, 145, 238, 72, 161, 1, 22, 153, 121, 210, 244, 32, 3, 213,
    ],
    [
        116, 51, 81, 9, 216, 99, 238, 113, 120, 140, 58, 235, 190, 14, 191, 174, 137, 89,
    ],
];
const GROUP_MAX: usize = 40; // a key shared by more photos than this is a plain texture, not evidence
const MIN_VOTES: u32 = 6;
const MIN_INLIERS: usize = 25;
const MAX_TURN: f64 = 0.03; // radians: a crop isn't rotated
pub const CROP_MIN: f64 = 0.01; // share of the bigger photo the crop covers
const CROP_MAX: f64 = 0.92; // above this it's the whole picture

/// (x0, y0, x1, y1), each 0-1 across the picture.
pub type Rect = [f64; 4];

pub fn share(b: &Rect) -> f64 {
    (b[2] - b[0]) * (b[3] - b[1])
}

fn round(v: f64) -> usize {
    v.round_ties_even().max(0.0) as usize
}

/// ORB points, searched at about SIDE pixels. A tiny picture is enlarged first: it has too few corners as it is.
pub fn features(g: &Img) -> Option<Points> {
    let long = g.w.max(g.h) as f64;
    let k = if long > SIDE as f64 {
        SIDE as f64 / long
    } else {
        (480.0 / long).max(1.0)
    };
    let (w, h) = (round(g.w as f64 * k).max(1), round(g.h as f64 * k).max(1));
    let p = if k < 1.0 {
        cv::orb(&cv::resize_area_u8(g, w, h), FEATURES, 10)
    } else if k > 1.0 {
        cv::orb(&cv::resize_cubic_u8(g, w, h), FEATURES, 10)
    } else {
        cv::orb(g, FEATURES, 10)
    };
    (p.pts.len() >= MIN_INLIERS).then_some(p)
}

/// Pairs (by index, lower first) sharing enough ORB points to be worth lining up. Each item is one photo's points.
pub fn candidates(items: &[Vec<&Points>]) -> Vec<(usize, usize)> {
    let mut votes: HashMap<(u32, u32), u32> = HashMap::new();
    for bits in LSH {
        let mut keys: Vec<(u32, u32)> = vec![];
        for (i, sets) in items.iter().enumerate() {
            for d in sets.iter().flat_map(|p| &p.des) {
                let key = bits
                    .iter()
                    .enumerate()
                    .fold(0, |k, (j, b)| k | (((d[b / 8] >> (b % 8)) & 1) as u32) << j);
                keys.push((key, i as u32));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        for g in keys.chunk_by(|a, b| a.0 == b.0) {
            if g.len() < 2 || g.len() > GROUP_MAX {
                continue;
            }
            for (n, a) in g.iter().enumerate() {
                for b in &g[n + 1..] {
                    *votes.entry((a.1, b.1)).or_default() += 1;
                }
            }
        }
    }
    let mut out: Vec<_> = votes
        .into_iter()
        .filter(|v| v.1 >= MIN_VOTES)
        .map(|((a, b), _)| (a as usize, b as usize))
        .collect();
    out.sort_unstable();
    out
}

/// How photo a lines up on photo b: (transform between their searched sizes, points that agree), or None if they
/// don't line up as a scaled, shifted, unrotated copy.
pub fn align(a: &Points, b: &Points) -> Option<(Similarity, usize)> {
    let good = cv::good_matches(a, b);
    if good.len() < MIN_INLIERS {
        return None;
    }
    let (t, n) = cv::estimate_similarity(&good, 4.0)?;
    (n >= MIN_INLIERS && t.angle().abs() <= MAX_TURN && t.scale() > 0.0).then_some((t, n))
}

/// The part of the picture both photos show: (box in a, box in b).
pub fn overlap(t: &Similarity, a: (usize, usize), b: (usize, usize)) -> Option<(Rect, Rect)> {
    let (aw, ah, bw, bh) = (a.0 as f64, a.1 as f64, b.0 as f64, b.1 as f64);
    let (p, q) = (t.apply(0.0, 0.0), t.apply(aw, ah));
    let (x0, y0, x1, y1) = (p.0.max(0.0), p.1.max(0.0), q.0.min(bw), q.1.min(bh));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let inv = t.inverse();
    let (p, q) = (inv.apply(x0, y0), inv.apply(x1, y1));
    let box_a = [
        (p.0 / aw).max(0.0),
        (p.1 / ah).max(0.0),
        (q.0 / aw).min(1.0),
        (q.1 / ah).min(1.0),
    ];
    Some((box_a, [x0 / bw, y0 / bh, x1 / bw, y1 / bh]))
}

/// Where one picture sits inside the other: (is `a` the small one?, box in the big one).
pub fn place(a: &Points, b: &Points) -> Option<(bool, Rect)> {
    let (t, _) = align(a, b)?;
    for (a_small, t, s, big) in [
        (true, t, a.size, b.size),
        (false, t.inverse(), b.size, a.size),
    ] {
        let (bw, bh) = (big.0 as f64, big.1 as f64);
        let ((x0, y0), (x1, y1)) = (t.apply(0.0, 0.0), t.apply(s.0 as f64, s.1 as f64));
        let inside = x0 >= -0.02 * bw && y0 >= -0.02 * bh && x1 <= 1.02 * bw && y1 <= 1.02 * bh;
        let part = (x1 - x0) * (y1 - y0) / (bw * bh);
        if inside && (CROP_MIN..=CROP_MAX).contains(&part) {
            return Some((
                a_small,
                [
                    (x0 / bw).max(0.0),
                    (y0 / bh).max(0.0),
                    (x1 / bw).min(1.0),
                    (y1 / bh).min(1.0),
                ],
            ));
        }
    }
    None
}

pub const TEMPLATE_SIDE: usize = 1000;
const TEMPLATE_MIN: f64 = 0.85; // correlation needed where the crop fits

/// `s` shrunk to each width share in `fracs` and slid over `b`: (score, width share, box), best first. None for a
/// plain template (sky, a wall), which fits anywhere.
fn fit(b: &Mat, s: &Mat, fracs: &[f64]) -> Option<Vec<(f64, f64, Rect)>> {
    let (bw, bh) = (b.w as f64, b.h as f64);
    let search = Searcher::new(b);
    let tried: Vec<Option<Option<(f64, f64, Rect)>>> = fracs
        .par_iter()
        .map(|frac| {
            let tw = round(bw * frac);
            let th = round(tw as f64 * s.h as f64 / s.w as f64);
            let part = (tw * th) as f64 / (bw * bh);
            if th > b.h || tw > b.w || th < 10 || tw < 10 || !(CROP_MIN..=CROP_MAX).contains(&part)
            {
                return Some(None);
            }
            let t = cv::resize_area(s, tw, th);
            if t.std() < 8.0 {
                return None;
            }
            let (score, x, y) = search.best(&t);
            Some(Some((
                score,
                *frac,
                [
                    x as f64 / bw,
                    y as f64 / bh,
                    (x + tw) as f64 / bw,
                    (y + th) as f64 / bh,
                ],
            )))
        })
        .collect();
    let mut out: Vec<_> = tried
        .into_iter()
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)));
    Some(out)
}

fn shrink(m: &Mat, side: usize) -> Mat {
    let k = side as f64 / m.w.max(m.h) as f64;
    if k < 1.0 {
        cv::resize_area(
            m,
            round(m.w as f64 * k).max(1),
            round(m.h as f64 * k).max(1),
        )
    } else {
        m.clone()
    }
}

/// Slide `small` over `big` at a range of sizes: finds crops too small to line up by their points. Too slow for every
/// pair of photos, so it's only used on photos taken at the same moment.
pub fn place_by_template(small: &Img, big: &Img) -> Option<Rect> {
    let (s, b): (Mat, Mat) = (small.into(), big.into());
    let ratio = (0.96f64 / 0.08).powf(1.0 / 29.0);
    let rough: Vec<f64> = (0..30).map(|i| 0.08 * ratio.powi(i)).collect();
    let rough = fit(&shrink(&b, TEMPLATE_SIDE / 2), &s, &rough)?;
    if rough.first()?.0 < TEMPLATE_MIN - 0.15 {
        return None;
    }
    let mut fine: Vec<f64> = rough
        .iter()
        .take(2)
        .flat_map(|r| [0.96, 0.98, 1.0, 1.02, 1.04].map(|k| r.1 * k))
        .collect();
    fine.sort_by(f64::total_cmp);
    fine.dedup();
    let fine = fit(&shrink(&b, TEMPLATE_SIDE), &s, &fine)?;
    let best = fine.first()?;
    (best.0 >= TEMPLATE_MIN).then_some(best.2)
}

/// Re-fit `small` around `rect` in `big` in half-percent steps, so the pixel check lines up to the pixel.
pub fn refine(small: &Img, big: &Img, rect: &Rect) -> Rect {
    let (s, b): (Mat, Mat) = (small.into(), big.into());
    let (bw, bh) = (b.w as f64, b.h as f64);
    let (x0, y0, x1, y1) = (rect[0] * bw, rect[1] * bh, rect[2] * bw, rect[3] * bh);
    let m = (0.06 * (x1 - x0)) as i64 + 6;
    let (rx, ry) = (
        (x0 as i64 - m).max(0) as usize,
        (y0 as i64 - m).max(0) as usize,
    );
    let region = b.crop(
        rx,
        ry,
        (x1 as i64 + m).min(b.w as i64) as usize,
        (y1 as i64 + m).min(b.h as i64) as usize,
    );
    let search = Searcher::new(&region);
    let tried: Vec<Option<(f64, Rect)>> = (0..13)
        .into_par_iter()
        .map(|i| {
            let tw = round((x1 - x0) * (0.97 + 0.005 * i as f64));
            let th = round(tw as f64 * s.h as f64 / s.w as f64);
            if tw < 10 || th < 10 || tw > region.w || th > region.h {
                return None;
            }
            let t = if tw < s.w {
                cv::resize_area(&s, tw, th)
            } else {
                cv::resize_cubic(&s, tw, th)
            };
            let (score, x, y) = search.best(&t);
            let (x, y) = (rx + x, ry + y);
            Some((
                score,
                [
                    x as f64 / bw,
                    y as f64 / bh,
                    (x + tw) as f64 / bw,
                    (y + th) as f64 / bh,
                ],
            ))
        })
        .collect();
    // The first of the best scores, as when trying them one by one.
    tried
        .into_iter()
        .flatten()
        .fold((-2.0, *rect), |a, b| if b.0 > a.0 { b } else { a })
        .1
}
