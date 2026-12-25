//! The "Import a report" page: turns a report from a people-search site into leads to click.

use eframe::egui;
use rusqlite::Connection;

use crate::{
    broker_report::{self, Fact, Kind, Report},
    job::Job,
    people::{self, Member},
    phone,
    search_box::What,
};

#[derive(Default)]
pub struct BrokerReportPage {
    link: String,
    text: String,
    problem: String,
    document: Job<String>,
    /// The last import stays until the next one or until Vidocq is closed.
    report: Option<Report>,
}

/// Where a lead can be looked up.
fn lookup(kind: Kind) -> What {
    match kind {
        Kind::Name | Kind::Relative => What::Name,
        Kind::Phone => What::Phone,
        Kind::Email => What::Email,
        Kind::Address => What::Address,
    }
}

/// How a lead is kept under a person. People hold no emails and no other names.
fn member(fact: &Fact) -> Option<Member> {
    match fact.kind {
        Kind::Phone => Some(Member::Phone {
            number: phone::facts(&fact.text, "").ok()?.number,
        }),
        Kind::Address => Some(Member::Address {
            address: fact.text.clone(),
        }),
        Kind::Name | Kind::Email | Kind::Relative => None,
    }
}

impl BrokerReportPage {
    fn load(&mut self, ctx: &egui::Context) {
        self.problem.clear();
        match broker_report::export_url(&self.link) {
            Some(url) => self.document.start(ctx, move || broker_report::fetch(url)),
            None => {
                self.problem = "That's not a link to a Google Doc. It starts with https://docs.google.com/document/d/. You can also paste the text below.".into();
            }
        }
    }

    /// Returns what to look up, when a lead was clicked. `region` is the country of phone
    /// numbers without a code.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        region: &str,
        status: &mut String,
    ) -> Option<(What, String)> {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui, database, region, status))
            .inner
    }

    fn contents(
        &mut self,
        ui: &mut egui::Ui,
        database: Option<&Connection>,
        region: &str,
        status: &mut String,
    ) -> Option<(What, String)> {
        ui.heading("Import a report");
        ui.label("Paste a report from a people-search site, as JSON or as plain text, or load it from a Google Doc.");
        let busy = self.document.busy();
        match self.document.answer.take() {
            Some(Ok(text)) => {
                self.report = Some(Report::read(&text, region));
                self.text = text;
            }
            Some(Err(problem)) => self.problem = format!("{problem}."),
            None => {}
        }
        let mut load = false;
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Google Doc link");
            let field = ui
                .add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.link)
                        .hint_text("https://docs.google.com/document/d/…")
                        .desired_width(420.0),
                )
                .labelled_by(label.id);
            load = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            load |= ui
                .add_enabled(!busy, egui::Button::new("Load the document"))
                .clicked();
            if busy {
                ui.spinner();
            }
        });
        ui.weak("It must be shared with everyone who has the link. Only the link is sent, and only to Google.");
        if load && !busy {
            self.load(ui.ctx());
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        let label = ui.label("Text of the report");
        egui::ScrollArea::vertical()
            .id_salt("report_text")
            .max_height(220.0)
            .show(ui, |ui| {
                ui.add_enabled(
                    !busy,
                    egui::TextEdit::multiline(&mut self.text)
                        .hint_text("Paste the report here")
                        .desired_rows(8)
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(label.id);
            });
        let button = egui::Button::new(egui::RichText::new("Find leads").size(17.0))
            .min_size(egui::vec2(130.0, 36.0));
        if ui.add_enabled(!busy, button).clicked() {
            self.problem.clear();
            self.report = Some(Report::read(&self.text, region));
        }
        let country = phone::country(region).map_or(region, |country| country.name);
        ui.weak(format!("Phone numbers without a country code are read as numbers from: {country}. The Phone number page has the list to change it."));
        let report = self.report.as_ref()?;
        show_report(ui, report, database, status)
    }
}

fn show_report(
    ui: &mut egui::Ui,
    report: &Report,
    database: Option<&Connection>,
    status: &mut String,
) -> Option<(What, String)> {
    ui.separator();
    ui.strong(report.summary());
    if report.damaged {
        ui.colored_label(
            super::caution_color(ui),
            "This looks like JSON, but a part is missing or damaged. Vidocq read it as plain text, so check that nothing is left out.",
        );
    }
    if report.facts.is_empty() {
        return None;
    }
    ui.heading("Leads from this report");
    ui.label("Leads, not proof. These reports are often out of date and mix up people with the same name. Click one to look it up.");
    if ui.button("Copy JSON").clicked() {
        ui.ctx().copy_text(format!("{:#}", report.to_json()));
    }
    let new_name = report.of(Kind::Name).next();
    let mut wanted = None;
    for kind in Kind::ALL {
        let count = report.of(kind).count();
        if count == 0 {
            continue;
        }
        ui.add_space(6.0);
        ui.strong(format!("{} ({count})", kind.heading()));
        for (index, fact) in report.of(kind).enumerate() {
            ui.push_id((kind.heading(), index), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.link(&fact.text).clicked() {
                        wanted = Some((lookup(kind), fact.text.clone()));
                    }
                    ui.weak(format!("From: {}", fact.from.join("; ")));
                    if let Some(database) = database
                        && let Some(member) = member(fact)
                        && let Some(message) = people::menu(
                            ui,
                            database,
                            &member,
                            new_name.map_or(&fact.text, |name| &name.text),
                        )
                    {
                        *status = message;
                    }
                });
            });
        }
    }
    wanted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_link_is_explained_and_nothing_is_loaded() {
        let mut page = BrokerReportPage {
            link: "https://example.org/report".into(),
            ..BrokerReportPage::default()
        };
        page.load(&egui::Context::default());
        assert!(page.problem.contains("not a link to a Google Doc"));
        assert!(!page.document.busy());
    }

    #[test]
    fn every_lead_opens_a_page_that_can_read_it() {
        let report = Report::read(
            "Jane Doe\n202-555-0100\njane@example.org\n12 Oak St, Joplin, MO\nRelatives: John Doe",
            "US",
        );
        assert_eq!(report.facts.len(), 5);
        for fact in &report.facts {
            let plan = crate::search_box::plan(&fact.text, None, "GB").unwrap();
            assert_eq!(plan.others[0], (lookup(fact.kind), fact.text.clone()));
        }
        let members: Vec<_> = report.facts.iter().filter_map(member).collect();
        assert_eq!(
            members,
            [
                Member::Phone {
                    number: "+12025550100".into()
                },
                Member::Address {
                    address: "12 Oak St, Joplin, MO".into()
                },
            ]
        );
    }

    #[test]
    fn the_page_draws_the_leads() {
        let mut page = BrokerReportPage {
            report: Some(Report::read("Jane Doe\n202-555-0100", "US")),
            ..BrokerReportPage::default()
        };
        let output = egui::Context::default().run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(page.show(ui, None, "US", &mut String::new()).is_none());
            });
        });
        let shown: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        for wanted in ["Found 1 name, 1 phone.", "+1 202-555-0100", "From: line 2"] {
            assert!(
                shown.iter().any(|text| text == wanted),
                "{wanted}: {shown:?}"
            );
        }
    }
}
