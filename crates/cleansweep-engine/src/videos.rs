//! The same video, re-encoded, resized, letterboxed, trimmed, turned, mirrored or cropped.
//!
//! A video's fingerprint is a small grayscale thumbnail every half second (at most 32, spread over it). Two videos are
//! the same when, lined up in time, nearly every frame matches in every part of the picture, so different videos
//! filmed in the same place don't match. Thresholds are PruneGuard's, measured there on 245 test videos.

use crate::cache::{read_points, take, take_f32, take_u32, write_points, Cache};
use crate::cropmatch::{self, Rect};
use crate::cv::{resize_area_u8, Points};
use crate::decode::Video;
use crate::pil::Img;
use crate::scan::Places;
use crate::union::Union;
use crate::{activity, par_progress, Progress};
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const FRAMES: f64 = 32.0;
const STEP: f64 = 0.5;
const SIDE: usize = 32;
const BLOCK: usize = 4;
const BLOCKS: usize = (SIDE / BLOCK) * (SIDE / BLOCK);
const TIGHT: f32 = 0.6; // a frame matches when no 4x4 block of its thumbnail differs more than this
const SKIP: usize = 4; // blocks (of 64) allowed to differ per frame: watermarks, small stickers
const SHARE: f64 = 0.85; // of lined-up frames that match
const COVER: f64 = 0.5; // of the shorter video covered
const MIN_FRAMES: usize = 4;
const KEY_BITS: u32 = 12;
const MIN_VOTES: usize = 3;

type Thumb = Vec<f32>; // SIDE x SIDE, centred on 0 with a spread of 1

#[derive(Clone)]
struct Print {
    dur: f32,
    t: Vec<f32>,
    z: Vec<Thumb>,
    /// Frames with detail. Nearly flat ones (black, fades) match anything, so they don't count.
    detail: Vec<bool>,
}

/// What's remembered about a video: its raw thumbnails, pixels inside any black bars, and ORB points of three frames.
struct Signature {
    dur: f32,
    frames: Vec<(f32, Vec<u8>)>,
    pixels: u64,
    points: Vec<Points>,
}

/// Length, and frames with their moments.
type Frames = (f64, Vec<(f64, Img)>);

/// Reading the video would take longer than anyone wants to wait.
#[derive(Debug, PartialEq)]
struct TooSlow;

/// In some videos, going to a moment means decoding everything before it. For a long one that takes hours.
const PATIENCE: Duration = Duration::from_secs(120);
const SLOW_JUMP: Duration = Duration::from_millis(300);

/// Does the work on a thread of its own, because a call into the video decoder can't be interrupted. `checkpoint`
/// is called while waiting, and may end the scan.
fn with_patience<T: Send + 'static>(
    patience: Duration,
    checkpoint: &dyn Fn(),
    work: impl FnOnce(&AtomicBool) -> Option<T> + Send + 'static,
) -> Result<Option<T>, TooSlow> {
    struct Leave(Arc<AtomicBool>);
    impl Drop for Leave {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let leave = Leave(Arc::default());
    let left = leave.0.clone();
    let (send, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(work(&left));
    });
    let end = Instant::now() + patience;
    loop {
        match answer.recv_timeout(Duration::from_millis(200)) {
            Ok(got) => return Ok(got),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() > end => return Err(TooSlow),
            Err(mpsc::RecvTimeoutError::Timeout) => checkpoint(),
        }
    }
}

fn grab(
    path: &Path,
    times: Option<&[f32]>,
    checkpoint: &dyn Fn(),
) -> Result<Option<Frames>, TooSlow> {
    let (file, times) = (path.to_path_buf(), times.map(<[f32]>::to_vec));
    let got = with_patience(PATIENCE, checkpoint, move |left| {
        let _work = activity::working("Reading the video", &file);
        read_frames(&file, times.as_deref(), left)
    });
    if got.is_err() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        activity::note(&format!(
            "Gave up on a video after {} s: {name}",
            PATIENCE.as_secs()
        ));
    }
    got
}

fn read_frames(path: &Path, times: Option<&[f32]>, left: &AtomicBool) -> Option<Frames> {
    let mut v = Video::open(path)?;
    let dur = v.duration()?;
    let step = STEP.max(dur / FRAMES);
    let times: Vec<f64> = match times {
        Some(t) => t.iter().map(|t| *t as f64).collect(),
        None => (0..((dur / step) as usize).max(1))
            .map(|i| step * (i as f64 + 0.5))
            .collect(),
    };
    let mut got = vec![];
    // What the last jump took. In a video with few places to jump to, each one decodes most of what came before.
    let mut jump = Duration::ZERO;
    let mut even = true;
    for t in times {
        if left.load(Ordering::Relaxed) {
            return None;
        }
        // Reading on from here gives the same frame, and is given up when it isn't faster.
        let on = even && jump > SLOW_JUMP && v.read_on(t, jump.mul_f32(1.5), left, &mut even);
        let began = Instant::now();
        let frame = if on { v.gray() } else { v.gray_at(t) };
        if !on {
            jump = began.elapsed();
        }
        got.extend(frame.map(|g| (t, g)));
    }
    (got.len() >= 2).then_some((dur, got))
}

fn signature((dur, got): Frames) -> Signature {
    let n = got.len();
    let points = [n / 4, n / 2, 3 * n / 4]
        .iter()
        .filter_map(|k| cropmatch::features(&got[*k].1))
        .collect();
    // Black bars added around a copy: rows and columns that stay dark in every frame.
    let (w, h) = (got[0].1.w, got[0].1.h);
    let same = |g: &Img| g.w == w && g.h == h;
    let (mut rows, mut cols) = (vec![0u8; h], vec![0u8; w]);
    for (_, g) in got.iter().filter(|f| same(&f.1)) {
        for (y, row) in g.d.chunks_exact(w).enumerate() {
            for (x, v) in row.iter().enumerate() {
                rows[y] = rows[y].max(*v);
                cols[x] = cols[x].max(*v);
            }
        }
    }
    let span = |v: &[u8]| match (
        v.iter().position(|v| *v > 24),
        v.iter().rposition(|v| *v > 24),
    ) {
        (Some(a), Some(b)) => (a, b + 1),
        _ => (0, v.len()),
    };
    let ((y0, y1), (x0, x1)) = (span(&rows), span(&cols));
    let frames = got
        .iter()
        .map(|(t, g)| {
            let small = if same(g) {
                resize_area_u8(&g.crop(x0, y0, x1, y1), SIDE, SIDE)
            } else {
                resize_area_u8(g, SIDE, SIDE)
            };
            (*t as f32, small.d)
        })
        .collect();
    Signature {
        dur: dur as f32,
        frames,
        pixels: ((y1 - y0) * (x1 - x0)) as u64,
        points,
    }
}

/// The fingerprint of one region of the frame at these times: used to check a cropped copy.
fn region_print((dur, got): Frames, b: &Rect) -> Option<Print> {
    let (w, h) = (got[0].1.w, got[0].1.h);
    let f = |v: f64, n: usize| (v * n as f64).round_ties_even() as usize;
    let (x0, y0, x1, y1) = (f(b[0], w), f(b[1], h), f(b[2], w).min(w), f(b[3], h).min(h));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let frames: Vec<_> = got
        .iter()
        .filter(|(_, g)| g.w == w && g.h == h)
        .map(|(t, g)| {
            (
                *t as f32,
                resize_area_u8(&g.crop(x0, y0, x1, y1), SIDE, SIDE).d,
            )
        })
        .collect();
    print(dur as f32, &frames)
}

fn print(dur: f32, frames: &[(f32, Vec<u8>)]) -> Option<Print> {
    if frames.len() < 2 {
        return None;
    }
    let mut p = Print {
        dur,
        t: vec![],
        z: vec![],
        detail: vec![],
    };
    for (t, th) in frames {
        let n = th.len() as f32;
        let mean = th.iter().map(|v| *v as f32).sum::<f32>() / n;
        let sd = (th.iter().map(|v| (*v as f32 - mean).powi(2)).sum::<f32>() / n).sqrt();
        p.t.push(*t);
        p.z.push(
            th.iter()
                .map(|v| (*v as f32 - mean) / sd.max(1.0))
                .collect(),
        );
        p.detail.push(sd >= 6.0);
    }
    Some(p)
}

/// (quarter turns, mirrored), as is first.
const TURNS: [(usize, bool); 8] = [
    (0, false),
    (1, false),
    (2, false),
    (3, false),
    (0, true),
    (1, true),
    (2, true),
    (3, true),
];

/// Thumbnails are square, so a copy saved sideways or upside down gives exactly these.
fn turned(p: &Print, (quarter, mirror): (usize, bool)) -> Print {
    let mut out = p.clone();
    for z in &mut out.z {
        for _ in 0..quarter {
            *z = (0..SIDE * SIDE)
                .map(|i| z[(i % SIDE) * SIDE + SIDE - 1 - i / SIDE])
                .collect();
        }
        if mirror {
            z.chunks_exact_mut(SIDE).for_each(|r| r.reverse());
        }
    }
    out
}

/// How different two thumbnails are in their worst block, after the few allowed ones.
fn worst_block(a: &[f32], b: &[f32]) -> f32 {
    let mut d = [0f32; BLOCKS];
    for i in 0..SIDE * SIDE {
        d[i / SIDE / BLOCK * (SIDE / BLOCK) + i % SIDE / BLOCK] += (a[i] - b[i]).abs();
    }
    *d.select_nth_unstable_by(BLOCKS - 1 - SKIP, f32::total_cmp)
        .1
        / (BLOCK * BLOCK) as f32
}

#[derive(Clone)]
struct Match {
    matched: usize,
    share: f64,
    cover: f64,
    how: BTreeSet<How>,
}

impl Match {
    fn ok(&self) -> bool {
        self.matched >= MIN_FRAMES && self.share >= SHARE && self.cover >= COVER
    }
}

/// How copies differ, in the order they're listed on screen.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum How {
    Trimmed,
    Cropped,
    Rotated,
    Mirrored,
    Static,
}

/// Video a against video b, at the best time offset (handles trims): (frames that match, lined up, share of a's).
fn align(a: &Print, b: &Print) -> Option<(usize, usize, f64)> {
    let useful = a.detail.iter().filter(|d| **d).count();
    if useful < 3 || b.detail.iter().filter(|d| **d).count() < 3 {
        return None;
    }
    let d: Vec<Vec<f32>> =
        a.z.iter()
            .map(|x| b.z.iter().map(|y| worst_block(x, y)).collect())
            .collect();
    let (step_a, step_b) = (a.t[1] - a.t[0], b.t[1] - b.t[0]);
    let g = step_a.min(step_b) / 2.0;
    if g <= 0.0 {
        return None;
    }
    let tries = ((b.dur + g + a.dur) / g).ceil() as usize;
    let mut best: Option<(usize, usize)> = None;
    for k in 0..tries {
        let off = -a.dur + k as f32 * g;
        let (mut matched, mut lined) = (0, 0);
        for (i, t) in a.t.iter().enumerate() {
            let t = t + off;
            let mut j = b.t.partition_point(|v| *v < t).clamp(1, b.t.len() - 1);
            if (b.t[j - 1] - t).abs() < (b.t[j] - t).abs() {
                j -= 1;
            }
            if (b.t[j] - t).abs() <= step_b * 0.6 && a.detail[i] && b.detail[j] {
                lined += 1;
                matched += (d[i][j] <= TIGHT) as usize;
            }
        }
        if lined >= 3 && best.is_none_or(|b| matched > b.0) {
            best = Some((matched, lined));
        }
    }
    let (matched, lined) = best?;
    Some((matched, lined, lined as f64 / useful as f64))
}

/// Barely changes (a still picture with music). Two of those can match without being the same video.
fn is_static(p: &Print) -> bool {
    let z: Vec<&Thumb> =
        p.z.iter()
            .zip(&p.detail)
            .filter(|x| *x.1)
            .map(|x| x.0)
            .collect();
    if z.len() < 3 {
        return true;
    }
    let still = z
        .windows(2)
        .filter(|w| worst_block(w[0], w[1]) <= TIGHT)
        .count();
    still as f64 / (z.len() - 1) as f64 >= 0.8
}

fn compare(a: &Print, b: &Print) -> Option<Match> {
    let (a, b) = if a.dur > b.dur { (b, a) } else { (a, b) }; // the shorter video against the longer one
    let mut best: Option<Match> = None;
    for t in TURNS {
        let Some((matched, lined, cover)) = align(&turned(a, t), b) else {
            continue;
        };
        let share = matched as f64 / lined as f64;
        if best.as_ref().is_none_or(|m| share > m.share + 1e-9) {
            let mut how = BTreeSet::new();
            if t.0 != 0 {
                how.insert(How::Rotated);
            }
            if t.1 {
                how.insert(How::Mirrored);
            }
            best = Some(Match {
                matched,
                share,
                cover,
                how,
            });
        }
    }
    let mut m = best?;
    if (a.dur - b.dur).abs() > (0.05 * b.dur).max(0.5) {
        m.how.insert(How::Trimmed);
    }
    if m.ok() && is_static(a) && is_static(b) {
        m.how.insert(How::Static);
    }
    Some(m)
}

fn label(how: &BTreeSet<How>) -> String {
    let bits: Vec<_> = how
        .iter()
        .filter_map(|h| match h {
            How::Trimmed => Some("trimmed"),
            How::Cropped => Some("cropped"),
            How::Rotated => Some("rotated"),
            How::Mirrored => Some("mirrored"),
            How::Static => None,
        })
        .collect();
    let mut s = "same video, re-encoded".to_string();
    if !bits.is_empty() {
        s += &format!(" (some copies {})", bits.join(" and "));
    }
    if how.contains(&How::Static) {
        s += "; it barely moves, so watch them before deciding";
    }
    s
}

/// A 64-bit key per frame with detail (8x8 block means above the median), to find candidates quickly.
fn frame_keys(p: &Print) -> Vec<u64> {
    let key = |z: &Thumb| {
        let mut m = [0f32; BLOCKS];
        for (i, v) in z.iter().enumerate() {
            m[i / SIDE / BLOCK * (SIDE / BLOCK) + i % SIDE / BLOCK] += v / (BLOCK * BLOCK) as f32;
        }
        let mut s = m;
        s.sort_by(f32::total_cmp);
        let median = (s[31] + s[32]) / 2.0;
        m.iter()
            .enumerate()
            .fold(0u64, |k, (i, v)| k | ((*v > median) as u64) << i)
    };
    p.z.iter()
        .zip(&p.detail)
        .filter(|x| *x.1)
        .map(|x| key(x.0))
        .collect()
}

// ---------------------------------------------------------------- remembered between scans

fn pack(s: &Option<Signature>) -> Vec<u8> {
    let Some(s) = s else { return vec![] };
    let mut b = s.dur.to_le_bytes().to_vec();
    b.extend((s.frames.len() as u32).to_le_bytes());
    for (t, d) in &s.frames {
        b.extend(t.to_le_bytes());
        b.extend(d);
    }
    b.extend(s.pixels.to_le_bytes());
    write_points(&mut b, &s.points);
    b
}

/// None if damaged; Some(None) for a video known to be unreadable.
fn unpack(mut b: &[u8]) -> Option<Option<Signature>> {
    if b.is_empty() {
        return Some(None);
    }
    let b = &mut b;
    let dur = take_f32(b)?;
    let n = take_u32(b)?;
    let frames = (0..n)
        .map(|_| Some((take_f32(b)?, take(b, SIDE * SIDE)?.to_vec())))
        .collect::<Option<_>>()?;
    let pixels = u64::from_le_bytes(take(b, 8)?.try_into().ok()?);
    Some(Some(Signature {
        dur,
        frames,
        pixels,
        points: read_points(b)?,
    }))
}

fn cached_signature(
    path: &Path,
    cache: Option<&Cache>,
    checkpoint: &dyn Fn(),
) -> Result<Option<Signature>, TooSlow> {
    if let Some(s) = cache.and_then(|c| unpack(&c.get(path, "rs-video1")?)) {
        return Ok(s);
    }
    let s = grab(path, None, checkpoint)?.map(signature);
    if let Some(c) = cache {
        c.put(path, "rs-video1", &pack(&s));
    }
    Ok(s)
}

#[derive(Default)]
pub struct SameVideos {
    pub groups: Vec<(Vec<usize>, String)>,
    /// Pixels of picture in each video read, not counting black bars.
    pub picture: Vec<(usize, u64)>,
    /// (cropped copy, the video it was cut from, share of its frame)
    pub crops: Vec<(usize, usize, f64)>,
    /// Took too long to read, so not compared.
    pub slow: Vec<usize>,
}

pub fn find_same(
    videos: &[usize],
    files: &Places,
    progress: Progress,
    cache: Option<&Cache>,
) -> SameVideos {
    let mut out = SameVideos::default();
    // FFmpeg already uses several cores per video, so only a few are read at once.
    let few = rayon::ThreadPoolBuilder::new()
        .num_threads((rayon::current_num_threads() / 3).max(1))
        .build()
        .unwrap();
    let read = few.install(|| {
        let stage = "Fingerprinting videos";
        let checkpoint = || progress(stage, 0, videos.len());
        par_progress(progress, stage, videos, |v| {
            let s = cached_signature(&files[*v], cache, &checkpoint)?;
            let read = s.and_then(|s| Some((print(s.dur, &s.frames)?, s)));
            Ok::<_, TooSlow>(read)
        })
    });
    let mut ids = vec![];
    let mut prints = vec![];
    let mut points = vec![];
    for (v, r) in videos.iter().zip(read) {
        if r.is_err() {
            out.slow.push(*v);
        }
        if let Ok(Some((p, s))) = r {
            out.picture.push((*v, s.pixels));
            ids.push(*v);
            prints.push(p);
            points.push(s.points);
        }
    }
    let n = ids.len();
    if n < 2 {
        return out;
    }

    // Videos sharing several close frame keys get the full check.
    let keys: Vec<Vec<u64>> = prints.iter().map(frame_keys).collect();
    let near: Vec<Vec<usize>> = par_progress(
        progress,
        "Comparing videos",
        &(0..n).collect::<Vec<_>>(),
        |&i| {
            let own: Vec<u64> = TURNS
                .iter()
                .flat_map(|t| frame_keys(&turned(&prints[i], *t)))
                .collect();
            (i + 1..n)
                .filter(|j| {
                    let close =
                        |k: &&u64| keys[*j].iter().any(|q| (*k ^ q).count_ones() <= KEY_BITS);
                    own.iter().filter(close).take(MIN_VOTES).count() >= MIN_VOTES
                })
                .collect()
        },
    );
    let pairs: Vec<(usize, usize)> = near
        .iter()
        .enumerate()
        .flat_map(|(i, js)| js.iter().map(move |j| (i, *j)))
        .collect();
    let mut of = Union::default();
    let mut how: HashMap<usize, BTreeSet<How>> = HashMap::new();
    let mut join = |of: &mut Union, a: usize, b: usize, m: &Match| {
        let (ra, rb) = (of.find(a), of.find(b));
        let mut h = how.remove(&ra).unwrap_or_default();
        h.extend(how.remove(&rb).unwrap_or_default());
        h.extend(&m.how);
        of.join(ra, rb);
        how.insert(rb, h);
    };
    for some in pairs.chunks(256) {
        let todo: Vec<_> = some
            .iter()
            .copied()
            .filter(|(a, b)| of.find(*a) != of.find(*b))
            .collect();
        let done: Vec<_> = todo
            .par_iter()
            .map(|(a, b)| compare(&prints[*a], &prints[*b]))
            .collect();
        for ((a, b), m) in todo.into_iter().zip(done) {
            if let Some(m) = m.filter(Match::ok) {
                if of.find(a) != of.find(b) {
                    join(&mut of, a, b, &m);
                }
            }
        }
    }

    // Cropped copies (a vertical cut for phones, a zoom): line up a frame of each by its ORB points, fingerprint the
    // bigger video again inside that region only, and the usual frame-by-frame check decides.
    let listed: Vec<Vec<&Points>> = points.iter().map(|p| p.iter().collect()).collect();
    let tick = |done| progress("Comparing video details", done, listed.len());
    let cands: Vec<_> = cropmatch::candidates(&listed, &tick)
        .into_iter()
        .filter(|(a, b)| of.find(*a) != of.find(*b))
        .collect();
    for (k, (a, b)) in cands.iter().copied().enumerate() {
        progress("Checking cropped videos", k + 1, cands.len());
        if of.find(a) == of.find(b) {
            continue;
        }
        let placed = points[a]
            .iter()
            .flat_map(|x| points[b].iter().map(move |y| (x, y)))
            .find_map(|(x, y)| cropmatch::place(x, y));
        let Some((a_small, rect)) = placed else {
            continue;
        };
        let (small, big) = if a_small { (a, b) } else { (b, a) };
        let checkpoint = || progress("Checking cropped videos", 0, cands.len());
        let got = grab(&files[ids[big]], Some(&prints[big].t), &checkpoint);
        if got.is_err() && !out.slow.contains(&ids[big]) {
            out.slow.push(ids[big]);
        }
        let Some(cut) = got.ok().flatten().and_then(|got| region_print(got, &rect)) else {
            continue;
        };
        if let Some(mut m) = compare(&prints[small], &cut).filter(Match::ok) {
            m.how.insert(How::Cropped);
            out.crops
                .push((ids[small], ids[big], cropmatch::share(&rect)));
            join(&mut of, small, big, &m);
        }
    }
    let all: Vec<usize> = (0..n).collect();
    out.groups = of
        .groups(&all)
        .into_iter()
        .map(|(r, g)| {
            (
                g.into_iter().map(|i| ids[i]).collect(),
                label(how.get(&r).unwrap_or(&BTreeSet::new())),
            )
        })
        .collect();
    out
}

#[cfg(test)]
mod patience_tests {
    use super::*;

    #[test]
    fn slow_work_is_left_behind_and_told_to_stop() {
        let quick = with_patience(Duration::from_secs(5), &|| {}, |_| Some(7));
        assert_eq!(quick, Ok(Some(7)));
        let (send, stopped) = mpsc::channel();
        let slow = with_patience(Duration::from_millis(300), &|| {}, move |left| {
            while !left.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            send.send(()).unwrap();
            Some(7)
        });
        assert_eq!(slow, Err(TooSlow));
        stopped.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}
