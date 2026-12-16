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
    /// Per-user egress allow CIDRs restrict the server-global policy (intersection;
    /// empty means no additional restriction). Hard-denied ranges still always
    /// denied. This prevents per-user config from widening the shared/WSTP ACL.
    pub allow_cidrs: Vec<(std::net::Ipv4Addr, u8)>,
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
            allow_cidrs: Vec::new(),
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
        // Duplicate SPKI across ANY users (enabled or not) is rejected;
        // only enabled users' keys enter the authentication index, so
        // `enabled_spkis()` never contains disabled users' keys.
        let mut global_seen: HashMap<&[u8], &str> = HashMap::new();
        for user in self.users.values() {
            if user.name.is_empty() || user.name.len() > 64 {
                return Err(format!("invalid username length: {:?}", user.name));
            }
            let mut seen: HashSet<&[u8]> = HashSet::new();
            for (net, prefix) in &user.allow_cidrs {
                if *prefix > 32 {
                    return Err(format!("invalid CIDR prefix for user {}", user.name));
                }
                let mask: u32 = if *prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - *prefix)
                };
                if u32::from(*net) & !mask != 0 {
                    return Err(format!("CIDR {net}/{prefix} is not a network address"));
                }
            }
            for key in &user.keys {
                validate_spki_format(key)?;
                if user.revoked_keys.contains(key) {
                    return Err("key both enabled and revoked".into());
                }
                if !seen.insert(key.as_slice()) {
                    return Err("duplicate key within user".into());
                }
                if let Some(other) = global_seen.insert(key.as_slice(), &user.name) {
                    if other != user.name {
                        return Err("same public key registered to multiple users".into());
                    }
                }
                if !user.disabled {
                    self.key_index.insert(key.clone(), user.name.clone());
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

    pub fn from_snapshot(snap: UsersSnapshot) -> Self {
        Self {
            current: RwLock::new(Arc::new(snap)),
        }
    }

    /// Swap in a validated snapshot (used by hot reload; generation is
    /// forced monotonic so stale snapshots can never win).
    pub fn replace(&self, mut snap: UsersSnapshot) {
        let mut guard = self.current.write().unwrap_or_else(|p| p.into_inner());
        snap.generation = guard.generation + 1;
        *guard = Arc::new(snap);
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
    /// Duplicate session_ids (already registered to anyone) are refused.
    pub fn try_acquire(
        &mut self,
        user: &str,
        spki: &[u8],
        session_id: u64,
        max_sessions: usize,
    ) -> bool {
        if self.key_of_session.contains_key(&session_id) {
            return false;
        }
        let set = self.by_user.entry(user.to_string()).or_default();
        if set.len() >= max_sessions.max(1) {
            return false;
        }
        set.insert(session_id);
        self.key_of_session.insert(session_id, spki.to_vec());
        true
    }

    /// Release only if the session belongs to `user`; returns whether
    /// a session was actually removed (wrong-user/unknown is a no-op).
    pub fn release(&mut self, user: &str, session_id: u64) -> bool {
        let owned = self
            .by_user
            .get(user)
            .map(|s| s.contains(&session_id))
            .unwrap_or(false);
        if !owned {
            return false;
        }
        if let Some(set) = self.by_user.get_mut(user) {
            set.remove(&session_id);
        }
        self.key_of_session.remove(&session_id);
        true
    }

    /// All registered (session_id, spki) pairs (for reload sweeps).
    pub fn all_sessions(&self) -> Vec<(u64, Vec<u8>)> {
        self.key_of_session
            .iter()
            .map(|(id, k)| (*id, k.clone()))
            .collect()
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

/// Ed25519 SPKI DER format check (the only key type at E2):
/// 12-byte DER prefix + 32-byte public key = 44 bytes.
pub fn validate_spki_format(spki: &[u8]) -> Result<(), String> {
    const PREFIX: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    if spki.len() != 44 || spki[..12] != PREFIX {
        return Err("public key is not an Ed25519 SPKI DER (44 bytes)".into());
    }
    Ok(())
}

/// On-disk users file (WSTP-specific; independent of SSTP users.toml):
/// ```toml
/// [users.alice]
/// keys = ["<hex Ed25519 SPKI DER>"]
/// revoked_keys = []
/// disabled = false
/// grants = ["socks5-e1"]
/// max_sessions = 4
/// allow_cidrs = ["10.0.0.0/8"]
/// ```
fn default_max_sessions() -> usize {
    4
}

fn decode_key_hex(s: &str) -> Result<Vec<u8>, String> {
    let bytes = hex::decode(s.trim()).map_err(|e| format!("bad hex key: {e}"))?;
    validate_spki_format(&bytes)?;
    Ok(bytes)
}

fn parse_cidr(s: &str) -> Result<(std::net::Ipv4Addr, u8), String> {
    let (net_s, prefix_s) = s.split_once('/').ok_or_else(|| format!("bad CIDR {s}"))?;
    let net: std::net::Ipv4Addr = net_s.parse().map_err(|_| format!("bad CIDR address {s}"))?;
    let prefix: u8 = prefix_s
        .parse()
        .map_err(|_| format!("bad CIDR prefix {s}"))?;
    if prefix > 32 {
        return Err(format!("CIDR prefix > 32: {s}"));
    }
    let mask: u32 = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    if u32::from(net) & !mask != 0 {
        return Err(format!("CIDR {s} is not a network address"));
    }
    Ok((net, prefix))
}

/// Load and validate a users file into a snapshot (generation 0 here;
/// `UserStore::replace` mints monotonic generations on reload).
/// Unknown TOML fields are rejected via deny_unknown_fields on the
/// top-level struct shape (serde toml surfaces unknown keys as errors
/// only with deny_unknown_fields; we validate user fields manually).
pub fn load_users_file(path: &std::path::Path) -> Result<UsersSnapshot, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read users file: {e}"))?;
    load_users_str(&text)
}

pub fn load_users_str(text: &str) -> Result<UsersSnapshot, String> {
    let file: UsersTomlFile = toml::from_str(text).map_err(|e| format!("parse users toml: {e}"))?;
    let mut editor = UsersEditor::default();
    for (name, u) in file.users {
        let mut rec = UserRecord::new(&name);
        // Unified schema: SSTP `enabled=false` and WSTP `disabled=true`
        // both map to disabled.
        rec.disabled = u.disabled || !u.enabled;
        rec.max_sessions = u.max_sessions;
        rec.grants = u.grants.into_iter().collect();
        for k in &u.revoked_keys {
            rec.revoked_keys.insert(decode_key_hex(k)?);
        }
        for k in &u.keys {
            rec.keys.push(decode_key_hex(k)?);
        }
        for c in &u.allow_cidrs {
            rec.allow_cidrs.push(parse_cidr(c)?);
        }
        editor.add_user(rec)?;
    }
    editor.build(0)
}

/// Serializable users.toml shape (admin tooling). Unknown fields are
/// rejected on parse (deny_unknown_fields), matching the loader.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsersTomlFile {
    pub users: std::collections::BTreeMap<String, UserTomlEntry>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserTomlEntry {
    /// SSTP credentials (preserved through admin edits; ignored by WSTP auth).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nt_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_plaintext: Option<String>,
    #[serde(default = "default_enabled_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default = "default_max_sessions")]
    pub max_sessions: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_cidrs: Vec<String>,
}

fn default_enabled_true() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

impl Default for UserTomlEntry {
    fn default() -> Self {
        Self {
            nt_hash: None,
            password_hash: None,
            password_plaintext: None,
            enabled: true,
            ip: None,
            keys: Vec::new(),
            revoked_keys: Vec::new(),
            grants: Vec::new(),
            disabled: false,
            max_sessions: default_max_sessions(),
            allow_cidrs: Vec::new(),
        }
    }
}

pub fn parse_users_toml(text: &str) -> Result<UsersTomlFile, String> {
    toml::from_str(text).map_err(|e| format!("parse users toml: {e}"))
}

/// Render and *validate* (via the same loader used by serve) before
/// returning the text to write.
pub fn render_users_toml(file: &UsersTomlFile) -> Result<String, String> {
    let text = toml::to_string(file).map_err(|e| format!("serialize users toml: {e}"))?;
    load_users_str(&text)?;
    Ok(text)
}
