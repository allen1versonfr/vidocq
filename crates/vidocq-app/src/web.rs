//! Opens pages in a browser window of its own: to search the web, and for sites that
//! only answer a real visitor.
//!
//! The window is an ordinary, visible one with an empty temporary profile: it knows
//! nothing about the user, and nothing about the visit stays behind. When the
//! site wants to know whether a person is there, the user answers it in the window.
//! Only the page that saves posts keeps its profile, so the user can stay signed in.

use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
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

use crate::app_log;

/// Search engines, in the order they are asked. They find different pages. Google and Brave
/// turn automatic visitors away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    DuckDuckGo,
    Bing,
}

impl Engine {
    pub const ALL: [Self; 2] = [Self::DuckDuckGo, Self::Bing];

    pub fn name(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Bing => "Bing",
        }
    }

    /// The page with the answers. Nothing is left out as unsuitable.
    fn page(self, query: &str) -> Result<String, String> {
        let (address, everything) = match self {
            Self::DuckDuckGo => ("https://duckduckgo.com/", ("kp", "-2")),
            Self::Bing => ("https://www.bing.com/search", ("adlt", "off")),
        };
        reqwest::Url::parse_with_params(address, [("q", query), everything])
            .map(String::from)
            .map_err(|error| error.to_string())
    }
}

/// Whether this source is one of the search engines.
pub fn is_engine(source: &str) -> bool {
    Engine::ALL.iter().any(|engine| engine.name() == source)
}

/// One question for one search engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub engine: Engine,
    pub query: String,
}

/// Asks every engine everything, in turns, so none gets many questions in a row.
pub fn questions(queries: &[String]) -> Vec<Question> {
    let ask = |query: &String| {
        Engine::ALL.map(|engine| Question {
            engine,
            query: query.clone(),
        })
    };
    queries.iter().flat_map(ask).collect()
}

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

pub enum Step {
    /// The search page asks whether a person is there.
    NeedsPerson,
    /// What one engine said to one question, while the next one is asked.
    Part(Engine, Result<Vec<Hit>, String>),
    /// All questions were asked, or why the rest were not.
    Done(Result<(), String>),
}

/// The same page is often found several times, under slightly different addresses.
pub fn page_key(url: &str) -> String {
    let url = url.split('#').next().unwrap_or_default();
    let url = url.split_once("://").map_or(url, |(_, rest)| rest);
    let url = url.strip_prefix("www.").unwrap_or(url);
    let (host, path) = url.split_once('/').unwrap_or((url, ""));
    format!("{}/{}", host.to_lowercase(), path.trim_end_matches('/'))
}

/// Adds pages that are not in the list yet.
pub fn merge(list: &mut Vec<Hit>, new: Vec<Hit>) {
    for hit in new {
        let key = page_key(&hit.url);
        match list.iter_mut().find(|known| page_key(&known.url) == key) {
            // One of the previews may show what was looked up and the other not.
            Some(known) if hit.exact && !known.exact => *known = hit,
            Some(_) => {}
            None => list.push(hit),
        }
    }
}

/// What the engines said so far.
#[derive(Clone, Debug, Default)]
pub struct Findings {
    pub hits: Vec<Hit>,
    pub asked: Vec<String>,
    pub failed: Vec<(String, String)>,
}

impl Findings {
    /// An engine that answered at least once has been asked.
    pub fn add(&mut self, engine: Engine, answer: Result<Vec<Hit>, String>) {
        let name = engine.name().to_owned();
        match answer {
            Ok(hits) => {
                merge(&mut self.hits, hits);
                self.failed.retain(|(failed, _)| *failed != name);
                if !self.asked.contains(&name) {
                    self.asked.push(name);
                }
            }
            Err(reason) => {
                if !self.asked.contains(&name)
                    && !self.failed.iter().any(|(failed, _)| *failed == name)
                {
                    self.failed.push((name, reason));
                }
            }
        }
    }

    /// Engines that were never reached are named with the reason.
    pub fn stop(&mut self, reason: &str) {
        for engine in Engine::ALL {
            self.add(engine, Err(reason.to_owned()));
        }
    }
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

/// Several lookups can start together. One window at a time is less confusing, and search
/// engines trust it more.
fn wait_for_turn(cancel: &AtomicBool) -> Result<MutexGuard<'static, ()>, String> {
    static TURN: Mutex<()> = Mutex::new(());
    loop {
        match TURN.try_lock() {
            Ok(turn) => return Ok(turn),
            Err(TryLockError::Poisoned(turn)) => return Ok(turn.into_inner()),
            Err(TryLockError::WouldBlock) if cancel.load(Ordering::Relaxed) => {
                return Err(SKIPPED.into());
            }
            Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Asks one question after another in the same window.
pub fn start(questions: Vec<Question>, repaint: impl Fn() + Send + 'static) -> Search {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    thread::spawn(move || {
        let tell = |step| {
            let _ = sender.send(step);
            repaint();
        };
        let done = wait_for_turn(&stop).and_then(|_turn| {
            search_all(
                &questions,
                &stop,
                &|| tell(Step::NeedsPerson),
                &|engine, found| tell(Step::Part(engine, found)),
            )
        });
        tell(Step::Done(done));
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

pub fn is_people_finder(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    PEOPLE_FINDERS.iter().any(|site| belongs_to(host, site))
}

fn belongs_to(host: &str, site: &str) -> bool {
    host.strip_suffix(site)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Whether the page is on this site or a part of it, such as news.example.edu.
pub fn is_on_site(url: &str, site: &str) -> bool {
    reqwest::Url::parse(url)
        .is_ok_and(|url| url.host_str().is_some_and(|host| belongs_to(host, site)))
}

/// Opens an ordinary window on this page with an empty temporary profile, and removes the
/// profile when the user has closed it.
// shortcut: a window still open when Vidocq quits leaves its profile in the temp folder.
pub fn show_page(url: &str) -> Result<(), String> {
    let program = find_browsers().into_iter().next();
    let program = program.ok_or("No Microsoft Edge or Google Chrome was found.")?;
    let profile = tempfile::Builder::new()
        .prefix("vidocq-page-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let folder = profile.path().to_owned();
    let process =
        start_program(&program, &folder, url, false).map_err(|error| error.to_string())?;
    let mut browser = Browser {
        program,
        process,
        away: true,
        page: None,
        profile: Some(profile),
        kept: None,
    };
    thread::spawn(move || browser.wait_until_closed(&folder, &AtomicBool::new(false), None));
    Ok(())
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
    program: PathBuf,
    process: Child,
    /// The user answered in an ordinary window, and this one has to be opened again.
    away: bool,
    page: Option<Page>,
    /// Removed when the browser is gone.
    profile: Option<tempfile::TempDir>,
    /// A profile that stays, instead of a temporary one.
    kept: Option<PathBuf>,
}

impl Browser {
    fn folder(&self) -> Option<&Path> {
        let kept = self.kept.as_deref();
        kept.or_else(|| self.profile.as_ref().map(tempfile::TempDir::path))
    }

    /// Starts the program on this page, and waits until its window can be used.
    fn launch(&mut self, url: &str, cancel: &AtomicBool) -> Result<(), String> {
        let folder = self.folder().ok_or(NOT_OPENED)?.to_owned();
        // The port of the last time would lead nowhere.
        let _ = std::fs::remove_file(folder.join("DevToolsActivePort"));
        self.process =
            start_program(&self.program, &folder, url, true).map_err(|error| error.to_string())?;
        self.wait_for_page(url, cancel)
            .map_err(|failed| match failed {
                Failed::Useless(reason) | Failed::Final(reason) => reason,
            })
    }

    /// Lets the user answer in an ordinary window with the same profile. This one tells
    /// every site that a program controls it, and some then never accept an answer.
    /// Ends when the user closes that window.
    fn let_user_answer(&mut self, url: &str, cancel: &AtomicBool) -> Result<(), String> {
        self.quit();
        self.away = true;
        let folder = self.folder().ok_or(NOT_OPENED)?.to_owned();
        self.process =
            start_program(&self.program, &folder, url, false).map_err(|error| error.to_string())?;
        self.wait_until_closed(&folder, cancel, Some(Duration::from_secs(300)))
    }

    fn wait_until_closed(
        &mut self,
        folder: &Path,
        cancel: &AtomicBool,
        limit: Option<Duration>,
    ) -> Result<(), String> {
        let began = Instant::now();
        let mut gone = 0;
        // The program may hand over to another one and end, but the profile stays in use.
        while gone < 4 {
            let problem = if cancel.load(Ordering::Relaxed) {
                Some("You stopped it")
            } else if limit.is_some_and(|limit| began.elapsed() > limit) {
                Some("The question in the browser window was not answered")
            } else {
                None
            };
            if let Some(problem) = problem {
                let _ = self.process.kill();
                let _ = self.process.wait();
                return Err(problem.into());
            }
            let ended = !matches!(self.process.try_wait(), Ok(None));
            let waits = began.elapsed() < Duration::from_secs(3);
            gone = if ended && !waits && !in_use(folder) {
                gone + 1
            } else {
                0
            };
            thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    }

    /// Closes the browser. The profile stays.
    fn quit(&mut self) {
        // The connection to the tab may be gone while the browser still runs.
        self.page = None;
        let port = self.folder().and_then(read_port);
        if let Some(port) = port {
            close(port);
        }
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && matches!(self.process.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(100));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
        // A browser that was started by another program can only be waited for by its profile.
        let folder = self.folder().map(Path::to_owned);
        for _ in 0..100 {
            if !folder.as_deref().is_some_and(in_use) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Browsers keep this file for as long as they use a profile.
fn in_use(profile: &Path) -> bool {
    let lock = if cfg!(windows) {
        "lockfile"
    } else {
        "SingletonLock"
    };
    std::fs::symlink_metadata(profile.join(lock)).is_ok()
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.quit();
        // Helper programs of the browser let go of their files a little later.
        if let Some(folder) = self.profile.take().map(tempfile::TempDir::keep) {
            for _ in 0..60 {
                let _ = std::fs::remove_dir_all(&folder);
                thread::sleep(Duration::from_millis(250));
                // They may also have put something back meanwhile.
                if !folder.exists() {
                    break;
                }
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
    /// Parts of the addresses whose answers are collected.
    listening: &'static [&'static str],
    /// Answers that are still arriving.
    arriving: HashMap<String, Heard>,
    arrived: Vec<(String, Heard)>,
}

/// An answer that a site gave to its own page.
struct Heard {
    code: u16,
    url: String,
}

/// The same answer with its text, which only comes with a good one.
pub struct Reply {
    pub code: u16,
    pub url: String,
    pub text: String,
}

const EMPTY: &str = "about:blank";
const CLOSED: &str = "The browser window was closed before Vidocq was done";
const NOT_OPENED: &str = "The browser window didn't open";
/// How long a busy browser may take to answer. One that was closed refuses at once.
const BUSY: Duration = Duration::from_secs(10);

impl Page {
    /// Asks once more over a new connection when the old one drops but the tab is still there.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if let Some(answer) = self.ask(method, &params)? {
            return Ok(answer);
        }
        let mut fresh =
            connect(self.port, |other| other["id"] == self.tab.as_str()).ok_or(CLOSED)?;
        fresh.listening = self.listening;
        fresh.arrived = std::mem::take(&mut self.arrived);
        *self = fresh;
        if !self.listening.is_empty() {
            self.ask("Network.enable", &json!({}))?;
        }
        self.ask(method, &params)?.ok_or_else(|| CLOSED.into())
    }

    /// Remembers which of the wanted answers the page has received.
    fn notice(&mut self, event: &Value) {
        let params = &event["params"];
        let Some(id) = params["requestId"].as_str() else {
            return;
        };
        match event["method"].as_str() {
            Some("Network.responseReceived") => {
                let url = params["response"]["url"].as_str().unwrap_or_default();
                if self.listening.iter().any(|part| url.contains(part)) {
                    let code = params["response"]["status"].as_u64().unwrap_or(0) as u16;
                    let url = url.to_owned();
                    self.arriving.insert(id.into(), Heard { code, url });
                }
            }
            Some("Network.loadingFinished" | "Network.loadingFailed") => {
                if let Some(heard) = self.arriving.remove(id) {
                    self.arrived.push((id.into(), heard));
                }
            }
            _ => {}
        }
    }

    /// The answer, or nothing when the connection dropped.
    fn ask(&mut self, method: &str, params: &Value) -> Result<Option<Value>, String> {
        self.last += 1;
        let request = json!({"id": self.last, "method": method, "params": params});
        if let Err(error) = self.socket.send(Message::text(request.to_string())) {
            app_log::note(format!("Window: the connection dropped ({error})"));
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
                    self.notice(&answer);
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(error) => {
                    app_log::note(format!("Window: the connection dropped ({error})"));
                    return Ok(None);
                }
            }
        }
        Err("The browser window stopped answering".into())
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
        .timeout(BUSY)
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
    stream.set_read_timeout(Some(BUSY)).ok()?;
    let address = target["webSocketDebuggerUrl"].as_str()?;
    let (socket, _) = tungstenite::client(address, stream).ok()?;
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok()?;
    Some(socket)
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
        listening: &[],
        arriving: HashMap::new(),
        arrived: Vec::new(),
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
    if wanted == EMPTY {
        return tab["url"] == EMPTY;
    }
    let host = |url: &str| Some(reqwest::Url::parse(url).ok()?.host_str()?.to_owned());
    let tab = tab["url"].as_str().and_then(host);
    tab.is_some() && tab == host(wanted)
}

enum Failed {
    /// The program never opened a window that can be used: another browser may do better.
    Useless(String),
    Final(String),
}

fn open_first(
    programs: &[PathBuf],
    kept: Option<&Path>,
    url: &str,
    cancel: &AtomicBool,
) -> Result<Browser, String> {
    let mut problem = "It needs Microsoft Edge or Google Chrome".to_owned();
    for program in programs {
        let (name, host) = (browser_name(program), app_log::host(url));
        match open_with(program, kept, url, cancel) {
            Ok(browser) => {
                app_log::note(format!("Window: {name} opened {host}"));
                return Ok(browser);
            }
            Err(Failed::Useless(reason)) => {
                app_log::note(format!("Window: {reason}"));
                problem = reason;
            }
            Err(Failed::Final(reason)) => {
                app_log::note(format!("Window: {name} for {host}: {reason}"));
                return Err(reason);
            }
        }
    }
    Err(problem)
}

fn open_with(
    program: &Path,
    kept: Option<&Path>,
    url: &str,
    cancel: &AtomicBool,
) -> Result<Browser, Failed> {
    let name = browser_name(program);
    let failed = |error: std::io::Error| Failed::Final(error.to_string());
    let (profile, folder) = match kept {
        // Edge and Chrome can't share a profile.
        Some(kept) => {
            let folder = kept.join(program.file_stem().unwrap_or_default());
            std::fs::create_dir_all(&folder).map_err(failed)?;
            // The port of the last visit would lead nowhere.
            let _ = std::fs::remove_file(folder.join("DevToolsActivePort"));
            (None, folder)
        }
        None => {
            let profile = tempfile::Builder::new()
                .prefix("vidocq-web-")
                .tempdir()
                .map_err(failed)?;
            let folder = profile.path().to_owned();
            (Some(profile), folder)
        }
    };
    let process = start_program(program, &folder, url, true)
        .map_err(|_| Failed::Useless(format!("{name} could not be started")))?;
    let mut browser = Browser {
        program: program.to_owned(),
        process,
        away: false,
        page: None,
        kept: profile.is_none().then_some(folder),
        profile,
    };
    browser.wait_for_page(url, cancel)?;
    Ok(browser)
}

/// `steered` is how Vidocq opens pages. Without it, this is an ordinary browser window.
fn start_program(
    program: &Path,
    folder: &Path,
    url: &str,
    steered: bool,
) -> std::io::Result<Child> {
    let mut command = Command::new(program);
    if steered {
        // Port 0 lets the browser pick a free one. It only listens on this computer.
        command.args([
            "--remote-debugging-port=0",
            // Without this the page sees `navigator.webdriver` as true, and TikTok
            // answers "This browser may not be secure" on its sign-in page.
            "--disable-blink-features=AutomationControlled",
        ]);
    }
    command
        .arg(format!("--user-data-dir={}", folder.display()))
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
}

fn browser_name(program: &Path) -> &'static str {
    match program.file_stem().and_then(|name| name.to_str()) {
        Some("msedge") => "Microsoft Edge",
        Some("chrome") => "Google Chrome",
        _ => "The browser",
    }
}

impl Browser {
    fn wait_for_page(&mut self, url: &str, cancel: &AtomicBool) -> Result<(), Failed> {
        let name = browser_name(&self.program);
        self.away = false;
        let began = Instant::now();
        let mut ended = None;
        while began.elapsed() < Duration::from_secs(30) && !cancel.load(Ordering::Relaxed) {
            let port = self.folder().and_then(read_port);
            // The browser may show a page of its own first, such as a welcome page.
            let patient = began.elapsed() < Duration::from_secs(6);
            self.page = port.and_then(|port| {
                connect(port, |tab| same_host(tab, url))
                    .or_else(|| (!patient).then(|| connect(port, is_web)).flatten())
            });
            if self.page.is_some() {
                return Ok(());
            }
            // The program that was started may hand over to another one and end, as Edge does.
            // That one can be slow to start, but it holds the profile for as long as it runs.
            let runs =
                matches!(self.process.try_wait(), Ok(None)) || self.folder().is_some_and(in_use);
            if runs {
                ended = None;
            } else if ended.is_none() {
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
        // A browser that never gave its port can't be steered.
        let steered = self.folder().and_then(read_port).is_some();
        Err(if steered || cancel.load(Ordering::Relaxed) {
            Failed::Final(NOT_OPENED.into())
        } else {
            Failed::Useless(NOT_OPENED.into())
        })
    }
}

/// Reads the results of any of the engines. `more` presses the button for further ones.
const READ: &str = r##"(() => {
    const all = (list, read) => [...document.querySelectorAll(list)].map(read);
    const text = (part, wanted) => part.querySelector(wanted)?.innerText || "";
    const link = (part, wanted) => part.querySelector(wanted)?.href || "";
    const engines = {
        "duckduckgo.com": {
            hits: () => all('article[data-testid="result"]', result => ({
                title: text(result, '[data-testid="result-title-a"]'),
                url: link(result, '[data-testid="result-title-a"]'),
                text: text(result, '[data-result="snippet"]'),
            })),
            person: '[class*="anomaly-modal"]',
            more: "#more-results",
        },
        "www.bing.com": {
            hits: () => all("li.b_algo", result => {
                let url = link(result, "h2 a");
                // Bing hides the address of the page inside one of its own.
                try {
                    const packed = new URL(url).searchParams.get("u") || "";
                    if (new URL(url).pathname === "/ck/a" && packed.startsWith("a1"))
                        url = decodeURIComponent(escape(atob(
                            packed.slice(2).replace(/-/g, "+").replace(/_/g, "/"))));
                } catch {}
                return {
                    title: text(result, "h2 a"),
                    url,
                    text: text(result, ".b_caption p") || text(result, "p"),
                };
            }),
            person: '#b_captcha, .captcha, iframe[src*="challenges.cloudflare.com"]',
        },
    };
    const engine = engines[location.hostname];
    if (!engine) return { ready: false, person: false, more: false, hits: [] };
    const hits = engine.hits();
    return {
        ready: document.readyState === "complete",
        person: !hits.length && !!document.querySelector(engine.person),
        more: !!engine.more && !!document.querySelector(engine.more),
        hits,
    };
})()"##;

const PRESS_MORE: &str = r##"document.querySelector("#more-results")?.click()"##;

/// A window that visits pages one after another.
pub struct Window {
    browser: Browser,
    listening: &'static [&'static str],
}

impl From<Browser> for Window {
    fn from(browser: Browser) -> Self {
        Self {
            browser,
            listening: &[],
        }
    }
}

/// How long a question may take to go away by itself.
const PATIENCE: Duration = Duration::from_secs(8);
const STILL_ASKING: &str = "The site still asks whether a person is there, also after the answer. \
                            It doesn't let Vidocq in right now. Try again later";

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
        open_first(&find_browsers(), None, url, cancel).map(Self::from)
    }

    /// Opens a window that remembers in this folder where the user signed in.
    pub fn open_kept(folder: &Path, url: &str, cancel: &AtomicBool) -> Result<Self, String> {
        open_first(&find_browsers(), Some(folder), url, cancel).map(Self::from)
    }

    /// Whether the site has set a cookie with this name. Its value is not looked at.
    pub fn has_cookie(&mut self, url: &str, name: &str) -> Result<bool, String> {
        let answer = self
            .page()?
            .call("Network.getCookies", json!({"urls": [url]}))?;
        let cookies = answer["result"]["cookies"].as_array();
        Ok(cookies.is_some_and(|all| all.iter().any(|cookie| cookie["name"] == name)))
    }

    /// Collects what the page itself loads from addresses that contain one of these parts.
    pub fn listen(&mut self, parts: &'static [&'static str]) -> Result<(), String> {
        self.listening = parts;
        let page = self.page()?;
        page.listening = parts;
        page.call("Network.enable", json!({}))?;
        Ok(())
    }

    /// What the page was told since the last time, oldest first.
    pub fn heard(&mut self) -> Result<Vec<Reply>, String> {
        let page = self.page()?;
        let mut replies = Vec::new();
        for (id, Heard { code, url }) in std::mem::take(&mut page.arrived) {
            let mut text = String::new();
            if code == 200 {
                let answer = page.call("Network.getResponseBody", json!({"requestId": id}))?;
                let body = &answer["result"];
                text = body["body"].as_str().unwrap_or_default().to_owned();
                if body["base64Encoded"] == true {
                    let bytes = BASE64.decode(text).unwrap_or_default();
                    text = String::from_utf8_lossy(&bytes).into_owned();
                }
            }
            replies.push(Reply { code, url, text });
        }
        Ok(replies)
    }

    fn page(&mut self) -> Result<&mut Page, String> {
        if self.browser.away {
            self.reopen(EMPTY, &AtomicBool::new(false))?;
        }
        self.browser.page.as_mut().ok_or_else(|| NOT_OPENED.into())
    }

    /// Opens the steered window again after an ordinary one, and goes on listening.
    fn reopen(&mut self, url: &str, cancel: &AtomicBool) -> Result<(), String> {
        self.browser.launch(url, cancel)?;
        if !self.listening.is_empty() {
            self.listen(self.listening)?;
        }
        Ok(())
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
        let (mut asked, mut ready) = (None, 0);
        let mut answered = false;
        while Instant::now() < end {
            if cancel.load(Ordering::Relaxed) {
                return Err("You stopped it".into());
            }
            let state = self.eval(STATE)?;
            if state["person"] == true {
                ready = 0;
                let since = *asked.get_or_insert_with(|| {
                    app_log::note(format!(
                        "Window: the site asks whether a person is there (code {})",
                        state["code"]
                    ));
                    needs_person();
                    Instant::now()
                });
                // Some questions go away by themselves after a few seconds.
                if since.elapsed() < PATIENCE {
                    end = Instant::now() + Duration::from_secs(30);
                } else if answered {
                    app_log::note("Window: it still asks after the answer, so Vidocq gives up");
                    return Err(STILL_ASKING.into());
                } else {
                    let url = self.eval("location.href")?;
                    let url = url.as_str().unwrap_or_default().to_owned();
                    app_log::note("Window: a normal window opens for the answer");
                    if let Err(problem) = self.browser.let_user_answer(&url, cancel) {
                        app_log::note(format!("Window: {problem}"));
                        return Err(problem);
                    }
                    app_log::note("Window: the normal window was closed, Vidocq goes on");
                    self.reopen(&url, cancel)?;
                    answered = true;
                    asked = Some(Instant::now());
                    end = Instant::now() + Duration::from_secs(30);
                }
            } else if state["ready"] == true {
                // Pages fill themselves in a little after loading.
                ready += 1;
                if ready > 4 {
                    app_log::note(format!(
                        "Window: the page is there (code {})",
                        state["code"]
                    ));
                    let html = self.eval("document.documentElement.outerHTML")?;
                    return Ok(Visit {
                        code: state["code"].as_u64().unwrap_or(0) as u16,
                        html: html.as_str().unwrap_or_default().to_owned(),
                    });
                }
            }
            thread::sleep(Duration::from_millis(500));
        }
        Err("The page didn't load".into())
    }

    /// A public file that belongs to the page, loaded by the page itself. The problem is
    /// told in plain words.
    pub fn load(&mut self, url: &str, largest: usize) -> Result<Vec<u8>, String> {
        // Picture servers let every site use their files, but only without cookies.
        let first = self.load_with(url, largest, false);
        // Where the user signed in, some files are only for the one who opened the page.
        if first.is_err() && self.browser.kept.is_some() {
            return self.load_with(url, largest, true).or(first);
        }
        first
    }

    fn load_with(&mut self, url: &str, largest: usize, cookies: bool) -> Result<Vec<u8>, String> {
        let page = self.page()?;
        let tree = page.call("Page.getFrameTree", json!({}))?;
        let frame = &tree["result"]["frameTree"]["frame"]["id"];
        let answer = page.call(
            "Network.loadNetworkResource",
            json!({"frameId": frame, "url": url,
                "options": {"disableCache": false, "includeCredentials": cookies}}),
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

/// Bing marks its links with a number for the visitor.
fn without_tracker(address: &str) -> String {
    let Some((page, query)) = address.split_once('?') else {
        return address.to_owned();
    };
    if query.contains('#') {
        return address.to_owned();
    }
    let kept: Vec<_> = query
        .split('&')
        .filter(|part| !part.starts_with("msockid="))
        .collect();
    if kept.is_empty() {
        page.to_owned()
    } else {
        format!("{page}?{}", kept.join("&"))
    }
}

fn read_hits(value: &Value) -> Vec<Hit> {
    let hits: Vec<Hit> = serde_json::from_value(value["hits"].clone()).unwrap_or_default();
    let web = |hit: &Hit| hit.url.starts_with("https://") || hit.url.starts_with("http://");
    hits.into_iter()
        .filter(web)
        .map(|hit| Hit {
            url: without_tracker(&hit.url),
            // A page without a title still counts.
            title: if hit.title.is_empty() {
                hit.url
            } else {
                hit.title
            },
            ..hit
        })
        .collect()
}

/// Hands out every answer through `part`. An engine that turns Vidocq away is not asked
/// again, and the others still are.
fn search_all(
    questions: &[Question],
    cancel: &AtomicBool,
    needs_person: &dyn Fn(),
    part: &dyn Fn(Engine, Result<Vec<Hit>, String>),
) -> Result<(), String> {
    let mut window: Option<Window> = None;
    // Engines that want to know whether a person is there wait until the others are done.
    let (mut waiting, mut refused) = (Vec::new(), Vec::new());
    let mut queue: VecDeque<_> = questions.iter().map(|question| (question, false)).collect();
    while let Some((question, patient)) = queue.pop_front() {
        let Question { engine, query } = question;
        if refused.contains(engine) {
            continue;
        }
        if waiting.contains(engine) && !patient {
            queue.push_back((question, true));
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(SKIPPED.into());
        }
        let page = engine.page(query)?;
        let window = match &mut window {
            Some(window) => {
                // The old results must not be taken for the new ones.
                window.go("about:blank")?;
                window.go(&page)?;
                window
            }
            None => window.insert(Window::open(&page, cancel)?),
        };
        let answer = match read_results(window, cancel, patient.then_some(needs_person))? {
            Read::Hits(hits) => Ok(hits),
            Read::Person => {
                waiting.push(*engine);
                queue.push_back((question, true));
                continue;
            }
            Read::Problem(problem) => {
                refused.push(*engine);
                Err(problem.to_owned())
            }
        };
        app_log::note(match &answer {
            Ok(hits) => format!("Web search: {} pages from {}", hits.len(), engine.name()),
            Err(problem) => format!("Web search: {}: {problem}", engine.name()),
        });
        part(*engine, answer);
    }
    Ok(())
}

const SKIPPED: &str = "You skipped it";

enum Read {
    Hits(Vec<Hit>),
    /// It asks whether a person is there, and nobody was told to answer yet.
    Person,
    Problem(&'static str),
}

/// An error is about the window. A problem is only about this engine.
fn read_results(
    window: &mut Window,
    cancel: &AtomicBool,
    needs_person: Option<&dyn Fn()>,
) -> Result<Read, String> {
    let mut end = Instant::now() + Duration::from_secs(25);
    let (mut ready_since, mut asked, mut before) = (None, false, 0);
    // How many there were when more were asked for, and when that was.
    let mut pressed: Option<(usize, Instant)> = None;
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return Err(SKIPPED.into());
        }
        let value = window.eval(READ)?;
        let hits = read_hits(&value);
        // Results arrive in a few pieces: wait until no more are added.
        if !hits.is_empty() && hits.len() == before {
            match pressed {
                None if value["more"] == true => {
                    window.eval(PRESS_MORE)?;
                    pressed = Some((hits.len(), Instant::now()));
                }
                Some((count, since))
                    if hits.len() == count && since.elapsed() < Duration::from_secs(4) => {}
                _ => return Ok(Read::Hits(hits)),
            }
        }
        before = hits.len();
        if value["person"] == true {
            let Some(tell) = needs_person else {
                return Ok(Read::Person);
            };
            if !asked {
                asked = true;
                end = Instant::now() + Duration::from_secs(90);
                tell();
            }
            ready_since = None;
        } else if value["ready"] == true {
            let since = *ready_since.get_or_insert_with(Instant::now);
            // The page doesn't always say so when nothing was found. It just stays empty.
            if before == 0 && since.elapsed() > Duration::from_secs(6) {
                return Ok(Read::Hits(Vec::new()));
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(Read::Problem(if asked {
        "The question in the browser window was not answered"
    } else {
        "It didn't answer in time"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_finders_are_recognized() {
        for finder in ["https://www.whitepages.com/phone/1", "https://spokeo.com/x"] {
            assert!(is_people_finder(finder), "{finder}");
        }
        for other in [
            "https://notspokeo.com/x",
            "https://example.org/?from=whitepages.com",
        ] {
            assert!(!is_people_finder(other), "{other}");
        }
    }

    #[test]
    fn only_web_pages_are_read_also_without_a_title() {
        let hits = read_hits(&json!({"hits": [
            {"title": "Fixture", "url": "https://example.org", "text": "Preview"},
            {"title": "Fixture", "url": "javascript:alert(1)", "text": ""},
            {"title": "", "url": "https://example.org/a", "text": ""}]}));
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].title, "https://example.org/a");
        assert!(read_hits(&Value::Null).is_empty());
        for (marked, clean) in [
            ("https://example.org/a?msockid=1", "https://example.org/a"),
            (
                "https://example.org/a?b=2&msockid=1",
                "https://example.org/a?b=2",
            ),
            ("https://example.org/a?b=2#c", "https://example.org/a?b=2#c"),
        ] {
            assert_eq!(without_tracker(marked), clean);
        }
    }

    #[test]
    #[ignore = "opens a browser and searches the real web for a public business"]
    fn live_search_finds_a_public_business() {
        let cancel = AtomicBool::new(false);
        let found = std::cell::RefCell::new(Findings::default());
        let queries = ["\"(212) 254-2246\"".to_owned(), "212-254-2246".to_owned()];
        search_all(
            &questions(&queries),
            &cancel,
            &|| println!("needs a person"),
            &|engine, answer| {
                println!("{} {:?}", engine.name(), answer.as_ref().map(Vec::len));
                found.borrow_mut().add(engine, answer);
            },
        )
        .unwrap();
        let found = found.into_inner();
        for hit in &found.hits {
            println!("{} | {} | {}", hit.url, hit.title, hit.text);
        }
        for engine in [Engine::DuckDuckGo, Engine::Bing] {
            assert!(found.asked.iter().any(|name| name == engine.name()));
        }
        assert!(found.hits.len() > 10);
        assert!(
            found
                .hits
                .iter()
                .all(|hit| !hit.url.contains("bing.com/ck/"))
        );
        assert!(found.hits.iter().any(|hit| hit.title.contains("Katz")));
    }

    #[test]
    fn findings_name_each_page_once_and_say_who_did_not_answer() {
        let hit = |url: &str, exact| Hit {
            title: "Fixture".into(),
            url: url.into(),
            exact,
            ..Hit::default()
        };
        let mut found = Findings::default();
        found.add(
            Engine::DuckDuckGo,
            Ok(vec![hit("https://www.example.org/A/#top", false)]),
        );
        let second = vec![
            hit("http://example.org/A", true),
            hit("https://example.org/a", false),
            hit("https://example.org/?id=1", false),
        ];
        found.add(Engine::Bing, Ok(second));
        found.add(Engine::Bing, Err("Fixture".into()));
        assert_eq!(found.hits.len(), 3);
        assert!(found.hits[0].exact);
        assert_eq!(found.asked, ["DuckDuckGo", "Bing"]);
        assert!(found.failed.is_empty());
        let mut stopped = Findings::default();
        stopped.add(Engine::DuckDuckGo, Ok(Vec::new()));
        stopped.stop("Stopped");
        assert_eq!(stopped.failed, [("Bing".into(), "Stopped".into())]);
    }

    #[test]
    fn every_engine_is_asked_everything() {
        let asked = questions(&["a b".to_owned(), "c".to_owned()]);
        assert_eq!(asked.len(), 4);
        assert_eq!(
            (asked[3].engine, asked[3].query.as_str()),
            (Engine::Bing, "c")
        );
        assert!(questions(&[]).is_empty());
        let page = Engine::Bing.page("\"a b\"").unwrap();
        assert_eq!(page, "https://www.bing.com/search?q=%22a+b%22&adlt=off");
    }

    /// A page on this computer, so that no real site is asked.
    fn made_up_page() -> String {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", server.local_addr().unwrap());
        thread::spawn(move || {
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                // Browsers also open spare connections that ask nothing. They must not hold up
                // the others.
                thread::spawn(move || {
                    let _ = stream.read(&mut [0; 4096]);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 22\r\nConnection: close\r\n\r\n<title>Fixture</title>",
                    );
                });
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
        let profile = window.browser.folder().unwrap().to_owned();
        let end = Instant::now() + Duration::from_secs(10);
        while in_use(&profile) && Instant::now() < end {
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(window.eval("document.title").unwrap_err(), CLOSED);
        drop(window);
        for _ in 0..2 {
            let mut window = Window::open(&page, &cancel).unwrap();
            assert_eq!(title(&mut window).unwrap(), "Fixture");
        }
    }

    #[test]
    #[ignore = "opens browser windows on a made-up page on this computer"]
    fn live_window_stays_signed_in_and_hears_what_the_page_loads() {
        let (page, cancel) = (made_up_page(), AtomicBool::new(false));
        let folder = tempfile::tempdir().unwrap();
        let open = || {
            let mut window = Window::open_kept(folder.path(), &page, &cancel).unwrap();
            assert_eq!(title(&mut window).unwrap(), "Fixture");
            window
        };
        let mut window = open();
        assert!(!window.has_cookie(&page, "sessionid").unwrap());
        window
            .eval("document.cookie = 'sessionid=made-up; max-age=9999'")
            .unwrap();
        window.listen(&["/wanted"]).unwrap();
        window.eval("fetch('/other'); fetch('/wanted')").unwrap();
        let mut heard = Vec::new();
        for _ in 0..20 {
            window.eval("1").unwrap();
            heard.extend(window.heard().unwrap());
            if !heard.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        assert_eq!(heard.len(), 1);
        assert!(heard[0].url.ends_with("/wanted") && heard[0].text.contains("Fixture"));
        drop(window);
        assert!(open().has_cookie(&page, "sessionid").unwrap());
    }

    /// A site that never accepts an answer from a window that a program controls. In an
    /// ordinary one the "user" answers at once and closes the window.
    fn suspicious_site(accepts: bool) -> String {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/profile", server.local_addr().unwrap());
        thread::spawn(move || {
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                thread::spawn(move || {
                    let mut request = [0; 4096];
                    let size = stream.read(&mut request).unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..size]).into_owned();
                    let (status, body) = if accepts && request.contains("person=yes") {
                        ("200 OK", "<title>Fixture</title>")
                    } else {
                        (
                            "403 Forbidden",
                            "<title>Just a moment...</title><script>if (!navigator.webdriver) {\
                             document.cookie = 'person=yes; max-age=9999';\
                             setTimeout(() => window.close(), 4000) }</script>",
                        )
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        address
    }

    #[test]
    #[ignore = "opens browser windows on a made-up page on this computer"]
    fn live_window_lets_the_user_answer_in_an_ordinary_one() {
        let (cancel, told) = (AtomicBool::new(false), std::cell::Cell::new(0));
        let tell = || told.set(told.get() + 1);
        let mut window = Window::open(&suspicious_site(true), &cancel).unwrap();
        window.listen(&["/wanted"]).unwrap();
        let visit = window.settle(&cancel, &tell).unwrap();
        assert_eq!((visit.code, told.get()), (200, 1));
        assert!(visit.html.contains("Fixture"));
        // It goes on listening in the new window.
        assert_eq!(window.browser.page.as_ref().unwrap().listening, ["/wanted"]);
        drop(window);
        // A site that goes on asking is not asked forever.
        let mut window = Window::open(&suspicious_site(false), &cancel).unwrap();
        assert_eq!(
            window.settle(&cancel, &|| {}).err().as_deref(),
            Some(STILL_ASKING)
        );
        // The window is still there to save what was found.
        window.go("about:blank").unwrap();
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
        let problem = open_first(std::slice::from_ref(&ends), None, &page, &cancel).err();
        assert_eq!(
            problem.as_deref(),
            Some("The browser stopped before it opened a window")
        );
        // The next browser gets its turn, even if it is started in a roundabout way.
        let browser = open_first(&[ends, hands_over], None, &page, &cancel).unwrap();
        let profile = browser.profile.as_ref().unwrap().path().to_owned();
        let mut window = Window::from(browser);
        assert_eq!(title(&mut window).unwrap(), "Fixture");
        drop(window);
        assert!(!profile.exists(), "the browser was not closed");
    }
}
