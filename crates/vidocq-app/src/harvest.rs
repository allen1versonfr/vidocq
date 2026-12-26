//! Collects the links that an account holder writes on other pages of a matched profile: the
//! panels and video descriptions of Twitch, the chat commands of StreamElements, and the About
//! page and video descriptions of YouTube.

use std::io::Read;

use reqwest::{
    Url,
    blocking::{Client, RequestBuilder},
    header::CONTENT_TYPE,
};
use serde_json::{Value, json};
use vidocq_core::FoundLink;

use crate::{
    app_log, clips,
    leads::written,
    profile_details::{link, plain_text},
    sites::Site,
};

/// A YouTube page takes about 1.5 MB.
const LARGEST_ANSWER: u64 = 8 * 1024 * 1024;

const TWITCH_QUESTION: &str = "query($login: String!) { user(login: $login) { \
    channel { socialMedias { url } } \
    panels { ... on DefaultPanel { linkURL description } } \
    videos(first: 100) { edges { node { id description } } } } }";

/// Asks the other pages of a matched profile. A page that can't be read is left out and noted.
pub fn collect(
    client: &Client,
    site: &Site,
    username: &str,
    account_id: Option<&str>,
) -> Vec<FoundLink> {
    let load = |what: &str, request: RequestBuilder| {
        load(request)
            .inspect_err(|why| app_log::note(format!("Links: {what} could not be read. {why}")))
            .ok()
    };
    let profile = site.profile(username);
    let mut found = Vec::new();
    match site.name.as_str() {
        "Twitch" => {
            let question = json!({"query":TWITCH_QUESTION,"variables":{"login":username}});
            let request = client
                .post(clips::ADDRESS)
                .header("Client-Id", clips::CLIENT_ID)
                .header(CONTENT_TYPE, "application/json")
                .body(question.to_string());
            if let Some(answer) = load("Twitch panels", request) {
                twitch(&mut found, &format!("{profile}/about"), &answer);
            }
        }
        "StreamElements" => {
            let Some(id) = account_id else {
                return found;
            };
            let address =
                format!("https://api.streamelements.com/kappa/v2/bot/commands/{id}/public");
            if let Some(answer) = load("StreamElements commands", client.get(address)) {
                let page = format!("https://streamelements.com/{username}/commands");
                commands(&mut found, &page, &answer);
            }
        }
        "YouTube" => {
            let page = format!("{profile}/about");
            let Some(html) = load("YouTube About page", client.get(&page)) else {
                return found;
            };
            if let Some(channel) = youtube_about(&mut found, &page, &html) {
                let feed = client
                    .get("https://www.youtube.com/feeds/videos.xml")
                    .query(&[("channel_id", channel)]);
                if let Some(feed) = load("YouTube video descriptions", feed) {
                    youtube_videos(&mut found, &feed);
                }
            }
        }
        _ => {}
    }
    found
}

fn load(request: RequestBuilder) -> Result<String, String> {
    // The address in an error names the account, which does not belong in the log.
    let response = request
        .send()
        .map_err(|error| error.without_url().to_string())?;
    if response.status() != 200 {
        return Err(format!("It answered with {}", response.status()));
    }
    let mut body = String::new();
    response
        .take(LARGEST_ANSWER)
        .read_to_string(&mut body)
        .map_err(|error| error.to_string())?;
    Ok(body)
}

/// Keeps each link once, with the first page that shows it.
fn add(found: &mut Vec<FoundLink>, source: &str, links: impl IntoIterator<Item = Url>) {
    let Ok(source) = Url::parse(source) else {
        return;
    };
    for url in links.into_iter().filter_map(|url| link(url.as_str())) {
        if !found.iter().any(|known| known.url == url) {
            found.push(FoundLink {
                url,
                source: source.clone(),
            });
        }
    }
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn twitch(found: &mut Vec<FoundLink>, page: &str, answer: &str) {
    let answer: Value = serde_json::from_str(answer).unwrap_or_default();
    let user = &answer["data"]["user"];
    let social = items(&user["channel"]["socialMedias"]).map(|item| &item["url"]);
    let panels = items(&user["panels"]).map(|panel| &panel["linkURL"]);
    add(
        found,
        page,
        social.chain(panels).filter_map(|url| link(url.as_str()?)),
    );
    for panel in items(&user["panels"]) {
        let text = panel["description"].as_str().unwrap_or_default();
        add(found, page, written(text));
    }
    for video in items(&user["videos"]["edges"]).map(|edge| &edge["node"]) {
        if let (Some(id), Some(text)) = (video["id"].as_str(), video["description"].as_str()) {
            let page = format!("https://www.twitch.tv/videos/{id}");
            add(found, &page, written(text));
        }
    }
}

fn commands(found: &mut Vec<FoundLink>, page: &str, answer: &str) {
    let answer: Value = serde_json::from_str(answer).unwrap_or_default();
    for command in items(&answer) {
        let text = command["reply"].as_str().unwrap_or_default();
        add(found, page, written(text));
    }
}

/// Every value with this name, however deep it is.
fn named<'a>(value: &'a Value, name: &str, out: &mut Vec<&'a Value>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| named(item, name, out)),
        Value::Object(fields) => {
            for (key, value) in fields {
                if key == name {
                    out.push(value);
                }
                named(value, name, out);
            }
        }
        _ => {}
    }
}

/// Reads the listed links and the full description. Returns the ID of the channel.
fn youtube_about(found: &mut Vec<FoundLink>, page: &str, html: &str) -> Option<String> {
    let (_, data) = html.split_once("var ytInitialData = ")?;
    let data = serde_json::Deserializer::from_str(data)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    let mut listed = Vec::new();
    named(&data, "channelExternalLinkViewModel", &mut listed);
    let links = listed.into_iter().filter_map(|item| {
        let address = item.pointer(
            "/link/commandRuns/0/onTap/innertubeCommand/commandMetadata/webCommandMetadata/url",
        )?;
        // Links to YouTube itself have no host, all others go through a redirect.
        let url = Url::parse("https://www.youtube.com")
            .ok()?
            .join(address.as_str()?)
            .ok()?;
        if url.path() != "/redirect" {
            return Some(url);
        }
        let (_, target) = url.query_pairs().find(|(key, _)| key == "q")?;
        link(&target)
    });
    add(found, page, links);
    let channel = &data["metadata"]["channelMetadataRenderer"];
    add(
        found,
        page,
        written(channel["description"].as_str().unwrap_or_default()),
    );
    channel["externalId"].as_str().map(str::to_owned)
}

/// Reads the feed with the latest videos of a channel.
fn youtube_videos(found: &mut Vec<FoundLink>, feed: &str) {
    for video in feed.split("<entry>").skip(1) {
        let field = |name: &str| {
            let (_, rest) = video.split_once(&format!("<{name}>"))?;
            Some(rest.split_once(&format!("</{name}>"))?.0)
        };
        if let (Some(id), Some(text)) = (field("yt:videoId"), field("media:description")) {
            let page = format!("https://www.youtube.com/watch?v={id}");
            add(found, &page, written(&plain_text(text)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{leads, sites};

    fn pairs(found: &[FoundLink]) -> Vec<(&str, &str)> {
        found
            .iter()
            .map(|item| (item.url.as_str(), item.source.as_str()))
            .collect()
    }

    #[test]
    fn twitch_panels_and_videos_name_their_page() {
        let answer = json!({"data":{"user":{
            "channel":{"socialMedias":[{"url":"https://twitter.com/fixture_x"}]},
            "panels":[
                {"linkURL":"www.instagram.com/fixture.alt","description":null},
                {},
                {"linkURL":null,"description":"[Kick](https://kick.com/fixture-two)\n▶twitch.tv/fixture_alt"},
                {"linkURL":"javascript:alert(1)","description":"https://user:pass@example.org"}],
            "videos":{"edges":[
                {"node":{"id":"7","description":"Follow https://twitter.com/fixture_x and tiktok:https://www.tiktok.com/@fixture.tt"}},
                {"node":{"id":"8","description":null}}]}}}});
        let mut found = Vec::new();
        let page = "https://www.twitch.tv/fixture/about";
        twitch(&mut found, page, &answer.to_string());
        assert_eq!(
            pairs(&found),
            [
                ("https://twitter.com/fixture_x", page),
                ("https://www.instagram.com/fixture.alt", page),
                ("https://kick.com/fixture-two", page),
                ("https://twitch.tv/fixture_alt", page),
                (
                    "https://www.tiktok.com/@fixture.tt",
                    "https://www.twitch.tv/videos/7"
                ),
            ]
        );
    }

    #[test]
    fn command_replies_are_read_for_links() {
        let mut found = Vec::new();
        let page = "https://streamelements.com/fixture/commands";
        let answer = r#"[{"command":"alt","enabled":false,"reply":"/me : $(1|$(sender)) -> https://www.youtube.com/fixture2 👇 instagram.com/fixture_b"},{"command":"hi","reply":"hello"},{}]"#;
        commands(&mut found, page, answer);
        assert_eq!(
            pairs(&found),
            [
                ("https://www.youtube.com/fixture2", page),
                ("https://instagram.com/fixture_b", page),
            ]
        );
    }

    #[test]
    fn youtube_pages_are_read_for_links() {
        let listed = |url: &str| {
            json!({"channelExternalLinkViewModel":{"link":{"content":"shortened…","commandRuns":[
                {"onTap":{"innertubeCommand":{"commandMetadata":{"webCommandMetadata":{"url":url}}}}}]}}})
        };
        let data = json!({"about":[{"links":[
                listed("https://www.youtube.com/redirect?event=channel_description&q=https%3A%2F%2Flinktr.ee%2Ffixture"),
                listed("/@fixture-vods")]}],
            "metadata":{"channelMetadataRenderer":{"externalId":"UCfixture",
                "description":"Second channel:\nhttps://www.youtube.com/@fixture-two"}}});
        let html = format!("<script>var ytInitialData = {data};</script><p>rest</p>");
        let page = "https://www.youtube.com/@fixture/about";
        let mut found = Vec::new();
        assert_eq!(
            youtube_about(&mut found, page, &html).as_deref(),
            Some("UCfixture")
        );
        youtube_videos(
            &mut found,
            "<feed><entry><yt:videoId>abc</yt:videoId><media:description>Shop &amp; more\nhttps://linktr.ee/fixture\nhttps://example.org/?a=1&amp;b=2</media:description></entry><entry></entry></feed>",
        );
        assert_eq!(
            pairs(&found),
            [
                ("https://linktr.ee/fixture", page),
                ("https://www.youtube.com/@fixture-vods", page),
                ("https://www.youtube.com/@fixture-two", page),
                (
                    "https://example.org/?a=1&b=2",
                    "https://www.youtube.com/watch?v=abc"
                ),
            ]
        );
        assert_eq!(
            youtube_about(&mut found, page, "<p>Before you continue</p>"),
            None
        );
    }

    #[test]
    #[ignore = "asks the real sites"]
    fn live_pages_lead_to_accounts() {
        let client = Client::builder()
            .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap();
        // The ID is the one StreamElements gives for this channel.
        for (platform, name, id) in [
            ("Twitch", "xqc", None),
            ("StreamElements", "xqc", Some("5b62356e6f66ad3de89066a7")),
            ("YouTube", "MrBeast", None),
        ] {
            let site = sites::find(platform).unwrap();
            let details = json!({"found_links":collect(&client, site, name, id)});
            let row = json!({"profile":{"platform":platform,"username":name,"details":details}});
            let trails = leads::suggest(&[row], &[]).remove(0);
            println!("{platform}: {trails:#?}");
            assert!(!trails.is_empty(), "{platform}");
        }
    }
}
