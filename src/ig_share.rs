use crate::extract::{map_status, ExtractError};
use crate::queue::ContentKind;
use crate::urls::{
    highlight_url, is_reserved_ig_share_token, post_url, profile_username, story_url,
};
use reqwest::StatusCode;
use std::collections::HashSet;
use url::Url;

const MAX_REDIRECTS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIgTarget {
    pub kind: ContentKind,
    pub canonical_url: String,
    pub id: String,
}

/// Resolve Instagram `/share/<token>` aliases without allowing reqwest to follow
/// redirects automatically. Each Location is validated before the next request.
pub struct IgShareResolver {
    http: reqwest::Client,
    user_agent: String,
}

impl IgShareResolver {
    #[cfg(test)]
    pub fn new(user_agent: String) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { http, user_agent })
    }

    pub fn with_client(http: reqwest::Client, user_agent: String) -> Self {
        Self { http, user_agent }
    }

    pub async fn resolve(&self, share_url: &str) -> Result<ResolvedIgTarget, ExtractError> {
        let mut state = RedirectState::new(share_url)?;
        loop {
            let response = self
                .http
                .get(state.request_url())
                .header(reqwest::header::USER_AGENT, &self.user_agent)
                .header(
                    reqwest::header::ACCEPT,
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )
                .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
                .send()
                .await
                .map_err(|e| ExtractError::Transient(format!("Instagram share redirect: {e}")))?;
            let status = response.status();
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            if let Some(resolved) = state.advance(status, location.as_deref())? {
                return Ok(resolved);
            }
        }
    }
}

struct RedirectState {
    current: Url,
    redirects: usize,
    seen: HashSet<String>,
}

impl RedirectState {
    fn new(share_url: &str) -> Result<Self, ExtractError> {
        let current = Url::parse(share_url)
            .map_err(|_| ExtractError::Unavailable("invalid Instagram share URL".into()))?;
        if !is_ig_share_target(&current) {
            return Err(ExtractError::Unavailable(
                "invalid Instagram share URL".into(),
            ));
        }
        let seen = HashSet::from([current.as_str().to_string()]);
        Ok(Self {
            current,
            redirects: 0,
            seen,
        })
    }

    fn request_url(&self) -> &str {
        self.current.as_str()
    }

    fn advance(
        &mut self,
        status: StatusCode,
        location: Option<&str>,
    ) -> Result<Option<ResolvedIgTarget>, ExtractError> {
        if !status.is_redirection() {
            return Err(map_status(status.as_u16()));
        }
        let location = location.ok_or_else(|| {
            ExtractError::Transient("Instagram share redirect missing Location".into())
        })?;
        let target = self
            .current
            .join(location)
            .map_err(|_| ExtractError::Transient("invalid Instagram share redirect".into()))?;
        if self.redirects >= MAX_REDIRECTS {
            return Err(ExtractError::Transient(
                "Instagram share exceeded redirect limit".into(),
            ));
        }
        self.redirects += 1;
        if !self.seen.insert(target.as_str().to_string()) {
            return Err(ExtractError::Transient(
                "Instagram share redirect loop".into(),
            ));
        }
        if let Some(resolved) = parse_ig_target(&target) {
            return Ok(Some(resolved));
        }
        if is_ig_login_redirect(&target) {
            return Err(ExtractError::Blocked);
        }
        if is_ig_share_target(&target) {
            self.current = target;
            return Ok(None);
        }
        Err(ExtractError::Transient(
            "Instagram share did not redirect to a post".into(),
        ))
    }
}

fn is_instagram_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("instagram.com")
        || host.eq_ignore_ascii_case("www.instagram.com")
        || host.eq_ignore_ascii_case("m.instagram.com")
        || host.eq_ignore_ascii_case("instagr.am")
        || host.eq_ignore_ascii_case("www.instagr.am")
}

fn is_instagram_url(target: &Url) -> bool {
    target.scheme() == "https"
        && target.port_or_known_default() == Some(443)
        && target.username().is_empty()
        && target.password().is_none()
        && target.host_str().is_some_and(is_instagram_host)
}

fn is_valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_post_kind(s: &str) -> bool {
    s.eq_ignore_ascii_case("p")
        || s.eq_ignore_ascii_case("reel")
        || s.eq_ignore_ascii_case("reels")
        || s.eq_ignore_ascii_case("tv")
}

fn is_ig_login_redirect(target: &Url) -> bool {
    is_instagram_url(target) && target.path().starts_with("/accounts/login")
}

fn parse_ig_target(target: &Url) -> Option<ResolvedIgTarget> {
    if !is_instagram_url(target) {
        return None;
    }
    let mut segs = target.path_segments()?.filter(|part| !part.is_empty());
    let s0 = segs.next()?;
    let s1 = segs.next()?;
    let s2 = segs.next();
    if segs.next().is_some() {
        return None;
    }

    match s2 {
        None => {
            if is_post_kind(s0) && is_valid_token(s1) {
                Some(ResolvedIgTarget {
                    kind: ContentKind::Post,
                    canonical_url: post_url(s1),
                    id: s1.to_string(),
                })
            } else {
                None
            }
        }
        Some(s2) => {
            if s0.eq_ignore_ascii_case("stories") {
                if s2.is_empty() || !s2.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                if s1.eq_ignore_ascii_case("highlights") {
                    Some(ResolvedIgTarget {
                        kind: ContentKind::Story,
                        canonical_url: highlight_url(s2),
                        id: format!("highlight-{s2}"),
                    })
                } else {
                    let user = profile_username(s1)?;
                    Some(ResolvedIgTarget {
                        kind: ContentKind::Story,
                        canonical_url: story_url(user, s2),
                        id: s2.to_string(),
                    })
                }
            } else if !s0.eq_ignore_ascii_case("share")
                && profile_username(s0).is_some()
                && is_post_kind(s1)
                && is_valid_token(s2)
            {
                Some(ResolvedIgTarget {
                    kind: ContentKind::Post,
                    canonical_url: post_url(s2),
                    id: s2.to_string(),
                })
            } else {
                None
            }
        }
    }
}

fn is_ig_share_target(target: &Url) -> bool {
    if !is_instagram_url(target) {
        return false;
    }
    let Some(segments) = target.path_segments() else {
        return false;
    };
    let mut segs = segments.filter(|part| !part.is_empty());
    let Some(s0) = segs.next() else {
        return false;
    };
    let Some(s1) = segs.next() else {
        return false;
    };
    let s2 = segs.next();
    if segs.next().is_some() || !s0.eq_ignore_ascii_case("share") {
        return false;
    }
    match s2 {
        None => is_valid_token(s1) && !is_reserved_ig_share_token(s1),
        Some(token) => is_post_kind(s1) && is_valid_token(token),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_EMBED_UA: &str =
        "facebookexternalhit/1.1 (+http://www.facebook.com/externalhit_uatext.php)";

    #[test]
    fn absolute_post_redirect_resolves_to_clean_post() {
        let mut state = RedirectState::new("https://www.instagram.com/share/FcybFpiAI/")
            .expect("valid test share URL");
        let resolved = state
            .advance(
                StatusCode::FOUND,
                Some("https://www.instagram.com/p/DhD-5sxmDNV/?img_index=2&lqvp=MWVyd3h1bXh6c3BhMA%3D%3D"),
            )
            .expect("valid redirect")
            .expect("post target should finish resolution");

        assert_eq!(resolved.kind, ContentKind::Post);
        assert_eq!(resolved.id, "DhD-5sxmDNV");
        assert_eq!(
            resolved.canonical_url,
            "https://www.instagram.com/p/DhD-5sxmDNV/"
        );
    }

    #[test]
    fn username_prefixed_reel_and_relative_redirects_resolve() {
        let mut state = RedirectState::new("https://www.instagram.com/share/reel/TOKEN/")
            .expect("valid typed share URL");
        let resolved = state
            .advance(StatusCode::FOUND, Some("/nasa/reel/AbC_1-2/?igsh=xyz"))
            .expect("valid relative redirect")
            .expect("post target");
        assert_eq!(resolved.kind, ContentKind::Post);
        assert_eq!(resolved.id, "AbC_1-2");
        assert_eq!(
            resolved.canonical_url,
            "https://www.instagram.com/p/AbC_1-2/"
        );
    }

    #[test]
    fn story_and_highlight_redirects_resolve_with_story_kind() {
        let mut story_state = RedirectState::new("https://www.instagram.com/share/STORY1/")
            .expect("valid share URL");
        let story = story_state
            .advance(
                StatusCode::FOUND,
                Some("https://www.instagram.com/stories/nasa/3570766765028588805/?igsh=a"),
            )
            .expect("valid story redirect")
            .expect("story target");
        assert_eq!(story.kind, ContentKind::Story);
        assert_eq!(story.id, "3570766765028588805");
        assert_eq!(
            story.canonical_url,
            "https://www.instagram.com/stories/nasa/3570766765028588805/"
        );

        let mut hl_state = RedirectState::new("https://www.instagram.com/share/HL1/")
            .expect("valid share URL");
        let hl = hl_state
            .advance(
                StatusCode::FOUND,
                Some("https://www.instagram.com/stories/highlights/17895485073021464/"),
            )
            .expect("valid highlight redirect")
            .expect("highlight target");
        assert_eq!(hl.kind, ContentKind::Story);
        assert_eq!(hl.id, "highlight-17895485073021464");
        assert_eq!(
            hl.canonical_url,
            "https://www.instagram.com/stories/highlights/17895485073021464/"
        );
    }

    #[test]
    fn intermediate_share_redirect_is_followed() {
        let mut state = RedirectState::new("https://www.instagram.com/share/FcybFpiAI/")
            .expect("valid share URL");
        assert_eq!(
            state
                .advance(
                    StatusCode::MOVED_PERMANENTLY,
                    Some("https://www.instagram.com/share/p/FcybFpiAI/"),
                )
                .expect("intermediate share hop"),
            None
        );
        let resolved = state
            .advance(
                StatusCode::FOUND,
                Some("https://www.instagram.com/p/DhD-5sxmDNV/"),
            )
            .expect("final post hop")
            .expect("resolved post");
        assert_eq!(resolved.id, "DhD-5sxmDNV");
    }

    #[test]
    fn login_redirect_is_classified_as_blocked() {
        let mut state = RedirectState::new("https://www.instagram.com/share/PRIVATE/")
            .expect("valid share URL");
        let err = state
            .advance(
                StatusCode::FOUND,
                Some("https://www.instagram.com/accounts/login/?next=%2Fshare%2FPRIVATE%2F"),
            )
            .expect_err("login redirect must map to Blocked");
        assert!(matches!(err, ExtractError::Blocked));
    }

    #[test]
    fn off_domain_http_loop_malformed_and_too_many_redirects_are_rejected() {
        for target in [
            "https://evil.example/p/CODE/",
            "https://instagram.com.evil.example/p/CODE/",
            "http://www.instagram.com/p/CODE/",
            "https://www.instagram.com:8443/p/CODE/",
            "https://attacker@www.instagram.com/p/CODE/",
            "https://www.instagram.com/share/FcybFpiAI/",
            "https://www.instagram.com/nasa/profile/",
            "https://www.instagram.com/p/BAD.CODE/",
        ] {
            let mut state = RedirectState::new("https://www.instagram.com/share/FcybFpiAI/")
                .expect("valid share URL");
            assert!(
                state.advance(StatusCode::FOUND, Some(target)).is_err(),
                "target={target}"
            );
        }

        let mut loop_state =
            RedirectState::new("https://www.instagram.com/share/ONE/").expect("valid");
        for token in ["TWO", "THREE", "FOUR"] {
            let next = format!("https://www.instagram.com/share/{token}/");
            assert_eq!(
                loop_state.advance(StatusCode::FOUND, Some(&next)).unwrap(),
                None
            );
        }
        assert!(matches!(
            loop_state.advance(StatusCode::FOUND, Some("https://www.instagram.com/p/CODE/")),
            Err(ExtractError::Transient(_))
        ));
    }

    #[test]
    fn not_found_status_maps_to_not_found() {
        let mut state = RedirectState::new("https://www.instagram.com/share/MISSING/")
            .expect("valid share URL");
        assert!(matches!(
            state.advance(StatusCode::NOT_FOUND, None),
            Err(ExtractError::NotFound)
        ));
    }

    #[tokio::test]
    #[ignore = "live Instagram share probe"]
    async fn live_sample_ig_share_resolves_with_production_client() {
        let resolver = IgShareResolver::new(TEST_EMBED_UA.into()).expect("build live client");
        let resolved = resolver
            .resolve("https://www.instagram.com/share/FcybFpiAI/")
            .await
            .expect("resolve live IG share URL");
        assert_eq!(resolved.kind, ContentKind::Post);
        assert_eq!(resolved.id, "DhD-5sxmDNV");
        assert_eq!(
            resolved.canonical_url,
            "https://www.instagram.com/p/DhD-5sxmDNV/"
        );
    }
}
