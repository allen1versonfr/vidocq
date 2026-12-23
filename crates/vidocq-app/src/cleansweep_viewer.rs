//! Shows the copies of one CleanSweep set over the whole window: one at a time, or two
//! side by side with the same zoom and position.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use engine::{decode, pil::Img};
use serde_json::Value;

use super::{cleansweep_page as page, dialogs};

/// At most this many screen pixels for one pixel of the photo.
const CLOSEST: f32 = 8.0;
/// Videos are only looked at here, so they need not be larger than a screen.
const VIDEO_SIDE: usize = 1600;

pub fn color_image(img: &Img) -> egui::ColorImage {
    let size = [img.w, img.h];
    if img.c == 1 {
        egui::ColorImage::from_gray(size, &img.d)
    } else {
        egui::ColorImage::from_rgb(size, &img.d)
    }
}

/// The zoom and the point in the middle, as a share of the picture. So two copies show the
/// same spot at the same size, even when one of them is smaller.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
    zoom: f32,
    center: egui::Vec2,
}

const WHOLE: Spot = Spot {
    zoom: 1.0,
    center: egui::Vec2::splat(0.5),
};

impl Spot {
    /// The scale at which the whole picture fits.
    fn fit(area: egui::Vec2, picture: egui::Vec2) -> f32 {
        (area.x / picture.x).min(area.y / picture.y)
    }

    /// Where the picture goes. It never leaves a gap that it could fill.
    fn place(&mut self, area: egui::Rect, picture: egui::Vec2) -> egui::Rect {
        let size = picture * Self::fit(area.size(), picture) * self.zoom;
        for axis in 0..2 {
            let half = area.size()[axis] / 2.0 / size[axis];
            self.center[axis] = if half >= 0.5 {
                0.5
            } else {
                self.center[axis].clamp(half, 1.0 - half)
            };
        }
        egui::Rect::from_min_size(area.center() - self.center * size, size)
    }

    /// Zooms, keeping what is under `at` where it is.
    fn zoom_to(&mut self, zoom: f32, at: egui::Pos2, area: egui::Rect, picture: egui::Vec2) {
        let fit = Self::fit(area.size(), picture);
        let zoom = zoom.clamp(1.0, (CLOSEST / fit).max(1.0));
        let away = at - area.center();
        let under = self.center + away / (picture * fit * self.zoom);
        self.zoom = zoom;
        self.center = under - away / (picture * fit * zoom);
    }
}

/// What the player thread and the screen tell each other.
struct Film {
    playing: bool,
    seek: Option<f64>,
    at: f64,
    length: f64,
    frame: Option<egui::ColorImage>,
    /// Whether its first frame has been read.
    ready: bool,
    closed: bool,
}

/// A video without sound.
struct Player {
    film: Arc<Mutex<Film>>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.film.lock().unwrap().closed = true;
    }
}

impl Player {
    fn start(ctx: &egui::Context, path: PathBuf, failed: mpsc::Sender<Loaded>) -> Self {
        let film = Arc::new(Mutex::new(Film {
            playing: true,
            seek: None,
            at: 0.0,
            length: 0.0,
            frame: None,
            ready: false,
            closed: false,
        }));
        let (shared, ctx) = (Arc::clone(&film), ctx.clone());
        thread::spawn(move || {
            if play(&path, &shared, &ctx).is_none() {
                let _ = failed.send(None);
                ctx.request_repaint();
            }
        });
        Self { film }
    }
}

/// Returns nothing when the video can't be shown at all.
fn play(path: &Path, film: &Mutex<Film>, ctx: &egui::Context) -> Option<()> {
    let mut video = decode::Video::open(path)?;
    let rate = Some(video.rate())
        .filter(|rate| (1.0..=240.0).contains(rate))
        .unwrap_or(30.0);
    film.lock().unwrap().length = video.duration().unwrap_or(0.0);
    let (mut at, mut shown) = (0.0, false);
    let mut due = Instant::now();
    loop {
        let (seek, playing) = {
            let mut film = film.lock().unwrap();
            if film.closed {
                return Some(());
            }
            (film.seek.take(), film.playing)
        };
        if let Some(to) = seek {
            video.seek(to);
            at = to;
            due = Instant::now();
        } else if !playing && shown {
            thread::sleep(Duration::from_millis(30));
            due = Instant::now();
            continue;
        }
        let Some(frame) = video.color() else {
            if !shown {
                return None;
            }
            // The end: stay there, and start over when it is played again.
            let mut film = film.lock().unwrap();
            film.playing = false;
            film.at = film.length;
            ctx.request_repaint();
            continue;
        };
        shown = true;
        let frame = if frame.w.max(frame.h) > VIDEO_SIDE {
            frame.thumbnail(VIDEO_SIDE)
        } else {
            frame
        };
        {
            let mut film = film.lock().unwrap();
            film.frame = Some(color_image(&frame));
            film.ready = true;
            film.at = at;
        }
        ctx.request_repaint();
        at += 1.0 / rate;
        due += Duration::from_secs_f64(1.0 / rate);
        match due.checked_duration_since(Instant::now()) {
            Some(wait) => thread::sleep(wait),
            // A slow computer shows it slower instead of falling further behind.
            None => due = Instant::now(),
        }
    }
}

type Loaded = Option<egui::ColorImage>;

/// One copy on screen.
struct Pane {
    index: usize,
    path: PathBuf,
    loading: Option<mpsc::Receiver<Loaded>>,
    player: Option<Player>,
    texture: Option<egui::TextureHandle>,
}

impl Pane {
    fn open(ctx: &egui::Context, index: usize, file: &Value) -> Self {
        let path = PathBuf::from(page::text(file, "path"));
        let (sender, loading) = mpsc::channel();
        let mut pane = Self {
            index,
            path: path.clone(),
            loading: Some(loading),
            player: None,
            texture: None,
        };
        if file["kind"] == "video" {
            pane.player = Some(Player::start(ctx, path, sender));
        } else {
            let (ctx, side) = (ctx.clone(), ctx.input(|input| input.max_texture_side));
            thread::spawn(move || {
                let picture = decode::picture(&path, side.min(8192));
                let _ = sender.send(picture.as_ref().map(color_image));
                ctx.request_repaint();
            });
        }
        pane
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let mut fresh = None;
        if let Some(loading) = &self.loading {
            match loading.try_recv() {
                Ok(picture) => {
                    fresh = picture;
                    self.loading = None;
                    self.player = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.loading = None,
            }
        }
        if let Some(player) = &self.player {
            fresh = player.film.lock().unwrap().frame.take();
        }
        let Some(picture) = fresh else {
            return;
        };
        match &mut self.texture {
            Some(texture) => texture.set(picture, Default::default()),
            None => {
                self.texture =
                    Some(ctx.load_texture("cleansweep_viewer", picture, Default::default()));
            }
        }
    }
}

pub struct Viewer {
    first: usize,
    second: usize,
    compare: bool,
    spot: Spot,
    /// Where the first copy was drawn, and its size.
    last: Option<(egui::Rect, egui::Vec2)>,
    panes: Vec<Pane>,
    /// Whether two videos still have to be put at the same moment.
    align: bool,
}

/// The next copy along, without the one that is already on the other side.
fn step(from: usize, by: isize, count: usize, taken: Option<usize>) -> usize {
    let next = |at: usize| (at as isize + by).rem_euclid(count as isize) as usize;
    match next(from) {
        to if Some(to) == taken => next(to),
        to => to,
    }
}

impl Viewer {
    pub fn new(first: usize) -> Self {
        Self {
            first,
            second: 0,
            compare: false,
            spot: WHOLE,
            last: None,
            panes: Vec::new(),
            align: false,
        }
    }

    fn toggle_compare(&mut self, files: &[Value], keep: &str) {
        self.compare = !self.compare && files.len() > 1;
        if self.compare {
            // Next to the copy that stays, or to the next one if this is it.
            self.second = files
                .iter()
                .position(|file| page::text(file, "path") == keep)
                .filter(|&kept| kept != self.first)
                .unwrap_or_else(|| step(self.first, 1, files.len(), None));
        }
    }

    fn go(&mut self, by: isize, left: bool, count: usize) {
        if !self.compare {
            self.first = step(self.first, by, count, None);
            self.last = None;
        } else if left {
            self.first = step(self.first, by, count, Some(self.second));
        } else {
            self.second = step(self.second, by, count, Some(self.first));
        }
    }

    /// Returns false when it is closed.
    pub fn show(&mut self, ctx: &egui::Context, files: &[Value], keep: &mut String) -> bool {
        let mut open = !files.is_empty();
        let screen = ctx.screen_rect();
        egui::Area::new("cleansweep_viewer".into())
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                // Photos are judged on a dark background, whatever the rest looks like.
                ui.set_style(egui::Style {
                    visuals: egui::Visuals::dark(),
                    ..(**ui.style()).clone()
                });
                ui.painter()
                    .rect_filled(screen, 0.0, egui::Color32::from_rgb(14, 20, 19));
                // Nothing behind it may be clicked.
                ui.allocate_rect(screen, egui::Sense::click_and_drag());
                let inside = egui::UiBuilder::new().max_rect(screen.shrink(12.0));
                ui.scope_builder(inside, |ui| {
                    if open {
                        self.contents(ctx, ui, files, keep, &mut open);
                    }
                });
            });
        open
    }

    fn contents(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        files: &[Value],
        keep: &mut String,
        open: &mut bool,
    ) {
        let count = files.len();
        self.first = self.first.min(count - 1);
        self.keys(ctx, files, keep, open);
        let wanted = if self.compare {
            vec![self.first, self.second]
        } else {
            vec![self.first]
        };
        if self.panes.iter().map(|pane| pane.index).ne(wanted.clone()) {
            self.align = true;
            let mut old = std::mem::take(&mut self.panes);
            for index in wanted {
                let known = old.iter().position(|pane| pane.index == index);
                self.panes.push(match known {
                    Some(at) => old.swap_remove(at),
                    None => Pane::open(ctx, index, &files[index]),
                });
            }
        }
        for pane in &mut self.panes {
            pane.receive(ctx);
        }
        self.align_films();
        self.bar(ui, files, keep, open);
        let film = self.panes.iter().any(|pane| pane.player.is_some());
        let space = ui.available_size() - egui::vec2(0.0, if film { 80.0 } else { 48.0 });
        let area = egui::Rect::from_min_size(ui.cursor().min, space.max(egui::vec2(50.0, 50.0)));
        let gap = ui.spacing().item_spacing.x;
        let width = (area.width() - gap * (self.panes.len() - 1) as f32) / self.panes.len() as f32;
        let mut turn = None;
        for side in 0..self.panes.len() {
            let left = area.min + egui::vec2((width + gap) * side as f32, 0.0);
            let mut part = egui::Rect::from_min_size(left, egui::vec2(width, area.height()));
            if self.compare {
                let head = egui::Rect::from_min_size(part.min, egui::vec2(width, 30.0));
                part.min.y += 36.0;
                let index = self.panes[side].index;
                let file = &files[index];
                ui.scope_builder(egui::UiBuilder::new().max_rect(head), |ui| {
                    ui.horizontal(|ui| {
                        if count > 2 {
                            if ui.button("Previous").clicked() {
                                turn = Some((-1, side == 0));
                            }
                            if ui.button("Next").clicked() {
                                turn = Some((1, side == 0));
                            }
                        }
                        keep_button(ui, file, keep);
                        ui.add(
                            egui::Label::new(format!("{}. {}", index + 1, page::place(file)))
                                .truncate(),
                        );
                    });
                });
            }
            self.pane(ui, side, part);
        }
        if let Some((by, left)) = turn {
            self.go(by, left, count);
        }
        ui.advance_cursor_after_rect(area);
        if film {
            self.film_bar(ui);
        }
        let mut hint = String::new();
        if self.compare {
            hint += "Zoom and position are the same for both. Arrow keys change the right copy, Shift and arrow keys the left one. ";
        } else if count > 1 {
            hint += "Arrow keys: other copies. C: side by side. ";
        }
        hint += "Scroll to zoom, drag to move, double-click for full size.";
        if film {
            hint += " Space: play or pause.";
        }
        ui.weak(hint + " Esc: close.");
    }

    fn keys(&mut self, ctx: &egui::Context, files: &[Value], keep: &str, open: &mut bool) {
        use egui::Key;
        let pressed = |key| ctx.input(|input| input.key_pressed(key));
        let shift = ctx.input(|input| input.modifiers.shift);
        if pressed(Key::Escape) {
            *open = false;
        }
        if files.len() > 1 {
            if pressed(Key::ArrowLeft) {
                self.go(-1, shift, files.len());
            }
            if pressed(Key::ArrowRight) {
                self.go(1, shift, files.len());
            }
            if pressed(Key::C) {
                self.toggle_compare(files, keep);
            }
        }
        if pressed(Key::Num0) {
            self.spot = WHOLE;
        }
        if pressed(Key::Num1) {
            self.full_size();
        }
        if pressed(Key::Plus) || pressed(Key::Equals) {
            self.zoom_by(1.25);
        }
        if pressed(Key::Minus) {
            self.zoom_by(0.8);
        }
        if pressed(Key::Space) {
            self.play_or_pause();
        }
    }

    fn zoom_by(&mut self, by: f32) {
        if let Some((area, picture)) = self.last {
            let zoom = self.spot.zoom * by;
            self.spot.zoom_to(zoom, area.center(), area, picture);
        }
    }

    /// One pixel of the photo on one pixel of the screen.
    fn full_size(&mut self) {
        if let Some((area, picture)) = self.last {
            let full = 1.0 / Spot::fit(area.size(), picture);
            self.spot.zoom_to(full, area.center(), area, picture);
        }
    }

    /// Starts two videos from the same moment, once both can be shown.
    fn align_films(&mut self) {
        let films: Vec<_> = self
            .panes
            .iter()
            .filter_map(|pane| pane.player.as_ref())
            .map(|player| &player.film)
            .collect();
        if !self.align || films.len() < 2 || films.iter().any(|film| !film.lock().unwrap().ready) {
            return;
        }
        self.align = false;
        // The one that was already open is further along.
        let (at, playing) = films
            .iter()
            .map(|film| {
                let film = film.lock().unwrap();
                (film.at, film.playing)
            })
            .max_by(|one, other| one.0.total_cmp(&other.0))
            .unwrap_or((0.0, true));
        for film in films {
            let mut film = film.lock().unwrap();
            film.seek = Some(at.min((film.length - 0.1).max(0.0)));
            film.playing = playing;
        }
    }

    fn play_or_pause(&self) {
        let players = || self.panes.iter().filter_map(|pane| pane.player.as_ref());
        let playing = players().any(|player| player.film.lock().unwrap().playing);
        let at = players()
            .next()
            .map(|player| player.film.lock().unwrap().at);
        for player in players() {
            let mut film = player.film.lock().unwrap();
            film.playing = !playing;
            if playing && self.compare {
                // Both stop at the same picture.
                film.seek = at.map(|at| at.min((film.length - 0.1).max(0.0)));
            }
            if film.playing && film.length > 0.0 && film.at >= film.length - 0.05 {
                film.seek = Some(0.0);
            }
        }
    }

    fn bar(&mut self, ui: &mut egui::Ui, files: &[Value], keep: &mut String, open: &mut bool) {
        let file = &files[self.first];
        ui.horizontal(|ui| {
            if ui.button("Close").clicked() {
                *open = false;
            }
            if files.len() > 1 {
                let compare = ui.selectable_label(self.compare, "Side by side");
                if compare.clicked() {
                    self.toggle_compare(files, keep);
                }
            }
            if ui.button("-").on_hover_text("Zoom out").clicked() {
                self.zoom_by(0.8);
            }
            if let Some((area, picture)) = self.last {
                let percent = Spot::fit(area.size(), picture) * self.spot.zoom * 100.0;
                ui.label(format!("{percent:.0}%"));
            }
            if ui.button("+").on_hover_text("Zoom in").clicked() {
                self.zoom_by(1.25);
            }
            if ui.button("Whole picture").clicked() {
                self.spot = WHOLE;
            }
            if ui.button("Full size").clicked() {
                self.full_size();
            }
            if !self.compare {
                if files.len() > 1 {
                    if ui.button("Previous").clicked() {
                        self.go(-1, false, files.len());
                    }
                    if ui.button("Next").clicked() {
                        self.go(1, false, files.len());
                    }
                    keep_button(ui, file, keep);
                }
                if ui.button("Open with Windows").clicked() {
                    dialogs::show(Path::new(page::text(file, "path")));
                }
                let place = page::place(file);
                ui.add(
                    egui::Label::new(if files.len() > 1 {
                        format!("{} of {}: {place}", self.first + 1, files.len())
                    } else {
                        place
                    })
                    .truncate(),
                );
            }
        });
    }

    fn pane(&mut self, ui: &mut egui::Ui, side: usize, area: egui::Rect) {
        let pane = &self.panes[side];
        let Some(texture) = &pane.texture else {
            ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(area.height() / 3.0);
                    if pane.loading.is_some() {
                        ui.spinner();
                    } else {
                        ui.label("CleanSweep can't show this file.");
                        if ui.button("Open with Windows").clicked() {
                            dialogs::show(&pane.path);
                        }
                    }
                });
            });
            return;
        };
        let size = texture.size_vec2();
        let answer = ui.interact(
            area,
            ui.id().with(("pane", side)),
            egui::Sense::click_and_drag(),
        );
        // Photos are measured in the pixels of the screen, not in the units of the window.
        let picture = size / ui.ctx().pixels_per_point();
        if side == 0 {
            self.last = Some((area, picture));
        }
        if let Some(at) = answer.hover_pos() {
            let (scroll, pinch) =
                ui.input(|input| (input.smooth_scroll_delta.y, input.zoom_delta()));
            let by = (scroll * 0.004).exp() * pinch;
            if by != 1.0 {
                let zoom = self.spot.zoom * by;
                self.spot.zoom_to(zoom, at, area, picture);
            }
            if answer.double_clicked() {
                if self.spot.zoom > 1.001 {
                    self.spot = WHOLE;
                } else {
                    let full = 1.0 / Spot::fit(area.size(), picture);
                    self.spot.zoom_to(full, at, area, picture);
                }
            }
        }
        let place = self.spot.place(area, picture);
        if answer.dragged() {
            self.spot.center -= answer.drag_delta() / place.size();
        }
        let place = self.spot.place(area, picture);
        let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ui.painter_at(area)
            .image(texture.id(), place, whole, egui::Color32::WHITE);
        if place.width() > area.width() + 1.0 || place.height() > area.height() + 1.0 {
            answer.on_hover_cursor(egui::CursorIcon::Grab);
        }
    }

    /// Two videos side by side play and move together.
    fn film_bar(&mut self, ui: &mut egui::Ui) {
        let players = || self.panes.iter().filter_map(|pane| pane.player.as_ref());
        let Some((playing, at, length)) = players().next().map(|player| {
            let film = player.film.lock().unwrap();
            (film.playing, film.at, film.length)
        }) else {
            return;
        };
        let mut toggle = false;
        let mut to = at;
        ui.horizontal(|ui| {
            toggle = ui.button(if playing { "Pause" } else { "Play" }).clicked();
            if length > 0.0 {
                ui.spacing_mut().slider_width = (ui.available_width() - 250.0).max(80.0);
                let slider = egui::Slider::new(&mut to, 0.0..=length).show_value(false);
                if ui.add(slider).changed() {
                    for player in players() {
                        let mut film = player.film.lock().unwrap();
                        film.seek = Some(to.min(film.length));
                    }
                }
                ui.label(format!("{} of {}", page::clock(at), page::clock(length)));
            }
            ui.weak("No sound here")
                .on_hover_text("Open it with Windows to hear it.");
        });
        if toggle {
            self.play_or_pause();
        }
    }
}

fn keep_button(ui: &mut egui::Ui, file: &Value, keep: &mut String) {
    let path = page::text(file, "path");
    let kept = path == keep;
    let label = if kept { "Keeping this" } else { "Keep this" };
    if ui.selectable_label(kept, label).clicked() {
        *keep = path.to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn zooming_keeps_the_spot_under_the_pointer() {
        let area = egui::Rect::from_min_size(pos2(10.0, 20.0), vec2(400.0, 300.0));
        let picture = vec2(4000.0, 3000.0);
        let mut spot = WHOLE;
        assert_eq!(spot.place(area, picture), area);
        let at = pos2(110.0, 95.0);
        spot.zoom_to(4.0, at, area, picture);
        let place = spot.place(area, picture);
        let under = (at - place.min) / place.size();
        assert!((under - vec2(0.25, 0.25)).length() < 0.001, "{under:?}");
        // It can't be dragged out of sight, or zoomed without end.
        spot.center = vec2(-3.0, 9.0);
        assert!(spot.place(area, picture).contains_rect(area));
        spot.zoom_to(1e9, at, area, picture);
        assert!(spot.zoom <= CLOSEST / 0.1 + 0.001);
        spot.zoom_to(0.0, at, area, picture);
        assert_eq!(spot.zoom, 1.0);
    }

    #[test]
    fn stepping_goes_around_and_never_shows_one_copy_twice() {
        assert_eq!(step(0, -1, 3, None), 2);
        assert_eq!(step(2, 1, 3, None), 0);
        assert_eq!(step(0, 1, 3, Some(1)), 2);
        assert_eq!(step(0, -1, 3, Some(2)), 1);
        assert_eq!(step(0, 1, 2, Some(1)), 0);
    }
}
