//! Fail-closed C1 session state machine and ownership model.
//!
//! The data-path gate is exactly the logical AND from AGENTS.md §5.4:
//! authenticated && Crypto Binding verified && LCP opened && IPCP opened &&
//! unique IP reserved && !closing. This increment models the order and gate
//! without a network: `allow_ip` is true only in `Ready` and while the session
//! is alive. All transitions are private/ordered; duplicates, out-of-order
//! events and events after Closing/Closed are errors. There is no public
//! constructor for a Ready session.
//!
//! Ownership (reviewed before real I/O): `Session` is a shared handle to an
//! immutable-generation, mutable state core. `Clone` does **not** copy the
//! phase/allowance; it shares the same core and generation. Closing/failing
//! clears `alive` on the core, so every handle (including clones) loses the
//! data-path gate immediately. Each `Session` gets a process-unique generation
//! from a counter, so a handle from a previous session cannot be mistaken for
//! the current one. A `CloseOnDrop` guard closes the shared session on early
//! drop/async cancellation, and transitions never hold a lock across `.await`.
//! No IP/credential/secret is stored here.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Init,
    Lcp,
    Authenticating,
    CryptoBinding,
    Ipcp,
    Ready,
    Closing,
    Closed,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Init => "init",
            Phase::Lcp => "lcp",
            Phase::Authenticating => "authenticating",
            Phase::CryptoBinding => "crypto_binding",
            Phase::Ipcp => "ipcp",
            Phase::Ready => "ready",
            Phase::Closing => "closing",
            Phase::Closed => "closed",
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug)]
struct SessionState {
    phase: Phase,
    alive: bool,
}

#[derive(Debug)]
struct Core {
    // Process-unique per Session instance. Clones share this value; it is
    // never reused, so an old session's handle cannot equal a new session's.
    generation: u64,
    state: Mutex<SessionState>,
}

/// Ordered session handle. Cloning shares the same core/generation and does
/// not create an independent authorization state; invalidation propagates to
/// all handles. The real client owns one logical session and may use handles
/// for read-only gate checks, but must not treat a clone as a separate
/// authenticated endpoint.
#[derive(Debug, Clone)]
pub struct Session {
    core: Arc<Core>,
}

impl Session {
    pub fn new() -> Self {
        Self {
            core: Arc::new(Core {
                generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
                state: Mutex::new(SessionState {
                    phase: Phase::Init,
                    alive: true,
                }),
            }),
        }
    }

    pub fn phase(&self) -> Phase {
        self.core.state.lock().unwrap().phase
    }

    pub fn generation(&self) -> u64 {
        self.core.generation
    }

    pub fn is_alive(&self) -> bool {
        self.core.state.lock().unwrap().alive
    }

    /// True only when every logical condition is satisfied, the session is
    /// alive, and it is not closing/closed. This is the sole data-path gate.
    pub fn allow_ip(&self) -> bool {
        let state = self.core.state.lock().unwrap();
        state.alive && state.phase == Phase::Ready
    }

    fn transition(&self, to: Phase, event: &str) -> Result<(), String> {
        let mut state = self.core.state.lock().unwrap();
        if !state.alive {
            return Err(format!(
                "{event} on a closed session (generation {})",
                self.core.generation
            ));
        }
        if matches!(state.phase, Phase::Closing | Phase::Closed) {
            return Err(format!("{event} after {} is not allowed", state.phase));
        }
        if state.phase == to {
            return Err(format!("{event} already in {}", state.phase));
        }
        let ok = matches!((state.phase, to), (Phase::Init, Phase::Lcp));
        let ok = ok || matches!((state.phase, to), (Phase::Lcp, Phase::Authenticating));
        let ok = ok
            || matches!(
                (state.phase, to),
                (Phase::Authenticating, Phase::CryptoBinding)
            );
        let ok = ok || matches!((state.phase, to), (Phase::CryptoBinding, Phase::Ipcp));
        let ok = ok || matches!((state.phase, to), (Phase::Ipcp, Phase::Ready));
        if !ok {
            return Err(format!(
                "invalid transition {} -> {} on {event}",
                state.phase, to
            ));
        }
        state.phase = to;
        Ok(())
    }

    pub fn lcp_opened(&self) -> Result<(), String> {
        self.transition(Phase::Lcp, "lcp_opened")
    }

    pub fn authentication_started(&self) -> Result<(), String> {
        self.transition(Phase::Authenticating, "authentication_started")
    }

    pub fn authentication_succeeded(&self) -> Result<(), String> {
        self.transition(Phase::CryptoBinding, "authentication_succeeded")
    }

    pub fn crypto_binding_verified(&self) -> Result<(), String> {
        self.transition(Phase::Ipcp, "crypto_binding_verified")
    }

    /// IPCP reached opened and the assigned IPv4 was reserved for this session.
    /// Only after this event is `allow_ip` true.
    pub fn ipcp_opened(&self) -> Result<(), String> {
        self.transition(Phase::Ready, "ipcp_opened")
    }

    /// Enter Closing and immediately clear the data-path gate on every handle.
    /// The caller still owns the obligation to finish the close/teardown.
    pub fn close(&self) -> Result<(), String> {
        let mut state = self.core.state.lock().unwrap();
        if matches!(state.phase, Phase::Closing | Phase::Closed) {
            return Err(format!("close after {} is not allowed", state.phase));
        }
        state.alive = false;
        state.phase = Phase::Closing;
        Ok(())
    }

    pub fn finish_close(&self) -> Result<(), String> {
        let mut state = self.core.state.lock().unwrap();
        if state.phase != Phase::Closing {
            return Err(format!(
                "finish_close requires Closing, got {}",
                state.phase
            ));
        }
        state.phase = Phase::Closed;
        Ok(())
    }

    /// Best-effort single-step close used by guards/teardown. Idempotent for
    /// already-terminal sessions; never panics.
    pub fn close_complete(&self) {
        let _ = self.close();
        let _ = self.finish_close();
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

/// Closes the shared session on drop, including async cancellation/abort and
/// early return. Use for the connection task's session owner so teardown is
/// not skipped by `?`, early returns, or task cancellation.
pub struct CloseOnDrop(Session);

impl CloseOnDrop {
    pub fn new(session: Session) -> Self {
        Self(session)
    }

    pub fn session(&self) -> &Session {
        &self.0
    }
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close_complete();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn advance_to_ready(s: Session) -> Session {
        s.lcp_opened().unwrap();
        s.authentication_started().unwrap();
        s.authentication_succeeded().unwrap();
        s.crypto_binding_verified().unwrap();
        s.ipcp_opened().unwrap();
        s
    }

    fn ready() -> Session {
        advance_to_ready(Session::new())
    }

    #[test]
    fn ip_gate_is_closed_until_ready() {
        let s = Session::new();
        assert!(!s.allow_ip());
        assert_eq!(s.phase(), Phase::Init);
        s.lcp_opened().unwrap();
        assert!(!s.allow_ip());
        s.authentication_started().unwrap();
        assert!(!s.allow_ip());
        s.authentication_succeeded().unwrap();
        assert!(!s.allow_ip());
        s.crypto_binding_verified().unwrap();
        assert!(!s.allow_ip());
        s.ipcp_opened().unwrap();
        assert!(s.allow_ip());
        assert_eq!(s.phase(), Phase::Ready);
    }

    #[test]
    fn rejects_out_of_order_and_duplicates() {
        let s = Session::new();
        assert!(s.authentication_succeeded().is_err());
        assert!(s.crypto_binding_verified().is_err());
        assert!(s.ipcp_opened().is_err());
        s.lcp_opened().unwrap();
        assert!(s.lcp_opened().is_err());
        s.authentication_started().unwrap();
        assert!(s.authentication_started().is_err());
        s.authentication_succeeded().unwrap();
        assert!(s.authentication_succeeded().is_err());
        s.crypto_binding_verified().unwrap();
        assert!(s.crypto_binding_verified().is_err());
        s.ipcp_opened().unwrap();
        assert!(s.ipcp_opened().is_err());
    }

    #[test]
    fn close_gates_ip_and_is_terminal() {
        let s = ready();
        assert!(s.allow_ip());
        s.close().unwrap();
        assert!(!s.allow_ip());
        assert_eq!(s.phase(), Phase::Closing);
        assert!(s.close().is_err());
        assert!(s.lcp_opened().is_err());
        s.finish_close().unwrap();
        assert_eq!(s.phase(), Phase::Closed);
        assert!(!s.allow_ip());
        assert!(s.finish_close().is_err());
        assert!(s.ipcp_opened().is_err());
    }

    #[test]
    fn close_from_each_non_terminal_phase() {
        let s = Session::new();
        s.close().unwrap();
        assert!(!s.allow_ip());

        let s = {
            let s = Session::new();
            s.lcp_opened().unwrap();
            s
        };
        s.close().unwrap();
        assert!(!s.allow_ip());

        let s = {
            let s = Session::new();
            s.lcp_opened().unwrap();
            s.authentication_started().unwrap();
            s.authentication_succeeded().unwrap();
            s
        };
        s.close().unwrap();
        assert!(!s.allow_ip());

        let s = {
            let s = Session::new();
            s.lcp_opened().unwrap();
            s.authentication_started().unwrap();
            s.authentication_succeeded().unwrap();
            s.crypto_binding_verified().unwrap();
            s
        };
        s.close().unwrap();
        assert!(!s.allow_ip());
    }

    #[test]
    fn clone_is_shared_handle_not_independent_state() {
        let s = ready();
        let c = s.clone();
        assert_eq!(s.generation(), c.generation());
        assert!(s.allow_ip() && c.allow_ip());

        s.close().unwrap();
        assert!(!s.allow_ip(), "original gate closed");
        assert!(!c.allow_ip(), "clone must observe invalidation immediately");
        assert_eq!(s.phase(), Phase::Closing);
        assert_eq!(c.phase(), Phase::Closing);

        s.finish_close().unwrap();
        assert_eq!(c.phase(), Phase::Closed);
        assert!(!c.allow_ip());
        assert!(c.lcp_opened().is_err(), "stale clone cannot transition");
    }

    #[test]
    fn generations_are_unique_per_session() {
        let a = ready();
        let b = ready();
        assert_ne!(a.generation(), b.generation());
        assert!(a.allow_ip() && b.allow_ip());
        // Advancing/invalidating one session does not touch the other.
        a.close().unwrap();
        assert!(!a.allow_ip());
        assert!(b.allow_ip(), "other session must remain independent");
        assert_ne!(a.generation(), b.generation());
    }

    #[test]
    fn close_on_drop_closes_shared_session() {
        let s = ready();
        let observer = s.clone();
        assert!(observer.allow_ip());
        drop(CloseOnDrop::new(s));
        assert_eq!(observer.phase(), Phase::Closed);
        assert!(!observer.allow_ip());
        assert!(!observer.is_alive());
    }

    #[test]
    fn close_on_drop_is_idempotent_on_terminal() {
        let s = ready();
        let observer = s.clone();
        s.close_complete();
        drop(CloseOnDrop::new(s));
        assert_eq!(observer.phase(), Phase::Closed);
        assert!(!observer.allow_ip());
    }

    #[tokio::test]
    async fn async_cancellation_closes_shared_session() {
        let s = ready();
        let observer = s.clone();
        assert!(observer.allow_ip());

        // The task owns the session in a CloseOnDrop guard and parks on an
        // await point. Aborting it drops the guard, which must close the shared
        // core and invalidate the observer handle.
        // The task owns the session in a CloseOnDrop guard, signals that it has
        // parked, and is then aborted. Dropping the future must drop the guard
        // and close the shared core, invalidating the observer handle.
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _guard = CloseOnDrop::new(s);
            started_tx.send(()).ok();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        started_rx
            .await
            .expect("task must start and create the guard");
        handle.abort();
        assert!(handle.await.is_err(), "task should be cancelled");

        assert_eq!(observer.phase(), Phase::Closed);
        assert!(!observer.allow_ip());
        assert!(!observer.is_alive());
    }
}
