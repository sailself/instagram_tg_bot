//! Runtime configuration, loaded from the environment (see `.env.example`).
//!
//! Cookieless-first: `IG_COOKIES_PATH` and `FALLBACK_PROVIDER` are unset by
//! default, so gallery-dl and the external fallback stay inactive (PLAN §0).

use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("missing required env var: {0}")]
    MissingEnv(&'static str),

    #[error("invalid value for {var}: {msg}")]
    InvalidEnv { var: &'static str, msg: String },
}

/// A realistic desktop-Chrome UA; hot-config via `USER_AGENT` (PLAN §4.4).
/// Used for CDN media downloads.
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

/// A link-preview crawler UA; hot-config via `EMBED_USER_AGENT`. Current
/// Instagram serves browser UAs a JS-only shell with no media, but still serves
/// crawler UAs the Open Graph tags + the Polaris JSON blob (full media). The
/// embed scraper fetches the post page with THIS UA (PLAN §4.1).
const DEFAULT_EMBED_UA: &str = "facebookexternalhit/1.1 \
(+http://www.facebook.com/externalhit_uatext.php)";

/// `sec-ch-ua` client-hint matching `DEFAULT_UA`'s Chrome major. Threads serves
/// its server-rendered post JSON only to a coherent browser header set, so this
/// pairs with the desktop UA; a mismatched/crawler UA gets the empty SPA shell.
const DEFAULT_THREADS_SEC_CH_UA: &str =
    "\"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"126\", \"Google Chrome\";v=\"126\"";

const OFFICIAL_MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub bot_token: String,
    /// Base URL of a self-hosted Bot API server. `None` uses Telegram's hosted API.
    pub telegram_bot_api_url: Option<Url>,
    /// Empty => allow any chat (logged as a warning at startup).
    pub allowed_chats: Vec<i64>,
    pub temp_dir: PathBuf,
    pub cache_ttl: Duration,
    pub yt_dlp_path: String,
    pub gallery_dl_path: String,
    pub ig_cookies_path: Option<String>,
    pub threads_cookies_path: Option<String>,
    /// e.g. "embedez" | "jina"; `None` keeps the external fallback disabled.
    pub fallback_provider: Option<String>,
    pub jina_api_key: Option<String>,
    pub user_agent: String,
    /// UA for the in-process embed/post-page scrape (crawler UA; see above).
    pub embed_user_agent: String,
    /// Threads support kill-switch (default on). Gates link detection/enqueue.
    pub threads_enabled: bool,
    /// Instagram Stories kill-switch (default on). Stories are login-walled, so
    /// without `IG_COOKIES_PATH` a story link gets a "needs a login session"
    /// notice; set this off to have story links ignored entirely instead.
    pub ig_stories_enabled: bool,
    /// Max media items mirrored from one story link (highlights can hold 100).
    /// `None` = unlimited (`IG_STORY_MAX_ITEMS=0`). Default: one album (10).
    pub ig_story_max_items: Option<usize>,
    /// UA for the in-process Threads scrape — must be a real desktop-browser UA.
    /// Threads gates its server-rendered post JSON on a coherent browser header
    /// set; a crawler UA returns an empty shell. Hot-config `THREADS_USER_AGENT`.
    pub threads_user_agent: String,
    /// `sec-ch-ua` client-hint sent with the Threads scrape; keep coherent with
    /// `threads_user_agent`. Hot-config `THREADS_SEC_CH_UA`.
    pub threads_sec_ch_ua: String,
    /// Effective per-item limit for downloading and uploading a local file.
    pub max_upload_bytes: u64,
    pub queue_capacity: usize,
    pub job_timeout: Duration,
    /// Per-request timeout for Telegram Bot API calls. Must be generous: a
    /// 10-item `sendMediaGroup` (server-side URL fetches, or a multipart
    /// upload) can far outlast teloxide's 17 s default, and a client-side
    /// timeout on a request Telegram then completes anyway produces a phantom
    /// "couldn't send" failure. Hot-config `TG_SEND_TIMEOUT_SECS`.
    pub tg_send_timeout: Duration,
    pub request_pacing: Duration,
    /// Periodic liveness/metrics log interval. `None` disables it
    /// (`HEARTBEAT_SECS=0`).
    pub heartbeat: Option<Duration>,
}

impl Config {
    pub fn from_env() -> Result<Self, AppError> {
        let bot_token = req("TELEGRAM_BOT_TOKEN")?;
        let telegram_bot_api_url = telegram_bot_api_url(
            opt("TELEGRAM_BOT_API_MODE").as_deref(),
            opt("TELEGRAM_BOT_API_URL").as_deref(),
        )?;
        let configured_upload_limit = parse_u64("MAX_UPLOAD_BYTES", OFFICIAL_MAX_UPLOAD_BYTES)?;
        let max_upload_bytes =
            effective_upload_limit(configured_upload_limit, telegram_bot_api_url.is_some());
        Ok(Self {
            bot_token,
            telegram_bot_api_url,
            allowed_chats: match opt("ALLOWED_CHAT_IDS") {
                Some(s) => parse_chat_ids(&s)?,
                None => Vec::new(),
            },
            temp_dir: opt("TEMP_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("igbot")),
            cache_ttl: Duration::from_secs(parse_u64("CACHE_TTL_SECS", 1200)?),
            yt_dlp_path: opt("YT_DLP_PATH").unwrap_or_else(|| "yt-dlp".into()),
            gallery_dl_path: opt("GALLERY_DL_PATH").unwrap_or_else(|| "gallery-dl".into()),
            ig_cookies_path: opt("IG_COOKIES_PATH"),
            threads_cookies_path: opt("THREADS_COOKIES_PATH"),
            fallback_provider: opt("FALLBACK_PROVIDER").map(|s| s.to_lowercase()),
            jina_api_key: opt("JINA_API_KEY"),
            user_agent: opt("USER_AGENT").unwrap_or_else(|| DEFAULT_UA.into()),
            embed_user_agent: opt("EMBED_USER_AGENT").unwrap_or_else(|| DEFAULT_EMBED_UA.into()),
            threads_enabled: parse_bool("THREADS_ENABLED", true),
            ig_stories_enabled: parse_bool("IG_STORIES_ENABLED", true),
            ig_story_max_items: story_cap_from(parse_u64("IG_STORY_MAX_ITEMS", 10)?),
            threads_user_agent: opt("THREADS_USER_AGENT").unwrap_or_else(|| DEFAULT_UA.into()),
            threads_sec_ch_ua: opt("THREADS_SEC_CH_UA")
                .unwrap_or_else(|| DEFAULT_THREADS_SEC_CH_UA.into()),
            max_upload_bytes,
            queue_capacity: parse_u64("QUEUE_CAPACITY", 16)? as usize,
            // Must comfortably exceed a full delivery (extraction + downloads
            // + several album sends) — expiring mid-send cancels a request
            // Telegram may still complete (the phantom-failure problem).
            job_timeout: Duration::from_secs(parse_u64("JOB_TIMEOUT_SECS", 300)?),
            tg_send_timeout: Duration::from_secs(parse_u64("TG_SEND_TIMEOUT_SECS", 120)?),
            request_pacing: Duration::from_millis(parse_u64("REQUEST_PACING_MS", 1500)?),
            heartbeat: heartbeat_from_secs(parse_u64("HEARTBEAT_SECS", 3600)?),
        })
    }

    pub fn chat_allowed(&self, chat_id: i64) -> bool {
        self.allowed_chats.is_empty() || self.allowed_chats.contains(&chat_id)
    }

    /// A one-line, **secrets-free** snapshot of the runtime config for the
    /// startup log. Never emits the bot token, cookies path, or API keys — only
    /// booleans for those (see `summary_omits_secrets` test).
    pub fn summary(&self) -> String {
        let telegram_api_mode = if self.telegram_bot_api_url.is_some() {
            "local"
        } else {
            "official"
        };
        format!(
            "telegram_api={} allowed_chats={} queue_cap={} cache_ttl={}s job_timeout={}s send_timeout={}s pacing={}ms \
max_upload={}MB cookies={} fallback={} threads={} threads_cookies={} stories={} story_max={} jina_key={} heartbeat={} \
embed_ua={:?}",
            telegram_api_mode,
            self.allowed_chats.len(),
            self.queue_capacity,
            self.cache_ttl.as_secs(),
            self.job_timeout.as_secs(),
            self.tg_send_timeout.as_secs(),
            self.request_pacing.as_millis(),
            self.max_upload_bytes / (1024 * 1024),
            self.ig_cookies_path.is_some(),
            self.fallback_provider.as_deref().unwrap_or("none"),
            self.threads_enabled,
            self.threads_cookies_path.is_some(),
            self.ig_stories_enabled,
            self.ig_story_max_items
                .map_or_else(|| "unlimited".to_string(), |n| n.to_string()),
            self.jina_api_key.is_some(),
            self.heartbeat.map_or_else(|| "off".to_string(), |d| format!("{}s", d.as_secs())),
            self.embed_user_agent,
        )
    }

    /// A minimal, valid config for unit tests across modules (never reads env).
    #[cfg(test)]
    pub fn test_default() -> Self {
        Self {
            bot_token: "t".into(),
            telegram_bot_api_url: None,
            allowed_chats: vec![],
            temp_dir: PathBuf::from("."),
            cache_ttl: Duration::from_secs(1),
            yt_dlp_path: "yt-dlp".into(),
            gallery_dl_path: "gallery-dl".into(),
            ig_cookies_path: None,
            threads_cookies_path: None,
            fallback_provider: None,
            jina_api_key: None,
            user_agent: "ua".into(),
            embed_user_agent: "crawler-ua".into(),
            threads_enabled: true,
            ig_stories_enabled: true,
            ig_story_max_items: Some(10),
            threads_user_agent: "th-ua".into(),
            threads_sec_ch_ua: "th-ch".into(),
            max_upload_bytes: OFFICIAL_MAX_UPLOAD_BYTES,
            queue_capacity: 16,
            job_timeout: Duration::from_secs(300),
            tg_send_timeout: Duration::from_secs(120),
            request_pacing: Duration::from_millis(1500),
            heartbeat: Some(Duration::from_secs(3600)),
        }
    }
}

fn effective_upload_limit(configured_limit: u64, use_local_api: bool) -> u64 {
    if use_local_api {
        configured_limit
    } else {
        configured_limit.min(OFFICIAL_MAX_UPLOAD_BYTES)
    }
}

fn telegram_bot_api_url(
    mode: Option<&str>,
    endpoint: Option<&str>,
) -> Result<Option<Url>, AppError> {
    const URL_VAR: &str = "TELEGRAM_BOT_API_URL";
    let mode = mode.unwrap_or("official").trim();
    if mode.eq_ignore_ascii_case("official") {
        return Ok(None);
    }
    if !mode.eq_ignore_ascii_case("local") {
        return Err(AppError::InvalidEnv {
            var: "TELEGRAM_BOT_API_MODE",
            msg: "expected official or local".into(),
        });
    }

    let endpoint = endpoint
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(AppError::MissingEnv(URL_VAR))?;
    // Teloxide appends path segments directly, so strip trailing slashes from
    // reverse-proxy prefixes to avoid sending requests with a double slash.
    Url::parse(endpoint.trim_end_matches('/'))
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .map(Some)
        .ok_or_else(|| AppError::InvalidEnv {
            var: URL_VAR,
            msg: "expected an HTTP(S) base URL without credentials, a query, or a fragment".into(),
        })
}

/// Map `IG_STORY_MAX_ITEMS` to a cap; `0` means unlimited.
fn story_cap_from(n: u64) -> Option<usize> {
    (n > 0).then_some(n as usize)
}

fn req(var: &'static str) -> Result<String, AppError> {
    std::env::var(var)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or(AppError::MissingEnv(var))
}

fn opt(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|s| !s.trim().is_empty())
}

fn parse_u64(var: &'static str, default: u64) -> Result<u64, AppError> {
    match opt(var) {
        Some(s) => s
            .parse::<u64>()
            .map_err(|e| AppError::InvalidEnv { var, msg: e.to_string() }),
        None => Ok(default),
    }
}

/// Parse a boolean env flag. Unset → `default`; set → true unless it reads as a
/// negative (`0`/`false`/`no`/`off`). `opt` already drops empty values.
fn parse_bool(var: &str, default: bool) -> bool {
    match opt(var) {
        Some(s) => !matches!(s.to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        None => default,
    }
}

/// Map `HEARTBEAT_SECS` to an interval; `0` disables the heartbeat.
fn heartbeat_from_secs(secs: u64) -> Option<Duration> {
    (secs > 0).then(|| Duration::from_secs(secs))
}

fn parse_chat_ids(s: &str) -> Result<Vec<i64>, AppError> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(|x| {
            x.parse::<i64>().map_err(|e| AppError::InvalidEnv {
                var: "ALLOWED_CHAT_IDS",
                msg: format!("'{x}': {e}"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_mode_caps_a_large_upload_setting_at_fifty_mib() {
        let local_limit = 1_048_576_000;
        assert_eq!(
            effective_upload_limit(local_limit, false),
            OFFICIAL_MAX_UPLOAD_BYTES
        );
        assert_eq!(effective_upload_limit(local_limit, true), local_limit);
        let lower_limit = 25 * 1024 * 1024;
        assert_eq!(effective_upload_limit(lower_limit, false), lower_limit);
    }

    #[test]
    fn official_bot_api_ignores_the_local_endpoint() {
        assert_eq!(telegram_bot_api_url(None, None).unwrap(), None);
        assert_eq!(
            telegram_bot_api_url(Some("official"), Some("invalid-url")).unwrap(),
            None
        );
    }

    #[test]
    fn local_bot_api_accepts_loopback_and_proxy_prefixes() {
        for (endpoint, expected) in [
            ("http://127.0.0.1:8081/", "http://127.0.0.1:8081/"),
            (
                " https://bot.example.org/telegram// ",
                "https://bot.example.org/telegram",
            ),
        ] {
            let url = telegram_bot_api_url(Some("local"), Some(endpoint))
                .unwrap()
                .unwrap();
            assert_eq!(url.as_str(), expected);
        }
    }

    #[test]
    fn invalid_bot_api_settings_fail_without_echoing_the_endpoint() {
        assert!(matches!(
            telegram_bot_api_url(Some("offical"), None),
            Err(AppError::InvalidEnv {
                var: "TELEGRAM_BOT_API_MODE",
                ..
            })
        ));
        assert!(matches!(
            telegram_bot_api_url(Some("local"), Some(" ")),
            Err(AppError::MissingEnv("TELEGRAM_BOT_API_URL"))
        ));
        for endpoint in [
            "example.org",
            "ftp://example.org",
            "https://user:password@example.org",
            "https://example.org?key=secret",
            "https://example.org#secret",
        ] {
            let error = telegram_bot_api_url(Some("local"), Some(endpoint)).unwrap_err();
            assert!(matches!(
                error,
                AppError::InvalidEnv {
                    var: "TELEGRAM_BOT_API_URL",
                    ..
                }
            ));
            assert!(!error.to_string().contains(endpoint));
        }
    }

    #[test]
    fn chat_allowlist_empty_allows_all() {
        let c = bare();
        assert!(c.chat_allowed(123));
        assert!(c.chat_allowed(-100));
    }

    #[test]
    fn chat_allowlist_restricts() {
        let mut c = bare();
        c.allowed_chats = vec![-1001, 42];
        assert!(c.chat_allowed(42));
        assert!(c.chat_allowed(-1001));
        assert!(!c.chat_allowed(7));
    }

    #[test]
    fn parse_chat_ids_handles_spaces_and_signs() {
        assert_eq!(parse_chat_ids(" -100123 , 42 ").unwrap(), vec![-100123, 42]);
        assert!(parse_chat_ids("abc").is_err());
        assert_eq!(parse_chat_ids("").unwrap(), Vec::<i64>::new());
    }

    #[test]
    fn summary_omits_secrets() {
        let mut c = bare();
        c.bot_token = "123456:SUPER-SECRET-TOKEN".into();
        c.telegram_bot_api_url =
            Some(Url::parse("https://bot.example.org/private-prefix").unwrap());
        c.ig_cookies_path = Some("/etc/igbot/cookies-SECRET.txt".into());
        c.jina_api_key = Some("jina-key-SECRET".into());
        assert!(c.threads_cookies_path.is_none());
        c.threads_cookies_path = Some("threads-SECRET.txt".into());
        let s = c.summary();
        assert!(!s.contains("SUPER-SECRET-TOKEN"), "token leaked: {s}");
        assert!(!s.contains("private-prefix"), "API endpoint leaked: {s}");
        assert!(!s.contains("cookies-SECRET.txt"), "cookies path leaked: {s}");
        assert!(!s.contains("jina-key-SECRET"), "jina key leaked: {s}");
        // The non-secret booleans/values are still present.
        assert!(s.contains("telegram_api=local"));
        assert!(s.contains("cookies=true"));
        assert!(s.contains("jina_key=true"));
        assert!(s.contains("threads_cookies=true"));
        assert!(!s.contains("threads-SECRET"));
    }

    #[test]
    fn heartbeat_zero_disables() {
        assert_eq!(heartbeat_from_secs(0), None);
        assert_eq!(heartbeat_from_secs(3600), Some(Duration::from_secs(3600)));
    }

    fn bare() -> Config {
        Config::test_default()
    }
}

#[cfg(test)]
mod story_tests {
    use super::*;

    #[test]
    fn story_cap_zero_means_unlimited() {
        assert_eq!(story_cap_from(0), None);
        assert_eq!(story_cap_from(10), Some(10));
    }

    #[test]
    fn defaults_keep_stories_on_with_one_album_cap() {
        let c = Config::test_default();
        assert!(c.ig_stories_enabled);
        assert_eq!(c.ig_story_max_items, Some(10));
    }

    #[test]
    fn summary_reports_story_settings() {
        let mut c = Config::test_default();
        c.ig_stories_enabled = false;
        c.ig_story_max_items = Some(7);
        let s = c.summary();
        assert!(s.contains("stories=false"), "{s}");
        assert!(s.contains("story_max=7"), "{s}");
    }
}
