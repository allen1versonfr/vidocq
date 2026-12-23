use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use eframe::egui::{self, Color32, Pos2, Stroke};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq)]
enum Metric {
    OverallRecall,
    ActiveRecall,
    Precision,
    TimeoutRate,
}

impl Metric {
    fn name(self) -> &'static str {
        match self {
            Self::OverallRecall => "Overall recall",
            Self::ActiveRecall => "Active recall",
            Self::Precision => "Precision",
            Self::TimeoutRate => "Case timeout rate",
        }
    }

    fn value(self, run: &Run) -> Option<f64> {
        let field = match self {
            Self::OverallRecall => "overall_recall",
            Self::ActiveRecall => "active_recall",
            Self::Precision => "precision",
            Self::TimeoutRate => {
                return (run.attempts != 0).then(|| run.timeouts as f64 / run.attempts as f64);
            }
        };
        run.scores[field]
            .as_f64()
            .filter(|n| (0.0..=1.0).contains(n))
    }
}

const METRICS: [Metric; 4] = [
    Metric::OverallRecall,
    Metric::ActiveRecall,
    Metric::Precision,
    Metric::TimeoutRate,
];

#[derive(PartialEq, Eq)]
struct Cohort {
    digest: String,
    supplemental_seed_digest: Option<String>,
    calibration_digest: Option<String>,
    tiers: Vec<String>,
    timeout: u64,
}

struct Run {
    label: String,
    version: String,
    engine: String,
    cohort: Cohort,
    scores: Value,
    tier_scores: Value,
    variant_policy: Option<String>,
    source_order: SystemTime,
    attempts: usize,
    timeouts: usize,
    skipped: usize,
    unfinished: Option<u64>,
    catalog_size: Option<u64>,
    checks: usize,
    elapsed_seconds: f64,
}

impl Run {
    fn engine_family(&self) -> &str {
        if self.engine.starts_with("Native Rust") {
            "Native Rust"
        } else if self.engine.starts_with("Sherlock") {
            "Sherlock"
        } else if self.engine.starts_with("Supplemental API") {
            "Supplemental API"
        } else {
            &self.engine
        }
    }

    fn parse(path: &Path, report: &Value, source_order: SystemTime) -> Option<Self> {
        let digest = report["dataset_sha256"].as_str()?;
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let mut tiers = report["active_tiers"]
            .as_array()?
            .iter()
            .map(|tier| tier.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        tiers.sort();
        tiers.dedup();
        let scores = report["scores"].as_object()?;
        let cases = report["cases"].as_array()?;
        if cases.is_empty() {
            return None;
        }
        let mut attempts = 0;
        let mut timeouts = 0;
        let mut skipped = 0;
        let mut unfinished = Some(0_u64);
        for case in cases {
            match case["status"].as_str()? {
                "no_exact_handle_input" => skipped += 1,
                status => {
                    attempts += 1;
                    timeouts += usize::from(
                        status == "partial_timeout"
                            || status.eq_ignore_ascii_case("Sherlock stopped or timed out."),
                    );
                    unfinished = unfinished
                        .zip(case["unfinished_checks"].as_u64())
                        .and_then(|(total, value)| total.checked_add(value));
                }
            }
        }

        Some(Self {
            label: path.file_stem()?.to_string_lossy().into_owned(),
            version: report["application_version"].as_str()?.to_owned(),
            engine: report["engine"].as_str()?.to_owned(),
            cohort: Cohort {
                digest: digest.to_ascii_lowercase(),
                supplemental_seed_digest: report["supplemental_seed_sha256"]
                    .as_str()
                    .map(str::to_owned),
                calibration_digest: report["calibration_sha256"].as_str().map(str::to_owned),
                tiers,
                timeout: report["request_timeout_seconds"].as_u64()?,
            },
            scores: Value::Object(scores.clone()),
            tier_scores: report["tier_scores"].clone(),
            variant_policy: report["variant_policy"].as_str().map(str::to_owned),
            source_order,
            attempts,
            timeouts,
            skipped,
            unfinished,
            catalog_size: report["catalog_size"].as_u64(),
            checks: cases
                .iter()
                .filter_map(|case| case["checks"].as_array())
                .map(Vec::len)
                .sum(),
            elapsed_seconds: cases
                .iter()
                .filter_map(|case| case["elapsed_seconds"].as_f64())
                .sum(),
        })
    }
}

fn load(dir: &Path) -> std::io::Result<(Vec<Run>, usize)> {
    let mut runs = Vec::new();
    let mut ignored = 0;
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if !item.file_type()?.is_file()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let metadata = item.metadata()?;
        if metadata.len() > 32 * 1024 * 1024 {
            ignored += 1;
            continue;
        }
        let run = std::fs::read(&path)
            .ok()
            .and_then(|bytes| {
                serde_json::from_slice::<Value>(
                    bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
                )
                .ok()
            })
            .and_then(|report| Run::parse(&path, &report, metadata.modified().ok()?));
        if let Some(run) = run {
            runs.push(run);
        } else {
            ignored += 1;
        }
    }
    runs.sort_by(|a, b| {
        a.source_order
            .cmp(&b.source_order)
            .then(a.label.cmp(&b.label))
    });
    Ok((runs, ignored))
}

pub fn verify_loaded(folder: &Path, smoke_report: &Path) -> Result<(), String> {
    let (runs, _) = load(folder).map_err(|error| error.to_string())?;
    if runs.is_empty() {
        return Err("Dashboard found no saved benchmark reports.".into());
    }
    let mut result: Value =
        serde_json::from_slice(&std::fs::read(smoke_report).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    result["loaded_benchmark_runs"] = runs.len().into();
    std::fs::write(smoke_report, result.to_string()).map_err(|error| error.to_string())
}

pub struct Dashboard {
    folder: String,
    runs: Vec<Run>,
    selected: usize,
    metric: Metric,
    status: String,
}

impl Dashboard {
    pub fn new(folder: PathBuf) -> Self {
        let mut dashboard = Self {
            folder: folder.to_string_lossy().into_owned(),
            runs: Vec::new(),
            selected: 0,
            metric: Metric::ActiveRecall,
            status: String::new(),
        };
        if folder.is_dir() {
            dashboard.reload();
        }
        dashboard
    }

    fn reload(&mut self) {
        match load(Path::new(self.folder.trim().trim_matches('"'))) {
            Ok((runs, ignored)) => {
                self.selected = runs.len().saturating_sub(1);
                self.status = format!("{} benchmark runs", runs.len());
                if ignored != 0 {
                    self.status.push_str(&format!(
                        " · {ignored} unrelated or unreadable JSON files skipped"
                    ));
                }
                self.runs = runs;
            }
            Err(error) => {
                self.runs.clear();
                self.selected = 0;
                self.status = format!("Couldn't read report folder. {error}");
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Accuracy scores");
        ui.label("Local report folder");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.folder)
                    .desired_width((ui.available_width() - 90.0).max(120.0)),
            );
            if ui.button("Load reports").clicked() {
                self.reload();
            }
        });
        if !self.status.is_empty() {
            ui.weak(&self.status);
        }

        let Some(current) = self.runs.get(self.selected) else {
            ui.label("Choose the folder containing saved Vidocq benchmark JSON reports.");
            return;
        };
        let previous = self.runs[..self.selected].iter().rev().find(|run| {
            run.cohort == current.cohort && run.engine_family() == current.engine_family()
        });
        ui.label(format!("Active tiers: {}", current.cohort.tiers.join(", ")));
        if let Some(policy) = &current.variant_policy {
            ui.label(if policy == "structural-v2" {
                "Variant policy: Expanded (experimental)"
            } else {
                "Variant policy: Conservative"
            });
        }
        if current.tier_scores.is_object() {
            ui.label(format!(
                "Exact-handle recall {} · Variant recall {}",
                percent(current.tier_scores["exact_handle"]["recall"].as_f64()),
                percent(current.tier_scores["handle_variant"]["recall"].as_f64())
            ));
        }
        ui.add_space(12.0);
        ui.heading(format!("v{} · {}", current.version, current.engine));
        ui.horizontal_wrapped(|ui| {
            ui.weak(&current.label);
            ui.weak(format!(
                "{} timeouts / {} attempted · {} skipped",
                current.timeouts, current.attempts, current.skipped
            ));
            if let Some(unfinished) = current.unfinished {
                ui.weak(format!("{unfinished} unfinished checks"));
            }
        });

        egui::Grid::new("benchmark_summary")
            .spacing([22.0, 8.0])
            .show(ui, |ui| {
                for metric in METRICS {
                    ui.strong(metric.name());
                }
                ui.end_row();
                for metric in METRICS {
                    ui.label(
                        egui::RichText::new(percent(metric.value(current)))
                            .size(21.0)
                            .strong(),
                    );
                }
                ui.end_row();
                for metric in METRICS {
                    let delta = previous
                        .and_then(|run| metric.value(run))
                        .zip(metric.value(current))
                        .map(|(before, after)| format!("{:+.1} pp", (after - before) * 100.0));
                    ui.label(delta.as_deref().unwrap_or("—"));
                }
                ui.end_row();
            });
        if let Some(previous) = previous {
            ui.weak(format!(
                "Change versus v{} · {} · {}",
                previous.version, previous.engine, previous.label
            ));
        } else {
            ui.weak("A comparable earlier run is needed to show changes.");
        }

        if let Some(other) = self.runs.iter().rev().find(|run| {
            run.version == current.version
                && run.cohort == current.cohort
                && run.engine_family() != current.engine_family()
        }) {
            ui.collapsing("Compare engines for this version", |ui| {
                egui::Grid::new("engine_comparison")
                    .striped(true)
                    .spacing([18.0, 5.0])
                    .show(ui, |ui| {
                        ui.strong("Metric");
                        ui.strong(&current.engine);
                        ui.strong(&other.engine);
                        ui.end_row();
                        let catalog = |run: &Run| {
                            run.catalog_size
                                .map_or("—".into(), |count| count.to_string())
                        };
                        for (label, a, b) in [
                            ("Supported platforms", catalog(current), catalog(other)),
                            (
                                "Completed checks",
                                current.checks.to_string(),
                                other.checks.to_string(),
                            ),
                            (
                                "Total scan time",
                                format!("{:.1}s", current.elapsed_seconds),
                                format!("{:.1}s", other.elapsed_seconds),
                            ),
                            (
                                "Overall recall",
                                percent(Metric::OverallRecall.value(current)),
                                percent(Metric::OverallRecall.value(other)),
                            ),
                            (
                                "Active recall",
                                percent(Metric::ActiveRecall.value(current)),
                                percent(Metric::ActiveRecall.value(other)),
                            ),
                            (
                                "Precision",
                                percent(Metric::Precision.value(current)),
                                percent(Metric::Precision.value(other)),
                            ),
                        ] {
                            ui.label(label);
                            ui.label(a);
                            ui.label(b);
                            ui.end_row();
                        }
                    });
                ui.label("Total time reflects each engine's catalog size.");
            });
        }

        let comparable: Vec<_> = self
            .runs
            .iter()
            .filter(|run| {
                run.cohort == current.cohort && run.engine_family() == current.engine_family()
            })
            .collect();
        ui.separator();
        egui::ComboBox::from_id_salt("benchmark_metric")
            .selected_text(self.metric.name())
            .show_ui(ui, |ui| {
                for metric in METRICS {
                    ui.selectable_value(&mut self.metric, metric, metric.name());
                }
            });
        trend(ui, &comparable, self.metric);
        ui.weak("Trend uses the same engine family, answer-key checksum, tiers, and timeout. Runs are ordered by file modification time.");
        ui.separator();
        egui::ScrollArea::both().show(ui, |ui| {
            egui::Grid::new("benchmark_history")
                .striped(true)
                .spacing([15.0, 6.0])
                .show(ui, |ui| {
                    for label in [
                        "Run",
                        "Version",
                        "Engine",
                        "Overall recall",
                        "Active recall",
                        "Precision",
                        "Timeouts",
                    ] {
                        ui.strong(label);
                    }
                    ui.end_row();
                    for (index, run) in self.runs.iter().enumerate().rev() {
                        ui.selectable_value(&mut self.selected, index, &run.label);
                        ui.label(&run.version);
                        ui.label(&run.engine);
                        ui.label(percent(Metric::OverallRecall.value(run)));
                        ui.label(percent(Metric::ActiveRecall.value(run)));
                        ui.label(percent(Metric::Precision.value(run)));
                        ui.label(format!("{}/{}", run.timeouts, run.attempts));
                        ui.end_row();
                    }
                });
        });
    }
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |value| format!("{:.1}%", value * 100.0))
}

fn trend(ui: &mut egui::Ui, runs: &[&Run], metric: Metric) {
    let (response, painter) = ui.allocate_painter(
        egui::vec2(ui.available_width(), 133.0),
        egui::Sense::hover(),
    );
    let rect = response.rect.shrink2(egui::vec2(34.0, 12.0));
    let grid = ui.visuals().widgets.noninteractive.bg_stroke.color;
    let accent = Color32::from_rgb(108, 188, 233);
    for (fraction, label) in [(0.0, "0%"), (0.5, "50%"), (1.0, "100%")] {
        let y = egui::lerp(rect.bottom()..=rect.top(), fraction);
        painter.hline(rect.x_range(), y, Stroke::new(1.0_f32, grid));
        painter.text(
            Pos2::new(rect.left() - 5.0, y),
            egui::Align2::RIGHT_CENTER,
            label,
            egui::FontId::proportional(10.0),
            ui.visuals().text_color(),
        );
    }
    let mut previous = None;
    let mut hover = None;
    for (index, run) in runs.iter().enumerate() {
        let Some(value) = metric.value(run) else {
            previous = None;
            continue;
        };
        let fraction = if runs.len() == 1 {
            0.5
        } else {
            index as f32 / (runs.len() - 1) as f32
        };
        let point = Pos2::new(
            egui::lerp(rect.left()..=rect.right(), fraction),
            egui::lerp(rect.bottom()..=rect.top(), value as f32),
        );
        if let Some(last) = previous {
            painter.line_segment([last, point], Stroke::new(2.0_f32, accent));
        }
        painter.circle_filled(point, 4.0, accent);
        if response
            .hover_pos()
            .is_some_and(|cursor| cursor.distance(point) < 12.0)
        {
            hover = Some(format!(
                "v{} · {}\n{} · {}",
                run.version,
                run.label,
                metric.name(),
                percent(Some(value))
            ));
        }
        previous = Some(point);
    }
    if let Some(hover) = hover {
        response.on_hover_text(hover);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_and_current_timeouts_are_counted_without_using_private_case_content() {
        let report = json!({
            "application_version":"0.1.0", "engine":"Sherlock",
            "dataset_sha256":"a".repeat(64), "active_tiers":["exact_handle"],
            "request_timeout_seconds":120, "scores":{"precision":0.0,"active_recall":0.6},
            "cases":[{"status":"complete"},{"status":"Sherlock stopped or timed out."},
                     {"status":"partial_timeout","unfinished_checks":7},{"status":"no_exact_handle_input"}]
        });
        let run = Run::parse(Path::new("sample.json"), &report, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!((run.attempts, run.timeouts, run.skipped), (3, 2, 1));
        assert_eq!(Metric::TimeoutRate.value(&run), Some(2.0 / 3.0));
        assert_eq!(Metric::ActiveRecall.value(&run), Some(0.6));
        assert_eq!(Metric::OverallRecall.value(&run), None);
        assert_eq!(run.unfinished, None);
    }
}
