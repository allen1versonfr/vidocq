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

/// Edge comes with every Windows 10 and 11 computer.
#[cfg(windows)]
fn find_browser() -> Option<PathBuf> {
    let programs = [
        r"Microsoft\Edge\Application\msedge.exe",
        r"Google\Chrome\Application\chrome.exe",
    ];
    let folders = ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"];
    programs
        .iter()
        .flat_map(|program| {
            folders
                .iter()
                .filter_map(std::env::var_os)
                .map(move |folder| PathBuf::from(folder).join(program))
        })
        .find(|path| path.is_file())
}

#[cfg(not(windows))]
fn find_browser() -> Option<PathBuf> {
    std::env::var_os("VIDOCQ_BROWSER").map(PathBuf::from)
}

struct Browser {
    process: Child,
    page: Option<Page>,
    /// Removed when the browser is gone.
    profile: Option<tempfile::TempDir>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(page) = &mut self.page {
            let _ = page.call("Browser.close", json!({}));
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
}

const CLOSED: &str = "Its window was closed before the search was done";
const NOT_OPENED: &str = "Its browser window didn't open";

impl Page {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.last += 1;
        let request = json!({"id": self.last, "method": method, "params": params});
        self.socket
            .send(Message::text(request.to_string()))
            .map_err(|_| CLOSED)?;
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            match self.socket.read() {
                Ok(Message::Text(answer)) => {
                    let answer: Value =
                        serde_json::from_str(answer.as_str()).map_err(|error| error.to_string())?;
                    if answer["id"] == self.last {
                        return Ok(answer);
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return Err(CLOSED.into()),
            }
        }
        Err("Its browser window stopped answering".into())
    }
}

/// The browser notes its port in the profile folder once it is ready.
fn read_port(profile: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    text.lines().next()?.trim().parse().ok()
}

fn connect(port: u16) -> Option<Page> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let answer = client
        .get(format!("http://127.0.0.1:{port}/json/list"))
        .send()
        .ok()?;
    let tabs: Value = serde_json::from_str(&answer.text().ok()?).ok()?;
    let tab = tabs.as_array()?.iter().find(|tab| {
        tab["type"] == "page"
            && tab["url"]
                .as_str()
                .is_some_and(|url| url.starts_with("http"))
    })?;
    let stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    let address = tab["webSocketDebuggerUrl"].as_str()?;
    let (socket, _) = tungstenite::client(address, stream).ok()?;
    Some(Page { socket, last: 0 })
}

fn open(url: &str, cancel: &AtomicBool) -> Result<Browser, String> {
    let program = find_browser().ok_or("It needs Microsoft Edge or Google Chrome")?;
    let profile = tempfile::Builder::new()
        .prefix("vidocq-web-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let process = Command::new(program)
        // Port 0 lets the browser pick a free one. It only listens on this computer.
        .arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--window-size=900,700",
            "--new-window",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| NOT_OPENED)?;
    let mut browser = Browser {
        process,
        page: None,
        profile: Some(profile),
    };
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end && !cancel.load(Ordering::Relaxed) {
        let folder = browser.profile.as_ref().map(tempfile::TempDir::path);
        browser.page = folder.and_then(read_port).and_then(connect);
        if browser.page.is_some() {
            return Ok(browser);
        }
        if !matches!(browser.process.try_wait(), Ok(None)) {
            return Err(CLOSED.into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    Err(NOT_OPENED.into())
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
            "The question in its window was not answered"
        } else {
            "The page didn't load"
        }
        .into())
    }

    /// A file that belongs to the page, loaded by the page itself.
    pub fn load(&mut self, url: &str, largest: usize) -> Option<Vec<u8>> {
        let page = self.page().ok()?;
        let tree = page.call("Page.getFrameTree", json!({})).ok()?;
        let frame = &tree["result"]["frameTree"]["frame"]["id"];
        let answer = page
            .call(
                "Network.loadNetworkResource",
                json!({"frameId": frame, "url": url,
                    "options": {"disableCache": false, "includeCredentials": true}}),
            )
            .ok()?;
        let resource = &answer["result"]["resource"];
        let stream = resource["stream"].as_str()?.to_owned();
        let good = resource["success"] == true && resource["httpStatusCode"] == 200;
        let mut bytes = Vec::new();
        let mut whole = false;
        while good && bytes.len() <= largest {
            let Ok(part) = page.call("IO.read", json!({"handle": stream, "size": 1_000_000}))
            else {
                break;
            };
            let part = &part["result"];
            let data = part["data"].as_str().unwrap_or_default();
            if part["base64Encoded"] == true {
                bytes.extend(BASE64.decode(data).ok()?);
            } else {
                bytes.extend(data.as_bytes());
            }
            if part["eof"] != false {
                whole = part["eof"] == true;
                break;
            }
        }
        let _ = page.call("IO.close", json!({"handle": stream}));
        (whole && bytes.len() <= largest).then_some(bytes)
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
        "The question in its window was not answered"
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
}
