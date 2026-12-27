//! Saves whom an Instagram or TikTok profile follows, and who follows it.
//!
//! It works like saving posts: the user signs in to the site in a browser window, and
//! Vidocq scrolls through the two lists like a visitor. Lists of private accounts are only
//! read when the site shows them to the user.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    app_log, clock,
    follow_history::{self, FirstSeen},
    media, photos,
    posts::{self, Site},
    sites,
    web::Window,
};

/// The most names that are read from one list.
pub const MOST: usize = 10_000;
/// What `MOST` was in Vidocq 0.47. A saved list of this length was cut off there.
const EARLIER_MOST: usize = 2_000;
/// A list counts as finished when no new name shows up for this long.
const QUIET: Duration = Duration::from_secs(15);
/// Going slower than a person keeps the load on the site low.
const PAUSE: Duration = Duration::from_millis(2_000);
/// How long a list may take to show up before Vidocq tries another way to open it.
const OPENING: Duration = Duration::from_secs(8);

const STOPPED: &str = "You stopped it";

/// Pages of Instagram that look like usernames in an address. On TikTok every username
/// has an @ in front, so nothing can be mistaken there.
const RESERVED: [&str; 22] = [
    "about",
    "accounts",
    "api",
    "archive",
    "blog",
    "challenge",
    "developer",
    "direct",
    "directory",
    "explore",
    "help",
    "legal",
    "p",
    "press",
    "privacy",
    "reel",
    "reels",
    "stories",
    "terms",
    "threads",
    "tv",
    "web",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Following,
    Followers,
}

impl List {
    /// Also the last part of the list's address.
    pub fn name(self) -> &'static str {
        match self {
            Self::Following => "following",
            Self::Followers => "followers",
        }
    }
}

/// What is saved about one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Follows {
    pub platform: String,
    pub username: String,
    /// UTC.
    pub fetched_at: String,
    pub following: Vec<String>,
    pub followers: Vec<String>,
    /// Names are missing that no run has read yet. The next run can't call them new.
    #[serde(default)]
    pub following_partial: bool,
    #[serde(default)]
    pub followers_partial: bool,
    /// What the site's own list data says about accounts, by username. Only Instagram tells.
    #[serde(default)]
    pub flags: BTreeMap<String, Flags>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Flags {
    pub private: bool,
    pub verified: bool,
}

/// Notes the flags of the accounts in one answer of the site.
fn flags(answer: &str, found: &mut BTreeMap<String, Flags>) {
    for value in posts::values(answer) {
        for user in value["users"].as_array().into_iter().flatten() {
            if let (Some(name), Some(private), Some(verified)) = (
                user["username"].as_str(),
                user["is_private"].as_bool(),
                user["is_verified"].as_bool(),
            ) {
                found.insert(name.to_lowercase(), Flags { private, verified });
            }
        }
    }
}

impl Follows {
    /// Whether names may be missing from a list. One that was cut off at the limit isn't
    /// marked as partial.
    pub fn incomplete(&self) -> bool {
        self.following_partial
            || self.followers_partial
            || self.following.len() >= MOST
            || self.followers.len() >= MOST
    }
}

/// Whose lists are saved, without the names in them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SavedProfile {
    pub platform: String,
    pub username: String,
    /// UTC.
    pub fetched_at: String,
}

/// What is different between two saved versions.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub followed: Vec<String>,
    pub unfollowed: Vec<String>,
    pub new_followers: Vec<String>,
    pub lost_followers: Vec<String>,
}

fn username(site: Site, text: &str) -> Option<String> {
    let listed = sites::find(site.name())?;
    let text = text.trim();
    let name = match text.strip_prefix('@') {
        Some(name) => name.to_owned(),
        None => {
            let url = Url::parse(text).ok()?;
            if !matches!(url.scheme(), "http" | "https") {
                return None;
            }
            listed.account_in(&url)?
        }
    };
    let name = name.to_lowercase();
    let reserved = site == Site::Instagram && RESERVED.contains(&name.as_str());
    (listed.valid(&name) && !reserved).then_some(name)
}

/// The usernames in links to profiles and in "@name" texts, each once and in their order.
fn usernames<'a>(site: Site, texts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    texts
        .into_iter()
        .filter_map(|text| username(site, text))
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

/// Sorts the collected usernames into the two lists.
fn load(site: Site, username: &str, collected: &[(List, String)]) -> Follows {
    let names = |wanted: List| {
        let ours = collected.iter().filter(|(list, _)| *list == wanted);
        ours.map(|(_, name)| name.clone()).collect()
    };
    Follows {
        platform: site.name().to_lowercase(),
        username: username.to_lowercase(),
        fetched_at: clock::now(),
        following: names(List::Following),
        followers: names(List::Followers),
        ..Follows::default()
    }
}

fn missing_from(names: &[String], other: &[String]) -> Vec<String> {
    let other: HashSet<_> = other.iter().collect();
    let missing = names.iter().filter(|name| !other.contains(name));
    missing.cloned().collect()
}

/// The new and the gone names of one list. A list that was cut off at the limit doesn't
/// tell who is missing from it.
pub(crate) fn difference(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let unless_cut = |list: &[String], names: Vec<String>| {
        if list.len() >= MOST {
            Vec::new()
        } else {
            names
        }
    };
    (
        unless_cut(old, missing_from(new, old)),
        unless_cut(new, missing_from(old, new)),
    )
}

pub fn compare(old: &Follows, new: &Follows) -> Changes {
    let (mut followed, unfollowed) = difference(&old.following, &new.following);
    let (mut new_followers, lost_followers) = difference(&old.followers, &new.followers);
    if old.following_partial {
        followed.clear();
    }
    if old.followers_partial {
        new_followers.clear();
    }
    Changes {
        followed,
        unfollowed,
        new_followers,
        lost_followers,
    }
}

/// Sorted, each once, and in small letters, because usernames ignore capitals.
fn plain(names: &[String]) -> BTreeSet<String> {
    names.iter().map(|name| name.to_lowercase()).collect()
}

/// The accounts that the profile follows and that follow it back.
pub fn mutual(follows: &Follows) -> Vec<String> {
    let (following, followers) = (plain(&follows.following), plain(&follows.followers));
    following.intersection(&followers).cloned().collect()
}

/// The accounts that the profile follows without being followed back, and those that follow
/// it without being followed back.
pub fn one_way(follows: &Follows) -> (Vec<String>, Vec<String>) {
    let (following, followers) = (plain(&follows.following), plain(&follows.followers));
    (
        following.difference(&followers).cloned().collect(),
        followers.difference(&following).cloned().collect(),
    )
}

/// The number in "1,234 followers" or "1.2M".
fn count(text: &str) -> Option<usize> {
    let word = text
        .split_whitespace()
        .find(|word| word.contains(|c: char| c.is_ascii_digit()))?;
    let times = match word.chars().last()?.to_ascii_uppercase() {
        'K' => 1e3,
        'M' => 1e6,
        'B' => 1e9,
        _ => {
            let digits: String = word.chars().filter(|c| !matches!(c, ',' | '.')).collect();
            return digits.parse().ok();
        }
    };
    let number: f64 = word[..word.len() - 1].replace(',', ".").parse().ok()?;
    Some((number * times) as usize)
}

/// How reading one list went.
#[derive(Clone, Copy, Debug, Default)]
struct Reading {
    /// How many names the site says there are.
    total: Option<usize>,
    /// The site refused to go on.
    blocked: bool,
    /// The user stopped it before the end.
    stopped: bool,
}

impl Reading {
    /// Whether these are all names, or as many as Vidocq reads. Sites also count accounts
    /// that they no longer list, so a few may be missing.
    fn complete(self, found: usize) -> bool {
        if found >= MOST {
            return true;
        }
        if self.stopped {
            return false;
        }
        match self.total {
            Some(total) => found * 10 >= total.min(MOST) * 9,
            None => found > 0 && !self.blocked,
        }
    }
}

/// Adds the names from last time to a list that ended too early. Nobody counts as gone
/// only because the site stopped showing names, or the user stopped the run. Returns what to tell the user.
fn fill_up(
    list: List,
    names: &mut Vec<String>,
    old: Option<&[String]>,
    reading: Reading,
) -> Option<String> {
    if reading.complete(names.len()) {
        return (names.len() >= MOST).then(|| {
            format!(
                "Vidocq reads at most {MOST} names of a list, so it can't tell everything that changed under {}.",
                list.name()
            )
        });
    }
    let of = reading
        .total
        .map_or(String::new(), |total| format!(" of about {total}"));
    let (count, name) = (names.len(), list.name());
    let mut note = if reading.stopped {
        format!("You stopped after {count}{of} names under {name}, so this list is not complete.")
    } else {
        format!(
            "The site only showed {count}{of} names under {name}. The list may be hidden, or the site wants a break."
        )
    };
    if let Some(old) = old {
        names.extend(missing_from(old, names));
        names.truncate(MOST);
        note += " Names from last time were kept.";
    }
    Some(note)
}

/// Where all lists go.
pub fn root() -> Option<PathBuf> {
    let data = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(data).join("Vidocq").join("follows"))
}

/// The folder and the name of the file for this profile.
pub(crate) fn place(
    root: &Path,
    platform: &str,
    username: &str,
    ending: &str,
) -> (PathBuf, String) {
    let folder = root.join(media::safe_name(&platform.to_lowercase()));
    let name = media::safe_name(&username.to_lowercase());
    (folder, format!("{name}.{ending}"))
}

/// The lists that were saved last for this profile.
pub fn saved(root: &Path, platform: &str, username: &str) -> Option<Follows> {
    let (folder, name) = place(root, platform, username, "json");
    let bytes = std::fs::read(folder.join(name)).ok()?;
    let mut follows: Option<Follows> = serde_json::from_slice(&bytes).ok();
    match &mut follows {
        Some(follows) => {
            follows.following_partial |= follows.following.len() == EARLIER_MOST;
            follows.followers_partial |= follows.followers.len() == EARLIER_MOST;
        }
        None => app_log::note("Follows: the list from last time is damaged"),
    }
    follows
}

/// Every profile whose lists are saved, the newest first. Damaged files are left out.
pub fn list(root: &Path) -> Vec<SavedProfile> {
    let files = |folder: &Path| std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut profiles: Vec<SavedProfile> = files(root)
        .flat_map(|folder| files(&folder.path()))
        .filter_map(|file| {
            let path = file.path();
            if path.extension().is_none_or(|ending| ending != "json") {
                return None;
            }
            let bytes = std::fs::read(&path).ok()?;
            let Ok(profile) = serde_json::from_slice::<SavedProfile>(&bytes) else {
                app_log::note("Follows: a saved list is damaged");
                return None;
            };
            // `saved` must find the same file again.
            let (folder, name) = place(root, &profile.platform, &profile.username, "json");
            (Site::find(&profile.platform).is_some() && folder.join(name) == path)
                .then_some(profile)
        })
        .collect();
    profiles.sort_by(|a, b| {
        let newest = b.fetched_at.cmp(&a.fetched_at);
        newest.then_with(|| (&a.platform, &a.username).cmp(&(&b.platform, &b.username)))
    });
    profiles
}

pub fn save(root: &Path, follows: &Follows) -> Result<(), String> {
    let (folder, name) = place(root, &follows.platform, &follows.username, "json");
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let text = serde_json::to_vec_pretty(follows).map_err(|error| error.to_string())?;
    media::write(&folder, &name, &text)
}

/// What one run found.
#[derive(Debug)]
pub struct Report {
    pub follows: Follows,
    /// When the last run was, and what changed since. Nothing on the first run.
    pub since: Option<(String, Changes)>,
    /// When the names of the two lists were first seen, `Following` first.
    pub first_seen: [FirstSeen; 2],
    /// What may be missing.
    pub notes: Vec<String>,
    /// The user stopped it before both lists were read.
    pub stopped: bool,
}

impl Report {
    pub fn describe(&self) -> String {
        let (following, followers) = (self.follows.following.len(), self.follows.followers.len());
        let partial = if self.stopped {
            "Partial result, because you stopped. "
        } else {
            ""
        };
        let line = format!("{partial}Following {following}, followers {followers}");
        match &self.since {
            Some((_, changes)) => format!(
                "{line} - {} new, {} gone since last time",
                changes.followed.len() + changes.new_followers.len(),
                changes.unfollowed.len() + changes.lost_followers.len()
            ),
            None => format!("{line}. Run it again later to see what changed."),
        }
    }
}

/// Compares with the last run and saves the new lists.
fn finish(
    root: &Path,
    mut follows: Follows,
    following: Reading,
    followers: Reading,
) -> Result<Report, String> {
    let old = saved(root, &follows.platform, &follows.username);
    // Together with a whole list from last time, a short one lacks nobody known.
    follows.following_partial = !following.complete(follows.following.len())
        && old.as_ref().is_none_or(|old| old.following_partial);
    follows.followers_partial = !followers.complete(follows.followers.len())
        && old.as_ref().is_none_or(|old| old.followers_partial);
    let mut notes: Vec<String> = [
        fill_up(
            List::Following,
            &mut follows.following,
            old.as_ref().map(|old| old.following.as_slice()),
            following,
        ),
        fill_up(
            List::Followers,
            &mut follows.followers,
            old.as_ref().map(|old| old.followers.as_slice()),
            followers,
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    save(root, &follows)?;
    // The lists are saved by now, so a history that fails only gets a note.
    let history = follow_history::record(root, old.as_ref(), &follows).unwrap_or_else(|problem| {
        notes.push(format!("This run was not added to the history. {problem}."));
        Default::default()
    });
    let first_seen = [List::Following, List::Followers].map(|list| history.first_seen(list));
    let since = old.map(|old| {
        let changes = compare(&old, &follows);
        (old.fetched_at, changes)
    });
    Ok(Report {
        follows,
        since,
        first_seen,
        notes,
        stopped: following.stopped || followers.stopped,
    })
}

pub enum Step {
    NeedsPerson,
    /// The user has to sign in to the site.
    NeedsLogin,
    /// Names seen in this list so far.
    Found(List, usize),
    Done(Result<Box<Report>, String>),
}

/// Dropping it closes the window.
pub struct Run {
    pub steps: mpsc::Receiver<Step>,
    cancel: Arc<AtomicBool>,
}

impl Run {
    /// Ends the reading. The names found so far are still saved and come with `Step::Done`.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The log must not name anybody, so it only gets counts.
fn write_down(step: &Step) {
    match step {
        Step::NeedsPerson => app_log::note("Follows: the site asks whether a person is there"),
        Step::NeedsLogin => app_log::note("Follows: waiting for the login"),
        Step::Found(list, count) => {
            app_log::note(format!("Follows: {count} {} so far", list.name()));
        }
        Step::Done(Ok(report)) => {
            app_log::note(format!("Follows done: {}", report.describe()));
            for note in &report.notes {
                app_log::note(format!("Follows: {note}"));
            }
        }
        Step::Done(Err(problem)) => app_log::note(format!("Follows ended: {problem}")),
    }
}

/// Reads and saves both lists in the background.
pub fn start(
    site: Site,
    username: String,
    logins: PathBuf,
    root: PathBuf,
    repaint: impl Fn() + Send + 'static,
) -> Run {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    thread::spawn(move || {
        let tell = |step| {
            write_down(&step);
            let _ = sender.send(step);
            repaint();
        };
        let result = fetch(site, &username, &logins, &root, &stop, &tell);
        tell(Step::Done(result.map(Box::new)));
    });
    Run { steps, cancel }
}

fn list_page(site: Site, username: &str, list: List) -> String {
    match site {
        Site::Instagram => format!("https://www.instagram.com/{username}/{}/", list.name()),
        Site::TikTok => format!("https://www.tiktok.com/@{username}/{}", list.name()),
    }
}

/// The element of the profile page that shows how long the list is, and opens it.
fn opener(site: Site, username: &str, list: List) -> String {
    match site {
        Site::Instagram => format!(r#"a[href="/{username}/{}/" i]"#, list.name()),
        Site::TikTok => format!(r#"[data-e2e="{}-count"]"#, list.name()),
    }
}

/// Reads the links in the open list and scrolls it to its end. Only the panel with the
/// list counts, because the page around it links to other people too. Instagram puts
/// suggestions below a short list.
fn look(opener: &str) -> String {
    format!(
        r#"(() => {{
    const count = document.querySelector({});
    const total = count ? count.querySelector("[title]")?.title || count.title || count.innerText : "";
    const panel = [...document.querySelectorAll('[role="dialog"], [data-e2e="follow-info-popup"]')]
        .reverse().find(part => part.querySelector("a[href]"));
    if (!panel) return {{ total, open: false, links: [] }};
    const suggestions = [...panel.querySelectorAll("*")].find(part =>
        !part.childElementCount && /^suggested for you$/i.test(part.textContent.trim()));
    const links = [...panel.querySelectorAll("a[href]")]
        .filter(link => !suggestions || !(suggestions.compareDocumentPosition(link)
            & Node.DOCUMENT_POSITION_FOLLOWING))
        .map(link => link.href);
    for (const part of [panel, ...panel.querySelectorAll("*")])
        if (part.clientHeight > 100 && part.scrollHeight > part.clientHeight + 10
            && /auto|scroll/.test(getComputedStyle(part).overflowY))
            part.scrollTo(0, part.scrollHeight);
    return {{ total, open: true, links }};
}})()"#,
        json!(opener)
    )
}

fn click(opener: &str) -> String {
    format!(
        "(() => {{ const link = document.querySelector({}); link?.click(); return !!link; }})()",
        json!(opener)
    )
}

/// What reading a list needs all the time.
struct Reader<'a> {
    window: Window,
    site: Site,
    username: &'a str,
    /// The site says that the profile is private. The user may see it all the same.
    private: bool,
    flags: BTreeMap<String, Flags>,
    cancel: &'a AtomicBool,
    tell: &'a dyn Fn(Step),
}

impl Reader<'_> {
    /// Opens a page. Returns false when there is no such page.
    fn visit(&mut self, page: &str) -> Result<bool, String> {
        self.window.go(page)?;
        let tell = self.tell;
        let visit = self
            .window
            .settle(self.cancel, &|| tell(Step::NeedsPerson))?;
        match visit.code {
            404 => return Ok(false),
            429 => return Err("The site says you are too fast. Try again tomorrow".into()),
            code if code >= 400 => return Err(format!("The site answered with error {code}")),
            _ => {}
        }
        let place = self.window.eval("location.pathname")?;
        if place.as_str().is_some_and(|path| path.contains("/login")) {
            return Err(posts::LOGIN_AGAIN.into());
        }
        let built_in = self.window.eval(posts::BUILT_IN)?;
        for script in built_in.as_array().into_iter().flatten() {
            self.notice_private(script.as_str().unwrap_or_default());
        }
        Ok(true)
    }

    fn notice_private(&mut self, answer: &str) {
        self.private |= posts::is_private(self.site, self.username, answer);
    }

    /// Reads what the page has loaded. Returns true when the site refuses to go on.
    fn refused(&mut self) -> Result<bool, String> {
        let mut refused = false;
        for reply in self.window.heard()? {
            refused |= reply.code == 429;
            self.notice_private(&reply.text);
            flags(&reply.text, &mut self.flags);
        }
        Ok(refused)
    }

    fn wait(&self, time: Duration) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        thread::sleep(time);
        Ok(())
    }

    /// Whether the list shows up. An empty list never does.
    fn appears(&mut self, look: &str) -> Result<bool, String> {
        let end = Instant::now() + OPENING;
        while Instant::now() < end {
            let state = self.window.eval(look)?;
            if state["open"] == true {
                return Ok(true);
            }
            if state["total"].as_str().and_then(count) == Some(0) {
                return Ok(false);
            }
            self.wait(Duration::from_millis(500))?;
        }
        Ok(false)
    }

    /// Opens the list by its address. Where that doesn't work, it presses the number on
    /// the profile. Returns whether the list is there.
    fn open(&mut self, list: List, opener: &str, look: &str) -> Result<bool, String> {
        let there = self.visit(&list_page(self.site, self.username, list))?;
        if there {
            if self.appears(look)? {
                return Ok(true);
            }
            if self.window.eval(&click(opener))? == true {
                return self.appears(look);
            }
        }
        let listed = sites::find(self.site.name()).expect("both sites are in the site list");
        if !self.visit(&listed.profile(self.username))? {
            return Err("There is no such profile. Check the spelling".into());
        }
        self.window.eval(&click(opener))?;
        self.appears(look)
    }

    /// Reads one list. When the user stops it, the names until then stay in `collected`.
    fn read(&mut self, list: List, collected: &mut Vec<(List, String)>) -> Result<Reading, String> {
        let mut reading = Reading::default();
        let result = if self.cancel.load(Ordering::Relaxed) {
            Err(STOPPED.into())
        } else {
            self.scroll(list, collected, &mut reading)
        };
        // Whatever goes wrong after Stop comes from stopping.
        if result.is_err() && self.cancel.load(Ordering::Relaxed) {
            reading.stopped = true;
            return Ok(reading);
        }
        result.map(|()| reading)
    }

    fn scroll(
        &mut self,
        list: List,
        collected: &mut Vec<(List, String)>,
        reading: &mut Reading,
    ) -> Result<(), String> {
        (self.tell)(Step::Found(list, 0));
        let opener = opener(self.site, self.username, list);
        let look = look(&opener);
        let open = self.open(list, &opener, &look)?;
        let state = self.window.eval(&look)?;
        reading.total = state["total"].as_str().and_then(count);
        reading.blocked = self.refused()?;
        if !open {
            return Ok(());
        }
        let mut seen = HashSet::new();
        let mut last_new = Instant::now();
        while last_new.elapsed() < QUIET && seen.len() < MOST {
            let state = self.window.eval(&look)?;
            if let Some(total) = state["total"].as_str().and_then(count) {
                reading.total = Some(total);
            }
            let links = state["links"].as_array().into_iter().flatten();
            let before = seen.len();
            for name in usernames(self.site, links.filter_map(Value::as_str)) {
                let itself = name.eq_ignore_ascii_case(self.username);
                if !itself && seen.len() < MOST && seen.insert(name.clone()) {
                    collected.push((list, name));
                }
            }
            if seen.len() > before {
                last_new = Instant::now();
                (self.tell)(Step::Found(list, seen.len()));
            }
            reading.blocked = self.refused()?;
            if reading.blocked || reading.total == Some(0) {
                break;
            }
            self.wait(PAUSE)?;
        }
        Ok(())
    }
}

/// Why there is nothing to save, if there isn't.
fn nothing(following: Reading, followers: Reading, private: bool) -> Option<&'static str> {
    if following.stopped || followers.stopped {
        return Some(STOPPED);
    }
    if following.total == Some(0) && followers.total == Some(0) {
        return None;
    }
    Some(if private {
        posts::HIDDEN
    } else {
        "The site didn't show either list. Check the spelling. The lists can also be hidden, or the site wants a break"
    })
}

fn fetch(
    site: Site,
    username: &str,
    logins: &Path,
    root: &Path,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Report, String> {
    let page = list_page(site, username, List::Following);
    let mut window = Window::open_kept(logins, &page, cancel)?;
    posts::sign_in(&mut window, site, cancel, &|step| {
        if matches!(step, photos::Step::NeedsLogin) {
            tell(Step::NeedsLogin);
        }
    })?;
    window.listen(site.loads())?;
    let mut reader = Reader {
        window,
        site,
        username,
        private: false,
        flags: BTreeMap::new(),
        cancel,
        tell,
    };
    let mut collected = Vec::new();
    let following = reader.read(List::Following, &mut collected)?;
    let followers = reader.read(List::Followers, &mut collected)?;
    if collected.is_empty()
        && let Some(why) = nothing(following, followers, reader.private)
    {
        return Err(why.into());
    }
    let mut follows = load(site, username, &collected);
    follows.flags = reader.flags;
    finish(root, follows, following, followers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    fn many(count: usize) -> Vec<String> {
        (0..count).map(|number| format!("name{number}")).collect()
    }

    fn follows(following: &[&str], followers: &[&str]) -> Follows {
        Follows {
            platform: "instagram".into(),
            username: "fixture".into(),
            fetched_at: "2026-01-01T00:00:00Z".into(),
            following: names(following),
            followers: names(followers),
            ..Follows::default()
        }
    }

    #[test]
    fn flags_are_read_from_the_data_of_a_list() {
        let mut found = BTreeMap::new();
        flags(
            r#"{"users":[{"username":"Quiet","is_private":true,"is_verified":false},
                {"username":"untold"}]}"#,
            &mut found,
        );
        let quiet = Flags {
            private: true,
            verified: false,
        };
        assert_eq!(found, BTreeMap::from([("quiet".to_owned(), quiet)]));
    }

    fn of(total: usize) -> Reading {
        Reading {
            total: Some(total),
            ..Reading::default()
        }
    }

    fn stopped(total: Option<usize>) -> Reading {
        Reading {
            total,
            stopped: true,
            ..Reading::default()
        }
    }

    #[test]
    fn instagram_names_are_read_once_and_in_order() {
        let found = usernames(
            Site::Instagram,
            [
                "https://www.instagram.com/Second.One/",
                "https://www.instagram.com/first_1/?hl=en",
                "@second.one",
                " @third ",
                "https://www.instagram.com/p/",
                "https://www.instagram.com/p/DhTF1cXBg-z/",
                "https://www.instagram.com/reel/abc/",
                "https://www.instagram.com/explore/",
                "https://www.instagram.com/accounts/login/",
                "https://www.instagram.com/about/",
                "https://www.instagram.com/privacy/",
                "https://www.instagram.com/terms/",
                "https://www.instagram.com/first_1/following/",
                "https://www.instagram.com/",
                "https://www.tiktok.com/@elsewhere",
                "https://example.org/stranger/",
                "javascript:void(0)",
                "@two words",
                "plain",
                "@",
                "",
            ],
        );
        assert_eq!(found, ["second.one", "first_1", "third"]);
    }

    #[test]
    fn tiktok_names_are_read_once_and_in_order() {
        let found = usernames(
            Site::TikTok,
            [
                "https://www.tiktok.com/@Fixture",
                "https://www.tiktok.com/@other.one?lang=en",
                "@fixture",
                "https://www.tiktok.com/@fixture/video/1",
                "https://www.tiktok.com/explore",
                "https://www.tiktok.com/about",
                "https://www.instagram.com/elsewhere/",
                // A username like any other here.
                "@terms",
            ],
        );
        assert_eq!(found, ["fixture", "other.one", "terms"]);
    }

    #[test]
    fn collected_names_are_sorted_into_the_two_lists() {
        let one = |list, name: &str| (list, name.to_owned());
        let loaded = load(
            Site::TikTok,
            "Fixture",
            &[
                one(List::Following, "b"),
                one(List::Followers, "b"),
                one(List::Following, "a"),
            ],
        );
        assert_eq!(loaded.following, ["b", "a"]);
        assert_eq!(loaded.followers, ["b"]);
        assert_eq!(
            (loaded.platform.as_str(), loaded.username.as_str()),
            ("tiktok", "fixture")
        );
        assert!(loaded.fetched_at.ends_with('Z'));
    }

    #[test]
    fn new_and_gone_names_are_told_apart() {
        let old = follows(&["a", "b"], &["c", "d"]);
        let new = follows(&["b", "e"], &["f", "c"]);
        assert_eq!(
            compare(&old, &new),
            Changes {
                followed: names(&["e"]),
                unfollowed: names(&["a"]),
                new_followers: names(&["f"]),
                lost_followers: names(&["d"]),
            }
        );
        assert_eq!(compare(&old, &old), Changes::default());
    }

    #[test]
    fn friends_are_the_names_in_both_lists() {
        for one_list in [
            follows(&[], &[]),
            follows(&["a"], &[]),
            follows(&[], &["a"]),
        ] {
            assert!(mutual(&one_list).is_empty());
        }
        let mixed = follows(
            &["Zoe", "adam", "zoe", "Idol"],
            &["fan", "ZOE", "Adam", "adam"],
        );
        assert_eq!(mutual(&mixed), ["adam", "zoe"]);
        assert_eq!(one_way(&mixed), (names(&["idol"]), names(&["fan"])));
        assert_eq!(one_way(&follows(&["a"], &[])), (names(&["a"]), names(&[])));
    }

    #[test]
    fn incomplete_lists_still_show_friends() {
        let whole = follows(&["a"], &["a"]);
        assert!(!whole.incomplete());
        for (following_partial, followers_partial) in [(true, false), (false, true), (true, true)] {
            let partial = Follows {
                following_partial,
                followers_partial,
                ..whole.clone()
            };
            assert!(partial.incomplete());
            assert_eq!(mutual(&partial), ["a"]);
        }
        // Cut off at the limit.
        let cut = Follows {
            followers: many(MOST),
            ..whole
        };
        assert!(cut.incomplete());
    }

    #[test]
    fn saved_profiles_are_listed_newest_first() {
        let root = tempfile::tempdir().unwrap();
        assert!(list(&root.path().join("missing")).is_empty());
        for (platform, username, fetched_at) in [
            ("instagram", "older", "2026-01-01T00:00:00Z"),
            // Windows doesn't allow this name for a file.
            ("tiktok", "con", "2026-02-01T00:00:00Z"),
        ] {
            let follows = Follows {
                platform: platform.into(),
                username: username.into(),
                fetched_at: fetched_at.into(),
                ..follows(&["a"], &["a"])
            };
            save(root.path(), &follows).unwrap();
        }
        let folder = root.path().join("instagram");
        std::fs::write(folder.join("damaged.json"), "damaged").unwrap();
        std::fs::copy(folder.join("older.json"), folder.join("copy.json")).unwrap();
        std::fs::write(folder.join("notes.txt"), "{}").unwrap();
        let found = list(root.path());
        let usernames: Vec<_> = found.iter().map(|one| one.username.as_str()).collect();
        assert_eq!(usernames, ["con", "older"]);
        for one in found {
            assert!(saved(root.path(), &one.platform, &one.username).is_some());
        }
    }

    #[test]
    fn a_list_at_the_limit_does_not_tell_who_is_missing() {
        let cut = many(MOST);
        let whole = names(&["name0", "other"]);
        let (new, gone) = difference(&whole, &cut);
        assert_eq!((new.len(), gone.len()), (MOST - 1, 0));
        let (new, gone) = difference(&cut, &whole);
        assert_eq!((new.len(), gone.len()), (0, MOST - 1));
    }

    #[test]
    fn counts_are_read() {
        for (text, expected) in [
            ("0", Some(0)),
            ("1,234 followers", Some(1_234)),
            ("1.234 Follower", Some(1_234)),
            ("12.5K", Some(12_500)),
            ("1,2M", Some(1_200_000)),
            ("followers", None),
            ("12万", None),
            ("", None),
        ] {
            assert_eq!(count(text), expected, "{text}");
        }
    }

    #[test]
    fn short_lists_are_noticed() {
        let unknown = Reading::default();
        let blocked = Reading {
            blocked: true,
            ..unknown
        };
        assert!(of(100).complete(90) && !of(100).complete(89));
        assert!(of(0).complete(0) && !of(1).complete(0));
        assert!(of(1_000_000).complete(MOST) && !of(1_000_000).complete(50));
        assert!(unknown.complete(5) && !unknown.complete(0) && !blocked.complete(5));
        // Nobody knows who would have come after Stop.
        assert!(!stopped(Some(100)).complete(99) && !stopped(None).complete(5));
        assert!(stopped(None).complete(MOST));
    }

    #[test]
    fn stopping_keeps_the_names_so_far() {
        let root = tempfile::tempdir().unwrap();
        let run = |follows, following, followers| {
            finish(root.path(), follows, following, followers).unwrap()
        };
        let first = run(follows(&["a"], &[]), stopped(Some(3)), stopped(None));
        assert_eq!(
            first.describe(),
            "Partial result, because you stopped. Following 1, followers 0. Run it again later to see what changed."
        );
        assert_eq!(first.notes.len(), 2);
        assert!(first.notes[0].contains("stopped after 1 of about 3 names under following"));

        // Names that the stopped run didn't reach are not new.
        let whole = run(follows(&["a", "b", "c"], &["d"]), of(3), of(1));
        assert!(!whole.stopped && !whole.follows.following_partial);
        assert_eq!(whole.since.unwrap().1, Changes::default());

        // And after a whole run, nobody is gone because the next one was stopped.
        let third = run(follows(&["e"], &[]), stopped(Some(4)), stopped(None));
        assert_eq!(third.follows.following, ["e", "a", "b", "c"]);
        assert_eq!(third.follows.followers, ["d"]);
        assert!(!third.follows.following_partial && !third.follows.followers_partial);
        let changes = third.since.unwrap().1;
        assert_eq!(changes.followed, ["e"]);
        assert!(changes.unfollowed.is_empty() && changes.lost_followers.is_empty());
    }

    #[test]
    fn a_list_cut_off_by_the_earlier_limit_makes_nobody_new() {
        let root = tempfile::tempdir().unwrap();
        // As Vidocq 0.47 saved it.
        let (folder, name) = place(root.path(), "instagram", "fixture", "json");
        std::fs::create_dir_all(&folder).unwrap();
        let old = json!({"platform": "instagram", "username": "fixture", "fetched_at": "",
            "following": many(EARLIER_MOST), "followers": ["a"]});
        std::fs::write(folder.join(name), old.to_string()).unwrap();
        let new = Follows {
            following: many(EARLIER_MOST + 500),
            ..follows(&[], &["a", "b"])
        };
        let report = finish(root.path(), new, of(EARLIER_MOST + 500), of(2)).unwrap();
        let changes = report.since.unwrap().1;
        assert!(changes.followed.is_empty() && changes.unfollowed.is_empty());
        assert_eq!(changes.new_followers, ["b"]);
    }

    #[test]
    fn a_run_without_names_says_why() {
        let unknown = Reading::default();
        assert_eq!(nothing(of(0), of(0), true), None);
        assert_eq!(nothing(of(5), of(5), true), Some(posts::HIDDEN));
        assert_eq!(nothing(unknown, stopped(None), true), Some(STOPPED));
        assert!(
            nothing(unknown, unknown, false)
                .unwrap()
                .contains("either list")
        );
    }

    #[test]
    fn nobody_is_gone_because_the_site_stopped_early() {
        let root = tempfile::tempdir().unwrap();
        let run = |follows, following, followers| {
            finish(root.path(), follows, of(following), of(followers)).unwrap()
        };
        let first = run(follows(&["a", "b", "c"], &["d"]), 3, 1);
        assert!(first.since.is_none() && first.notes.is_empty());
        let started = first.follows.fetched_at;

        // One of three names, and one of the followers really left.
        let second = run(follows(&["e"], &[]), 3, 0);
        assert_eq!(second.follows.following, ["e", "a", "b", "c"]);
        assert_eq!(second.notes.len(), 1);
        let (_, changes) = second.since.as_ref().unwrap();
        assert_eq!(changes.followed, ["e"]);
        assert!(changes.unfollowed.is_empty());
        assert_eq!(changes.lost_followers, ["d"]);
        assert_eq!(
            second.describe(),
            "Following 4, followers 0 - 1 new, 1 gone since last time"
        );
        assert_eq!(
            saved(root.path(), "instagram", "fixture"),
            Some(second.follows)
        );
        // Both runs are in the history, also the name that is gone.
        let history = follow_history::load(root.path(), "instagram", "fixture").unwrap();
        assert_eq!(history.snapshots(List::Followers).len(), 2);
        assert_eq!(history.diff(List::Followers).unwrap().unfollowed, ["d"]);
        assert_eq!(second.first_seen[1]["d"], started);
        assert_eq!(list(root.path()).len(), 1);
    }

    #[test]
    fn files_stay_inside_their_folder() {
        let root = Path::new("follows");
        assert_eq!(
            place(root, "Instagram", "Fix.ture", "json"),
            (root.join("instagram"), "fix.ture.json".to_owned())
        );
        for name in ["../up", r"..\up", "con", "C:"] {
            let (folder, file) = place(root, "tiktok", name, "json");
            assert_eq!(folder, root.join("tiktok"));
            assert!(file.starts_with('_') && !file.contains(['/', '\\', ':']));
        }
    }

    #[test]
    fn a_damaged_file_counts_as_none() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), &follows(&["a"], &[])).unwrap();
        let (folder, name) = place(root.path(), "instagram", "fixture", "json");
        std::fs::write(folder.join(name), "damaged").unwrap();
        assert_eq!(saved(root.path(), "instagram", "fixture"), None);
    }
}
