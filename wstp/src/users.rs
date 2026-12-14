//! E2 minimal public-key user management (independent crate only).
//!
//! Authentication (does this SPKI belong to an enabled user/key?) is
//! separated from service authorization (may that user use service X?).
//! The store is immutable-snapshot based: mutations build and validate
//! a candidate snapshot, then swap atomically under a short lock with a
//! monotonically increasing generation. An invalid candidate is
//! rejected and the previous snapshot remains active.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub name: String,
    /// Enabled SPKI DER keys for this user.
    pub keys: Vec<Vec<u8>>,
    /// Revoked SPKI DER keys (kept so re-adding a revoked key is explicit).
    pub revoked_keys: HashSet<Vec<u8>>,
    pub disabled: bool,
    /// Service grants, e.g. "socks5-e1".
    pub grants: HashSet<String>,
    pub max_sessions: usize,
}

impl UserRecord {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            keys: Vec::new(),
            revoked_keys: HashSet::new(),
            disabled: false,
            grants: HashSet::new(),
            max_sessions: 4,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UsersSnapshot {
    pub generation: u64,
    users: HashMap<String, UserRecord>,
    /// spki -> username (enabled keys only, maintained at build time).
    key_index: HashMap<Vec<u8>, String>,
}

impl UsersSnapshot {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn user(&self, name: &str) -> Option<&UserRecord> {
        self.users.get(name)
    }

    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    /// All currently enabled SPKIs (for RPK verifier construction).
    pub fn enabled_spkis(&self) -> Vec<Vec<u8>> {
        self.key_index.keys().cloned().collect()
    }

    /// Authentication: resolve an SPKI to its user, if the key is
    /// registered, not revoked, and the user is not disabled.
    pub fn authenticate(&self, spki: &[u8]) -> Option<&UserRecord> {
        let name = self.key_index.get(spki)?;
        let user = self.users.get(name)?;
        if user.disabled || user.revoked_keys.contains(spki) {
            return None;
        }
        Some(user)
    }

    /// Authorization: authenticated user must hold the service grant.
    pub fn authorize(&self, spki: &[u8], service: &str) -> bool {
        match self.authenticate(spki) {
            Some(user) => !user.disabled && user.grants.contains(service),
            None => false,
        }
    }

    fn validate_and_index(&mut self) -> Result<(), String> {
        self.key_index.clear();
        for user in self.users.values() {
            if user.name.is_empty() || user.name.len() > 64 {
                return Err(format!("invalid username length: {:?}", user.name));
            }
            let mut seen: HashSet<&[u8]> = HashSet::new();
            for key in &user.keys {
                if key.is_empty() {
                    return Err("empty public key".into());
                }
                if user.revoked_keys.contains(key) {
                    return Err("key both enabled and revoked".into());
                }
                if !seen.insert(key.as_slice()) {
                    return Err("duplicate key within user".into());
                }
                if let Some(other) = self.key_index.insert(key.clone(), user.name.clone()) {
                    if other != user.name {
                        return Err("same public key registered to multiple users".into());
                    }
                }
            }
        }
        Ok(())
    }
}

/// Mutable builder used to prepare a candidate snapshot.
#[derive(Debug, Default)]
pub struct UsersEditor {
    users: HashMap<String, UserRecord>,
}

impl UsersEditor {
    pub fn from_snapshot(snap: &UsersSnapshot) -> Self {
        Self {
            users: snap.users.clone(),
        }
    }

    pub fn add_user(&mut self, user: UserRecord) -> Result<(), String> {
        if self.users.contains_key(&user.name) {
            return Err(format!("duplicate user: {}", user.name));
        }
        self.users.insert(user.name.clone(), user);
        Ok(())
    }

    pub fn add_key(&mut self, user: &str, spki: Vec<u8>) -> Result<(), String> {
        let rec = self.users.get_mut(user).ok_or("unknown user")?;
        rec.revoked_keys.remove(&spki);
        if !rec.keys.contains(&spki) {
            rec.keys.push(spki);
        }
        Ok(())
    }

    pub fn revoke_key(&mut self, user: &str, spki: &[u8]) -> Result<(), String> {
        let rec = self.users.get_mut(user).ok_or("unknown user")?;
        rec.keys.retain(|k| k.as_slice() != spki);
        rec.revoked_keys.insert(spki.to_vec());
        Ok(())
    }

    pub fn set_disabled(&mut self, user: &str, disabled: bool) -> Result<(), String> {
        let rec = self.users.get_mut(user).ok_or("unknown user")?;
        rec.disabled = disabled;
        Ok(())
    }

    pub fn grant(&mut self, user: &str, service: &str) -> Result<(), String> {
        let rec = self.users.get_mut(user).ok_or("unknown user")?;
        rec.grants.insert(service.to_string());
        Ok(())
    }

    /// Validate and freeze into a snapshot with the given generation.
    /// On validation error the candidate is dropped (caller keeps the
    /// previous snapshot).
    pub fn build(self, generation: u64) -> Result<UsersSnapshot, String> {
        let mut snap = UsersSnapshot {
            generation,
            users: self.users,
            key_index: HashMap::new(),
        };
        snap.validate_and_index()?;
        Ok(snap)
    }
}

/// Thread-safe holder: current snapshot swapped atomically per update.
#[derive(Debug)]
pub struct UserStore {
    current: RwLock<Arc<UsersSnapshot>>,
}

impl Default for UserStore {
    fn default() -> Self {
        Self {
            current: RwLock::new(Arc::new(UsersSnapshot::empty())),
        }
    }
}

impl UserStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> Arc<UsersSnapshot> {
        self.current
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Apply an edit: build candidate from the current snapshot with
    /// generation+1, validate, and swap only on success.
    pub fn update<F>(&self, edit: F) -> Result<u64, String>
    where
        F: FnOnce(&mut UsersEditor) -> Result<(), String>,
    {
        let mut guard = self.current.write().unwrap_or_else(|p| p.into_inner());
        let mut editor = UsersEditor::from_snapshot(&guard);
        edit(&mut editor)?;
        let candidate = editor.build(guard.generation + 1)?;
        let gen = candidate.generation;
        *guard = Arc::new(candidate);
        Ok(gen)
    }
}

/// Runtime session accounting: per-user limits and revocation-driven
/// termination lists. Session ids are opaque u64s supplied by caller.
#[derive(Debug, Default)]
pub struct SessionTracker {
    by_user: HashMap<String, HashSet<u64>>,
    key_of_session: HashMap<u64, Vec<u8>>,
}

impl SessionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a session if the user is under their limit.
    pub fn try_acquire(
        &mut self,
        user: &str,
        spki: &[u8],
        session_id: u64,
        max_sessions: usize,
    ) -> bool {
        let set = self.by_user.entry(user.to_string()).or_default();
        if set.len() >= max_sessions.max(1) {
            return false;
        }
        set.insert(session_id);
        self.key_of_session.insert(session_id, spki.to_vec());
        true
    }

    pub fn release(&mut self, user: &str, session_id: u64) {
        if let Some(set) = self.by_user.get_mut(user) {
            set.remove(&session_id);
        }
        self.key_of_session.remove(&session_id);
    }

    /// Sessions using a revoked key: caller must terminate these.
    pub fn sessions_for_key(&self, spki: &[u8]) -> Vec<u64> {
        self.key_of_session
            .iter()
            .filter(|(_, k)| k.as_slice() == spki)
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn active_for_user(&self, user: &str) -> usize {
        self.by_user.get(user).map(|s| s.len()).unwrap_or(0)
    }
}
