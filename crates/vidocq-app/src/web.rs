//! Opens pages in a browser window of its own: to search the web, and for sites that
//! only answer a real visitor.
//!
//! The window is an ordinary, visible one with an empty temporary profile: it knows
//! nothing about the user, and nothing about the visit stays behind. When the
//! site wants to know whether a person is there, the user answers it in the window.

use std::{
    io::ErrorKind,
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

pub const WEB: &str = "DuckDuckGo";

/// One page that the web search found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub text: String,
    /// Whether the preview contains what was looked up.
    pub exact: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub hits: Vec<Hit>,
    /// Pages of people finders, which are left out.
    pub hidden: usize,
}

pub enum Step {
    /// The search page asks whether a person is there.
    NeedsPerson,
    Done(Result<Found, String>),
}

/// A search that is under way. Dropping it closes the window.
pub struct Search {
    pub steps: mpsc::Receiver<Step>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn start(query: &str, repaint: impl Fn() + Send + 'static) -> Search {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let (query, stop) = (query.to_owned(), Arc::clone(&cancel));
    thread::spawn(move || {
        let tell = |step| {
            let _ = sender.send(step);
            repaint();
        };
        let found = search(&query, &stop, &|| tell(Step::NeedsPerson));
        tell(Step::Done(found.map(leave_out_people_finders)));
    });
    Search { steps, cancel }
}

/// Sites that sell or list where private people live and what their number is.
const PEOPLE_FINDERS: [&str; 41] = [
    "411.com",
    "addresses.com",
    "advancedbackgroundchecks.com",
    "anywho.com",
    "beenverified.com",
    "checkpeople.com",
    "clustrmaps.com",
    "cyberbackgroundchecks.com",
    "familytreenow.com",
    "fastbackgroundcheck.com",
    "fastpeoplesearch.com",
    "homemetry.com",
    "idcrawl.com",
    "information.com",
    "instantcheckmate.com",
    "intelius.com",
    "mylife.com",
    "neighborwho.com",
    "numlookup.com",
    "nuwber.com",
    "officialusa.com",
    "peekyou.com",
    "peoplebyname.com",
    "peoplefinders.com",
    "peoplelooker.com",
    "peoplesearchnow.com",
    "publicdatausa.com",
    "radaris.com",
    "rehold.com",
    "searchpeoplefree.com",
    "smartbackgroundchecks.com",
    "spokeo.com",
    "spydialer.com",
    "thatsthem.com",
    "truepeoplesearch.com",
    "truthfinder.com",
    "unmask.com",
    "usphonebook.com",
    "ussearch.com",
    "whitepages.com",
    "zabasearch.com",
];

fn is_people_finder(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    PEOPLE_FINDERS.iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

fn leave_out_people_finders(hits: Vec<Hit>) -> Found {
    let all = hits.len();
    let hits: Vec<_> = hits
        .into_iter()
        .filter(|hit| !is_people_finder(&hit.url))
        .collect();
    Found {
        hidden: all - hits.len(),
        hits,
    }
}

/// Edge comes with every Windows 10 and 11 computer. Chrome is the second choice.
#[cfg(windows)]
fn find_browsers() -> Vec<PathBuf> {
    let programs = [
        r"Microsoft\Edge\Application\msedge.exe",
        r"Google\Chrome\Application\chrome.exe",
    ];
    let folders = ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"];
    programs
        .iter()
        .filter_map(|program| {
            folders
                .iter()
                .filter_map(std::env::var_os)
                .map(|folder| PathBuf::from(folder).join(program))
                .find(|path| path.is_file())
        })
        .collect()
}

#[cfg(not(windows))]
fn find_browsers() -> Vec<PathBuf> {
    let browser = std::env::var_os("VIDOCQ_BROWSER").map(PathBuf::from);
    browser.into_iter().collect()
}

struct Browser {
    process: Child,
    page: Option<Page>,
    /// Removed when the browser is gone.
    profile: Option<tempfile::TempDir>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        // The connection to the tab may be gone while the browser still runs.
        self.page = None;
        let port = self.profile.as_ref().and_then(|dir| read_port(dir.path()));
        if let Some(port) = port {
            close(port);
        }
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && matches!(self.process.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(100));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
        // Helper programs of the browser let go of their files a little later.
        if let Some(folder) = self.profile.take().map(tempfile::TempDir::keep) {
            for _ in 0..20 {
                if std::fs::remove_dir_all(&folder).is_ok() {
                    break;
                }
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

/// The connection to the one tab of the window.
struct Page {
    socket: WebSocket<TcpStream>,
    last: u64,
    port: u16,
    tab: String,
    /// Answers whose address contains this are kept.
    wanted: Option<String>,
    heard: Vec<Heard>,
}

/// An answer that a site gave to its own page.
struct Heard {
    id: String,
    code: u16,
    url: String,
    tries: u8,
}

/// The same answer with its text, which only comes with a good one.
pub struct Reply {
    pub code: u16,
    pub url: String,
    pub text: String,
}

const CLOSED: &str = "The browser window was closed before Vidocq was done";
const NOT_OPENED: &str = "The browser window didn't open";

impl Page {
    /// Asks once more over a new connection when the old one drops but the tab is still there.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if let Some(answer) = self.ask(method, &params)? {
            return Ok(answer);
        }
        let mut fresh =
            connect(self.port, |other| other["id"] == self.tab.as_str()).ok_or(CLOSED)?;
        fresh.wanted = self.wanted.take();
        fresh.heard = std::mem::take(&mut self.heard);
        *self = fresh;
        if self.wanted.is_some() {
            self.ask("Network.enable", &json!({}))?;
        }
        self.ask(method, &params)?.ok_or_else(|| CLOSED.into())
    }

    /// The answer, or nothing when the connection dropped.
    fn ask(&mut self, method: &str, params: &Value) -> Result<Option<Value>, String> {
        self.last += 1;
        let request = json!({"id": self.last, "method": method, "params": params});
        if self
            .socket
            .send(Message::text(request.to_string()))
            .is_err()
        {
            return Ok(None);
        }
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            match self.socket.read() {
                Ok(Message::Text(answer)) => {
                    let answer: Value =
                        serde_json::from_str(answer.as_str()).map_err(|error| error.to_string())?;
                    if answer["id"] == self.last {
                        return Ok(Some(answer));
                    }
                    self.listen(&answer);
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return Ok(None),
            }
        }
        Err("The browser window stopped answering".into())
    }
}

impl Page {
    fn listen(&mut self, event: &Value) {
        let Some(wanted) = &self.wanted else {
            return;
        };
        let answer = &event["params"]["response"];
        let url = answer["url"].as_str().unwrap_or_default();
        if event["method"] == "Network.responseReceived" && url.contains(wanted.as_str()) {
            self.heard.push(Heard {
                id: event["params"]["requestId"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                code: answer["status"].as_u64().unwrap_or(0) as u16,
                url: url.to_owned(),
                tries: 0,
            });
        }
    }
}

/// The browser notes its port in the profile folder once it is ready.
fn read_port(profile: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    text.lines().next()?.trim().parse().ok()
}

/// Asks the browser about itself. It only listens on this computer.
fn status(port: u16, what: &str) -> Option<Value> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let answer = client
        .get(format!("http://127.0.0.1:{port}/json/{what}"))
        .send()
        .ok()?;
    serde_json::from_str(&answer.text().ok()?).ok()
}

fn socket(port: u16, target: &Value) -> Option<WebSocket<TcpStream>> {
    let stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    let address = target["webSocketDebuggerUrl"].as_str()?;
    Some(tungstenite::client(address, stream).ok()?.0)
}

fn connect(port: u16, wanted: impl Fn(&Value) -> bool) -> Option<Page> {
    let tabs = status(port, "list")?;
    let tab = tabs
        .as_array()?
        .iter()
        .find(|tab| tab["type"] == "page" && wanted(tab))?;
    Some(Page {
        socket: socket(port, tab)?,
        last: 0,
        port,
        tab: tab["id"].as_str()?.to_owned(),
        wanted: None,
        heard: Vec::new(),
    })
}

/// Closes the whole browser.
fn close(port: u16) {
    let browser = status(port, "version").and_then(|browser| socket(port, &browser));
    if let Some(mut socket) = browser {
        let _ = socket.send(Message::text(r#"{"id":1,"method":"Browser.close"}"#));
        // Hanging up right away could get ahead of the request.
        let _ = socket.read();
    }
}

fn is_web(tab: &Value) -> bool {
    tab["url"]
        .as_str()
        .is_some_and(|url| url.starts_with("http"))
}

fn same_host(tab: &Value, wanted: &str) -> bool {
    let host = |url: &str| Some(reqwest::Url::parse(url).ok()?.host_str()?.to_owned());
    let tab = tab["url"].as_str().and_then(host);
    tab.is_some() && tab == host(wanted)
}

enum Failed {
    /// The program ended without ever opening a window: another browser may do better.
    Useless(String),
    Final(String),
}

fn open(url: &str, cancel: &AtomicBool) -> Result<Browser, String> {
    open_first(&find_browsers(), url, cancel)
}

fn open_first(programs: &[PathBuf], url: &str, cancel: &AtomicBool) -> Result<Browser, String> {
    let mut problem = "It needs Microsoft Edge or Google Chrome".to_owned();
    for program in programs {
        match open_with(program, url, cancel) {
            Ok(browser) => return Ok(browser),
            Err(Failed::Useless(reason)) => problem = reason,
            Err(Failed::Final(reason)) => return Err(reason),
        }
    }
    Err(problem)
}

fn open_with(program: &Path, url: &str, cancel: &AtomicBool) -> Result<Browser, Failed> {
    let name = match program.file_stem().and_then(|name| name.to_str()) {
        Some("msedge") => "Microsoft Edge",
        Some("chrome") => "Google Chrome",
        _ => "The browser",
    };
    let profile = tempfile::Builder::new()
        .prefix("vidocq-web-")
        .tempdir()
        .map_err(|error| Failed::Final(error.to_string()))?;
    let process = Command::new(program)
        // Port 0 lets the browser pick a free one. It only listens on this computer.
        .arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-background-mode",
            // A page that is covered by another window must go on loading.
            "--disable-features=CalculateNativeWinOcclusion",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--window-size=900,700",
            "--new-window",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failed::Useless(format!("{name} could not be started")))?;
    let mut browser = Browser {
        process,
        page: None,
        profile: Some(profile),
    };
    let began = Instant::now();
    let mut ended = None;
    while began.elapsed() < Duration::from_secs(30) && !cancel.load(Ordering::Relaxed) {
        let folder = browser.profile.as_ref().map(tempfile::TempDir::path);
        let port = folder.and_then(read_port);
        // The browser may show a page of its own first, such as a welcome page.
        let patient = began.elapsed() < Duration::from_secs(6);
        browser.page = port.and_then(|port| {
            connect(port, |tab| same_host(tab, url))
                .or_else(|| (!patient).then(|| connect(port, is_web)).flatten())
        });
        if browser.page.is_some() {
            return Ok(browser);
        }
        // The program that was started may hand over to another one and end. Only when
        // that one doesn't show up either, the browser is really gone.
        if ended.is_none() && !matches!(browser.process.try_wait(), Ok(None)) {
            ended = Some(Instant::now());
        }
        if let Some(ended) = ended {
            if port.is_some() && ended.elapsed() > Duration::from_secs(3) {
                return Err(Failed::Final(CLOSED.into()));
            }
            if port.is_none() && ended.elapsed() > Duration::from_secs(8) {
                return Err(Failed::Useless(format!(
                    "{name} stopped before it opened a window"
                )));
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    Err(Failed::Final(NOT_OPENED.into()))
}

const READ: &str = r#"(() => ({
    ready: document.readyState === "complete" && location.hostname === "duckduckgo.com",
    person: !!document.querySelector('[class*="anomaly-modal"]'),
    hits: [...document.querySelectorAll('article[data-testid="result"]')].map(result => {
        const link = result.querySelector('[data-testid="result-title-a"]');
        const text = result.querySelector('[data-result="snippet"]');
        return { title: link?.innerText || "", url: link?.href || "", text: text?.innerText || "" };
    }),
}))()"#;

/// A window that visits pages one after another.
pub struct Window {
    browser: Browser,
}

/// What a page looks like once it is there.
pub struct Visit {
    pub code: u16,
    pub html: String,
}

const STATE: &str = r#"(() => {
    const code = performance.getEntriesByType("navigation")[0]?.responseStatus || 0;
    const asking = /^(just a moment|checking your browser|verify you are human)/i;
    const script = 'script[src*="challenge-platform"], #challenge-form, #challenge-running';
    return {
        code,
        ready: document.readyState === "complete" && location.protocol.startsWith("http"),
        person: asking.test(document.title)
            || ([403, 429, 503].includes(code) && !!document.querySelector(script)),
    };
})()"#;

impl Window {
    pub fn open(url: &str, cancel: &AtomicBool) -> Result<Self, String> {
        open(url, cancel).map(|browser| Self { browser })
    }

    fn page(&mut self) -> Result<&mut Page, String> {
        self.browser.page.as_mut().ok_or_else(|| NOT_OPENED.into())
    }

    pub fn go(&mut self, url: &str) -> Result<(), String> {
        self.page()?.call("Page.navigate", json!({"url": url}))?;
        Ok(())
    }

    /// The value of a script on the page, or null while the page is changing.
    pub fn eval(&mut self, script: &str) -> Result<Value, String> {
        let answer = self.page()?.call(
            "Runtime.evaluate",
            json!({"expression": script, "returnByValue": true}),
        )?;
        Ok(answer["result"]["result"]["value"].clone())
    }

    /// Waits until the page is there. A question about being a person is left to the user.
    pub fn settle(
        &mut self,
        cancel: &AtomicBool,
        needs_person: &dyn Fn(),
    ) -> Result<Visit, String> {
        let mut end = Instant::now() + Duration::from_secs(30);
        let (mut asked, mut ready) = (false, 0);
        while Instant::now() < end {
            if cancel.load(Ordering::Relaxed) {
                return Err("You stopped it".into());
            }
            let state = self.eval(STATE)?;
            if state["person"] == true {
                ready = 0;
                if !asked {
                    asked = true;
                    end = Instant::now() + Duration::from_secs(180);
                    needs_person();
                }
            } else if state["ready"] == true {
                // Pages fill themselves in a little after loading.
                ready += 1;
                if ready > 4 {
                    let html = self.eval("document.documentElement.outerHTML")?;
                    return Ok(Visit {
                        code: state["code"].as_u64().unwrap_or(0) as u16,
                        html: html.as_str().unwrap_or_default().to_owned(),
                    });
                }
            }
            thread::sleep(Duration::from_millis(500));
        }
        Err(if asked {
            "The question in the browser window was not answered"
        } else {
            "The page didn't load"
        }
        .into())
    }

    /// Keeps the answers the page gets from addresses that contain this text.
    pub fn listen(&mut self, wanted: &str) -> Result<(), String> {
        let page = self.page()?;
        page.wanted = Some(wanted.to_owned());
        page.call("Network.enable", json!({}))?;
        Ok(())
    }

    /// What the page was told since the last time, oldest first.
    pub fn heard(&mut self) -> Result<Vec<Reply>, String> {
        let page = self.page()?;
        let mut replies = Vec::new();
        for mut heard in std::mem::take(&mut page.heard) {
            let mut text = String::new();
            if heard.code == 200 {
                let answer =
                    page.call("Network.getResponseBody", json!({"requestId": heard.id}))?;
                match answer["result"]["body"].as_str() {
                    Some(body) => text = body.to_owned(),
                    // The rest of it is still on its way.
                    None if heard.tries < 10 => {
                        heard.tries += 1;
                        page.heard.push(heard);
                        continue;
                    }
                    None => {}
                }
            }
            replies.push(Reply {
                code: heard.code,
                url: heard.url,
                text,
            });
        }
        Ok(replies)
    }

    /// A public file that belongs to the page, loaded by the page itself. The problem is
    /// told in plain words.
    pub fn load(&mut self, url: &str, largest: usize) -> Result<Vec<u8>, String> {
        let page = self.page()?;
        let tree = page.call("Page.getFrameTree", json!({}))?;
        let frame = &tree["result"]["frameTree"]["frame"]["id"];
        let answer = page.call(
            "Network.loadNetworkResource",
            // Picture servers let every site use their files, but only without cookies.
            json!({"frameId": frame, "url": url,
                "options": {"disableCache": false, "includeCredentials": false}}),
        )?;
        let resource = &answer["result"]["resource"];
        let code = resource["httpStatusCode"].as_u64().unwrap_or(0);
        let stream = resource["stream"].as_str().map(str::to_owned);
        let problem = match code {
            200 if resource["success"] == true => None,
            404 | 410 => Some("The site doesn't have this file any more".to_owned()),
            401 | 403 | 429 => Some(format!("The site refused to give it (error {code})")),
            0 | 200 => Some(match resource["netErrorName"].as_str() {
                Some(name) => format!("The browser couldn't load it ({name})"),
                None => "The browser couldn't load it".to_owned(),
            }),
            _ => Some(format!("The site answered with error {code}")),
        };
        let Some(stream) = stream else {
            return Err(problem.unwrap_or_else(|| "The browser couldn't load it".into()));
        };
        let result = match problem {
            Some(problem) => Err(problem),
            None => page.read_all(&stream, largest),
        };
        let _ = page.call("IO.close", json!({"handle": stream}));
        result
    }
}

impl Page {
    fn read_all(&mut self, stream: &str, largest: usize) -> Result<Vec<u8>, String> {
        const BROKEN: &str = "The download broke off";
        let mut bytes = Vec::new();
        loop {
            let part = self.call("IO.read", json!({"handle": stream, "size": 1_000_000}))?;
            let part = &part["result"];
            let data = part["data"].as_str().ok_or(BROKEN)?;
            if part["base64Encoded"] == true {
                bytes.extend(BASE64.decode(data).map_err(|_| BROKEN)?);
            } else {
                bytes.extend(data.as_bytes());
            }
            if bytes.len() > largest {
                return Err("The file is too big".into());
            }
            if part["eof"] == true {
                return Ok(bytes);
            }
        }
    }
}

fn read_hits(value: &Value) -> Vec<Hit> {
    let hits: Vec<Hit> = serde_json::from_value(value["hits"].clone()).unwrap_or_default();
    let web = |hit: &Hit| hit.url.starts_with("https://") || hit.url.starts_with("http://");
    hits.into_iter()
        .filter(|hit| web(hit) && !hit.title.is_empty())
        .collect()
}

fn search(query: &str, cancel: &AtomicBool, needs_person: &dyn Fn()) -> Result<Vec<Hit>, String> {
    let url = reqwest::Url::parse_with_params("https://duckduckgo.com/", [("q", query)])
        .map_err(|error| error.to_string())?;
    let mut window = Window::open(url.as_str(), cancel)?;
    let mut end = Instant::now() + Duration::from_secs(25);
    let (mut ready_since, mut asked, mut before) = (None, false, 0);
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return Err("You skipped it".into());
        }
        let value = window.eval(READ)?;
        let hits = read_hits(&value);
        // Results arrive in a few pieces: wait until no more are added.
        if !hits.is_empty() && hits.len() == before {
            return Ok(hits);
        }
        before = hits.len();
        if value["person"] == true {
            if !asked {
                asked = true;
                end = Instant::now() + Duration::from_secs(120);
                needs_person();
            }
            ready_since = None;
        } else if value["ready"] == true {
            let since = *ready_since.get_or_insert_with(Instant::now);
            // The page doesn't say so when nothing was found. It just stays empty.
            if before == 0 && since.elapsed() > Duration::from_secs(10) {
                return Ok(Vec::new());
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    Err(if asked {
        "The question in the browser window was not answered"
    } else {
        "Could not connect"
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_finders_are_left_out_and_counted() {
        let hit = |url: &str| Hit {
            title: "Fixture".into(),
            url: url.into(),
            ..Hit::default()
        };
        let found = leave_out_people_finders(vec![
            hit("https://www.whitepages.com/phone/1"),
            hit("https://spokeo.com/x"),
            hit("https://notspokeo.com/x"),
            hit("https://example.org/?from=whitepages.com"),
        ]);
        assert_eq!((found.hits.len(), found.hidden), (2, 2));
    }

    #[test]
    fn only_web_pages_with_a_title_are_read() {
        let hits = read_hits(&json!({"hits": [
            {"title": "Fixture", "url": "https://example.org", "text": "Preview"},
            {"title": "Fixture", "url": "javascript:alert(1)", "text": ""},
            {"title": "", "url": "https://example.org", "text": ""}]}));
        assert_eq!(hits.len(), 1);
        assert!(read_hits(&Value::Null).is_empty());
    }

    #[test]
    #[ignore = "opens a browser and searches the real web for a public business"]
    fn live_search_finds_a_public_business() {
        let cancel = AtomicBool::new(false);
        let hits = search("+1 212-254-2246", &cancel, &|| println!("needs a person")).unwrap();
        println!("{hits:#?}");
        assert!(hits.iter().any(|hit| hit.title.contains("Katz")));
    }

    /// A page on this computer, so that no real site is asked.
    fn made_up_page() -> String {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", server.local_addr().unwrap());
        thread::spawn(move || {
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 22\r\nConnection: close\r\n\r\n<title>Fixture</title>",
                );
            }
        });
        address
    }

    fn title(window: &mut Window) -> Result<Value, String> {
        window.settle(&AtomicBool::new(false), &|| {})?;
        window.eval("document.title")
    }

    #[test]
    #[ignore = "opens browser windows on a made-up page on this computer"]
    fn live_window_opens_again_after_it_was_closed() {
        let (page, cancel) = (made_up_page(), AtomicBool::new(false));
        let mut window = Window::open(&page, &cancel).unwrap();
        assert_eq!(title(&mut window).unwrap(), "Fixture");
        // A dropped connection alone is no reason to give up.
        let socket = &window.browser.page.as_ref().unwrap().socket;
        socket.get_ref().shutdown(std::net::Shutdown::Both).unwrap();
        assert_eq!(window.eval("document.title").unwrap(), "Fixture");
        // The user closes the window.
        close(window.browser.page.as_ref().unwrap().port);
        thread::sleep(Duration::from_secs(1));
        assert_eq!(window.eval("document.title").unwrap_err(), CLOSED);
        drop(window);
        for _ in 0..2 {
            let mut window = Window::open(&page, &cancel).unwrap();
            assert_eq!(title(&mut window).unwrap(), "Fixture");
        }
    }

    #[test]
    #[ignore = "opens browser windows on a made-up page on this computer"]
    fn live_window_opens_when_the_started_program_hands_over() {
        let folder = tempfile::tempdir().unwrap();
        let script = |name: &str, line: &str| {
            let (path, text) = if cfg!(windows) {
                (
                    folder.path().join(format!("{name}.cmd")),
                    format!("@{line}\r\n"),
                )
            } else {
                (folder.path().join(name), format!("#!/bin/sh\n{line}\n"))
            };
            std::fs::write(&path, text).unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            path
        };
        let browser = find_browsers()[0].display().to_string();
        let hands_over = script(
            "over",
            &if cfg!(windows) {
                format!("start \"\" \"{browser}\" %*")
            } else {
                format!("'{browser}' \"$@\" &")
            },
        );
        let ends = script("ends", "exit 0");
        let (page, cancel) = (made_up_page(), AtomicBool::new(false));
        let problem = open_first(std::slice::from_ref(&ends), &page, &cancel).err();
        assert_eq!(
            problem.as_deref(),
            Some("The browser stopped before it opened a window")
        );
        // The next browser gets its turn, even if it is started in a roundabout way.
        let browser = open_first(&[ends, hands_over], &page, &cancel).unwrap();
        let profile = browser.profile.as_ref().unwrap().path().to_owned();
        let mut window = Window { browser };
        assert_eq!(title(&mut window).unwrap(), "Fixture");
        drop(window);
        assert!(!profile.exists(), "the browser was not closed");
    }
}
