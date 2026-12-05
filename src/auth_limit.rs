//! Authentication attempt limiting (AGENTS.md §8.1, R08c-2).
//!
//! Per-user and global MS-CHAPv2 failure limits with a temporary lockout, using
//! a monotonic clock. The limiter is independent of the source IP so it also
//! works behind an SNI pass-through proxy. The tracked-username table is bounded
//! so an attacker spraying unknown usernames cannot grow it without limit.
//!
//! A parallel-safe reservation model is used: [`AuthLimiter::try_begin`]
//! atomically reserves a pending slot (per-user and global) under one lock; the
//! returned [`AttemptGuard`] records the outcome (success clears the user's
//! failures, failure increments them and may set a lockout) when dropped. This
//! prevents concurrent attempts from exceeding the limits.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pending,
    Success,
    Failure,
}

struct UserState {
    failures: u32,
    window_start: Instant,
    lockout_until: Option<Instant>,
    pending: u32,
}

impl UserState {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            window_start: now,
            lockout_until: None,
            pending: 0,
        }
    }
}

struct Inner {
    users: HashMap<String, UserState>,
    global_failures: u32,
    global_window: Instant,
    global_pending: u32,
}

/// Shared authentication attempt limiter.
pub struct AuthLimiter {
    inner: Mutex<Inner>,
    max_attempts: u32,
    lockout: Duration,
    global_max: u32,
    max_tracked: usize,
}

/// A reserved authentication attempt. Record the outcome via [`AttemptGuard::success`]
/// or [`AttemptGuard::failure`]; otherwise dropping it releases the reservation
/// without recording a failure.
pub struct AttemptGuard {
    limiter: Arc<AuthLimiter>,
    username: String,
    outcome: Outcome,
}

impl AuthLimiter {
    pub fn new(
        max_attempts: u32,
        lockout: Duration,
        global_max: u32,
        max_tracked: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                users: HashMap::new(),
                global_failures: 0,
                global_window: Instant::now(),
                global_pending: 0,
            }),
            max_attempts: max_attempts.max(1),
            lockout,
            global_max: global_max.max(1),
            max_tracked: max_tracked.max(1),
        })
    }

    /// Atomically reserve an attempt slot for `username`. Returns `None` if the
    /// user is locked out, the global limit is reached, or the table is full.
    pub fn try_begin(self: &Arc<Self>, username: &str) -> Option<AttemptGuard> {
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Reclaim inactive, expired entries so a bounded table cannot be held
        // hostage by stale (e.g. unknown-user) records.
        g.users.retain(|_, us| {
            if us.pending > 0 {
                return true;
            }
            // Never reclaim an entry that is still in a VALID lockout period,
            // even if its failure window has elapsed.
            let in_lockout = us.lockout_until.map(|lu| now < lu).unwrap_or(false);
            if in_lockout {
                return true;
            }
            let window_expired = now.duration_since(us.window_start) > self.lockout;
            !window_expired
        });
        if now.duration_since(g.global_window) > self.lockout {
            g.global_failures = 0;
            g.global_window = now;
        }
        if g.global_failures.saturating_add(g.global_pending) >= self.global_max {
            return None;
        }
        if let Some(us) = g.users.get(username) {
            if let Some(lu) = us.lockout_until {
                if now < lu {
                    return None;
                }
            }
            let expired = now.duration_since(us.window_start) > self.lockout;
            let failures = if expired { 0 } else { us.failures };
            // Per-user limit counts failures plus in-flight (pending) attempts.
            if failures.saturating_add(us.pending) >= self.max_attempts {
                return None;
            }
        } else if g.users.len() >= self.max_tracked {
            // Cannot track a new username without exceeding the bound: fail closed.
            return None;
        }
        g.global_pending = g.global_pending.saturating_add(1);
        let e = g
            .users
            .entry(username.to_string())
            .or_insert_with(|| UserState::new(now));
        e.pending = e.pending.saturating_add(1);
        Some(AttemptGuard {
            limiter: Arc::clone(self),
            username: username.to_string(),
            outcome: Outcome::Pending,
        })
    }
}

impl AttemptGuard {
    /// Record a successful authentication (clears the user's failure count).
    pub fn success(mut self) {
        self.outcome = Outcome::Success;
    }

    /// Record a failed authentication (increments failures; may set a lockout).
    pub fn failure(mut self) {
        self.outcome = Outcome::Failure;
    }
}

impl Drop for AttemptGuard {
    fn drop(&mut self) {
        let now = Instant::now();
        let lockout = self.limiter.lockout;
        let max_attempts = self.limiter.max_attempts;
        let outcome = self.outcome;
        let mut g = self.limiter.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.global_pending = g.global_pending.saturating_sub(1);
        if outcome == Outcome::Failure {
            g.global_failures = g.global_failures.saturating_add(1);
        }
        let mut remove = false;
        {
            let e = g
                .users
                .entry(self.username.clone())
                .or_insert_with(|| UserState::new(now));
            e.pending = e.pending.saturating_sub(1);
            match outcome {
                Outcome::Success => {
                    // Reset failures, but keep the entry while other attempts
                    // for this user are still in flight.
                    if e.pending == 0 {
                        remove = true;
                    } else {
                        e.failures = 0;
                    }
                }
                Outcome::Failure => {
                    if now.duration_since(e.window_start) > lockout {
                        e.failures = 0;
                        e.window_start = now;
                    }
                    e.failures = e.failures.saturating_add(1);
                    if e.failures >= max_attempts {
                        e.lockout_until = Some(now + lockout);
                    }
                }
                Outcome::Pending => {
                    // Cancelled before an outcome: drop only a fully idle entry.
                    remove = e.failures == 0 && e.pending == 0 && e.lockout_until.is_none();
                }
            }
        }
        if remove {
            g.users.remove(&self.username);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_user_lockout_after_max_attempts() {
        let l = AuthLimiter::new(3, Duration::from_secs(60), 1000, 1024);
        for _ in 0..3 {
            let g = l.try_begin("alice").expect("attempt allowed");
            g.failure();
        }
        // 4th attempt is locked out.
        assert!(
            l.try_begin("alice").is_none(),
            "locked out after 3 failures"
        );
        // A different user is unaffected.
        assert!(l.try_begin("bob").is_some());
    }

    #[test]
    fn success_clears_failures() {
        let l = AuthLimiter::new(3, Duration::from_secs(60), 1000, 1024);
        for _ in 0..2 {
            l.try_begin("alice").unwrap().failure();
        }
        l.try_begin("alice").unwrap().success();
        // Failures cleared: 3 more failures are needed to lock out again.
        for _ in 0..3 {
            assert!(l.try_begin("alice").is_some());
            l.try_begin("alice").unwrap().failure();
        }
        assert!(l.try_begin("alice").is_none());
    }

    #[test]
    fn global_limit_rejects_new_attempts() {
        let l = AuthLimiter::new(100, Duration::from_secs(60), 3, 1024);
        for _ in 0..3 {
            l.try_begin("u").unwrap().failure();
        }
        // Global failures reached: even a fresh user is rejected.
        assert!(l.try_begin("fresh").is_none());
    }

    #[test]
    fn bounded_table_rejects_unknown_when_full() {
        let l = AuthLimiter::new(100, Duration::from_secs(60), 100000, 2);
        // Hold the reservations so the entries persist.
        let g1 = l.try_begin("a").unwrap();
        let g2 = l.try_begin("b").unwrap();
        // Table full (2): a new unknown username is rejected without growing.
        assert!(l.try_begin("c").is_none());
        drop(g1);
        drop(g2);
    }

    #[test]
    fn per_user_limit_counts_pending() {
        let l = AuthLimiter::new(2, Duration::from_secs(60), 1000, 1024);
        let g1 = l.try_begin("a").unwrap(); // pending 1
        let g2 = l.try_begin("a").unwrap(); // failures 0 + pending 1 < 2 -> ok, pending 2
                                            // failures 0 + pending 2 >= 2 -> reject.
        assert!(
            l.try_begin("a").is_none(),
            "pending attempts count toward the limit"
        );
        drop(g1);
        drop(g2);
    }

    #[test]
    fn success_with_pending_keeps_entry() {
        let l = AuthLimiter::new(2, Duration::from_secs(60), 1000, 1024);
        let g1 = l.try_begin("a").unwrap(); // pending 1
        let g2 = l.try_begin("a").unwrap(); // pending 2
        g1.success(); // one still pending -> entry kept, failures reset
                      // pending (g2) = 1; a new attempt is allowed (0 + 1 < 2).
        let g3 = l.try_begin("a").unwrap();
        // pending (g2,g3) = 2; a further attempt must be rejected.
        assert!(
            l.try_begin("a").is_none(),
            "entry must persist while a reservation is in flight"
        );
        drop(g2);
        drop(g3);
    }

    #[test]
    fn lockout_reclaimed_after_expiry() {
        let l = AuthLimiter::new(1, Duration::from_millis(200), 1000, 1024);
        l.try_begin("a").unwrap().failure(); // locked
        assert!(l.try_begin("a").is_none());
        std::thread::sleep(Duration::from_millis(300));
        // Lockout expired: the inactive entry is reclaimed and the user may retry.
        assert!(l.try_begin("a").is_some(), "expired lockout is reclaimed");
    }

    #[test]
    fn global_window_recovers() {
        let l = AuthLimiter::new(100, Duration::from_millis(200), 1, 1024);
        l.try_begin("a").unwrap().failure(); // global limit reached
        assert!(l.try_begin("fresh").is_none());
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            l.try_begin("fresh").is_some(),
            "global window recovers after expiry"
        );
    }

    #[test]
    fn valid_lockout_not_reclaimed_by_window_expiry() {
        // max_attempts=2, lockout=500ms. The 2nd failure at ~t0+300ms sets
        // lockout_until = t0+800ms, while the failure window (t0+500ms) ends
        // earlier. A sweep at ~t0+600ms must NOT reclaim the still-locked entry.
        let l = AuthLimiter::new(2, Duration::from_millis(500), 1000, 1024);
        l.try_begin("a").unwrap().failure(); // t0, failures 1
        std::thread::sleep(Duration::from_millis(300));
        l.try_begin("a").unwrap().failure(); // t0+300, failures 2 -> lockout
        std::thread::sleep(Duration::from_millis(300)); // ~t0+600: window done, lockout valid
        assert!(
            l.try_begin("a").is_none(),
            "a valid lockout must not be reclaimed by window expiry"
        );
        std::thread::sleep(Duration::from_millis(300)); // ~t0+900: lockout expired
        assert!(
            l.try_begin("a").is_some(),
            "after lockout expiry the entry is reclaimed"
        );
    }

    #[test]
    fn parallel_attempts_do_not_exceed_limit() {
        let l = AuthLimiter::new(1, Duration::from_secs(60), 1, 1024);
        // First reservation consumes the only global slot.
        let g1 = l.try_begin("a");
        // A concurrent attempt must be rejected while the first is pending.
        assert!(l.try_begin("b").is_none());
        g1.unwrap().failure();
    }
}
