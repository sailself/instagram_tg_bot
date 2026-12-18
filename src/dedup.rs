//! In-memory TTL dedup so the same shortcode isn't re-fetched within a window
//! (PLAN §4.6). Backed by a `Mutex<HashMap<String, Instant>>`; cheap to clone
//! and synchronous (microsecond-scale, zero background worker threads).
//!
//! A claim is taken when a job is enqueued and **released on failure** (or if
//! the job is never enqueued), so a transient failure doesn't block retries for
//! the whole TTL — only a *successfully delivered* post stays deduped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_CAPACITY: usize = 10_000;

#[derive(Clone)]
pub struct Dedup {
    inner: Arc<Mutex<HashMap<String, Instant>>>,
    ttl: Duration,
}

impl Dedup {
    pub fn new(ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    /// Atomically claim a shortcode. Returns `true` if it was **already**
    /// claimed (caller should skip); `false` if this call claimed it.
    pub fn seen_or_claim(&self, shortcode: &str) -> bool {
        self.seen_or_claim_at(shortcode, Instant::now())
    }

    fn seen_or_claim_at(&self, shortcode: &str, now: Instant) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(exp) = map.get_mut(shortcode) {
            if *exp > now {
                return true;
            }
            // Expired entry: refresh in place without allocating a new key.
            *exp = now + self.ttl;
            return false;
        }
        if map.len() >= MAX_CAPACITY {
            map.retain(|_, exp| *exp > now);
            if map.len() >= MAX_CAPACITY {
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, exp)| *exp)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
            }
        }
        map.insert(shortcode.to_owned(), now + self.ttl);
        false
    }

    /// Release a claim so the shortcode can be retried (on failure, or when a
    /// job couldn't be enqueued).
    pub fn forget(&self, shortcode: &str) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(shortcode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_is_idempotent_and_releasable() {
        let d = Dedup::new(Duration::from_secs(60));
        assert!(!d.seen_or_claim("a"), "first claim should win");
        assert!(d.seen_or_claim("a"), "second claim should see it");
        d.forget("a");
        assert!(!d.seen_or_claim("a"), "after forget it is claimable again");
    }

    #[test]
    fn expired_claim_can_be_reclaimed() {
        let d = Dedup::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert!(!d.seen_or_claim_at("a", t0));
        assert!(d.seen_or_claim_at("a", t0 + Duration::from_secs(5)));
        assert!(!d.seen_or_claim_at("a", t0 + Duration::from_secs(10)));
    }

    #[test]
    fn capacity_bound_evicts_oldest() {
        let d = Dedup::new(Duration::from_secs(600));
        let t0 = Instant::now();
        for i in 0..MAX_CAPACITY {
            assert!(!d.seen_or_claim_at(&format!("k{i}"), t0 + Duration::from_millis(i as u64)));
        }
        assert!(!d.seen_or_claim_at("overflow", t0 + Duration::from_secs(20)));
        let map = d.inner.lock().unwrap();
        assert_eq!(map.len(), MAX_CAPACITY);
        assert!(!map.contains_key("k0"), "oldest entry should be evicted");
        assert!(map.contains_key("overflow"));
    }
}
