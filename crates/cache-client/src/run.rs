//! Local build adapter behind `buildcache run`.
//!
//! The adapter reads a `buildcache.toml` that declares one build step: its
//! argv (run directly, never through a shell), input files/directories,
//! output files, allow-listed environment variables and toolchain
//! fingerprint commands. The workspace root is the config file's directory.
//!
//! Flow: compute the action key → look it up → on a hit, download every
//! output into a private staging directory, verify each digest, then move
//! the files into place; on a miss (or any restore failure) run the command
//! locally, validate the declared outputs, upload them and publish the
//! manifest. If the cache is unreachable the build runs locally (unless
//! `strict`). Failed builds and incomplete outputs are never cached.
//!
//! The command runs with the caller's privileges. The adapter cannot make a
//! build hermetic: anything the command reads without declaring it is
//! invisible to the key (see `docs/cache-key.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use cache_core::protocol::VerifyOutcome;
use cache_core::{
    ActionKey, ActionResult, ActionSpec, Digest, DigestHasher, InputFile, OutputFile, RelPath,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{CacheClient, ClientError};

/// Version of this adapter; part of every action key it computes.
pub const ADAPTER_VERSION: &str = "buildcache-run/1";
/// Token in argv/inputs/outputs replaced by `.exe` on Windows and `` elsewhere.
pub const EXE_TOKEN: &str = "{exe}";
const MAX_TOOL_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum RunError {
    #[error("run config: {0}")]
    Config(String),
    #[error("declared input: {0}")]
    Input(String),
    #[error("toolchain fingerprint: {0}")]
    Toolchain(String),
    #[error("cache: {0}")]
    Cache(#[from] ClientError),
    #[error("build succeeded but declared output is missing or not a regular file: {0}")]
    MissingOutput(String),
    #[error("cannot start build command {program:?}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("I/O error while trying to {op}: {source}")]
    Io {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
}

fn io(op: &'static str) -> impl FnOnce(std::io::Error) -> RunError {
    move |source| RunError::Io { op, source }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFile {
    #[serde(default)]
    pub server: ServerSection,
    pub action: ActionSection,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSection {
    pub url: Option<String>,
    pub namespace: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionSection {
    pub argv: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// Allow-listed environment variable names. Set values are hashed into the key.
    #[serde(default)]
    pub env: Vec<String>,
    /// Toolchain name → argv whose stdout fingerprints the tool.
    #[serde(default)]
    pub toolchain: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// Run the command with only allow-listed variables plus a minimal base set.
    #[serde(default)]
    pub clean_env: bool,
}

fn expand(s: &str) -> String {
    s.replace(EXE_TOKEN, std::env::consts::EXE_SUFFIX)
}

/// Everything needed to look up and, if necessary, run one action.
#[derive(Debug, Clone)]
pub struct PreparedAction {
    pub workspace: PathBuf,
    pub spec: ActionSpec,
    pub key: ActionKey,
    pub cwd: PathBuf,
    pub clean_env: bool,
    pub server: ServerSection,
    pub input_bytes: u64,
    pub key_ms: f64,
}

/// Parse the config, collect and hash inputs, fingerprint tools, compute the key.
pub async fn prepare(config_path: &Path) -> Result<PreparedAction, RunError> {
    let started = Instant::now();
    let text = fs::read_to_string(config_path)
        .map_err(|e| RunError::Config(format!("cannot read {}: {e}", config_path.display())))?;
    let file: RunFile = toml::from_str(&text).map_err(|e| RunError::Config(e.to_string()))?;
    let dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let workspace = dunce_canonicalize(dir).map_err(io("resolve workspace root"))?;
    let a = &file.action;

    if a.argv.is_empty() {
        return Err(RunError::Config("action.argv must not be empty".into()));
    }
    let argv: Vec<String> = a.argv.iter().map(|s| expand(s)).collect();
    let outputs = a
        .outputs
        .iter()
        .map(|o| RelPath::new(&expand(o)).map_err(|e| RunError::Config(format!("output: {e}"))))
        .collect::<Result<Vec<_>, _>>()?;
    let working_dir = match a.working_dir.as_deref() {
        None | Some(".") | Some("") => None,
        Some(w) => {
            Some(RelPath::new(w).map_err(|e| RunError::Config(format!("working_dir: {e}")))?)
        }
    };
    let declared_inputs: Vec<String> = a.inputs.iter().map(|s| expand(s)).collect();
    let ws = workspace.clone();
    let inputs = tokio::task::spawn_blocking(move || collect_inputs(&ws, &declared_inputs))
        .await
        .map_err(|e| RunError::Input(format!("input scan failed: {e}")))??;
    let input_bytes = inputs.iter().map(|i| i.digest.size_bytes).sum();

    let mut toolchain = BTreeMap::new();
    for (name, cmd) in &a.toolchain {
        toolchain.insert(name.clone(), fingerprint_tool(name, cmd, &workspace).await?);
    }
    if let Some(k) = a.config.keys().find(|k| k.starts_with("run.")) {
        return Err(RunError::Config(format!(
            "config key {k:?} uses the reserved prefix \"run.\""
        )));
    }
    let mut config = a.config.clone();
    // The adapter's own execution settings are key material too.
    config.insert("run.clean_env".into(), a.clean_env.to_string());
    let mut env = BTreeMap::new();
    for name in &a.env {
        if let Ok(v) = std::env::var(name) {
            env.insert(name.clone(), v);
        }
    }

    let spec = ActionSpec {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        adapter_version: ADAPTER_VERSION.into(),
        argv,
        working_dir: working_dir.clone(),
        env,
        toolchain,
        config,
        inputs,
        outputs,
    };
    let key = spec.key().map_err(|e| RunError::Config(e.to_string()))?;
    let cwd = match &working_dir {
        Some(w) => {
            check_no_links(&workspace, w, true)
                .map_err(|e| RunError::Config(format!("working_dir: {e}")))?;
            workspace.join(native(w))
        }
        None => workspace.clone(),
    };
    Ok(PreparedAction {
        workspace,
        spec,
        key,
        cwd,
        clean_env: a.clean_env,
        server: file.server,
        input_bytes,
        key_ms: ms(started),
    })
}

/// `std::fs::canonicalize` returns `\\?\` verbatim paths on Windows, which
/// some tools mishandle; strip the prefix when it is a plain drive path.
fn dunce_canonicalize(p: &Path) -> std::io::Result<PathBuf> {
    let c = fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(c)
}

/// Refuse a path that would leave the workspace through a link: every
/// existing directory on the way from `root` to `rel` (excluding `rel`
/// itself unless `include_last`) must be a real directory, not a symbolic
/// link or (on Windows) a junction. Without this, a committed `out -> /etc`
/// link would make restore write, or input hashing read, outside the
/// workspace.
fn check_no_links(root: &Path, rel: &RelPath, include_last: bool) -> Result<(), String> {
    let comps: Vec<&str> = rel.components().collect();
    let n = if include_last {
        comps.len()
    } else {
        comps.len().saturating_sub(1)
    };
    let mut p = root.to_path_buf();
    for c in &comps[..n] {
        p.push(c);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{rel}: {} is a symbolic link or junction; links are not followed",
                    p.strip_prefix(root).unwrap_or(&p).display()
                ));
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "{rel}: {} is not a directory",
                    p.strip_prefix(root).unwrap_or(&p).display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{rel}: {e}")),
        }
    }
    Ok(())
}

fn native(p: &RelPath) -> PathBuf {
    p.components().collect()
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn hash_file(path: &Path) -> Result<Digest, RunError> {
    let mut f = fs::File::open(path).map_err(io("open file for hashing"))?;
    let mut h = DigestHasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(io("read file for hashing"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish())
}

#[cfg(unix)]
fn is_executable(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

/// Walk declared inputs (files or directories, recursively, in sorted
/// order). Symlinks are rejected rather than followed.
pub fn collect_inputs(root: &Path, declared: &[String]) -> Result<Vec<InputFile>, RunError> {
    let mut found: BTreeMap<RelPath, InputFile> = BTreeMap::new();
    for d in declared {
        let rel = RelPath::new(d).map_err(|e| RunError::Input(e.to_string()))?;
        check_no_links(root, &rel, false).map_err(RunError::Input)?;
        let path = root.join(native(&rel));
        walk(&path, &rel, &mut found)?;
    }
    Ok(found.into_values().collect())
}

fn walk(
    path: &Path,
    rel: &RelPath,
    out: &mut BTreeMap<RelPath, InputFile>,
) -> Result<(), RunError> {
    let meta = fs::symlink_metadata(path).map_err(|e| RunError::Input(format!("{rel}: {e}")))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(RunError::Input(format!(
            "{rel} is a symbolic link; symlinks are not followed"
        )));
    }
    if ft.is_dir() {
        let mut names = Vec::new();
        for e in fs::read_dir(path).map_err(io("list input directory"))? {
            let e = e.map_err(io("list input directory"))?;
            let name = e
                .file_name()
                .into_string()
                .map_err(|_| RunError::Input(format!("non-UTF-8 file name under {rel}")))?;
            names.push(name);
        }
        names.sort();
        for name in names {
            let child = RelPath::new(&format!("{rel}/{name}"))
                .map_err(|e| RunError::Input(e.to_string()))?;
            walk(&path.join(&name), &child, out)?;
        }
        return Ok(());
    }
    if !ft.is_file() {
        return Err(RunError::Input(format!(
            "{rel} is not a regular file or directory"
        )));
    }
    let digest = hash_file(path)?;
    out.insert(
        rel.clone(),
        InputFile {
            path: rel.clone(),
            digest,
            executable: is_executable(&meta),
        },
    );
    Ok(())
}

async fn fingerprint_tool(name: &str, cmd: &[String], cwd: &Path) -> Result<String, RunError> {
    let (prog, args) = cmd
        .split_first()
        .ok_or_else(|| RunError::Toolchain(format!("{name}: empty command")))?;
    let out = tokio::process::Command::new(prog)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| RunError::Toolchain(format!("{name}: cannot run {prog:?}: {e}")))?;
    if !out.status.success() {
        return Err(RunError::Toolchain(format!(
            "{name}: {prog:?} exited with {}",
            out.status
        )));
    }
    if out.stdout.len() > MAX_TOOL_OUTPUT {
        return Err(RunError::Toolchain(format!(
            "{name}: output exceeds {MAX_TOOL_OUTPUT} bytes"
        )));
    }
    Ok(format!("sha256:{}", cache_core::Hash::of(&out.stdout)))
}

// ------------------------------------------------------------------ execute

#[derive(Debug, Clone, Copy, Default)]
pub struct RunOptions {
    /// Fail instead of building locally when the cache cannot be reached.
    pub strict: bool,
    /// Upload results after a local build.
    pub upload: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunReport {
    pub key: String,
    /// `hit`, `miss`, `bypass` or `build_failed`.
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub exit_code: i32,
    pub outputs: usize,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub key_ms: f64,
    pub lookup_ms: f64,
    pub restore_ms: f64,
    pub build_ms: f64,
    pub upload_ms: f64,
    pub total_ms: f64,
    /// Publication result after a local build: created, already_present,
    /// conflict, skipped or failed.
    pub published: String,
    pub warnings: Vec<String>,
}

impl RunReport {
    fn new(prep: &PreparedAction) -> Self {
        RunReport {
            key: prep.key.to_hex(),
            result: String::new(),
            reason: None,
            exit_code: 0,
            outputs: prep.spec.outputs.len(),
            input_bytes: prep.input_bytes,
            output_bytes: 0,
            downloaded_bytes: 0,
            uploaded_bytes: 0,
            key_ms: prep.key_ms,
            lookup_ms: 0.0,
            restore_ms: 0.0,
            build_ms: 0.0,
            upload_ms: 0.0,
            total_ms: 0.0,
            published: "skipped".into(),
            warnings: Vec::new(),
        }
    }
}

/// Look up, restore or build, and publish.
pub async fn execute(
    prep: &PreparedAction,
    client: Option<&CacheClient>,
    opts: RunOptions,
) -> Result<RunReport, RunError> {
    let started = Instant::now();
    let mut report = RunReport::new(prep);

    let mut cache_usable = client.is_some();
    let entry = match client {
        None => {
            report.result = "bypass".into();
            report.reason = Some("no cache server configured".into());
            None
        }
        Some(c) => {
            let t = Instant::now();
            let r = c.get_action(&prep.key).await;
            report.lookup_ms = ms(t);
            match r {
                Ok(e) => e,
                Err(e) if opts.strict => return Err(RunError::Cache(e)),
                Err(e) => {
                    cache_usable = false;
                    report.result = "bypass".into();
                    report.reason = Some(format!("cache lookup failed: {e}"));
                    None
                }
            }
        }
    };

    if let (Some(entry), Some(c)) = (entry, client) {
        let t = Instant::now();
        match restore(prep, c, &entry.manifest).await {
            Ok(bytes) => {
                report.restore_ms = ms(t);
                report.downloaded_bytes = bytes;
                report.output_bytes = bytes;
                report.result = "hit".into();
                report.total_ms = ms(started) + prep.key_ms;
                return Ok(report);
            }
            Err(e) => {
                report.restore_ms = ms(t);
                report
                    .warnings
                    .push(format!("restore failed, rebuilding locally: {e}"));
                report.reason = Some("restore failed".into());
                // A blob failed digest verification: ask the server to re-hash
                // it. If the server confirms the damage it quarantines the blob
                // and drops the entry, so the rebuilt result can be published.
                // If we cannot get that confirmation, do not publish over it.
                if let RunError::Cache(ClientError::Integrity { expected, .. }) = &e {
                    match c.verify_blob(expected).await {
                        Ok(VerifyOutcome::Corrupt | VerifyOutcome::Missing) => {
                            report.warnings.push(format!(
                                "server confirmed blob {expected} was damaged and quarantined it"
                            ))
                        }
                        Ok(VerifyOutcome::Ok) => report.warnings.push(format!(
                            "server copy of {expected} verifies; the transfer was damaged"
                        )),
                        Err(ve) => {
                            cache_usable = false;
                            report.warnings.push(format!(
                                "a cached blob failed digest verification and the server could not re-check it ({ve}); not publishing"
                            ));
                        }
                    }
                }
            }
        }
    }
    if report.result.is_empty() {
        report.result = "miss".into();
    }

    // Local build.
    clear_outputs(prep)?;
    for o in &prep.spec.outputs {
        if let Some(parent) = prep.workspace.join(native(o)).parent() {
            fs::create_dir_all(parent).map_err(io("create output directory"))?;
        }
    }
    let t = Instant::now();
    let status = run_command(prep).await?;
    report.build_ms = ms(t);
    if !status.success() {
        report.result = "build_failed".into();
        report.exit_code = status.code().unwrap_or(1);
        report.total_ms = ms(started) + prep.key_ms;
        clear_outputs(prep)?;
        return Ok(report);
    }

    let outputs = hash_outputs(prep)?;
    report.output_bytes = outputs.iter().map(|(o, _)| o.digest.size_bytes).sum();

    if let (true, true, Some(c)) = (opts.upload, cache_usable, client) {
        let t = Instant::now();
        match publish(prep, c, &outputs).await {
            Ok((published, uploaded)) => {
                report.published = published;
                report.uploaded_bytes = uploaded;
            }
            Err(e) => {
                if opts.strict {
                    return Err(e);
                }
                report.published = "failed".into();
                report
                    .warnings
                    .push(format!("publishing results failed: {e}"));
            }
        }
        report.upload_ms = ms(t);
        if report.published == "conflict" {
            report.warnings.push(
                "the cache holds a different result for this key: the build is not deterministic \
                 or not all inputs are declared"
                    .into(),
            );
        }
    }
    report.total_ms = ms(started) + prep.key_ms;
    Ok(report)
}

/// Remove existing declared outputs (only those exact paths). Refuses to
/// touch a declared output path that is a directory or a symlink.
fn clear_outputs(prep: &PreparedAction) -> Result<(), RunError> {
    for o in &prep.spec.outputs {
        check_no_links(&prep.workspace, o, false).map_err(RunError::Config)?;
        let p = prep.workspace.join(native(o));
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_file() => {
                fs::remove_file(&p).map_err(io("remove stale output"))?
            }
            Ok(_) => {
                return Err(RunError::Config(format!(
                    "declared output {o} exists but is not a regular file; refusing to replace it"
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io("inspect output")(e)),
        }
    }
    Ok(())
}

async fn restore(
    prep: &PreparedAction,
    c: &CacheClient,
    m: &ActionResult,
) -> Result<u64, RunError> {
    // Only ever restore exactly the declared outputs.
    let declared: BTreeSet<&RelPath> = prep.spec.outputs.iter().collect();
    let cached: BTreeSet<&RelPath> = m.outputs.iter().map(|o| &o.path).collect();
    if declared != cached {
        return Err(RunError::Config(
            "cached manifest does not list exactly the declared outputs".into(),
        ));
    }
    let staging = tempfile::Builder::new()
        .prefix(".buildcache-staging-")
        .tempdir_in(&prep.workspace)
        .map_err(io("create staging directory"))?;
    let mut bytes = 0u64;
    for (i, o) in m.outputs.iter().enumerate() {
        let dest = staging.path().join(i.to_string());
        if !c.download_blob(&o.digest, &dest).await? {
            return Err(RunError::Config(format!(
                "cached output {} is no longer available",
                o.path
            )));
        }
        bytes += o.digest.size_bytes;
    }
    clear_outputs(prep)?;
    let mut placed: Vec<PathBuf> = Vec::new();
    let result: Result<(), RunError> = (|| {
        for (i, o) in m.outputs.iter().enumerate() {
            check_no_links(&prep.workspace, &o.path, false).map_err(RunError::Config)?;
            let final_path = prep.workspace.join(native(&o.path));
            if let Some(parent) = final_path.parent() {
                fs::create_dir_all(parent).map_err(io("create output directory"))?;
            }
            fs::rename(staging.path().join(i.to_string()), &final_path)
                .map_err(io("move restored output"))?;
            placed.push(final_path.clone());
            set_executable(&final_path, o.executable)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        // Leave a known-clean state: no partially restored output set.
        for p in placed {
            let _ = fs::remove_file(p);
        }
        return Err(e);
    }
    Ok(bytes)
}

#[cfg(unix)]
fn set_executable(p: &Path, exec: bool) -> Result<(), RunError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if exec { 0o755 } else { 0o644 };
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).map_err(io("set output permissions"))
}

#[cfg(not(unix))]
fn set_executable(_: &Path, _: bool) -> Result<(), RunError> {
    Ok(())
}

async fn run_command(prep: &PreparedAction) -> Result<std::process::ExitStatus, RunError> {
    let (prog, args) = prep
        .spec
        .argv
        .split_first()
        .ok_or_else(|| RunError::Config("empty argv".into()))?;
    // A program given as a relative path with a separator ("out/tool") is
    // resolved against the action's working directory, not ours.
    let program = if prog.contains('/') && Path::new(prog).is_relative() {
        prep.cwd.join(prog.split('/').collect::<PathBuf>())
    } else {
        PathBuf::from(prog)
    };
    let mut cmd = tokio::process::Command::new(&program);
    // stdout is reserved for the adapter's own report (`--json`), so the
    // build's stdout is forwarded to stderr.
    cmd.args(args)
        .current_dir(&prep.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::io::stderr());
    if prep.clean_env {
        cmd.env_clear();
        for base in [
            "PATH",
            "SYSTEMROOT",
            "SYSTEMDRIVE",
            "TEMP",
            "TMP",
            "TMPDIR",
            "HOME",
            "USERPROFILE",
        ] {
            if let Ok(v) = std::env::var(base) {
                cmd.env(base, v);
            }
        }
        for (k, v) in &prep.spec.env {
            cmd.env(k, v);
        }
    }
    cmd.status().await.map_err(|source| RunError::Spawn {
        program: prog.clone(),
        source,
    })
}

fn hash_outputs(prep: &PreparedAction) -> Result<Vec<(OutputFile, PathBuf)>, RunError> {
    let mut out = Vec::new();
    for o in &prep.spec.outputs {
        check_no_links(&prep.workspace, o, false).map_err(RunError::Config)?;
        let p = prep.workspace.join(native(o));
        let meta = fs::symlink_metadata(&p).map_err(|_| RunError::MissingOutput(o.to_string()))?;
        if !meta.file_type().is_file() {
            return Err(RunError::MissingOutput(o.to_string()));
        }
        out.push((
            OutputFile {
                path: o.clone(),
                digest: hash_file(&p)?,
                executable: is_executable(&meta),
            },
            p,
        ));
    }
    Ok(out)
}

async fn publish(
    prep: &PreparedAction,
    c: &CacheClient,
    outputs: &[(OutputFile, PathBuf)],
) -> Result<(String, u64), RunError> {
    let manifest = ActionResult::new(outputs.iter().map(|(o, _)| o.clone()).collect())
        .map_err(|e| RunError::Config(e.to_string()))?;
    // Upload missing blobs with bounded concurrency.
    let results: Vec<Result<u64, ClientError>> = futures_util::stream::iter(outputs.iter())
        .map(|(o, p)| async move {
            let sent = c.ensure_blob_file(&o.digest, p).await?;
            Ok(if sent { o.digest.size_bytes } else { 0 })
        })
        .buffer_unordered(4)
        .collect()
        .await;
    let mut uploaded = 0;
    for r in results {
        uploaded += r?;
    }
    match c.put_action(&prep.key, &manifest).await {
        Ok(r) => Ok((
            match r.outcome {
                cache_core::protocol::PutOutcome::Created => "created",
                cache_core::protocol::PutOutcome::AlreadyPresent => "already_present",
            }
            .into(),
            uploaded,
        )),
        Err(e) if e.code() == Some(cache_core::protocol::ErrorCode::Conflict) => {
            Ok(("conflict".into(), uploaded))
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_token_expands_per_platform() {
        let e = expand("out/tool{exe}");
        if cfg!(windows) {
            assert_eq!(e, "out/tool.exe");
        } else {
            assert_eq!(e, "out/tool");
        }
    }

    #[test]
    fn input_collection_is_sorted_and_deduplicated() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::write(root.join("src/b.rs"), b"b").unwrap();
        fs::write(root.join("src/a.rs"), b"a").unwrap();
        fs::write(root.join("src/sub/c.rs"), b"c").unwrap();
        let inputs = collect_inputs(root, &["src".into(), "src/a.rs".into()]).unwrap();
        let paths: Vec<&str> = inputs.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths, ["src/a.rs", "src/b.rs", "src/sub/c.rs"]);
        assert_eq!(inputs[0].digest, Digest::of(b"a"));
    }

    #[test]
    fn input_collection_rejects_unsafe_declarations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("f"), b"x").unwrap();
        for bad in ["../f", "/f", "C:/f", "missing", "a\\b"] {
            assert!(collect_inputs(root, &[bad.into()]).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_inputs_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("real"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        assert!(collect_inputs(root, &["link".into()]).is_err());
    }

    /// Create a directory link: a symlink on Unix, a junction on Windows
    /// (junctions need no special privilege).
    fn dir_link(link: &Path, target: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let st = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(st.success(), "mklink /J failed");
        }
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
    }

    fn write_config(ws: &Path, body: &str) -> PathBuf {
        let p = ws.join("buildcache.toml");
        fs::write(&p, body).unwrap();
        p
    }

    #[tokio::test]
    async fn linked_parent_directories_never_escape_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"outside data").unwrap();
        fs::write(outside.join("app"), b"precious").unwrap();
        dir_link(&ws.join("linked"), &outside);

        // An input under a linked directory is not read through the link.
        let err = collect_inputs(&ws, &["linked/secret.txt".into()]).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(collect_inputs(&ws, &["linked".into()]).is_err());

        // An output under a linked directory is neither deleted, hashed nor
        // written through the link, even when the build runs locally.
        let cfg = write_config(
            &ws,
            "[action]\nargv = [\"cargo\", \"--version\"]\noutputs = [\"linked/app\"]\n",
        );
        let prep = prepare(&cfg).await.unwrap();
        let opts = RunOptions {
            strict: false,
            upload: false,
        };
        let err = execute(&prep, None, opts).await.unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert_eq!(fs::read(outside.join("app")).unwrap(), b"precious");
        let err = hash_outputs(&prep).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");

        // A linked working directory is refused at preparation time.
        let cfg = write_config(
            &ws,
            "[action]\nargv = [\"cargo\", \"--version\"]\nworking_dir = \"linked\"\noutputs = [\"x\"]\n",
        );
        let err = prepare(&cfg).await.unwrap_err();
        assert!(err.to_string().contains("working_dir"), "{err}");
        assert_eq!(
            fs::read_dir(&outside).unwrap().count(),
            2,
            "nothing created outside"
        );
    }
}
