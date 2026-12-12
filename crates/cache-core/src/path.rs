//! Portable relative path policy for declared inputs and outputs.
//!
//! A [`RelPath`] is a forward-slash separated path relative to a workspace
//! root that is safe to materialise on both Windows and POSIX filesystems:
//!
//! * not empty, at most [`MAX_PATH_BYTES`] bytes, at most [`MAX_COMPONENTS`] components;
//! * no leading or trailing `/`, no empty, `.` or `..` components;
//! * no backslash, colon, NUL or control characters, and none of `< > " | ? *`
//!   (rules out Windows drive letters, UNC prefixes and alternate data streams);
//! * no component ending in `.` or space (Windows silently strips those);
//! * no Windows reserved device names (`CON`, `NUL`, `COM1`, ... with or without extension).
//!
//! Sets of paths (a manifest's outputs, an action's inputs) are additionally
//! checked for duplicates, case-folding collisions and file/directory prefix
//! conflicts by [`check_path_set`].

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_COMPONENT_BYTES: usize = 255;
pub const MAX_COMPONENTS: usize = 64;

const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// A validated, portable, workspace-relative path.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(String);

impl RelPath {
    pub fn new(s: &str) -> Result<Self, CoreError> {
        validate(s)?;
        Ok(RelPath(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// Key used for case-insensitive collision detection.
    fn fold_key(&self) -> String {
        self.0.to_lowercase()
    }
}

fn validate(s: &str) -> Result<(), CoreError> {
    if s.is_empty() {
        return Err(CoreError::path(s, "path is empty"));
    }
    if s.len() > MAX_PATH_BYTES {
        return Err(CoreError::path(s, "path is too long"));
    }
    if s.starts_with('/') {
        return Err(CoreError::path(s, "path must be relative"));
    }
    if s.ends_with('/') {
        return Err(CoreError::path(s, "path must not end with '/'"));
    }
    let mut count = 0usize;
    for comp in s.split('/') {
        count += 1;
        if count > MAX_COMPONENTS {
            return Err(CoreError::path(s, "path has too many components"));
        }
        validate_component(s, comp)?;
    }
    Ok(())
}

fn validate_component(full: &str, comp: &str) -> Result<(), CoreError> {
    if comp.is_empty() {
        return Err(CoreError::path(full, "path has an empty component"));
    }
    if comp == "." || comp == ".." {
        return Err(CoreError::path(full, "path must not contain '.' or '..'"));
    }
    if comp.len() > MAX_COMPONENT_BYTES {
        return Err(CoreError::path(full, "path component is too long"));
    }
    for c in comp.chars() {
        if c.is_control() {
            return Err(CoreError::path(full, "path contains a control character"));
        }
        if matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') {
            return Err(CoreError::path(
                full,
                "path contains a character that is not portable (\\ : < > \" | ? *)",
            ));
        }
    }
    if comp.ends_with('.') || comp.ends_with(' ') {
        return Err(CoreError::path(
            full,
            "path component must not end with '.' or space",
        ));
    }
    let stem = comp.split('.').next().unwrap_or(comp).to_ascii_lowercase();
    let stem = stem.trim_end_matches(' ');
    if RESERVED.contains(&stem) {
        return Err(CoreError::path(full, "path uses a reserved device name"));
    }
    Ok(())
}

/// Validate a set of paths that will be materialised side by side:
/// no duplicates, no case-folding collisions, and no path that is also a
/// directory prefix of another (a file cannot also be a directory).
pub fn check_path_set<'a, I>(paths: I) -> Result<(), CoreError>
where
    I: IntoIterator<Item = &'a RelPath>,
{
    let mut folded: HashMap<String, &RelPath> = HashMap::new();
    let mut all: BTreeSet<&str> = BTreeSet::new();
    for p in paths {
        if !all.insert(p.as_str()) {
            return Err(CoreError::path(p.as_str(), "duplicate path"));
        }
        if folded.insert(p.fold_key(), p).is_some() {
            return Err(CoreError::path(
                p.as_str(),
                "path collides with another path when case is ignored",
            ));
        }
    }
    // A declared file must not also be an ancestor directory of another
    // declared path. Check every proper ancestor of every path, using folded
    // keys so "Out" (file) vs "out/x" is caught on case-insensitive filesystems.
    for (key, path) in &folded {
        let mut end = 0usize;
        while let Some(pos) = key[end..].find('/') {
            let ancestor = &key[..end + pos];
            if folded.contains_key(ancestor) {
                return Err(CoreError::path(
                    path.as_str(),
                    "path is inside another declared file path",
                ));
            }
            end += pos + 1;
        }
    }
    Ok(())
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RelPath({:?})", self.0)
    }
}

impl Serialize for RelPath {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RelPath {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        RelPath::new(&s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn p(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn accepts_ordinary_paths() {
        for ok in [
            "a",
            "out/bin/tool.exe",
            "src/main.rs",
            ".hidden/file",
            "a b/c-d_e.f",
            "résumé.txt",
            "x..y",
        ] {
            assert!(RelPath::new(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn rejects_unsafe_paths() {
        for bad in [
            "",
            "/etc/passwd",
            "a/",
            "a//b",
            "./a",
            "a/./b",
            "../a",
            "a/../../b",
            "..",
            "a\\b",
            "C:/Windows",
            "c:file",
            "//server/share",
            "\\\\server\\share",
            "file.txt:stream",
            "CON",
            "con.txt",
            "dir/nul",
            "LPT1.log",
            "Com9",
            "trailing.",
            "trailing ",
            "nul\0byte",
            "tab\there",
            "what?",
            "star*",
            "pipe|",
        ] {
            assert!(RelPath::new(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(RelPath::new(&"a".repeat(256)).is_err());
        assert!(RelPath::new(&vec!["a"; 65].join("/")).is_err());
        assert!(RelPath::new(&vec!["abcdefghij"; 100].join("/")).is_err());
    }

    #[test]
    fn path_set_rules() {
        assert!(check_path_set(&[p("a"), p("b"), p("c/d")]).is_ok());
        assert!(check_path_set(&[p("a"), p("a")]).is_err());
        assert!(check_path_set(&[p("Out/a"), p("out/A")]).is_err());
        assert!(check_path_set(&[p("out"), p("out/a")]).is_err());
        assert!(check_path_set(&[p("Out"), p("out/a")]).is_err());
        // "out-x" sorts between "out" and "out/a" but is not a prefix conflict.
        assert!(check_path_set(&[p("out"), p("out-x"), p("outer/a")]).is_ok());
        assert!(check_path_set(&[p("out"), p("out-x"), p("out/a")]).is_err());
    }

    proptest! {
        #[test]
        fn accepted_paths_have_no_traversal(s in "[a-zA-Z0-9._/ -]{1,40}") {
            if let Ok(rp) = RelPath::new(&s) {
                prop_assert!(!rp.as_str().starts_with('/'));
                for c in rp.components() {
                    prop_assert!(c != "." && c != ".." && !c.is_empty());
                }
            }
        }

        #[test]
        fn arbitrary_input_never_panics(s in "\\PC{0,64}") {
            let _ = RelPath::new(&s);
        }
    }
}
