//! The "Car" page: what a car is, its recalls, and its owner where a public record names one.
//! Registration records of private cars are closed by law in the US (DPPA). The records used here
//! are published by the authorities: taxi and hire car licenses, rental listings and truck checks.

use std::{collections::BTreeMap, thread};

use eframe::egui;
use reqwest::blocking::Client;
use serde_json::Value;

use crate::{
    job::Job,
    search_box::Glance,
    sources::{fetch, text},
    website_page::{client, line},
};

const DECODER: &str = "https://vpic.nhtsa.dot.gov/api/vehicles/DecodeVinValuesExtended/";
const RECALLS: &str = "https://api.nhtsa.gov/recalls/recallsByVehicle";
const NEW_YORK: &str = "https://data.cityofnewyork.us/resource/";
const NEW_YORK_STATE: &str = "https://data.ny.gov/resource/";
const TRANSPORT: &str = "https://datahub.transportation.gov/resource/";

#[derive(Clone, Debug, PartialEq)]
enum Question {
    Vin(String),
    Plate(String),
}

/// Somebody a public record connects to the car.
#[derive(Clone, Debug, PartialEq)]
struct Person {
    name: String,
    /// What the record says about them, such as "Owner of a New York City taxi".
    role: String,
    /// Day of the record.
    date: String,
    more: String,
    page: &'static str,
}

#[derive(Debug, Default)]
struct Report {
    facts: Vec<(&'static str, String)>,
    warning: Option<String>,
    recalls: Vec<(String, String)>,
    people: Vec<Person>,
    /// Safety checks in New York State: day, miles and result.
    checks: Vec<(String, String, String)>,
    /// What could not be asked.
    failed: Vec<String>,
}

fn read_question(input: &str) -> Result<Question, String> {
    let code: String = input
        .chars()
        .filter(|letter| !letter.is_whitespace() && *letter != '-')
        .collect::<String>()
        .to_uppercase();
    if !code.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err("Use only letters and numbers.".into());
    }
    match code.len() {
        // The letters I, O and Q are never used, because they look like 1 and 0.
        17 if code.contains(['I', 'O', 'Q']) => {
            Err("A VIN never has the letters I, O or Q. Is one of them the number 1 or 0?".into())
        }
        17 => Ok(Question::Vin(code)),
        2..=8 => Ok(Question::Plate(code)),
        length => Err(format!(
            "A VIN has 17 letters and numbers. This has {length}. A license plate has 8 at most."
        )),
    }
}

/// The ninth place of a North American VIN is calculated from the others.
fn adds_up(vin: &str) -> bool {
    let weights = [8, 7, 6, 5, 4, 3, 2, 10, 0, 9, 8, 7, 6, 5, 4, 3, 2];
    let sum: u32 = vin
        .bytes()
        .zip(weights)
        .map(|(byte, weight)| {
            let value = match byte {
                b'0'..=b'9' => byte - b'0',
                b'A'..=b'H' => byte - b'A' + 1,
                b'J'..=b'R' => byte - b'J' + 1,
                _ => byte.wrapping_sub(b'S') + 2,
            };
            u32::from(value) * weight
        })
        .sum();
    let expected = match sum % 11 {
        10 => b'X',
        rest => b'0' + rest as u8,
    };
    vin.as_bytes()[8] == expected
}

fn read_facts(car: &Value) -> Vec<(&'static str, String)> {
    let get = |key: &str| {
        let text = text(car, key).trim();
        (!text.is_empty() && text != "Not Applicable").then(|| text.to_owned())
    };
    let join = |keys: &[&str], between: &str| {
        let parts: Vec<_> = keys.iter().filter_map(|key| get(key)).collect();
        (!parts.is_empty()).then(|| parts.join(between))
    };
    let engine = [
        get("DisplacementL")
            .and_then(|size| size.parse::<f64>().ok())
            .map(|size| format!("{size:.1} liter")),
        get("EngineCylinders").map(|count| format!("{count} cylinders")),
        get("EngineHP")
            .and_then(|power| power.parse::<f64>().ok())
            .map(|power| format!("{power:.0} hp")),
        get("FuelTypePrimary"),
        get("ElectrificationLevel"),
    ];
    let engine: Vec<_> = engine.into_iter().flatten().collect();
    [
        ("Car", join(&["ModelYear", "Make", "Model", "Trim"], " ")),
        ("Type", get("BodyClass").or_else(|| get("VehicleType"))),
        ("Doors", get("Doors")),
        ("Engine", (!engine.is_empty()).then(|| engine.join(", "))),
        (
            "Gears",
            join(&["TransmissionStyle", "TransmissionSpeeds"], ", "),
        ),
        ("Wheels driven", get("DriveType")),
        ("Built by", get("Manufacturer")),
        (
            "Factory",
            join(&["PlantCity", "PlantState", "PlantCountry"], ", "),
        ),
    ]
    .into_iter()
    .filter_map(|(name, text)| Some((name, text?)))
    .collect()
}

/// One published list of licensed cars.
struct Register {
    address: &'static str,
    title: &'static str,
    vin: &'static str,
    plate: &'static str,
    name: &'static str,
    date: &'static str,
    role: &'static str,
}

const REGISTERS: [Register; 5] = [
    Register {
        address: "8wbx-tsch",
        title: "New York City hire cars",
        vin: "vehicle_vin_number",
        plate: "dmv_license_plate_number",
        name: "name",
        date: "last_date_updated",
        role: "Holds the license of this New York City hire car (Uber, Lyft and others)",
    },
    Register {
        address: "rhe8-mgbb",
        title: "New York City taxis",
        vin: "vehicle_vin_number",
        plate: "dmv_license_plate_number",
        name: "name",
        date: "last_updated_date",
        role: "Owner of this New York City taxi",
    },
    Register {
        address: "jgtb-hmpg",
        title: "New York City taxis out of service",
        vin: "vehicle_vin_number",
        plate: "dmv_license_plate_number",
        name: "name",
        date: "last_updated_date",
        role: "Owner of this New York City taxi, now out of service",
    },
    Register {
        address: "yhuu-4pt3",
        title: "New York City green taxis",
        vin: "vehicle_vin_number",
        plate: "dmv_license_plate_number",
        name: "name",
        date: "date_updated",
        role: "Holds the license of this New York City green taxi",
    },
    Register {
        address: "afs9-v7xx",
        title: "New York car sharing",
        vin: "vin",
        plate: "plate_number",
        name: "peer_to_peer_company_name",
        date: "peer_to_peer_vehicle_added_date",
        role: "The owner rents this car out through this company. The record doesn't name the owner",
    },
];

fn rows(client: &Client, address: &str, question: String) -> Result<Vec<Value>, String> {
    let answer = fetch(
        client
            .get(address)
            .query(&[("$where", question.as_str()), ("$limit", "50")]),
    )?;
    answer
        .as_array()
        .cloned()
        .ok_or_else(|| crate::sources::UNREADABLE.into())
}

fn day(time: &str) -> String {
    time.get(..10).unwrap_or(time).to_owned()
}

fn ask_register(
    client: &Client,
    register: &Register,
    question: &Question,
) -> Result<Vec<Person>, String> {
    let (field, code) = match question {
        Question::Vin(vin) => (register.vin, vin),
        Question::Plate(plate) => (register.plate, plate),
    };
    let (base, page) = if register.address == "afs9-v7xx" {
        (NEW_YORK_STATE, "https://data.ny.gov/d/afs9-v7xx")
    } else {
        (
            NEW_YORK,
            match register.address {
                "8wbx-tsch" => "https://data.cityofnewyork.us/d/8wbx-tsch",
                "rhe8-mgbb" => "https://data.cityofnewyork.us/d/rhe8-mgbb",
                "jgtb-hmpg" => "https://data.cityofnewyork.us/d/jgtb-hmpg",
                _ => "https://data.cityofnewyork.us/d/yhuu-4pt3",
            },
        )
    };
    let rows = rows(
        client,
        &format!("{base}{}.json", register.address),
        format!("{field}='{code}'"),
    )?;
    Ok(rows
        .iter()
        .filter(|row| {
            text(row, field).eq_ignore_ascii_case(code) && !text(row, register.name).is_empty()
        })
        .map(|row| {
            let mut more = Vec::new();
            match question {
                Question::Vin(_) => {
                    more.push(format!("New York plate {}", text(row, register.plate)))
                }
                Question::Plate(_) => more.push(format!("VIN {}", text(row, register.vin))),
            }
            if !text(row, "base_name").is_empty() {
                more.push(format!("drives for {}", text(row, "base_name")));
            }
            Person {
                name: text(row, register.name).to_owned(),
                role: register.role.into(),
                date: day(text(row, register.date)),
                more: more.join(", "),
                page,
            }
        })
        .collect())
}

/// Trucks and buses are checked at the roadside, and the report names the company.
fn ask_transport(client: &Client, question: &Question) -> Result<Vec<Person>, String> {
    let (field, code) = match question {
        Question::Vin(vin) => ("insp_unit_vehicle_id_number", vin),
        Question::Plate(plate) => ("insp_unit_license", plate),
    };
    let units = rows(
        client,
        &format!("{TRANSPORT}wt8s-2hbx.json"),
        format!("{field}='{code}'"),
    )?;
    // The report number, and what it says about the vehicle.
    let vehicles: BTreeMap<_, _> = units
        .iter()
        .filter(|unit| text(unit, field).eq_ignore_ascii_case(code))
        .map(|unit| (text(unit, "inspection_id"), unit))
        .filter(|(id, _)| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        .collect();
    if vehicles.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = vehicles.keys().map(|id| format!("'{id}'")).collect();
    let reports = rows(
        client,
        &format!("{TRANSPORT}fx4q-ay7w.json"),
        format!("inspection_id in({})", ids.join(",")),
    )?;
    Ok(read_transport(
        &vehicles,
        &reports,
        matches!(question, Question::Vin(_)),
    ))
}

fn read_transport(
    vehicles: &BTreeMap<&str, &Value>,
    reports: &[Value],
    by_vin: bool,
) -> Vec<Person> {
    let mut people: Vec<Person> = Vec::new();
    let mut reports: Vec<_> = reports.iter().collect();
    reports.sort_by_key(|report| std::cmp::Reverse(text(report, "insp_date")));
    for report in reports {
        let name = text(report, "insp_carrier_name");
        let Some(unit) = vehicles.get(text(report, "inspection_id")) else {
            continue;
        };
        let state = text(unit, "insp_unit_license_state");
        let vehicle = if by_vin {
            format!("{state} plate {}", text(unit, "insp_unit_license"))
        } else {
            format!(
                "{state} plate, VIN {}",
                text(unit, "insp_unit_vehicle_id_number")
            )
        };
        // One line for each company and vehicle, with the latest report.
        if name.is_empty()
            || people
                .iter()
                .any(|person| person.name == name && person.more.contains(&vehicle))
        {
            continue;
        }
        let date = text(report, "insp_date");
        let date = match (date.get(..4), date.get(4..6), date.get(6..8)) {
            (Some(year), Some(month), Some(day)) => format!("{year}-{month}-{day}"),
            _ => date.to_owned(),
        };
        people.push(Person {
            name: name.to_owned(),
            role: "Company that ran this truck or bus at a roadside check. It may have been rented"
                .into(),
            date,
            more: format!(
                "{vehicle}, from {} {}, company number (USDOT) {}",
                text(report, "insp_carrier_city"),
                text(report, "insp_carrier_state"),
                text(report, "dot_number"),
            ),
            page: "https://datahub.transportation.gov/d/fx4q-ay7w",
        });
    }
    people
}

fn ask_recalls(client: &Client, car: &Value) -> Result<Vec<(String, String)>, String> {
    let (make, model, year) = (
        text(car, "Make"),
        text(car, "Model"),
        text(car, "ModelYear"),
    );
    if make.is_empty() || model.is_empty() || year.is_empty() {
        return Ok(Vec::new());
    }
    let mut recalls = Vec::new();
    // Some models have two names, such as NPR/NPR-HD.
    for model in model.split('/') {
        let question = [("make", make), ("model", model), ("modelYear", year)];
        match fetch(client.get(RECALLS).query(&question)) {
            Ok(answer) => recalls.extend(read_recalls(&answer)?),
            // This is how it says that there are none.
            Err(problem) if problem.ends_with("error 400") => {}
            Err(problem) => return Err(problem),
        }
    }
    recalls.sort();
    recalls.dedup();
    recalls.reverse();
    Ok(recalls)
}

/// What is wrong, starting with the day, and the whole story.
fn read_recalls(answer: &Value) -> Result<Vec<(String, String)>, String> {
    Ok(answer["results"]
        .as_array()
        .ok_or(crate::sources::UNREADABLE)?
        .iter()
        .map(|recall| {
            // It writes 19/03/2021 for March 19.
            let date = text(recall, "ReportReceivedDate");
            let parts: Vec<_> = date.split('/').collect();
            let date = match parts[..] {
                [day, month, year] => format!("{year}-{month}-{day}"),
                _ => date.to_owned(),
            };
            (
                format!("{date} {}", text(recall, "Component")),
                text(recall, "Summary").to_owned(),
            )
        })
        .collect())
}

fn ask_checks(client: &Client, vin: &str) -> Result<Vec<(String, String, String)>, String> {
    let rows = rows(
        client,
        &format!("{NEW_YORK_STATE}vezn-fmmk.json"),
        format!("vin='{vin}'"),
    )?;
    let mut checks: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                day(text(row, "inspection_date")),
                text(row, "odometer_reading").to_owned(),
                text(row, "safety_inspection_result").to_lowercase(),
            )
        })
        .collect();
    checks.sort();
    checks.dedup();
    checks.reverse();
    Ok(checks)
}

fn look_up(question: &Question) -> Result<Report, String> {
    let client = &client()?;
    let mut report = Report::default();
    let mut failed = Vec::new();
    thread::scope(|scope| {
        let registers: Vec<_> = REGISTERS
            .iter()
            .map(|register| {
                (
                    register.title,
                    scope.spawn(move || ask_register(client, register, question)),
                )
            })
            .chain([(
                "Truck and bus checks",
                scope.spawn(move || ask_transport(client, question)),
            )])
            .collect();
        if let Question::Vin(vin) = question {
            let checks = scope.spawn(move || ask_checks(client, vin));
            match fetch(
                client
                    .get(format!("{DECODER}{vin}"))
                    .query(&[("format", "json")]),
            ) {
                Ok(answer) => {
                    let car = &answer["Results"][0];
                    report.facts = read_facts(car);
                    match ask_recalls(client, car) {
                        Ok(recalls) => report.recalls = recalls,
                        Err(problem) => failed.push(format!("Recalls: {problem}")),
                    }
                }
                Err(problem) => failed.push(format!("What car it is: {problem}")),
            }
            // Only cars for North America have to add up.
            if !adds_up(vin) && vin.as_bytes()[0].is_ascii_digit() && vin.as_bytes()[0] < b'6' {
                report.warning = Some(
                    "This VIN doesn't add up. There is probably a typing mistake in it.".into(),
                );
            }
            match checks.join() {
                Ok(Ok(checks)) => report.checks = checks,
                Ok(Err(problem)) => failed.push(format!("New York safety checks: {problem}")),
                Err(_) => failed.push("New York safety checks".into()),
            }
        }
        for (title, register) in registers {
            match register.join() {
                Ok(Ok(people)) => report.people.extend(people),
                Ok(Err(problem)) => failed.push(format!("{title}: {problem}")),
                Err(_) => failed.push(title.into()),
            }
        }
    });
    report.failed = failed;
    Ok(report)
}

/// Whether this can be a VIN, and whether that is sure.
pub fn looks_like_vin(input: &str) -> Option<bool> {
    let Ok(Question::Vin(code)) = read_question(input) else {
        return None;
    };
    // European ones have no check digit, but nearly all end with a number.
    let numbered = code[13..].bytes().all(|byte| byte.is_ascii_digit());
    let letters = code.bytes().any(|byte| byte.is_ascii_uppercase());
    let sure = letters && adds_up(&code);
    (sure || (letters && numbered)).then_some(sure)
}

#[derive(Default)]
pub struct CarPage {
    input: String,
    asked: Option<Question>,
    job: Job<Report>,
}

impl CarPage {
    /// Looks up a car that was typed into the search box.
    pub fn open(&mut self, ctx: &egui::Context, code: String) {
        self.input = code;
        self.start(ctx);
    }

    fn start(&mut self, ctx: &egui::Context) {
        match read_question(&self.input) {
            Ok(question) => {
                self.asked = Some(question.clone());
                self.job.start(ctx, move || look_up(&question));
            }
            Err(problem) => self.job.fail(problem),
        }
    }

    pub fn glance(&mut self) -> Glance {
        let busy = self.job.busy();
        let text = match &self.job.answer {
            Some(Ok(report)) => match (report.people.first(), report.facts.is_empty()) {
                (Some(person), _) => format!("{}: {}", person.role, person.name),
                (None, false) => "What car it is was found, but not whose.".into(),
                (None, true) => "Nothing found in the records that answered.".into(),
            },
            Some(Err(problem)) => problem.clone(),
            None => String::new(),
        };
        Glance {
            title: format!("Car: {}", self.input),
            text,
            busy,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let busy = self.job.busy();
        ui.heading("What car is it, and whose?");
        ui.label("Type the VIN, the 17 letters and numbers behind the windshield and on the papers. A US license plate also works, but only for taxis, hire cars and trucks.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("For example: 1HGCM82633A004352")
                .font(egui::TextStyle::Heading)
                .desired_width(420.0),
        );
        let mut go = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let button = egui::Button::new(egui::RichText::new("Look it up").size(17.0))
            .min_size(egui::vec2(130.0, 36.0));
        go |= ui.add_enabled(!busy, button).clicked();
        if go && !busy {
            self.start(ui.ctx());
        }
        ui.weak("Vidocq asks US government records. The owner is not told.");
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Asking the records…");
            });
        }
        let Some(answer) = &self.job.answer else {
            return;
        };
        ui.separator();
        match (answer, &self.asked) {
            (Ok(report), Some(question)) => {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| show_report(ui, question, report));
            }
            (Err(problem), _) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
            }
            _ => {}
        }
    }
}

fn show_report(ui: &mut egui::Ui, question: &Question, report: &Report) {
    if let Some(warning) = &report.warning {
        ui.colored_label(super::caution_color(ui), warning);
    }
    ui.heading("Whose is it?");
    for person in &report.people {
        ui.label(egui::RichText::new(&person.name).size(17.0).strong());
        ui.label(format!("{}.", person.role));
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!("Record of {}. {}.", person.date, person.more));
            ui.hyperlink_to("Source", person.page);
        });
        ui.add_space(4.0);
    }
    if report.people.is_empty() {
        if report.failed.is_empty() {
            ui.label("Owner not public.");
        } else {
            ui.label("No owner found in the records that answered.");
        }
        ui.weak("US law keeps the owners of private cars secret. Vidocq looks in public records of New York taxis and hire cars, and of trucks and buses across the US.");
    } else {
        ui.weak("Cars get sold. Look at the date of the record.");
        if matches!(question, Question::Plate(_)) {
            ui.weak("Different states can use the same plate, so compare the state.");
        }
    }
    if let Question::Vin(vin) = question {
        ui.add_space(6.0);
        ui.heading("The car");
        if report.facts.is_empty() {
            ui.label("The US car records don't know this VIN. That is common for cars not made for the US.");
        }
        for (name, text) in &report.facts {
            line(ui, name, text);
        }
        if !report.checks.is_empty() {
            ui.add_space(6.0);
            ui.heading("Safety checks in New York State");
            for (date, miles, result) in &report.checks {
                ui.label(format!("{date}: {miles} miles, {result}"));
            }
        }
        if !report.recalls.is_empty() {
            ui.add_space(6.0);
            egui::CollapsingHeader::new(format!("Recalls for this model ({})", report.recalls.len()))
                .show(ui, |ui| {
                    ui.weak("These are for the model. The link below tells if this very car still needs a repair.");
                    for (title, summary) in &report.recalls {
                        ui.collapsing(title, |ui| ui.label(summary));
                    }
                });
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.hyperlink_to(
                "Open recalls of this car",
                format!("https://www.nhtsa.gov/recalls?vin={vin}"),
            );
            ui.hyperlink_to("Was it reported stolen?", "https://www.nicb.org/vincheck");
        });
    }
    if !report.failed.is_empty() {
        ui.add_space(6.0);
        ui.colored_label(
            super::caution_color(ui),
            format!(
                "Could not be checked: {}. Try again later.",
                report.failed.join("; ")
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn vins_and_plates_are_told_apart() {
        assert_eq!(
            read_question(" 1hgcm82633a004352 ").unwrap(),
            Question::Vin("1HGCM82633A004352".into())
        );
        assert_eq!(
            read_question("T11-7661C").unwrap(),
            Question::Plate("T117661C".into())
        );
        for wrong in ["", "1HGCM82633A00435", "1HGCM82633A0O4352", "A'B12"] {
            assert!(read_question(wrong).is_err(), "{wrong}");
        }
        assert!(adds_up("1HGCM82633A004352"));
        assert!(!adds_up("1HGCM82633A004353"));
        assert!(adds_up("1M8GDM9AXKP042788"));
    }

    #[test]
    fn car_facts_skip_what_is_not_known() {
        let facts = read_facts(&json!({
            "ModelYear": "2003", "Make": "HONDA", "Model": "Accord", "Trim": "",
            "DisplacementL": "2.998832712", "EngineCylinders": "6", "BodyClass": "Not Applicable"
        }));
        assert_eq!(
            facts,
            [
                ("Car", "2003 HONDA Accord".to_owned()),
                ("Engine", "3.0 liter, 6 cylinders".to_owned())
            ]
        );
    }

    #[test]
    fn recalls_start_with_the_day() {
        let answer = json!({"results": [
            {"ReportReceivedDate": "19/03/2021", "Component": "SUSPENSION", "Summary": "Breaks."}
        ]});
        let recall = ("2021-03-19 SUSPENSION".to_owned(), "Breaks.".to_owned());
        assert_eq!(read_recalls(&answer).unwrap(), [recall]);
        assert!(read_recalls(&json!({})).is_err());
    }

    #[test]
    fn each_company_is_named_once_with_its_latest_check() {
        let unit = json!({"insp_unit_license": "ABC123", "insp_unit_license_state": "GA"});
        let vehicles = BTreeMap::from([("1", &unit), ("2", &unit)]);
        let report = |id: &str, date: &str, name: &str| json!({"inspection_id": id, "insp_date": date, "insp_carrier_name": name, "dot_number": "7"});
        let reports = [
            report("1", "20240123", "FIXTURE LLC"),
            report("2", "20250601", "FIXTURE LLC"),
            report("3", "20260101", "OTHER LLC"),
        ];
        let people = read_transport(&vehicles, &reports, true);
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].date, "2025-06-01");
    }

    #[test]
    #[ignore = "asks the real records"]
    fn live_a_car_and_a_company_truck_are_found() {
        let ask = |vin: &str| {
            let report = look_up(&Question::Vin(vin.into())).unwrap();
            assert!(report.failed.is_empty(), "{:?}", report.failed);
            report
        };
        let car = ask("1HGCM82633A004352");
        assert!(car.facts[0].1.contains("Accord"));
        assert!(!car.recalls.is_empty() && car.people.is_empty());
        let truck = ask("54DC4W1C3FS803858");
        assert!(
            truck
                .people
                .iter()
                .any(|person| person.name.contains("TRUGREEN")),
            "{truck:?}"
        );
    }

    #[test]
    #[ignore = "asks the real records"]
    fn live_a_taxi_company_is_found_by_its_car() {
        let client = client().unwrap();
        // Any car of a company, so the test names no person and doesn't age.
        let rows = rows(
            &client,
            &format!("{NEW_YORK}rhe8-mgbb.json"),
            "name like '%LLC'".into(),
        )
        .unwrap();
        let (vin, plate) = (
            text(&rows[0], "vehicle_vin_number"),
            text(&rows[0], "dmv_license_plate_number"),
        );
        for question in [Question::Vin(vin.into()), Question::Plate(plate.into())] {
            let report = look_up(&question).unwrap();
            assert!(
                report
                    .people
                    .iter()
                    .any(|person| person.name.ends_with("LLC")),
                "{report:?}"
            );
        }
    }
}
