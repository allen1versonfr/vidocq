//! Reads the list of posts that a VSCO profile page carries, and that the page asks for
//! while it is scrolled. It also says whether there is more, so missing photos are noticed.

use reqwest::Url;
use serde_json::Value;

/// Part of the address the page gets its list from.
pub const LIST: &[&str] = &["/medias/profile"];
const STATE: &str = "window.__PRELOADED_STATE__ =";

#[derive(Debug, PartialEq, Eq)]
pub struct Post {
    pub id: String,
    /// The photo, or the still of a video.
    pub photo: Option<String>,
    /// The page of this one post.
    pub link: Option<String>,
    pub video: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    pub posts: Vec<Post>,
    /// Whether the site has more posts than these.
    pub more: bool,
}

/// The first posts, which are written into the page.
pub fn from_page(html: &str) -> Option<Part> {
    let start = html.find(STATE)? + STATE.len();
    // The page writes a script, which knows one more word than JSON does.
    let text = html[start..]
        .split("</script")
        .next()?
        .replace(":undefined", ":null");
    let state: Value = serde_json::Deserializer::from_str(&text)
        .into_iter()
        .next()?
        .ok()?;
    let site = state["medias"]["bySiteId"].as_object()?.values().next()?;
    let posts = site["medias"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let kind = entry["type"].as_str()?;
            let id = entry[kind].as_str()?;
            post(kind, id, &state["entities"][format!("{kind}s")][id])
        })
        .collect();
    Some(Part {
        posts,
        more: has_more(&site["nextCursor"]),
    })
}

/// The next posts, as the site answers its page.
pub fn from_answer(text: &str) -> Option<Part> {
    let answer: Value = serde_json::from_str(text).ok()?;
    let posts = answer["media"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let kind = entry["type"].as_str()?;
            let about = &entry[kind];
            let id = about["_id"].as_str().or(about["id"].as_str())?;
            post(kind, id, about)
        })
        .collect();
    Some(Part {
        posts,
        more: has_more(&answer["next_cursor"]),
    })
}

fn has_more(cursor: &Value) -> bool {
    cursor.as_str().is_some_and(|cursor| !cursor.is_empty())
}

fn post(kind: &str, id: &str, about: &Value) -> Option<Post> {
    // The list can also hold advertisements.
    if !matches!(kind, "image" | "video") {
        return None;
    }
    let either = |one: &str, other: &str| about[one].as_str().or(about[other].as_str());
    let video = kind == "video" || about["is_video"] == true || about["isVideo"] == true;
    Some(Post {
        id: id.to_owned(),
        photo: either("responsive_url", "responsiveUrl").and_then(on_vsco),
        link: about["permalink"].as_str().and_then(on_vsco),
        video,
    })
}

/// A complete address, but only of VSCO itself.
fn on_vsco(url: &str) -> Option<String> {
    let plain = url
        .trim_start_matches("https:")
        .trim_start_matches("http:")
        .trim_start_matches("//");
    // The tests of the photo saver have a made-up site on this computer.
    if cfg!(test) && plain.starts_with("127.0.0.1:") {
        return Some(format!("http://{plain}"));
    }
    let url = Url::parse(&format!("https://{plain}")).ok()?;
    let host = url.host_str()?;
    (host == "vsco.co" || host.ends_with(".vsco.co")).then(|| url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_in_the_page_is_read() {
        let page = r#"<script>window.__PRELOADED_STATE__ = {"nothing":undefined,"medias":{"bySiteId":{"1":{
            "medias":[{"type":"image","image":"a"},{"type":"image","image":"b"},{"type":"ad","ad":"c"}],
            "nextCursor":"more"}}},"entities":{"images":{
            "a":{"responsiveUrl":"im.vsco.co\u002F1\u002Fx\u002Fa\u002F\u00e9.jpg","permalink":"http://vsco.co/fixture/media/a"},
            "b":{"responsiveUrl":"example.org/b.jpg","isVideo":true,"permalink":"javascript:alert(1)"},
            "z":{"responsiveUrl":"im.vsco.co/someone-else.jpg"}},"videos":{}}}</script>"#;
        let part = from_page(page).unwrap();
        assert!(part.more);
        assert_eq!(part.posts.len(), 2);
        let first = &part.posts[0];
        assert_eq!(
            first.photo.as_deref(),
            Some("https://im.vsco.co/1/x/a/%C3%A9.jpg")
        );
        assert_eq!(
            first.link.as_deref(),
            Some("https://vsco.co/fixture/media/a")
        );
        assert!(!first.video);
        assert_eq!(
            part.posts[1],
            Post {
                id: "b".into(),
                photo: None,
                link: None,
                video: true
            }
        );
        assert!(from_page("<title>Nothing</title>").is_none());
    }

    #[test]
    fn the_answers_to_the_page_are_read() {
        let part = from_answer(
            r#"{"media":[{"type":"image","image":{"_id":"a","is_video":false,
                "responsive_url":"im.vsco.co/1/x/a/a.jpg"}},
                {"type":"video","video":{"_id":"b"}}],"next_cursor":""}"#,
        )
        .unwrap();
        assert!(!part.more);
        assert_eq!(part.posts.len(), 2);
        assert!(part.posts[1].video);
        assert!(from_answer("<title>Just a moment...</title>").is_none());
    }
}
