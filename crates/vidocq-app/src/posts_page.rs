//! The "Instagram, TikTok" page: saves the posts or the story highlights of one profile, or
//! the posts of others that tag it.

use std::path::PathBuf;

use eframe::egui;
use reqwest::Url;
use vidocq_core::normalize_username;

use super::{
    dialogs, highlights, photos,
    posts::{self, Site},
    results::{self, SavedPhotos, Saving},
    sites,
};

/// The site and username in what was typed: a link, or a name on the chosen site.
pub fn read(input: &str, chosen: Site) -> Result<(Site, String), String> {
    let input = input.trim();
    let is_link = input.contains('/');
    let (site, name) = if is_link {
        let link = match input.split_once("://") {
            Some(_) => input.to_owned(),
            None => format!("https://{input}"),
        };
        let account = Url::parse(&link)
            .ok()
            .and_then(|url| sites::recognize(&url))
            .and_then(|(site, name)| {
                let known = [Site::Instagram, Site::TikTok];
                let known = known.into_iter().find(|known| known.name() == site.name);
                known.map(|known| (known, name))
            });
        account.ok_or("That is not a link to an Instagram or TikTok profile. Type just the username, or paste the link to the profile.")?
    } else {
        (chosen, normalize_username(input).to_owned())
    };
    if name.is_empty() {
        return Err("Type a username first.".into());
    }
    let listed = sites::find(site.name()).expect("both sites are in the site list");
    if name.contains(char::is_whitespace) || !listed.valid(&name) {
        return Err(format!(
            "That doesn't look like a username on {}. Check the spelling.",
            site.name()
        ));
    }
    Ok((site, name))
}

const NO_HIGHLIGHTS: &str = "TikTok doesn't show highlights, so only Instagram ones can be saved.";
const NO_TAGGED: &str = "TikTok has no tagged list.";

/// What to save of a profile.
#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    Posts,
    /// Posts of others that tag the profile.
    Tagged,
    Highlights,
}

/// The page that is opened to save posts.
fn address(site: Site, name: &str, tagged: bool) -> String {
    match site {
        Site::Instagram if tagged => format!("https://www.instagram.com/{name}/tagged/"),
        Site::Instagram => format!("https://www.instagram.com/{name}/"),
        Site::TikTok => format!("https://www.tiktok.com/@{name}"),
    }
}

pub struct PostsPage {
    input: String,
    site: Site,
    problem: String,
    saving: Option<Saving>,
    /// How saving ended.
    saved: String,
    missed: Option<SavedPhotos>,
    /// Where the browser remembers that the user is signed in.
    logins: Option<PathBuf>,
}

impl PostsPage {
    pub fn new(logins: Option<PathBuf>) -> Self {
        Self {
            input: String::new(),
            site: Site::Instagram,
            problem: String::new(),
            saving: None,
            saved: String::new(),
            missed: None,
            logins,
        }
    }

    pub fn busy(&self) -> bool {
        self.saving.is_some()
    }

    fn start(&mut self, ctx: &egui::Context, what: What) {
        self.problem.clear();
        let (site, name) = match read(&self.input, self.site) {
            Ok(found) => found,
            Err(problem) => {
                self.problem = problem;
                return;
            }
        };
        self.site = site;
        if what == What::Highlights && site != Site::Instagram {
            self.problem = NO_HIGHLIGHTS.into();
            return;
        }
        let tagged = what == What::Tagged;
        if tagged && site != Site::Instagram {
            self.problem = NO_TAGGED.into();
            return;
        }
        let Some(logins) = self.logins.clone() else {
            self.problem = "Vidocq has no folder on this computer to work in.".into();
            return;
        };
        let Some(folder) = dialogs::folder() else {
            return;
        };
        let title = posts::title(site, &name, tagged);
        let folder = folder.join(dialogs::folder_name(&title));
        let page = address(site, &name, tagged);
        let repaint = ctx.clone();
        let owner = name.clone();
        let run = photos::run(
            move || repaint.request_repaint(),
            move |cancel, enough, tell| match what {
                What::Posts | What::Tagged => posts::save(
                    site, &name, &page, tagged, &folder, &logins, cancel, enough, tell,
                ),
                What::Highlights => highlights::save(&name, &folder, &logins, cancel, enough, tell),
            },
        );
        self.saved.clear();
        self.saving = Some(match what {
            What::Posts => Saving::new(run, "posts", owner),
            What::Tagged => Saving::new(run, "tagged posts", owner),
            What::Highlights => Saving::new(run, "photos", owner),
        });
    }

    /// `taken` says that the page for followers uses the browser right now. Both share its
    /// login, and it can't be open twice.
    pub fn show(&mut self, ui: &mut egui::Ui, taken: bool) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.contents(ui, taken));
    }

    fn contents(&mut self, ui: &mut egui::Ui, taken: bool) {
        ui.heading("Save someone's Instagram or TikTok posts");
        ui.label("Pick the website, type the username, and choose a folder.");
        let ready = self.saving.is_none() && !taken;
        ui.horizontal(|ui| {
            for site in [Site::Instagram, Site::TikTok] {
                let name = egui::RichText::new(site.name()).size(17.0);
                ui.selectable_value(&mut self.site, site, name);
            }
        });
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("Username, or a link to the profile")
                .font(egui::TextStyle::Heading)
                .desired_width(420.0),
        );
        let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if ready {
            let button = |name: &str| {
                egui::Button::new(egui::RichText::new(name).size(17.0))
                    .min_size(egui::vec2(150.0, 36.0))
            };
            let instagram = self.site == Site::Instagram;
            let mut what = enter.then_some(What::Posts);
            ui.horizontal(|ui| {
                if ui.add(button("Save all posts")).clicked() {
                    what = Some(What::Posts);
                }
                let tagged = ui
                    .add_enabled(instagram, button("Save tagged posts"))
                    .on_hover_text("Saves photos and videos that other people posted and tagged this person in.");
                if tagged.clicked() {
                    what = Some(What::Tagged);
                }
                let highlights = ui
                    .add_enabled(instagram, button("Save highlights"))
                    .on_hover_text("Saves the photos in the story highlights, the round pictures at the top of a profile. They often stay when the posts are deleted.");
                if highlights.clicked() {
                    what = Some(What::Highlights);
                }
            });
            if !instagram {
                ui.weak(NO_TAGGED);
                ui.weak(NO_HIGHLIGHTS);
            }
            if let Some(what) = what {
                self.start(ui.ctx(), what);
            }
        }
        if taken {
            ui.label("Vidocq is still reading who follows whom. Wait until that is done.");
        }
        if !self.problem.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.problem);
        }
        if !self.saved.is_empty() {
            ui.strong(&self.saved);
        }
        results::show_saving(ui, &mut self.saving, &mut self.missed, &mut self.saved);
        ui.add_space(8.0);
        ui.colored_label(
            super::caution_color(ui),
            "Instagram and TikTok don't like this. They can lock or ban the account you log in with.",
        );
        ui.add_space(8.0);
        ui.label("1. A browser window opens. The first time, log in there with your own account. Vidocq never reads your password.");
        ui.label("2. Leave the window open. It scrolls by itself, which can take a long time for big profiles.");
        ui.label("3. Do it again later to get only the new posts.");
        ui.label("4. Save highlights makes a folder for each highlight. Instagram can show the owner that your account looked at it.");
        ui.label("5. Save tagged posts makes a folder of its own, with a name that ends in \"tagged\". The file manifest.json in it says who posted what.");
        ui.weak("Posts of private accounts are not saved, tagged ones neither, and their highlights only when the site shows them to the account you log in with. Stories that are not in a highlight are not saved. The posts belong to the person who made them, so ask before you share them.");
        self.show_logout(ui, taken);
    }

    fn show_logout(&mut self, ui: &mut egui::Ui, taken: bool) {
        let Some(logins) = self.logins.as_ref().filter(|folder| folder.exists()) else {
            return;
        };
        ui.add_space(12.0);
        let button = egui::Button::new("Log out of both");
        let help =
            "Deletes the logins that this window remembers. Your normal browser stays as it is.";
        if ui
            .add_enabled(self.saving.is_none() && !taken, button)
            .on_hover_text(help)
            .clicked()
        {
            self.saved.clear();
            match std::fs::remove_dir_all(logins) {
                Ok(()) => self.saved = "You are logged out of both.".into(),
                // The browser lets go of its files a little later.
                Err(_) => {
                    self.problem =
                        "The browser is still closing. Wait a few seconds and press it again."
                            .into();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_posts_have_a_page_of_their_own() {
        let page = |site, tagged| address(site, "nasa", tagged);
        assert_eq!(
            page(Site::Instagram, true),
            "https://www.instagram.com/nasa/tagged/"
        );
        assert_eq!(
            page(Site::Instagram, false),
            "https://www.instagram.com/nasa/"
        );
        assert_eq!(page(Site::TikTok, false), "https://www.tiktok.com/@nasa");
    }

    #[test]
    fn names_and_links_are_read() {
        let found = |site, name: &str| Ok((site, name.to_owned()));
        let read = |input| read(input, Site::Instagram);
        assert_eq!(read(" @nasa "), found(Site::Instagram, "nasa"));
        assert_eq!(
            read("https://www.instagram.com/nasa/"),
            found(Site::Instagram, "nasa")
        );
        assert_eq!(read("tiktok.com/@nasa"), found(Site::TikTok, "nasa"));
        for wrong in [
            "",
            "two words",
            "https://github.com/nasa",
            "https://www.instagram.com/p/DhTF1cXBg-z/",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
