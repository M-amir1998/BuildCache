//! Server configuration (TOML) with environment overrides and strict validation.
//!
//! Secrets never appear in the file: a token is configured either by the
//! SHA-256 of its value (`sha256`), or by naming an environment variable
//! (`token_env`) or file (`token_file`) that holds it. Token values are never
//! logged or echoed in errors.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use cache_core::Hash;
use cache_storage::StoreConfig;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot read config file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config: {0}")]
    Parse(String),
    #[error("invalid config: {0}")]
    Invalid(String),
}

fn invalid<T>(msg: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError::Invalid(msg.into()))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default)]
    pub storage: StorageSection,
    #[serde(default)]
    pub limits: LimitsSection,
    #[serde(default)]
    pub auth: AuthSection,
    #[serde(default)]
    pub metrics: MetricsSection,
    #[serde(default)]
    pub log: LogSection,
    #[serde(default)]
    pub gc: GcSection,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8080))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StorageSection {
    pub root: PathBuf,
    pub capacity_bytes: u64,
    pub max_blob_bytes: u64,
    pub namespace_quota_bytes: Option<u64>,
    pub action_ttl_secs: Option<u64>,
    pub unreferenced_grace_secs: u64,
    pub high_water: f64,
    pub low_water: f64,
    pub blocking_tasks: usize,
}

impl Default for StorageSection {
    fn default() -> Self {
        let d = StoreConfig::new("data");
        StorageSection {
            root: d.root,
            capacity_bytes: d.capacity_bytes,
            max_blob_bytes: d.max_blob_bytes,
            namespace_quota_bytes: d.namespace_quota_bytes,
            action_ttl_secs: d.action_ttl_secs,
            unreferenced_grace_secs: d.unreferenced_grace_secs,
            high_water: d.high_water,
            low_water: d.low_water,
            blocking_tasks: d.blocking_tasks,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitsSection {
    pub max_concurrent_uploads: usize,
    pub max_concurrent_downloads: usize,
    pub max_manifest_bytes: usize,
    /// Deadline for one blob transfer (upload or download), seconds.
    pub transfer_timeout_secs: u64,
    /// How long an admitted request may wait for a transfer slot, milliseconds.
    pub queue_timeout_ms: u64,
    /// Bounded drain period on shutdown, seconds.
    pub shutdown_grace_secs: u64,
}

impl Default for LimitsSection {
    fn default() -> Self {
        LimitsSection {
            max_concurrent_uploads: 32,
            max_concurrent_downloads: 64,
            max_manifest_bytes: cache_core::manifest::MAX_MANIFEST_BYTES,
            transfer_timeout_secs: 300,
            queue_timeout_ms: 2_000,
            shutdown_grace_secs: 15,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// No authentication; every request has full access. Loopback only.
    #[default]
    None,
    /// Bearer tokens with namespace-scoped grants.
    Token,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct AuthSection {
    pub mode: AuthMode,
    pub tokens: Vec<TokenConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenConfig {
    pub name: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// Namespaces this token may access; `"*"` means all.
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub access: Vec<Access>,
    #[serde(default)]
    pub admin: bool,
}

impl std::fmt::Debug for TokenConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenConfig")
            .field("name", &self.name)
            .field("namespaces", &self.namespaces)
            .field("access", &self.access)
            .field("admin", &self.admin)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct MetricsSection {
    /// Serve `/metrics` without authentication even when tokens are required.
    pub public: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct LogSection {
    pub format: LogFormat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GcSection {
    /// Run automatic GC every N seconds; 0 disables the scheduler.
    pub interval_secs: u64,
    /// Upper bound on blobs deleted per GC pass.
    pub max_deletions_per_run: usize,
    /// Re-hash a bounded slice of the store every N seconds; 0 disables.
    pub scrub_interval_secs: u64,
    /// Blobs re-hashed per scheduled scrub pass (the next pass resumes).
    pub scrub_max_blobs_per_run: usize,
}

impl Default for GcSection {
    fn default() -> Self {
        GcSection {
            interval_secs: 300,
            max_deletions_per_run: 10_000,
            scrub_interval_secs: 3600,
            scrub_max_blobs_per_run: 256,
        }
    }
}

/// A token whose secret has been resolved to its SHA-256.
#[derive(Clone)]
pub struct ResolvedToken {
    pub name: String,
    pub hash: Hash,
    pub namespaces: Vec<String>,
    pub read: bool,
    pub write: bool,
    pub admin: bool,
}

impl std::fmt::Debug for ResolvedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedToken")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Minimum length for tokens read from the environment or a file.
pub const MIN_TOKEN_LEN: usize = 24;

impl ServerConfig {
    pub fn default_local() -> Self {
        Self::from_toml_str("").unwrap_or_else(|_| unreachable!("empty config is valid TOML"))
    }

    pub fn from_toml_str(s: &str) -> Result<Self, ConfigError> {
        toml::from_str(s).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let mut cfg = Self::from_toml_str(&text)?;
        // A relative storage root is resolved against the config file's directory.
        if cfg.storage.root.is_relative()
            && let Some(dir) = path.parent()
        {
            cfg.storage.root = dir.join(&cfg.storage.root);
        }
        Ok(cfg)
    }

    /// Apply documented environment overrides:
    /// `BUILDCACHE_LISTEN`, `BUILDCACHE_STORAGE_ROOT`, `BUILDCACHE_LOG_FORMAT`.
    pub fn apply_env(&mut self) -> Result<(), ConfigError> {
        self.apply_env_from(|k| std::env::var(k).ok())
    }

    pub fn apply_env_from(
        &mut self,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        if let Some(v) = get("BUILDCACHE_LISTEN") {
            self.listen = v.parse().map_err(|_| {
                ConfigError::Invalid("BUILDCACHE_LISTEN is not a socket address".into())
            })?;
        }
        if let Some(v) = get("BUILDCACHE_STORAGE_ROOT") {
            self.storage.root = PathBuf::from(v);
        }
        if let Some(v) = get("BUILDCACHE_LOG_FORMAT") {
            self.log.format = match v.as_str() {
                "text" => LogFormat::Text,
                "json" => LogFormat::Json,
                _ => return invalid("BUILDCACHE_LOG_FORMAT must be text or json"),
            };
        }
        Ok(())
    }

    pub fn store_config(&self) -> StoreConfig {
        let s = &self.storage;
        let mut c = StoreConfig::new(&s.root);
        c.capacity_bytes = s.capacity_bytes;
        c.max_blob_bytes = s.max_blob_bytes;
        c.namespace_quota_bytes = s.namespace_quota_bytes;
        c.action_ttl_secs = s.action_ttl_secs;
        c.unreferenced_grace_secs = s.unreferenced_grace_secs;
        c.high_water = s.high_water;
        c.low_water = s.low_water;
        c.blocking_tasks = s.blocking_tasks;
        c
    }

    /// Validate everything and resolve token secrets. Fails closed: a
    /// non-loopback listener without token authentication is refused.
    pub fn validate(&self) -> Result<Vec<ResolvedToken>, ConfigError> {
        self.validate_with_env(|k| std::env::var(k).ok())
    }

    pub fn validate_with_env(
        &self,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<ResolvedToken>, ConfigError> {
        let l = &self.limits;
        if l.max_concurrent_uploads == 0 || l.max_concurrent_downloads == 0 {
            return invalid("concurrency limits must be > 0");
        }
        if l.max_manifest_bytes == 0
            || l.max_manifest_bytes > cache_core::manifest::MAX_MANIFEST_BYTES
        {
            return invalid(format!(
                "limits.max_manifest_bytes must be in 1..={}",
                cache_core::manifest::MAX_MANIFEST_BYTES
            ));
        }
        if l.transfer_timeout_secs == 0 {
            return invalid("limits.transfer_timeout_secs must be > 0");
        }
        let s = &self.storage;
        if s.capacity_bytes == 0 || s.max_blob_bytes == 0 || s.max_blob_bytes > s.capacity_bytes {
            return invalid("storage: require 0 < max_blob_bytes <= capacity_bytes");
        }
        if !(0.0 < s.low_water && s.low_water < s.high_water && s.high_water <= 1.0) {
            return invalid("storage: require 0 < low_water < high_water <= 1");
        }
        if s.blocking_tasks == 0 {
            return invalid("storage.blocking_tasks must be > 0");
        }

        match self.auth.mode {
            AuthMode::None => {
                if !self.listen.ip().is_loopback() {
                    return invalid(
                        "refusing to listen on a non-loopback address with auth.mode = \"none\"; \
                         configure token authentication",
                    );
                }
                if !self.auth.tokens.is_empty() {
                    return invalid("auth.tokens are configured but auth.mode is \"none\"");
                }
                Ok(Vec::new())
            }
            AuthMode::Token => {
                if self.auth.tokens.is_empty() {
                    return invalid(
                        "auth.mode = \"token\" requires at least one [[auth.tokens]] entry",
                    );
                }
                let mut out = Vec::new();
                let mut names = std::collections::HashSet::new();
                for t in &self.auth.tokens {
                    if t.name.is_empty() || !names.insert(t.name.clone()) {
                        return invalid("every token needs a unique, non-empty name");
                    }
                    let hash = resolve_secret(t, &get)?;
                    if out.iter().any(|o: &ResolvedToken| o.hash == hash) {
                        return invalid(format!(
                            "token {:?} duplicates another token's secret",
                            t.name
                        ));
                    }
                    for n in &t.namespaces {
                        if n != "*" && cache_core::Namespace::new(n).is_err() {
                            return invalid(format!(
                                "token {:?} has an invalid namespace {n:?}",
                                t.name
                            ));
                        }
                    }
                    if t.namespaces.is_empty() && !t.access.is_empty() {
                        return invalid(format!(
                            "token {:?} grants access but lists no namespaces",
                            t.name
                        ));
                    }
                    out.push(ResolvedToken {
                        name: t.name.clone(),
                        hash,
                        namespaces: t.namespaces.clone(),
                        read: t.access.contains(&Access::Read),
                        write: t.access.contains(&Access::Write),
                        admin: t.admin,
                    });
                }
                Ok(out)
            }
        }
    }
}

fn resolve_secret(
    t: &TokenConfig,
    get: &impl Fn(&str) -> Option<String>,
) -> Result<Hash, ConfigError> {
    let sources = [
        t.sha256.is_some(),
        t.token_env.is_some(),
        t.token_file.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if sources != 1 {
        return invalid(format!(
            "token {:?} must set exactly one of sha256, token_env, token_file",
            t.name
        ));
    }
    if let Some(h) = &t.sha256 {
        return Hash::parse_hex(h).map_err(|_| {
            ConfigError::Invalid(format!(
                "token {:?}: sha256 must be 64 lower-case hex",
                t.name
            ))
        });
    }
    let secret = if let Some(var) = &t.token_env {
        get(var).ok_or_else(|| {
            ConfigError::Invalid(format!(
                "token {:?}: environment variable {var} is not set",
                t.name
            ))
        })?
    } else if let Some(path) = &t.token_file {
        std::fs::read_to_string(path)
            .map_err(|_| {
                ConfigError::Invalid(format!("token {:?}: cannot read token_file", t.name))
            })?
            .trim_end_matches(['\r', '\n'])
            .to_owned()
    } else {
        unreachable!("exactly one source is set")
    };
    if secret.len() < MIN_TOKEN_LEN {
        return invalid(format!(
            "token {:?} is shorter than {MIN_TOKEN_LEN} characters; use a high-entropy secret",
            t.name
        ));
    }
    Ok(Hash::of(secret.as_bytes()))
}
