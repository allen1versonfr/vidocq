//! The "Bitcoin" page: balance and payments of an address, and its owner if the US sanctions list
//! names one.

use std::{
    collections::HashMap,
    io::Read,
    sync::{Arc, Mutex},
    thread,
};

use eframe::egui;
use reqwest::blocking::Client;
use serde_json::Value;

use crate::{
    clock,
    job::Job,
    search_box::Glance,
    sources::{self, fetch, text},
    website_page::{client, line},
};

/// Two free services that answer the same questions. The second is asked if the first can't.
const CHAINS: [&str; 2] = ["https://blockstream.info/api", "https://mempool.space/api"];
const PRICES: &str = "https://mempool.space/api/v1/historical-price?currency=USD";
const SANCTIONS: [&str; 2] = [
    "https://www.treasury.gov/ofac/downloads/sdn.csv",
    "https://www.treasury.gov/ofac/downloads/sdn_comments.csv",
];
const MAX_LIST: u64 = 64 * 1024 * 1024;

type Owners = HashMap<String, String>;

#[derive(Clone, Debug, PartialEq)]
struct Payment {
    id: String,
    /// Unix time, or nothing while it waits to be confirmed.
    time: Option<i64>,
    /// In satoshi. Negative when the address paid.
    amount: i64,
    /// Where it came from or went to.
    others: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct Report {
    received: i64,
    sent: i64,
    count: u64,
    payments: Vec<Payment>,
    /// Older payments can be asked for.
    more: bool,
    /// Time and dollars for one bitcoin, newest first. Empty if it could not be asked.
    prices: Vec<(i64, f64)>,
    /// Addresses on the sanctions list, or nothing if it could not be asked.
    owners: Option<Arc<Owners>>,
}

fn read_address(input: &str) -> Result<String, String> {
    let input = input.trim();
    let input = input.strip_prefix("bitcoin:").unwrap_or(input);
    let input = input.split('?').next().unwrap_or_default();
    let modern = input
        .get(..3)
        .is_some_and(|start| start.eq_ignore_ascii_case("bc1"));
    let plain = input.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if plain && modern && (14..=74).contains(&input.len()) {
        Ok(input.to_lowercase())
    } else if plain && input.starts_with(['1', '3']) && (26..=35).contains(&input.len()) {
        Ok(input.to_owned())
    } else if plain && input.len() == 64 {
        Err("This is the number of a payment. Type one of the addresses in it instead.".into())
    } else if input.starts_with("0x") {
        Err("This is an Ethereum address. Vidocq can only read Bitcoin addresses.".into())
    } else {
        Err("This is not a Bitcoin address. They start with 1, 3 or bc1.".into())
    }
}

fn ask(client: &Client, path: &str) -> Result<Value, String> {
    let mut problem = String::new();
    for chain in CHAINS {
        match fetch(client.get(format!("{chain}{path}"))) {
            Ok(answer) => return Ok(answer),
            // Both services would say the same.
            Err(error) if error.ends_with("error 400") => {
                return Err(
                    "This is not a real Bitcoin address. Check it for typing mistakes.".into(),
                );
            }
            Err(error) => problem = error,
        }
    }
    Err(format!(
        "The Bitcoin records could not be asked. {problem}."
    ))
}

fn read_payments(address: &str, answer: &Value) -> Option<Vec<Payment>> {
    let mut payments = Vec::new();
    for payment in answer.as_array()? {
        let sum = |outputs: &mut dyn Iterator<Item = &Value>| {
            let (mut own, mut others) = (0_i64, Vec::new());
            for output in outputs {
                let to = text(output, "scriptpubkey_address");
                if to == address {
                    own = own.saturating_add(output["value"].as_i64().unwrap_or(0));
                } else if !to.is_empty() && !others.iter().any(|other| other == to) {
                    others.push(to.to_owned());
                }
            }
            (own, others)
        };
        let (paid, from) = sum(&mut payment["vin"]
            .as_array()?
            .iter()
            .map(|input| &input["prevout"]));
        let (got, to) = sum(&mut payment["vout"].as_array()?.iter());
        let amount = got - paid;
        payments.push(Payment {
            id: text(payment, "txid").to_owned(),
            time: payment["status"]["block_time"].as_i64(),
            amount,
            others: if paid > 0 { to } else { from },
        });
    }
    Some(payments)
}

fn ask_payments(
    client: &Client,
    address: &str,
    after: Option<&str>,
) -> Result<Vec<Payment>, String> {
    let path = match after {
        Some(last) => format!("/address/{address}/txs/chain/{last}"),
        None => format!("/address/{address}/txs"),
    };
    read_payments(address, &ask(client, &path)?).ok_or_else(|| sources::UNREADABLE.into())
}

fn ask_prices(client: &Client) -> Option<Vec<(i64, f64)>> {
    let answer = fetch(client.get(PRICES)).ok()?;
    let mut prices: Vec<_> = answer["prices"]
        .as_array()?
        .iter()
        .filter_map(|price| Some((price["time"].as_i64()?, price["USD"].as_f64()?)))
        .filter(|(_, price)| *price > 0.0)
        .collect();
    prices.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    Some(prices)
}

/// Bitcoin addresses on the list and who they belong to. Long entries go on in the second file,
/// sometimes in the middle of a word.
fn read_owners(list: &str, comments: &str) -> Owners {
    let split = |line: &str| -> Option<(String, String)> {
        let (id, rest) = line.split_once(',')?;
        id.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| (id.to_owned(), rest.to_owned()))
    };
    let mut longer: HashMap<String, String> = HashMap::new();
    for (id, rest) in comments.lines().filter_map(split) {
        let rest = rest.trim_end();
        let rest = rest.strip_prefix('"').unwrap_or(rest);
        longer
            .entry(id)
            .or_default()
            .push_str(rest.strip_suffix('"').unwrap_or(rest));
    }
    let mut owners = HashMap::new();
    for (id, rest) in list.lines().filter_map(split) {
        let mut entry = rest.trim_end().trim_end_matches('"').to_owned();
        if let Some(more) = longer.get(&id) {
            entry.push_str(more);
        }
        let name = entry
            .strip_prefix('"')
            .and_then(|entry| entry.split('"').next())
            .unwrap_or_default()
            .to_owned();
        for part in entry.split("Digital Currency Address - XBT ").skip(1) {
            let address: String = part
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            if read_address(&address).is_ok() && !name.is_empty() {
                owners.insert(address, name.clone());
            }
        }
    }
    owners
}

fn ask_owners(client: &Client) -> Option<Owners> {
    let [list, comments] = SANCTIONS.map(|address| {
        let response = client.get(address).send().ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        response.take(MAX_LIST).read_to_end(&mut body).ok()?;
        Some(String::from_utf8_lossy(&body).into_owned())
    });
    let owners = read_owners(&list?, &comments?);
    (!owners.is_empty()).then_some(owners)
}

/// The list stays the same for a day, so it is only loaded once.
static OWNERS: Mutex<Option<Arc<Owners>>> = Mutex::new(None);

fn owners(client: &Client) -> Option<Arc<Owners>> {
    let mut known = OWNERS.lock().unwrap_or_else(|error| error.into_inner());
    if known.is_none() {
        *known = ask_owners(client).map(Arc::new);
    }
    known.clone()
}

fn look_up(address: &str) -> Result<Report, String> {
    let client = &client()?;
    thread::scope(|scope| {
        let prices = scope.spawn(|| ask_prices(client).unwrap_or_default());
        let owners = scope.spawn(|| owners(client));
        let totals = ask(client, &format!("/address/{address}"))?;
        let payments = ask_payments(client, address, None)?;
        let total = |key: &str| {
            let part = |stats: &str| totals[stats][key].as_i64().unwrap_or(0);
            part("chain_stats").saturating_add(part("mempool_stats"))
        };
        let count = total("tx_count").max(0).unsigned_abs();
        Ok(Report {
            received: total("funded_txo_sum"),
            sent: total("spent_txo_sum"),
            count,
            more: (payments.len() as u64) < count,
            payments,
            prices: prices.join().unwrap_or_default(),
            owners: owners.join().unwrap_or_default(),
        })
    })
}

fn older(address: &str, mut report: Report) -> Result<Report, String> {
    let last = report
        .payments
        .iter()
        .rev()
        .find(|payment| payment.time.is_some())
        .map(|payment| payment.id.clone());
    let found = ask_payments(&client()?, address, last.as_deref())?;
    let before = report.payments.len();
    for payment in found {
        if !report.payments.iter().any(|known| known.id == payment.id) {
            report.payments.push(payment);
        }
    }
    report.more = report.payments.len() > before && (report.payments.len() as u64) < report.count;
    Ok(report)
}

fn bitcoins(satoshi: i64) -> String {
    let size = satoshi.unsigned_abs();
    let text = format!("{}.{:08}", size / 100_000_000, size % 100_000_000);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{}{text} BTC", if satoshi < 0 { "-" } else { "" })
}

/// About how many dollars it was worth at that time.
fn dollars(prices: &[(i64, f64)], satoshi: i64, time: i64) -> Option<String> {
    // Newest first, so this is the last known price before that time.
    let start = prices.partition_point(|(when, _)| *when > time);
    let (_, price) = prices.get(start)?;
    let whole = (satoshi.unsigned_abs() as f64 / 100_000_000.0 * price).round() as u64;
    let digits = whole.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    Some(format!("about ${text}"))
}

pub fn is_address(input: &str) -> bool {
    read_address(input).is_ok()
}

#[derive(Default)]
pub struct BitcoinPage {
    input: String,
    asked: String,
    job: Job<Report>,
}

impl BitcoinPage {
    /// Looks up an address that was typed into the search box.
    pub fn open(&mut self, ctx: &egui::Context, address: String) {
        self.input = address;
        self.start(ctx);
    }

    pub fn glance(&mut self) -> Glance {
        let busy = self.job.busy();
        let text = match &self.job.answer {
            Some(Ok(report)) => format!(
                "{} payments, {} on it now.",
                report.count,
                bitcoins(report.received - report.sent)
            ),
            Some(Err(problem)) => problem.clone(),
            None => String::new(),
        };
        Glance {
            title: format!("Bitcoin address: {}", self.input),
            text,
            busy,
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        match read_address(&self.input) {
            Ok(address) => {
                self.asked.clone_from(&address);
                self.job.start(ctx, move || look_up(&address));
            }
            Err(problem) => self.job.fail(problem),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let busy = self.job.busy();
        ui.heading("Where did the Bitcoin go?");
        ui.label("Type a Bitcoin address to see how much is on it and every payment in and out.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("Starts with 1, 3 or bc1")
                .font(egui::TextStyle::Heading)
                .desired_width(620.0),
        );
        let mut go = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let button = egui::Button::new(egui::RichText::new("Look it up").size(17.0))
            .min_size(egui::vec2(130.0, 36.0));
        go |= ui.add_enabled(!busy, button).clicked();
        if go && !busy {
            self.start(ui.ctx());
        }
        ui.weak("The address is sent to blockstream.info or mempool.space. Its owner is not told.");
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading the payments…");
            });
        }
        let next = match &self.job.answer {
            None => return,
            Some(Err(problem)) => {
                ui.separator();
                ui.colored_label(ui.visuals().error_fg_color, problem);
                return;
            }
            Some(Ok(report)) => {
                ui.separator();
                show_report(ui, &self.asked, report)
            }
        };
        match next {
            Some(Next::Address(address)) => {
                self.input = address;
                self.start(ui.ctx());
            }
            Some(Next::Older) => {
                if let Some(Ok(report)) = self.job.answer.take() {
                    let address = self.asked.clone();
                    self.job.start(ui.ctx(), move || older(&address, report));
                }
            }
            None => {}
        }
    }
}

enum Next {
    Address(String),
    Older,
}

fn show_report(ui: &mut egui::Ui, asked: &str, report: &Report) -> Option<Next> {
    let now = clock::unix() as i64;
    let worth = |satoshi: i64, time: i64| {
        dollars(&report.prices, satoshi, time).map_or_else(
            || bitcoins(satoshi),
            |dollars| format!("{} ({dollars})", bitcoins(satoshi)),
        )
    };
    ui.strong(asked);
    let owner = |address: &str| {
        report
            .owners
            .as_ref()
            .and_then(|owners| owners.get(address))
    };
    match (owner(asked), &report.owners) {
        (Some(name), _) => {
            line(ui, "Owner", name);
            ui.colored_label(
                super::caution_color(ui),
                "On the US sanctions list. Paying this address can be a crime.",
            );
        }
        (None, Some(_)) => line(
            ui,
            "Owner",
            "Not public. It isn't on the US sanctions list.",
        ),
        (None, None) => line(
            ui,
            "Owner",
            "Not known. The US sanctions list could not be checked.",
        ),
    }
    line(ui, "On it now", &worth(report.received - report.sent, now));
    line(ui, "Received in total", &bitcoins(report.received));
    line(ui, "Sent in total", &bitcoins(report.sent));
    line(ui, "Payments", &report.count.to_string());
    if !report.more
        && let Some(first) = report
            .payments
            .iter()
            .filter_map(|payment| payment.time)
            .min()
    {
        line(ui, "First used", &clock::date(first));
    }
    if report.count == 0 {
        ui.label("This address has never been used.");
        return None;
    }
    ui.weak("Dollars are at the price of that day. Click an address to look it up. When an address pays, one of the receivers is often the same person getting their change back.");
    let mut next = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for payment in &report.payments {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.strong(payment.time.map_or("Not confirmed yet".into(), clock::date));
                    ui.label(if payment.amount < 0 {
                        "Sent"
                    } else {
                        "Received"
                    });
                    ui.strong(worth(payment.amount.abs(), payment.time.unwrap_or(now)));
                    ui.hyperlink_to(
                        "Details",
                        format!("https://mempool.space/tx/{}", payment.id),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(if payment.amount < 0 { "To:" } else { "From:" });
                    if payment.others.is_empty() {
                        ui.weak("not shown, such as newly made Bitcoin");
                    }
                    for other in payment.others.iter().take(5) {
                        if ui.link(other).clicked() {
                            next = Some(Next::Address(other.clone()));
                        }
                        if let Some(name) = owner(other) {
                            ui.colored_label(
                                super::caution_color(ui),
                                format!("Sanctioned: {name}"),
                            );
                        }
                    }
                    if payment.others.len() > 5 {
                        ui.weak(format!("and {} more", payment.others.len() - 5));
                    }
                });
            }
            ui.add_space(8.0);
            if report.more {
                ui.label(format!(
                    "Showing {} of {}.",
                    report.payments.len(),
                    report.count
                ));
                if ui.button("Show older payments").clicked() {
                    next = Some(Next::Older);
                }
            }
        });
    next
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const FIRST: &str = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";

    #[test]
    fn addresses_are_read_and_mistakes_are_named() {
        assert_eq!(
            read_address(&format!(" bitcoin:{FIRST}?amount=1 ")).unwrap(),
            FIRST
        );
        assert!(
            read_address("BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T4")
                .unwrap()
                .starts_with("bc1q")
        );
        assert!(
            read_address(&"a".repeat(64))
                .unwrap_err()
                .contains("payment")
        );
        assert!(
            read_address("0x252a8bd2319d8a555b872990601221b3a2053bce")
                .unwrap_err()
                .contains("Ethereum")
        );
        for wrong in ["", "1abc", "1A1zP1eP5QGefi2DMPTfTL5SLmv7Div/Na", "é1"] {
            assert!(read_address(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn payments_in_and_out_are_told_apart() {
        let output = |to: &str, value: i64| json!({"scriptpubkey_address": to, "value": value});
        let answer = json!([
            {"txid": "a", "status": {"block_time": 5}, "vin": [{"prevout": output("me", 100)}],
             "vout": [output("shop", 60), output("me", 30)]},
            {"txid": "b", "status": {}, "vin": [{"prevout": null}], "vout": [output("me", 7)]}
        ]);
        let payments = read_payments("me", &answer).unwrap();
        assert_eq!(
            (payments[0].amount, payments[0].others.clone()),
            (-70, vec!["shop".to_owned()])
        );
        assert_eq!((payments[1].amount, payments[1].time), (7, None));
        assert!(payments[1].others.is_empty());
        assert_eq!(read_payments("me", &json!({"error": 1})), None);
    }

    #[test]
    fn amounts_are_easy_to_read() {
        assert_eq!(bitcoins(150_000_000), "1.5 BTC");
        assert_eq!(bitcoins(-1), "-0.00000001 BTC");
        assert_eq!(bitcoins(1_000_000_000), "10 BTC");
        let prices = [(200, 50_000.0), (100, 1_000.0)];
        assert_eq!(dollars(&prices, 100_000_000, 250).unwrap(), "about $50,000");
        assert_eq!(dollars(&prices, 200_000_000, 150).unwrap(), "about $2,000");
        assert_eq!(dollars(&prices, 1, 50), None);
    }

    #[test]
    fn sanctioned_addresses_are_read_across_both_files() {
        let list = format!(
            "1,\"FIXTURE, Alex\",\"individual\",\"DOB 1 Jan; Digital Currency Address - XBT {FIRST}; alt. Digital Currency Address - XBT 12QtD5BFwRsdNs\"\r\n2,\"OTHER\",\"x\"\r\n"
        );
        let owners = read_owners(&list, "1,\"AZY76UVE1xyCGNTojH9h.\"\r\n");
        assert_eq!(owners.len(), 2);
        assert_eq!(owners[FIRST], "FIXTURE, Alex");
        assert_eq!(
            owners["12QtD5BFwRsdNsAZY76UVE1xyCGNTojH9h"],
            "FIXTURE, Alex"
        );
    }

    #[test]
    #[ignore = "asks the real records"]
    fn live_a_bitcoin_address_has_payments_and_the_list_has_owners() {
        let report = look_up(FIRST).unwrap();
        assert!(report.received > 5_000_000_000 && report.payments.len() >= 25);
        assert!(!report.prices.is_empty());
        let owners = report.owners.clone().unwrap();
        println!("{} sanctioned addresses", owners.len());
        assert!(owners.len() > 300);
        let before = report.payments.len();
        assert!(older(FIRST, report).unwrap().payments.len() > before);
        assert!(
            look_up("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNb")
                .unwrap_err()
                .contains("not a real")
        );
    }
}
