//! YouTube captions as timed text, with chapters, a preferred language and request
//! pacing. Ported from yt_notes.py of yt-notes (Apache-2.0), see NOTICE.

use crate::error::{Error, Result};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARAGRAPH_SECONDS: u64 = 30;
/// Seconds without captions that are worth telling the user about.
const GAP_WARNING: u64 = 120;

// YouTube publishes no limits. Home connections have been blocked after 16 to 20 caption
// downloads, for up to a day, so a day stays below that.
const VIDEOS_PER_HOUR: usize = 5;
const HOURS_PER_DAY: usize = 3; // a day may hold this many full hours
const GAP_SECONDS: (f64, f64) = (10.0, 20.0);
const HOUR: f64 = 3600.0;
const DAY: f64 = 86400.0;
/// Longer waits end with a message, not a frozen "Generating source" card.
const LONGEST_WAIT: f64 = 60.0;

#[derive(Debug)]
enum Fail {
    /// YouTube refuses this network for now.
    Blocked,
    /// YouTube was not reached, so nothing counts against the limit.
    Offline(String),
    Other(String),
}

type Cues = Vec<(u64, String)>;

struct Video {
    cues: Cues,
    language: String,
    duration: u64,
    chapters: Vec<(u64, String)>,
}

/// The transcript of one video, and a note when it is incomplete or in another
/// language. `history` is the file that remembers past requests.
pub fn transcript(
    url: &str,
    language: &str,
    history: &Path,
    progress: &dyn Fn(&str),
) -> Result<(String, Option<String>)> {
    let id = video_id(url)?;
    let video = paced(history, progress, || fetch(&id, language))?;
    let mut notes = Vec::new();
    if !same_language(&video.language, language) {
        notes.push(format!("captions are in \"{}\"", video.language));
    }
    let duration = video.duration.max(video.cues.last().map_or(0, |c| c.0));
    let missing: u64 = gaps(&video.cues, duration).iter().map(|(a, b)| b - a).sum();
    if missing > 0 {
        let share = (100 * missing + duration / 2) / duration.max(1);
        notes.push(format!("no captions for {share}% of the video"));
    }
    let note = (!notes.is_empty()).then(|| notes.join(", "));
    Ok((paragraphs(video.cues, video.chapters), note))
}

// ---------------------------------------------------------------- the address

fn on_youtube(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    ["youtube.com", "youtu.be", "youtube-nocookie.com"]
        .iter()
        .any(|name| host == *name || host.ends_with(&format!(".{name}")))
}

/// The video id of a YouTube link. Only the id is ever used in a request.
fn video_id(text: &str) -> Result<String> {
    let text = text.trim();
    let is_id = |s: &str| {
        s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    if is_id(text) {
        return Ok(text.to_string());
    }
    let full = if text.contains("://") { text.to_string() } else { format!("https://{text}") };
    let url = reqwest::Url::parse(&full)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && on_youtube(u))
        .ok_or_else(|| {
            let shown: String = text.chars().take(100).collect();
            Error::Other(format!("Not a YouTube link: {shown}"))
        })?;
    let steps: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    let found = if url.host_str().is_some_and(|h| h.ends_with("youtu.be")) {
        steps.first().map(|s| s.to_string())
    } else if steps.len() > 1 && ["shorts", "live", "embed", "v"].contains(&steps[0]) {
        Some(steps[1].to_string())
    } else {
        url.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.into_owned())
    };
    found
        .filter(|id| is_id(id))
        .ok_or_else(|| Error::Other("No video in this link. Paste the link of a single video.".into()))
}

// ---------------------------------------------------------------- pacing

/// One past lookup. It holds no video name or id.
#[derive(Serialize, Deserialize)]
struct Entry {
    at: f64,
    result: String,
    /// For a block: how many videos the hour before it held.
    #[serde(default)]
    hour: usize,
}

/// What was asked of YouTube, across runs, to stay below its limits.
struct Meter {
    log: Vec<Entry>,
}

impl Meter {
    fn load(path: &Path, now: f64) -> Self {
        let log: Vec<Entry> = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let log = log.into_iter().filter(|e| e.at > now - 30.0 * DAY && e.at <= now + 60.0);
        Meter { log: log.collect() }
    }

    fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let new = path.with_extension("tmp");
        std::fs::write(&new, serde_json::to_string(&self.log).unwrap_or_default())?;
        std::fs::rename(new, path)?;
        Ok(())
    }

    fn recent(&self, now: f64, seconds: f64) -> Vec<f64> {
        let counts = |e: &&Entry| e.at > now - seconds && e.result != "offline";
        self.log.iter().filter(counts).map(|e| e.at).collect()
    }

    /// The limit now: half of what led to a block, growing back by 2 a day.
    fn per_hour(&self, now: f64) -> usize {
        self.log
            .iter()
            .filter(|e| e.result == "blocked")
            .map(|block| (block.hour / 2).max(3) + (2.0 * (now - block.at) / DAY) as usize)
            .fold(VIDEOS_PER_HOUR, usize::min)
    }

    /// After a block: 1 hour, then 2, 4 and so on until YouTube answers again.
    fn paused_until(&self) -> f64 {
        let row = self
            .log
            .iter()
            .rev()
            .take_while(|e| e.result != "ok")
            .filter(|e| e.result == "blocked")
            .count();
        let last = self.log.iter().rev().find(|e| e.result == "blocked");
        match last {
            Some(block) if row > 0 => block.at + (HOUR * 2f64.powi(row as i32 - 1)).min(DAY),
            _ => 0.0,
        }
    }

    /// When one more video fits into the last `seconds`.
    fn free_at(&self, now: f64, seconds: f64, limit: usize) -> f64 {
        let used = self.recent(now, seconds);
        if used.len() >= limit {
            used[used.len() - limit] + seconds
        } else {
            0.0
        }
    }

    /// Seconds to wait before the next lookup, or why it must not happen.
    fn wait(&self, now: f64, gap: f64) -> std::result::Result<f64, String> {
        let minutes = |until: f64| ((until - now) / 60.0).ceil() as u64;
        let paused = self.paused_until();
        if paused > now {
            return Err(format!(
                "YouTube blocked this network. Try again in {} minutes. Trying sooner tends to \
                 extend a block.",
                minutes(paused)
            ));
        }
        let limit = self.per_hour(now);
        let after_gap = self.log.last().map_or(0.0, |e| e.at + gap);
        let until = self
            .free_at(now, DAY, limit * HOURS_PER_DAY)
            .max(self.free_at(now, HOUR, limit))
            .max(after_gap);
        if until - now > LONGEST_WAIT {
            return Err(format!(
                "Waiting keeps YouTube from blocking you ({limit} videos an hour, {} a day). \
                 Try again in {} minutes.",
                limit * HOURS_PER_DAY,
                minutes(until)
            ));
        }
        Ok((until - now).max(0.0))
    }

    fn finish(&mut self, result: &str) {
        let at = self.log.last().map_or(0.0, |e| e.at);
        let hour = if result == "blocked" {
            let before = self.log[..self.log.len().saturating_sub(1)]
                .iter()
                .rev()
                .find(|e| e.result == "ok" || e.result == "blocked");
            match before {
                // Still the same block: it says nothing new about the pace.
                Some(e) if e.result == "blocked" => e.hour,
                _ => self.recent(at, HOUR).len(),
            }
        } else {
            0
        };
        if let Some(entry) = self.log.last_mut() {
            entry.result = result.to_string();
            entry.hour = hour;
        }
    }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Run one lookup on YouTube, one at a time, and remember how it went.
fn paced<T>(
    history: &Path,
    progress: &dyn Fn(&str),
    ask: impl FnOnce() -> std::result::Result<T, Fail>,
) -> Result<T> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.try_lock().unwrap_or_else(|_| {
        progress("waiting for another YouTube video to finish");
        ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
    });
    let mut meter = Meter::load(history, now());
    let gap = GAP_SECONDS.0
        + (GAP_SECONDS.1 - GAP_SECONDS.0) * f64::from(OsRng.next_u32()) / f64::from(u32::MAX);
    let wait = meter.wait(now(), gap).map_err(Error::Other)?;
    if wait > 0.0 {
        progress(&format!("waiting {} s to stay under YouTube's limits", wait.ceil()));
        std::thread::sleep(Duration::from_secs_f64(wait));
    }
    progress("reading YouTube captions");
    // Written before asking, so that a crash cannot hide a request.
    meter.log.push(Entry { at: now(), result: "failed".into(), hour: 0 });
    meter.save(history)?;
    let answer = ask();
    meter.finish(match &answer {
        Ok(_) => "ok",
        Err(Fail::Blocked) => "blocked",
        Err(Fail::Offline(_)) => "offline",
        Err(Fail::Other(_)) => "failed",
    });
    meter.save(history)?;
    answer.map_err(|fail| {
        Error::Other(match fail {
            Fail::Blocked => format!(
                "YouTube is blocking this network. VPNs and servers are blocked first. Try \
                 again in {} minutes.",
                ((meter.paused_until() - now()) / 60.0).ceil()
            ),
            Fail::Offline(why) => format!("Cannot reach YouTube: {why}"),
            Fail::Other(why) => why,
        })
    })
}

// ---------------------------------------------------------------- captions

fn same_language(code: &str, wanted: &str) -> bool {
    let base = |s: &str| s.split('-').next().unwrap_or("").to_ascii_lowercase();
    base(code) == base(wanted)
}

/// Stretches of two minutes or more without captions.
fn gaps(cues: &[(u64, String)], duration: u64) -> Vec<(u64, u64)> {
    let mut starts = vec![0];
    starts.extend(cues.iter().map(|c| c.0));
    starts.push(duration);
    starts
        .windows(2)
        .filter(|w| w[1].saturating_sub(w[0]) >= GAP_WARNING)
        .map(|w| (w[0], w[1]))
        .collect()
}

/// The share of the video that lies in such gaps, from 0 to 1.
fn missing(cues: &[(u64, String)], duration: u64) -> f64 {
    let total: u64 = gaps(cues, duration).iter().map(|(a, b)| b - a).sum();
    total as f64 / duration.max(1) as f64
}

struct Track {
    language: String,
    automatic: bool,
    url: String,
}

/// Download the best of `tracks`: (its captions, its language).
///
/// Human-made captions go first, but some cover only a part of the video. Then the
/// automatic ones in the same language are downloaded too, and the fuller track wins.
fn best_captions(
    mut tracks: Vec<Track>,
    wanted: &str,
    duration: u64,
    mut load: impl FnMut(&str) -> std::result::Result<Cues, Fail>,
) -> std::result::Result<Option<(Cues, String)>, Fail> {
    tracks.sort_by_key(|t| (!same_language(&t.language, wanted), t.automatic));
    let mut best: Option<(Cues, String)> = None;
    for track in tracks {
        if let Some((_, language)) = &best {
            if !(track.automatic && same_language(&track.language, language)) {
                continue;
            }
        }
        let cues = match load(&track.url) {
            Ok(cues) => cues,
            Err(Fail::Blocked) => return Err(Fail::Blocked),
            Err(_) if best.is_some() => break, // a failed second look must not cost the first
            Err(fail) => return Err(fail),
        };
        if cues.is_empty() {
            continue;
        }
        let second = best.is_some();
        if best.as_ref().map_or(true, |b| missing(&cues, duration) < missing(&b.0, duration)) {
            best = Some((cues, track.language));
        }
        if second || best.as_ref().is_some_and(|b| missing(&b.0, duration) < 0.1) {
            break;
        }
    }
    Ok(best)
}

fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().filter(|c| !c.is_control()).collect()
}

/// Caption tracks in yt-dlp's video description. Machine translations are left out.
fn ytdlp_tracks(info: &Value) -> Vec<Track> {
    let mut tracks = Vec::new();
    for (key, automatic) in [("subtitles", false), ("automatic_captions", true)] {
        let Some(languages) = info[key].as_object() else { continue };
        for (code, formats) in languages {
            let formats = formats.as_array().map(Vec::as_slice).unwrap_or_default();
            let url_of = |f: &Value| f["url"].as_str().unwrap_or("").to_string();
            if code == "live_chat" || automatic && formats.iter().any(|f| url_of(f).contains("tlang=")) {
                continue;
            }
            let json3 = formats.iter().filter(|f| f["ext"] == "json3").map(url_of).find(|u| {
                reqwest::Url::parse(u).is_ok_and(|u| u.scheme() == "https" && on_youtube(&u))
            });
            if let Some(url) = json3 {
                let language = code.strip_suffix("-orig").unwrap_or(code).to_string();
                tracks.push(Track { language, automatic, url });
            }
        }
    }
    tracks
}

fn json3_cues(body: &str) -> std::result::Result<Cues, Fail> {
    // An empty answer means no captions. A download that was cut off is not valid JSON,
    // so it cannot pass.
    let body = if body.trim().is_empty() { "{}" } else { body };
    let data: Value = serde_json::from_str(body)
        .map_err(|_| Fail::Other("YouTube sent damaged captions".into()))?;
    let events = data["events"].as_array().map(Vec::as_slice).unwrap_or_default();
    Ok(events
        .iter()
        .filter_map(|event| {
            let text: String = event["segs"].as_array()?.iter().filter_map(|s| s["utf8"].as_str()).collect();
            let text = one_line(&text);
            let start = event["tStartMs"].as_u64().unwrap_or(0) / 1000;
            (!text.is_empty()).then_some((start, text))
        })
        .collect())
}

/// The XML form of the captions, which the watch page links to.
fn timedtext_cues(xml: &str) -> Cues {
    let text_re = regex::Regex::new(r"(?s)<text([^>]*)>(.*?)</text>").unwrap();
    let start_re = regex::Regex::new(r#"start="([0-9.]+)""#).unwrap();
    let tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    let mut cues = Vec::new();
    let mut start = 0;
    for c in text_re.captures_iter(xml) {
        if let Some(secs) = start_re.captures(&c[1]).and_then(|m| m[1].parse::<f64>().ok()) {
            start = secs as u64;
        }
        let inner = tag_re.replace_all(&c[2], " ").into_owned();
        let text = one_line(&crate::ingest::decode_entities(&inner));
        if !text.is_empty() {
            cues.push((start, text));
        }
    }
    cues
}

fn blocked_message(text: &str) -> bool {
    let text = text.to_lowercase().replace('\u{2019}', "'");
    ["not a bot", "try again later", "rate-limited", "error 429", "captcha"]
        .iter()
        .any(|sign| text.contains(sign))
}

fn get(url: &str) -> std::result::Result<String, Fail> {
    let offline = |e: reqwest::Error| Fail::Offline(crate::error::redact(e).to_string());
    let response = crate::commands::http_client(20)
        .get(url)
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .map_err(offline)?;
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(Fail::Blocked);
    }
    if !response.status().is_success() {
        return Err(Fail::Other(format!("YouTube answered HTTP {}", response.status().as_u16())));
    }
    response.text().map_err(offline)
}

/// Title, chapters and caption links through yt-dlp, and whether it said something that
/// sounds like a block. That only counts if it then yields no captions.
fn describe(bin: &str, id: &str) -> std::result::Result<(Value, bool), Fail> {
    let out = std::process::Command::new(bin)
        // No user settings or plugins. Repeating a refused request makes a block longer.
        // Captions and chapters do not need YouTube's JavaScript, so none is run.
        .args(["--ignore-config", "--no-plugin-dirs", "--no-js-runtimes", "--no-cache-dir"])
        .args(["--retries", "1", "--extractor-retries", "1", "--socket-timeout", "20"])
        .args(["--skip-download", "--ignore-no-formats-error", "--no-playlist", "-J", "--"])
        .arg(format!("https://www.youtube.com/watch?v={id}"))
        .env("YTDLP_NO_PLUGINS", "1")
        .output()
        .map_err(|e| Fail::Other(format!("yt-dlp not runnable: {e}")))?;
    let errors = String::from_utf8_lossy(&out.stderr);
    let refused = blocked_message(&errors);
    if !out.status.success() {
        if refused {
            return Err(Fail::Blocked);
        }
        let why: String = errors.trim().chars().take(200).collect();
        let unreachable = ["name resolution", "urlopen error", "timed out", "Failed to resolve"];
        return Err(if unreachable.iter().any(|s| errors.contains(s)) {
            Fail::Offline(why)
        } else {
            Fail::Other(format!("yt-dlp failed: {why}"))
        });
    }
    let info = serde_json::from_slice(&out.stdout)
        .map_err(|_| Fail::Other("yt-dlp gave no description".into()))?;
    Ok((info, refused))
}

fn from_ytdlp(bin: &str, id: &str, wanted: &str) -> std::result::Result<Option<Video>, Fail> {
    let (info, refused) = describe(bin, id)?;
    let duration = info["duration"].as_f64().unwrap_or(0.0) as u64;
    let found = best_captions(ytdlp_tracks(&info), wanted, duration, |url| json3_cues(&get(url)?));
    let found = match found {
        Ok(None) | Err(Fail::Other(_)) if refused => return Err(Fail::Blocked),
        found => found?,
    };
    let chapters = info["chapters"].as_array().map(Vec::as_slice).unwrap_or_default();
    Ok(found.map(|(cues, language)| Video {
        cues,
        language,
        duration,
        chapters: chapters
            .iter()
            .map(|c| {
                let start = c["start_time"].as_f64().unwrap_or(0.0) as u64;
                (start, one_line(c["title"].as_str().unwrap_or("")))
            })
            .collect(),
    }))
}

/// Caption tracks named in the watch page.
fn page_tracks(html: &str) -> Vec<Track> {
    let Some((_, rest)) = html.split_once(r#""captionTracks":"#) else { return Vec::new() };
    // Reads exactly one JSON value and ignores the rest of the page.
    let list = serde_json::Deserializer::from_str(rest).into_iter::<Vec<Value>>().next();
    let Some(Ok(list)) = list else { return Vec::new() };
    list.iter()
        .filter_map(|t| {
            let url = t["baseUrl"].as_str()?;
            reqwest::Url::parse(url).ok().filter(|u| u.scheme() == "https" && on_youtube(u))?;
            Some(Track {
                language: t["languageCode"].as_str().unwrap_or("").to_string(),
                automatic: t["kind"] == "asr",
                url: url.to_string(),
            })
        })
        .collect()
}

/// Without yt-dlp (on mobile), or when it finds nothing: read the watch page. It has no
/// chapter list.
fn from_page(id: &str, wanted: &str) -> std::result::Result<Option<Video>, Fail> {
    let html = get(&format!("https://www.youtube.com/watch?v={id}"))?;
    if html.contains(r#"class="g-recaptcha""#) {
        return Err(Fail::Blocked);
    }
    let duration = html
        .split_once(r#""lengthSeconds":""#)
        .and_then(|(_, rest)| rest.split('"').next()?.parse().ok())
        .unwrap_or(0);
    let tracks = page_tracks(&html);
    let listed = !tracks.is_empty();
    let found = best_captions(tracks, wanted, duration, |url| Ok(timedtext_cues(&get(url)?)))?;
    // Seen in practice: the page links to captions that come back empty without a token.
    if found.is_none() && listed {
        return Err(Fail::Other("YouTube would not hand out the captions of this video".into()));
    }
    Ok(found.map(|(cues, language)| Video { cues, language, duration, chapters: Vec::new() }))
}

fn fetch(id: &str, wanted: &str) -> std::result::Result<Video, Fail> {
    let first = match crate::ingest::tool("yt-dlp") {
        Some(bin) => from_ytdlp(&bin, id, wanted),
        None => Ok(None),
    };
    let none = || Fail::Other("no captions are available for this video".into());
    match first {
        Ok(Some(video)) => Ok(video),
        // Asking again after these would only make things worse.
        Err(fail @ (Fail::Blocked | Fail::Offline(_))) => Err(fail),
        Ok(None) => from_page(id, wanted)?.ok_or_else(none),
        Err(fail) => match from_page(id, wanted) {
            Ok(Some(video)) => Ok(video),
            Err(Fail::Blocked) => Err(Fail::Blocked),
            _ => Err(fail),
        },
    }
}

// ---------------------------------------------------------------- text

/// Seconds as `m:ss`, or `h:mm:ss` from one hour up.
fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Lines of about 30 seconds, each marked with its start time, under chapter headings.
fn paragraphs(cues: Cues, mut chapters: Vec<(u64, String)>) -> String {
    chapters.sort_by_key(|c| c.0);
    let mut pending = chapters.into_iter().peekable();
    let mut out: Vec<String> = Vec::new();
    let mut open: Option<u64> = None;
    for (start, text) in cues {
        while pending.peek().is_some_and(|c| start >= c.0) {
            let title = pending.next().map(|c| c.1).unwrap_or_default();
            if !title.is_empty() {
                out.push(format!("== {title} =="));
            }
            open = None;
        }
        if open.map_or(true, |began| start >= began + PARAGRAPH_SECONDS) {
            open = Some(start);
            out.push(format!("[{}]", clock(start)));
        }
        if let Some(line) = out.last_mut() {
            line.push(' ');
            line.push_str(&text);
        }
    }
    out.join("\n")
}

/// The history file, in the app's data folder. Not synced: limits belong to a network.
pub fn history_file(data_dir: PathBuf) -> PathBuf {
    data_dir.join("youtube-requests.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at: f64, result: &str) -> Entry {
        Entry { at, result: result.into(), hour: 0 }
    }

    fn cues(starts: impl IntoIterator<Item = u64>) -> Cues {
        starts.into_iter().map(|s| (s, format!("w{s}"))).collect()
    }

    fn track(language: &str, automatic: bool, url: &str) -> Track {
        Track { language: language.into(), automatic, url: url.into() }
    }

    #[test]
    fn only_youtube_links_give_an_id() {
        for link in [
            "dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PLabcdefghijkl",
            "youtu.be/dQw4w9WgXcQ?t=3",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
        ] {
            assert_eq!(video_id(link).unwrap(), "dQw4w9WgXcQ", "{link}");
        }
        for link in [
            "--exec=rm youtube.com",
            "https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ",
            "file://youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/playlist?list=PLabcdefghijkl",
        ] {
            assert!(video_id(link).is_err(), "{link}");
        }
    }

    fn pick(tracks: Vec<Track>) -> (Cues, String, Vec<String>) {
        let mut loaded = Vec::new();
        let found = best_captions(tracks, "en", 600, |url| {
            loaded.push(url.to_string());
            Ok(match url {
                "full" => cues((0..600).step_by(10)),
                "half" => cues((0..300).step_by(10)),
                _ => Vec::new(),
            })
        });
        let (got, language) = found.unwrap().unwrap();
        (got, language, loaded)
    }

    #[test]
    fn caption_choice() {
        // full human captions need one download
        let (_, _, loaded) = pick(vec![track("en", true, "half"), track("en-GB", false, "full")]);
        assert_eq!(loaded, ["full"]);
        // human captions that stop early lose to full automatic ones
        let (got, _, _) = pick(vec![track("en", false, "half"), track("en", true, "full")]);
        assert_eq!(got.len(), 60);
        // the wanted language goes first, another one is better than none
        let (_, language, loaded) = pick(vec![track("de", false, "full"), track("en", true, "half")]);
        assert_eq!((language.as_str(), loaded.len()), ("en", 1));
        assert_eq!(pick(vec![track("de", false, "full")]).1, "de");
    }

    #[test]
    fn translations_and_other_hosts_are_left_out() {
        let format = |url: &str| serde_json::json!([{"ext": "json3", "url": url}]);
        let info = serde_json::json!({
            "subtitles": {
                "live_chat": format("https://www.youtube.com/a"),
                "fr": format("https://evil.example/a"),
            },
            "automatic_captions": {
                "en-orig": format("https://www.youtube.com/api/timedtext?lang=en"),
                "es": format("https://www.youtube.com/api/timedtext?lang=en&tlang=es"),
            },
        });
        let tracks = ytdlp_tracks(&info);
        assert_eq!(tracks.len(), 1);
        assert_eq!((tracks[0].language.as_str(), tracks[0].automatic), ("en", true));
    }

    #[test]
    fn watch_page_tracks_with_nested_lists() {
        let html = r#"x"captionTracks":[{"baseUrl":"https://www.youtube.com/api?a=1\u0026b=2","name":{"runs":[{"text":"English"}]},"languageCode":"en","kind":"asr"}],"more":[]"#;
        let tracks = page_tracks(html);
        assert_eq!(tracks[0].url, "https://www.youtube.com/api?a=1&b=2");
        assert!(tracks[0].automatic);
    }

    #[cfg(unix)]
    #[test]
    fn a_warning_alone_is_not_a_block() {
        use std::os::unix::fs::PermissionsExt;
        let fake = |script: &str| {
            let path = std::env::temp_dir().join(format!("fake-ytdlp-{}", crate::db::new_id()));
            std::fs::write(&path, format!("#!/bin/sh\necho 'WARNING: try again later' >&2\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path.to_string_lossy().into_owned()
        };
        let worked = fake("echo '{\"duration\": 5}'");
        let failed = fake("exit 1");
        let (info, refused) = describe(&worked, "dQw4w9WgXcQ").unwrap();
        assert!(refused && info["duration"] == 5);
        // ...but with no captions to show for it, it is one
        assert!(matches!(from_ytdlp(&worked, "dQw4w9WgXcQ", "en"), Err(Fail::Blocked)));
        assert!(matches!(describe(&failed, "dQw4w9WgXcQ"), Err(Fail::Blocked)));
        let _ = (std::fs::remove_file(worked), std::fs::remove_file(failed));
    }

    #[test]
    fn captions_keep_times_and_chapters() {
        let json = r#"{"events":[{"tStartMs":1000,"segs":[{"utf8":"hello"},{"utf8":"\nthere"}]},
            {"tStartMs":5000},{"tStartMs":40000,"segs":[{"utf8":"again"}]}]}"#;
        let chapters = vec![(0, "Start".to_string()), (40, "Next".to_string())];
        assert_eq!(
            paragraphs(json3_cues(json).unwrap(), chapters),
            "== Start ==\n[0:01] hello there\n== Next ==\n[0:40] again"
        );
        assert!(json3_cues(r#"{"events":[{"tStartMs":1"#).is_err());
        assert!(json3_cues("").unwrap().is_empty());
        let xml = r#"<text start="750.2">a &amp; b</text><text start="3723">c</text>"#;
        assert_eq!(paragraphs(timedtext_cues(xml), Vec::new()), "[12:30] a & b\n[1:02:03] c");
    }

    #[test]
    fn gaps_anywhere_are_found() {
        assert_eq!(gaps(&cues([200, 210]), 600), [(0, 200), (210, 600)]);
    }

    #[test]
    fn pace_stays_below_the_limits() {
        let now = 1_000_000.0;
        let meter = |log| Meter { log };
        // a short gap is waited out
        assert_eq!(meter(vec![entry(now - 5.0, "ok")]).wait(now, 15.0), Ok(10.0));
        // five in an hour is the most
        let hour = (0..5).map(|i| entry(now - 600.0 + f64::from(i), "ok")).collect();
        assert!(meter(hour).wait(now, 15.0).unwrap_err().contains("in 50 minutes"));
        // fifteen in a day is the most
        let day = (0..15).map(|i| entry(now - 80_000.0 + f64::from(i) * 4000.0, "ok")).collect();
        assert!(meter(day).wait(now, 15.0).is_err());
        // being offline does not use up the limit
        let offline = (0..9).map(|i| entry(now - 600.0 + f64::from(i), "offline")).collect();
        assert_eq!(meter(offline).wait(now, 15.0), Ok(0.0));
    }

    #[test]
    fn a_block_pauses_longer_each_time_and_lowers_the_limit() {
        let now = 1_000_000.0;
        let mut meter = Meter { log: vec![entry(now, "failed")] };
        meter.finish("blocked");
        assert_eq!(meter.paused_until(), now + HOUR);
        meter.log.push(entry(now + HOUR, "failed"));
        meter.finish("blocked");
        assert_eq!(meter.paused_until(), now + HOUR + 2.0 * HOUR);
        assert_eq!(meter.per_hour(now + HOUR), 3);
        assert_eq!(meter.per_hour(now + 2.0 * DAY), VIDEOS_PER_HOUR);
        meter.log.push(entry(now + 4.0 * HOUR, "ok"));
        assert_eq!(meter.paused_until(), 0.0);
    }

    #[test]
    fn history_survives_runs_and_damage() {
        let dir = std::env::temp_dir().join(format!("cortex-meter-{}", crate::db::new_id()));
        let path = history_file(dir.clone());
        let quiet = |_: &str| {};
        assert!(paced(&path, &quiet, || Err::<(), _>(Fail::Blocked)).is_err());
        let again = paced(&path, &quiet, || -> std::result::Result<(), Fail> {
            panic!("a blocked network must not be asked")
        });
        assert!(again.unwrap_err().to_string().contains("blocked this network"));
        std::fs::write(&path, "damaged").unwrap();
        assert!(paced(&path, &quiet, || Ok(())).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Asks YouTube for one video:
    /// `CORTEX_YT_URL=... cargo test -- --ignored youtube_real --nocapture`.
    #[test]
    #[ignore]
    fn youtube_real() {
        let url = std::env::var("CORTEX_YT_URL").expect("set CORTEX_YT_URL");
        let dir = std::env::temp_dir().join(format!("cortex-yt-real-{}", crate::db::new_id()));
        let (text, note) = transcript(&url, "en", &history_file(dir.clone()), &|m| println!("{m}")).unwrap();
        println!("{note:?}\n{}", text.chars().take(600).collect::<String>());
        assert!(text.contains('['));
        let _ = std::fs::remove_dir_all(dir);
    }
}
