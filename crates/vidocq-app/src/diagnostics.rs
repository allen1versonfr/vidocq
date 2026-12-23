use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use serde_json::{Value, json};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use super::{Engine, SearchOutput};

#[derive(Clone, Copy, Default)]
struct Usage {
    resident_bytes: u64,
    cpu_percent: f32,
    processes: usize,
    peak_resident_bytes: u64,
    peak_cpu_percent: f32,
    sampled: bool,
}

pub struct ResourceSampler {
    usage: Arc<Mutex<Usage>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ResourceSampler {
    pub fn new() -> Self {
        let usage = Arc::new(Mutex::new(Usage::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let current = Arc::clone(&usage);
        let cancelled = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut system = System::new();
            let root = Pid::from_u32(std::process::id());
            while !cancelled.load(Ordering::Relaxed) {
                system.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing().with_cpu().with_memory(),
                );
                let mut included = BTreeSet::from([root]);
                loop {
                    let descendants: Vec<_> = system
                        .processes()
                        .iter()
                        .filter_map(|(pid, process)| {
                            (!included.contains(pid)
                                && process
                                    .parent()
                                    .is_some_and(|parent| included.contains(&parent)))
                            .then_some(*pid)
                        })
                        .collect();
                    if descendants.is_empty() {
                        break;
                    }
                    included.extend(descendants);
                }
                let processes: Vec<_> = included
                    .iter()
                    .filter_map(|pid| system.process(*pid))
                    .collect();
                let resident_bytes = processes.iter().map(|process| process.memory()).sum();
                let cpu_percent = processes
                    .iter()
                    .map(|process| process.cpu_usage())
                    .sum::<f32>();
                if let Ok(mut last) = current.lock() {
                    *last = Usage {
                        resident_bytes,
                        cpu_percent,
                        processes: processes.len(),
                        peak_resident_bytes: last.peak_resident_bytes.max(resident_bytes),
                        peak_cpu_percent: last.peak_cpu_percent.max(cpu_percent),
                        sampled: !processes.is_empty(),
                    };
                }
                thread::park_timeout(Duration::from_secs(1));
            }
        });
        Self {
            usage,
            stop,
            thread: Some(handle),
        }
    }

    fn usage(&self) -> Usage {
        *self.usage.lock().unwrap()
    }

    pub fn report(&self) -> Value {
        let usage = self.usage();
        json!({
            "sample_interval_seconds":1,
            "measurement":"sum_of_resident_process_memory",
            "sampled":usage.sampled,
            "peak_resident_bytes":usage.peak_resident_bytes,
            "peak_cpu_percent":usage.peak_cpu_percent
        })
    }
}

impl Drop for ResourceSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
struct Scan {
    engine: String,
    status: String,
    elapsed_seconds: f64,
    outcomes: BTreeMap<String, usize>,
    unfinished: u64,
}

fn scan_summary(scan: &Scan) -> Value {
    json!({"elapsed_seconds":scan.elapsed_seconds,"outcomes":scan.outcomes,"unfinished_checks":scan.unfinished})
}

impl Scan {
    fn completed(engine: &str, elapsed: Duration, result: &SearchOutput) -> Self {
        // Unfinished checks are placeholders, reported by their own count.
        let outcomes = summarize(
            result
                .checks
                .iter()
                .filter(|check| check["outcome"] != "unfinished"),
        );
        Self {
            engine: engine.to_owned(),
            status: if result.timed_out {
                "Partial timeout"
            } else {
                "Complete"
            }
            .into(),
            elapsed_seconds: elapsed.as_secs_f64(),
            outcomes,
            unfinished: result.unfinished,
        }
    }
}

fn summarize<'a>(checks: impl IntoIterator<Item = &'a Value>) -> BTreeMap<String, usize> {
    let mut outcomes = BTreeMap::new();
    for check in checks {
        let outcome = match check["outcome"].as_str().unwrap_or("") {
            name @ ("match"
            | "not_found"
            | "blocked"
            | "rate_limited"
            | "network_error"
            | "request_timeout"
            | "unavailable"
            | "authentication_required"
            | "unsupported_username"
            | "unsupported_method"
            | "indeterminate"
            | "worker_error"
            | "engine_failed") => name,
            _ => "other",
        };
        *outcomes.entry(outcome.to_owned()).or_insert(0) += 1;
    }
    outcomes
}

struct StoredBenchmark {
    scan: Scan,
    peak_memory: Option<u64>,
    peak_cpu: Option<f64>,
}

fn latest_benchmark(folder: &Path) -> Option<StoredBenchmark> {
    let mut files: Vec<_> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|item| {
            let path = item.path();
            let metadata = item.metadata().ok()?;
            (metadata.is_file()
                && metadata.len() <= 32 * 1024 * 1024
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json")))
            .then(|| (metadata.modified().ok(), path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    for (_, path) in files {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(report) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(cases) = report["cases"].as_array() else {
            continue;
        };
        let (Some(engine), Some(version)) = (
            report["engine"].as_str(),
            report["application_version"].as_str(),
        ) else {
            continue;
        };
        if !report["dataset_sha256"].is_string() || cases.is_empty() {
            continue;
        }
        let attempted = cases
            .iter()
            .filter(|case| case["status"] != "no_exact_handle_input")
            .count();
        let complete = cases
            .iter()
            .filter(|case| case["status"] == "complete")
            .count();
        return Some(StoredBenchmark {
            scan: Scan {
                engine: format!("{engine} · Vidocq v{version}"),
                status: format!("{complete}/{attempted} completed cases"),
                elapsed_seconds: cases
                    .iter()
                    .filter_map(|case| case["elapsed_seconds"].as_f64())
                    .sum(),
                outcomes: summarize(
                    cases
                        .iter()
                        .filter_map(|case| case["checks"].as_array())
                        .flatten(),
                ),
                unfinished: cases
                    .iter()
                    .filter_map(|case| case["unfinished_checks"].as_u64())
                    .sum(),
            },
            peak_memory: report["resource_usage"]["peak_resident_bytes"].as_u64(),
            peak_cpu: report["resource_usage"]["peak_cpu_percent"].as_f64(),
        });
    }
    None
}

type Health = Vec<(Engine, Result<Value, String>, f64)>;

pub struct Diagnostics {
    resources: ResourceSampler,
    scan: Option<Scan>,
    report_folder: PathBuf,
    benchmark: Option<StoredBenchmark>,
    benchmark_loaded: bool,
    health: Health,
    pending: Option<mpsc::Receiver<Health>>,
    health_cancel: Arc<AtomicBool>,
    health_thread: Option<thread::JoinHandle<()>>,
    export_path: String,
    export_status: String,
}

impl Diagnostics {
    pub fn new(report_folder: PathBuf) -> Self {
        Self {
            resources: ResourceSampler::new(),
            scan: None,
            report_folder,
            benchmark: None,
            benchmark_loaded: false,
            health: Vec::new(),
            pending: None,
            health_cancel: Arc::new(AtomicBool::new(false)),
            health_thread: None,
            export_path: String::new(),
            export_status: String::new(),
        }
    }

    fn redacted_report(&self, database_available: bool) -> Value {
        let health: Vec<_> = self.health.iter().map(|(engine, result, duration)| {
            json!({"engine":engine.name(),"version":engine.version(),"ready":result.is_ok(),"elapsed_seconds":duration})
        }).collect();
        json!({
            "application_version":env!("CARGO_PKG_VERSION"),
            "operating_system":std::env::consts::OS,
            "architecture":std::env::consts::ARCH,
            "history_connected":database_available,
            "engine_health":health,
            "resource_usage":self.resources.report(),
            "last_search":self.scan.as_ref().map(scan_summary),
            "latest_benchmark":self.benchmark.as_ref().map(|benchmark| json!({
                "scan":scan_summary(&benchmark.scan),
                "peak_memory":benchmark.peak_memory,
                "peak_cpu":benchmark.peak_cpu,
            }))
        })
    }

    pub fn record(&mut self, engine: &str, elapsed: Duration, result: Result<&SearchOutput, &str>) {
        self.scan = Some(match result {
            Ok(result) => Scan::completed(engine, elapsed, result),
            Err(error) => Scan {
                engine: engine.to_owned(),
                status: if error == "Search cancelled." {
                    "Cancelled"
                } else {
                    "Engine failed"
                }
                .into(),
                elapsed_seconds: elapsed.as_secs_f64(),
                ..Scan::default()
            },
        });
    }

    fn refresh_health(&mut self, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        self.health_cancel.store(false, Ordering::Relaxed);
        let cancelled = Arc::clone(&self.health_cancel);
        self.health_thread = Some(thread::spawn(move || {
            let results = [Engine::Sherlock, Engine::Native, Engine::Supplemental]
                .into_iter()
                .map(|engine| {
                    let start = Instant::now();
                    let result = engine.health(&cancelled);
                    (engine, result, start.elapsed().as_secs_f64())
                })
                .collect();
            let _ = sender.send(results);
            repaint.request_repaint();
        }));
        self.pending = Some(receiver);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, search_running: bool, database_available: bool) {
        ui.heading("Diagnostics");
        ui.label(concat!("Vidocq v", env!("CARGO_PKG_VERSION")));
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.separator();
            ui.horizontal(|ui| {
                ui.heading("Engine health");
                if ui.add_enabled(self.pending.is_none() && !search_running,
                    egui::Button::new("Refresh health")).clicked()
                {
                    self.refresh_health(ui.ctx());
                }
                if self.pending.is_some() { ui.spinner(); }
            });
            if self.health.is_empty() && self.pending.is_none() && !search_running {
                self.refresh_health(ui.ctx());
            }
            if let Some(receiver) = &self.pending {
                match receiver.try_recv() {
                    Ok(results) => { self.health = results; self.pending = None; }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.health = vec![(Engine::Sherlock, Err("Health task stopped".into()), 0.0)];
                        self.pending = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if self.pending.is_none() && let Some(handle) = self.health_thread.take() {
                let _ = handle.join();
            }
            egui::Grid::new("engine_health").striped(true).spacing([20.0, 8.0]).show(ui, |ui| {
                for h in ["Engine", "Version", "Status", "Platforms", "Check time"] { ui.strong(h); }
                ui.end_row();
                for (engine, result, duration) in &self.health {
                    ui.label(engine.name());
                    ui.label(engine.version());
                    match result {
                        Ok(details) => {
                            ui.label("Ready");
                            ui.label(details["platforms"].as_array().map_or(0, Vec::len).to_string());
                        }
                        Err(_) => { ui.label("Unavailable"); ui.label("—"); }
                    }
                    ui.label(format!("{duration:.2}s"));
                    ui.end_row();
                }
            });
            ui.weak("Health checks validate engine startup and the catalog. Site availability varies.");
            ui.label(if database_available { "Local history: connected" } else { "Local history: unavailable" });

            ui.add_space(10.0);
            ui.separator();
            ui.heading("Process resources");
            let usage = self.resources.usage();
            let mb = |bytes| bytes as f64 / (1024.0 * 1024.0);
            egui::Grid::new("resource_usage").spacing([24.0, 6.0]).show(ui, |ui| {
                ui.strong("CPU");
                ui.strong("Resident memory");
                ui.strong("Processes");
                ui.end_row();
                if usage.sampled {
                    ui.heading(format!("{:.1}%", usage.cpu_percent));
                    ui.heading(format!("{:.1} MiB", mb(usage.resident_bytes)));
                    ui.heading(usage.processes.to_string());
                    ui.end_row();
                    ui.label(format!("Peak {:.1}%", usage.peak_cpu_percent));
                    ui.label(format!("Peak {:.1} MiB", mb(usage.peak_resident_bytes)));
                    ui.end_row();
                } else {
                    ui.label("Sampling…");
                    ui.end_row();
                }
            });
            ui.weak("Vidocq and its current child processes, sampled every second. CPU uses one logical core as 100%; resident memory can include shared pages.");

            ui.add_space(10.0);
            ui.separator();
            ui.heading("Last search");
            if search_running {
                ui.label("Search in progress; totals update when it returns.");
            }
            if let Some(scan) = &self.scan {
                ui.label(format!("{} · {} · {:.1}s", scan.engine, scan.status, scan.elapsed_seconds));
                ui.label(format!("{} completed checks · {} unfinished",
                    scan.outcomes.values().sum::<usize>(), scan.unfinished));
                egui::Grid::new("network_breakdown").striped(true).spacing([24.0, 5.0]).show(ui, |ui| {
                    for (label, key) in [
                        ("Matches", "match"), ("Profile not found", "not_found"),
                        ("Network errors", "network_error"), ("Request timeouts", "request_timeout"),
                        ("Blocked", "blocked"), ("Rate limited", "rate_limited"),
                        ("Authentication required", "authentication_required"), ("Unavailable", "unavailable"), ("Unsupported username", "unsupported_username"),
                        ("Unsupported method", "unsupported_method"), ("Indeterminate", "indeterminate"),
                        ("Worker errors", "worker_error"), ("Other", "other"),
                    ] {
                        ui.label(label);
                        ui.label(scan.outcomes.get(key).copied().unwrap_or_default().to_string());
                        ui.end_row();
                    }
                });
            } else {
                ui.label("Run a search to populate network outcomes.");
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.heading("Latest local benchmark");
                if ui.button("Reload report").clicked() { self.benchmark_loaded = false; }
            });
            if !self.benchmark_loaded {
                self.benchmark = latest_benchmark(&self.report_folder);
                self.benchmark_loaded = true;
            }
            if let Some(benchmark) = &self.benchmark {
                let scan = &benchmark.scan;
                ui.label(format!("{} · {} · {:.1}s", scan.engine, scan.status, scan.elapsed_seconds));
                ui.label(format!("{} checks · {} network errors · {} request timeouts · {} unfinished",
                    scan.outcomes.values().sum::<usize>(),
                    scan.outcomes.get("network_error").copied().unwrap_or_default(),
                    scan.outcomes.get("request_timeout").copied().unwrap_or_default(),
                    scan.unfinished));
                ui.label(format!("Peak memory {} · Peak CPU {}",
                    benchmark.peak_memory.map_or("—".into(), |bytes| format!("{:.1} MiB", mb(bytes))),
                    benchmark.peak_cpu.map_or("—".into(), |percent| format!("{percent:.1}%"))));
            } else {
                ui.label("No benchmark report found in the local folder.");
            }
            ui.separator();
            ui.heading("Diagnostic export");
            ui.label("Export aggregate health and resource statistics to a new local JSON file.");
            ui.text_edit_singleline(&mut self.export_path);
            if ui.add_enabled(!self.export_path.trim().is_empty(), egui::Button::new("Export redacted diagnostics")).clicked() {
                let diagnostic = self.redacted_report(database_available);
                self.export_status = crate::export::write_json(Path::new(self.export_path.trim()), &diagnostic)
                    .map(|_| "Diagnostic report exported.".into()).unwrap_or_else(|error| error.to_string());
            }
            ui.weak(&self.export_status);
        });
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}

impl Drop for Diagnostics {
    fn drop(&mut self) {
        self.health_cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.health_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_summary_distinguishes_errors_and_timeouts_and_omits_handles() {
        let result = SearchOutput {
            rows: Vec::new(),
            unavailable: 3,
            unfinished: 2,
            timed_out: true,
            checks: vec![
                json!({"outcome":"network_error","username":"private"}),
                json!({"outcome":"request_timeout","username":"private"}),
                json!({"outcome":"blocked","username":"private"}),
            ],
        };
        let scan = Scan::completed("Sherlock", Duration::from_secs(2), &result);
        assert_eq!(scan.outcomes["network_error"], 1);
        assert_eq!(scan.outcomes["request_timeout"], 1);
        assert_eq!(scan.outcomes["blocked"], 1);
        assert_eq!(scan.unfinished, 2);
        assert_eq!(scan.status, "Partial timeout");
        assert!(!scan.outcomes.contains_key("private"));
        let summary = scan_summary(&scan).to_string();
        assert!(!summary.contains("private"));
        assert!(summary.contains("network_error"));
    }

    #[test]
    fn exported_report_omits_raw_engine_errors_and_benchmark_metadata() {
        let mut diagnostics = Diagnostics::new(PathBuf::from("private-report-path"));
        diagnostics.health = vec![(Engine::Sherlock, Err("private-error-details".into()), 1.0)];
        diagnostics.benchmark = Some(StoredBenchmark {
            scan: Scan {
                engine: "private-engine-metadata".into(),
                status: "private-status".into(),
                ..Scan::default()
            },
            peak_memory: Some(123),
            peak_cpu: None,
        });
        let report = diagnostics.redacted_report(true);
        assert_eq!(report["history_connected"], true);
        assert_eq!(report["engine_health"][0]["ready"], false);
        assert_eq!(report["latest_benchmark"]["peak_memory"], 123);
        assert!(!report.to_string().contains("private-"));
    }
}
