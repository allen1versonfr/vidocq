//! Saves the posts of an Instagram or TikTok profile while the user is signed in.
//!
//! The user signs in to the site in a browser window. Vidocq never sees the password. It
//! scrolls through the profile like a visitor and reads what the page loads for itself.
//! Private accounts are left out, even when the user may see them.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    clock,
    photos::{self, File, Step, Summary},
    web::Window,
};

/// Enough for nearly every profile, and it keeps a mistake from filling the disk.
const MOST: usize = 5_000;
const LARGEST: usize = 300 * 1024 * 1024;
/// The profile counts as finished when nothing new shows up for this long.
const QUIET: Duration = Duration::from_secs(15);
/// Going slower than a person keeps the load on the site low.
const PAUSE: Duration = Duration::from_millis(2_000);
const LOGIN_TIME: Duration = Duration::from_secs(600);
const PRIVATE: &str = "This account is private, and Vidocq only saves posts of public ones";
/// For lists and highlights, which are tried anyway.
pub const HIDDEN: &str =
    "This account is private, and the site doesn't show this to the account you logged in with";
pub const LOGIN_AGAIN: &str = "The site wants you to log in again. Press \"Log out of both\" on the \"Instagram, TikTok\" page, then try again";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Instagram,
    TikTok,
}

impl Site {
    pub fn find(name: &str) -> Option<Self> {
        let both = [Self::Instagram, Self::TikTok];
        both.into_iter()
            .find(|site| site.name().eq_ignore_ascii_case(name))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Instagram => "Instagram",
            Self::TikTok => "TikTok",
        }
    }

    fn login(self) -> &'static str {
        match self {
            Self::Instagram => "https://www.instagram.com/accounts/login/",
            Self::TikTok => "https://www.tiktok.com/login",
        }
    }

    /// Both sites set a cookie with this name once somebody is signed in.
    const SESSION: &str = "sessionid";

    /// Parts of the addresses from which the page loads its data.
    pub fn loads(self) -> &'static [&'static str] {
        match self {
            Self::Instagram => &["/graphql", "/api/v1/"],
            Self::TikTok => &["/api/post/item_list"],
        }
    }
}

#[derive(Debug, PartialEq)]
struct Post {
    id: String,
    /// Seconds since 1970.
    time: i64,
    /// For every picture or video its addresses, the best one first.
    files: Vec<Vec<String>>,
}

#[derive(Default)]
struct Feed {
    posts: Vec<Post>,
    seen: HashSet<String>,
    private: bool,
    /// What the site said last about whether there are more posts.
    more: bool,
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn number(value: &Value) -> i64 {
    let written = || value.as_str()?.parse().ok();
    value.as_i64().or_else(written).unwrap_or(0)
}

fn links(value: &Value) -> impl Iterator<Item = String> {
    let list = value.as_array().into_iter().flatten();
    list.filter_map(Value::as_str)
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

/// The widest version of a picture or video.
fn widest(versions: &Value) -> Option<String> {
    let best = versions
        .as_array()?
        .iter()
        // The first of equally wide ones is the best.
        .rev()
        .max_by_key(|version| number(&version["width"]))?;
    Some(text(best, "url").to_owned())
}

/// The addresses of one Instagram picture or video, in the newer or the older format.
pub fn instagram_file(media: &Value) -> Vec<String> {
    let video = widest(&media["video_versions"]).unwrap_or_else(|| text(media, "video_url").into());
    if !video.is_empty() {
        return vec![video];
    }
    let picture = widest(&media["image_versions2"]["candidates"])
        .unwrap_or_else(|| text(media, "display_url").into());
    Some(picture)
        .filter(|url| !url.is_empty())
        .into_iter()
        .collect()
}

/// The JSON texts in one answer of the site. It may hold several, one after another.
pub fn values(answer: &str) -> impl Iterator<Item = Value> {
    let answer = answer.trim_start();
    let answer = answer.strip_prefix("for (;;);").unwrap_or(answer);
    serde_json::Deserializer::from_str(answer)
        .into_iter()
        .map_while(Result::ok)
}

impl Feed {
    fn add(&mut self, id: &str, time: i64, files: Vec<Vec<String>>) {
        let files: Vec<_> = files.into_iter().filter(|urls| !urls.is_empty()).collect();
        if !id.is_empty() && !files.is_empty() && self.seen.insert(id.to_owned()) {
            self.posts.push(Post {
                id: id.to_owned(),
                time,
                files,
            });
        }
    }

    /// Reads one answer of the site.
    fn read(&mut self, site: Site, profile: &str, answer: &str) {
        for value in values(answer) {
            match site {
                Site::Instagram => self.instagram(profile, &value, false),
                Site::TikTok => self.tiktok(profile, &value),
            }
        }
    }

    /// `ours` is set inside the list of the profile's own posts. Pages also hold
    /// suggestions from other people.
    fn instagram(&mut self, profile: &str, value: &Value, ours: bool) {
        let fields = match value {
            Value::Array(items) => {
                for item in items {
                    self.instagram(profile, item, ours);
                }
                return;
            }
            Value::Object(fields) => fields,
            _ => return,
        };
        let is_profile = |user: &Value| text(user, "username").eq_ignore_ascii_case(profile);
        if is_profile(value) && value["is_private"] == true {
            self.private = true;
        }
        let id = match text(value, "code") {
            "" => text(value, "shortcode"),
            code => code,
        };
        let shows_something = ["image_versions2", "carousel_media", "display_url"]
            .iter()
            .any(|key| !value[*key].is_null());
        if !id.is_empty() && shows_something {
            let owners = [&value["user"], &value["owner"]];
            if owners.iter().any(|owner| owner["is_private"] == true) {
                self.private |= owners.into_iter().any(is_profile);
                return;
            }
            if !ours && !owners.into_iter().any(is_profile) {
                return;
            }
            let older = value["edge_sidecar_to_children"]["edges"]
                .as_array()
                .map(|edges| edges.iter().map(|edge| &edge["node"]).collect::<Vec<_>>());
            let parts = value["carousel_media"]
                .as_array()
                .map(|parts| parts.iter().collect())
                .or(older)
                .filter(|parts| !parts.is_empty())
                .unwrap_or_else(|| vec![value]);
            let time = [&value["taken_at"], &value["taken_at_timestamp"]]
                .into_iter()
                .map(number)
                .find(|time| *time > 0);
            self.add(
                id,
                time.unwrap_or(0),
                parts.into_iter().map(instagram_file).collect(),
            );
            return;
        }
        if ours && let Some(more) = value["page_info"]["has_next_page"].as_bool() {
            self.more = more;
        }
        for (key, inner) in fields {
            let ours =
                ours || key.contains("user_timeline") || key.contains("owner_to_timeline_media");
            self.instagram(profile, inner, ours);
        }
    }

    fn tiktok(&mut self, profile: &str, value: &Value) {
        let fields = match value {
            Value::Array(items) => {
                for item in items {
                    self.tiktok(profile, item);
                }
                return;
            }
            Value::Object(fields) => fields,
            _ => return,
        };
        let is_profile = |user: &Value| text(user, "uniqueId").eq_ignore_ascii_case(profile);
        if is_profile(value) && value["privateAccount"] == true {
            self.private = true;
        }
        let (video, pictures) = (&value["video"], &value["imagePost"]["images"]);
        if value["createTime"].is_null() || (video.is_null() && pictures.is_null()) {
            if value["itemList"].is_array()
                && let Some(more) = value["hasMore"].as_bool()
            {
                self.more = more;
            }
            for inner in fields.values() {
                self.tiktok(profile, inner);
            }
            return;
        }
        let author = &value["author"];
        if !is_profile(author) {
            return;
        }
        if author["privateAccount"] == true {
            self.private = true;
            return;
        }
        // Videos only for friends or for the user alone.
        if [&value["privateItem"], &value["forFriend"], &value["secret"]]
            .into_iter()
            .any(|limited| *limited == true)
        {
            return;
        }
        let files = match pictures.as_array() {
            Some(pictures) if !pictures.is_empty() => pictures
                .iter()
                .map(|picture| links(&picture["imageURL"]["urlList"]).collect())
                .collect(),
            // The plain address plays everywhere. Others can need an extra program.
            _ => {
                let plain = text(video, "playAddr").to_owned();
                let others = links(&video["PlayAddrStruct"]["UrlList"]);
                let all = std::iter::once(plain).chain(others);
                vec![all.filter(|url| !url.is_empty()).collect()]
            }
        };
        self.add(text(value, "id"), number(&value["createTime"]), files);
    }

    /// Every file with its name, the newest first.
    fn files(mut self) -> Vec<File> {
        self.posts.sort_by_key(|post| std::cmp::Reverse(post.time));
        // Windows takes "aB" and "Ab" for the same name.
        let mut taken: HashMap<String, usize> = HashMap::new();
        for post in &self.posts {
            *taken.entry(post.id.to_lowercase()).or_default() += 1;
        }
        let mut files = Vec::new();
        for post in self.posts {
            let date = clock::date(post.time);
            let twin = if taken[&post.id.to_lowercase()] > 1 {
                format!(" {}", post.time)
            } else {
                String::new()
            };
            let several = post.files.len() > 1;
            for (index, urls) in post.files.into_iter().enumerate() {
                let part = if several {
                    format!(" {}", index + 1)
                } else {
                    String::new()
                };
                files.push(File {
                    stem: format!("{date} {}{twin}{part}", post.id),
                    urls,
                    date: Some(date.clone()),
                    link: None,
                });
            }
        }
        files
    }
}

/// Whether an answer of the site says that this profile is private.
pub fn is_private(site: Site, profile: &str, answer: &str) -> bool {
    let mut feed = Feed::default();
    feed.read(site, profile, answer);
    feed.private
}

/// Scrolls the page and whatever part of it scrolls by itself.
const SCROLL: &str = r#"(() => {
    window.scrollTo(0, document.documentElement.scrollHeight);
    for (const part of document.querySelectorAll("main, main *, #main-content-others_homepage"))
        if (part.scrollHeight > part.clientHeight + 300 && part.clientHeight > 300
            && /auto|scroll/.test(getComputedStyle(part).overflowY))
            part.scrollTo(0, part.scrollHeight);
})()"#;

/// The data that came with the page.
pub const BUILT_IN: &str = r#"[...document.querySelectorAll('script[type="application/json"]')]
    .map(script => script.textContent)"#;

/// Waits until the user is signed in to the site.
pub fn sign_in(
    window: &mut Window,
    site: Site,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<(), String> {
    if window.has_cookie(site.login(), Site::SESSION)? {
        return Ok(());
    }
    tell(Step::NeedsLogin);
    window.go(site.login())?;
    let end = Instant::now() + LOGIN_TIME;
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return Err("You stopped it".into());
        }
        if window.has_cookie(site.login(), Site::SESSION)? {
            // The site still finishes the sign-in, and may offer to remember it.
            thread::sleep(Duration::from_secs(4));
            return Ok(());
        }
        thread::sleep(Duration::from_secs(1));
    }
    Err("Nobody logged in within 10 minutes".into())
}

#[allow(clippy::too_many_arguments)]
pub fn save(
    site: Site,
    profile: &str,
    page: &str,
    folder: &Path,
    logins: &Path,
    cancel: &AtomicBool,
    enough: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    let mut window = Window::open_kept(logins, page, cancel)?;
    sign_in(&mut window, site, cancel, tell)?;
    collect(
        &mut window,
        site,
        profile,
        page,
        folder,
        cancel,
        enough,
        tell,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect(
    window: &mut Window,
    site: Site,
    profile: &str,
    page: &str,
    folder: &Path,
    cancel: &AtomicBool,
    enough: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    tell(Step::Found(0));
    window.listen(site.loads())?;
    window.go(page)?;
    let visit = window.settle(cancel, &|| tell(Step::NeedsPerson))?;
    match visit.code {
        404 => return Err("There is no such profile. Check the spelling".into()),
        429 => return Err("The site says you are too fast. Try again tomorrow".into()),
        code if code >= 400 => return Err(format!("The site answered with error {code}")),
        _ => {}
    }
    let mut feed = Feed::default();
    let built_in = window.eval(BUILT_IN)?;
    for script in built_in.as_array().into_iter().flatten() {
        feed.read(site, profile, script.as_str().unwrap_or_default());
    }
    let mut last_new = Instant::now();
    let mut before = 0;
    while last_new.elapsed() < QUIET
        && feed.posts.len() < MOST
        && !feed.private
        && !enough.load(Ordering::Relaxed)
    {
        if cancel.load(Ordering::Relaxed) {
            return Err("You stopped it".into());
        }
        window.eval(SCROLL)?;
        thread::sleep(PAUSE);
        for reply in window.heard()? {
            feed.read(site, profile, &reply.text);
        }
        if feed.posts.len() > before {
            before = feed.posts.len();
            last_new = Instant::now();
            tell(Step::Found(before));
        }
    }
    if feed.private {
        return Err(PRIVATE.into());
    }
    let stopped = enough.load(Ordering::Relaxed) || feed.posts.len() >= MOST;
    let mut summary = Summary {
        folder: folder.to_owned(),
        stopped,
        held_back: !stopped && feed.more,
        ..Summary::default()
    };
    let files = feed.files();
    if files.is_empty() {
        return Ok(summary);
    }
    photos::store(
        window,
        &files,
        folder,
        LARGEST,
        Duration::from_millis(400),
        cancel,
        tell,
        &mut summary,
    )?;
    photos::write_index(
        &format!("{} - {profile}", site.name()),
        page,
        "The date in a name is the day of the post.",
        folder,
        &summary,
    )?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn feed(site: Site, answer: &Value) -> Feed {
        let mut feed = Feed::default();
        feed.read(site, "Fixture", &answer.to_string());
        feed
    }

    #[test]
    fn instagram_posts_are_read_in_the_best_size() {
        let node = |code: &str, user: &str, media: Value| {
            let mut node = json!({"code": code, "taken_at": 1_700_000_000,
                "user": {"username": user}});
            let fields = node.as_object_mut().unwrap();
            fields.extend(media.as_object().unwrap().clone());
            json!({"node": node})
        };
        let picture = |name: &str| {
            json!({"candidates": [
                {"width": 640, "url": format!("https://x/{name}-small")},
                {"width": 1080, "url": format!("https://x/{name}")}]})
        };
        let answer = json!({"data": {
            "xdt_api__v1__feed__user_timeline_graphql_connection": {
                "edges": [
                    node("one", "fixture", json!({"image_versions2": picture("a")})),
                    node("two", "friend", json!({"image_versions2": picture("cover"),
                        "carousel_media": [
                            {"image_versions2": picture("b")},
                            {"image_versions2": picture("cover"),
                             "video_versions": [{"width": 720, "url": "https://x/c.mp4"}]}]})),
                    node("one", "fixture", json!({"image_versions2": picture("a")}))],
                "page_info": {"has_next_page": true}},
            "suggested": [node("ad", "stranger", json!({"image_versions2": picture("d")}))]}});
        let feed = feed(Site::Instagram, &answer);
        assert!(feed.more && !feed.private);
        let files: Vec<_> = feed
            .files()
            .into_iter()
            .map(|file| (file.stem, file.urls))
            .collect();
        let file = |stem: &str, url: &str| (stem.to_owned(), vec![url.to_owned()]);
        assert_eq!(
            files,
            [
                file("2023-11-14 one", "https://x/a"),
                file("2023-11-14 two 1", "https://x/b"),
                file("2023-11-14 two 2", "https://x/c.mp4"),
            ]
        );
    }

    #[test]
    fn older_instagram_posts_are_read_too() {
        let answer = json!({"media": {"shortcode": "old", "taken_at_timestamp": 1_700_000_000,
            "owner": {"username": "fixture"}, "display_url": "https://x/cover",
            "edge_sidecar_to_children": {"edges": [
                {"node": {"display_url": "https://x/1"}},
                {"node": {"display_url": "https://x/2", "video_url": "https://x/2.mp4"}}]}}});
        let posts = feed(Site::Instagram, &answer).posts;
        assert_eq!(posts[0].files, [["https://x/1"], ["https://x/2.mp4"]]);
    }

    #[test]
    fn tiktok_videos_and_pictures_are_read() {
        let item = |id: &str, author: &str, rest: Value| {
            let mut item = json!({"id": id, "createTime": "1700000000",
                "author": {"uniqueId": author, "privateAccount": false}});
            let fields = item.as_object_mut().unwrap();
            fields.extend(rest.as_object().unwrap().clone());
            item
        };
        let video = json!({"video": {"playAddr": "https://x/v",
            "PlayAddrStruct": {"UrlList": ["https://x/w", "javascript:1"]}}});
        let mut friends = video.clone();
        friends["privateItem"] = json!(true);
        let answer = json!({"hasMore": false, "itemList": [
            item("1", "fixture", video.clone()),
            item("2", "stranger", video),
            item("3", "fixture", friends),
            item("4", "fixture", json!({"video": {"playAddr": ""}, "imagePost": {"images": [
                {"imageURL": {"urlList": ["https://x/p1"]}},
                {"imageURL": {"urlList": ["https://x/p2"]}}]}}))]});
        let feed = feed(Site::TikTok, &answer);
        assert!(!feed.more);
        let ids: Vec<_> = feed.posts.iter().map(|post| post.id.as_str()).collect();
        assert_eq!(ids, ["1", "4"]);
        assert_eq!(feed.posts[0].files, [["https://x/v", "https://x/w"]]);
        assert_eq!(feed.posts[1].files.len(), 2);
    }

    #[test]
    fn private_accounts_are_left_out() {
        let instagram = json!({"user": {"username": "fixture", "is_private": true}});
        assert!(feed(Site::Instagram, &instagram).private);
        let tiktok = json!({"user": {"uniqueId": "fixture", "privateAccount": true}});
        assert!(feed(Site::TikTok, &tiktok).private);
        let other = json!({"user": {"username": "friend", "is_private": true}});
        assert!(!feed(Site::Instagram, &other).private);
    }

    #[test]
    fn several_texts_in_one_answer_are_read() {
        let mut feed = Feed::default();
        let post = |code: &str| json!({"code": code, "display_url": "https://x/a", "user": {"username": "fixture"}});
        let answer = format!("for (;;);{}\n{}\nbroken", post("a"), post("b"));
        feed.read(Site::Instagram, "fixture", &answer);
        assert_eq!(feed.posts.len(), 2);
    }

    #[test]
    #[ignore = "opens a browser and saves one public video of TikTok itself"]
    fn live_tiktok_video_is_saved() {
        let (logins, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (cancel, enough) = (AtomicBool::new(false), AtomicBool::new(false));
        let page = "https://www.tiktok.com/@tiktok/video/7722257662485875999";
        let mut window = Window::open_kept(logins.path(), page, &cancel).unwrap();
        let summary = collect(
            &mut window,
            Site::TikTok,
            "tiktok",
            page,
            folder.path(),
            &cancel,
            &enough,
            &|_| {},
        )
        .unwrap();
        for entry in std::fs::read_dir(folder.path()).unwrap() {
            let entry = entry.unwrap();
            println!(
                "{:?} {}",
                entry.file_name(),
                entry.metadata().unwrap().len()
            );
        }
        assert_eq!((summary.new, summary.missed.len()), (1, 0));
    }
}
