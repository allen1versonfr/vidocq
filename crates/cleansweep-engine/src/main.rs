//! CleanSweep's engine as a program.
//!
//!   cleansweep-engine FOLDER [--apply] [--all-files] [--no-similar]
//!       Lists duplicates. A dry run unless --apply is given. Only identical files are ever moved; look-alike photos
//!       and videos are listed for you to check in the app.
//!
//!   cleansweep-engine serve [--cache FILE]
//!       For the app's window. Reads one JSON request per line, {"id": 1, "method": "scan", "args": [...]}, and writes
//!       one JSON answer per line, {"id": 1, "result": ...} or {"id": 1, "error": "..."}. Ends when its input closes.

use base64::Engine as _;
use engine::remove::{remove_copy, Removed};
use engine::scan::{check_folder, scan, Kind, Scan, TRASH_NAME};
use engine::server::{playable, MediaServer};
use engine::session::Session;
use engine::{decode, meta};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

const THUMB: usize = 520; // preview size in pixels (longest side)
const USAGE: &str = "cleansweep-engine FOLDER [--apply] [--all-files] [--no-similar] [--json]";

fn main() -> ExitCode {
    // Damaged photos make their decoder panic, which is caught where it happens: no need to print each one.
    if std::env::var_os("CLEANSWEEP_DEBUG").is_none() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    // Leave some of the PC free for whatever else is running.
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads((cores * 3 / 4).max(1))
        .build_global();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "serve") {
        let cache = args
            .iter()
            .position(|a| a == "--cache")
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from);
        return serve(cache);
    }
    let (flags, folders): (Vec<&String>, Vec<&String>) =
        args.iter().partition(|a| a.starts_with("--"));
    let known = ["--apply", "--all-files", "--no-similar", "--json"];
    // An unknown option stops here rather than being ignored: a mistyped one could change what gets moved.
    if folders.len() != 1 || flags.iter().any(|f| !known.contains(&f.as_str())) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let has = |f: &str| flags.iter().any(|a| *a == f);
    let root = match dunce::canonicalize(folders[0]) {
        Ok(r) if r.is_dir() => r,
        _ => {
            println!("Not a folder: {}", folders[0]);
            return ExitCode::FAILURE;
        }
    };
    match scan(
        &root,
        has("--all-files"),
        !has("--no-similar"),
        &[],
        &|_, _, _| {},
        None,
    ) {
        Err(e) => {
            println!("Couldn't scan: {e}");
            ExitCode::FAILURE
        }
        Ok(s) if has("--json") && !has("--apply") => {
            println!("{}", as_json(&s));
            ExitCode::SUCCESS
        }
        Ok(s) => list(&s, has("--apply")),
    }
}

fn use_bin() -> bool {
    std::env::var_os("CLEANSWEEP_NO_BIN").is_none() // set by the tests, so they never fill the real Recycle Bin
}

fn as_json(s: &Scan) -> Value {
    let groups: Vec<Value> = s
        .groups
        .iter()
        .map(|g| {
            let members: Vec<Vec<String>> = g.members.iter().map(|m| m.iter().map(|f| s.rel(*f)).collect()).collect();
            json!({"kind": g.kind.name(), "diff": g.pixel_diff, "detail": g.detail, "note": g.note, "members": members})
        })
        .collect();
    let pixels: serde_json::Map<String, Value> = (0..s.files.len())
        .map(|f| (s.rel(f), json!(s.meta[f].pixels())))
        .collect();
    json!({"groups": groups, "pixels": pixels})
}

fn list(s: &Scan, apply: bool) -> ExitCode {
    println!(
        "Scanned {} files in {} folders, {} duplicate sets.",
        s.files.len(),
        s.folders.len(),
        s.groups.len()
    );
    let (mut moved, mut freed, mut aside, mut failed) = (0, 0u64, 0, 0);
    for g in &s.groups {
        let files = s.alive(g);
        if g.kind == Kind::Similar {
            println!("\nLOOK-ALIKE (not moved, check in the app): {}", g.note);
            files.iter().for_each(|f| println!("  {}", s.rel(*f)));
            continue;
        }
        println!("\nKEEP  {}", s.rel(files[0]));
        for f in &files[1..] {
            println!("  dup {}", s.rel(*f));
            if apply {
                match remove_copy(&s.root, &s.files[*f], use_bin()) {
                    Ok(how) => aside += (how == Removed::Moved) as usize,
                    Err(e) => {
                        println!("      couldn't be moved: {e}");
                        failed += 1;
                        continue;
                    }
                }
            }
            moved += 1;
            freed += s.meta[*f].size;
        }
    }
    let mb = freed as f64 / (1024.0 * 1024.0);
    if apply {
        println!(
            "\nSent {} identical copies to the Recycle Bin ({mb:.1} MB removed in all).",
            moved - aside
        );
        if aside > 0 {
            println!(
                "{aside} were on a drive without a Recycle Bin, so they're in {}.",
                s.root.join(TRASH_NAME).display()
            );
        }
    } else {
        println!("\nDry run: {moved} identical copies ({mb:.1} MB) would go to the Recycle Bin. Run again with --apply to do it.");
    }
    if failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

// ---------------------------------------------------------------- for the app's window

struct Api {
    session: Arc<Session>,
    media: Arc<MediaServer>,
    thumbs: Mutex<VecDeque<(String, Value)>>,
    cache: Option<PathBuf>,
}

impl Api {
    fn call(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        let text = |i: usize| {
            args.get(i)
                .and_then(Value::as_str)
                .ok_or(format!("{method}: argument {} should be text", i + 1))
        };
        let flag = |i: usize| {
            args.get(i).and_then(Value::as_bool).ok_or(format!(
                "{method}: argument {} should be true or false",
                i + 1
            ))
        };
        let set = || {
            args.first()
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .ok_or(format!("{method}: which set?"))
        };
        // What the page shows when a merge fails.
        let told = |r: Result<Value, String>| match r {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v
            }
            Err(e) => json!({"ok": false, "error": e}),
        };
        let s = &self.session;
        Ok(match method {
            "capabilities" => {
                json!({"video": decode::video_available(), "heif": decode::heif_available(),
                                     "version": env!("CARGO_PKG_VERSION")})
            }
            "scan" => self.scan(text(0)?, flag(1)?, flag(2)?),
            "status" => s.status(),
            "overview" => s.overview()?,
            "group" => s.group(set()?)?,
            "set_dry_run" => {
                s.set_dry_run(flag(0)?);
                Value::Null
            }
            "merge" => told(s.merge(set()?, text(1)?)),
            "merge_all_exact" => told(s.merge_all_exact()),
            "skip" => {
                s.skip(set()?);
                Value::Null
            }
            "summary" => s.summary(),
            "thumb" => self.thumb(text(0)?),
            "media" => {
                let p = Path::new(text(0)?);
                if s.knows(p) && p.is_file() {
                    let video = meta::is_video(p);
                    json!({"ok": true, "url": self.media.url(p), "video": video, "playable": !video || playable(p)})
                } else {
                    json!({"ok": false, "error": "That file is no longer where the scan found it."})
                }
            }
            _ => return Err(format!("unknown method {method}")),
        })
    }

    fn scan(&self, folder: &str, all_files: bool, similar: bool) -> Value {
        let root = match check_folder(folder, all_files) {
            Ok(root) => root,
            Err(error) => return json!({"ok": false, "error": error}),
        };
        let shown = root.to_string_lossy().into_owned();
        if self
            .session
            .start(root, all_files, similar, vec![], self.cache.clone())
        {
            self.thumbs.lock().unwrap().clear();
            self.media.forget_all();
        }
        json!({"ok": true, "root": shown})
    }

    fn thumb(&self, path: &str) -> Value {
        let find =
            |t: &VecDeque<(String, Value)>| t.iter().find(|(p, _)| p == path).map(|t| t.1.clone());
        if let Some(v) = find(&self.thumbs.lock().unwrap()) {
            return v;
        }
        let v = match decode::thumbnail(Path::new(path), THUMB) {
            Some(d) => json!(format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(d)
            )),
            None => Value::Null,
        };
        let mut t = self.thumbs.lock().unwrap();
        if t.len() >= 300 {
            t.pop_front();
        }
        t.push_back((path.into(), v.clone()));
        v
    }
}

fn serve(cache: Option<PathBuf>) -> ExitCode {
    let media = match MediaServer::start() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("Couldn't start the viewer's file server: {e}");
            return ExitCode::FAILURE;
        }
    };
    let api = Arc::new(Api {
        session: Arc::new(Session::new(use_bin())),
        media,
        thumbs: Mutex::default(),
        cache,
    });
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let mut running = vec![];
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let (api, out) = (api.clone(), out.clone());
        running.retain(|t: &std::thread::JoinHandle<()>| !t.is_finished());
        // Each request on its own thread: a slow preview doesn't hold up the progress bar.
        running.push(std::thread::spawn(move || {
            let ask: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let args = ask["args"].as_array().cloned().unwrap_or_default();
            let method = ask["method"].as_str().unwrap_or("");
            let r =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| api.call(method, &args)))
                    .unwrap_or_else(|_| Err(format!("{method} failed unexpectedly")));
            let answer = match r {
                Ok(v) => json!({"id": ask["id"], "result": v}),
                Err(e) => json!({"id": ask["id"], "error": e}),
            };
            let mut o = out.lock().unwrap();
            let _ = writeln!(o, "{answer}").and_then(|_| o.flush());
        }));
    }
    // The window closed. A merge under way finishes its files first; a scan just stops.
    for t in running {
        let _ = t.join();
    }
    ExitCode::SUCCESS
}
