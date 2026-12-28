//! Ranks accounts that may be other accounts of a person. It reads only what is already saved:
//! the last check, follow lists, profile pictures and posts. Nothing is asked on the web here,
//! and nothing is added to the person until the user clicks.

use std::collections::{BTreeMap, BTreeSet};

use eframe::egui;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    dialogs, follow_history,
    follows::{self, Flags, Follows, List},
    handle_ideas,
    history::{self, Person},
    job::Job,
    leads::{self, Trust, folded},
    media::{self, Group},
    people::Member,
    picture,
    posts::Manifest,
    results, roots, sites, variants,
};

pub mod watch;

/// An account in a form that can be compared, see `leads::folded`.
type Key = (String, String);

/// The most points of each signal. A score stops at 100.
const LINKS: u32 = 30;
const PICTURE: u32 = 25;
const USERNAME: u32 = 20;
const FOLLOWS: u32 = 10;
const TAGS: u32 = 10;
const PRIVATE: u32 = 5;
const NEW_FOLLOW: u32 = 10;
/// A private account with at most this many followers is a small one.
const FEW_FOLLOWERS: u64 = 150;
/// Words in so many usernames that sharing one means nothing.
const COMMON: [&str; 12] = [
    "backup", "official", "gaming", "music", "photo", "photos", "private", "real", "spam", "store",
    "the", "this",
];

/// One kind of evidence and how much it counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub name: &'static str,
    pub points: u32,
    pub most: u32,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Candidate {
    /// What is added to the person when the user wants it.
    pub member: Member,
    pub url: String,
    /// Such as "Instagram / name".
    pub title: String,
    pub signals: Vec<Signal>,
    pub trust: Trust,
}

impl Candidate {
    /// From 0 to 100.
    pub fn score(&self) -> u32 {
        let points: u32 = self.signals.iter().map(|signal| signal.points).sum();
        points.min(100)
    }

    fn breakdown(&self) -> String {
        let parts: Vec<_> = self
            .signals
            .iter()
            .map(|signal| format!("{} {} of {}", signal.name, signal.points, signal.most))
            .collect();
        parts.join("  ·  ")
    }
}

/// Everything that is saved and can point to another account.
#[derive(Default)]
pub struct Evidence {
    /// The name of the person.
    pub name: String,
    pub members: Vec<Member>,
    /// The last check of the person.
    pub rows: Vec<Value>,
    pub checks: Vec<Value>,
    pub follows: Vec<Follows>,
    pub pictures: Vec<Group>,
    pub posts: Vec<Manifest>,
    pub new_follows: Vec<NewFollow>,
}

/// An account that a profile follows since the run before.
pub struct NewFollow {
    pub platform: String,
    /// Who follows it.
    pub owner: String,
    pub username: String,
    /// The newest run, UTC.
    pub seen: String,
    pub flags: Option<Flags>,
}

/// The newly followed accounts in the history of one profile.
fn new_follows(lists: &Follows, history: &follow_history::History) -> Vec<NewFollow> {
    let Some(diff) = history.diff(List::Following) else {
        return Vec::new();
    };
    let followed = diff.followed.into_iter();
    followed
        .map(|username| NewFollow {
            platform: lists.platform.clone(),
            owner: lists.username.clone(),
            flags: lists.flags.get(&username).copied(),
            username,
            seen: diff.to.clone(),
        })
        .collect()
}

/// How much a newly followed account looks like an alt, and why. A verified one never does,
/// and one that nothing is known about neither.
fn looks_new(new: &NewFollow, details: &Value) -> Found {
    let mut found = Found::default();
    if new.flags.is_some_and(|flags| flags.verified) {
        return found;
    }
    let mut why = Vec::new();
    let mut points = 0;
    if details["private"] == true || new.flags.is_some_and(|flags| flags.private) {
        points += 4;
        why.push("private".to_owned());
    }
    if let Some(followers) = details["followers"].as_u64()
        && followers <= FEW_FOLLOWERS
    {
        points += 4;
        why.push(format!("has only {followers} followers"));
    }
    if new.flags.is_some() {
        points += 2;
        why.push("is not verified".to_owned());
    }
    if points > 0 {
        let day = new.seen.get(..10).unwrap_or(&new.seen);
        let (owner, why) = (&new.owner, why.join(", "));
        found.add(
            points,
            format!("Newly followed by {owner} (seen {day}): {why}"),
        );
    }
    found
}

fn row(platform: &str, username: &str) -> Value {
    let url = sites::find(platform).map(|site| site.profile(&site.full_name(username)));
    json!({"profile":{"platform":platform,"username":username,"url":url.unwrap_or_default()}})
}

fn key(platform: &str, username: &str) -> Key {
    folded(&json!({"platform":platform,"username":username}))
}

fn title(row: &Value) -> String {
    let text = |key: &str| row["profile"][key].as_str().unwrap_or_default();
    format!("{} / {}", sites::title(text("platform")), text("username"))
}

/// Collects the reasons of one kind. The best one counts, because they say much the same.
#[derive(Default)]
struct Found {
    points: u32,
    reasons: BTreeSet<String>,
}

impl Found {
    fn add(&mut self, points: u32, reason: String) {
        self.points = self.points.max(points);
        self.reasons.insert(reason);
    }

    fn signal(self, name: &'static str, most: u32) -> Option<Signal> {
        (self.points > 0).then(|| Signal {
            name,
            points: self.points.min(most),
            most,
            reasons: self.reasons.into_iter().collect(),
        })
    }
}

/// What a username is compared with.
struct Names {
    /// Usernames of the person.
    handles: Vec<String>,
    /// Real names of the person.
    real: Vec<String>,
    /// Usernames made from the real names, and how.
    forms: Vec<(String, String)>,
}

/// Without separators, in small letters.
fn compact(handle: &str) -> String {
    let kept = handle.chars().filter(|c| c.is_alphanumeric());
    kept.flat_map(char::to_lowercase).collect()
}

/// Without separators and numbers.
fn core(handle: &str) -> String {
    compact(handle)
        .chars()
        .filter(|c| !c.is_numeric())
        .collect()
}

impl Names {
    fn new(handles: Vec<String>, real: BTreeSet<String>) -> Self {
        let forms = real
            .iter()
            .flat_map(|name| {
                let ideas = handle_ideas::ideas(name).into_iter();
                // Too many people have the same first or last name.
                ideas
                    .filter(|idea| !idea.reason.ends_with(" only"))
                    .map(move |idea| {
                        let why = format!("Fits the name {name}: {}", idea.reason);
                        (compact(&idea.handle), why)
                    })
            })
            .collect();
        Self {
            handles,
            real: real.into_iter().collect(),
            forms,
        }
    }

    fn compare(&self, handle: &str) -> Found {
        let mut found = Found::default();
        let (whole, letters) = (compact(handle), core(handle));
        let words = |handle: &str| -> BTreeSet<String> {
            variants::tokens(handle)
                .into_iter()
                .map(|word| word.to_lowercase())
                .filter(|word| word.len() >= 4 && word.chars().all(char::is_alphabetic))
                .filter(|word| !COMMON.contains(&word.as_str()))
                .collect()
        };
        for main in &self.handles {
            let main_letters = core(main);
            let (short, long) = if letters.len() < main_letters.len() {
                (&letters, &main_letters)
            } else {
                (&main_letters, &letters)
            };
            if handle.eq_ignore_ascii_case(main) {
                found.add(USERNAME, format!("Same username as {main}"));
            } else if letters.len() >= 4 && letters == main_letters {
                found.add(17, format!("Differs from {main} only in numbers or signs"));
            } else if short.len() >= 5 && long.contains(short) && !COMMON.contains(&short.as_str())
            {
                found.add(14, format!("One username is part of the other: {main}"));
            } else {
                for word in words(handle).intersection(&words(main)) {
                    found.add(8, format!("Shares the word \"{word}\" with {main}"));
                }
                for root in roots::roots(main) {
                    if whole.contains(&root) && !COMMON.contains(&root.as_str()) {
                        found.add(8, format!("Shares the word \"{root}\" with {main}"));
                    }
                }
            }
        }
        for (form, why) in &self.forms {
            if *form == whole || *form == letters {
                found.add(14, why.clone());
            }
        }
        for name in &self.real {
            let parts = handle_ideas::name_parts(name, &whole);
            if parts.len() >= 2 {
                found.add(12, format!("Has {} in it", parts.join(" and ")));
            }
        }
        found
    }
}

/// The accounts that may belong to the person, the most likely first. Following, tagging or
/// being private is not enough on its own, because friends do that too.
pub fn rank(evidence: &Evidence) -> Vec<Candidate> {
    // An account that is only a lead says nothing about others.
    let mut own: BTreeMap<Key, Value> = BTreeMap::new();
    let mut taken = BTreeSet::new();
    let mut handles = Vec::new();
    for member in &evidence.members {
        match member {
            Member::Name { name } => handles.push(name.clone()),
            Member::Account {
                platform,
                username,
                lead,
                ..
            } => {
                let key = key(platform, username);
                if !lead {
                    handles.push(username.clone());
                    own.insert(key.clone(), row(platform, username));
                }
                taken.insert(key);
            }
            Member::Phone { .. } | Member::Address { .. } => {}
        }
    }
    let mut pool: BTreeMap<Key, Value> = BTreeMap::new();
    for row in &evidence.rows {
        let key = folded(&row["profile"]);
        if row["removed"] == true {
            // The user does not want to see it.
            if !own.contains_key(&key) {
                taken.insert(key);
            }
        } else if let Some(account) = own.get_mut(&key) {
            *account = row.clone();
        } else {
            pool.entry(key).or_insert_with(|| row.clone());
        }
    }
    let own_rows: Vec<Value> = own.values().cloned().collect();
    let real = own_rows
        .iter()
        .filter_map(|row| row["profile"]["details"]["display_name"].as_str())
        .chain([evidence.name.as_str()])
        .filter(|name| name.trim().contains(' '))
        .map(|name| name.trim().to_owned())
        .collect();
    handles.sort_by_key(|handle| handle.to_lowercase());
    handles.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let names = Names::new(handles, real);

    // A check that got no answer does not say that a linked account is missing.
    let missing: Vec<_> = evidence
        .checks
        .iter()
        .filter(|check| check["outcome"] == "not_found")
        .cloned()
        .collect();
    for lead in leads::mentioned(&own_rows, &missing) {
        pool.entry(key(&lead.platform, &lead.username))
            .or_insert_with(|| row(&lead.platform, &lead.username));
    }
    let mut pictures: Vec<(Key, Key)> = Vec::new();
    for group in &evidence.pictures {
        let same = group.accounts.iter().map(|(p, u)| (key(p, u), p, u));
        let same: Vec<_> = same.collect();
        for (from, _, _) in same.iter().filter(|(key, ..)| own.contains_key(key)) {
            for (to, platform, username) in same.iter().filter(|(key, ..)| !own.contains_key(key)) {
                pictures.push((from.clone(), to.clone()));
                pool.entry(to.clone())
                    .or_insert_with(|| row(platform, username));
            }
        }
    }

    let mut newly = BTreeMap::<Key, &NewFollow>::new();
    for new in &evidence.new_follows {
        let to = key(&new.platform, &new.username);
        if own.contains_key(&key(&new.platform, &new.owner)) && !own.contains_key(&to) {
            pool.entry(to.clone())
                .or_insert_with(|| row(&new.platform, &new.username));
            newly.insert(to, new);
        }
    }

    // Who follows whom, and who names whom in how many posts, always with an own account in it.
    let mut follow = BTreeSet::<(Key, Key)>::new();
    let mut named = BTreeMap::<(Key, Key), usize>::new();
    let mut meet = |platform: &str, from: &str, to: &str| {
        let pair = (key(platform, from), key(platform, to));
        let other = match (own.contains_key(&pair.0), own.contains_key(&pair.1)) {
            (true, false) => to,
            (false, true) => from,
            _ => return None,
        };
        let other_key = key(platform, other);
        // Friends without a similar name would only fill the list.
        if let std::collections::btree_map::Entry::Vacant(e) = pool.entry(other_key) {
            if names.compare(other).points == 0 {
                return None;
            }
            e.insert(row(platform, other));
        }
        Some(pair)
    };
    for lists in &evidence.follows {
        let (platform, owner) = (&lists.platform, &lists.username);
        for name in &lists.following {
            follow.extend(meet(platform, owner, name));
        }
        for name in &lists.followers {
            follow.extend(meet(platform, name, owner));
        }
    }
    for posts in &evidence.posts {
        for (from, to) in posts.named() {
            if let Some(pair) = meet(&posts.platform, from, to) {
                *named.entry(pair).or_default() += 1;
            }
        }
    }
    pool.retain(|key, _| !taken.contains(key));

    // Candidates count as hidden here, so they can't confirm each other. How a search came to
    // them does not count either: the link may be on an account of somebody else.
    let mut all = own_rows;
    let first = all.len();
    let keys: Vec<Key> = own.keys().chain(pool.keys()).cloned().collect();
    all.extend(pool.into_values().map(|mut row| {
        row["removed"] = json!(true);
        row["discovery_method"] = Value::Null;
        row
    }));
    let trust = leads::trust(&all);
    let ties = leads::ties(&all);

    let mut candidates: Vec<Candidate> = (first..all.len())
        .filter_map(|index| {
            let (row, own_key) = (&all[index], &keys[index]);
            let [mut link, mut look, mut follows, mut tags, mut private] =
                std::array::from_fn(|_| Found::default());
            let username = row["profile"]["username"].as_str().unwrap_or_default();
            let platform = row["profile"]["platform"].as_str().unwrap_or_default();
            let handle = names.compare(sites::short_name(platform, username));
            let mut named_directly = false;
            for main in 0..first {
                let (main_key, main_title) = (&keys[main], title(&all[main]));
                let mut directions = [false; 2];
                for reason in ties.between(index, main) {
                    // Both directions need access to both accounts, one direction does not.
                    let points = match reason {
                        r if r.starts_with("Linked from ") => 25,
                        r if r.starts_with("Links to ") => 20,
                        r if r.starts_with("Mentioned by ") => 20,
                        r if r.starts_with("Mentions ") => 15,
                        r if r.starts_with("Same link ") => 15,
                        r if r.starts_with("Same bio ") => 15,
                        r if r.starts_with("Same name ") => 8,
                        _ => {
                            look.add(PICTURE, reason.to_owned());
                            continue;
                        }
                    };
                    directions[0] |= reason.starts_with("Linked from ");
                    directions[1] |= reason.starts_with("Links to ");
                    named_directly |=
                        reason.starts_with("Linked from ") || reason.starts_with("Mentioned by ");
                    link.add(points, reason.to_owned());
                }
                if directions == [true; 2] {
                    link.points = LINKS;
                }

                let same_site = main_key.0 == own_key.0;
                let hash = |row: &Value| row["profile"]["picture"]["hash"].clone();
                let (first, second) = (hash(&all[main]), hash(row));
                let small = |row: &Value| row["profile"]["picture"]["small"].clone();
                if pictures.contains(&(main_key.clone(), own_key.clone()))
                    || same_site
                        && (picture::same_look(
                            first.as_str().unwrap_or_default(),
                            second.as_str().unwrap_or_default(),
                        ) || picture::cropped_look_match(
                            small(&all[main]).as_str().unwrap_or_default(),
                            small(row).as_str().unwrap_or_default(),
                        ))
                {
                    if same_site {
                        let why = format!(
                            "Same picture as {main_title}, unless it is the site's stand-in picture"
                        );
                        look.add(15, why);
                    } else {
                        look.add(PICTURE, format!("Same picture as {main_title}"));
                    }
                }

                let (to, from) = (
                    (main_key.clone(), own_key.clone()),
                    (own_key.clone(), main_key.clone()),
                );
                match (follow.contains(&to), follow.contains(&from)) {
                    (true, true) => {
                        follows.add(
                            FOLLOWS,
                            format!("Follows {main_title} and is followed back"),
                        );
                    }
                    (true, false) => follows.add(5, format!("Followed by {main_title}")),
                    (false, true) => follows.add(5, format!("Follows {main_title}")),
                    (false, false) => {}
                }
                let count = |pair| named.get(pair).copied().unwrap_or(0);
                let (by_main, by_other) = (count(&to), count(&from));
                let posts = |count| if count == 1 { "post" } else { "posts" };
                let points = if by_main + by_other >= 3 { TAGS } else { 5 };
                if by_main > 0 {
                    let posts = posts(by_main);
                    tags.add(
                        points,
                        format!("{main_title} tags or mentions it in {by_main} {posts}"),
                    );
                }
                if by_other > 0 {
                    let posts = posts(by_other);
                    tags.add(
                        points,
                        format!("Tags or mentions {main_title} in {by_other} {posts}"),
                    );
                }
            }
            if trust[index] == Trust::Confirmed && !named_directly {
                link.add(25, "Linked from another page of a saved account".into());
            }
            let details = &row["profile"]["details"];
            if let Some(followers) = details["followers"].as_u64()
                && details["private"] == true
                && followers <= FEW_FOLLOWERS
            {
                private.add(PRIVATE, format!("Private, with only {followers} followers"));
            }

            let new = newly
                .get(own_key)
                .map_or_else(Found::default, |new| looks_new(new, details));

            if link.points + look.points + handle.points + new.points == 0 {
                return None;
            }
            let signals: Vec<_> = [
                link.signal("Links and bio", LINKS),
                look.signal("Picture", PICTURE),
                handle.signal("Username", USERNAME),
                follows.signal("Follows", FOLLOWS),
                tags.signal("Tags and mentions", TAGS),
                private.signal("Small and private", PRIVATE),
                new.signal("Newly followed", NEW_FOLLOW),
            ]
            .into_iter()
            .flatten()
            .collect();
            let trust = match (trust[index], signals.as_slice()) {
                (Trust::Confirmed, _) => Trust::Confirmed,
                (_, [only]) if only.name == "Username" => Trust::Found,
                _ => Trust::Inferred,
            };
            let member = Member::alt(row, &evidence.checks);
            Some(Candidate {
                member,
                url: row["profile"]["url"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                title: title(row),
                signals,
                trust,
            })
        })
        .collect();
    // The order of equal ones stays the order of their names.
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.score()));
    candidates
}

pub enum Next {
    /// The user wants to add this account.
    Add(Member),
    /// Check these, which are the person's own and the names to try. Nothing is saved to them.
    Check(Vec<Member>),
}

/// Web searches and usernames made from the root of the person's usernames.
fn show_ideas(ui: &mut egui::Ui, members: &[Member], checking: bool) -> Option<Next> {
    let mut handles = Vec::new();
    let mut places = BTreeSet::new();
    for member in members {
        match member {
            Member::Name { name } => handles.push(name.clone()),
            Member::Account {
                platform,
                username,
                engine,
                lead: false,
                ..
            } => {
                handles.push(username.clone());
                places.insert((platform.clone(), engine.clone()));
            }
            _ => {}
        }
    }
    let names = roots::names(&handles);
    if names.is_empty() {
        return None;
    }
    if places.is_empty() {
        places.insert(("Instagram".into(), "native".into()));
    }
    let mut next = None;
    ui.collapsing("More names to try", |ui| {
        ui.label("Search the web yourself:");
        for (query, url) in roots::searches(&handles) {
            ui.horizontal_wrapped(|ui| {
                ui.hyperlink_to(&query, url);
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(query.clone());
                }
            });
        }
        let sites: Vec<_> = places.iter().map(|(site, _)| sites::title(site)).collect();
        ui.label(format!("Or check these on {}:", sites.join(", ")));
        ui.weak(names.join(", "));
        let button = ui.add_enabled(!checking, egui::Button::new("Check these names"));
        if button.clicked() {
            let mut all = members.to_vec();
            for (platform, engine) in &places {
                all.extend(names.iter().map(|username| Member::Account {
                    platform: platform.clone(),
                    username: username.clone(),
                    url: String::new(),
                    engine: engine.clone(),
                    lead: true,
                }));
            }
            next = Some(Next::Check(all));
        }
        ui.weak("Then press \"Find alt accounts\" to see what was found.");
    });
    next
}

/// The rows and checks of the person's last check. Empty when there was none.
fn last_check(database: &Connection, person: i64) -> Result<(Vec<Value>, Vec<Value>), String> {
    let searches = history::person_searches(database, person).map_err(|error| error.to_string())?;
    let last = match searches.first() {
        Some((id, _)) => results::saved(database, *id)?,
        None => None,
    };
    Ok(last.unwrap_or_default())
}

/// Adds the saved follow lists, what is newly followed and the matching pictures. Returns what
/// is wrong with the person's own histories.
fn gather(evidence: &mut Evidence) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(root) = follows::root() {
        evidence.follows = follows::list(&root)
            .iter()
            .filter_map(|saved| follows::saved(&root, &saved.platform, &saved.username))
            .collect();
        for lists in &evidence.follows {
            match follow_history::load(&root, &lists.platform, &lists.username) {
                Ok(history) => evidence.new_follows.extend(new_follows(lists, &history)),
                // Only the person's own histories give leads.
                Err(why) if owns(&evidence.members, &lists.platform, &lists.username) => {
                    problems.push(why);
                }
                Err(_) => {}
            }
        }
    }
    evidence.pictures = media::root().map_or(Vec::new(), |root| media::matches(&root));
    problems
}

/// Whether this is a saved account of the person, and not only a lead.
fn owns(members: &[Member], platform: &str, username: &str) -> bool {
    let wanted = key(platform, username);
    members.iter().any(|member| {
        matches!(member, Member::Account { platform, username, lead: false, .. }
            if key(platform, username) == wanted)
    })
}

/// The search for one person and what it found.
#[derive(Default)]
pub struct AltsPanel {
    run: Job<Vec<Candidate>>,
    /// Saved posts that the user chose for this person, by their folder.
    posts: BTreeMap<String, Manifest>,
    folder: String,
    problem: String,
}

impl AltsPanel {
    fn start(
        &mut self,
        ctx: &egui::Context,
        database: &Connection,
        person: &Person,
        members: &[Member],
    ) {
        self.problem.clear();
        let (rows, checks) = match last_check(database, person.id) {
            Ok(last) => last,
            Err(problem) => {
                self.run.fail(problem);
                return;
            }
        };
        let mut evidence = Evidence {
            name: person.name.clone(),
            members: members.to_vec(),
            rows,
            checks,
            posts: self.posts.values().cloned().collect(),
            ..Evidence::default()
        };
        self.run.start(ctx, move || {
            // A damaged history gives no leads here. The next follows run says what is wrong.
            gather(&mut evidence);
            Ok(rank(&evidence))
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        database: &Connection,
        person: &Person,
        members: &[Member],
        checking: bool,
    ) -> Option<Next> {
        let looking = self.run.busy();
        let ready = !looking && !checking && !members.is_empty();
        ui.horizontal_wrapped(|ui| {
            let button = ui.add_enabled(ready, egui::Button::new("Find alt accounts"));
            let choose = ui.add_enabled(ready, egui::Button::new("Use saved posts…"));
            let choose = choose.on_hover_text(
                "Choose the folder with the saved posts of one account, such as \"Instagram - \
                 username\", to see whom it tags.",
            );
            let mut start = button.clicked();
            if choose.clicked()
                && let Some(folder) =
                    dialogs::choose_folder("Which posts should be looked through?", &self.folder)
            {
                self.folder = folder.to_string_lossy().into_owned();
                match Manifest::load(&folder) {
                    Ok(posts) => {
                        self.posts.insert(self.folder.clone(), posts);
                        start = true;
                    }
                    Err(problem) => self.problem = problem,
                }
            }
            if start {
                self.start(ui.ctx(), database, person, members);
            }
            if looking {
                ui.spinner();
                ui.label("Comparing what is saved…");
            }
        });
        ui.weak(
            "Compares the last check, saved follow lists, saved pictures and saved posts. Asks no \
             website anything and adds nothing by itself.",
        );
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        if let Some(next) = show_ideas(ui, members, checking) {
            return Some(next);
        }
        let candidates = match self.run.answer.as_ref()? {
            Ok(candidates) => candidates,
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                return None;
            }
        };
        let left: Vec<_> = candidates
            .iter()
            .filter(|found| !members.iter().any(|member| member.same(&found.member)))
            .collect();
        if left.is_empty() {
            ui.label("No possible alt accounts in what is saved. Check everything first, or save follow lists.");
            return None;
        }
        ui.strong(format!("Possible alt accounts: {}", left.len()));
        ui.label("Leads, not proof. The most likely ones come first.");
        let mut chosen = None;
        egui::ScrollArea::vertical()
            .id_salt("alts")
            .max_height(420.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for candidate in left {
                    ui.push_id(&candidate.title, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&candidate.title);
                            ui.label(format!("{} of 100", candidate.score()));
                            results::show_trust(ui, candidate.trust);
                            if !candidate.url.is_empty() {
                                ui.hyperlink_to("Open page", &candidate.url);
                            }
                            if ui.small_button("Add as lead").clicked() {
                                chosen = Some(Next::Add(candidate.member.clone()));
                            }
                        });
                        ui.weak(candidate.breakdown());
                        for reason in candidate.signals.iter().flat_map(|signal| &signal.reasons) {
                            ui.label(format!("- {reason}"));
                        }
                    });
                    ui.add_space(6.0);
                }
            });
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(platform: &str, username: &str) -> Member {
        Member::Account {
            platform: platform.into(),
            username: username.into(),
            url: String::new(),
            engine: "native".into(),
            lead: false,
        }
    }

    fn profile(platform: &str, username: &str, details: Value) -> Value {
        json!({"profile":{"platform":platform,"username":username,
            "url":format!("https://example.invalid/{username}"),"details":details}})
    }

    fn with_picture(mut row: Value, seed: u32) -> Value {
        row["profile"]["picture"] = json!({"hash":picture::sample(seed).0});
        row
    }

    fn evidence(members: Vec<Member>, rows: Vec<Value>) -> Evidence {
        Evidence {
            name: "Zoya Khan".into(),
            members,
            rows,
            ..Evidence::default()
        }
    }

    /// Title, score and trust of each.
    fn short(candidates: &[Candidate]) -> Vec<(&str, u32, Trust)> {
        candidates
            .iter()
            .map(|found| (found.title.as_str(), found.score(), found.trust))
            .collect()
    }

    #[test]
    fn usernames_are_compared_by_their_parts_and_the_real_name() {
        let names = Names::new(
            vec!["pixel.wanderer".into()],
            BTreeSet::from(["Zoya Khan".to_owned()]),
        );
        for (handle, points) in [
            ("Pixel.Wanderer", 20),
            ("pixel_wanderer22", 17),
            ("pixelwanderer.priv", 14),
            ("wanderer_life", 8),
            ("zkhan", 14),
            ("zoya.khan99", 14),
            ("itszoyaurkhan", 12),
            // A common first name alone says nothing.
            ("zoya", 0),
            ("somebody.else", 0),
            ("12345", 0),
        ] {
            assert_eq!(names.compare(handle).points, points, "{handle}");
        }
        let rooted = Names::new(vec!["cinnasbored".into()], BTreeSet::new());
        assert_eq!(rooted.compare("barelycinna").points, 8);
        let official = Names::new(vec!["kim_official".into()], BTreeSet::new());
        assert_eq!(official.compare("nike_official").points, 0);
    }

    #[test]
    fn every_signal_counts_and_the_best_candidate_comes_first() {
        let main = with_picture(
            profile(
                "tiktok",
                "pixelwanderer",
                json!({"bio":"alt: tiktok.com/@quiet.pixel"}),
            ),
            1,
        );
        let alt = with_picture(
            profile(
                "tiktok",
                "quiet.pixel",
                json!({"bio":"main tiktok.com/@pixelwanderer","private":true,"followers":12}),
            ),
            1,
        );
        let namesake = profile("github", "pixelwanderer", Value::Null);
        let stranger = profile("github", "unrelated", Value::Null);
        let mut evidence = evidence(
            vec![account("TikTok", "pixelwanderer")],
            vec![stranger, namesake, main, alt],
        );
        evidence.follows = vec![Follows {
            platform: "tiktok".into(),
            username: "pixelwanderer".into(),
            following: vec!["quiet.pixel".into(), "friend".into()],
            followers: vec!["Quiet.Pixel".into()],
            ..Follows::default()
        }];
        evidence.posts = vec![
            serde_json::from_value(json!({"platform":"tiktok","username":"pixelwanderer",
                "mentions":{"a":["quiet.pixel","friend"],"b":["quiet.pixel"],"c":["quiet.pixel"]}}))
            .unwrap(),
        ];
        let found = rank(&evidence);
        assert_eq!(
            short(&found),
            [
                ("TikTok / quiet.pixel", 70, Trust::Confirmed),
                ("GitHub / pixelwanderer", 20, Trust::Found),
            ]
        );
        assert_eq!(
            found[0].breakdown(),
            "Links and bio 30 of 30  ·  Picture 15 of 25  ·  Follows 10 of 10  ·  \
             Tags and mentions 10 of 10  ·  Small and private 5 of 5"
        );
        let reasons: Vec<_> = found[0].signals.iter().flat_map(|s| &s.reasons).collect();
        assert!(reasons.contains(&&"Private, with only 12 followers".to_owned()));
        assert!(
            reasons.contains(&&"Follows TikTok / pixelwanderer and is followed back".to_owned())
        );
        // The same again gives the same.
        assert_eq!(short(&rank(&evidence)), short(&found));
    }

    #[test]
    fn only_a_link_from_a_saved_account_confirms() {
        let main = with_picture(
            profile(
                "twitch",
                "fixture",
                json!({"found_links":[{"url":"https://www.instagram.com/harvested",
                    "source":"https://www.twitch.tv/fixture/about"}]}),
            ),
            1,
        );
        let mut linked = profile("gitlab", "by_stranger", json!({"display_name":"x"}));
        // The search came here from the account of a stranger, and that is no evidence.
        linked["discovery_method"] = json!("linked_profile");
        let rows = vec![
            main,
            linked,
            // Anyone can link to somebody else or copy a picture.
            profile(
                "github",
                "admirer",
                json!({"links":["https://www.twitch.tv/fixture"]}),
            ),
            with_picture(profile("lichess", "copycat", Value::Null), 1),
            // A candidate confirms no other candidate.
            profile(
                "reddit",
                "fixture",
                json!({"links":["https://gitlab.com/by_stranger"]}),
            ),
        ];
        let found = rank(&evidence(vec![account("Twitch", "fixture")], rows));
        assert_eq!(
            short(&found),
            [
                ("Instagram / harvested", 25, Trust::Confirmed),
                ("Lichess / copycat", 25, Trust::Inferred),
                ("GitHub / admirer", 20, Trust::Inferred),
                ("Reddit / fixture", 20, Trust::Found),
            ]
        );
    }

    #[test]
    fn follow_lists_give_only_accounts_with_another_signal() {
        let mut evidence = evidence(vec![account("Instagram", "pixelwanderer")], Vec::new());
        evidence.follows = vec![
            Follows {
                platform: "instagram".into(),
                username: "pixelwanderer".into(),
                following: vec!["friend".into(), "pixelwanderer2".into()],
                followers: vec!["friend".into()],
                ..Follows::default()
            },
            Follows {
                platform: "instagram".into(),
                username: "zoyakhan".into(),
                following: vec!["pixelwanderer".into()],
                ..Follows::default()
            },
        ];
        assert_eq!(
            short(&rank(&evidence)),
            [
                ("Instagram / pixelwanderer2", 22, Trust::Inferred),
                ("Instagram / zoyakhan", 19, Trust::Inferred),
            ]
        );
    }

    #[test]
    fn newly_followed_small_or_private_accounts_are_ranked_leads() {
        let root = tempfile::tempdir().unwrap();
        let lists = |day: &str, following: &[&str]| Follows {
            platform: "instagram".into(),
            username: "fixture".into(),
            fetched_at: format!("2026-01-{day}T00:00:00Z"),
            following: following.iter().map(|name| (*name).to_owned()).collect(),
            flags: [
                ("hush", true, false),
                ("plain", false, false),
                ("star", true, true),
            ]
            .into_iter()
            .map(|(name, private, verified)| (name.to_owned(), Flags { private, verified }))
            .collect(),
            ..Follows::default()
        };
        let first = lists("01", &["old"]);
        let second = lists("02", &["old", "plain", "hush", "star", "tiny", "unknown"]);
        let history = follow_history::record(root.path(), Some(&first), &second).unwrap();
        let rows = vec![profile("instagram", "tiny", json!({"followers":3}))];
        let mut evidence = evidence(vec![account("Instagram", "fixture")], rows);
        evidence.new_follows = new_follows(&second, &history);
        let found = rank(&evidence);
        assert_eq!(
            short(&found),
            [
                ("Instagram / hush", 6, Trust::Inferred),
                ("Instagram / tiny", 4, Trust::Inferred),
                ("Instagram / plain", 2, Trust::Inferred),
            ]
        );
        assert_eq!(
            found[0].signals[0].reasons,
            ["Newly followed by fixture (seen 2026-01-02): private, is not verified"]
        );
    }

    #[test]
    fn saved_pictures_lead_to_accounts_that_no_search_found() {
        let mut evidence = evidence(vec![account("Instagram", "fixture")], Vec::new());
        let named = |platform: &str, name: &str| (platform.to_owned(), name.to_owned());
        evidence.pictures = vec![
            Group {
                accounts: vec![
                    named("instagram", "fixture"),
                    named("instagram", "other"),
                    named("tiktok", "elsewhere"),
                ],
                look: String::new(),
            },
            Group {
                accounts: vec![named("instagram", "a"), named("instagram", "b")],
                look: String::new(),
            },
        ];
        assert_eq!(
            short(&rank(&evidence)),
            [
                ("TikTok / elsewhere", 25, Trust::Inferred),
                ("Instagram / other", 15, Trust::Inferred),
            ]
        );
    }

    #[test]
    fn hidden_and_saved_accounts_are_left_out_and_leads_prove_nothing() {
        let mut hidden = profile("github", "fixture", Value::Null);
        hidden["removed"] = json!(true);
        let lead = profile(
            "gitlab",
            "fixture",
            json!({"links":["https://www.instagram.com/someone"]}),
        );
        let mut members = vec![account("Twitch", "fixture"), Member::alt(&lead, &[])];
        let rows = vec![hidden, lead];
        assert!(rank(&evidence(members.clone(), rows.clone())).is_empty());
        let Member::Account { lead, .. } = &mut members[1] else {
            panic!("not an account");
        };
        assert!(*lead);
        *lead = false;
        assert_eq!(
            short(&rank(&evidence(members, rows))),
            [("Instagram / someone", 25, Trust::Confirmed)]
        );
        assert!(rank(&Evidence::default()).is_empty());
    }

    #[test]
    fn nothing_is_added_until_the_button_is_clicked() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let id = history::add_person(&database, "Zoya Khan").unwrap();
        let person = history::person(&database, id).unwrap().unwrap();
        let members = vec![account("Twitch", "fixture")];
        let rows = vec![profile("github", "fixture", Value::Null)];
        let mut panel = AltsPanel::default();
        panel.run.answer = Some(Ok(rank(&evidence(members.clone(), rows))));
        let ctx = egui::Context::default();
        let mut draw = |members: &[Member], events: Vec<egui::Event>| {
            let mut chosen = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let clicked = panel.show(ui, &database, &person, members, false);
                    if let Some(Next::Add(member)) = clicked {
                        chosen = Some(member);
                    }
                });
            });
            let texts: Vec<_> = output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(text) => {
                        Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
                    }
                    _ => None,
                })
                .collect();
            (chosen, texts)
        };
        // The first pass only measures.
        draw(&members, Vec::new());
        let (chosen, texts) = draw(&members, Vec::new());
        assert_eq!(chosen, None);
        let place = |wanted: &str| {
            let found = texts.iter().find(|(text, _)| text == wanted);
            found.unwrap_or_else(|| panic!("{wanted} in {texts:?}")).1
        };
        for wanted in [
            "Find alt accounts",
            "GitHub / fixture",
            "20 of 100",
            "Found by username",
            "Username 20 of 20",
            "- Same username as fixture",
        ] {
            place(wanted);
        }
        let pos = place("Add as lead").center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut chosen = None;
        for event in [egui::Event::PointerMoved(pos), button(true), button(false)] {
            chosen = chosen.or(draw(&members, vec![event]).0);
        }
        let chosen = chosen.unwrap();
        assert!(matches!(&chosen, Member::Account { lead: true, .. }));
        // Once it is added, it is no longer offered.
        let members = [members, vec![chosen]].concat();
        let (_, texts) = draw(&members, Vec::new());
        assert!(!texts.iter().any(|(text, _)| text == "GitHub / fixture"));
    }
}
