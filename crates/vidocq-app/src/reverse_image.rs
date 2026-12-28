//! Asks Yandex Images which pages show a picture, and lists the pictures saved by Vidocq.
//!
//! For an address, Yandex opens the picture by itself. A file from this computer is uploaded
//! first. This is the page that any visitor sees, so it needs no key and no login.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use reqwest::{
    Url,
    blocking::{Client, Response, multipart},
    redirect::Policy,
};
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;

use crate::{app_log, clips, media};

const ADDRESS: &str = "https://yandex.com/images/search";
/// The list was seen with this browser name. Other names were not tried.
pub const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// The form that answers with the number of the picture. "images-apphost/image-download" was
/// tried: it rejects this form and gives no number.
const UPLOAD: &str = "https://yandex.com/images/search?rpt=imageview&format=json&request=%7B%22blocks%22%3A%5B%7B%22block%22%3A%22b-page_type_search-by-image__link%22%7D%5D%7D";
const LARGEST_FILE: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
/// An answer with many pages takes about 450 KB.
const LARGEST: u64 = 4 * 1024 * 1024;
/// The folder for the pictures of "Save old pictures".
const OLD: &str = "_old";
/// The deepest folder with pictures is "_old/site/name".
const DEEPEST: usize = 3;

const CAPTCHA: &str = "Yandex asked to prove you are a person. Try again in a few minutes";
const NOT_OPENED: &str = "Yandex couldn't open a picture at this address. It may be gone, or the site doesn't let Yandex in";
const UNREADABLE: &str = "Yandex gave an answer Vidocq doesn't understand";

/// A page that shows the picture, or one that looks like it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sighting {
    pub title: String,
    pub page_url: String,
    pub domain: String,
    /// Yandex's own small copy of the picture on that page.
    pub thumbnail: Option<String>,
}

/// The address that asks Yandex about the picture at this address.
pub fn search_url(image: &str) -> Result<String, String> {
    let image = image.trim();
    if image.is_empty() {
        return Err("Paste the address of a picture first".into());
    }
    let image = Url::parse(image)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or("That is not the address of a picture on the web. It must start with https:// or http://")?;
    Url::parse_with_params(ADDRESS, [("rpt", "imageview"), ("url", image.as_str())])
        .map(Into::into)
        .map_err(|error| error.to_string())
}

/// Whether this is Yandex itself, such as "yandex.com", "avatars.mds.yandex.net" or
/// "yandex.com.tr", but not "yandex.example.org".
fn is_yandex(host: &str) -> bool {
    let mut labels = host.rsplit('.');
    labels.next();
    match labels.next() {
        Some("yandex") => true,
        Some("com" | "co") => labels.next() == Some("yandex"),
        _ => false,
    }
}

fn sighting(title: &str, page: &str, thumbnail: Option<&str>) -> Option<Sighting> {
    let page = Url::parse(page.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))?;
    let domain = page
        .host_str()
        .filter(|host| !is_yandex(host))?
        .trim_start_matches("www.")
        .to_owned();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    // Yandex leaves out the "https:" of its own pictures.
    let base = Url::parse(ADDRESS).expect("a fixed address");
    Some(Sighting {
        title: if title.is_empty() {
            domain.clone()
        } else {
            title
        },
        page_url: page.into(),
        domain,
        thumbnail: thumbnail
            .filter(|link| !link.trim().is_empty())
            .and_then(|link| base.join(link.trim()).ok())
            .filter(|link| link.scheme() == "https")
            .map(Into::into),
    })
}

/// The first value with this name, however deep it is.
fn find<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    match value {
        Value::Object(fields) => fields
            .get(name)
            .or_else(|| fields.values().find_map(|inner| find(inner, name))),
        Value::Array(list) => list.iter().find_map(|inner| find(inner, name)),
        _ => None,
    }
}

/// The data that the page keeps for its own scripts.
fn page_data(document: &Html) -> Option<Value> {
    let holders = Selector::parse("[data-state]").unwrap();
    document
        .select(&holders)
        .filter_map(|holder| holder.attr("data-state"))
        .filter(|data| data.contains("cbirSites"))
        .find_map(|data| serde_json::from_str(data).ok())
}

/// An item of the list on the page.
fn shown(item: ElementRef) -> Option<Sighting> {
    let link = Selector::parse(".CbirSites-ItemTitle a[href]").unwrap();
    let picture = Selector::parse(".CbirSites-ItemThumb img[src]").unwrap();
    let link = item.select(&link).next()?;
    let thumbnail = item.select(&picture).next();
    sighting(
        &link.text().collect::<String>(),
        link.attr("href")?,
        thumbnail.and_then(|picture| picture.attr("src")),
    )
}

/// An item of the list in the data.
fn listed(site: &Value) -> Option<Sighting> {
    sighting(
        site["title"].as_str().unwrap_or_default(),
        site["url"].as_str()?,
        site["thumb"]["url"].as_str(),
    )
}

/// The pages that Yandex names, each once. The page itself shows only the first four. The
/// data in it has the whole list, which the "Sites" button of Yandex opens.
pub fn parse(html: &str) -> Vec<Sighting> {
    let document = Html::parse_document(html);
    let items = Selector::parse(".CbirSites-Item").unwrap();
    let data = page_data(&document);
    let sites = data
        .as_ref()
        .and_then(|data| find(data, "cbirSites")?["sites"].as_array());
    let mut seen = HashSet::new();
    document
        .select(&items)
        .filter_map(shown)
        .chain(sites.into_iter().flatten().filter_map(listed))
        .filter(|sighting| seen.insert(sighting.page_url.clone()))
        .collect()
}

fn is_captcha(text: &str) -> bool {
    ["showcaptcha", "checkcaptcha", "CheckboxCaptcha"]
        .iter()
        .any(|sign| text.contains(sign))
}

/// Tells "no pages" apart from answers that say nothing about the picture.
fn read(html: &str) -> Result<Vec<Sighting>, String> {
    let sightings = parse(html);
    if !sightings.is_empty() {
        return Ok(sightings);
    }
    let Some(data) = page_data(&Html::parse_document(html)) else {
        let problem = if is_captcha(html) {
            CAPTCHA
        } else {
            UNREADABLE
        };
        return Err(problem.into());
    };
    // Yandex gives every picture it could open a number. Without one it says "No matching
    // results" too, although it never saw the picture.
    match find(&data, "cbirPreview") {
        Some(preview) if preview["cbirId"].is_string() => Ok(sightings),
        Some(_) => Err(NOT_OPENED.into()),
        None => Err(UNREADABLE.into()),
    }
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(BROWSER)
        .timeout(TIMEOUT)
        .https_only(true)
        .redirect(Policy::custom(|attempt| {
            let inside = attempt.url().host_str().is_some_and(is_yandex);
            if inside && attempt.previous().len() <= 5 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|error| error.to_string())
}

fn unsent(error: reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "Yandex took too long to answer"
    } else {
        "Yandex could not be reached"
    }
}

/// Loads the answer page. Problems never hold the address, because they go to the log.
fn fetch(address: &str) -> Result<String, String> {
    body(client()?.get(address).send().map_err(unsent)?)
}

/// The text of an answer, unless Yandex refused or it is too large.
fn body(response: Response) -> Result<String, String> {
    if is_captcha(response.url().path()) {
        return Err(CAPTCHA.into());
    }
    match response.status().as_u16() {
        200 => {}
        429 | 503 | 504 => return Err("Yandex is too busy right now. Try again later".into()),
        code => return Err(format!("Yandex answered with error {code}")),
    }
    let mut page = Vec::new();
    response
        .take(LARGEST + 1)
        .read_to_end(&mut page)
        .map_err(|_| "Yandex's answer was cut off")?;
    if page.len() as u64 > LARGEST {
        return Err("Yandex's answer is larger than 4 MB".into());
    }
    Ok(String::from_utf8_lossy(&page).into_owned())
}

/// The file as it is, if it is a picture that can be sent.
pub fn picture(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(LARGEST_FILE + 1).read_to_end(&mut bytes))
        .map_err(|_| "The file could not be read")?;
    if bytes.len() as u64 > LARGEST_FILE {
        return Err("The picture is larger than 8 MB".into());
    }
    use image::ImageFormat::{Gif, Jpeg, Png, WebP};
    match image::guess_format(&bytes) {
        Ok(Jpeg | Png | Gif | WebP) => Ok(bytes),
        _ => Err("Choose a JPEG, PNG, GIF or WebP picture".into()),
    }
}

/// The question about an uploaded picture, from what Yandex answered to the upload.
fn uploaded(answer: &str) -> Result<String, String> {
    let answer: Value = serde_json::from_str(answer).map_err(|_| {
        if is_captcha(answer) {
            CAPTCHA
        } else {
            UNREADABLE
        }
    })?;
    let id = find(&answer, "cbirId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or(UNREADABLE)?;
    Url::parse_with_params(ADDRESS, [("rpt", "imageview"), ("cbir_id", id)])
        .map(Into::into)
        .map_err(|error| error.to_string())
}

/// Sends the file to Yandex and returns the question about it.
fn upload(path: &Path) -> Result<String, String> {
    // The name of the file stays here.
    let part = multipart::Part::bytes(picture(path)?).file_name("picture");
    let form = multipart::Form::new().part("upfile", part);
    let response = client()?
        .post(UPLOAD)
        .multipart(form)
        .send()
        .map_err(unsent)?;
    uploaded(&body(response)?)
}

fn ask(address: Result<String, String>) -> Result<Vec<Sighting>, String> {
    let result = address
        .and_then(|address| fetch(&address))
        .and_then(|html| read(&html));
    // The log must not name the picture or the pages.
    app_log::note(match &result {
        Ok(sightings) => format!("Reverse image search: {} pages", sightings.len()),
        Err(problem) => format!("Reverse image search ended: {problem}"),
    });
    result
}

/// Uploads the file and waits for the pages. For use away from the window.
pub fn ask_file(path: &Path) -> Result<Vec<Sighting>, String> {
    ask(upload(path))
}

/// Dropping it leaves the search alone. Its answer is then thrown away.
pub struct Run {
    pub answer: mpsc::Receiver<Result<Vec<Sighting>, String>>,
}

/// Asks in the background. `address` comes from `search_url`.
pub fn start(address: String, repaint: impl Fn() + Send + 'static) -> Run {
    background(move || Ok(address), repaint)
}

/// Like `start`, for a file on this computer.
pub fn start_file(path: PathBuf, repaint: impl Fn() + Send + 'static) -> Run {
    background(move || upload(&path), repaint)
}

fn background(
    address: impl FnOnce() -> Result<String, String> + Send + 'static,
    repaint: impl Fn() + Send + 'static,
) -> Run {
    let (sender, answer) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(ask(address()));
        repaint();
    });
    Run { answer }
}

/// A picture that Vidocq saved, with the address it came from.
#[derive(Debug, PartialEq, Eq)]
pub struct SavedPicture {
    /// Such as "github / fixture / profile.png".
    pub label: String,
    pub image_url: String,
}

/// All saved pictures that came from an address on the web. Frames from videos have none.
pub fn saved(root: &Path) -> Vec<SavedPicture> {
    let mut found = Vec::new();
    collect(root, &mut Vec::new(), &mut found);
    found.sort_by_cached_key(|picture| picture.label.to_lowercase());
    found
}

/// `place` has the names of the folders that lead here.
fn collect(folder: &Path, place: &mut Vec<String>, found: &mut Vec<SavedPicture>) {
    found.extend(in_folder(folder, place));
    if place.len() == DEEPEST {
        return;
    }
    // A folder that can't be opened must not hide the others.
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            place.push(entry.file_name().to_string_lossy().into_owned());
            collect(&entry.path(), place, found);
            place.pop();
        }
    }
}

/// The pictures in the manifest of this folder. A profile picture has a manifest of its own.
/// Old pictures and clips share a list.
fn in_folder(folder: &Path, place: &[String]) -> Vec<SavedPicture> {
    let Ok(text) = std::fs::read(folder.join(media::MANIFEST)) else {
        return Vec::new();
    };
    let entries = match serde_json::from_slice(&text) {
        Ok(Value::Array(entries)) => entries,
        Ok(entry @ Value::Object(_)) => vec![entry],
        _ => {
            app_log::note("The details of some saved pictures are damaged");
            return Vec::new();
        }
    };
    let details: Vec<Value> = clips::read_list(folder, clips::CLIPS);
    let titles: HashMap<&str, &str> = details
        .iter()
        .filter_map(|clip| Some((clip["slug"].as_str()?, clip["title"].as_str()?)))
        .filter(|(_, title)| !title.is_empty())
        .collect();
    let (owner, old) = match place {
        [first, rest @ ..] if first == OLD => (rest, " (old)"),
        _ => (place, ""),
    };
    let picture = |entry: &Value| {
        let text = |key: &str| entry[key].as_str().filter(|text| !text.is_empty());
        let image_url = text("image_url").filter(|url| search_url(url).is_ok())?;
        let file = text("file").filter(|file| folder.join(file).is_file())?;
        let owner = |key: &str, index: usize| {
            let name = text(key).or(owner.get(index).map(String::as_str));
            name.unwrap_or("unknown").to_owned()
        };
        let name = text("slug").and_then(|slug| titles.get(slug).copied());
        Some(SavedPicture {
            label: format!(
                "{} / {} / {}{old}",
                owner("platform", 0),
                owner("username", 1),
                name.unwrap_or(file)
            ),
            image_url: image_url.to_owned(),
        })
    };
    entries.iter().filter_map(picture).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const RESULTS: &str = include_str!("../fixtures/yandex-results.html");

    /// A page with this data, the way Yandex packs it.
    fn page(data: &Value) -> String {
        let data = data
            .to_string()
            .replace('&', "&amp;")
            .replace('"', "&quot;");
        format!(r#"<html><body><div class="Root" data-state="{data}"></div></body></html>"#)
    }

    fn item(title: &str, link: &str) -> String {
        format!(
            r#"<li class="CbirSites-Item"><div class="CbirSites-ItemTitle"><a href="{link}">{title}</a></div></li>"#
        )
    }

    #[test]
    fn the_address_of_the_picture_is_packed_into_the_question() {
        assert_eq!(
            search_url(" https://example.org/a%20b.jpg?x=1&y=2#z ").unwrap(),
            "https://yandex.com/images/search?rpt=imageview&url=https%3A%2F%2Fexample.org%2Fa%2520b.jpg%3Fx%3D1%26y%3D2%23z"
        );
        assert!(search_url("http://example.org/a.jpg").is_ok());
        for image in [
            "",
            "  ",
            "a.jpg",
            "example.org/a.jpg",
            "file:///C:/a.jpg",
            "data:image/png;base64,AAAA",
            "ftp://example.org/a.jpg",
            "https://",
        ] {
            assert!(search_url(image).is_err(), "{image}");
        }
    }

    #[test]
    fn a_real_answer_is_read_with_the_pages_that_yandex_does_not_show() {
        let sightings = read(RESULTS).unwrap();
        // Two are on the page and in the data, the third is only in the data.
        assert_eq!(sightings.len(), 3);
        assert_eq!(
            sightings[1],
            Sighting {
                title: "Великие картины эпохи возрождения".into(),
                page_url: "https://logoslab.ru/library/velikie-kartiny-epohi-vozrozhdenija.html?utm_medium=organic&utm_source=yandexsmartcamera".into(),
                domain: "logoslab.ru".into(),
                thumbnail: Some("https://avatars.mds.yandex.net/i?id=3dccf2565248d12c18d42b014e33777489d04e58-12588376-images-thumbs&n=13&w=296&h=180".into()),
            }
        );
        assert_eq!(sightings[2].domain, "tr.pinterest.com");
    }

    #[test]
    fn the_list_on_the_page_is_enough() {
        let html = format!("<ul>{}</ul>", item(" Two \n words ", "http://a.example/"));
        let sightings = read(&html).unwrap();
        assert_eq!(sightings[0].title, "Two words");
        assert_eq!(sightings[0].thumbnail, None);
    }

    #[test]
    fn pages_are_listed_once_and_only_when_they_are_on_the_web_outside_yandex() {
        let html = [
            item("One", "https://www.example.org/one?a=1&amp;b=2"),
            item("Again", "https://www.example.org/one?a=1&amp;b=2"),
            item("", "https://example.org/two"),
            item("Yandex", "https://yandex.com/images/search?text=a"),
            item("Yandex", "https://market.yandex.com.tr/a"),
            item("Script", "javascript:alert(1)"),
            item("Short", "/images/search"),
            r#"<li class="CbirSites-Item">No link</li>"#.into(),
        ]
        .concat();
        let found: Vec<_> = parse(&html)
            .into_iter()
            .map(|sighting| (sighting.title, sighting.page_url, sighting.domain))
            .collect();
        let expected = [
            ("One", "https://www.example.org/one?a=1&b=2", "example.org"),
            ("example.org", "https://example.org/two", "example.org"),
        ];
        assert_eq!(
            found,
            expected.map(|(title, page, domain)| (title.into(), page.into(), domain.into()))
        );
    }

    #[test]
    fn only_yandex_itself_counts_as_yandex() {
        for host in [
            "yandex.com",
            "yandex.ru",
            "yandex.com.tr",
            "avatars.mds.yandex.net",
        ] {
            assert!(is_yandex(host), "{host}");
        }
        for host in ["example.org", "yandex.example.org", "notyandex.com", "com"] {
            assert!(!is_yandex(host), "{host}");
        }
    }

    #[test]
    fn no_pages_is_told_apart_from_a_picture_that_yandex_could_not_open() {
        let answer = |preview: Value| {
            page(&json!({"initialState": {"cbirPreview": preview, "cbirSites": {"sites": []}}}))
        };
        let opened = answer(json!({"cbirId": "1/a", "isCbirEmpty": false}));
        assert_eq!(read(&opened), Ok(Vec::new()));
        // A dead address, then one that Yandex isn't let in to.
        for preview in [
            json!({"isCbirEmpty": true}),
            json!({"imageExpired": true, "isCbirEmpty": false}),
        ] {
            assert_eq!(read(&answer(preview)), Err(NOT_OPENED.into()));
        }
    }

    #[test]
    fn a_question_about_being_a_person_and_strange_pages_are_not_called_empty() {
        let captcha = r#"<html><title>Are you not a robot?</title><form method="POST"
            action="/checkcaptcha?key=a" id="checkbox-captcha-form"></form></html>"#;
        assert_eq!(read(captcha), Err(CAPTCHA.into()));
        assert!(is_captcha("/showcaptcha"));
        for html in ["", "<html>Hello</html>", r#"<p data-state="cbirSites{">"#] {
            assert_eq!(read(html), Err(UNREADABLE.into()), "{html}");
        }
        // A page in the results may be about captchas.
        let html = item("How showcaptcha works", "https://example.org/showcaptcha");
        assert_eq!(read(&html).unwrap().len(), 1);
    }

    #[test]
    fn only_pictures_are_uploaded() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.jpg");
        assert!(picture(&file).is_err());
        std::fs::write(&file, "secret notes").unwrap();
        assert!(picture(&file).is_err());
        std::fs::write(&file, b"\x89PNG\r\n\x1a\nrest").unwrap();
        assert!(picture(&file).is_ok());
        std::fs::File::create(&file)
            .unwrap()
            .set_len(LARGEST_FILE + 1)
            .unwrap();
        assert_eq!(
            picture(&file),
            Err("The picture is larger than 8 MB".into())
        );
    }

    #[test]
    fn the_answer_to_an_upload_becomes_a_question() {
        assert_eq!(
            uploaded(r#"{"blocks":[{"params":{"cbirId":"12/a_b"}}]}"#).unwrap(),
            "https://yandex.com/images/search?rpt=imageview&cbir_id=12%2Fa_b"
        );
        for answer in ["{}", r#"{"cbirId":""}"#, "<html>"] {
            assert_eq!(uploaded(answer), Err(UNREADABLE.into()), "{answer}");
        }
        assert_eq!(uploaded("<a href=/showcaptcha>"), Err(CAPTCHA.into()));
    }

    #[test]
    #[ignore = "uploads a public painting to the real Yandex"]
    fn live_yandex_takes_an_uploaded_painting() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("painting.png");
        // A drawn picture: only the upload and the reading of the answer are checked.
        image::RgbImage::from_fn(200, 200, |x, y| image::Rgb([x as u8, y as u8, 90]))
            .save(&file)
            .unwrap();
        let found = fetch(&upload(&file).unwrap()).and_then(|html| read(&html));
        println!("{:?}", found.as_ref().map(Vec::len));
        assert!(found.is_ok());
    }

    #[test]
    fn saved_pictures_of_every_kind_are_listed() {
        let root = tempfile::tempdir().unwrap();
        let save = |place: &str, name: &str, content: &Value| {
            let folder = root.path().join(place);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(name), content.to_string()).unwrap();
            for file in ["a.png", "b.png"] {
                std::fs::write(folder.join(file), "picture").unwrap();
            }
        };
        let entry =
            |file: &str| json!({"file": file, "image_url": format!("https://example.org/{file}")});
        let mut profile = entry("a.png");
        profile["platform"] = json!("GitHub");
        profile["username"] = json!("fixture");
        save("github/fixture", "manifest.json", &profile);
        // One entry is odd and one picture is gone. The rest of the list still counts.
        let old = json!([entry("a.png"), 7, entry("gone.png"), {"file": "b.png"}]);
        save("_old/github/fixture", "manifest.json", &old);
        let (mut first, mut second) = (entry("a.png"), entry("b.png"));
        first["slug"] = json!("One");
        second["slug"] = json!("Two");
        save(
            "twitch/fixture/clips",
            "manifest.json",
            &json!([first, second]),
        );
        let details = json!([{"slug": "One", "title": "First clip"}, {"slug": "Two", "title": ""}]);
        save("twitch/fixture/clips", "clips.json", &details);
        // Frames from videos have no address of their own.
        save(
            "_video",
            "manifest.json",
            &json!([{"file": "a.png", "video_url": "https://example.org/"}]),
        );
        save("x/damaged", "manifest.json", &json!("damaged"));

        let pictures = saved(root.path());
        let labels: Vec<_> = pictures.iter().map(|one| one.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "GitHub / fixture / a.png",
                "github / fixture / a.png (old)",
                "twitch / fixture / b.png",
                "twitch / fixture / First clip",
            ]
        );
        assert_eq!(pictures[0].image_url, "https://example.org/a.png");
        assert!(saved(&root.path().join("nothing")).is_empty());
    }

    #[test]
    #[ignore = "asks the real Yandex about a public painting"]
    fn live_yandex_finds_pages_with_a_public_painting() {
        let ask = |image: &str| fetch(&search_url(image).unwrap()).and_then(|html| read(&html));
        let files = "https://upload.wikimedia.org/wikipedia/commons/6/6a";
        let found = ask(&format!("{files}/Mona_Lisa.jpg")).unwrap();
        println!("{} pages, first {:?}", found.len(), found[0]);
        assert!(found.len() > 4);
        thread::sleep(Duration::from_secs(3));
        assert_eq!(
            ask(&format!("{files}/No_such_file.jpg")),
            Err(NOT_OPENED.into())
        );
    }
}
