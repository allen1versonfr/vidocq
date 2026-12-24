//! CleanSweep's engine: finds duplicate photos and videos in the subfolders of one folder.

// The numbers and shapes follow Pillow and OpenCV, so that both give the same pixels.
#![allow(
    clippy::excessive_precision,
    clippy::type_complexity,
    clippy::manual_clamp,
    clippy::chunks_exact_to_as_chunks
)]

pub mod activity;
pub mod cache;
pub mod cropmatch;
pub mod cv;
pub mod dates;
pub mod decode;
pub mod meta;
pub mod orb_pattern;
pub mod photos;
pub mod pil;
pub mod remove;
pub mod scan;
pub mod server;
pub mod session;
pub mod union;
pub mod videos;

use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Called with (stage, done, total) throughout a scan, from any thread.
pub type Progress<'a> = &'a (dyn Fn(&str, usize, usize) + Sync);

/// `f` over all items on all cores, results in order, reporting progress.
pub fn par_progress<T: Sync, R: Send>(
    progress: Progress,
    stage: &str,
    items: &[T],
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let done = AtomicUsize::new(0);
    items
        .par_iter()
        .map(|i| {
            let r = f(i);
            progress(stage, done.fetch_add(1, Ordering::Relaxed) + 1, items.len());
            r
        })
        .collect()
}
