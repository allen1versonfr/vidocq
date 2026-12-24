//! Picture operations that give the same pixels as Pillow. The look-alike thresholds were tuned on Pillow's output,
//! so these follow its integer arithmetic instead of using a general image library.

#[derive(Clone, Debug, PartialEq)]
pub struct Img {
    pub w: usize,
    pub h: usize,
    /// Channels: 1 (grayscale) or 3 (RGB).
    pub c: usize,
    pub d: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Filter {
    Box,
    Bilinear,
    Lanczos,
}

/// Pillow's Image.Transpose operations, with its numbering.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum Turn {
    FlipLeftRight = 0,
    FlipTopBottom = 1,
    Rotate90 = 2,
    Rotate180 = 3,
    Rotate270 = 4,
    Transpose = 5,
    Transverse = 6,
}

impl Turn {
    pub const ALL: [Turn; 7] = [
        Turn::FlipLeftRight,
        Turn::FlipTopBottom,
        Turn::Rotate90,
        Turn::Rotate180,
        Turn::Rotate270,
        Turn::Transpose,
        Turn::Transverse,
    ];
    pub fn from_id(i: i64) -> Option<Turn> {
        usize::try_from(i)
            .ok()
            .and_then(|i| Turn::ALL.get(i).copied())
    }
}

const PRECISION: u32 = 22;

fn kernel(f: Filter, x: f64) -> f64 {
    fn sinc(x: f64) -> f64 {
        if x == 0.0 {
            1.0
        } else {
            let x = x * std::f64::consts::PI;
            x.sin() / x
        }
    }
    match f {
        Filter::Box => (x > -0.5 && x <= 0.5) as u8 as f64,
        Filter::Bilinear => (1.0 - x.abs()).max(0.0),
        Filter::Lanczos if (-3.0..3.0).contains(&x) => sinc(x) * sinc(x / 3.0),
        Filter::Lanczos => 0.0,
    }
}

/// For each output pixel: the first input pixel and the fixed-point weights from there on.
fn coefficients(from: usize, to: usize, f: Filter) -> Vec<(usize, Vec<i32>)> {
    let support = match f {
        Filter::Box => 0.5,
        Filter::Bilinear => 1.0,
        Filter::Lanczos => 3.0,
    };
    let scale = from as f64 / to as f64;
    let fscale = scale.max(1.0);
    let support = support * fscale;
    (0..to)
        .map(|i| {
            let center = (i as f64 + 0.5) * scale;
            let lo = ((center - support + 0.5) as i64).max(0) as usize;
            let hi = ((center + support + 0.5) as i64).min(from as i64) as usize;
            let ks: Vec<f64> = (lo..hi)
                .map(|x| kernel(f, (x as f64 - center + 0.5) * (1.0 / fscale)))
                .collect();
            let sum: f64 = ks.iter().sum();
            let fixed = ks
                .iter()
                .map(|k| {
                    let v = if sum != 0.0 { k / sum } else { *k } * (1u32 << PRECISION) as f64;
                    (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i32
                })
                .collect();
            (lo, fixed)
        })
        .collect()
}

fn clip8(v: i32) -> u8 {
    (v >> PRECISION).clamp(0, 255) as u8
}

impl Img {
    pub fn new(w: usize, h: usize, c: usize, d: Vec<u8>) -> Img {
        assert_eq!(d.len(), w * h * c);
        Img { w, h, c, d }
    }

    pub fn gray(&self) -> Img {
        if self.c == 1 {
            return self.clone();
        }
        let d = self
            .d
            .chunks_exact(3)
            .map(|p| {
                ((p[0] as u32 * 19595 + p[1] as u32 * 38470 + p[2] as u32 * 7471 + 0x8000) >> 16)
                    as u8
            })
            .collect();
        Img::new(self.w, self.h, 1, d)
    }

    pub fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Img {
        let mut d = Vec::with_capacity((x1 - x0) * (y1 - y0) * self.c);
        for y in y0..y1 {
            d.extend_from_slice(&self.d[(y * self.w + x0) * self.c..(y * self.w + x1) * self.c]);
        }
        Img::new(x1 - x0, y1 - y0, self.c, d)
    }

    pub fn turn(&self, t: Turn) -> Img {
        let (w, h, c) = (self.w, self.h, self.c);
        let swap = matches!(
            t,
            Turn::Rotate90 | Turn::Rotate270 | Turn::Transpose | Turn::Transverse
        );
        let (nw, nh) = if swap { (h, w) } else { (w, h) };
        let mut d = Vec::with_capacity(self.d.len());
        for y in 0..nh {
            for x in 0..nw {
                let (sx, sy) = match t {
                    Turn::FlipLeftRight => (w - 1 - x, y),
                    Turn::FlipTopBottom => (x, h - 1 - y),
                    Turn::Rotate180 => (w - 1 - x, h - 1 - y),
                    Turn::Rotate90 => (w - 1 - y, x),
                    Turn::Rotate270 => (y, h - 1 - x),
                    Turn::Transpose => (y, x),
                    Turn::Transverse => (w - 1 - y, h - 1 - x),
                };
                let i = (sy * w + sx) * c;
                d.extend_from_slice(&self.d[i..i + c]);
            }
        }
        Img::new(nw, nh, c, d)
    }

    pub fn resize(&self, w: usize, h: usize, f: Filter) -> Img {
        let c = self.c;
        let mut cur = self.clone();
        if w != self.w {
            let ks = coefficients(self.w, w, f);
            let mut d = vec![0u8; w * self.h * c];
            for (src, dst) in self
                .d
                .chunks_exact(self.w * c)
                .zip(d.chunks_exact_mut(w * c))
            {
                for (x, (lo, k)) in ks.iter().enumerate() {
                    for ch in 0..c {
                        let mut s = 1i32 << (PRECISION - 1);
                        for (i, k) in k.iter().enumerate() {
                            s = s.wrapping_add(src[(lo + i) * c + ch] as i32 * k);
                        }
                        dst[x * c + ch] = clip8(s);
                    }
                }
            }
            cur = Img::new(w, self.h, c, d);
        }
        if h != self.h {
            let ks = coefficients(self.h, h, f);
            let row = w * c;
            let mut d = vec![0u8; row * h];
            let mut acc = vec![0i32; row];
            for ((lo, k), dst) in ks.iter().zip(d.chunks_exact_mut(row)) {
                acc.fill(1 << (PRECISION - 1));
                for (i, k) in k.iter().enumerate() {
                    let src = &cur.d[(lo + i) * row..(lo + i + 1) * row];
                    for (a, s) in acc.iter_mut().zip(src) {
                        *a = a.wrapping_add(*s as i32 * k);
                    }
                }
                for (o, a) in dst.iter_mut().zip(&acc) {
                    *o = clip8(*a);
                }
            }
            cur = Img::new(w, h, c, d);
        }
        cur
    }

    /// Makes it `times` smaller by averaging blocks. Rougher than `thumbnail`, but fast
    /// enough for playing a video. For the viewer only, never for matching.
    pub fn average_down(&self, times: usize) -> Img {
        use rayon::prelude::*;
        let (w, h, c) = (self.w / times, self.h / times, self.c);
        let share = (times * times) as u32;
        let mut d = vec![0; w * h * c];
        d.par_chunks_mut((w * c).max(1))
            .zip(self.d.par_chunks_exact(self.w * c * times))
            .for_each(|(out, lines)| {
                for (x, out) in out.iter_mut().enumerate() {
                    let from = x / c * times * c + x % c;
                    let mut sum = 0;
                    for y in 0..times {
                        for n in 0..times {
                            sum += u32::from(lines[y * self.w * c + from + n * c]);
                        }
                    }
                    *out = (sum / share) as u8;
                }
            });
        Img { w, h, c, d }
    }
    /// Fit inside `side` x `side`, keeping the shape; never enlarged.
    pub fn thumbnail(&self, side: usize) -> Img {
        let k = side as f64 / self.w.max(self.h) as f64;
        if k >= 1.0 {
            return self.clone();
        }
        let f = |v: usize| ((v as f64 * k).round() as usize).max(1);
        self.resize(f(self.w), f(self.h), Filter::Lanczos)
    }

    fn rank3(&self, pick: fn(u8, u8) -> u8) -> Img {
        assert_eq!(self.c, 1);
        let (w, h) = (self.w, self.h);
        let mut rows = vec![0u8; w * h];
        for y in 0..h {
            let r = &self.d[y * w..(y + 1) * w];
            for x in 0..w {
                rows[y * w + x] = pick(pick(r[x.saturating_sub(1)], r[x]), r[(x + 1).min(w - 1)]);
            }
        }
        let mut d = vec![0u8; w * h];
        for y in 0..h {
            let (a, b) = (y.saturating_sub(1), (y + 1).min(h - 1));
            for x in 0..w {
                d[y * w + x] = pick(pick(rows[a * w + x], rows[y * w + x]), rows[b * w + x]);
            }
        }
        Img::new(w, h, 1, d)
    }
    pub fn max3(&self) -> Img {
        self.rank3(u8::max)
    }
    pub fn min3(&self) -> Img {
        self.rank3(u8::min)
    }

    /// ImageFilter.GaussianBlur: three box blurs each way.
    pub fn gaussian_blur(&self, radius: f64) -> Img {
        let passes = 3.0;
        let s2 = radius * radius / passes;
        let l = (((12.0 * s2 + 1.0).sqrt() - 1.0) / 2.0).floor();
        let a = (2.0 * l + 1.0) * (l * (l + 1.0) - 3.0 * s2) / (6.0 * (s2 - (l + 1.0) * (l + 1.0)));
        let r = (l + a) as f32;
        let across = |im: &Img| {
            let n = im.w;
            let mut out = im.clone();
            let mut line = vec![0u8; n];
            let mut next = vec![0u8; n];
            for y in 0..im.h {
                for ch in 0..im.c {
                    for x in 0..n {
                        line[x] = im.d[(y * n + x) * im.c + ch];
                    }
                    for _ in 0..3 {
                        box_line(&line, &mut next, r);
                        std::mem::swap(&mut line, &mut next);
                    }
                    for x in 0..n {
                        out.d[(y * n + x) * im.c + ch] = line[x];
                    }
                }
            }
            out
        };
        across(&across(self).turn(Turn::Transpose)).turn(Turn::Transpose)
    }
}

fn box_line(src: &[u8], dst: &mut [u8], radius: f32) {
    let r = radius as i64;
    let ww = ((1u32 << 24) as f32 / (radius * 2.0 + 1.0)) as u32;
    let fw = ((1u32 << 24) - (r as u32 * 2 + 1) * ww) / 2;
    let last = src.len() as i64 - 1;
    let at = |i: i64| src[i.clamp(0, last) as usize] as u32;
    let mut acc: u32 = (-r - 1..r).map(at).sum();
    for x in 0..=last {
        acc = acc + at(x + r) - at(x - r - 1);
        let v = acc * ww + (at(x - r - 1) + at(x + r + 1)) * fw;
        dst[x as usize] = ((v + (1 << 23)) >> 24) as u8;
    }
}

pub fn zip(a: &Img, b: &Img, f: impl Fn(u8, u8) -> u8) -> Img {
    assert_eq!((a.w, a.h, a.c), (b.w, b.h, b.c));
    Img::new(
        a.w,
        a.h,
        a.c,
        a.d.iter().zip(&b.d).map(|(x, y)| f(*x, *y)).collect(),
    )
}
