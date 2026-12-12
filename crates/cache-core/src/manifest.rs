//! Action result manifests: the immutable value stored in the action cache.
//!
//! A manifest lists the declared output files of one successful action with
//! their digests. It deliberately contains no timestamps or host details:
//! two builders that produce identical outputs produce byte-identical
//! canonical manifests, so a concurrent republish is idempotent, while a
//! builder that produces *different* bytes for the same action key is
//! detected as a conflict instead of silently overwriting the first result.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::error::CoreError;
use crate::path::{RelPath, check_path_set};

/// Current manifest schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Upper bound on the number of outputs in one manifest.
pub const MAX_OUTPUTS: usize = 10_000;
/// Upper bound on the serialized size of a manifest.
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputFile {
    pub path: RelPath,
    pub digest: Digest,
    /// Whether the file should be restored with the executable bit (POSIX only;
    /// ignored on Windows, where executability is determined by extension).
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionResult {
    pub schema_version: u32,
    pub exit_code: i32,
    /// Output files, sorted by path.
    pub outputs: Vec<OutputFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<Digest>,
}

impl ActionResult {
    /// Build a manifest from outputs in any order; they are sorted canonically.
    pub fn new(mut outputs: Vec<OutputFile>) -> Result<Self, CoreError> {
        outputs.sort_by(|a, b| a.path.cmp(&b.path));
        let m = ActionResult {
            schema_version: MANIFEST_SCHEMA_VERSION,
            exit_code: 0,
            outputs,
            stdout: None,
            stderr: None,
        };
        m.validate()?;
        Ok(m)
    }

    /// Check every structural rule. Called on construction, before upload and
    /// by the server on receipt — a manifest from the network is untrusted.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(CoreError::InvalidManifest(format!(
                "unsupported schema_version {} (expected {})",
                self.schema_version, MANIFEST_SCHEMA_VERSION
            )));
        }
        if self.exit_code != 0 {
            return Err(CoreError::InvalidManifest(
                "only successful results (exit_code 0) are cached".into(),
            ));
        }
        if self.outputs.len() > MAX_OUTPUTS {
            return Err(CoreError::InvalidManifest(format!(
                "too many outputs ({} > {MAX_OUTPUTS})",
                self.outputs.len()
            )));
        }
        if !self.outputs.windows(2).all(|w| w[0].path < w[1].path) {
            return Err(CoreError::InvalidManifest(
                "outputs must be sorted by path with no duplicates".into(),
            ));
        }
        check_path_set(self.outputs.iter().map(|o| &o.path))?;
        Ok(())
    }

    /// Canonical serialization: compact JSON with fixed field order and sorted
    /// outputs. Only ever computed from a validated value.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        // Serializing a struct of strings, integers and vectors to a Vec cannot fail.
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Digest of the canonical serialization; identifies the manifest content.
    pub fn manifest_digest(&self) -> Digest {
        Digest::of(&self.canonical_bytes())
    }

    /// Every blob the manifest references (deduplicated, sorted).
    pub fn referenced_blobs(&self) -> Vec<Digest> {
        let mut set: BTreeSet<Digest> = self.outputs.iter().map(|o| o.digest).collect();
        set.extend(self.stdout);
        set.extend(self.stderr);
        set.into_iter().collect()
    }

    /// Sum of output sizes (logical bytes, counting duplicates).
    pub fn logical_bytes(&self) -> u64 {
        self.outputs
            .iter()
            .map(|o| o.digest.size_bytes)
            .fold(0u64, u64::saturating_add)
    }

    /// Parse and validate untrusted manifest JSON, enforcing the size bound first.
    pub fn from_json(bytes: &[u8]) -> Result<Self, CoreError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(CoreError::InvalidManifest(format!(
                "manifest is larger than {MAX_MANIFEST_BYTES} bytes"
            )));
        }
        let m: ActionResult = serde_json::from_slice(bytes)
            .map_err(|e| CoreError::InvalidManifest(format!("malformed JSON: {e}")))?;
        m.validate()?;
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(path: &str, data: &[u8]) -> OutputFile {
        OutputFile {
            path: RelPath::new(path).unwrap(),
            digest: Digest::of(data),
            executable: false,
        }
    }

    #[test]
    fn construction_sorts_and_digest_is_order_independent() {
        let a = ActionResult::new(vec![out("b", b"2"), out("a", b"1")]).unwrap();
        let b = ActionResult::new(vec![out("a", b"1"), out("b", b"2")]).unwrap();
        assert_eq!(a.outputs[0].path.as_str(), "a");
        assert_eq!(a.manifest_digest(), b.manifest_digest());
        assert_eq!(a.canonical_bytes(), b.canonical_bytes());
    }

    #[test]
    fn content_change_changes_digest() {
        let a = ActionResult::new(vec![out("a", b"1")]).unwrap();
        let b = ActionResult::new(vec![out("a", b"2")]).unwrap();
        assert_ne!(a.manifest_digest(), b.manifest_digest());
    }

    #[test]
    fn rejects_invalid_manifests() {
        assert!(ActionResult::new(vec![out("a", b"1"), out("a", b"2")]).is_err());
        assert!(ActionResult::new(vec![out("A", b"1"), out("a", b"2")]).is_err());
        assert!(ActionResult::new(vec![out("a", b"1"), out("a/b", b"2")]).is_err());

        let mut m = ActionResult::new(vec![out("a", b"1")]).unwrap();
        m.exit_code = 1;
        assert!(m.validate().is_err());
        m.exit_code = 0;
        m.schema_version = 2;
        assert!(m.validate().is_err());

        let unsorted = ActionResult {
            schema_version: 1,
            exit_code: 0,
            outputs: vec![out("b", b"1"), out("a", b"1")],
            stdout: None,
            stderr: None,
        };
        assert!(unsorted.validate().is_err());
    }

    #[test]
    fn json_parsing_rejects_hostile_input() {
        let good = ActionResult::new(vec![out("bin/x", b"x")]).unwrap();
        let bytes = good.canonical_bytes();
        assert_eq!(ActionResult::from_json(&bytes).unwrap(), good);

        let s = String::from_utf8(bytes).unwrap();
        for bad in [
            s.replace("bin/x", "../x"),
            s.replace("bin/x", "/abs"),
            s.replace("bin/x", "C:/x"),
            s.replace("bin/x", "bin\\\\x"),
            s.replace("\"exit_code\":0", "\"exit_code\":0,\"extra\":1"),
            "{".to_string(),
            "[]".to_string(),
            String::new(),
        ] {
            assert!(ActionResult::from_json(bad.as_bytes()).is_err(), "{bad}");
        }
        let huge = vec![b' '; MAX_MANIFEST_BYTES + 1];
        assert!(ActionResult::from_json(&huge).is_err());
    }

    #[test]
    fn referenced_blobs_are_deduplicated() {
        let mut m = ActionResult::new(vec![out("a", b"same"), out("b", b"same")]).unwrap();
        m.stdout = Some(Digest::of(b"same"));
        m.stderr = Some(Digest::empty());
        assert_eq!(m.referenced_blobs().len(), 2);
        assert_eq!(m.logical_bytes(), 8);
    }
}
