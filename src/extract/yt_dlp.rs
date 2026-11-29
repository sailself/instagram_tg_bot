//! SECONDARY backend: shell out to `yt-dlp -J` (PLAN §4.2). Video workhorse,
//! upstream-maintained. Weak on pure-image posts — that's why embed leads and
//! gallery-dl (cookies) backstops images.

use super::{truncate_chars, Author, ExtractError, Extractor, Media, Post};
use async_trait::async_trait;
use serde_json::Value;
use std::io::ErrorKind;
use tokio::process::Command;

pub struct YtDlpExtractor {
    path: String,
    cookies: Option<String>,
    /// Pass `--no-playlist`. For a story-*item* URL yt-dlp otherwise expands
    /// to the account's whole current story tray. Off for posts: carousels are
    /// playlists that must stay expanded.
    no_playlist: bool,
}

impl YtDlpExtractor {
    pub fn new(path: String, cookies: Option<String>) -> Self {
        Self {
            path,
            cookies,
            no_playlist: false,
        }
    }

    /// Restrict a playlist-capable URL to the single item it names.
    pub fn no_playlist(mut self) -> Self {
        self.no_playlist = true;
        self
    }

    /// The full argument vector (url last), so the invocation is unit-testable.
    fn args(&self, url: &str) -> Vec<String> {
        let mut args: Vec<String> = ["-J", "--no-warnings", "--no-progress", "--ignore-config"]
            .into_iter()
            .map(str::to_string)
            .collect();
        if self.no_playlist {
            args.push("--no-playlist".into());
        }
        if let Some(c) = &self.cookies {
            args.push("--cookies".into());
            args.push(c.clone());
        }
        args.push(url.to_string());
        args
    }
}

#[async_trait]
impl Extractor for YtDlpExtractor {
    fn name(&self) -> &'static str {
        "yt-dlp"
    }

    async fn extract(&self, url: &str, _shortcode: &str) -> Result<Post, ExtractError> {
        let mut cmd = Command::new(&self.path);
        cmd.args(self.args(url));

        let output = match cmd.output().await {
            Ok(o) => o,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(ExtractError::Unavailable(format!(
                    "yt-dlp binary not found at '{}'",
                    self.path
                )));
            }
            Err(e) => return Err(ExtractError::Transient(format!("yt-dlp spawn: {e}"))),
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
            tracing::debug!(
                code = output.status.code(),
                stderr = %truncate_chars(stderr.trim(), 300),
                "yt-dlp non-zero exit"
            );
            return Err(classify_stderr(&stderr));
        }

        tracing::debug!(stdout_bytes = output.stdout.len(), "yt-dlp ok");
        interpret_stdout(&output.stdout, url)
    }
}

/// Turn a successful (exit 0) `yt-dlp -J` run's stdout into a `Post`.
///
/// Exit 0 with no media is *not* "not found". yt-dlp prints the JSON literal
/// `null` — and, under `--no-warnings`, nothing on stderr — when its extractor
/// returns nothing; the everyday case is `--no-playlist` on an **image** story
/// item, because the Instagram story extractor is video-only. The item exists,
/// this backend just cannot produce it, so report *the backend* as unavailable
/// and let gallery-dl (or the failure copy) take it from there.
fn interpret_stdout(stdout: &[u8], url: &str) -> Result<Post, ExtractError> {
    let value: Value = serde_json::from_slice(stdout)
        .map_err(|e| ExtractError::Transient(format!("yt-dlp json: {e}")))?;
    parse_info(&value, url).ok_or_else(|| {
        ExtractError::Unavailable(
            "yt-dlp returned no media (its story extractor is video-only; image items need gallery-dl)"
                .into(),
        )
    })
}

fn classify_stderr(stderr: &str) -> ExtractError {
    if stderr.contains("login required")
        || stderr.contains("rate-limit")
        || stderr.contains("rate limit")
        || stderr.contains("requested content is not available")
        || stderr.contains("checkpoint")
        // IG's anonymous-API gate for login-walled posts: "instagram sent an
        // empty media response … use --cookies-from-browser or --cookies".
        || stderr.contains("empty media response")
        || stderr.contains("--cookies-from-browser")
    {
        ExtractError::Blocked
    } else if stderr.contains("private")
        || stderr.contains("not available")
        || stderr.contains("does not exist")
        || stderr.contains("removed")
        || stderr.contains("no video")
    {
        ExtractError::NotFound
    } else {
        ExtractError::Transient(format!("yt-dlp failed: {}", stderr.lines().last().unwrap_or("").trim()))
    }
}

fn parse_info(value: &Value, original_url: &str) -> Option<Post> {
    let mut media = Vec::new();
    let mut first_entry = None;

    // Carousel / multi-video posts come back as a playlist.
    if value.get("_type").and_then(Value::as_str) == Some("playlist") {
        if let Some(entries) = value.get("entries").and_then(Value::as_array) {
            for e in entries {
                if let Some(m) = entry_media(e) {
                    first_entry.get_or_insert(e);
                    media.push(m);
                }
            }
        }
    } else if let Some(m) = entry_media(value) {
        media.push(m);
    }

    if media.is_empty() {
        return None;
    }

    let mut author = author_of(value);
    if let Some(entry) = first_entry.filter(|_| author.username.is_none()) {
        let entry_author = author_of(entry);
        if entry_author.username.is_some() || author.display_name.is_none() {
            author = entry_author;
        }
    }
    let caption = str_field(value, &["description", "title"]);

    Some(Post {
        author,
        caption,
        media: super::dedup_media(media),
        original_url: original_url.to_string(),
    })
}

fn author_of(value: &Value) -> Author {
    let username = str_field(value, &["channel"]).or_else(|| {
        // Instagram normally supplies a numeric account ID here. Older
        // yt-dlp versions sometimes put the public username in this field.
        str_field(value, &["uploader_id"])
            .filter(|id| !id.bytes().all(|c| c.is_ascii_digit()))
    });
    Author {
        username,
        display_name: str_field(value, &["uploader"]),
    }
}

/// Direct media URL for an entry: prefer top-level `url`, else the best format.
fn best_media_url(entry: &Value) -> Option<String> {
    if let Some(u) = entry.get("url").and_then(Value::as_str) {
        if u.starts_with("http") {
            return Some(u.to_string());
        }
    }
    let formats = entry.get("formats").and_then(Value::as_array)?;
    // yt-dlp orders formats worst→best, so the last with a usable URL wins.
    formats
        .iter()
        .rev()
        .find_map(|f| f.get("url").and_then(Value::as_str))
        .map(str::to_string)
}

/// Build a `Media` for an entry, classifying image vs video from yt-dlp's
/// metadata. yt-dlp is video-centric, but image carousel children must not be
/// sent as video (Telegram rejects a still image sent via `send_video`).
fn entry_media(entry: &Value) -> Option<Media> {
    let url = best_media_url(entry)?;
    let ext = entry
        .get("ext")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let vcodec = entry.get("vcodec").and_then(Value::as_str).unwrap_or("");
    let is_image = matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "heic" | "gif")
        || (vcodec == "none" && !ext.is_empty());
    Some(if is_image {
        Media::image(url)
    } else {
        Media::video(url)
    })
}

fn str_field(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        v.get(*k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_reel() {
        let v: Value = serde_json::from_str(
            r#"{"description":"cap","channel":"bob","uploader":"Bob Example","uploader_id":"1234","url":"https://scontent.cdninstagram.com/v/r.mp4","formats":[]}"#,
        )
        .unwrap();
        let post = parse_info(&v, "orig").unwrap();
        assert_eq!(post.author.username.as_deref(), Some("bob"));
        assert_eq!(post.author.display_name.as_deref(), Some("Bob Example"));
        assert_eq!(post.media.len(), 1);
        assert!(post.media[0].url.ends_with("r.mp4"));
    }

    #[test]
    fn picks_best_format_when_no_top_url() {
        let v: Value = serde_json::from_str(
            r#"{"description":"c","uploader":"u","formats":[{"url":"https://x/lo.mp4"},{"url":"https://x/hi.mp4"}]}"#,
        )
        .unwrap();
        let post = parse_info(&v, "orig").unwrap();
        assert!(post.media[0].url.ends_with("hi.mp4"));
    }

    #[test]
    fn parses_playlist_carousel() {
        let v: Value = serde_json::from_str(
            r#"{"_type":"playlist","uploader":"u","title":"t","entries":[
                {"url":"https://x/a.mp4","channel":"u","uploader":"Example User"},{"url":"https://x/b.mp4"}]}"#,
        )
        .unwrap();
        let post = parse_info(&v, "orig").unwrap();
        assert_eq!(post.media.len(), 2);
        assert_eq!(post.author.username.as_deref(), Some("u"));
        assert_eq!(post.author.display_name.as_deref(), Some("Example User"));
    }

    #[test]
    fn mixed_carousel_classifies_image_and_video() {
        let v: Value = serde_json::from_str(
            r#"{"_type":"playlist","uploader":"u","entries":[
                {"url":"https://x/a.jpg","ext":"jpg"},
                {"url":"https://x/b.mp4","ext":"mp4"}]}"#,
        )
        .unwrap();
        let post = parse_info(&v, "orig").unwrap();
        assert_eq!(post.media.len(), 2);
        assert_eq!(post.media[0].kind, crate::extract::MediaKind::Image);
        assert_eq!(post.media[1].kind, crate::extract::MediaKind::Video);
    }

    #[test]
    fn no_media_returns_none() {
        let v: Value = serde_json::from_str(r#"{"description":"c","formats":[]}"#).unwrap();
        assert!(parse_info(&v, "orig").is_none());
    }

    #[test]
    fn stderr_classification() {
        assert!(matches!(classify_stderr("error: login required"), ExtractError::Blocked));
        assert!(matches!(classify_stderr("this post is private"), ExtractError::NotFound));
        assert!(matches!(classify_stderr("some weird error"), ExtractError::Transient(_)));
        // IG's anonymous gate for login-walled posts must read as Blocked, not
        // a generic Transient (which would mis-message users as rate-limited).
        assert!(matches!(
            classify_stderr("instagram sent an empty media response. use --cookies-from-browser or --cookies"),
            ExtractError::Blocked
        ));
    }
}

#[cfg(test)]
mod story_tests {
    use super::*;

    #[test]
    fn empty_result_is_backend_unavailable_not_not_found() {
        // yt-dlp prints the JSON literal `null` and exits 0 when its extractor
        // returns nothing — e.g. `--no-playlist` on an *image* story item, since
        // the story extractor is video-only. The item exists; yt-dlp just can't
        // produce it. That must not read as "not found / expired".
        for stdout in [&b"null\n"[..], br#"{"_type":"playlist","entries":[]}"#] {
            match interpret_stdout(stdout, "u") {
                Err(ExtractError::Unavailable(msg)) => {
                    assert!(msg.contains("gallery-dl"), "operator hint missing: {msg}")
                }
                other => panic!("expected Unavailable, got {other:?}"),
            }
        }
        // Garbage is still a transient parse error; a real reel still parses.
        assert!(matches!(
            interpret_stdout(b"not json", "u"),
            Err(ExtractError::Transient(_))
        ));
        assert!(interpret_stdout(
            br#"{"uploader":"bob","url":"https://scontent.cdninstagram.com/v/r.mp4","formats":[]}"#,
            "u"
        )
        .is_ok());
    }

    #[test]
    fn no_playlist_flag_is_opt_in() {
        // Post chain: playlists (carousels) must stay expanded.
        let plain = YtDlpExtractor::new("yt-dlp".into(), None);
        assert!(!plain.args("u").iter().any(|a| a == "--no-playlist"));
        // Story chain: a story-item URL would otherwise expand to the whole tray.
        let story = YtDlpExtractor::new("yt-dlp".into(), Some("c.txt".into())).no_playlist();
        let args = story.args("u");
        assert!(args.iter().any(|a| a == "--no-playlist"));
        assert!(args
            .windows(2)
            .any(|w| w[0] == "--cookies" && w[1] == "c.txt"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("u"),
            "url is the final argument"
        );
    }
}
