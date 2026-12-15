//! `users.toml` loading and validation (AGENTS.md §7.2).

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::auth::{parse_nt_hash, validate_argon2id_phc, validate_username};
use crate::config::{AuthMode, ResolvedConfig};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    /// MS-CHAPv2 only (16-byte NT hash, 32 hex digits).
    #[serde(default)]
    pub nt_hash: Option<String>,
    /// pap_argon2id only (Argon2id PHC string, approved profile only).
    #[serde(default)]
    pub password_hash: Option<String>,
    /// pap_debug_plaintext only (debug builds; see config gating).
    #[serde(default)]
    pub password_plaintext: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub ip: Option<String>,
    // --- WSTP fields (shared users.toml; ignored by SSTP auth except
    // validation). See docs/maintenance-sidecar/README.md.
    /// WSTP alias for enabled=false (true == disabled). Effective
    /// enabled = enabled && !disabled.
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// WSTP Ed25519 SPKI public keys (hex DER).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_keys: Vec<String>,
    /// Service grants: "sstp", "socks5-e1" (WSTP relay incl. UDP PoC).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_cidrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<usize>,
}

fn present(b: &Option<String>) -> &'static str {
    if b.is_some() {
        "present"
    } else {
        "absent"
    }
}

/// Debug that never exposes credential material (password-equivalent or
/// plaintext secrets). Only presence is shown.
impl std::fmt::Debug for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("User")
            .field("nt_hash", &present(&self.nt_hash))
            .field("password_hash", &present(&self.password_hash))
            .field("password_plaintext", &present(&self.password_plaintext))
            .field("enabled", &self.enabled)
            .field("disabled", &self.disabled)
            .field("keys", &self.keys.len())
            .field("revoked_keys", &self.revoked_keys.len())
            .field("grants", &self.grants)
            .field("allow_cidrs", &self.allow_cidrs)
            .field("max_sessions", &self.max_sessions)
            .field("ip", &self.ip)
            .finish()
    }
}

fn default_enabled() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UsersFile {
    #[serde(default)]
    pub users: BTreeMap<String, User>,
}

impl UsersFile {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read users {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|_| format!("invalid users {}: parse error", path.display()))
    }

    /// Validate names, credentials (per the configured auth mode), and
    /// fixed-IP consistency against the config (AGENTS.md §15.1).
    /// Effective enabled state under the unified schema:
    /// `enabled && !disabled` (disabled is the WSTP alias).
    pub fn effective_enabled(user: &User) -> bool {
        user.enabled && !user.disabled
    }

    /// SSTP service authorization under the unified schema: the user
    /// must be effectively enabled, and either hold an explicit
    /// "sstp" grant or present an SSTP credential (legacy semantics).
    /// A WSTP-only user (grants=["socks5-e1"], no SSTP credential) is
    /// rejected by every SSTP auth mode, fail-closed; adding a WSTP
    /// grant to an existing SSTP account via the admin CLI must not
    /// lock that account out of SSTP.
    pub fn sstp_authorized(user: &User) -> bool {
        Self::effective_enabled(user)
            && (user.grants.iter().any(|g| g == "sstp")
                || user.nt_hash.is_some()
                || user.password_hash.is_some()
                || user.password_plaintext.is_some()
                || user.grants.is_empty())
    }

    pub fn validate(&self, cfg: &ResolvedConfig) -> Result<(), String> {
        // backend_authorized saslauthd may legitimately have no local users.
        let mut used_ips: BTreeMap<Ipv4Addr, String> = BTreeMap::new();
        for (name, user) in &self.users {
            validate_username(name).map_err(|e| format!("user '{name}': {e}"))?;
            // In saslauthd mode every local identity is also an external ID,
            // so the stricter canonical lowercase rule applies to metadata too.
            if cfg.auth_mode == AuthMode::PapSaslauthd {
                crate::auth::validate_canonical_external_id(name)
                    .map_err(|e| format!("user '{name}': {e}"))?;
            }
            validate_credential_fields(user, cfg.auth_mode)
                .map_err(|e| format!("user '{name}': {e}"))?;
            validate_wstp_fields(user).map_err(|e| format!("user '{name}': {e}"))?;
            if let Some(ip) = &user.ip {
                let addr: Ipv4Addr = ip
                    .parse()
                    .map_err(|_| format!("user '{name}': invalid fixed ip '{ip}'"))?;
                if addr == cfg.server_ip {
                    return Err(format!("user '{name}': fixed ip equals server_ip"));
                }
                if !same_subnet(addr, cfg.subnet, cfg.subnet_prefix) {
                    return Err(format!("user '{name}': fixed ip not in subnet"));
                }
                // Reject network/broadcast/unspecified/loopback/link-local/multicast
                // using the SAME unicast-host rule as the dynamic pool (AGENTS
                // §6.1): a fixed VPN address must be a unicast host.
                if !crate::config::is_unicast_host(addr) {
                    return Err(format!("user '{name}': fixed ip is not a unicast host"));
                }
                // Also reject the subnet network/broadcast addresses (not covered
                // by is_unicast_host for ordinary subnets).
                let mask = if cfg.subnet_prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - cfg.subnet_prefix)
                };
                let network = u32::from(cfg.subnet) & mask;
                let broadcast = network | !mask;
                let a = u32::from(addr);
                if a == network || a == broadcast {
                    return Err(format!("user '{name}': fixed ip is network/broadcast"));
                }
                // A fixed IP inside the dynamic pool is allowed here; the dynamic
                // allocator must exclude fixed IPs (AGENTS.md §6.1). Not a config error.
                if let Some(prev) = used_ips.get(&addr) {
                    return Err(format!(
                        "user '{name}': duplicate fixed ip {addr} (also used by '{prev}')"
                    ));
                }
                used_ips.insert(addr, name.clone());
            }
        }
        // Global WSTP key uniqueness (a key belongs to one user).
        let mut seen_keys: BTreeMap<String, String> = BTreeMap::new();
        for (name, user) in &self.users {
            for k in &user.keys {
                if let Some(prev) = seen_keys.insert(k.clone(), name.clone()) {
                    if prev != *name {
                        return Err(format!(
                            "wstp public key registered to both '{prev}' and '{name}'"
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Mode-specific credential-field rules: exactly the fields the configured
/// mode needs, nothing else (no mixing, no implicit conversion).
fn validate_credential_fields(user: &User, mode: AuthMode) -> Result<(), String> {
    let has_nt = user.nt_hash.is_some();
    let has_phc = user.password_hash.is_some();
    let has_plain = user.password_plaintext.is_some();
    // Unified users.toml: a user with NO SSTP credential fields and no
    // "sstp" grant is WSTP-only; mode credential requirements do not
    // apply (SSTP auth will fail closed for them naturally). A user
    // claiming the sstp grant must carry a valid credential below.
    if !has_nt && !has_phc && !has_plain && !user.grants.iter().any(|g| g == "sstp") {
        if mode == AuthMode::PapSaslauthd {
            // saslauthd metadata-only users remain valid as before.
        }
        return Ok(());
    }
    match mode {
        AuthMode::Mschapv2 => {
            if has_phc || has_plain {
                return Err("password_hash/password_plaintext not allowed in mschapv2 mode".into());
            }
            let nt = user
                .nt_hash
                .as_deref()
                .ok_or("nt_hash is required in mschapv2 mode")?;
            parse_nt_hash(nt)?;
            Ok(())
        }
        AuthMode::PapArgon2id => {
            if has_nt || has_plain {
                return Err("nt_hash/password_plaintext not allowed in pap_argon2id mode".into());
            }
            let phc = user
                .password_hash
                .as_deref()
                .ok_or("password_hash is required in pap_argon2id mode")?;
            validate_argon2id_phc(phc)
        }
        AuthMode::PapSaslauthd => {
            if has_nt || has_phc || has_plain {
                return Err(
                    "credential fields are not stored locally in pap_saslauthd mode".into(),
                );
            }
            Ok(())
        }
        AuthMode::PapDebugPlaintext => {
            if has_nt || has_phc {
                return Err("nt_hash/password_hash not allowed in pap_debug_plaintext mode".into());
            }
            let pw = user
                .password_plaintext
                .as_deref()
                .ok_or("password_plaintext is required in pap_debug_plaintext mode")?;
            crate::auth::validate_pap_password(pw.as_bytes())
        }
    }
}

const WSTP_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn validate_wstp_fields(user: &User) -> Result<(), String> {
    for grant in &user.grants {
        if grant != "sstp" && grant != "socks5-e1" {
            return Err(format!(
                "unknown grant '{grant}' (allowed: sstp, socks5-e1)"
            ));
        }
    }
    for key_hex in user.keys.iter().chain(user.revoked_keys.iter()) {
        let bytes = hex::decode(key_hex.trim())
            .map_err(|_| "wstp public key is not valid hex".to_string())?;
        if bytes.len() != 44 || bytes[..12] != WSTP_SPKI_PREFIX {
            return Err("wstp public key is not an Ed25519 SPKI DER (44 bytes)".into());
        }
    }
    for k in &user.keys {
        if user.revoked_keys.iter().any(|r| r == k) {
            return Err("wstp key both enabled and revoked".into());
        }
    }
    for cidr in &user.allow_cidrs {
        let (net_s, prefix_s) = cidr
            .split_once('/')
            .ok_or_else(|| format!("bad CIDR '{cidr}'"))?;
        let net: Ipv4Addr = net_s
            .parse()
            .map_err(|_| format!("bad CIDR address '{cidr}'"))?;
        let prefix: u8 = prefix_s
            .parse()
            .map_err(|_| format!("bad CIDR prefix '{cidr}'"))?;
        if prefix > 32 {
            return Err(format!("CIDR prefix > 32: '{cidr}'"));
        }
        let mask: u32 = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        if u32::from(net) & !mask != 0 {
            return Err(format!("CIDR '{cidr}' is not a network address"));
        }
    }
    Ok(())
}

fn same_subnet(ip: Ipv4Addr, subnet: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(subnet) & mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use std::path::PathBuf;

    fn cfg() -> ResolvedConfig {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("sstp-users-cfg-{}-{}", std::process::id(), id));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
"#,
        )
        .unwrap();
        ResolvedConfig::load(&p).unwrap()
    }

    fn users(body: &str) -> UsersFile {
        toml::from_str(body).unwrap()
    }

    #[test]
    fn valid_users() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
enabled = true
ip = "10.100.0.10"
"#,
        );
        assert!(u.validate(&cfg()).is_ok());
    }

    #[test]
    fn bad_hash_rejected() {
        let u = users(
            r#"
[users.alice]
nt_hash = "nothex"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn duplicate_ip_rejected() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.10"
[users.bob]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.10"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn invalid_username_rejected() {
        let u = users(
            r#"
[users."bad name"]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn unknown_field_rejected() {
        let u = toml::from_str::<UsersFile>(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
extra = 1
"#,
        );
        assert!(u.is_err());
    }

    #[test]
    fn pathbuf_typecheck() {
        let _ = PathBuf::new();
    }

    #[test]
    fn fixed_ip_in_pool_allowed() {
        // Fixed IPs in the pool are allowed; the allocator excludes them.
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.150"
"#,
        );
        assert!(u.validate(&cfg()).is_ok());
    }

    #[test]
    fn toml_error_does_not_leak_secret() {
        let dir = std::env::temp_dir().join(format!("sstp-users-secret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("users.toml");
        // Malformed TOML containing a secret-looking hash.
        std::fs::write(
            &p,
            "[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nbad = \n",
        )
        .unwrap();
        let err = UsersFile::load(&p).unwrap_err();
        assert!(!err.contains("44ebba8d"), "error leaked secret: {err}");
    }

    #[test]
    fn fixed_ip_network_rejected() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.0"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    fn cfg_mode(mode: crate::config::AuthMode) -> ResolvedConfig {
        // Reuse the mschapv2 fixture config, then switch the mode field:
        // validate() reads cfg.auth_mode, which is exactly what production
        // loading sets from [auth].mode.
        let mut c = cfg();
        c.auth_mode = mode;
        c
    }

    #[test]
    fn credential_fields_follow_mode() {
        use crate::config::AuthMode;
        // mschapv2 (default fixture): nt_hash required, PHC forbidden.
        let nt = users("[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\n");
        assert!(nt.validate(&cfg_mode(AuthMode::Mschapv2)).is_ok());
        assert!(nt.validate(&cfg_mode(AuthMode::PapArgon2id)).is_err());
        let phc = users(
            "[users.alice]\npassword_hash = \"$argon2id$v=19$m=65536,t=3,p=4$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"\n",
        );
        assert!(phc.validate(&cfg_mode(AuthMode::PapArgon2id)).is_ok());
        assert!(phc.validate(&cfg_mode(AuthMode::Mschapv2)).is_err());
        // Off-profile PHC (cheap costs) rejected at validation time.
        let cheap = users(
            "[users.alice]\npassword_hash = \"$argon2id$v=19$m=1024,t=3,p=4$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"\n",
        );
        assert!(cheap.validate(&cfg_mode(AuthMode::PapArgon2id)).is_err());
        // saslauthd local metadata: no credential fields at all.
        // Unified users.toml: a credential-less user without the
        // "sstp" grant is a WSTP-only account and validates in every
        // mode (SSTP auth fails closed at runtime; previously this
        // was an error in mschapv2 mode).
        let meta = users("[users.alice]\nenabled = true\n");
        assert!(meta.validate(&cfg_mode(AuthMode::PapSaslauthd)).is_ok());
        assert!(meta.validate(&cfg_mode(AuthMode::Mschapv2)).is_ok());
        // Claiming the sstp grant without a credential is an error.
        let sstp_only = users("[users.alice]\ngrants = [\"sstp\"]\n");
        assert!(sstp_only.validate(&cfg_mode(AuthMode::Mschapv2)).is_err());
        // Mixed fields always rejected.
        let mixed = users(
            "[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\npassword_hash = \"$argon2id$v=19$m=65536,t=3,p=4$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"\n",
        );
        assert!(mixed.validate(&cfg_mode(AuthMode::Mschapv2)).is_err());
        assert!(mixed.validate(&cfg_mode(AuthMode::PapArgon2id)).is_err());
    }

    #[test]
    fn debug_redacts_nt_hash() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        let dbg = format!("{:?}", u);
        assert!(!dbg.contains("44ebba8d"));
        assert!(
            dbg.contains("present"),
            "debug should show presence only: {dbg}"
        );
    }
}

#[cfg(test)]
mod unified_authz_tests {
    use super::*;

    fn user(enabled: bool, disabled: bool, grants: &[&str], nt: bool) -> User {
        User {
            nt_hash: nt.then(|| "44ebba8d5312b8d611474411f56989ae".to_string()),
            password_hash: None,
            password_plaintext: None,
            enabled,
            ip: None,
            disabled,
            keys: Vec::new(),
            revoked_keys: Vec::new(),
            grants: grants.iter().map(|s| s.to_string()).collect(),
            allow_cidrs: Vec::new(),
            max_sessions: None,
        }
    }

    #[test]
    fn effective_enabled_matrix() {
        assert!(UsersFile::effective_enabled(&user(true, false, &[], true)));
        assert!(!UsersFile::effective_enabled(&user(true, true, &[], true)));
        assert!(!UsersFile::effective_enabled(&user(
            false,
            false,
            &[],
            true
        )));
        assert!(!UsersFile::effective_enabled(&user(false, true, &[], true)));
    }

    #[test]
    fn sstp_authorized_matrix() {
        // Legacy entry (no grants): credential governs.
        assert!(UsersFile::sstp_authorized(&user(true, false, &[], true)));
        // Explicit sstp grant.
        assert!(UsersFile::sstp_authorized(&user(
            true,
            false,
            &["sstp"],
            true
        )));
        // Existing SSTP credential keeps SSTP access when a WSTP
        // grant is added (admin-add-user must not lock accounts out).
        assert!(UsersFile::sstp_authorized(&user(
            true,
            false,
            &["socks5-e1"],
            true
        )));
        assert!(!UsersFile::sstp_authorized(&user(
            true,
            false,
            &["socks5-e1"],
            false
        )));
        // Disabled via either spelling.
        assert!(!UsersFile::sstp_authorized(&user(
            true,
            true,
            &["sstp"],
            true
        )));
        assert!(!UsersFile::sstp_authorized(&user(
            false,
            false,
            &["sstp"],
            true
        )));
    }
}
