//! The "Email" page: is an address a throwaway one? Nothing is sent anywhere.

use std::{collections::HashSet, io::Read, sync::LazyLock};

use eframe::egui;

use crate::lookup;

static THROWAWAY: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let mut list = String::new();
    flate2::read::GzDecoder::new(&include_bytes!("../data/throwaway_email.txt.gz")[..])
        .read_to_string(&mut list)
        .expect("bundled list of throwaway email providers");
    list.lines().map(str::to_owned).collect()
});

#[derive(Debug, PartialEq)]
struct Email {
    /// The part before the @, without a "+shop" style ending.
    name: String,
    domain: String,
    throwaway: bool,
}

fn read(input: &str) -> Result<Email, String> {
    let input = input.trim();
    let input = input.strip_prefix("mailto:").unwrap_or(input);
    let Some((name, domain)) = input.rsplit_once('@') else {
        return Err("An email address needs an @ in it, like alex@example.com.".into());
    };
    let domain = domain.to_ascii_lowercase();
    let good_name = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&byte));
    let good_domain = domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if !good_name || !good_domain {
        return Err(
            "This doesn't look like an email address. Check it for typing mistakes.".into(),
        );
    }
    // Providers also hand out addresses below their own name, such as you@x.provider.com.
    let throwaway = domain
        .match_indices('.')
        .map(|(dot, _)| &domain[dot + 1..])
        .chain([domain.as_str()])
        .any(|part| THROWAWAY.contains(part));
    let name = name.split('+').next().unwrap_or_default().to_owned();
    Ok(Email {
        name,
        domain,
        throwaway,
    })
}

#[derive(Default)]
pub struct EmailPage {
    input: String,
    /// The address as typed, and what it says.
    answer: Option<(String, Result<Email, String>)>,
}

impl EmailPage {
    /// Checks an address that was found elsewhere.
    pub fn open(&mut self, address: String) {
        self.input = address;
        self.check();
    }

    fn check(&mut self) {
        let typed = self.input.trim().to_owned();
        let answer = read(&typed);
        self.answer = Some((typed, answer));
    }

    /// Returns a username the user wants to search for.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        ui.heading("Is this a throwaway email?");
        ui.label("Some websites give out email addresses that stop working after a few minutes. Vidocq knows thousands of them.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("For example: alex@example.com")
                .font(egui::TextStyle::Heading)
                .desired_width(420.0),
        );
        let mut go = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let button = egui::Button::new(egui::RichText::new("Check it").size(17.0))
            .min_size(egui::vec2(130.0, 36.0));
        go |= ui.add(button).clicked();
        if go {
            self.check();
        }
        ui.weak("This happens on your computer. Nobody gets an email.");
        let (typed, answer) = self.answer.as_ref()?;
        ui.separator();
        let email = match answer {
            Ok(email) => email,
            Err(problem) => {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                return None;
            }
        };
        ui.heading(typed);
        if email.throwaway {
            ui.colored_label(
                super::caution_color(ui),
                format!("Throwaway. {} gives out temporary addresses.", email.domain),
            );
            ui.label("Whoever used it probably didn't want to be reached later.");
        } else {
            ui.label(format!(
                "{} is not on the list of throwaway email websites.",
                email.domain
            ));
            ui.label("That doesn't prove the address is real or who owns it.");
        }
        ui.add_space(6.0);
        let mut wanted = None;
        ui.horizontal_wrapped(|ui| {
            if !email.name.is_empty()
                && ui
                    .button(format!("Search for the username \"{}\"", email.name))
                    .on_hover_text(
                        "People often use the same name on websites. It can also be somebody else.",
                    )
                    .clicked()
            {
                wanted = Some(email.name.clone());
            }
            if ui.button("Search Google for it").clicked() {
                lookup::web_search(ui, std::slice::from_ref(typed));
            }
        });
        wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throwaway_providers_are_recognized() {
        for address in [
            "a@mailinator.com",
            "a@MAILINATOR.com",
            "a@inbox.mailinator.com",
        ] {
            assert!(read(address).unwrap().throwaway, "{address}");
        }
        for address in [
            "a@gmail.com",
            "a@example.com",
            "a@notmailinator.com.example",
        ] {
            assert!(!read(address).unwrap().throwaway, "{address}");
        }
    }

    #[test]
    fn addresses_are_read_and_mistakes_are_named() {
        let email = read(" mailto:alex.smith+shop@Example.com ").unwrap();
        assert_eq!(email.name, "alex.smith");
        assert_eq!(email.domain, "example.com");
        for wrong in [
            "",
            "alex",
            "alex@",
            "@example.com",
            "a b@example.com",
            "a@example",
            "a@-x.com",
            "a..b@example.com",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
