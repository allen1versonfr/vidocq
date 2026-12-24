//! The few OpenCV operations CleanSweep relies on, written to give OpenCV's results: resizing, ORB points, point
//! matching and template search. ORB's sampling pattern (orb_pattern.rs) is OpenCV's own (Apache 2.0).

use crate::orb_pattern::PATTERN;
use crate::pil::Img;
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use rustfft::Fft;
use std::sync::Arc;

/// A single-channel float picture.
#[derive(Clone)]
pub struct Mat {
    pub w: usize,
    pub h: usize,
    pub d: Vec<f32>,
}

impl From<&Img> for Mat {
    fn from(g: &Img) -> Mat {
        assert_eq!(g.c, 1);
        Mat {
            w: g.w,
            h: g.h,
            d: g.d.iter().map(|v| *v as f32).collect(),
        }
    }
}

impl Mat {
    pub fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Mat {
        let mut d = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            d.extend_from_slice(&self.d[y * self.w + x0..y * self.w + x1]);
        }
        Mat {
            w: x1 - x0,
            h: y1 - y0,
            d,
        }
    }
    pub fn std(&self) -> f64 {
        let n = self.d.len() as f64;
        let m = self.d.iter().map(|v| *v as f64).sum::<f64>() / n;
        (self.d.iter().map(|v| (*v as f64 - m).powi(2)).sum::<f64>() / n).sqrt()
    }
    fn to_u8(&self) -> Img {
        Img::new(
            self.w,
            self.h,
            1,
            self.d
                .iter()
                .map(|v| v.round_ties_even().clamp(0.0, 255.0) as u8)
                .collect(),
        )
    }
}

/// For each output pixel: (first input pixel, weights).
type Taps = Vec<(Vec<usize>, Vec<f32>)>;

fn area_taps(from: usize, to: usize) -> Taps {
    let scale = from as f64 / to as f64;
    (0..to)
        .map(|i| {
            let (a, b) = (i as f64 * scale, i as f64 * scale + scale);
            let cell = scale.min(from as f64 - a);
            let hi = (b.floor() as usize).min(from - 1);
            let lo = (a.ceil() as usize).min(hi);
            let (mut idx, mut k) = (vec![], vec![]);
            if lo as f64 - a > 1e-3 {
                idx.push(lo - 1);
                k.push(((lo as f64 - a) / cell) as f32);
            }
            for x in lo..hi {
                idx.push(x);
                k.push((1.0 / cell) as f32);
            }
            if b - hi as f64 > 1e-3 {
                idx.push(hi);
                k.push(((b - hi as f64).min(1.0).min(cell) / cell) as f32);
            }
            (idx, k)
        })
        .collect()
}

fn cubic_taps(from: usize, to: usize) -> Taps {
    let scale = from as f64 / to as f64;
    let last = from as i64 - 1;
    (0..to)
        .map(|i| {
            let f = ((i as f64 + 0.5) * scale - 0.5) as f32;
            let s = f.floor();
            let x = f - s;
            const A: f32 = -0.75;
            let c0 = ((A * (x + 1.0) - 5.0 * A) * (x + 1.0) + 8.0 * A) * (x + 1.0) - 4.0 * A;
            let c1 = ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0;
            let c2 = ((A + 2.0) * (1.0 - x) - (A + 3.0)) * (1.0 - x) * (1.0 - x) + 1.0;
            let idx = (-1..3)
                .map(|o| (s as i64 + o).clamp(0, last) as usize)
                .collect();
            (idx, vec![c0, c1, c2, 1.0 - c0 - c1 - c2])
        })
        .collect()
}

fn apply(m: &Mat, tx: &Taps, ty: &Taps) -> Mat {
    let (w, h) = (tx.len(), ty.len());
    let mut rows = vec![0f32; w * m.h];
    for (src, dst) in m.d.chunks_exact(m.w).zip(rows.chunks_exact_mut(w)) {
        for (o, (idx, k)) in dst.iter_mut().zip(tx) {
            *o = idx.iter().zip(k).map(|(i, k)| src[*i] * k).sum();
        }
    }
    let mut d = vec![0f32; w * h];
    for (dst, (idx, k)) in d.chunks_exact_mut(w).zip(ty) {
        for (i, k) in idx.iter().zip(k) {
            for (o, s) in dst.iter_mut().zip(&rows[i * w..(i + 1) * w]) {
                *o += s * k;
            }
        }
    }
    Mat { w, h, d }
}

pub fn resize_area(m: &Mat, w: usize, h: usize) -> Mat {
    if w > m.w || h > m.h {
        return resize_cubic(m, w, h); // only pictures under 32 pixels get here
    }
    apply(m, &area_taps(m.w, w), &area_taps(m.h, h))
}

pub fn resize_cubic(m: &Mat, w: usize, h: usize) -> Mat {
    apply(m, &cubic_taps(m.w, w), &cubic_taps(m.h, h))
}

pub fn resize_area_u8(g: &Img, w: usize, h: usize) -> Img {
    if g.w == 2 * w && g.h == 2 * h {
        let mut d = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let i = 2 * y * g.w + 2 * x;
                d.push(
                    ((g.d[i] as u32
                        + g.d[i + 1] as u32
                        + g.d[i + g.w] as u32
                        + g.d[i + g.w + 1] as u32
                        + 2)
                        >> 2) as u8,
                );
            }
        }
        return Img::new(w, h, 1, d);
    }
    resize_area(&g.into(), w, h).to_u8()
}

pub fn resize_cubic_u8(g: &Img, w: usize, h: usize) -> Img {
    resize_cubic(&g.into(), w, h).to_u8()
}

/// INTER_LINEAR_EXACT, used between ORB's pyramid levels.
pub fn resize_linear_exact(g: &Img, w: usize, h: usize) -> Img {
    let taps = |from: usize, to: usize| -> Vec<(usize, usize, u32)> {
        let scale = from as f64 / to as f64;
        (0..to)
            .map(|i| {
                let f = (i as f64 + 0.5) * scale - 0.5;
                let s = f.floor();
                if s < 0.0 {
                    (0, 0, 0)
                } else if s as usize >= from - 1 {
                    (from - 1, from - 1, 0)
                } else {
                    (
                        s as usize,
                        s as usize + 1,
                        ((f - s) * 256.0).round_ties_even() as u32,
                    )
                }
            })
            .collect()
    };
    let tx = taps(g.w, w);
    let mut rows = vec![0u32; w * g.h];
    for (src, dst) in g.d.chunks_exact(g.w).zip(rows.chunks_exact_mut(w)) {
        for (o, (a, b, k)) in dst.iter_mut().zip(&tx) {
            *o = src[*a] as u32 * (256 - k) + src[*b] as u32 * k;
        }
    }
    let mut d = Vec::with_capacity(w * h);
    for (a, b, k) in taps(g.h, h) {
        for x in 0..w {
            d.push(((rows[a * w + x] * (256 - k) + rows[b * w + x] * k + (1 << 15)) >> 16) as u8);
        }
    }
    Img::new(w, h, 1, d)
}

// ---------------------------------------------------------------- ORB

#[derive(Clone, Debug, PartialEq)]
pub struct Points {
    pub pts: Vec<[f32; 2]>,
    pub des: Vec<[u8; 32]>,
    /// The size the picture was searched at.
    pub size: (usize, usize),
}

const EDGE: usize = 31;
const HALF: i32 = 15;
const LEVELS: usize = 8;

fn reflect(i: i64, n: i64) -> usize {
    let mut i = i;
    loop {
        if i < 0 {
            i = -i;
        } else if i >= n {
            i = 2 * n - 2 - i;
        } else {
            return i as usize;
        }
    }
}

/// The 7x7, sigma 2 blur OpenCV applies inside ORB, in floating point (its public GaussianBlur rounds differently).
fn blur7(g: &Img) -> Img {
    let raw: Vec<f64> = (-3..=3).map(|x| (-(x * x) as f64 / 8.0).exp()).collect();
    let sum: f64 = raw.iter().sum();
    let k: Vec<f32> = raw.iter().map(|v| (v / sum) as f32).collect();
    let (w, h) = (g.w, g.h);
    let mut rows = vec![0f32; w * h];
    let mut line = vec![0f32; w + 6];
    for y in 0..h {
        for (i, v) in line.iter_mut().enumerate() {
            *v = g.d[y * w + reflect(i as i64 - 3, w as i64)] as f32;
        }
        for x in 0..w {
            rows[y * w + x] = k.iter().zip(&line[x..x + 7]).map(|(k, v)| k * v).sum();
        }
    }
    let mut d = vec![0u8; w * h];
    let mut acc = vec![0f32; w];
    for y in 0..h {
        acc.fill(0.0);
        for (i, k) in k.iter().enumerate() {
            let r = reflect(y as i64 + i as i64 - 3, h as i64);
            for (a, s) in acc.iter_mut().zip(&rows[r * w..(r + 1) * w]) {
                *a += k * s;
            }
        }
        for x in 0..w {
            d[y * w + x] = acc[x].round_ties_even().clamp(0.0, 255.0) as u8;
        }
    }
    Img::new(w, h, 1, d)
}

/// FAST-9 corners with non-maximum suppression, at least `EDGE` pixels from the border.
fn fast(g: &Img, t: i32) -> Vec<(usize, usize, i32)> {
    const RING: [(i32, i32); 16] = [
        (0, 3),
        (1, 3),
        (2, 2),
        (3, 1),
        (3, 0),
        (3, -1),
        (2, -2),
        (1, -3),
        (0, -3),
        (-1, -3),
        (-2, -2),
        (-3, -1),
        (-3, 0),
        (-3, 1),
        (-2, 2),
        (-1, 3),
    ];
    let (w, h) = (g.w, g.h);
    if w <= 2 * EDGE || h <= 2 * EDGE {
        return vec![];
    }
    let off: Vec<isize> = RING
        .iter()
        .map(|(x, y)| *y as isize * w as isize + *x as isize)
        .collect();
    let mut score = vec![0i32; w * h];
    for y in EDGE - 1..h - EDGE + 1 {
        for x in EDGE - 1..w - EDGE + 1 {
            let i = y * w + x;
            let v = g.d[i] as i32;
            let at = |k: usize| v - g.d[(i as isize + off[k & 15]) as usize] as i32;
            // Any 9 in a row include one of each opposite pair.
            let (a, b, c, d) = (at(0), at(8), at(4), at(12));
            if !((a > t || b > t) && (c > t || d > t) || (a < -t || b < -t) && (c < -t || d < -t)) {
                continue;
            }
            let mut r = [0i32; 25];
            for (k, r) in r.iter_mut().enumerate() {
                *r = at(k);
            }
            let mut best = 0;
            for s in 0..16 {
                let run = &r[s..s + 9];
                let lo = run.iter().min().unwrap();
                let hi = run.iter().max().unwrap();
                best = best.max(*lo).max(-hi);
            }
            if best > t {
                score[i] = best - 1;
            }
        }
    }
    let mut out = vec![];
    for y in EDGE..h - EDGE {
        for x in EDGE..w - EDGE {
            let i = y * w + x;
            let s = score[i];
            if s > 0
                && [
                    i - w - 1,
                    i - w,
                    i - w + 1,
                    i - 1,
                    i + 1,
                    i + w - 1,
                    i + w,
                    i + w + 1,
                ]
                .iter()
                .all(|j| s > score[*j])
            {
                out.push((x, y, s));
            }
        }
    }
    out
}

/// Keep the `n` strongest, and any that tie with the last of them.
fn retain_best<T: Clone>(v: Vec<(T, f32)>, n: usize) -> Vec<(T, f32)> {
    if v.len() <= n {
        return v;
    }
    if n == 0 {
        return vec![];
    }
    let mut s: Vec<f32> = v.iter().map(|x| x.1).collect();
    s.sort_by(|a, b| b.total_cmp(a));
    let cut = s[n - 1];
    v.into_iter().filter(|x| x.1 >= cut).collect()
}

fn harris(g: &Img, x: usize, y: usize) -> f32 {
    let w = g.w;
    let (mut a, mut b, mut c) = (0i32, 0i32, 0i32);
    for yy in y - 3..=y + 3 {
        for xx in x - 3..=x + 3 {
            let i = yy * w + xx;
            let p = |j: usize| g.d[j] as i32;
            let ix = (p(i + 1) - p(i - 1)) * 2 + p(i - w + 1) - p(i - w - 1) + p(i + w + 1)
                - p(i + w - 1);
            let iy = (p(i + w) - p(i - w)) * 2 + p(i + w - 1) - p(i - w - 1) + p(i + w + 1)
                - p(i - w + 1);
            a += ix * ix;
            b += iy * iy;
            c += ix * iy;
        }
    }
    let s = 1.0f32 / (4.0 * 7.0 * 255.0);
    let (a, b, c) = (a as f32, b as f32, c as f32);
    (a * b - c * c - 0.04 * (a + b) * (a + b)) * (s * s * s * s)
}

/// OpenCV's fastAtan2, in degrees.
fn atan2_deg(y: f32, x: f32) -> f32 {
    const D: f32 = (180.0 / std::f64::consts::PI) as f32;
    const P: [f32; 4] = [
        0.9997878412794807 * D,
        -0.3258083974640975 * D,
        0.1555786518463281 * D,
        -0.04432655554792128 * D,
    ];
    let (ax, ay) = (x.abs(), y.abs());
    let eps = f64::EPSILON as f32;
    let poly = |c: f32| {
        let c2 = c * c;
        (((P[3] * c2 + P[2]) * c2 + P[1]) * c2 + P[0]) * c
    };
    let mut a = if ax >= ay {
        poly(ay / (ax + eps))
    } else {
        90.0 - poly(ax / (ay + eps))
    };
    if x < 0.0 {
        a = 180.0 - a;
    }
    if y < 0.0 {
        a = 360.0 - a;
    }
    a
}

pub fn orb(g: &Img, n: usize, threshold: i32) -> Points {
    let mut umax = [0i32; HALF as usize + 2];
    let vmax = (HALF as f64 * 2f64.sqrt() / 2.0 + 1.0).floor() as i32;
    let vmin = (HALF as f64 * 2f64.sqrt() / 2.0).ceil() as i32;
    for v in 0..=vmax {
        umax[v as usize] = ((HALF * HALF - v * v) as f64).sqrt().round_ties_even() as i32;
    }
    let mut v0 = 0usize;
    for v in (vmin..=HALF).rev() {
        while umax[v0] == umax[v0 + 1] {
            v0 += 1;
        }
        umax[v as usize] = v0 as i32;
        v0 += 1;
    }

    let factor = (1.0 / 1.2f64) as f32;
    let mut want = n as f32 * (1.0 - factor) / (1.0 - (factor as f64).powi(LEVELS as i32) as f32);
    let mut quota = vec![];
    for _ in 0..LEVELS - 1 {
        quota.push(want.round_ties_even() as usize);
        want *= factor;
    }
    quota.push(n.saturating_sub(quota.iter().sum()));

    let mut out = Points {
        pts: vec![],
        des: vec![],
        size: (g.w, g.h),
    };
    let mut level = g.clone();
    for (l, quota) in quota.iter().enumerate() {
        let scale = 1.2f64.powi(l as i32) as f32;
        if l > 0 {
            let f = |v: usize| (v as f32 / scale).round_ties_even() as usize;
            let (w, h) = (f(g.w), f(g.h));
            if w <= 2 * EDGE || h <= 2 * EDGE {
                break;
            }
            level = resize_linear_exact(&level, w, h);
        }
        let kp = fast(&level, threshold)
            .into_iter()
            .map(|(x, y, s)| ((x, y), s as f32))
            .collect();
        let kp = retain_best(kp, 2 * quota)
            .into_iter()
            .map(|(p, _)| (p, harris(&level, p.0, p.1)))
            .collect();
        let kp = retain_best(kp, *quota);
        if kp.is_empty() {
            continue;
        }
        let soft = blur7(&level);
        for ((x, y), _) in kp {
            let at = |dx: i32, dy: i32| {
                level.d[(y as i32 + dy) as usize * level.w + (x as i32 + dx) as usize] as i32
            };
            let (mut m01, mut m10) = (0i32, 0i32);
            for u in -HALF..=HALF {
                m10 += u * at(u, 0);
            }
            for v in 1..=HALF {
                let mut sum = 0;
                for u in -umax[v as usize]..=umax[v as usize] {
                    let (p, m) = (at(u, v), at(u, -v));
                    sum += p - m;
                    m10 += u * (p + m);
                }
                m01 += v * sum;
            }
            let ang = atan2_deg(m01 as f32, m10 as f32) * (std::f64::consts::PI / 180.0) as f32;
            let (a, b) = ((ang as f64).cos() as f32, (ang as f64).sin() as f32);
            let val = |i: usize| {
                let (px, py) = (PATTERN[i * 2] as f32, PATTERN[i * 2 + 1] as f32);
                let ix = (px * a - py * b).round_ties_even() as i32;
                let iy = (px * b + py * a).round_ties_even() as i32;
                soft.d[(y as i32 + iy) as usize * soft.w + (x as i32 + ix) as usize]
            };
            let mut des = [0u8; 32];
            for bit in 0..256 {
                des[bit / 8] |= ((val(bit * 2) < val(bit * 2 + 1)) as u8) << (bit % 8);
            }
            out.pts.push([x as f32 * scale, y as f32 * scale]);
            out.des.push(des);
        }
    }
    out
}

// ---------------------------------------------------------------- matching points

fn hamming(a: &[u8; 32], b: &[u8; 32]) -> u32 {
    (0..4)
        .map(|i| {
            let r = i * 8..i * 8 + 8;
            (u64::from_le_bytes(a[r.clone()].try_into().unwrap())
                ^ u64::from_le_bytes(b[r].try_into().unwrap()))
            .count_ones()
        })
        .sum()
}

/// Points of `a` with one clearly best partner in `b` (the second best is at least a quarter further away).
pub fn good_matches(a: &Points, b: &Points) -> Vec<([f32; 2], [f32; 2])> {
    if b.des.len() < 2 {
        return vec![];
    }
    let mut out = vec![];
    for (i, da) in a.des.iter().enumerate() {
        let (mut best, mut second, mut at) = (u32::MAX, u32::MAX, 0);
        for (j, db) in b.des.iter().enumerate() {
            let d = hamming(da, db);
            if d < best {
                second = best;
                best = d;
                at = j;
            } else if d < second {
                second = d;
            }
        }
        if (best as f64) < 0.8 * second as f64 {
            out.push((a.pts[i], b.pts[at]));
        }
    }
    out
}

/// A scaled, turned and shifted copy: x' = a x - b y + tx, y' = b x + a y + ty.
#[derive(Clone, Copy, Debug)]
pub struct Similarity {
    pub a: f64,
    pub b: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Similarity {
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x - self.b * y + self.tx,
            self.b * x + self.a * y + self.ty,
        )
    }
    pub fn scale(&self) -> f64 {
        self.a.hypot(self.b)
    }
    pub fn angle(&self) -> f64 {
        self.b.atan2(self.a)
    }
    pub fn inverse(&self) -> Similarity {
        let d = self.a * self.a + self.b * self.b;
        let (a, b) = (self.a / d, -self.b / d);
        Similarity {
            a,
            b,
            tx: -(a * self.tx - b * self.ty),
            ty: -(b * self.tx + a * self.ty),
        }
    }
}

/// The least-squares fit through these pairs of points.
fn fit(m: &[&([f32; 2], [f32; 2])]) -> Option<Similarity> {
    let n = m.len() as f64;
    let mean =
        |f: &dyn Fn(&([f32; 2], [f32; 2])) -> f32| m.iter().map(|p| f(p) as f64).sum::<f64>() / n;
    let (sx, sy, dx, dy) = (
        mean(&|p| p.0[0]),
        mean(&|p| p.0[1]),
        mean(&|p| p.1[0]),
        mean(&|p| p.1[1]),
    );
    let (mut dot, mut cross, mut norm) = (0.0, 0.0, 0.0);
    for (s, d) in m {
        let (x, y) = (s[0] as f64 - sx, s[1] as f64 - sy);
        let (u, v) = (d[0] as f64 - dx, d[1] as f64 - dy);
        dot += x * u + y * v;
        cross += x * v - y * u;
        norm += x * x + y * y;
    }
    if norm < 1e-9 {
        return None;
    }
    let (a, b) = (dot / norm, cross / norm);
    Some(Similarity {
        a,
        b,
        tx: dx - a * sx + b * sy,
        ty: dy - b * sx - a * sy,
    })
}

/// RANSAC over pairs of points, then a least-squares fit on those that agree. Returns the fit and how many agree.
pub fn estimate_similarity(
    m: &[([f32; 2], [f32; 2])],
    tolerance: f64,
) -> Option<(Similarity, usize)> {
    let agree = |t: &Similarity| -> Vec<&([f32; 2], [f32; 2])> {
        m.iter()
            .filter(|(s, d)| {
                let (x, y) = t.apply(s[0] as f64, s[1] as f64);
                (x - d[0] as f64).powi(2) + (y - d[1] as f64).powi(2) <= tolerance * tolerance
            })
            .collect()
    };
    let n = m.len();
    if n < 2 {
        return None;
    }
    let mut rng = 0x9E37_79B9_7F4A_7C15u64; // fixed seed: the same photos always give the same answer
    let mut next = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 16) as usize % n
    };
    let mut best: Option<(Similarity, usize)> = None;
    let mut rounds = 2000usize;
    let mut i = 0;
    while i < rounds {
        i += 1;
        let (p, q) = (next(n), next(n));
        if p == q {
            continue;
        }
        let Some(t) = fit(&[&m[p], &m[q]]) else {
            continue;
        };
        let k = agree(&t).len();
        if k > best.map_or(1, |b| b.1) {
            best = Some((t, k));
            let miss = 1.0 - (k as f64 / n as f64).powi(2);
            // Enough rounds to be 99.9% sure one pair was entirely right.
            let need = if miss < 1e-9 {
                1.0
            } else {
                (0.001f64).ln() / miss.ln()
            };
            rounds = rounds.min((need.ceil() as usize).max(20));
        }
    }
    let (t, k) = best?;
    Some((fit(&agree(&t)).unwrap_or(t), k))
}

// ---------------------------------------------------------------- template search

/// Slides templates over one picture (OpenCV's TM_CCOEFF_NORMED). The picture's transform and the FFT plans are kept,
/// so trying many sizes of a template costs little.
pub struct Searcher {
    w: usize,
    h: usize,
    fw: usize,
    fh: usize,
    rows: Arc<dyn RealToComplex<f32>>,
    back: Arc<dyn ComplexToReal<f32>>,
    down: Arc<dyn Fft<f32>>,
    up: Arc<dyn Fft<f32>>,
    /// Stored column by column.
    spectrum: Vec<Complex<f32>>,
    sum: Vec<f64>,
    sum2: Vec<f64>,
}

fn good_size(n: usize) -> usize {
    (n..)
        .find(|n| {
            let mut n = *n;
            for p in [2, 3, 5] {
                while n % p == 0 {
                    n /= p;
                }
            }
            n == 1
        })
        .unwrap()
}

/// Turn rows into columns, in small tiles: far quicker than jumping down whole columns.
fn transpose(from: &[Complex<f32>], to: &mut [Complex<f32>], w: usize, h: usize) {
    const T: usize = 16;
    for y0 in (0..h).step_by(T) {
        for x0 in (0..w).step_by(T) {
            for y in y0..(y0 + T).min(h) {
                for x in x0..(x0 + T).min(w) {
                    to[x * h + y] = from[y * w + x];
                }
            }
        }
    }
}

impl Searcher {
    pub fn new(m: &Mat) -> Searcher {
        let (w, h) = (m.w, m.h);
        let (fw, fh) = (good_size(w), good_size(h));
        let mut sum = vec![0f64; (w + 1) * (h + 1)];
        let mut sum2 = sum.clone();
        // Taking the average off first keeps single precision accurate, and changes no score.
        let mean = m.d.iter().map(|v| *v as f64).sum::<f64>() / m.d.len() as f64;
        let d: Vec<f32> = m.d.iter().map(|v| (*v as f64 - mean) as f32).collect();
        for y in 0..h {
            let (mut a, mut b) = (0.0, 0.0);
            for x in 0..w {
                let v = d[y * w + x] as f64;
                a += v;
                b += v * v;
                sum[(y + 1) * (w + 1) + x + 1] = sum[y * (w + 1) + x + 1] + a;
                sum2[(y + 1) * (w + 1) + x + 1] = sum2[y * (w + 1) + x + 1] + b;
            }
        }
        let mut real = RealFftPlanner::new();
        let mut plain = rustfft::FftPlanner::new();
        let mut s = Searcher {
            w,
            h,
            fw,
            fh,
            rows: real.plan_fft_forward(fw),
            back: real.plan_fft_inverse(fw),
            down: plain.plan_fft_forward(fh),
            up: plain.plan_fft_inverse(fh),
            spectrum: vec![],
            sum,
            sum2,
        };
        s.spectrum = s.transform(&d, w, h);
        s
    }

    fn transform(&self, m: &[f32], w: usize, h: usize) -> Vec<Complex<f32>> {
        let half = self.fw / 2 + 1;
        let mut out = vec![Complex::default(); half * self.fh];
        let mut line = vec![0f32; self.fw];
        let mut scratch = self.rows.make_scratch_vec();
        for y in 0..h {
            line[..w].copy_from_slice(&m[y * w..(y + 1) * w]);
            line[w..].fill(0.0);
            self.rows
                .process_with_scratch(&mut line, &mut out[y * half..(y + 1) * half], &mut scratch)
                .unwrap();
        }
        let mut t = vec![Complex::default(); half * self.fh];
        transpose(&out, &mut t, half, self.fh);
        self.down.process(&mut t);
        t
    }

    /// The best (score, x, y) for template `t`, which must fit inside the picture.
    pub fn best(&self, t: &Mat) -> (f64, usize, usize) {
        let n = (t.w * t.h) as f64;
        let mean = t.d.iter().map(|v| *v as f64).sum::<f64>() / n;
        let flat: Vec<f32> = t.d.iter().map(|v| (*v as f64 - mean) as f32).collect();
        let norm = flat.iter().map(|v| *v as f64 * *v as f64).sum::<f64>();
        let (w, fw, fh) = (self.w, self.fw, self.fh);
        let mut turned = self.transform(&flat, t.w, t.h);
        for (a, b) in turned.iter_mut().zip(&self.spectrum) {
            *a = b * a.conj();
        }
        self.up.process(&mut turned);
        let half = fw / 2 + 1;
        let mut s = vec![Complex::default(); half * fh];
        transpose(&turned, &mut s, fh, half);
        let mut line = vec![0f32; fw];
        let mut scratch = self.back.make_scratch_vec();
        let k = 1.0 / (fw * fh) as f64;
        let mut best = (f64::MIN, 0, 0);
        for y in 0..=self.h - t.h {
            let row = &mut s[y * half..(y + 1) * half];
            row[0].im = 0.0;
            if fw % 2 == 0 {
                row[half - 1].im = 0.0;
            }
            self.back
                .process_with_scratch(row, &mut line, &mut scratch)
                .unwrap();
            for x in 0..=w - t.w {
                let area = |s: &[f64]| {
                    let (a, b) = (y * (w + 1), (y + t.h) * (w + 1));
                    s[b + x + t.w] - s[b + x] - s[a + x + t.w] + s[a + x]
                };
                let mean = area(&self.sum);
                let var = (area(&self.sum2) - mean * mean / n).max(0.0);
                let den = (var * norm).sqrt();
                let num = line[x] as f64 * k;
                let score = if num.abs() < den {
                    num / den
                } else if num.abs() < den * 1.125 {
                    num.signum()
                } else {
                    0.0
                };
                if score > best.0 {
                    best = (score, x, y);
                }
            }
        }
        best
    }
}
