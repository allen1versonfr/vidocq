//! Finds the moments in a video on the web where some words are said.
//!
//! yt-dlp downloads only the subtitles, and they are searched on this computer.

use std::{
    path::Path,
    process::Command,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use regex::{Regex, RegexBuilder};
use reqwest::Url;

use crate::{app_log, video_frame};

const LIMIT: Duration = Duration::from_secs(120);
/// The longest text shown for one match, in letters.
const LONGEST: usize = 200;

/// One line of the subtitles.
#[derive(Debug, PartialEq)]
struct Line {
    /// When it appears, in whole seconds.
    seconds: u64,
    text: String,
}

/// The text without tags such as <c> or <00:00:12.345>.
fn clean(text: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]*>").unwrap());
    let text = TAG
        .replace_all(text, "")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reads a VTT file. SRT files, which some sites give instead, are close enough to work too.
fn parse(file: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    // None outside of a cue, and in one whose time can't be read.
    let mut start = None;
    for line in file.lines() {
        if let Some((from, _)) = line.split_once("-->") {
            start = video_frame::parse_time(&from.replace(',', ".")).ok();
        } else if line.is_empty() {
            start = None;
        } else if let Some(seconds) = start {
            let text = clean(line);
            // Automatic captions show each line again while the next one is spoken.
            if !text.is_empty() && lines.last().is_none_or(|last| last.text != text) {
                lines.push(Line {
                    seconds: seconds as u64,
                    text,
                });
            }
        }
    }
    lines
}

/// Finds the words in any capitals, but not inside longer words.
fn pattern(words: &str) -> Result<Regex, String> {
    let words: Vec<_> = words.split_whitespace().map(regex::escape).collect();
    if words.is_empty() {
        return Err("Type the words to look for first".into());
    }
    RegexBuilder::new(&format!(r"(?:^|\W)({})(?:\W|$)", words.join(" ")))
        .case_insensitive(true)
        .build()
        .map_err(|_| "That is too much text to look for".into())
}

/// The part of a long text around the match, which is given in bytes.
fn around(text: &str, at: usize) -> String {
    let count = text.chars().count();
    if count <= LONGEST {
        return text.to_owned();
    }
    let start = text[..at]
        .chars()
        .count()
        .saturating_sub(LONGEST / 2)
        .min(count - LONGEST);
    let part: String = text.chars().skip(start).take(LONGEST).collect();
    let before = if start > 0 { "…" } else { "" };
    let after = if start + LONGEST < count { "…" } else { "" };
    format!("{before}{}{after}", part.trim())
}

/// A line in which the words are said.
#[derive(Debug, PartialEq)]
pub struct Match {
    pub seconds: u64,
    pub text: String,
}

fn search(lines: &[Line], pattern: &Regex) -> Vec<Match> {
    // Captions break anywhere, also between a first and a last name, so search all lines as one.
    let mut all = String::new();
    // Where each line is in it.
    let mut places = Vec::new();
    for line in lines {
        let start = all.len();
        all.push_str(&line.text);
        places.push(start..all.len());
        all.push(' ');
    }
    let line_at = |at: usize| places.partition_point(|place| place.start <= at) - 1;
    let mut found = Vec::new();
    let mut last = None;
    let mut from = 0;
    while let Some(words) = pattern
        .captures_at(&all, from)
        .and_then(|found| found.get(1))
    {
        from = words.end();
        let line = line_at(words.start());
        // Each line is listed once.
        if last.replace(line) == Some(line) {
            continue;
        }
        let start = places[line].start;
        let text = &all[start..places[line_at(words.end() - 1)].end];
        found.push(Match {
            seconds: lines[line].seconds,
            text: around(text, words.start() - start),
        });
    }
    found
}

/// The language code, such as "en" or "pt-BR". Nothing stands for English.
pub fn language(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Ok("en".into());
    }
    let (main, rest) = input.split_once('-').unwrap_or((input, ""));
    let main = main.to_lowercase();
    // yt-dlp takes "all" for every language there is.
    let valid = matches!(main.len(), 2 | 3)
        && main != "all"
        && main.bytes().all(|byte| byte.is_ascii_lowercase())
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if !valid {
        return Err("Type the language as a short code, such as en, es or de".into());
    }
    Ok(if rest.is_empty() {
        main
    } else {
        format!("{main}-{rest}")
    })
}

/// Reads the subtitles that yt-dlp left in the folder, the exact language first.
fn tracks(folder: &Path, language: &str) -> Result<Vec<Vec<Line>>, String> {
    let unreadable = |error| format!("The subtitles could not be read ({error})");
    let wanted = language.to_lowercase();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = name.to_lowercase();
        // "subs.en-orig.vtt"
        let mut parts = name.split('.').skip(1);
        let (Some(track), Some("vtt" | "srt")) = (parts.next(), parts.next()) else {
            continue;
        };
        // "fi.*" also gets "fil", which is another language.
        let same = track
            .strip_prefix(&wanted)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
        if same {
            files.push((track.to_owned(), path));
        }
    }
    files.sort();
    files
        .iter()
        .map(|(_, path)| {
            let bytes = std::fs::read(path).map_err(unreadable)?;
            Ok(parse(&String::from_utf8_lossy(&bytes)))
        })
        .collect()
}

/// Searches one track after the other until one has the words, because a video can have both
/// written and automatic subtitles. None when there are no subtitles.
fn look(folder: &Path, language: &str, pattern: &Regex) -> Result<Option<Vec<Match>>, String> {
    let mut tracks = tracks(folder, language)?;
    tracks.retain(|lines| !lines.is_empty());
    if tracks.is_empty() {
        return Ok(None);
    }
    let mut found = tracks.iter().map(|lines| search(lines, pattern));
    Ok(Some(
        found
            .find(|matches| !matches.is_empty())
            .unwrap_or_default(),
    ))
}

fn download(
    url: &Url,
    language: &str,
    pattern: &Regex,
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<Match>, String> {
    let mut command = Command::new(video_frame::yt_dlp()?);
    command
        .current_dir(folder)
        .env("PYTHONUTF8", "1")
        // The user's own settings could save the files somewhere else.
        .args(["--ignore-config", "--no-warnings"])
        // Some links are lists. Only the first video of one is used.
        .args(["--no-playlist", "--playlist-items", "1"])
        .args(["--skip-download", "--write-subs", "--write-auto-subs"])
        .args(["--sub-langs", &format!("{language}.*,{language}")])
        .args(["--sub-format", "vtt"])
        // "en.*" would also get some fifty machine translations, and YouTube refuses those.
        .args(["--extractor-args", "youtube:skip=translated_subs"])
        .args(["-o", "subs.%(ext)s", "--", url.as_str()]);
    let output = video_frame::run(&mut command, LIMIT, cancel, &mut |_| Ok(()));
    if cancel.load(Ordering::Relaxed) {
        return Err(video_frame::STOPPED.into());
    }
    // One track can fail after another one has arrived, which is enough.
    if let Some(matches) = look(folder, language, pattern)? {
        return Ok(matches);
    }
    let output = output?;
    if !output.good {
        return Err(video_frame::reason(&output.err));
    }
    Err(no_subtitles(language))
}

fn no_subtitles(language: &str) -> String {
    format!(
        "This video has no subtitles. Vidocq only looked for the language \"{language}\", so try another one if something else is spoken"
    )
}

/// Dropping it stops the work.
pub struct Run {
    pub answer: mpsc::Receiver<Result<Vec<Match>, String>>,
    pub cancel: Arc<AtomicBool>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Looks for the words in the background.
pub fn start(
    url: Url,
    words: &str,
    language: String,
    repaint: impl Fn() + Send + 'static,
) -> Result<Run, String> {
    let pattern = pattern(words)?;
    let (sender, answer) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    thread::spawn(move || {
        let result = tempfile::Builder::new()
            .prefix("vidocq-subtitles-")
            .tempdir()
            .map_err(|error| format!("The folder for the download could not be made ({error})"))
            .and_then(|temp| {
                let result = download(&url, &language, &pattern, temp.path(), &stop);
                video_frame::clear(temp.path());
                result
            });
        // The log must not name the video or the words, and yt-dlp's own words can.
        match &result {
            Ok(_) => app_log::note("Transcript searched"),
            Err(problem) => {
                let ours = problem.split(video_frame::SAYS).next().unwrap_or_default();
                app_log::note(format!("Transcript search ended: {ours}"));
            }
        }
        let _ = sender.send(result);
        repaint();
    });
    Ok(Run { answer, cancel })
}

/// The address that opens the video at this moment. Only YouTube's are known, other links stay
/// as they are.
pub fn link_at(url: &Url, seconds: u64) -> String {
    let host = url.host_str().unwrap_or_default();
    let mut parts = url.path_segments().into_iter().flatten();
    let id = if matches!(host, "youtu.be" | "www.youtu.be") {
        parts.next().map(str::to_owned)
    } else if host == "youtube.com" || host.ends_with(".youtube.com") {
        match parts.next() {
            Some("watch") => url
                .query_pairs()
                .find(|(key, _)| key == "v")
                .map(|(_, id)| id.into_owned()),
            Some("shorts" | "live" | "embed" | "v") => parts.next().map(str::to_owned),
            _ => None,
        }
    } else {
        None
    };
    id.filter(|id| {
        id.len() == 11
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
    .map_or_else(
        || url.to_string(),
        |id| format!("https://youtu.be/{id}?t={seconds}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The way YouTube writes automatic captions: every line comes back in the next cues.
    const AUTOMATIC: &str = "WEBVTT\nKind: captions\nLanguage: en\n\n\
        00:00:12.559 --> 00:00:14.350 align:start position:0%\n \n\
        so<00:00:12.759><c> in</c>\n\n\
        00:00:14.350 --> 00:00:14.360 align:start position:0%\nso in\n \n\n\
        00:00:14.360 --> 00:00:17.029 align:start position:0%\nso in\n\
        college<00:00:15.360><c> I</c><00:00:15.440><c> met</c><c> Sarah</c>\n\n\
        00:00:17.029 --> 00:00:17.039 align:start position:0%\ncollege I met Sarah\n \n\n\
        01:02:03.500 --> 01:02:05.000\ncollege I met Sarah\nMiller &amp; &gt;&gt; Sons\n";

    fn line(seconds: u64, text: &str) -> Line {
        Line {
            seconds,
            text: text.into(),
        }
    }

    fn find(lines: &[Line], words: &str) -> Vec<Match> {
        search(lines, &pattern(words).unwrap())
    }

    #[test]
    fn automatic_captions_are_read_once_and_without_tags() {
        let expected = [
            line(12, "so in"),
            line(14, "college I met Sarah"),
            line(3723, "Miller & >> Sons"),
        ];
        assert_eq!(parse(AUTOMATIC), expected);
        assert_eq!(parse(&AUTOMATIC.replace('\n', "\r\n")), expected);
    }

    #[test]
    fn odd_files_are_read_as_far_as_possible() {
        assert_eq!(parse(""), []);
        assert_eq!(parse("WEBVTT\n"), []);
        // A time that can't be read loses only its own cue. Notes and names of cues are no text.
        let file = "WEBVTT\n\nNOTE nobody says this\n\nsoon --> later\nlost\n\n\
            --> 00:04.000\nlost too\n\nintro\n48:40.000 --> 48:41.000\nkept\n\n\
            48:42.000 -->\nthe end";
        assert_eq!(parse(file), [line(2920, "kept"), line(2922, "the end")]);
        let srt =
            "1\n00:00:05,500 --> 00:00:06,000\nhello\n\n2\n00:00:07,000 --> 00:00:08,000\nyou";
        assert_eq!(parse(srt), [line(5, "hello"), line(7, "you")]);
    }

    #[test]
    fn only_whole_words_are_found_in_any_capitals() {
        let lines = [
            line(1, "I met ANNA there"),
            line(2, "Joanna and Annabel"),
            line(3, "anna's dog"),
            line(4, "Ask Émile (C++)"),
        ];
        let seconds = |words: &str| -> Vec<u64> {
            find(&lines, words).iter().map(|one| one.seconds).collect()
        };
        assert_eq!(seconds("Anna"), [1, 3]);
        assert_eq!(seconds("émile"), [4]);
        assert_eq!(seconds("c++"), [4]);
        // The words are plain text, not a pattern.
        assert!(seconds("a.na").is_empty());
        assert!(pattern("  ").is_err());
    }

    #[test]
    fn a_name_can_be_split_over_two_lines() {
        let lines = parse(AUTOMATIC);
        let expected = Match {
            seconds: 14,
            text: "college I met Sarah Miller & >> Sons".into(),
        };
        assert_eq!(find(&lines, " sarah  miller "), [expected]);
        // Words of the second line alone belong to that line only.
        assert_eq!(find(&lines, "miller")[0].seconds, 3723);
        assert_eq!(find(&lines, "miller").len(), 1);
    }

    #[test]
    fn words_can_be_split_over_many_lines() {
        let lines = [
            line(1, "it was Anna"),
            line(2, "Maria"),
            line(3, "Miller and Anna, Anna"),
            line(4, "Anna"),
        ];
        let expected = Match {
            seconds: 1,
            text: "it was Anna Maria Miller and Anna, Anna".into(),
        };
        assert_eq!(find(&lines, "anna maria miller"), [expected]);
        let seconds: Vec<_> = find(&lines, "anna").iter().map(|one| one.seconds).collect();
        assert_eq!(seconds, [1, 3, 4]);
        assert!(find(&[], "anna").is_empty());
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let filler = "é ".repeat(300);
        let found = find(&[line(1, &format!("{filler}Anna {filler}"))], "anna");
        let text = &found[0].text;
        assert!(text.contains("Anna"), "{text}");
        assert!(text.starts_with('…') && text.ends_with('…'), "{text}");
        assert!(text.chars().count() <= LONGEST + 2, "{text}");
        let end = find(&[line(1, &format!("{filler}Anna"))], "anna");
        assert!(end[0].text.ends_with("Anna"));
    }

    #[test]
    fn a_video_without_subtitles_is_not_one_without_the_words() {
        let folder = tempfile::tempdir().unwrap();
        let words = pattern("anna").unwrap();
        let look = |language| look(folder.path(), language, &words).unwrap();
        let write = |name: &str, text: &str| {
            let file = format!("WEBVTT\n\n00:01.000 --> 00:02.000\n{text}\n");
            std::fs::write(folder.path().join(name), file).unwrap();
        };
        assert_eq!(look("en"), None);
        write("subs.fil.vtt", "Anna");
        assert_eq!(look("fi"), None);
        std::fs::write(folder.path().join("subs.en.vtt"), "WEBVTT\n").unwrap();
        assert_eq!(look("en"), None);

        write("subs.en.vtt", "nobody");
        assert_eq!(look("en"), Some(Vec::new()));
        // The automatic captions can have what the written ones left out.
        write("subs.en-orig.vtt", "it was Anna");
        assert_eq!(look("en").unwrap()[0].text, "it was Anna");
        assert!(no_subtitles("en").starts_with("This video has no subtitles."));
    }

    #[test]
    fn languages_are_short_codes() {
        for (input, expected) in [("", "en"), (" DE ", "de"), ("pt-BR", "pt-BR")] {
            assert_eq!(language(input).as_deref(), Ok(expected));
        }
        for input in ["English", "all", "en.*", "en,de", "-en", "e"] {
            assert!(language(input).is_err(), "{input}");
        }
    }

    #[test]
    fn youtube_links_open_at_the_moment() {
        let at = |link: &str| link_at(&Url::parse(link).unwrap(), 2920);
        for link in [
            "https://www.youtube.com/watch?list=x&v=jNQXAC9IVRw&t=5s",
            "https://youtu.be/jNQXAC9IVRw?si=abc",
            "https://m.youtube.com/shorts/jNQXAC9IVRw",
            "https://youtube.com/live/jNQXAC9IVRw",
        ] {
            assert_eq!(at(link), "https://youtu.be/jNQXAC9IVRw?t=2920", "{link}");
        }
        for link in [
            "https://vimeo.com/12345",
            "https://notyoutube.com/watch?v=jNQXAC9IVRw",
            "https://www.youtube.com/playlist?list=x",
            "https://www.youtube.com/watch?v=short",
        ] {
            assert_eq!(at(link), link);
        }
    }
}
