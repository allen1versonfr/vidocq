//! The "Website" page: who registered a web address, when, and which company runs its server.
//! The answers come straight from the official registries. The website itself is not opened.

use std::{
    io::{Read, Write},
    net::{IpAddr, TcpStream, ToSocketAddrs},
    thread,
    time::Duration,
};

use eframe::egui;
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde_json::Value;

use crate::{
    clock,
    job::Job,
    lookup,
    search_box::Glance,
    sources::{self, text},
};

/// Which registry is responsible for which ending, such as .com.
const REGISTRIES: &str = "https://data.iana.org/rdap/dns.json";
const NUMBERS: &str = "https://rdap.arin.net/registry/ip/";
const ENDINGS: &str = "whois.iana.org";
const MAX_WHOIS: u64 = 256 * 1024;

#[derive(Debug, Default, PartialEq)]
struct Record {
    domain: String,
    registered: Option<String>,
    expires: Option<String>,
    changed: Option<String>,
    registrar: Option<String>,
    owner: Option<String>,
    name_servers: Vec<String>,
}

#[derive(Debug, PartialEq)]
enum Registration {
    Found(Record),
    /// Nobody has registered it, says the registry.
    Free(String),
    Unknown(String),
}

#[derive(Debug)]
struct Report {
    registration: Registration,
    /// The company that runs the server and its country, or why it is not known.
    server: Result<String, String>,
}

/// The name in a web address, such as shop.example.com.
fn read_name(input: &str) -> Result<String, String> {
    let input = input.trim();
    let input = input.rsplit_once('@').map_or(input, |(_, domain)| domain);
    let address = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let wrong = "Type the address of a website, for example example.com.";
    let url = Url::parse(&address).map_err(|_| wrong)?;
    let name = url.domain().ok_or(wrong)?.trim_end_matches('.');
    let good = name.len() <= 253
        && name.contains('.')
        && name.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if good {
        Ok(name.to_ascii_lowercase())
    } else {
        Err(wrong.into())
    }
}

/// The part of a name that somebody registered: example.com for shop.example.com. The second
/// guess is for endings that have two parts and are not known here.
fn registered_parts(name: &str) -> Vec<String> {
    let parts: Vec<_> = name.split('.').collect();
    let last =
        |count: usize| (parts.len() >= count).then(|| parts[parts.len() - count..].join("."));
    let shared = parts.len() >= 3
        && parts[parts.len() - 1].len() == 2
        && [
            "co", "com", "org", "net", "ac", "gov", "edu", "or", "ne", "me",
        ]
        .contains(&parts[parts.len() - 2]);
    if shared {
        last(3).into_iter().collect()
    } else {
        [last(2), last(3)].into_iter().flatten().collect()
    }
}

/// A name that a registry gives, unless it only says that the name is a secret.
fn open_name(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let hidden = [
        "redact",
        "privacy",
        "private",
        "proxy",
        "protect",
        "withheld",
        "not disclosed",
        "whoisguard",
        "gdpr",
        "masked",
        "not applicable",
        "statutory",
    ]
    .iter()
    .any(|word| lower.contains(word));
    let name: String = name
        .chars()
        .filter(|letter| !letter.is_control())
        .take(120)
        .collect();
    let name = name.trim();
    (!hidden && !name.is_empty() && !["n/a", "none", "-"].contains(&lower.trim()))
        .then(|| name.to_owned())
}

fn contact(entity: &Value) -> Option<String> {
    let fields = entity["vcardArray"][1].as_array()?;
    let field = |wanted: &str| {
        fields
            .iter()
            .filter(|field| field[0] == wanted)
            .find_map(|field| open_name(field[3].as_str()?))
    };
    match (field("org"), field("fn")) {
        (Some(company), Some(person)) if company != person => Some(format!("{company} ({person})")),
        (company, person) => company.or(person),
    }
}

fn with_role<'a>(answer: &'a Value, role: &str) -> Option<&'a Value> {
    answer["entities"].as_array()?.iter().find(|entity| {
        entity["roles"]
            .as_array()
            .is_some_and(|roles| roles.iter().any(|item| item == role))
    })
}

/// The day of a time such as 2007-10-09T18:20:50Z.
fn day(time: &str) -> Option<String> {
    let day = time.trim().get(..10)?;
    let good = day.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    good.then(|| day.to_owned())
}

fn read_record(domain: &str, answer: &Value) -> Option<Record> {
    if !text(answer, "ldhName")
        .trim_end_matches('.')
        .eq_ignore_ascii_case(domain)
    {
        return None;
    }
    let event = |action: &str| {
        answer["events"]
            .as_array()?
            .iter()
            .find(|event| event["eventAction"] == action)
            .and_then(|event| day(text(event, "eventDate")))
    };
    let mut name_servers: Vec<_> = answer["nameservers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|server| text(server, "ldhName").trim_end_matches('.').to_lowercase())
        .filter(|server| !server.is_empty())
        .take(12)
        .collect();
    name_servers.sort();
    Some(Record {
        domain: domain.to_owned(),
        registered: event("registration"),
        expires: event("expiration"),
        changed: event("last changed"),
        registrar: with_role(answer, "registrar").and_then(contact),
        owner: with_role(answer, "registrant").and_then(contact),
        name_servers,
    })
}

/// The older kind of answer: lines such as "Creation Date: 2013-03-05T10:11:12Z".
fn read_whois(domain: &str, answer: &str) -> Option<Record> {
    let all = |names: &[&str]| -> Vec<String> {
        answer
            .lines()
            .filter_map(|line| line.trim().split_once(':'))
            .filter(|(name, _)| {
                names
                    .iter()
                    .any(|wanted| name.trim().eq_ignore_ascii_case(wanted))
            })
            .map(|(_, text)| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect()
    };
    if !all(&["Domain Name", "Domain"])
        .iter()
        .any(|name| name.trim_end_matches('.').eq_ignore_ascii_case(domain))
    {
        return None;
    }
    let date = |names: &[&str]| all(names).iter().find_map(|text| day(text));
    let name = |names: &[&str]| all(names).iter().find_map(|text| open_name(text));
    let mut name_servers: Vec<_> = all(&["Name Server", "Nserver"])
        .iter()
        .filter_map(|server| server.split_whitespace().next())
        .map(|server| server.trim_end_matches('.').to_lowercase())
        .take(12)
        .collect();
    name_servers.sort();
    name_servers.dedup();
    Some(Record {
        domain: domain.to_owned(),
        registered: date(&["Creation Date", "Created", "Registered on"]),
        expires: date(&["Registry Expiry Date", "Expiry Date", "Expiration Date"]),
        changed: date(&["Updated Date", "Changed", "Last Updated"]),
        registrar: name(&["Registrar"]),
        owner: name(&["Registrant Organization", "Registrant Name", "Registrant"]),
        name_servers,
    })
}

fn says_free(answer: &str) -> bool {
    let answer = answer.to_lowercase();
    [
        "domain not found",
        "no match for",
        "not found.",
        "status: free",
        "no data found",
        "no object found",
    ]
    .iter()
    .any(|words| answer.contains(words))
}

/// A server name that an answer from the internet may send Vidocq to.
fn outside(host: &str) -> bool {
    host.contains('.')
        && host.parse::<IpAddr>().is_err()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        && host.bytes().any(|byte| byte.is_ascii_alphabetic())
}

/// Is it an address on the open internet, not one inside a home or company?
fn global(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            !(address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_unspecified()
                || address.is_documentation()
                || first == 0
                || first >= 224
                || (first == 100 && (64..128).contains(&second)))
        }
        IpAddr::V6(address) => address.segments()[0] & 0xe000 == 0x2000,
    }
}

fn whois(server: &str, question: &str) -> Result<String, String> {
    let failed = |_| "The registry could not be reached. Try again later.".to_owned();
    let address = (server, 43)
        .to_socket_addrs()
        .map_err(failed)?
        .find(|address| global(&address.ip()))
        .ok_or("The registry could not be reached. Try again later.")?;
    let wait = Duration::from_secs(10);
    let mut stream = TcpStream::connect_timeout(&address, wait).map_err(failed)?;
    stream.set_read_timeout(Some(wait)).map_err(failed)?;
    stream.set_write_timeout(Some(wait)).map_err(failed)?;
    stream
        .write_all(format!("{question}\r\n").as_bytes())
        .map_err(failed)?;
    let mut answer = Vec::new();
    stream
        .take(MAX_WHOIS)
        .read_to_end(&mut answer)
        .map_err(failed)?;
    Ok(String::from_utf8_lossy(&answer).into_owned())
}

fn ask_whois(ending: &str, domains: &[String]) -> Registration {
    let server = match whois(ENDINGS, ending) {
        Ok(answer) => answer.lines().find_map(|line| {
            let (name, server) = line.split_once(':')?;
            (name.trim() == "whois").then(|| server.trim().to_owned())
        }),
        Err(problem) => return Registration::Unknown(problem),
    };
    let Some(server) = server.filter(|server| outside(server)) else {
        return Registration::Unknown(format!(
            "The registry for .{ending} doesn't share its records."
        ));
    };
    let mut free = None;
    for domain in domains {
        match whois(&server, domain) {
            Ok(answer) => {
                if let Some(record) = read_whois(domain, &answer)
                    && (record.registered.is_some()
                        || record.registrar.is_some()
                        || !record.name_servers.is_empty())
                {
                    return Registration::Found(record);
                }
                if says_free(&answer) {
                    free.get_or_insert_with(|| domain.clone());
                }
            }
            Err(problem) => return Registration::Unknown(problem),
        }
    }
    free.map_or_else(
        || {
            Registration::Unknown(format!(
                "The registry for .{ending} didn't tell anything about it."
            ))
        },
        Registration::Free,
    )
}

/// The registry's address for an ending, or nothing if it only speaks the older language.
fn registry(list: &Value, ending: &str) -> Option<Url> {
    let service = list["services"].as_array()?.iter().find(|service| {
        service[0]
            .as_array()
            .is_some_and(|endings| endings.iter().any(|item| item == ending))
    })?;
    service[1]
        .as_array()?
        .iter()
        .filter_map(|address| Url::parse(address.as_str()?).ok())
        .find(|url| url.scheme() == "https" && url.host_str().is_some_and(outside))
}

fn ask_registry(client: &Client, name: &str) -> Registration {
    let domains = registered_parts(name);
    let ending = name.rsplit('.').next().unwrap_or_default();
    let list = match sources::fetch(client.get(REGISTRIES)) {
        Ok(list) => list,
        Err(problem) => {
            return Registration::Unknown(format!("The list of registries: {problem}."));
        }
    };
    let Some(registry) = registry(&list, ending) else {
        return ask_whois(ending, &domains);
    };
    let base = registry.as_str().trim_end_matches('/');
    let mut free = None;
    for domain in &domains {
        match client.get(format!("{base}/domain/{domain}")).send() {
            Ok(response) if response.status().as_u16() == 404 => {
                free.get_or_insert_with(|| domain.clone());
                continue;
            }
            Ok(_) => {}
            Err(_) => {
                return Registration::Unknown(
                    "The registry could not be reached. Try again later.".into(),
                );
            }
        }
        let answer = match sources::fetch(client.get(format!("{base}/domain/{domain}"))) {
            Ok(answer) => answer,
            Err(problem) => return Registration::Unknown(format!("The registry: {problem}.")),
        };
        let Some(mut record) = read_record(domain, &answer) else {
            return Registration::Unknown(format!("The registry: {}.", sources::UNREADABLE));
        };
        // The company that sold the name often knows more than the registry.
        if record.owner.is_none()
            && let Some(url) = seller(&answer)
            && let Ok(answer) = sources::fetch(client.get(url))
            && let Some(more) = read_record(domain, &answer)
        {
            record.owner = more.owner;
            record.registrar = record.registrar.or(more.registrar);
        }
        return Registration::Found(record);
    }
    free.map_or_else(
        || Registration::Unknown("The registry didn't tell anything about it.".into()),
        Registration::Free,
    )
}

fn seller(answer: &Value) -> Option<Url> {
    answer["links"]
        .as_array()?
        .iter()
        .filter(|link| link["rel"] == "related" && text(link, "type").contains("rdap"))
        .filter_map(|link| Url::parse(text(link, "href")).ok())
        .find(|url| url.scheme() == "https" && url.host_str().is_some_and(outside))
}

fn read_server(answer: &Value) -> Option<String> {
    let company = with_role(answer, "registrant")
        .and_then(contact)
        .or_else(|| open_name(text(answer, "name")))?;
    let country = text(answer, "country");
    Some(if country.is_empty() {
        company
    } else {
        format!("{company}, {country}")
    })
}

fn ask_server(client: &Client, name: &str) -> Result<String, String> {
    let address = (name, 443)
        .to_socket_addrs()
        .map_err(|_| "This address doesn't lead to a website right now.")?
        .map(|address| address.ip())
        .find(global)
        .ok_or("This address doesn't lead to a public website.")?;
    let answer = sources::fetch(client.get(format!("{NUMBERS}{address}")))
        .map_err(|problem| format!("Could not find out. {problem}."))?;
    let company = read_server(&answer).ok_or("The registry doesn't say.")?;
    Ok(format!("{company} ({address})"))
}

/// Asks official services, which may send a question on to another server.
pub fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .https_only(true)
        // Registries send questions on to the one that is responsible.
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() > 3 || !attempt.url().host_str().is_some_and(outside) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|error| error.to_string())
}

fn look_up(name: &str) -> Result<Report, String> {
    let client = client()?;
    thread::scope(|scope| {
        let server = scope.spawn(|| ask_server(&client, name));
        let registration = ask_registry(&client, name);
        Ok(Report {
            registration,
            server: server
                .join()
                .unwrap_or_else(|_| Err("Could not find out.".into())),
        })
    })
}

pub enum Next {
    /// Look for old copies of this address.
    OldPages(String),
}

/// The name of a website, if the text can be one.
pub fn domain(input: &str) -> Option<String> {
    read_name(input).ok()
}

#[derive(Default)]
pub struct WebsitePage {
    input: String,
    asked: String,
    job: Job<Report>,
}

impl WebsitePage {
    /// Looks up an address that was found elsewhere.
    pub fn open(&mut self, ctx: &egui::Context, address: String) {
        self.input = address;
        self.start(ctx);
    }

    fn start(&mut self, ctx: &egui::Context) {
        match read_name(&self.input) {
            Ok(name) => {
                self.asked.clone_from(&name);
                self.job.start(ctx, move || look_up(&name));
            }
            Err(problem) => self.job.fail(problem),
        }
    }

    pub fn glance(&mut self) -> Glance {
        let busy = self.job.busy();
        let text = match &self.job.answer {
            Some(Ok(report)) => match &report.registration {
                Registration::Found(record) => {
                    let owner = record.owner.as_deref();
                    let mut text = owner.map_or_else(
                        || "The owner is hidden.".to_owned(),
                        |owner| format!("Owner: {owner}."),
                    );
                    if let Some(day) = &record.registered {
                        text += &format!(" Registered since {day}.");
                    }
                    text
                }
                Registration::Free(_) => "Nobody has registered it.".into(),
                Registration::Unknown(reason) => format!("Couldn't be checked: {reason}"),
            },
            Some(Err(problem)) => problem.clone(),
            None => String::new(),
        };
        Glance {
            title: format!("Website: {}", self.input),
            text,
            busy,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Next> {
        let busy = self.job.busy();
        ui.heading("Who is behind a website?");
        ui.label("See who registered a web address, since when, and which company runs it.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("For example: example.com")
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
        ui.weak("Vidocq asks the official registries. It doesn't open the website.");
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Asking the registries…");
            });
        }
        let answer = self.job.answer.as_ref()?;
        ui.separator();
        match answer {
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                None
            }
            Ok(report) => show_report(ui, &self.asked, report),
        }
    }
}

pub fn line(ui: &mut egui::Ui, name: &str, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("{name}:"));
        ui.label(text);
    });
}

fn show_report(ui: &mut egui::Ui, asked: &str, report: &Report) -> Option<Next> {
    ui.heading(asked);
    match &report.registration {
        Registration::Found(record) => {
            if record.domain != asked {
                ui.label(format!("This belongs to {}.", record.domain));
            }
            line(
                ui,
                "Owner",
                record
                    .owner
                    .as_deref()
                    .unwrap_or("Hidden or not given. That is normal."),
            );
            if let Some(date) = &record.registered {
                line(ui, "Registered", date);
                let half_a_year_ago = clock::date(clock::unix() as i64 - 182 * 86_400);
                if *date > half_a_year_ago {
                    ui.colored_label(
                        super::caution_color(ui),
                        "This is a new address, less than half a year old. Scam websites are often new. Be careful.",
                    );
                }
            }
            if let Some(date) = &record.expires {
                line(ui, "Paid until", date);
            }
            if let Some(date) = &record.changed {
                line(ui, "Record last changed", date);
            }
            if let Some(registrar) = &record.registrar {
                line(ui, "Bought through", registrar);
            }
            if !record.name_servers.is_empty() {
                line(ui, "Name servers", &record.name_servers.join(", "));
            }
        }
        Registration::Free(domain) => {
            ui.label(format!(
                "Nobody has registered {domain}. Check it for typing mistakes."
            ));
        }
        Registration::Unknown(problem) => {
            ui.colored_label(
                super::caution_color(ui),
                format!("Who registered it could not be checked. {problem}"),
            );
        }
    }
    match &report.server {
        Ok(company) => {
            line(ui, "Server run by", company);
            ui.weak("That is usually a hosting company, not the owner of the website.");
        }
        Err(problem) => line(ui, "Server run by", problem),
    }
    ui.add_space(6.0);
    let mut next = None;
    ui.horizontal_wrapped(|ui| {
        if ui.button("See old versions").clicked() {
            next = Some(Next::OldPages(format!("https://{asked}/")));
        }
        if ui.button("Search Google for it").clicked() {
            lookup::web_search(ui, &[asked.to_owned()]);
        }
    });
    next
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn names_are_read_from_whatever_was_pasted() {
        for (input, name) in [
            ("example.com", "example.com"),
            (" https://Shop.Example.com/a?b=c ", "shop.example.com"),
            ("alex@example.com", "example.com"),
        ] {
            assert_eq!(read_name(input).unwrap(), name);
        }
        for wrong in ["", "example", "127.0.0.1", "http://[::1]/", "a b.com"] {
            assert!(read_name(wrong).is_err(), "{wrong}");
        }
        assert_eq!(
            registered_parts("a.b.example.com"),
            ["example.com", "b.example.com"]
        );
        assert_eq!(registered_parts("www.example.co.uk"), ["example.co.uk"]);
        assert_eq!(registered_parts("t.co"), ["t.co"]);
    }

    #[test]
    fn registry_answers_are_read_and_hidden_owners_stay_hidden() {
        let answer = json!({
            "ldhName": "EXAMPLE.COM",
            "events": [{"eventAction": "registration", "eventDate": "2007-10-09T18:20:50Z"}],
            "nameservers": [{"ldhName": "NS1.EXAMPLE.NET"}],
            "entities": [
                {"roles": ["registrar"], "vcardArray": ["vcard", [["fn", {}, "text", "Fixture Names Inc."]]]},
                {"roles": ["registrant"], "vcardArray": ["vcard", [["fn", {}, "text", "REDACTED FOR PRIVACY"]]]}
            ]
        });
        let record = read_record("example.com", &answer).unwrap();
        assert_eq!(record.registered.as_deref(), Some("2007-10-09"));
        assert_eq!(record.registrar.as_deref(), Some("Fixture Names Inc."));
        assert_eq!(record.owner, None);
        assert_eq!(record.name_servers, ["ns1.example.net"]);
        assert_eq!(read_record("other.com", &answer), None);
    }

    #[test]
    fn older_answers_are_read() {
        let answer = "Domain Name: example.io\r\nCreation Date: 2013-03-05T10:11:12Z\r\nRegistrar: Fixture Names\r\nRegistrant Organization: Fixture Ltd\r\nName Server: ns1.example.net\r\n";
        let record = read_whois("example.io", answer).unwrap();
        assert_eq!(record.registered.as_deref(), Some("2013-03-05"));
        assert_eq!(record.owner.as_deref(), Some("Fixture Ltd"));
        assert_eq!(read_whois("other.io", answer), None);
        assert!(says_free("Domain not found.\n"));
        assert!(!says_free(answer));
    }

    #[test]
    fn answers_cannot_send_vidocq_into_the_home_network() {
        for host in ["localhost", "192.168.0.1", "10.1", "a b.com"] {
            assert!(!outside(host), "{host}");
        }
        assert!(outside("rdap.example.org"));
        for address in [
            "10.0.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "::1",
            "fd00::1",
        ] {
            assert!(!global(&address.parse().unwrap()), "{address}");
        }
        assert!(global(&"140.82.112.3".parse().unwrap()));
    }

    #[test]
    #[ignore = "asks the real registries"]
    fn live_a_registry_knows_public_websites() {
        let found = |name: &str| {
            let report = look_up(name).unwrap();
            println!("{name}: {report:?}");
            match report.registration {
                Registration::Found(record) => record,
                other => panic!("{name}: {other:?}"),
            }
        };
        let github = found("www.github.com");
        assert_eq!(github.registered.as_deref(), Some("2007-10-09"));
        assert!(found("bbc.co.uk").registrar.is_some());
        let report = look_up("vidocq-no-such-name-7319.com").unwrap();
        assert!(
            matches!(report.registration, Registration::Free(_)),
            "{report:?}"
        );
    }

    #[test]
    #[ignore = "asks the real registries"]
    fn live_a_older_registry_knows_public_websites() {
        let report = look_up("github.io").unwrap();
        println!("{report:?}");
        assert!(
            matches!(report.registration, Registration::Found(_)),
            "{report:?}"
        );
    }
}
