//! Unified host authentication brute-force rate limiter & automatic 6-digit PIN rotation guard.
//!
//! Shared across all Host authentication entrypoints (QUIC desktop/headless & WebSocket E2EE)
//! so an attacker cannot bypass limits by switching transports or distributing attempts across IPs.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// Failure window after which per-source failure streaks expire automatically.
const FAILURE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Maximum number of distinct source keys retained in memory (prevents memory DoS).
const MAX_TRACKED_SOURCES: usize = 512;

/// Default number of global consecutive wrong-PIN attempts before rotating the 6-digit PIN.
pub const DEFAULT_PIN_ROTATE_THRESHOLD: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthFailureOutcome {
    /// Progressive cooldown applied to this source (if threshold >= 3 reached).
    pub backoff: Option<Duration>,
    /// `true` when global consecutive failures hit the rotation threshold and PIN must rotate.
    pub rotate_pin: bool,
    /// Current global consecutive failure count (post-rotation resets to 0).
    pub global_failures: u32,
}

struct SourceFailureState {
    failures: u32,
    last_failed_at: Instant,
    locked_until: Option<Instant>,
}

struct Inner {
    sources: HashMap<String, SourceFailureState>,
    global_pin_failures: u32,
    global_last_failed_at: Option<Instant>,
}

/// Thread-safe brute-force guard enforcing per-source exponential backoff and global PIN rotation.
pub struct AuthRateLimiter {
    inner: Mutex<Inner>,
    rotate_threshold: u32,
}

impl AuthRateLimiter {
    pub fn new() -> Self {
        Self::with_rotate_threshold(DEFAULT_PIN_ROTATE_THRESHOLD)
    }

    pub fn with_rotate_threshold(rotate_threshold: u32) -> Self {
        Self {
            inner: Mutex::new(Inner {
                sources: HashMap::new(),
                global_pin_failures: 0,
                global_last_failed_at: None,
            }),
            rotate_threshold: rotate_threshold.max(1),
        }
    }

    /// Check whether `source_key` is currently allowed to attempt authentication.
    /// Returns `Err(remaining)` if the source is in cooldown (reject BEFORE running Argon2/PBKDF2!).
    pub fn check_allowed(&self, source_key: &str) -> Result<(), Duration> {
        self.check_allowed_at(source_key, Instant::now())
    }

    pub fn check_allowed_at(&self, source_key: &str, now: Instant) -> Result<(), Duration> {
        let mut inner = self.inner.lock();
        if let Some(entry) = inner.sources.get(source_key) {
            if let Some(until) = entry.locked_until
                && now < until
            {
                return Err(until.saturating_duration_since(now));
            }
            if now.saturating_duration_since(entry.last_failed_at) >= FAILURE_WINDOW {
                inner.sources.remove(source_key);
            }
        }
        Ok(())
    }

    /// Record an authentication failure for `source_key`.
    /// Set `counts_for_pin_rotation = true` for failed PIN/password verifications.
    pub fn record_failure(
        &self,
        source_key: &str,
        counts_for_pin_rotation: bool,
    ) -> AuthFailureOutcome {
        self.record_failure_at(source_key, counts_for_pin_rotation, Instant::now())
    }

    pub fn record_failure_at(
        &self,
        source_key: &str,
        counts_for_pin_rotation: bool,
        now: Instant,
    ) -> AuthFailureOutcome {
        let mut inner = self.inner.lock();

        // Prune stale entries when map grows large
        if inner.sources.len() >= MAX_TRACKED_SOURCES {
            inner
                .sources
                .retain(|_, v| now.saturating_duration_since(v.last_failed_at) < FAILURE_WINDOW);
            if inner.sources.len() >= MAX_TRACKED_SOURCES {
                inner.sources.clear();
            }
        }

        let entry = inner
            .sources
            .entry(source_key.to_string())
            .or_insert_with(|| SourceFailureState {
                failures: 0,
                last_failed_at: now,
                locked_until: None,
            });
        if now.saturating_duration_since(entry.last_failed_at) >= FAILURE_WINDOW {
            entry.failures = 0;
            entry.locked_until = None;
        }
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failed_at = now;

        let backoff = backoff_for_failures(entry.failures);
        entry.locked_until = backoff.map(|d| now + d);

        let mut rotate_pin = false;
        if counts_for_pin_rotation {
            if inner
                .global_last_failed_at
                .is_some_and(|t| now.saturating_duration_since(t) >= FAILURE_WINDOW)
            {
                inner.global_pin_failures = 0;
            }
            inner.global_pin_failures = inner.global_pin_failures.saturating_add(1);
            inner.global_last_failed_at = Some(now);
            if inner.global_pin_failures >= self.rotate_threshold {
                rotate_pin = true;
                inner.global_pin_failures = 0;
            }
        }

        AuthFailureOutcome {
            backoff,
            rotate_pin,
            global_failures: inner.global_pin_failures,
        }
    }

    /// Clear failure tracking for `source_key` and reset global consecutive PIN failures on success.
    pub fn record_success(&self, source_key: &str) {
        let mut inner = self.inner.lock();
        inner.sources.remove(source_key);
        inner.global_pin_failures = 0;
        inner.global_last_failed_at = None;
    }

    /// Reset global failure counter when the host user manually rotates the PIN.
    pub fn reset_global_pin_failures(&self) {
        let mut inner = self.inner.lock();
        inner.global_pin_failures = 0;
        inner.global_last_failed_at = None;
    }
}

impl Default for AuthRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

fn backoff_for_failures(failures: u32) -> Option<Duration> {
    match failures {
        0..=2 => None,
        3 => Some(Duration::from_secs(5)),
        4 => Some(Duration::from_secs(15)),
        5 => Some(Duration::from_secs(45)),
        _ => Some(Duration::from_secs(180)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progressive_backoff_and_global_pin_rotation_work() {
        let limiter = AuthRateLimiter::new();
        let t0 = Instant::now();

        // Failures 1 & 2: allowed immediately (grace for normal typos)
        assert_eq!(limiter.record_failure_at("ip-a", true, t0).backoff, None);
        assert!(limiter.check_allowed_at("ip-a", t0).is_ok());
        assert_eq!(limiter.record_failure_at("ip-a", true, t0).backoff, None);
        assert!(limiter.check_allowed_at("ip-a", t0).is_ok());

        // Failure 3: 5s cooldown
        let f3 = limiter.record_failure_at("ip-a", true, t0);
        assert_eq!(f3.backoff, Some(Duration::from_secs(5)));
        assert!(!f3.rotate_pin);
        assert!(limiter.check_allowed_at("ip-a", t0 + Duration::from_secs(2)).is_err());
        assert!(limiter.check_allowed_at("ip-a", t0 + Duration::from_secs(6)).is_ok());

        // Failure 4 from another IP -> global count reaches 4, no backoff on ip-b yet
        let f4 = limiter.record_failure_at("ip-b", true, t0 + Duration::from_secs(6));
        assert_eq!(f4.backoff, None);
        assert!(!f4.rotate_pin);

        // Failure 5 from ip-a -> 15s backoff AND global count reaches 5 -> triggers PIN auto-rotation!
        let f5 = limiter.record_failure_at("ip-a", true, t0 + Duration::from_secs(7));
        assert_eq!(f5.backoff, Some(Duration::from_secs(15)));
        assert!(f5.rotate_pin);
        assert_eq!(f5.global_failures, 0);

        // Failure 5 & 6 on ip-a -> 45s and 180s
        let f6 = limiter.record_failure_at("ip-a", true, t0 + Duration::from_secs(25));
        assert_eq!(f6.backoff, Some(Duration::from_secs(45)));
        let f7 = limiter.record_failure_at("ip-a", true, t0 + Duration::from_secs(80));
        assert_eq!(f7.backoff, Some(Duration::from_secs(180)));

        // Success clears source cooldown and resets global streak
        limiter.record_success("ip-a");
        assert!(limiter.check_allowed_at("ip-a", t0 + Duration::from_secs(81)).is_ok());
    }
}
