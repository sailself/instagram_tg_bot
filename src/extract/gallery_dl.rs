//! Conditional backend: `gallery-dl -j` for image carousels (PLAN §4.3).
//! Requires cookies, so it is only added to the chain when `IG_COOKIES_PATH` is
//! set — inactive under the cookieless-first default.

use super::{
    dedup_media, is_meta_cdn, media_by_ext, normalize_cdn_url, run_json_tool, Author, ExtractError,
    Extractor, Post,
};
use crate::urls::profile_username;
use async_trait::async_trait;
use serde_json::Value;

pub struct GalleryDlExtractor {
    path: String,
    cookies: String,
}

impl GalleryDlExtractor {
    pub fn new(path: String, cookies: String) -> Self {
        Self { path, cookies }
    }

    fn args(&self, url: &str) -> [String; 8] {
        [
            "-j".into(),
            "--cookies".into(),
            self.cookies.clone(),
            "--sleep-request".into(),
            "2.0".into(),
            // DASH output uses a synthetic ytdl: URL. Telegram needs a direct CDN file.
            "-o".into(),
            "extractor.instagram.videos=merged".into(),
            url.into(),
        ]
    }
}

#[async_trait]
impl Extractor for GalleryDlExtractor {
    fn name(&self) -> &'static str {
        "gallery-dl"
    }

    async fn extract(&self, url: &str, _shortcode: &str) -> Result<Post, ExtractError> {
        let args = self.args(url);
        let stdout = run_json_tool("gallery-dl", &self.path, &args, classify_stderr).await?;
        let value: Value = serde_json::from_slice(&stdout)
            .map_err(|e| ExtractError::Transient(format!("gallery-dl json: {e}")))?;
        parse(&value, url).ok_or(ExtractError::NotFound)
    }
}

fn classify_stderr(s: &str) -> ExtractError {
    if s.contains("401") || s.contains("403") || s.contains("login") || s.contains("challenge") {
        ExtractError::Blocked
    } else if s.contains("404") || s.contains("not found") || s.contains("does not exist") {
        ExtractError::NotFound
    } else {
        ExtractError::Transient(format!(
            "gallery-dl failed: {}",
            s.lines().last().unwrap_or("").trim()
        ))
    }
}

/// `gallery-dl -j` emits an array of `[type, url, metadata]`-ish tuples. Scan
/// each tuple for an IG CDN URL and pull caption/author from the metadata.
fn parse(v: &Value, original_url: &str) -> Option<Post> {
    let arr = v.as_array()?;
    let mut media = Vec::new();
    let mut author = Author::default();
    let mut caption = None;

    for item in arr {
        let Some(elems) = item.as_array() else { continue };
        for e in elems {
            match e {
                Value::String(s) if is_meta_cdn(s) => media.push(media_by_ext(&normalize_cdn_url(s))),
                Value::Object(o) => {
                    if caption.is_none() {
                        caption = o
                            .get("description")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                    }
                    if author.username.is_none() {
                        author.username = o
                            .get("username")
                            .and_then(Value::as_str)
                            .and_then(profile_username)
                            .or_else(|| {
                                o.get("owner")
                                    .and_then(Value::as_str)
                                    .and_then(profile_username)
                                    .filter(|owner| !owner.bytes().all(|c| c.is_ascii_digit()))
                            })
                            .map(str::to_owned);
                    }
                    if author.display_name.is_none() {
                        author.display_name = o
                            .get("fullname")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned);
                    }
                }
                _ => {}
            }
        }
    }

    if media.is_empty() {
        return None;
    }
    Some(Post {
        author,
        caption,
        media: dedup_media(media),
        original_url: original_url.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_direct_video_urls_for_instagram() {
        let extractor = GalleryDlExtractor::new("gallery-dl".into(), "cookies.txt".into());
        let args = extractor.args("https://www.instagram.com/stories/example/123/");
        assert!(args.windows(2).any(|pair| pair == ["-o", "extractor.instagram.videos=merged"]));
    }

    #[test]
    fn parses_carousel_tuples() {
        let v: Value = serde_json::from_str(
            r#"[
              [3, "https://scontent.cdninstagram.com/v/a.jpg", {"username":"bob","fullname":"Bob Example","description":"hi"}],
              [3, "https://scontent.cdninstagram.com/v/b.mp4", {"username":"bob"}]
            ]"#,
        )
        .unwrap();
        let post = parse(&v, "orig").unwrap();
        assert_eq!(post.media.len(), 2);
        assert_eq!(post.author.username.as_deref(), Some("bob"));
        assert_eq!(post.author.display_name.as_deref(), Some("Bob Example"));
        assert_eq!(post.caption.as_deref(), Some("hi"));
        assert_eq!(post.media[1].kind, crate::extract::MediaKind::Video);
    }

    #[test]
    fn numeric_owner_id_does_not_become_a_username() {
        let v = serde_json::json!([
            [3, "https://scontent.cdninstagram.com/v/a.jpg", {"owner":"1234","fullname":"Bob Example"}]
        ]);
        let post = parse(&v, "orig").unwrap();
        assert_eq!(post.author.username, None);
        assert_eq!(post.author.display_name.as_deref(), Some("Bob Example"));
    }

    #[test]
    fn classifies_login_redirect() {
        assert!(matches!(classify_stderr("http redirect to login page 403"), ExtractError::Blocked));
    }
}
