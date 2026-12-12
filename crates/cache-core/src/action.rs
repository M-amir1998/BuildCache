//! Canonical action identity.
//!
//! An [`ActionSpec`] lists everything a caller declares to influence an
//! action's outputs. [`ActionSpec::key`] hashes a versioned, length-delimited
//! binary encoding of it, so that:
//!
//! * semantically unordered collections (inputs, outputs, environment,
//!   toolchain, configuration) are sorted before encoding;
//! * ordered data (argv) keeps its order;
//! * no two distinct specs share an encoding (every field is tagged and
//!   length-prefixed, so `["ab","c"]` and `["a","bc"]` differ);
//! * environment values are encoded as their SHA-256, never verbatim, so the
//!   encoding — and the `explain` output — does not contain raw secrets.
//!
//! The key is only as good as the declaration: inputs the caller fails to
//! declare are invisible to the cache. See `docs/cache-key.md`.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::digest::{Digest, HASH_LEN, Hash};
use crate::error::CoreError;
use crate::path::{RelPath, check_path_set};

/// Version of the canonical action encoding. Bump when the encoding changes;
/// every existing key then misses, which is the safe failure mode.
pub const ACTION_ENCODING_VERSION: u32 = 1;
const MAGIC: &[u8] = b"buildcache-action\0";
const MAX_ARGS: usize = 4096;
const MAX_INPUTS: usize = 100_000;
const MAX_FIELD_BYTES: usize = 64 * 1024;

/// Identity of an action: SHA-256 of its canonical encoding.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionKey(pub Hash);

impl ActionKey {
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        Hash::parse_hex(s)
            .map(ActionKey)
            .map_err(|e| CoreError::InvalidActionKey(e.to_string()))
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex()
    }
}

impl fmt::Display for ActionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl fmt::Debug for ActionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ActionKey({})", self.0.short(16))
    }
}

impl FromStr for ActionKey {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ActionKey::parse(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFile {
    pub path: RelPath,
    pub digest: Digest,
    pub executable: bool,
}

/// Everything a caller declares about an action.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActionSpec {
    /// Operating system, e.g. `windows`, `linux`.
    pub os: String,
    /// CPU architecture, e.g. `x86_64`.
    pub arch: String,
    /// Version of the adapter that computed this spec.
    pub adapter_version: String,
    /// Command line, order preserved. Executed without a shell.
    pub argv: Vec<String>,
    /// Working directory relative to the workspace root; `None` means the root.
    pub working_dir: Option<RelPath>,
    /// Allow-listed environment variables (name → value). Values are hashed in the key.
    pub env: BTreeMap<String, String>,
    /// Toolchain fingerprints (name → fingerprint, e.g. a hash of `rustc -vV`).
    pub toolchain: BTreeMap<String, String>,
    /// Other configuration that affects outputs.
    pub config: BTreeMap<String, String>,
    /// Declared input files with content digests (any order).
    pub inputs: Vec<InputFile>,
    /// Declared output file paths (any order).
    pub outputs: Vec<RelPath>,
}

impl ActionSpec {
    pub fn validate(&self) -> Result<(), CoreError> {
        let bad = |m: String| Err(CoreError::InvalidAction(m));
        if self.argv.is_empty() {
            return bad("argv must not be empty".into());
        }
        if self.argv.len() > MAX_ARGS {
            return bad(format!("argv has more than {MAX_ARGS} entries"));
        }
        if self.inputs.len() > MAX_INPUTS {
            return bad(format!("more than {MAX_INPUTS} inputs"));
        }
        if self.outputs.is_empty() {
            return bad("at least one output must be declared".into());
        }
        for s in self
            .argv
            .iter()
            .chain([&self.os, &self.arch, &self.adapter_version])
            .chain(self.env.values())
            .chain(self.toolchain.values())
            .chain(self.config.values())
        {
            if s.contains('\0') {
                return bad("strings must not contain NUL".into());
            }
            if s.len() > MAX_FIELD_BYTES {
                return bad("a field exceeds the maximum length".into());
            }
        }
        for name in self.env.keys() {
            let mut chars = name.chars();
            let first_ok = chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
            if !first_ok || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return bad(format!("invalid environment variable name {name:?}"));
            }
        }
        for name in self.toolchain.keys().chain(self.config.keys()) {
            if name.is_empty() || name.len() > 256 || name.contains('\0') {
                return bad("invalid toolchain/config name".into());
            }
        }
        check_path_set(self.inputs.iter().map(|i| &i.path))?;
        check_path_set(self.outputs.iter())?;
        check_path_set(
            self.inputs
                .iter()
                .map(|i| &i.path)
                .chain(self.outputs.iter()),
        )
        .map_err(|_| {
            CoreError::InvalidAction("an output path overlaps a declared input path".into())
        })?;
        Ok(())
    }

    /// The canonical binary encoding hashed into the action key.
    pub fn canonical_encoding(&self) -> Result<Vec<u8>, CoreError> {
        self.validate()?;
        let mut e = Encoder::default();
        e.raw(MAGIC);
        e.raw(&ACTION_ENCODING_VERSION.to_be_bytes());
        e.str(1, &self.os);
        e.str(2, &self.arch);
        e.str(3, &self.adapter_version);

        e.list(4, self.argv.len());
        for a in &self.argv {
            e.str(0, a);
        }
        e.str(5, self.working_dir.as_ref().map_or("", |p| p.as_str()));

        e.list(6, self.env.len());
        for (k, v) in &self.env {
            e.str(0, k);
            e.bytes(0, Hash::of(v.as_bytes()).as_bytes());
        }
        e.list(7, self.toolchain.len());
        for (k, v) in &self.toolchain {
            e.str(0, k);
            e.str(0, v);
        }
        e.list(8, self.config.len());
        for (k, v) in &self.config {
            e.str(0, k);
            e.str(0, v);
        }

        let mut inputs: Vec<&InputFile> = self.inputs.iter().collect();
        inputs.sort_by(|a, b| a.path.cmp(&b.path));
        e.list(9, inputs.len());
        for i in inputs {
            e.str(0, i.path.as_str());
            e.bytes(0, i.digest.hash.as_bytes());
            e.u64(0, i.digest.size_bytes);
            e.u64(0, u64::from(i.executable));
        }

        let mut outputs: Vec<&RelPath> = self.outputs.iter().collect();
        outputs.sort();
        e.list(10, outputs.len());
        for o in outputs {
            e.str(0, o.as_str());
        }
        Ok(e.buf)
    }

    pub fn key(&self) -> Result<ActionKey, CoreError> {
        Ok(ActionKey(Hash::of(&self.canonical_encoding()?)))
    }

    /// Human-readable identity components, with environment values shown only
    /// as hash prefixes. Intended for `buildcache key --explain`.
    pub fn explain(&self) -> Vec<(String, String)> {
        let mut out = vec![
            (
                "encoding_version".into(),
                ACTION_ENCODING_VERSION.to_string(),
            ),
            ("os".into(), self.os.clone()),
            ("arch".into(), self.arch.clone()),
            ("adapter_version".into(), self.adapter_version.clone()),
            (
                "working_dir".into(),
                self.working_dir
                    .as_ref()
                    .map_or(".".into(), |p| p.to_string()),
            ),
        ];
        for (i, a) in self.argv.iter().enumerate() {
            out.push((format!("argv[{i}]"), a.clone()));
        }
        for (k, v) in &self.env {
            out.push((
                format!("env.{k}"),
                format!("sha256:{}", Hash::of(v.as_bytes()).short(12)),
            ));
        }
        for (k, v) in &self.toolchain {
            out.push((format!("toolchain.{k}"), v.clone()));
        }
        for (k, v) in &self.config {
            out.push((format!("config.{k}"), v.clone()));
        }
        let mut inputs: Vec<&InputFile> = self.inputs.iter().collect();
        inputs.sort_by(|a, b| a.path.cmp(&b.path));
        for i in inputs {
            out.push((
                format!("input.{}", i.path),
                format!(
                    "{}/{}{}",
                    i.digest.hash.short(12),
                    i.digest.size_bytes,
                    if i.executable { " +x" } else { "" }
                ),
            ));
        }
        let mut outputs: Vec<&RelPath> = self.outputs.iter().collect();
        outputs.sort();
        for o in outputs {
            out.push(("output".into(), o.to_string()));
        }
        out
    }
}

/// Tag + length-prefixed field writer.
#[derive(Default)]
struct Encoder {
    buf: Vec<u8>,
}

impl Encoder {
    fn raw(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn bytes(&mut self, tag: u8, b: &[u8]) {
        self.buf.push(tag);
        self.buf.extend_from_slice(&(b.len() as u64).to_be_bytes());
        self.buf.extend_from_slice(b);
    }
    fn str(&mut self, tag: u8, s: &str) {
        self.bytes(tag, s.as_bytes());
    }
    fn u64(&mut self, tag: u8, v: u64) {
        self.bytes(tag, &v.to_be_bytes());
    }
    fn list(&mut self, tag: u8, count: usize) {
        self.buf.push(tag | 0x80);
        self.buf.extend_from_slice(&(count as u64).to_be_bytes());
    }
}

// Compile-time sanity: keys are SHA-256 sized.
const _: () = assert!(HASH_LEN == 32);

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn input(path: &str, data: &[u8]) -> InputFile {
        InputFile {
            path: RelPath::new(path).unwrap(),
            digest: Digest::of(data),
            executable: false,
        }
    }

    fn base() -> ActionSpec {
        ActionSpec {
            os: "windows".into(),
            arch: "x86_64".into(),
            adapter_version: "1".into(),
            argv: vec!["rustc".into(), "-O".into(), "src/main.rs".into()],
            working_dir: None,
            env: BTreeMap::from([("PROFILE".into(), "release".into())]),
            toolchain: BTreeMap::from([("rustc".into(), "abc123".into())]),
            config: BTreeMap::new(),
            inputs: vec![
                input("src/main.rs", b"fn main(){}"),
                input("src/lib.rs", b""),
            ],
            outputs: vec![RelPath::new("out/app").unwrap()],
        }
    }

    #[test]
    fn key_is_stable_and_known() {
        let k1 = base().key().unwrap();
        let k2 = base().key().unwrap();
        assert_eq!(k1, k2);
        assert_eq!(ActionKey::parse(&k1.to_hex()).unwrap(), k1);
    }

    #[test]
    fn input_order_does_not_matter_but_argv_order_does() {
        let a = base();
        let mut b = base();
        b.inputs.reverse();
        assert_eq!(a.key().unwrap(), b.key().unwrap());

        let mut c = base();
        c.argv.swap(1, 2);
        assert_ne!(a.key().unwrap(), c.key().unwrap());
    }

    #[test]
    fn every_component_is_significant() {
        let k = base().key().unwrap();
        type Mutation = Box<dyn Fn(&mut ActionSpec)>;
        let mutations: Vec<Mutation> = vec![
            Box::new(|s| s.os = "linux".into()),
            Box::new(|s| s.arch = "aarch64".into()),
            Box::new(|s| s.adapter_version = "2".into()),
            Box::new(|s| s.argv.push("-g".into())),
            Box::new(|s| s.working_dir = Some(RelPath::new("sub").unwrap())),
            Box::new(|s| {
                s.env.insert("PROFILE".into(), "debug".into());
            }),
            Box::new(|s| {
                s.env.insert("EXTRA".into(), String::new());
            }),
            Box::new(|s| {
                s.toolchain.insert("rustc".into(), "def456".into());
            }),
            Box::new(|s| {
                s.config.insert("opt".into(), "3".into());
            }),
            Box::new(|s| s.inputs[0].digest = Digest::of(b"fn main(){ }")),
            Box::new(|s| s.inputs[0].executable = true),
            Box::new(|s| s.inputs.push(input("README", b"x"))),
            Box::new(|s| s.outputs.push(RelPath::new("out/app.pdb").unwrap())),
        ];
        for (i, m) in mutations.iter().enumerate() {
            let mut s = base();
            m(&mut s);
            assert_ne!(s.key().unwrap(), k, "mutation {i} did not change the key");
        }
    }

    #[test]
    fn length_prefixing_prevents_concatenation_ambiguity() {
        let mut a = base();
        a.argv = vec!["ab".into(), "c".into()];
        let mut b = base();
        b.argv = vec!["a".into(), "bc".into()];
        assert_ne!(a.key().unwrap(), b.key().unwrap());
    }

    #[test]
    fn validation_rejects_bad_specs() {
        let mut s = base();
        s.argv.clear();
        assert!(s.key().is_err());

        let mut s = base();
        s.env.insert("BAD-NAME".into(), "x".into());
        assert!(s.key().is_err());

        let mut s = base();
        s.outputs.push(RelPath::new("src/main.rs").unwrap());
        assert!(s.key().is_err());

        let mut s = base();
        s.inputs.push(input("src/main.rs", b"dup"));
        assert!(s.key().is_err());

        let mut s = base();
        s.argv.push("a\0b".into());
        assert!(s.key().is_err());
    }

    #[test]
    fn explain_never_contains_raw_env_values() {
        let mut s = base();
        s.env
            .insert("API_TOKEN".into(), "super-secret-value".into());
        let text: String = s
            .explain()
            .into_iter()
            .map(|(k, v)| format!("{k}={v}\n"))
            .collect();
        assert!(!text.contains("super-secret-value"));
        assert!(text.contains("env.API_TOKEN=sha256:"));
        let enc = s.canonical_encoding().unwrap();
        assert!(!enc.windows(18).any(|w| w == b"super-secret-value"));
    }

    proptest! {
        #[test]
        fn input_permutations_share_a_key(seed in any::<u64>()) {
            let mut s = base();
            for i in 0u32..8 {
                s.inputs.push(input(&format!("gen/f{i}"), &i.to_le_bytes()));
            }
            let k = s.key().unwrap();
            // Deterministic Fisher-Yates driven by the seed.
            let mut state = seed | 1;
            for i in (1..s.inputs.len()).rev() {
                state ^= state << 13; state ^= state >> 7; state ^= state << 17;
                let j = (state % (i as u64 + 1)) as usize;
                s.inputs.swap(i, j);
                s.outputs.reverse();
            }
            prop_assert_eq!(s.key().unwrap(), k);
        }
    }
}
