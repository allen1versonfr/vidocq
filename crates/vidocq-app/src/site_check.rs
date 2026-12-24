//! "Test all sites": asks every site about an account that exists and one that does not.

use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use eframe::egui;
use serde_json::{Value, json};
use vidocq_core::SearchRequest;

use crate::{investigation, native, sites};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Broken,
    NoAnswer,
    NeedsKey,
    Works,
}

struct Tested {
    name: &'static str,
    health: Health,
    reason: String,
    offline: bool,
}

/// What a check of a known account says about the site.
fn judge(check: &Value) -> (Health, String) {
    let outcome = check["outcome"].as_str().unwrap_or_default();
    let (health, reason) = match (outcome, check["control"].as_str()) {
        ("match", Some("passed")) => (Health::Works, "Finds real accounts, rejects made-up ones"),
        ("match", _) => (
            Health::Works,
            "Finds real accounts, but doesn't clearly say when there is none",
        ),
        _ if check.get("reliability_reason").is_some() => {
            (Health::Broken, "Says yes to made-up names too")
        }
        ("not_found", _) => (
            Health::Broken,
            "Can't find an account that should exist. The site has probably changed",
        ),
        ("authentication_required", _) => {
            (Health::NeedsKey, "Only works after you set up an API key")
        }
        ("indeterminate" | "unsupported_username" | "unsupported_method", _) => (
            Health::Broken,
            "Gives answers Vidocq doesn't understand. The site has probably changed",
        ),
        _ => (Health::NoAnswer, investigation::describe(check)),
    };
    (health, reason.into())
}

fn test_site(site: &'static sites::Site, cancel: &AtomicBool) -> Tested {
    let request = SearchRequest {
        usernames: vec![site.known.clone()],
        platforms: vec![site.name.clone()],
        timeout_seconds: 12,
    };
    let reply = native::search(&request, cancel, &|_, _| {});
    let offline = reply
        .as_ref()
        .is_ok_and(|reply| reply["checks"][0]["outcome"] == "network_error");
    let (health, reason) = match reply {
        Ok(reply) => judge(&reply["checks"][0]),
        Err(error) => (Health::NoAnswer, error),
    };
    Tested {
        name: &site.name,
        health,
        reason,
        offline,
    }
}

#[derive(Default)]
pub struct SiteCheckPanel {
    tested: Vec<Tested>,
    running: Option<mpsc::Receiver<Tested>>,
    cancel: Arc<AtomicBool>,
    unticked: bool,
}

/// Tests every site and sends each answer as soon as it is there.
fn test_all(
    cancel: &Arc<AtomicBool>,
    answered: impl Fn() + Clone + Send + 'static,
) -> mpsc::Receiver<Tested> {
    let (sender, receiver) = mpsc::channel();
    for site in sites::all() {
        let (sender, cancel, answered) = (sender.clone(), cancel.clone(), answered.clone());
        thread::spawn(move || {
            let _ = sender.send(test_site(site, &cancel));
            answered();
        });
    }
    receiver
}

/// Tests every site without a window and writes the answers for the weekly report.
pub fn write_report(path: &Path) -> Result<(), String> {
    let mut tested: Vec<_> = test_all(&Arc::default(), || {}).iter().collect();
    tested.sort_by_key(|site| site.name.to_lowercase());
    let sites: Vec<_> = tested
        .iter()
        .map(|site| {
            let health = match site.health {
                Health::Broken => "broken",
                Health::NoAnswer => "no_answer",
                Health::NeedsKey => "needs_key",
                Health::Works => "works",
            };
            json!({"name":site.name,"health":health,"reason":site.reason})
        })
        .collect();
    let report = json!({"version":env!("CARGO_PKG_VERSION"),"sites":sites});
    fs::write(path, report.to_string()).map_err(|error| error.to_string())
}

impl SiteCheckPanel {
    fn start(&mut self, ctx: &egui::Context) {
        self.cancel = Arc::new(AtomicBool::new(false));
        self.tested.clear();
        self.unticked = false;
        let ctx = ctx.clone();
        self.running = Some(test_all(&self.cancel, move || ctx.request_repaint()));
    }

    fn receive(&mut self) {
        let Some(receiver) = &self.running else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok(tested) => self.tested.push(tested),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        self.running = None;
        self.tested
            .sort_by_key(|site| (site.health, site.name.to_lowercase()));
    }

    /// Returns sites the person chose to leave out of searches.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Vec<&'static str> {
        self.receive();
        ui.heading("Test all sites");
        ui.label(
            "Websites change, and then a check can stop working. This asks every site about an \
             account that exists and a made-up one, so you can see which sites you can trust today.",
        );
        ui.horizontal(|ui| {
            let button = egui::Button::new("Test all sites now");
            if ui.add_enabled(self.running.is_none(), button).clicked() {
                self.start(ui.ctx());
            }
            if self.running.is_some() {
                ui.spinner();
                ui.label(format!(
                    "{} of {} tested",
                    self.tested.len(),
                    sites::all().len()
                ));
            }
        });
        if self.tested.is_empty() {
            return Vec::new();
        }
        let count = |health| self.tested.iter().filter(|s| s.health == health).count();
        let broken = count(Health::Broken);
        let mut untick = Vec::new();
        if self.running.is_none() {
            if self
                .tested
                .iter()
                .all(|site| site.offline || site.health == Health::NeedsKey)
            {
                ui.colored_label(ui.visuals().error_fg_color, super::OFFLINE);
            }
            ui.strong(format!(
                "{} working · {broken} broken · {} gave no answer right now · {} need a key",
                count(Health::Works),
                count(Health::NoAnswer),
                count(Health::NeedsKey)
            ));
            if broken > 0 && !self.unticked {
                if ui.button("Leave broken sites out of my searches").clicked() {
                    self.unticked = true;
                    untick = self
                        .tested
                        .iter()
                        .filter(|site| site.health == Health::Broken)
                        .map(|site| site.name)
                        .collect();
                }
            } else if self.unticked {
                ui.label("Done. You can tick them again on the Search page, under More options.");
            }
        }
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("site_health")
                    .striped(true)
                    .spacing([22.0, 6.0])
                    .show(ui, |ui| {
                        for site in &self.tested {
                            let visuals = ui.visuals();
                            let (label, color) = match site.health {
                                Health::Works => ("Working", super::good_color(ui)),
                                Health::Broken => ("Broken", visuals.error_fg_color),
                                Health::NoAnswer => ("No answer", super::caution_color(ui)),
                                Health::NeedsKey => ("Needs a key", visuals.weak_text_color()),
                            };
                            ui.label(site.name);
                            ui.colored_label(color, label);
                            ui.label(&site.reason);
                            ui.end_row();
                        }
                    });
            });
        untick
    }
}

impl Drop for SiteCheckPanel {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_wrong_answers_count_as_broken() {
        for (check, expected) in [
            (json!({"outcome":"match","control":"passed"}), Health::Works),
            (
                json!({"outcome":"match","control":"unclear"}),
                Health::Works,
            ),
            (
                json!({"outcome":"indeterminate","control":"failed","reliability_reason":"x"}),
                Health::Broken,
            ),
            (json!({"outcome":"not_found"}), Health::Broken),
            (json!({"outcome":"indeterminate"}), Health::Broken),
            (json!({"outcome":"blocked"}), Health::NoAnswer),
            (json!({"outcome":"network_error"}), Health::NoAnswer),
            (
                json!({"outcome":"authentication_required"}),
                Health::NeedsKey,
            ),
        ] {
            assert_eq!(judge(&check).0, expected, "{check}");
        }
    }
}
