//! The server configurations shipped in the repository parse and validate
//! with the real loader: configs/server.example.toml and the container
//! image's two configurations under deploy/docker/. Validation never touches
//! the storage root, so these tests create nothing outside a temp dir.

use std::path::{Path, PathBuf};

use cache_server::config::{AuthMode, ServerConfig};

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

#[test]
fn example_config_is_valid_and_loopback_only() {
    let cfg = ServerConfig::from_file(&repo("configs/server.example.toml")).unwrap();
    assert!(cfg.listen.ip().is_loopback(), "{}", cfg.listen);
    assert_eq!(cfg.auth.mode, AuthMode::None);
    cfg.validate_with_env(|_| None).unwrap();
}

#[test]
fn container_default_config_is_valid_and_loopback_only() {
    let cfg = ServerConfig::from_file(&repo("deploy/docker/server.toml")).unwrap();
    assert!(cfg.listen.ip().is_loopback(), "{}", cfg.listen);
    assert!(cfg.storage.root.ends_with("var/lib/buildcache"));
    cfg.validate_with_env(|_| None).unwrap();
}

#[test]
fn container_network_config_needs_its_mounted_tokens() {
    let mut cfg = ServerConfig::from_file(&repo("deploy/docker/server.network.toml")).unwrap();
    assert!(!cfg.listen.ip().is_loopback(), "{}", cfg.listen);
    assert_eq!(cfg.auth.mode, AuthMode::Token);
    assert!(cfg.storage.root.ends_with("var/lib/buildcache"));

    // Without the secret files the server refuses to start.
    let err = cfg.validate_with_env(|_| None).unwrap_err().to_string();
    assert!(err.contains("token_file"), "{err}");

    // With the files mounted (here: in a temp dir) it validates. A trailing
    // newline, as `openssl rand -hex 32 > file` writes, is accepted.
    let dir = tempfile::tempdir().unwrap();
    for t in &mut cfg.auth.tokens {
        let mounted = t.token_file.clone().unwrap();
        assert!(mounted.starts_with("/run/secrets"), "{mounted:?}");
        let file = dir.path().join(&t.name);
        std::fs::write(
            &file,
            format!("{}{}\n", "0123456789abcdef".repeat(4), t.name),
        )
        .unwrap();
        t.token_file = Some(file);
    }
    let tokens = cfg.validate_with_env(|_| None).unwrap();
    assert_eq!(tokens.len(), 2);
}
