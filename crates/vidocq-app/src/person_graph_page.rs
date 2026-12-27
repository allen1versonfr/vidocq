//! The "Person graph" page: the accounts found for one person and what links them, as a
//! picture, whom they follow in common and faces in saved pictures.

use std::{collections::BTreeSet, f32::consts::TAU, sync::Arc};

use eframe::egui;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    close_circle::{self, Circle},
    face_match::{Faces, Profile},
    follows,
    history::{self, Person},
    investigation::account_key,
    leads::{self, Sign},
    media,
    people::{self, Member},
    results, sites,
};

/// Between two rings, and at least between two accounts, before the picture is flattened.
const GAP: f32 = 150.0;
/// Windows are wide and labels are flat, so the rings are too. Labels still never overlap.
const FLATTEN: f32 = 0.5;
const LABEL_WIDTH: f32 = 138.0;

const PICK: &str = "Pick a person to see their graph.";
const NOBODY: &str = "Nobody is saved yet. Add a person on the People page first.";
const NOT_CHECKED: &str =
    "This person has no checked search yet. Check them on the People page first.";
const NO_ACCOUNTS: &str = "The last check of this person has no accounts to show.";
const NO_LINKS: &str = "No links between these accounts yet.";
const NO_LISTS: &str = "No follow lists are saved for these accounts. Save them on the Following & \
                        followers page (Instagram and TikTok), for at least two accounts on the \
                        same site.";
const NONE_SHARED: &str = "Nobody is followed by two of these accounts. It takes saved lists of at \
                           least two accounts on the same site.";

struct Node {
    /// Such as "GitHub / name".
    label: String,
    username: String,
    /// Saved as an account of this person, not only found by the search.
    in_person: bool,
    /// Everything it has in common with the other accounts, drawn as a line or not.
    clues: Vec<String>,
}

/// Places in the list of nodes, and what connects the two.
struct Edge {
    from: usize,
    to: usize,
    why: String,
    /// Both accounts link to each other.
    strong: bool,
}

#[derive(Default)]
struct Graph {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    /// The nodes on each ring, from the middle outwards.
    rings: Vec<Vec<usize>>,
}

fn folded(account: &Value) -> (String, String) {
    let (platform, username) = account_key(account);
    (platform, username.to_lowercase())
}

fn graph(rows: &[Value], members: &[Member]) -> Graph {
    let saved: Vec<_> = members
        .iter()
        .filter_map(|member| match member {
            Member::Account {
                platform,
                username,
                lead: false,
                ..
            } => Some(folded(&json!({"platform":platform,"username":username}))),
            _ => None,
        })
        .collect();
    let mut shown: Vec<(bool, &Value)> = rows
        .iter()
        .filter(|row| row["removed"] != true)
        .map(|row| (saved.contains(&folded(&row["profile"])), row))
        .collect();
    shown.sort_by_key(|(in_person, _)| !in_person);

    let rows: Vec<Value> = shown.iter().map(|(_, row)| (*row).clone()).collect();
    let ties = leads::ties(&rows);
    let nodes: Vec<_> = shown
        .iter()
        .enumerate()
        .map(|(index, (in_person, row))| {
            let platform = row["profile"]["platform"].as_str().unwrap_or_default();
            let username = row["profile"]["username"].as_str().unwrap_or_default();
            Node {
                label: format!("{} / {username}", sites::title(platform)),
                username: sites::short_name(platform, username).to_owned(),
                in_person: *in_person,
                clues: ties.clues(index),
            }
        })
        .collect();

    let mut edges = Vec::new();
    // The person's accounts and the starts of the tree are innermost, accounts without
    // any link outermost.
    let mut order: Vec<_> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| {
            (
                if node.in_person { 0 } else { usize::MAX },
                usize::MAX,
                index,
            )
        })
        .collect();
    let mut above: Vec<usize> = Vec::new();
    for (place, step) in ties.tree(&rows).into_iter().enumerate() {
        above.truncate(step.depth);
        if let Some(&to) = above.last() {
            // Only these two, because a sign counts for an account and not for one link.
            let pair = [rows[step.row].clone(), rows[to].clone()];
            edges.push(Edge {
                from: step.row,
                to,
                why: step.why,
                strong: leads::ties(&pair).sign(0) == Sign::Strong,
            });
        }
        above.push(step.row);
        let ring = order[step.row].0.min(step.depth);
        order[step.row] = (ring, place, step.row);
    }
    order.sort_unstable();
    let mut rings: Vec<Vec<usize>> = Vec::new();
    for mut group in order.chunk_by(|a, b| a.0 == b.0) {
        // Accounts without a link fill up the last ring, but not the one of the person.
        if group[0].0 == usize::MAX && rings.len() > 1 {
            let last = rings.len() - 1;
            let room = 6 * (last + 1) - rings[last].len();
            let (now, later) = group.split_at(room.min(group.len()));
            rings[last].extend(now.iter().map(|(.., index)| *index));
            group = later;
        }
        while !group.is_empty() {
            let room = 6 * (rings.len() + 1);
            let (now, later) = group.split_at(room.min(group.len()));
            rings.push(now.iter().map(|(.., index)| *index).collect());
            group = later;
        }
    }
    Graph {
        nodes,
        edges,
        rings,
    }
}

/// Points spread evenly on a circle, the first one at the right.
fn positions(count: usize, center: (f32, f32), radius: f32) -> Vec<(f32, f32)> {
    (0..count)
        .map(|index| {
            let (sin, cos) = (TAU * index as f32 / count as f32).sin_cos();
            (center.0 + radius * cos, center.1 + radius * sin)
        })
        .collect()
}

impl Graph {
    /// Where each node goes, in the order of the nodes.
    fn places(&self, center: (f32, f32)) -> Vec<(f32, f32)> {
        let mut places = vec![center; self.nodes.len()];
        for (ring, nodes) in self.rings.iter().enumerate() {
            let points = positions(nodes.len(), (0.0, 0.0), GAP * (ring + 1) as f32);
            // Each ring is turned a bit further, so that few accounts don't form one row.
            let (sin, cos) = (0.7 * ring as f32).sin_cos();
            for (&node, (x, y)) in nodes.iter().zip(points) {
                places[node] = (
                    center.0 + x * cos - y * sin,
                    center.1 + (x * sin + y * cos) * FLATTEN,
                );
            }
        }
        places
    }
}

/// A slightly bent line, so that a link between opposite accounts misses the name in the middle.
fn curve(from: egui::Pos2, to: egui::Pos2) -> Vec<egui::Pos2> {
    let bend = from + (to - from) / 2.0 + (to - from).rot90() * 0.25;
    (0..=16)
        .map(|step| {
            let t = step as f32 / 16.0;
            from.lerp(bend, t).lerp(bend.lerp(to, t), t)
        })
        .collect()
}

fn near(line: &[egui::Pos2], pointer: egui::Pos2) -> bool {
    line.windows(2).any(|part| {
        let along = part[1] - part[0];
        let t = (pointer - part[0]).dot(along) / along.length_sq().max(f32::EPSILON);
        (part[0] + along * t.clamp(0.0, 1.0)).distance(pointer) < 6.0
    })
}

fn one_line(ui: &egui::Ui, text: &str, width: f32, color: egui::Color32) -> Arc<egui::Galley> {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}

/// Text on a patch of background, so that lines don't run through it.
fn show_text(ui: &egui::Ui, painter: &egui::Painter, place: egui::Rect, text: Arc<egui::Galley>) {
    painter.rect_filled(place.expand(1.0), 2.0, ui.visuals().panel_fill);
    painter.galley(place.min, text, ui.visuals().text_color());
}

/// The found accounts and the saved ones, each once. Leads are not counted as theirs.
fn accounts(rows: &[Value], members: &[Member]) -> BTreeSet<(String, String)> {
    let (leads, saved): (Vec<_>, Vec<_>) = members
        .iter()
        .filter_map(|member| match member {
            Member::Account {
                platform,
                username,
                lead,
                ..
            } => Some((
                *lead,
                folded(&json!({"platform":platform,"username":username})),
            )),
            _ => None,
        })
        .partition(|(lead, _)| *lead);
    rows.iter()
        .filter(|row| row["removed"] != true)
        .map(|row| folded(&row["profile"]))
        .filter(|found| !leads.iter().any(|(_, lead)| lead == found))
        .chain(saved.into_iter().map(|(_, account)| account))
        .collect()
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Picture,
    Circle,
    Faces,
}

/// Returns the username to search for, when one was clicked.
fn show_circle(ui: &mut egui::Ui, circle: &Circle) -> Option<String> {
    if circle.read.is_empty() {
        ui.label(NO_LISTS);
        return None;
    }
    ui.weak(format!("Lists read: {}", circle.read.join(", ")));
    if circle.incomplete {
        ui.colored_label(
            crate::caution_color(ui),
            "A list is incomplete, so some accounts may be missing or ranked too low.",
        );
    }
    if circle.shared.is_empty() {
        ui.label(NONE_SHARED);
        return None;
    }
    ui.label(
        "Accounts that two or more of these accounts follow, the most followed first. They may \
         be close to this person. Leads, not proof.",
    );
    ui.weak("Click a name to search for it on other sites.");
    let mut clicked = None;
    let height = ui.text_style_height(&egui::TextStyle::Body);
    egui::ScrollArea::both()
        .id_salt("close_circle")
        .auto_shrink([false, false])
        .show_rows(ui, height, circle.shared.len(), |ui, rows| {
            // One line each, as the rows must all have the same height.
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            for shared in &circle.shared[rows] {
                let line = format!(
                    "@{} - followed by {}: {}",
                    shared.name,
                    shared.followed_by.len(),
                    shared.followed_by.join(", ")
                );
                if ui.link(line).clicked() {
                    clicked = Some(shared.name.clone());
                }
            }
        });
    clicked
}

/// What is on screen about one person.
struct View {
    name: String,
    checked: String,
    graph: Graph,
    circle: Circle,
    faces: Option<Faces>,
    tab: Tab,
    selected: Option<usize>,
    /// A big picture starts at its middle.
    centered: bool,
}

impl View {
    fn read(database: &Connection, person: &Person) -> Result<Self, String> {
        let members = people::members(person)?;
        let searches =
            history::person_searches(database, person.id).map_err(|error| error.to_string())?;
        let (id, checked) = searches.into_iter().next().ok_or(NOT_CHECKED)?;
        let (rows, _) = results::saved(database, id)?.ok_or(NOT_CHECKED)?;
        let graph = graph(&rows, &members);
        if graph.nodes.is_empty() {
            return Err(NO_ACCOUNTS.into());
        }
        let accounts = accounts(&rows, &members);
        let circle = follows::root()
            .map_or_else(Circle::default, |root| close_circle::find(&root, &accounts));
        let faces = media::root().map(|root| {
            let mut profiles = std::collections::BTreeMap::new();
            for row in &rows {
                let profile = &row["profile"];
                if row["removed"] == true || !accounts.contains(&folded(profile)) {
                    continue;
                }
                if let (Some(site), Some(name)) =
                    (profile["platform"].as_str(), profile["username"].as_str())
                {
                    profiles.insert(
                        media::folder(&root, site, name),
                        profile["picture"]["small"].as_str().map(str::to_owned),
                    );
                }
            }
            for member in &members {
                if let Member::Account {
                    platform,
                    username,
                    lead: false,
                    ..
                } = member
                {
                    profiles
                        .entry(media::folder(&root, platform, username))
                        .or_default();
                }
            }
            Faces::new(
                profiles
                    .into_iter()
                    .map(|(folder, small)| Profile { folder, small })
                    .collect(),
                root,
            )
        });
        Ok(Self {
            name: person.name.clone(),
            checked,
            graph,
            circle,
            faces,
            tab: Tab::default(),
            selected: None,
            centered: false,
        })
    }

    fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        ui.weak(format!("Accounts checked {}", self.checked));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Picture, "Picture");
            let label = format!("Close circle ({})", self.circle.shared.len());
            ui.selectable_value(&mut self.tab, Tab::Circle, label);
            ui.selectable_value(&mut self.tab, Tab::Faces, "Faces");
        });
        if self.tab == Tab::Faces {
            if let Some(faces) = &mut self.faces {
                faces.show(ui);
            } else {
                ui.label("Vidocq has no data folder on this computer.");
            }
            return None;
        }
        if self.tab == Tab::Circle {
            return show_circle(ui, &self.circle);
        }
        if self.graph.edges.is_empty() {
            ui.label(NO_LINKS);
        }
        // The rest of the height is for the details below the picture.
        let view = egui::vec2(
            ui.available_width(),
            (ui.available_height() - 130.0).max(220.0),
        );
        egui::ScrollArea::both()
            .id_salt("person_graph")
            .max_height(view.y)
            .auto_shrink([false, false])
            .show(ui, |ui| self.draw(ui, view - egui::vec2(16.0, 16.0)));
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("person_graph_details")
            .auto_shrink([false, true])
            .show(ui, |ui| self.details(ui))
            .inner
    }

    fn draw(&mut self, ui: &mut egui::Ui, view: egui::Vec2) {
        let graph = &self.graph;
        let reach = 2.0 * GAP * graph.rings.len() as f32;
        let size = view.max(egui::vec2(
            reach + LABEL_WIDTH + 20.0,
            reach * FLATTEN + 70.0,
        ));
        let (area, painter) = ui.allocate_painter(size, egui::Sense::hover());
        let center = area.rect.center();
        if !self.centered {
            self.centered = true;
            ui.scroll_to_rect_animation(
                egui::Rect::from_center_size(center, egui::Vec2::ZERO),
                Some(egui::Align::Center),
                egui::style::ScrollAnimation::none(),
            );
        }
        let places: Vec<_> = graph
            .places(center.into())
            .into_iter()
            .map(egui::Pos2::from)
            .collect();
        let below = |place: egui::Pos2, text: &egui::Galley| {
            egui::Align2::CENTER_TOP.anchor_size(place + egui::vec2(0.0, 14.0), text.size())
        };

        let mut focus = self.selected;
        let mut labels = Vec::new();
        for (index, node) in graph.nodes.iter().enumerate() {
            let text = one_line(ui, &node.label, LABEL_WIDTH, ui.visuals().text_color());
            let label = below(places[index], &text);
            let dot = egui::Rect::from_center_size(places[index], egui::Vec2::splat(22.0));
            let response = ui.interact(dot.union(label), area.id.with(index), egui::Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &node.label)
            });
            if response.clicked() {
                self.selected = Some(index);
            }
            if response.hovered() || response.has_focus() {
                focus = Some(index);
            }
            response.on_hover_text(&node.label);
            labels.push((label, text));
        }

        let quiet = ui.visuals().weak_text_color();
        let accent = ui.visuals().hyperlink_color;
        let name = one_line(
            ui,
            &self.name,
            LABEL_WIDTH,
            ui.visuals().strong_text_color(),
        );
        let name_place = below(center, &name);
        let dots = places
            .iter()
            .map(|place| egui::Rect::from_center_size(*place, egui::Vec2::splat(16.0)));
        let mut taken: Vec<_> = labels.iter().map(|(label, _)| *label).chain(dots).collect();
        taken.push(name_place.union(egui::Rect::from_center_size(
            center,
            egui::Vec2::splat(20.0),
        )));
        let mut reasons = Vec::new();
        let mut pointed = None;
        let focused = |edge: &Edge| focus.is_some_and(|node| node == edge.from || node == edge.to);
        let mut edges: Vec<_> = graph.edges.iter().collect();
        edges.sort_by_key(|edge| !focused(edge));
        for edge in edges {
            let line = curve(places[edge.from], places[edge.to]);
            let focused = focused(edge);
            let stroke = egui::Stroke::new(1.5_f32, if focused { accent } else { quiet });
            if area.hover_pos().is_some_and(|pointer| near(&line, pointer)) {
                pointed = Some(edge);
            }
            // A long reason is drawn only for the account that is looked at.
            let width = if focused { 260.0 } else { f32::INFINITY };
            let text = one_line(ui, &edge.why, width, stroke.color);
            // Nearest to its own account first. Without a free place the reason is still
            // shown when the line is pointed at and below the picture.
            let place = line[4..14]
                .iter()
                .map(|point| egui::Align2::CENTER_CENTER.anchor_size(*point, text.size()))
                .find(|place| !taken.iter().any(|other| other.intersects(*place)));
            if let Some(place) = place.filter(|_| focused || text.size().x <= 240.0) {
                taken.push(place);
                reasons.push((place, text));
            }
            if edge.strong {
                painter.add(egui::Shape::line(line, stroke));
            } else {
                painter.extend(egui::Shape::dashed_line(&line, stroke, 5.0, 4.0));
            }
        }
        for (place, text) in reasons {
            show_text(ui, &painter, place, text);
        }
        for (index, (label, text)) in labels.into_iter().enumerate() {
            let in_person = graph.nodes[index].in_person;
            let (radius, color) = if in_person {
                (8.0, accent)
            } else {
                (5.0, quiet)
            };
            painter.circle_filled(places[index], radius, color);
            if self.selected == Some(index) || focus == Some(index) {
                let ring = egui::Stroke::new(2.0_f32, ui.visuals().strong_text_color());
                painter.circle_stroke(places[index], radius + 3.0, ring);
            }
            show_text(ui, &painter, label, text);
        }
        painter.circle_filled(center, 10.0, ui.visuals().strong_text_color());
        show_text(ui, &painter, name_place, name);
        if let Some(edge) = pointed {
            let [from, to] = [edge.from, edge.to].map(|node| &graph.nodes[node].label);
            area.on_hover_text_at_pointer(format!("{from} and {to}\n{}", edge.why));
        }
    }

    /// Everything about the selected account. Returns its username when it should be searched.
    fn details(&self, ui: &mut egui::Ui) -> Option<String> {
        let Some(node) = self.selected.map(|index| &self.graph.nodes[index]) else {
            ui.label(
                "Click an account to see everything that links it to the others. The picture \
                 shows only the closest links.",
            );
            ui.weak(
                "Big dots are accounts you saved for this person, small ones were only found. A \
                 full line means that both accounts link to each other, a dashed one is a weaker \
                 hint.",
            );
            return None;
        };
        let mut search = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong(&node.label);
            search = ui.button("Search this username").clicked();
        });
        if node.in_person {
            ui.weak("You saved this account for this person.");
        }
        if node.clues.is_empty() {
            ui.label("Nothing links this account to the others here.");
        }
        for clue in &node.clues {
            ui.label(clue);
        }
        search.then(|| node.username.clone())
    }
}

/// What was read from the history.
struct Loaded {
    people: Vec<Person>,
    /// Nothing until a person is picked, or what to say instead of the picture.
    view: Option<Result<View, String>>,
}

impl Loaded {
    fn read(database: &Connection, wanted: Option<i64>) -> Result<Self, String> {
        let people = history::people(database).map_err(|error| error.to_string())?;
        let view = people
            .iter()
            .find(|person| Some(person.id) == wanted)
            .map(|person| View::read(database, person));
        Ok(Self { people, view })
    }
}

#[derive(Default)]
pub struct PersonGraphPage {
    wanted: Option<i64>,
    /// Read again whenever the page is opened, because other pages change it.
    loaded: Option<Result<Loaded, String>>,
}

impl PersonGraphPage {
    /// Forgets the picture while another page is open.
    pub fn poll(&mut self, open: bool) {
        if !open {
            self.loaded = None;
        }
    }

    /// History was replaced: the picked person is somebody else in the new one.
    pub fn detach(&mut self) {
        *self = Self::default();
    }

    /// Returns the username to search for, when that was clicked.
    pub fn show(&mut self, ui: &mut egui::Ui, database: Option<&Connection>) -> Option<String> {
        ui.heading("Person graph");
        ui.label(
            "Leads, not proof. Lines show why two accounts may belong together, never who owns \
             them.",
        );
        let Some(database) = database else {
            ui.label("Your history could not be opened, so there are no people to show.");
            return None;
        };
        let loaded = self
            .loaded
            .get_or_insert_with(|| Loaded::read(database, self.wanted));
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, &*problem);
                return None;
            }
        };
        if loaded.people.is_empty() {
            ui.label(NOBODY);
            return None;
        }
        let mut wanted = self.wanted;
        let picked = loaded
            .people
            .iter()
            .find(|person| Some(person.id) == wanted)
            .map_or("Pick a person", |person| &person.name);
        ui.horizontal(|ui| {
            ui.label("Person");
            egui::ComboBox::from_id_salt("graph_person")
                .width(280.0)
                .selected_text(picked)
                .show_ui(ui, |ui| {
                    for person in &loaded.people {
                        ui.push_id(person.id, |ui| {
                            ui.selectable_value(&mut wanted, Some(person.id), &person.name);
                        });
                    }
                });
        });
        let clicked = match &mut loaded.view {
            Some(Ok(view)) => view.show(ui),
            Some(Err(problem)) => {
                ui.label(&*problem);
                None
            }
            None => {
                ui.label(PICK);
                None
            }
        };
        if wanted != self.wanted {
            self.wanted = wanted;
            self.loaded = None;
            ui.ctx().request_repaint();
        }
        clicked
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn row(platform: &str, username: &str, links: &[&str]) -> Value {
        json!({"profile":{"platform":platform,"username":username,
            "url":format!("https://example.invalid/{platform}/{username}"),
            "details":{"links":links}}})
    }

    fn member(platform: &str, username: &str) -> Member {
        Member::Account {
            platform: platform.into(),
            username: username.into(),
            url: String::new(),
            engine: "native".into(),
            lead: false,
        }
    }

    fn linked() -> Vec<Value> {
        vec![
            row("github", "one", &["https://gitlab.com/two"]),
            row("gitlab", "two", &["https://github.com/one"]),
            row("lichess", "three", &["https://github.com/one"]),
            row("reddit", "alone", &[]),
        ]
    }

    #[test]
    fn linked_accounts_get_a_line_with_its_reason() {
        let graph = graph(&linked(), &[]);
        let edges: Vec<_> = graph
            .edges
            .iter()
            .map(|edge| {
                let [from, to] = [edge.from, edge.to].map(|node| graph.nodes[node].label.as_str());
                (from, to, edge.why.as_str(), edge.strong)
            })
            .collect();
        assert_eq!(
            edges,
            [
                (
                    "GitLab / two",
                    "GitHub / one",
                    "Linked from GitHub / one  ·  Links to GitHub / one",
                    true
                ),
                // Its only line is weak, although the other end has a strong one.
                (
                    "Lichess / three",
                    "GitHub / one",
                    "Links to GitHub / one",
                    false
                ),
            ]
        );
        assert_eq!(graph.nodes[0].clues.len(), 3);
        assert_eq!(graph.rings, [vec![0], vec![1, 2, 3]]);
    }

    #[test]
    fn hidden_accounts_are_left_out() {
        let mut rows = linked();
        rows[0]["removed"] = json!(true);
        let graph = graph(&rows, &[]);
        let labels: Vec<_> = graph.nodes.iter().map(|node| node.label.as_str()).collect();
        assert_eq!(
            labels,
            ["GitLab / two", "Lichess / three", "Reddit / alone"]
        );
        // Both still link to the same place, but nothing names the hidden account.
        assert_eq!(graph.edges.len(), 1);
        assert_eq!(graph.edges[0].why, "Same link as GitLab / two");
        assert_eq!(graph.nodes[0].clues, ["Same link as Lichess / three"]);
    }

    #[test]
    fn accounts_of_the_person_are_marked_in_any_capitals() {
        let members = [
            member("GITLAB", "Two"),
            member("GitHub", "someone_else"),
            Member::Name {
                name: "alone".into(),
            },
        ];
        let graph = graph(&linked(), &members);
        let marked: Vec<_> = graph.nodes.iter().map(|node| node.in_person).collect();
        assert_eq!(marked, [true, false, false, false]);
        assert_eq!(graph.nodes[0].label, "GitLab / two");
        assert!(graph.rings[0].contains(&0));
    }

    #[test]
    fn every_account_is_drawn_and_the_persons_own_come_first() {
        let rows: Vec<_> = (0..300)
            .map(|index| row("some forum", &format!("name{index}"), &[]))
            .collect();
        let graph = graph(&rows, &[member("Some Forum", "name299")]);
        assert_eq!(graph.nodes.len(), 300);
        assert_eq!(graph.nodes[0].username, "name299");
        assert_eq!(graph.nodes[1].username, "name0");
        assert_eq!(graph.nodes[299].username, "name298");

        // Everybody has a place, and no two are too close for their labels.
        let mut places = graph.places((0.0, 0.0));
        places.push((0.0, 0.0));
        for (index, a) in places.iter().enumerate() {
            for b in &places[index + 1..] {
                let (across, down) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
                assert!(across >= LABEL_WIDTH || down > 29.0, "{a:?} {b:?}");
                assert!(across > 80.0 || down > 45.0, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn the_circle_counts_found_and_saved_accounts_but_no_leads() {
        let mut rows = linked();
        rows[0]["removed"] = json!(true);
        let mut lead = member("Reddit", "alone");
        if let Member::Account { lead, .. } = &mut lead {
            *lead = true;
        }
        let members = [lead, member("Instagram", "Saved"), member("GitLab", "two")];
        let found: Vec<_> = accounts(&rows, &members)
            .into_iter()
            .map(|(platform, username)| format!("{platform}/{username}"))
            .collect();
        assert_eq!(found, ["gitlab/two", "instagram/saved", "lichess/three"]);
    }

    #[test]
    fn no_accounts_give_an_empty_graph() {
        let graph = graph(&[], &[member("GitHub", "one")]);
        assert!(graph.nodes.is_empty() && graph.edges.is_empty() && graph.rings.is_empty());
    }

    #[test]
    fn points_are_spread_evenly_on_the_circle() {
        assert!(positions(0, (0.0, 0.0), 10.0).is_empty());
        let points = positions(5, (100.0, 50.0), 20.0);
        assert_eq!(points[0], (120.0, 50.0));
        let distance = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).hypot(a.1 - b.1);
        let side = distance(points[0], points[1]);
        for index in 0..5 {
            assert!((distance(points[index], (100.0, 50.0)) - 20.0).abs() < 0.001);
            assert!((distance(points[index], points[(index + 1) % 5]) - side).abs() < 0.001);
        }
    }

    /// Draws the page once. Returns the username to search and every text with its place.
    fn draw(
        page: &mut PersonGraphPage,
        ctx: &egui::Context,
        database: &Connection,
        events: Vec<egui::Event>,
    ) -> (Option<String>, HashMap<String, egui::Rect>) {
        let mut clicked = None;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 900.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                clicked = clicked.take().or(page.show(ui, Some(database)));
            });
        });
        let texts = output.shapes.into_iter().filter_map(|shape| {
            let egui::Shape::Text(text) = shape.shape else {
                return None;
            };
            Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
        });
        (clicked, texts.collect())
    }

    fn click(
        page: &mut PersonGraphPage,
        ctx: &egui::Context,
        database: &Connection,
        wanted: &str,
    ) -> Option<String> {
        let (_, texts) = draw(page, ctx, database, Vec::new());
        let pos = texts[wanted].center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut clicked = None;
        for event in [egui::Event::PointerMoved(pos), button(true), button(false)] {
            clicked = clicked.or(draw(page, ctx, database, vec![event]).0);
        }
        clicked
    }

    #[test]
    fn the_page_goes_from_a_person_to_a_search_for_one_account() {
        let folder = tempfile::tempdir().unwrap();
        let database = history::open(&folder.path().join("history.sqlite")).unwrap();
        let ctx = egui::Context::default();
        let mut page = PersonGraphPage::default();
        let says = |page: &mut PersonGraphPage, wanted: &str| {
            draw(page, &ctx, &database, Vec::new());
            let (_, texts) = draw(page, &ctx, &database, Vec::new());
            assert!(texts.contains_key(wanted), "{wanted}: {texts:?}");
        };
        says(&mut page, NOBODY);
        let person = history::add_person(&database, "Fixture Person").unwrap();
        page.poll(false);
        says(&mut page, PICK);
        page.wanted = Some(person);
        page.poll(false);
        says(&mut page, NOT_CHECKED);

        let search = history::save(&database, "one", &json!(linked()).to_string(), "[]").unwrap();
        history::set_person(&database, search, Some(person)).unwrap();
        page.poll(false);
        says(&mut page, "GitLab / two");
        assert_eq!(click(&mut page, &ctx, &database, "Faces"), None);
        if media::root().is_some() {
            says(&mut page, "Scan pictures");
        }
        assert_eq!(click(&mut page, &ctx, &database, "Close circle (0)"), None);
        says(&mut page, NO_LISTS);
        assert_eq!(click(&mut page, &ctx, &database, "Picture"), None);
        assert_eq!(click(&mut page, &ctx, &database, "GitLab / two"), None);
        says(&mut page, "Links to GitHub / one");
        assert_eq!(
            click(&mut page, &ctx, &database, "Search this username").as_deref(),
            Some("two")
        );
    }
}
