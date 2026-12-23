# CleanSweep engine (Rust)

Everything CleanSweep does apart from its window: scanning, matching, merging, dates, the cache between scans, previews and the viewer's file server. It isn't connected to the app yet: `app.py` still uses the Python engine.

- `cleansweep-engine FOLDER` lists duplicates (a dry run; `--apply` moves identical copies).
- `cleansweep-engine serve` is for the app's window: one JSON request per line in, one JSON answer per line out. The methods and answers match `Api` in `app.py`, so `ui/` can stay as it is.

## Files

| File | What it does |
| --- | --- |
| `pil.rs`, `cv.rs` | Picture operations that give Pillow's and OpenCV's exact results. The match thresholds were tuned on those. |
| `decode.rs`, `meta.rs` | Open photos and videos; read dates, camera and size. |
| `photos.rs`, `cropmatch.rs`, `videos.rs` | Look-alike photos, crops and videos. |
| `scan.rs`, `cache.rs` | One scan of a folder, and what's remembered between scans. |
| `session.rs`, `dates.rs`, `remove.rs` | Merging: dates, the Recycle Bin and `_duplicates`. |
| `server.rs`, `main.rs` | The viewer's file server, the command line and `serve`. |

Video needs `opencv_videoio_ffmpeg*_64.dll` from the `opencv-python-headless` package. HEIC needs `libheif-*.dll` and the other `lib*.dll` files beside it from `pillow-heif`. They go next to the program, in its `libs` folder, or in a folder listed in `CLEANSWEEP_LIBS`. Without them, those formats are skipped.

## Different from the Python version

- A file that changed since the scan stops the merge instead of being removed.
- A file already in `_duplicates` is never replaced; the new one gets a number.

- Edited crops close to the limit can score slightly differently, because lining up two photos involves random tries.

## Build and test

`cargo build --release --bins --examples`, then, with the app's Python environment:

- `python tests/test_engine.py`: the engine's behaviour
- `python tests/compare_primitives.py`, `compare_decoding.py`: against Pillow and OpenCV
- `python tests/compare_engines.py [random SEED | folder PATH]`, `compare_screens.py`: against the Python engine
