//! Windows' own "save" and "open" boxes, so nobody has to type a file path.

use std::path::{Path, PathBuf};

/// Asks where to save. Windows confirms replacing a file, so an existing one is cleared first.
pub fn save(kind: &str, extension: &str, name: &str) -> Option<Result<PathBuf, String>> {
    #[cfg(windows)]
    {
        let mut path = rfd::FileDialog::new()
            .add_filter(kind, &[extension])
            .set_file_name(file_name(name, extension))
            .save_file()?;
        if path.extension().is_none() {
            path.set_extension(extension);
        }
        if path.exists()
            && let Err(error) = std::fs::remove_file(&path)
        {
            return Some(Err(format!(
                "The old file could not be replaced. Is it open somewhere? ({error})"
            )));
        }
        Some(Ok(path))
    }
    #[cfg(not(windows))]
    {
        let _ = (kind, extension, name);
        None
    }
}

pub fn open(kind: &str, extension: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let dialog = rfd::FileDialog::new();
        if extension == "*" {
            dialog.pick_file()
        } else {
            dialog.add_filter(kind, &[extension]).pick_file()
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (kind, extension);
        None
    }
}

/// Asks for one photo.
pub fn photo() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        rfd::FileDialog::new()
            .add_filter(
                "Photos",
                &[
                    "jpg", "jpeg", "png", "webp", "heic", "heif", "avif", "tif", "tiff",
                ],
            )
            .pick_file()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Asks for a folder, starting at Downloads.
pub fn folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let mut dialog = rfd::FileDialog::new().set_title("Where should they be saved?");
        if let Some(home) = std::env::var_os("USERPROFILE") {
            dialog = dialog.set_directory(Path::new(&home).join("Downloads"));
        }
        dialog.pick_folder()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Asks for a folder, starting at the one that was used last.
pub fn choose_folder(title: &str, last: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let mut dialog = rfd::FileDialog::new().set_title(title);
        if Path::new(last).is_dir() {
            dialog = dialog.set_directory(last);
        }
        dialog.pick_folder()
    }
    #[cfg(not(windows))]
    {
        let _ = (title, last);
        None
    }
}

/// Opens the folder with this file selected.
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer wants the quotes only around the path.
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// A button that puts the chosen file into a path field. Returns true when it changed.
pub fn choose(ui: &mut eframe::egui::Ui, path: &mut String, kind: &str, extension: &str) -> bool {
    if ui.button("Choose file…").clicked()
        && let Some(chosen) = open(kind, extension)
    {
        *path = chosen.to_string_lossy().into_owned();
        return true;
    }
    false
}

/// Opens a saved file the way a double-click would.
pub fn show(path: &Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// A name every Windows version accepts.
fn file_name(name: &str, extension: &str) -> String {
    format!("{}.{extension}", folder_name(name))
}

pub fn folder_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                ' '
            }
        })
        .take(80)
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    clean.trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn suggested_names_are_valid_on_windows() {
        assert_eq!(
            super::file_name("Vidocq - a/b, c:d?", "html"),
            "Vidocq - a b c d.html"
        );
    }
}
