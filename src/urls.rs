//! Post-link detection + canonicalization for Instagram and Threads (PLAN §5).
//!
//! Named `urls` (not `url`) to avoid clashing with the `url` crate.
//!
//! Routing keys on [`Platform`] (parsed from the link host), never on the
//! shortcode — Instagram and Threads share the same base64url shortcode
//! alphabet, so a bare code is not self-describing and could collide.

use regex::Regex;
use std::sync::LazyLock;
use url::Url;

/// Which platform a detected link belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Instagram,
    Threads,
}

impl Platform {
    /// Short namespace for the dedup key, so an identical shortcode on both
    /// platforms doesn't falsely dedup across them.
    pub fn dedup_prefix(self) -> &'static str {
        match self {
            Platform::Instagram => "ig",
            Platform::Threads => "th",
        }
    }

    /// Namespaced dedup key for a shortcode (claimed on enqueue, forgotten on
    /// failure — see [`crate::dedup`]).
    pub fn dedup_key(self, shortcode: &str) -> String {
        format!("{}:{}", self.dedup_prefix(), shortcode)
    }

    /// Caption-header emoji for this platform.
    pub fn emoji(self) -> &'static str {
        match self {
            Platform::Instagram => "📷",
            Platform::Threads => "🧵",
        }
    }

    pub fn profile_url(self, username: &str) -> Option<Url> {
        let username = profile_username(username)?;
        let url = match self {
            Self::Instagram => format!("https://www.instagram.com/{username}/"),
            Self::Threads => format!("https://www.threads.com/@{username}"),
        };
        Url::parse(&url).ok()
    }

    /// Human label for user-facing failure copy ("Instagram may be …").
    pub fn label(self) -> &'static str {
        match self {
            Platform::Instagram => "Instagram",
            Platform::Threads => "Threads",
        }
    }
}

/// Validate a profile handle before putting it in a URL path segment.
pub(crate) fn profile_username(username: &str) -> Option<&str> {
    let username = username.trim();
    let username = username.strip_prefix('@').unwrap_or(username);
    (!matches!(username, "" | "." | "..")
        && username
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.')))
    .then_some(username)
}

/// The upstream resource identified by a detected link. Direct post links are
/// immediately canonical; Threads share aliases must be resolved by the worker
/// before extraction because their token is not the post shortcode; Instagram
/// stories (a single story item, or a highlight collection) are canonical but
/// route to a different extractor chain — they are login-walled logged-out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Post {
        canonical_url: String,
        shortcode: String,
    },
    ThreadsShare {
        share_url: String,
        token: String,
    },
    InstagramShare {
        share_url: String,
        token: String,
    },
    /// An Instagram story item (`id` = the numeric story media id) or a
    /// highlight collection (`id` = `highlight-<id>`). Distinct namespace from
    /// post shortcodes: digits are valid shortcode characters too.
    Story {
        canonical_url: String,
        id: String,
    },
}

impl LinkTarget {
    pub fn url(&self) -> &str {
        match self {
            Self::Post { canonical_url, .. } => canonical_url,
            Self::ThreadsShare { share_url, .. } => share_url,
            Self::InstagramShare { share_url, .. } => share_url,
            Self::Story { canonical_url, .. } => canonical_url,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Post { shortcode, .. } => shortcode,
            Self::ThreadsShare { token, .. } => token,
            Self::InstagramShare { token, .. } => token,
            Self::Story { id, .. } => id,
        }
    }

    pub fn dedup_key(&self, platform: Platform) -> String {
        match self {
            Self::Post { shortcode, .. } => platform.dedup_key(shortcode),
            Self::ThreadsShare { token, .. } => format!("th-share:{token}"),
            Self::InstagramShare { token, .. } => format!("ig-share:{token}"),
            Self::Story { id, .. } => format!("ig-story:{id}"),
        }
    }

    fn kind_tag(&self) -> u8 {
        match self {
            Self::Post { .. } => 0,
            Self::ThreadsShare { .. } => 1,
            Self::Story { .. } => 2,
            Self::InstagramShare { .. } => 3,
        }
    }
}

/// A detected Instagram or Threads link and the target it identifies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedLink {
    pub platform: Platform,
    pub target: LinkTarget,
}

impl DetectedLink {
    pub fn dedup_key(&self) -> String {
        self.target.dedup_key(self.platform)
    }
}

/// Matches instagram.com / instagr.am post / reel / tv links, with an optional
/// `username/` segment, capturing the shortcode. Trailing query/path is ignored.
static IG_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:www\.|m\.)?(?:instagram\.com|instagr\.am)/(?:([A-Za-z0-9_.]+)/)?(?:p|reel|reels|tv)/([A-Za-z0-9_-]+)",
    )
    .expect("valid IG url regex")
});

/// Matches threads.com / threads.net post links `/@username/post/<CODE>`,
/// capturing the username (1) and the shortcode (2). Trailing `/embed`, query
/// (`?xmt=…`), and fragment stop at the shortcode class, so the canonical URL is
/// rebuilt clean (tracking params dropped) from the two captures.
static THREADS_POST_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:www\.)?threads\.(?:com|net)/@([A-Za-z0-9_.]+)/post/([A-Za-z0-9_-]+)",
    )
    .expect("valid Threads url regex")
});

/// Matches Threads share aliases `/share/<TOKEN>`. The token only identifies
/// the redirect alias; the worker resolves it to the real post shortcode.
static THREADS_SHARE_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?threads\.(com|net)/share/([A-Za-z0-9_-]+)")
        .expect("valid Threads share url regex")
});

/// Matches Instagram story links `/stories/<username>/<numeric id>` — a single
/// story item — and `/stories/highlights/<numeric id>` (the username slot holds
/// the literal `highlights`). Captures the username (1) and the id (2). The
/// bare story tray (`/stories/<username>/`, no id) is deliberately not matched.
static IG_STORY_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.|m\.)?instagram\.com/stories/([A-Za-z0-9_.]+)/(\d+)")
        .expect("valid IG story url regex")
});

/// Matches Instagram share aliases `/share/<TOKEN>` or `/share/(p|reel|reels|tv)/<TOKEN>`.
static IG_SHARE_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:www\.|m\.)?(?:instagram\.com|instagr\.am)/share/(?:(p|reel|reels|tv)/)?([A-Za-z0-9_-]+)",
    )
    .expect("valid IG share url regex")
});

static IG_HINT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)instagr").expect("valid IG hint regex"));
static STORY_HINT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)/stories/").expect("valid story hint regex"));
static THREADS_HINT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)threads\.").expect("valid Threads hint regex"));
static SHARE_HINT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)/share/").expect("valid share hint regex"));

fn already_seen(out: &[DetectedLink], platform: Platform, kind_tag: u8, id: &str) -> bool {
    out.iter()
        .any(|l| l.platform == platform && l.target.kind_tag() == kind_tag && l.target.id() == id)
}

/// Find all Instagram + Threads post links in a blob of text, de-duplicated by
/// (platform, shortcode) — first occurrence wins. The handler feeds this the
/// message text plus any entity URLs (PLAN §5).
pub fn find_links(text: &str) -> Vec<DetectedLink> {
    if !text.contains("://") {
        return Vec::new();
    }
    let has_ig = IG_HINT_RE.is_match(text);
    let has_threads = THREADS_HINT_RE.is_match(text);
    if !has_ig && !has_threads {
        return Vec::new();
    }

    let mut out: Vec<DetectedLink> = Vec::new();
    if has_ig {
        for caps in IG_URL_RE.captures_iter(text) {
            if caps
                .get(1)
                .is_some_and(|u| u.as_str().eq_ignore_ascii_case("share"))
            {
                continue;
            }
            let Some(sc) = caps.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            if !already_seen(&out, Platform::Instagram, 0, sc) {
                out.push(DetectedLink {
                    platform: Platform::Instagram,
                    target: LinkTarget::Post {
                        canonical_url: post_url(sc),
                        shortcode: sc.to_string(),
                    },
                });
            }
        }
        if STORY_HINT_RE.is_match(text) {
            for caps in IG_STORY_URL_RE.captures_iter(text) {
                let Some(m) = caps.get(0).filter(|m| has_token_boundary(text, m.end())) else {
                    continue;
                };
                let _ = m;
                let user = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
                let raw_id = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
                if raw_id.is_empty() {
                    continue;
                }
                let is_hl = user.eq_ignore_ascii_case("highlights");
                let id = if is_hl { format!("highlight-{raw_id}") } else { raw_id.to_string() };
                if !already_seen(&out, Platform::Instagram, 2, &id) {
                    let canonical_url = if is_hl { highlight_url(raw_id) } else { story_url(user, raw_id) };
                    out.push(DetectedLink {
                        platform: Platform::Instagram,
                        target: LinkTarget::Story { canonical_url, id },
                    });
                }
            }
        }
        if SHARE_HINT_RE.is_match(text) {
            for caps in IG_SHARE_URL_RE.captures_iter(text) {
                if !caps.get(0).is_some_and(|m| has_token_boundary(text, m.end())) {
                    continue;
                }
                let subpath = caps.get(1).map(|m| m.as_str());
                let Some(token) = caps.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if subpath.is_none() && is_reserved_ig_share_token(token) {
                    continue;
                }
                if !already_seen(&out, Platform::Instagram, 3, token) {
                    out.push(DetectedLink {
                        platform: Platform::Instagram,
                        target: LinkTarget::InstagramShare {
                            share_url: ig_share_url(subpath, token),
                            token: token.to_string(),
                        },
                    });
                }
            }
        }
    }

    if has_threads {
        for caps in THREADS_POST_URL_RE.captures_iter(text) {
            let user = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let Some(sc) = caps.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            if !already_seen(&out, Platform::Threads, 0, sc) {
                out.push(DetectedLink {
                    platform: Platform::Threads,
                    target: LinkTarget::Post {
                        canonical_url: threads_post_url(user, sc),
                        shortcode: sc.to_string(),
                    },
                });
            }
        }
        if SHARE_HINT_RE.is_match(text) {
            for caps in THREADS_SHARE_URL_RE.captures_iter(text) {
                if !caps.get(0).is_some_and(|m| has_token_boundary(text, m.end())) {
                    continue;
                }
                let domain = caps.get(1).map(|m| m.as_str()).unwrap_or("com");
                let Some(token) = caps.get(2).map(|m| m.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !already_seen(&out, Platform::Threads, 1, token) {
                    out.push(DetectedLink {
                        platform: Platform::Threads,
                        target: LinkTarget::ThreadsShare {
                            share_url: threads_share_url(domain, token),
                            token: token.to_string(),
                        },
                    });
                }
            }
        }
    }
    out
}

/// True when the text right after a captured token ends the URL path segment
/// (end of text, whitespace, `/`, `?`, `#`) — so a token class that stops at a
/// character boundary can't silently accept a longer, malformed token.
fn has_token_boundary(text: &str, match_end: usize) -> bool {
    text.get(match_end..)
        .and_then(|tail| tail.chars().next())
        .is_none_or(|next| next.is_whitespace() || matches!(next, '/' | '?' | '#'))
}

pub(crate) fn is_reserved_ig_share_token(token: &str) -> bool {
    token.eq_ignore_ascii_case("p")
        || token.eq_ignore_ascii_case("reel")
        || token.eq_ignore_ascii_case("reels")
        || token.eq_ignore_ascii_case("tv")
        || token.eq_ignore_ascii_case("stories")
        || token.eq_ignore_ascii_case("highlights")
        || token.eq_ignore_ascii_case("share")
}

/// Normalized Instagram share URL (always includes a trailing slash to avoid
/// Instagram's extra trailing-slash redirect hop).
pub fn ig_share_url(subpath: Option<&str>, token: &str) -> String {
    match subpath {
        Some(kind) => format!(
            "https://www.instagram.com/share/{}/{token}/",
            kind.to_ascii_lowercase()
        ),
        None => format!("https://www.instagram.com/share/{token}/"),
    }
}

/// Canonical Instagram post URL — fetched by the embed scraper (with a crawler
/// UA), yt-dlp, fallbacks, and shown in captions.
pub fn post_url(shortcode: &str) -> String {
    format!("https://www.instagram.com/p/{shortcode}/")
}

/// Canonical Instagram story-item URL. The username is required: the
/// login-backed extractors resolve it to the account's story reel and then pick
/// the item by id. Tracking params (`utm_source`, `igsh`) are dropped.
pub fn story_url(username: &str, id: &str) -> String {
    format!("https://www.instagram.com/stories/{username}/{id}/")
}

/// Canonical Instagram highlight URL.
pub fn highlight_url(id: &str) -> String {
    format!("https://www.instagram.com/stories/highlights/{id}/")
}

/// Canonical Threads post URL. The primary domain is `threads.com` (since
/// 2025-04-24); the `@username` is required to fetch the post, so it is kept,
/// while tracking params and any `/embed` suffix are dropped by rebuilding.
pub fn threads_post_url(username: &str, shortcode: &str) -> String {
    format!("https://www.threads.com/@{username}/post/{shortcode}")
}

/// Normalized Threads share URL. Keep the legacy domain when supplied so the
/// resolver safely handles its extra redirect hop.
pub fn threads_share_url(domain: &str, token: &str) -> String {
    format!("https://www.threads.{domain}/share/{token}/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str) -> Vec<String> {
        find_links(text)
            .into_iter()
            .map(|l| l.target.id().to_string())
            .collect()
    }

    fn pairs(text: &str) -> Vec<(Platform, String)> {
        find_links(text)
            .into_iter()
            .map(|l| (l.platform, l.target.id().to_string()))
            .collect()
    }

    // --- Instagram detection (unchanged behavior) ---

    #[test]
    fn plain_post() {
        assert_eq!(
            codes("look https://www.instagram.com/p/ABC123/ nice"),
            vec!["ABC123"]
        );
    }

    #[test]
    fn reel_with_query() {
        assert_eq!(
            codes("https://instagram.com/reel/DS5FFFBjQ3l/?igsh=abc%3D%3D"),
            vec!["DS5FFFBjQ3l"]
        );
    }

    #[test]
    fn username_segment() {
        assert_eq!(
            codes("https://www.instagram.com/nasa/p/C-a6bDVy7hz/"),
            vec!["C-a6bDVy7hz"]
        );
    }

    #[test]
    fn tv_and_reels_variants() {
        assert_eq!(codes("https://instagram.com/tv/AbC_dE/"), vec!["AbC_dE"]);
        assert_eq!(codes("https://instagram.com/reels/XyZ-9/"), vec!["XyZ-9"]);
    }

    #[test]
    fn short_host_and_mobile() {
        assert_eq!(codes("http://instagr.am/p/Short1/"), vec!["Short1"]);
        assert_eq!(codes("https://m.instagram.com/p/Mob2/"), vec!["Mob2"]);
    }

    #[test]
    fn dedup_same_shortcode() {
        let t = "https://instagram.com/p/SAME/ and https://www.instagram.com/p/SAME/?x=1";
        assert_eq!(codes(t), vec!["SAME"]);
    }

    #[test]
    fn multiple_distinct() {
        let t = "https://instagram.com/p/AAA/ https://instagram.com/reel/BBB/";
        assert_eq!(codes(t), vec!["AAA", "BBB"]);
    }

    #[test]
    fn ignores_non_post_paths_and_other_hosts() {
        assert!(codes("https://www.instagram.com/nasa/").is_empty());
        assert!(codes("https://example.com/p/ABC/").is_empty());
        assert!(codes("just text, no link").is_empty());
    }

    #[test]
    fn builds_canonical_urls() {
        assert_eq!(post_url("ABC"), "https://www.instagram.com/p/ABC/");
    }

    // --- Threads detection (new) ---

    #[test]
    fn threads_com_post() {
        let links = find_links("see https://www.threads.com/@zuck/post/C7UV9BwJ8qq nice");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].platform, Platform::Threads);
        assert_eq!(links[0].target.id(), "C7UV9BwJ8qq");
        assert_eq!(
            links[0].target.url(),
            "https://www.threads.com/@zuck/post/C7UV9BwJ8qq"
        );
    }

    #[test]
    fn threads_com_share_alias_is_detected() {
        let links = find_links("see https://www.threads.com/share/BAaEtHuRGL/ nice");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].platform, Platform::Threads);
        assert_eq!(
            links[0].target,
            LinkTarget::ThreadsShare {
                share_url: "https://www.threads.com/share/BAaEtHuRGL/".into(),
                token: "BAaEtHuRGL".into(),
            }
        );
    }

    #[test]
    fn threads_net_share_alias_keeps_legacy_host_for_resolution() {
        let links = find_links("https://threads.net/share/Legacy_1-2/");
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target.url(),
            "https://www.threads.net/share/Legacy_1-2/"
        );
        assert_eq!(links[0].dedup_key(), "th-share:Legacy_1-2");
    }

    #[test]
    fn threads_share_strips_query_and_fragment() {
        let links = find_links("https://www.threads.com/share/Token_9/?xmt=secret#fragment");
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target.url(),
            "https://www.threads.com/share/Token_9/"
        );
    }

    #[test]
    fn threads_share_aliases_dedup_by_token_across_domains() {
        let links = find_links(
            "https://threads.net/share/SAME/ https://www.threads.com/share/SAME/?xmt=tracking",
        );
        assert_eq!(links.len(), 1);
        assert!(matches!(links[0].target, LinkTarget::ThreadsShare { .. }));
    }

    #[test]
    fn threads_share_ignores_missing_token_and_unrelated_paths() {
        assert!(find_links("https://www.threads.com/share/").is_empty());
        assert!(find_links("https://www.threads.com/shared/ABC").is_empty());
        assert!(find_links("https://www.threads.com/share/BAD.token").is_empty());
        assert!(find_links("https://example.com/share/ABC").is_empty());
    }

    #[test]
    fn share_and_post_with_same_id_have_distinct_ingress_keys() {
        let links =
            find_links("https://www.threads.com/@u/post/SAME https://www.threads.com/share/SAME/");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].dedup_key(), "th:SAME");
        assert_eq!(links[1].dedup_key(), "th-share:SAME");
    }

    #[test]
    fn threads_net_legacy_domain() {
        let links = find_links("https://threads.net/@user.name/post/DAELxBhOoWc");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].platform, Platform::Threads);
        assert_eq!(links[0].target.id(), "DAELxBhOoWc");
        // Canonicalized to the current primary domain regardless of input host.
        assert_eq!(
            links[0].target.url(),
            "https://www.threads.com/@user.name/post/DAELxBhOoWc"
        );
    }

    #[test]
    fn threads_strips_tracking_and_embed_suffix() {
        // /embed suffix and the ?xmt= share tracker must not leak into the code.
        let links = find_links("https://www.threads.com/@a/post/AbC-1_d/embed?xmt=TOKEN&igshid=z");
        assert_eq!(links[0].target.id(), "AbC-1_d");
        assert_eq!(
            links[0].target.url(),
            "https://www.threads.com/@a/post/AbC-1_d"
        );
    }

    #[test]
    fn threads_ignores_profile_and_intent_urls() {
        assert!(find_links("https://www.threads.com/@someone").is_empty());
        assert!(find_links("https://www.threads.com/intent/post").is_empty());
    }

    #[test]
    fn threads_dedup_same_shortcode() {
        let t = "https://threads.com/@u/post/SAME and https://www.threads.net/@u/post/SAME?xmt=1";
        assert_eq!(codes(t), vec!["SAME"]);
    }

    #[test]
    fn threads_builds_canonical_url() {
        assert_eq!(
            threads_post_url("nasa", "ABC"),
            "https://www.threads.com/@nasa/post/ABC"
        );
    }

    // --- Cross-platform: same shortcode on both must NOT collide ---

    #[test]
    fn ig_and_threads_same_shortcode_are_distinct() {
        let t = "https://instagram.com/p/SAME/ and https://threads.com/@u/post/SAME";
        let got = pairs(t);
        assert_eq!(got.len(), 2);
        assert!(got.contains(&(Platform::Instagram, "SAME".to_string())));
        assert!(got.contains(&(Platform::Threads, "SAME".to_string())));
    }

    #[test]
    fn dedup_keys_are_namespaced_per_platform() {
        assert_eq!(Platform::Instagram.dedup_key("SAME"), "ig:SAME");
        assert_eq!(Platform::Threads.dedup_key("SAME"), "th:SAME");
        assert_ne!(
            Platform::Instagram.dedup_key("SAME"),
            Platform::Threads.dedup_key("SAME")
        );
    }
}

#[cfg(test)]
mod story_tests {
    use super::*;

    #[test]
    fn story_item_link_is_detected_as_story_target() {
        let links = find_links(
            "https://www.instagram.com/stories/nasa/3570766765028588805/?utm_source=ig_story_item_share&igsh=abc",
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].platform, Platform::Instagram);
        assert_eq!(
            links[0].target,
            LinkTarget::Story {
                canonical_url: "https://www.instagram.com/stories/nasa/3570766765028588805/".into(),
                id: "3570766765028588805".into(),
            }
        );
        assert_eq!(links[0].dedup_key(), "ig-story:3570766765028588805");
    }

    #[test]
    fn highlight_link_is_detected_with_its_own_identity() {
        let links = find_links("https://instagram.com/stories/highlights/17895485073021464/");
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target.url(),
            "https://www.instagram.com/stories/highlights/17895485073021464/"
        );
        assert_eq!(links[0].target.id(), "highlight-17895485073021464");
        assert_eq!(links[0].dedup_key(), "ig-story:highlight-17895485073021464");
    }

    #[test]
    fn story_links_dedup_by_id_and_stay_distinct_from_posts() {
        let t = "https://www.instagram.com/stories/a.b_c/111/ https://instagram.com/stories/a.b_c/111/?x=1 \
                 https://www.instagram.com/p/111/";
        let links = find_links(t);
        assert_eq!(
            links.len(),
            2,
            "story deduped by id; post with same digits kept"
        );
        assert!(matches!(links[0].target, LinkTarget::Post { .. }));
        assert!(matches!(links[1].target, LinkTarget::Story { .. }));
    }

    #[test]
    fn story_tray_and_malformed_story_paths_are_ignored() {
        // The bare tray (no item id) and non-numeric ids are not story links.
        assert!(find_links("https://www.instagram.com/stories/nasa/").is_empty());
        assert!(find_links("https://www.instagram.com/stories/nasa").is_empty());
        assert!(find_links("https://www.instagram.com/stories/highlights/").is_empty());
        assert!(find_links("https://www.instagram.com/stories/nasa/abc/").is_empty());
        assert!(find_links("https://example.com/stories/nasa/123/").is_empty());
    }

    #[test]
    fn story_canonical_urls() {
        assert_eq!(
            story_url("nasa", "123"),
            "https://www.instagram.com/stories/nasa/123/"
        );
        assert_eq!(
            highlight_url("456"),
            "https://www.instagram.com/stories/highlights/456/"
        );
    }

    #[test]
    fn ig_share_alias_is_detected() {
        let links = find_links("see https://www.instagram.com/share/FcybFpiAI nice");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].platform, Platform::Instagram);
        assert_eq!(
            links[0].target,
            LinkTarget::InstagramShare {
                share_url: "https://www.instagram.com/share/FcybFpiAI/".into(),
                token: "FcybFpiAI".into(),
            }
        );
        assert_eq!(links[0].dedup_key(), "ig-share:FcybFpiAI");
    }

    #[test]
    fn ig_share_typed_subpath_is_detected() {
        let links = find_links("https://www.instagram.com/share/reel/BA123/?igsh=x");
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target,
            LinkTarget::InstagramShare {
                share_url: "https://www.instagram.com/share/reel/BA123/".into(),
                token: "BA123".into(),
            }
        );
    }

    #[test]
    fn ig_share_strips_query_and_dedups_by_token() {
        let links = find_links(
            "https://instagr.am/share/SAME https://m.instagram.com/share/SAME/?x=1",
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].dedup_key(), "ig-share:SAME");
    }

    #[test]
    fn ig_share_ignores_missing_token_and_reserved_paths() {
        assert!(find_links("https://www.instagram.com/share/").is_empty());
        assert!(find_links("https://www.instagram.com/share/p/").is_empty());
        assert!(find_links("https://www.instagram.com/share/reel/").is_empty());
        assert!(find_links("https://www.instagram.com/share/BAD.token").is_empty());
        assert!(find_links("https://example.com/share/ABC").is_empty());
    }

    #[test]
    fn ig_share_and_post_with_same_id_have_distinct_ingress_keys() {
        let links = find_links(
            "https://www.instagram.com/p/SAME/ https://www.instagram.com/share/SAME/",
        );
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].dedup_key(), "ig:SAME");
        assert_eq!(links[1].dedup_key(), "ig-share:SAME");
    }
}
