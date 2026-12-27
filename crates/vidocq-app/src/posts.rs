//! Saves the posts of an Instagram or TikTok profile while the user is signed in.
//!
//! The user signs in to the site in a browser window. Vidocq never sees the password. It
//! scrolls through the profile like a visitor and reads what the page loads for itself.
//! Private accounts are left out, even when the user may see them. Posts of other people that
//! tag an Instagram profile can be saved the same way.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    clock, leads,
    location_trail::Place,
    media,
    photos::{self, File, Step, Summary},
    sites,
    web::Window,
};

/// Enough for nearly every profile, and it keeps a mistake from filling the disk.
const MOST: usize = 5_000;
pub const LARGEST: usize = 300 * 1024 * 1024;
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

/// The usernames that each post tags or mentions, by the post's ID.
type Mentions = BTreeMap<String, BTreeSet<String>>;
type Posters = BTreeMap<String, String>;
/// The comments on each post of the profile, by the post's ID.
type Comments = BTreeMap<String, Commented>;

/// The geotags of the profile's posts and of the ones that tag it, by the post's ID.
type Places = BTreeMap<String, Place>;

/// What the site showed about the comments on one post. Their text is not kept.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Commented {
    /// As the site counts them. Zero when it didn't say.
    pub count: i64,
    /// The few commenters that came with the post, not all of them.
    pub names: BTreeSet<String>,
}

/// How often one account shows up in the saved posts. Each number counts posts.
#[derive(Debug, Default, PartialEq)]
pub struct Engaged {
    pub name: String,
    pub posts: usize,
    /// Posts of the profile that tag or mention the account.
    pub named: usize,
    /// Posts of the profile that the account commented on.
    pub commented: usize,
    /// Posts of the account that tag the profile.
    pub tagged: usize,
    /// The day of the newest of these posts, where a saved file tells it.
    pub newest: Option<String>,
}

/// The name of the folder and of the list in it. Usernames have no spaces, so the folder for
/// tagged posts is never the one of another profile.
pub fn title(site: Site, profile: &str, tagged: bool) -> String {
    let end = if tagged { " tagged" } else { "" };
    format!("{} - {profile}{end}", site.name())
}

/// Whose posts are in a folder, and whom they name. It lies next to them.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Manifest {
    pub platform: String,
    pub username: String,
    /// Posts that name nobody are left out.
    #[serde(default)]
    mentions: Mentions,
    /// Who made each post, by the post's ID. Only for posts of others that tag the profile.
    #[serde(default)]
    posters: Posters,
    /// Whom Instagram shows under "Suggested for you" on the profile.
    #[serde(default)]
    pub suggested: BTreeSet<String>,
    #[serde(default)]
    comments: Comments,
    #[serde(default)]
    pub places: Places,
}

impl Manifest {
    /// Folders from before Vidocq saved mentions have no manifest, only their name.
    pub fn load(folder: &Path) -> Result<Self, String> {
        match std::fs::read(folder.join(media::MANIFEST)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| {
                "The list of mentions in this folder is damaged. Save the posts again to make a new one.".into()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = folder.file_name().unwrap_or_default().to_string_lossy();
                let (site, username) = name
                    .split_once(" - ")
                    .and_then(|(site, username)| Some((Site::find(site)?, username)))
                    .ok_or("There are no saved posts of a profile here. Choose the folder with a name like \"Instagram - username\".")?;
                Ok(Self {
                    platform: site.name().to_lowercase(),
                    username: username.to_owned(),
                    ..Self::default()
                })
            }
            Err(error) => Err(format!("The list of mentions could not be read ({error})")),
        }
    }

    /// Adds to what earlier runs found, because a run can end before the older posts.
    #[allow(clippy::too_many_arguments)]
    fn save(
        site: Site,
        profile: &str,
        mentions: Mentions,
        posters: Posters,
        suggested: BTreeSet<String>,
        comments: Comments,
        places: Places,
        folder: &Path,
    ) -> Result<(), String> {
        let mut manifest = Self::load(folder).unwrap_or_default();
        manifest.platform = site.name().to_lowercase();
        manifest.username = profile.to_lowercase();
        for (post, names) in mentions {
            manifest.mentions.entry(post).or_default().extend(names);
        }
        manifest.posters.extend(posters);
        manifest.places.extend(places);
        manifest.suggested.extend(suggested);
        for (post, new) in comments {
            let kept = manifest.comments.entry(post).or_default();
            if new.count > 0 {
                kept.count = new.count;
            }
            kept.names.extend(new.names);
        }
        let text = serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
        media::write(folder, media::MANIFEST, &text).map_err(|error| {
            format!("The posts are saved, but not whom they mention or who posted them. {error}")
        })
    }

    /// Who made a post that tags the profile. None for the profile's own.
    pub fn poster(&self, post: &str) -> Option<&str> {
        self.posters.get(post).map(String::as_str)
    }

    /// Who named whom, once for each post.
    pub fn named(&self) -> Vec<(&str, &str)> {
        let owner = self.username.as_str();
        let written = self.mentions.iter().flat_map(|(post, names)| {
            let author = self.posters.get(post).map_or(owner, String::as_str);
            names.iter().map(move |name| (author, name.as_str()))
        });
        let tagged = self.posters.values().map(|poster| (poster.as_str(), owner));
        written.chain(tagged).collect()
    }

    /// The comments the site counted on the saved posts, and on how many posts.
    pub fn comment_total(&self) -> (i64, usize) {
        let counted = self.comments.values().filter(|post| post.count > 0);
        (
            counted.clone().map(|post| post.count).sum(),
            counted.count(),
        )
    }

    /// Ranks the accounts in the profile's own posts (`self`) and in the posts of others that
    /// tag it, by the number of different posts they show up in, then by the newest one.
    /// `days` has the day of each post by its ID.
    pub fn engagement(&self, tagged: &Self, days: &HashMap<String, String>) -> Vec<Engaged> {
        // For every account the posts it is named in, commented on and made.
        let mut found: BTreeMap<&str, [BTreeSet<&str>; 3]> = BTreeMap::new();
        let mut note = |name, kind: usize, post| found.entry(name).or_default()[kind].insert(post);
        for (post, names) in &self.mentions {
            for name in names {
                note(name.as_str(), 0, post.as_str());
            }
        }
        for (post, comments) in &self.comments {
            for name in &comments.names {
                note(name.as_str(), 1, post.as_str());
            }
        }
        for (post, poster) in &tagged.posters {
            note(poster.as_str(), 2, post.as_str());
        }
        let mut ranked: Vec<_> = found
            .into_iter()
            .map(|(name, kinds)| {
                let all: BTreeSet<_> = kinds.iter().flatten().copied().collect();
                Engaged {
                    name: name.to_owned(),
                    posts: all.len(),
                    named: kinds[0].len(),
                    commented: kinds[1].len(),
                    tagged: kinds[2].len(),
                    newest: all.iter().filter_map(|post| days.get(*post)).max().cloned(),
                }
            })
            .collect();
        ranked.sort_by(|a, b| (b.posts, &b.newest).cmp(&(a.posts, &a.newest)));
        ranked
    }

    /// Every account with the number of posts that name it, the most named first.
    pub fn accounts(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<&String, usize> = BTreeMap::new();
        for name in self.mentions.values().flatten() {
            *counts.entry(name).or_default() += 1;
        }
        let mut accounts: Vec<_> = counts
            .into_iter()
            .map(|(name, count)| (name.clone(), count))
            .collect();
        accounts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        accounts
    }
}

#[derive(Default)]
struct Feed {
    posts: Vec<Post>,
    seen: HashSet<String>,
    mentions: Mentions,
    /// Set to read posts of others that tag the profile, instead of its own.
    tagged: bool,
    posters: Posters,
    suggested: BTreeSet<String>,
    comments: Comments,
    places: Places,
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

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Whom an Instagram post tags, in the newer or the older format, and who made it together
/// with the profile. Posts of others in the profile's own list are such shared ones.
fn instagram_names<'a>(post: &'a Value, parts: &[&'a Value]) -> Vec<&'a str> {
    let mut users = vec![&post["user"], &post["owner"]];
    users.extend(items(&post["coauthor_producers"]));
    for part in std::iter::once(&post).chain(parts) {
        users.extend(items(&part["usertags"]["in"]).map(|tag| &tag["user"]));
        let older = items(&part["edge_media_to_tagged_user"]["edges"]);
        users.extend(older.map(|edge| &edge["node"]["user"]));
    }
    users
        .into_iter()
        .map(|user| text(user, "username"))
        .collect()
}

/// The comment count of an Instagram post and whoever commented in the data that came with
/// it, in the newer or the older format.
fn instagram_comments(post: &Value) -> (i64, Vec<&str>) {
    let older = [
        "edge_media_to_comment",
        "edge_media_preview_comment",
        "edge_media_to_parent_comment",
    ]
    .map(|key| &post[key]);
    let count = older
        .iter()
        .map(|list| number(&list["count"]))
        .fold(number(&post["comment_count"]), i64::max);
    let newer = ["preview_comments", "comments"]
        .into_iter()
        .flat_map(|key| items(&post[key]))
        .map(|comment| &comment["user"]);
    let edges = older
        .into_iter()
        .flat_map(|list| items(&list["edges"]))
        .map(|edge| &edge["node"]["owner"]);
    let names = newer.chain(edges).map(|user| text(user, "username"));
    (count, names.collect())
}

/// Whom the caption of a TikTok post mentions, from its text and from the site's own list.
fn tiktok_names(post: &Value) -> Vec<&str> {
    let written = leads::MENTION
        .captures_iter(text(post, "desc"))
        .filter_map(|found| Some(found.get(1)?.as_str().trim_end_matches('.')));
    let listed = items(&post["textExtra"]).map(|part| text(part, "userUniqueId"));
    written.chain(listed).collect()
}

/// The valid usernames in small letters, without the profile itself.
fn others<'a>(
    site: Site,
    profile: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<String> {
    let listed = sites::find(site.name()).expect("both sites are in the site list");
    names
        .into_iter()
        .filter(|name| listed.valid(name) && !name.eq_ignore_ascii_case(profile))
        .map(str::to_lowercase)
        .collect()
}

/// The usernames in a "Suggested for you" list, in the newer or the older format.
fn suggested_names(list: &Value) -> impl Iterator<Item = &str> {
    let inside = |entry: &'_ Value, key: &str| entry[key].is_object();
    items(list)
        .chain(items(&list["users"]))
        .chain(items(&list["edges"]))
        .map(move |entry| {
            if inside(entry, "node") {
                &entry["node"]
            } else {
                entry
            }
        })
        // Suggested posts come in lists of the same name, but they are not accounts.
        .filter(|entry| entry["code"].is_null() && entry["shortcode"].is_null())
        .map(move |entry| {
            if inside(entry, "user") {
                &entry["user"]
            } else {
                entry
            }
        })
        .map(|user| text(user, "username"))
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

    /// Notes whom a post names, except the profile itself. Only for posts that were added.
    fn credit(&mut self, site: Site, profile: &str, id: &str, names: Vec<&str>) {
        let names = others(site, profile, names);
        if !names.is_empty() && self.seen.contains(id) {
            self.mentions
                .entry(id.to_owned())
                .or_default()
                .extend(names);
        }
    }

    /// Notes the comments on a post. Only for posts that were added.
    fn comment(&mut self, profile: &str, id: &str, (count, names): (i64, Vec<&str>)) {
        let names = others(Site::Instagram, profile, names);
        if (count > 0 || !names.is_empty()) && self.seen.contains(id) {
            let kept = self.comments.entry(id.to_owned()).or_default();
            kept.count = kept.count.max(count);
            kept.names.extend(names);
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

    /// `ours` is set inside the wanted list: the profile's own posts, or the ones that tag
    /// it. Pages also hold suggestions from other people.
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
            let own = owners.into_iter().any(is_profile);
            let mut posters = owners.into_iter().map(|owner| text(owner, "username"));
            let poster = posters.find(|name| !name.is_empty()).unwrap_or_default();
            if self.tagged && (own || poster.is_empty()) || !self.tagged && !own && !ours {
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
            let names = instagram_names(value, &parts);
            // The page also loads posts that have nothing to do with the profile, and only the
            // tags tell them apart. So a post whose data leaves them out can't be recognized.
            if self.tagged && !names.iter().any(|name| name.eq_ignore_ascii_case(profile)) {
                return;
            }
            let time = [&value["taken_at"], &value["taken_at_timestamp"]]
                .into_iter()
                .map(number)
                .find(|time| *time > 0);
            self.add(
                id,
                time.unwrap_or(0),
                parts.into_iter().map(instagram_file).collect(),
            );
            if self.seen.contains(id)
                && let Some(place) = Place::read(value)
            {
                self.places.insert(id.to_owned(), place);
            }
            if !self.tagged {
                self.credit(Site::Instagram, profile, id, names);
                self.comment(profile, id, instagram_comments(value));
            } else if self.seen.contains(id) {
                self.posters.insert(id.to_owned(), poster.to_lowercase());
            }
            return;
        }
        if ours && let Some(more) = value["page_info"]["has_next_page"].as_bool() {
            self.more = more;
        }
        // Data about another account can come with that account's own suggestions.
        let of_other = !text(value, "username").is_empty() && !is_profile(value);
        for (key, inner) in fields {
            let suggests = key == "suggested"
                || key == "edge_related_profiles"
                || key.contains("discover__chaining");
            if suggests && !of_other {
                let names = others(Site::Instagram, profile, suggested_names(inner));
                self.suggested.extend(names);
            }
            let lists = if self.tagged {
                ["usertags__", "user_to_photos_of_you"]
            } else {
                ["user_timeline", "owner_to_timeline_media"]
            };
            let ours = ours || lists.iter().any(|list| key.contains(list));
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
        let id = text(value, "id");
        self.add(id, number(&value["createTime"]), files);
        self.credit(Site::TikTok, profile, id, tiktok_names(value));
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
pub fn signed_in(window: &mut Window, site: Site) -> Result<bool, String> {
    window.has_cookie(site.login(), Site::SESSION)
}

pub fn sign_in(
    window: &mut Window,
    site: Site,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<(), String> {
    if signed_in(window, site)? {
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

/// `page` is the profile, or with `tagged` its list of posts from others.
/// `tagged` is only for Instagram, because TikTok shows no such list.
#[allow(clippy::too_many_arguments)]
pub fn save(
    site: Site,
    profile: &str,
    page: &str,
    tagged: bool,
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
        tagged,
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
    tagged: bool,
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
    let mut feed = Feed {
        tagged,
        ..Feed::default()
    };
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
    let mentions = std::mem::take(&mut feed.mentions);
    let posters = std::mem::take(&mut feed.posters);
    let suggested = std::mem::take(&mut feed.suggested);
    let comments = std::mem::take(&mut feed.comments);
    let places = std::mem::take(&mut feed.places);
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
        &title(site, profile, tagged),
        page,
        if tagged {
            "The date in a name is the day of the post. Other people made these posts: manifest.json says who, by the code after the date."
        } else {
            "The date in a name is the day of the post."
        },
        folder,
        &summary,
    )?;
    if summary.new + summary.already > 0 {
        Manifest::save(
            site, profile, mentions, posters, suggested, comments, places, folder,
        )?;
    }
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

    fn mentions(site: Site, answer: &Value) -> Vec<(String, Vec<String>)> {
        let found = feed(site, answer).mentions.into_iter();
        found
            .map(|(id, names)| (id, names.into_iter().collect()))
            .collect()
    }

    #[test]
    fn instagram_tags_and_shared_posts_are_read() {
        let user = |name: &str| json!({"user": {"username": name}});
        let post = |code: &str, owner: &str, mut rest: Value| {
            rest["code"] = json!(code);
            rest["display_url"] = json!("https://x/a");
            rest["user"] = json!({"username": owner});
            rest
        };
        let answer = json!({"user_timeline": [
            post("new", "fixture", json!({
                "usertags": {"in": [user("Zoe"), user("FIXTURE"), user(""), user("two words"), {}]},
                "coauthor_producers": [{"username": "adam"}],
                "carousel_media": [
                    {"display_url": "https://x/1", "usertags": {"in": [user("zoe"), user("part.one")]}},
                    {"display_url": "https://x/2", "usertags": null}]})),
            post("old", "fixture", json!({
                "edge_media_to_tagged_user": {"edges": [{"node": user("Older")}]}})),
            post("shared", "Friend", json!({})),
            post("plain", "fixture", json!({"usertags": "odd", "coauthor_producers": 1}))],
            "suggested": [post("ad", "stranger", json!({"usertags": {"in": [user("nobody")]}}))]});
        let of = |id: &str, names: &[&str]| {
            (
                id.to_owned(),
                names.iter().map(|name| (*name).to_owned()).collect(),
            )
        };
        assert_eq!(
            mentions(Site::Instagram, &answer),
            [
                of("new", &["adam", "part.one", "zoe"]),
                of("old", &["older"]),
                of("shared", &["friend"]),
            ]
        );
    }

    #[test]
    fn suggested_accounts_are_read_in_every_format() {
        let suggested = |answer: Value| Vec::from_iter(feed(Site::Instagram, &answer).suggested);
        let by = |name: &str| json!({"username": name, "full_name": "Somebody"});
        assert_eq!(
            suggested(json!({"data": {"xdt_api__v1__discover__chaining": {
                "users": [by("Zoe"), by("adam"), by("zoe"), by("FIXTURE"), by("two words"), {}, 5]}}})),
            ["adam", "zoe"]
        );
        assert_eq!(
            suggested(json!({"data": {"user": {"username": "fixture",
                "edge_related_profiles": {"edges": [{"node": by("older")}, {"node": null}]}}}})),
            ["older"]
        );
        // The list can also hold posts, which don't suggest their owner.
        assert_eq!(
            suggested(
                json!({"suggested": [by("plain"), {"user": by("inner")}, {"node": by("node")},
                {"code": "ad", "display_url": "https://x/a", "user": by("stranger")},
                {"node": {"shortcode": "old", "user": by("stranger")}}]})
            ),
            ["inner", "node", "plain"]
        );
        for nobody in [
            json!({"user": {"username": "friend",
                "edge_related_profiles": {"edges": [{"node": by("theirs")}]}}}),
            json!({"suggested": null, "edge_related_profiles": "odd"}),
            json!({"users": [by("unrelated")]}),
        ] {
            assert!(suggested(nobody.clone()).is_empty(), "{nobody}");
        }
    }

    #[test]
    fn suggested_accounts_are_kept_by_later_runs() {
        let root = tempfile::tempdir().unwrap();
        for name in ["zoe", "adam"] {
            Manifest::save(
                Site::Instagram,
                "fixture",
                Mentions::new(),
                Posters::new(),
                [name.to_owned()].into(),
                Comments::new(),
                Places::new(),
                root.path(),
            )
            .unwrap();
        }
        let manifest = Manifest::load(root.path()).unwrap();
        assert_eq!(Vec::from_iter(&manifest.suggested), ["adam", "zoe"]);
        // The site suggests them, the profile doesn't name them.
        assert!(manifest.accounts().is_empty() && manifest.named().is_empty());
    }

    #[test]
    fn tiktok_captions_are_read() {
        let names = |caption: Value, extra: Value| {
            let answer = json!({"id": "1", "createTime": 1, "author": {"uniqueId": "fixture"},
                "video": {"playAddr": "https://x/v"}, "desc": caption, "textExtra": extra});
            let found = mentions(Site::TikTok, &answer).pop();
            found.map_or(Vec::new(), |(_, names)| names)
        };
        assert_eq!(
            names(
                json!(
                    "@First with (@second_2), @third.one. @FIRST @Fixture kim@example.org \u{1f600}@fourth!"
                ),
                json!([{"userUniqueId": "Listed"}, {"userUniqueId": ""}, {"hashtagName": "tag"}, 5])
            ),
            ["first", "fourth", "listed", "second_2", "third.one"]
        );
        for odd in ["", "@", "@@", "@.", "@ name", "...@", "@é", "nothing"] {
            assert!(names(json!(odd), json!([])).is_empty(), "{odd}");
        }
        assert!(names(Value::Null, Value::Null).is_empty());
        assert!(names(json!(5), json!("odd")).is_empty());
    }

    #[test]
    fn mentions_are_counted_by_post_and_kept_by_later_runs() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Instagram - fixture");
        std::fs::create_dir(&folder).unwrap();
        let run = |posts: &[(&str, &[&str])]| {
            let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
            let mentions = posts
                .iter()
                .map(|(id, list)| ((*id).to_owned(), names(list)));
            let mentions = mentions.collect();
            Manifest::save(
                Site::Instagram,
                "Fixture",
                mentions,
                Posters::new(),
                BTreeSet::new(),
                Comments::new(),
                Places::new(),
                &folder,
            )
            .unwrap();
            Manifest::load(&folder).unwrap()
        };
        run(&[("a", &["zoe", "adam"]), ("b", &["zoe"])]);
        // The second run sees a post again, and stops before the older one.
        let manifest = run(&[("b", &["zoe"]), ("c", &["bea"])]);
        assert_eq!(
            (manifest.platform.as_str(), manifest.username.as_str()),
            ("instagram", "fixture")
        );
        let one = |name: &str, count| (name.to_owned(), count);
        assert_eq!(
            manifest.accounts(),
            [one("zoe", 2), one("adam", 1), one("bea", 1)]
        );
    }

    #[test]
    fn folders_without_mentions_still_load() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("TikTok - fixture");
        std::fs::create_dir(&folder).unwrap();
        let expected = Manifest {
            platform: "tiktok".into(),
            username: "fixture".into(),
            ..Manifest::default()
        };
        assert_eq!(Manifest::load(&folder).unwrap(), expected);
        let file = folder.join(media::MANIFEST);
        std::fs::write(&file, r#"{"platform": "tiktok", "username": "fixture"}"#).unwrap();
        assert_eq!(Manifest::load(&folder).unwrap(), expected);
        assert!(expected.accounts().is_empty());
        std::fs::write(&file, "damaged").unwrap();
        assert!(Manifest::load(&folder).unwrap_err().contains("damaged"));
        assert!(Manifest::load(root.path()).is_err());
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

    fn tagged_feed(answer: &Value) -> Feed {
        let mut feed = Feed {
            tagged: true,
            ..Feed::default()
        };
        feed.read(Site::Instagram, "Fixture", &answer.to_string());
        feed
    }

    #[test]
    fn only_posts_of_others_that_tag_the_profile_are_kept() {
        let post = |code: &str, owner: Value, tagged: &str| {
            json!({"code": code, "display_url": "https://x/a", "user": owner,
                "usertags": {"in": [{"user": {"username": tagged}}]}})
        };
        let by = |name: &str| json!({"username": name});
        let answer = json!({"data": {
            "xdt_api__v1__usertags__user_id__feed_connection": {
                "edges": [
                    {"node": post("kept", by("Friend"), "FIXTURE")},
                    {"node": post("own", by("fixture"), "fixture")},
                    {"node": post("else", by("friend"), "stranger")},
                    {"node": post("closed", json!({"username": "shy", "is_private": true}), "fixture")},
                    {"node": post("unknown", json!({"id": "1"}), "fixture")},
                    {"node": {"code": "part", "display_url": "https://x/a", "user": by("zoe"),
                        "carousel_media": [{"display_url": "https://x/1"},
                            {"display_url": "https://x/2",
                             "usertags": {"in": [{"user": by("fixture")}]}}]}},
                    {"node": {"shortcode": "old", "display_url": "https://x/a", "owner": by("bea"),
                        "edge_media_to_tagged_user": {"edges": [{"node": {"user": by("fixture")}}]}}}],
                "page_info": {"has_next_page": false}},
            "user_timeline": {"page_info": {"has_next_page": true}}}});
        let tagged = tagged_feed(&answer);
        assert!(!tagged.private && !tagged.more);
        let ids: Vec<_> = tagged.posts.iter().map(|post| post.id.as_str()).collect();
        assert_eq!(ids, ["kept", "part", "old"]);
        let posters = [("kept", "friend"), ("old", "bea"), ("part", "zoe")];
        assert_eq!(
            tagged.posters,
            posters.map(|(id, name)| (id.into(), name.into())).into()
        );
        assert!(tagged.mentions.is_empty());

        // Saving the profile's own posts leaves the ones of others out, as before.
        let own = feed(Site::Instagram, &answer);
        let ids: Vec<_> = own.posts.iter().map(|post| post.id.as_str()).collect();
        assert_eq!(ids, ["own"]);
        assert!(own.posters.is_empty());

        let private = json!({"user": {"username": "fixture", "is_private": true}});
        assert!(tagged_feed(&private).private);
    }

    #[test]
    fn posters_are_kept_in_a_folder_of_their_own() {
        let titles = [false, true].map(|tagged| title(Site::Instagram, "fixture", tagged));
        assert_eq!(
            titles,
            ["Instagram - fixture", "Instagram - fixture tagged"]
        );
        let root = tempfile::tempdir().unwrap();
        // A manifest from before posters were saved.
        let old = r#"{"platform": "instagram", "username": "fixture", "mentions": {"a": ["zoe"]}}"#;
        std::fs::write(root.path().join(media::MANIFEST), old).unwrap();
        assert!(Manifest::load(root.path()).unwrap().posters.is_empty());
        for (id, name) in [("b", "friend"), ("c", "bea")] {
            let posters = [(id.to_owned(), name.to_owned())].into();
            Manifest::save(
                Site::Instagram,
                "fixture",
                Mentions::new(),
                posters,
                BTreeSet::new(),
                Comments::new(),
                Places::new(),
                root.path(),
            )
            .unwrap();
        }
        let manifest = Manifest::load(root.path()).unwrap();
        assert_eq!(
            manifest.posters,
            [("b", "friend"), ("c", "bea")]
                .map(|(id, name)| (id.into(), name.into()))
                .into()
        );
        assert_eq!(manifest.accounts(), [("zoe".to_owned(), 1)]);
        assert_eq!(
            manifest.named(),
            [
                ("fixture", "zoe"),
                ("friend", "fixture"),
                ("bea", "fixture")
            ]
        );
    }

    #[test]
    fn comments_are_read_in_every_format_without_their_text() {
        let by = |name: &str| json!({"user": {"username": name}, "text": "secret"});
        let post = |code: &str, mut rest: Value| {
            rest["code"] = json!(code);
            rest["display_url"] = json!("https://x/a");
            rest["user"] = json!({"username": "fixture"});
            rest
        };
        let answer = json!({"user_timeline": [
            post("new", json!({"comment_count": 9,
                "preview_comments": [by("Zoe"), by("FIXTURE"), by("zoe")], "comments": [by("adam")]})),
            post("old", json!({"edge_media_to_parent_comment": {"count": 2,
                "edges": [{"node": {"owner": {"username": "bea"}, "text": "secret"}}]}})),
            post("quiet", json!({"comment_count": 0}))]});
        let comments = feed(Site::Instagram, &answer).comments;
        let of = |count, names: &[&str]| Commented {
            count,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        };
        assert_eq!(
            comments,
            [
                ("new".to_owned(), of(9, &["adam", "zoe"])),
                ("old".to_owned(), of(2, &["bea"])),
            ]
            .into()
        );
        assert!(!serde_json::to_string(&comments).unwrap().contains("secret"));

        // A later run that sees fewer names keeps the earlier ones.
        let root = tempfile::tempdir().unwrap();
        for run in [comments, [("new".to_owned(), of(0, &["cy"]))].into()] {
            Manifest::save(
                Site::Instagram,
                "fixture",
                Mentions::new(),
                Posters::new(),
                BTreeSet::new(),
                run,
                Places::new(),
                root.path(),
            )
            .unwrap();
        }
        let manifest = Manifest::load(root.path()).unwrap();
        assert_eq!(manifest.comments["new"], of(9, &["adam", "cy", "zoe"]));
        assert_eq!(manifest.comment_total(), (11, 2));
    }

    #[test]
    fn accounts_are_ranked_by_posts_and_then_by_the_newest() {
        let own: Manifest = serde_json::from_value(json!({
            "platform": "instagram", "username": "fixture",
            "mentions": {"a": ["zoe", "old"], "b": ["zoe"], "s": ["friend"]},
            "comments": {"a": {"count": 3, "names": ["zoe", "new"]}}}))
        .unwrap();
        // "s" is a shared post, which is in both lists and counts once.
        let tagged: Manifest = serde_json::from_value(json!({
            "platform": "instagram", "username": "fixture",
            "posters": {"s": "friend", "t": "friend"}}))
        .unwrap();
        let days = [
            ("a", "2026-01-01"),
            ("b", "2026-02-01"),
            ("t", "2026-03-01"),
        ]
        .map(|(post, day)| (post.to_owned(), day.to_owned()))
        .into();
        let ranked = own.engagement(&tagged, &days);
        let order: Vec<_> = ranked
            .iter()
            .map(|one| (one.name.as_str(), one.posts))
            .collect();
        // "new" and "old" tie completely, so they stay in the order of their names.
        assert_eq!(order, [("friend", 2), ("zoe", 2), ("new", 1), ("old", 1)]);
        assert_eq!(
            ranked[1],
            Engaged {
                name: "zoe".into(),
                posts: 2,
                named: 2,
                commented: 1,
                tagged: 0,
                newest: Some("2026-02-01".into()),
            }
        );
        assert_eq!((ranked[0].named, ranked[0].tagged), (1, 2));
    }

    #[test]
    fn geotags_are_kept_with_the_saved_posts() {
        let post = |code: &str, owner: &str| {
            json!({"code": code, "display_url": "https://x/a", "user": {"username": owner},
                "location": {"name": "Pier", "lat": 1.0, "lng": 2.0}})
        };
        let answer = json!({"user_timeline": [post("a", "fixture")],
            "suggested": [post("ad", "stranger")]});
        let places = feed(Site::Instagram, &answer).places;
        assert_eq!(Vec::from_iter(places.keys()), ["a"]);

        let root = tempfile::tempdir().unwrap();
        for run in [places, Places::new()] {
            Manifest::save(
                Site::Instagram,
                "fixture",
                Mentions::new(),
                Posters::new(),
                BTreeSet::new(),
                Comments::new(),
                run,
                root.path(),
            )
            .unwrap();
        }
        let manifest = Manifest::load(root.path()).unwrap();
        assert_eq!(manifest.places["a"].at, Some((1.0, 2.0)));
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
            false,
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
