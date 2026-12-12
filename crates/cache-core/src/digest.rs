//! Content digests: SHA-256 of the exact bytes plus their length.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::error::CoreError;

/// Length of a SHA-256 hash in bytes.
pub const HASH_LEN: usize = 32;

/// Raw SHA-256 hash value with a strict canonical text form (64 lower-case hex chars).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash([u8; HASH_LEN]);

impl Hash {
    pub const fn from_bytes(bytes: [u8; HASH_LEN]) -> Self {
        Hash(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; HASH_LEN] {
        &self.0
    }

    /// SHA-256 of `data`.
    pub fn of(data: &[u8]) -> Self {
        let out: [u8; HASH_LEN] = Sha256::digest(data).into();
        Hash(out)
    }

    /// Canonical lower-case hex encoding.
    pub fn to_hex(&self) -> String {
        to_hex(&self.0)
    }

    /// Parse the canonical form. Upper-case hex, prefixes, whitespace and any
    /// other length are rejected so that every hash has exactly one spelling.
    pub fn parse_hex(s: &str) -> Result<Self, CoreError> {
        let bytes = s.as_bytes();
        if bytes.len() != HASH_LEN * 2 {
            return Err(CoreError::InvalidDigest(format!(
                "hash must be {} lower-case hex characters, got {}",
                HASH_LEN * 2,
                bytes.len()
            )));
        }
        let mut out = [0u8; HASH_LEN];
        for (i, pair) in bytes.chunks_exact(2).enumerate() {
            let hi = hex_val(pair[0])?;
            let lo = hex_val(pair[1])?;
            out[i] = (hi << 4) | lo;
        }
        Ok(Hash(out))
    }

    /// First `n` hex characters, for compact human-readable output only.
    pub fn short(&self, n: usize) -> String {
        let mut s = self.to_hex();
        s.truncate(n.min(HASH_LEN * 2));
        s
    }
}

fn hex_val(c: u8) -> Result<u8, CoreError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        _ => Err(CoreError::InvalidDigest(
            "hash must contain only lower-case hex characters".into(),
        )),
    }
}

pub(crate) fn to_hex(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(TABLE[(b >> 4) as usize] as char);
        s.push(TABLE[(b & 0x0f) as usize] as char);
    }
    s
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({})", self.short(16))
    }
}

impl FromStr for Hash {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Hash::parse_hex(s)
    }
}

impl Serialize for Hash {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Hash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Hash::parse_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Identity of an immutable blob: SHA-256 of the exact bytes and their length.
///
/// Both parts are always verified by whoever stores or receives the bytes; a
/// digest supplied by a peer is only a claim until the bytes have been hashed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Digest {
    pub hash: Hash,
    pub size_bytes: u64,
}

impl Digest {
    pub const fn new(hash: Hash, size_bytes: u64) -> Self {
        Digest { hash, size_bytes }
    }

    /// Digest of an in-memory byte slice.
    pub fn of(data: &[u8]) -> Self {
        Digest {
            hash: Hash::of(data),
            size_bytes: data.len() as u64,
        }
    }

    /// The digest of the empty blob, which is a valid, storable value.
    pub fn empty() -> Self {
        Digest::of(&[])
    }

    /// Parse a size path segment: decimal, no sign, no leading zeros.
    pub fn parse_size(s: &str) -> Result<u64, CoreError> {
        if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(CoreError::InvalidDigest(
                "size must be a decimal integer".into(),
            ));
        }
        if s.len() > 1 && s.starts_with('0') {
            return Err(CoreError::InvalidDigest(
                "size must not have leading zeros".into(),
            ));
        }
        s.parse::<u64>()
            .map_err(|_| CoreError::InvalidDigest("size does not fit in 64 bits".into()))
    }

    /// Parse `<hash>/<size>` (the form used in URLs and CLI arguments).
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        let (h, n) = s
            .split_once('/')
            .ok_or_else(|| CoreError::InvalidDigest("expected <sha256-hex>/<size>".into()))?;
        Ok(Digest {
            hash: Hash::parse_hex(h)?,
            size_bytes: Digest::parse_size(n)?,
        })
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.hash, self.size_bytes)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({}/{})", self.hash.short(16), self.size_bytes)
    }
}

impl FromStr for Digest {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Digest::parse(s)
    }
}

/// Incremental hasher that also counts bytes, so stream consumers verify both
/// the hash and the length with one pass and bounded memory.
#[derive(Clone, Default)]
pub struct DigestHasher {
    inner: Sha256,
    len: u64,
}

impl fmt::Debug for DigestHasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DigestHasher")
            .field("len", &self.len)
            .finish()
    }
}

impl DigestHasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
        self.len += data.len() as u64;
    }

    /// Bytes hashed so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn finish(self) -> Digest {
        let out: [u8; HASH_LEN] = self.inner.finalize().into();
        Digest {
            hash: Hash(out),
            size_bytes: self.len,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // Known-answer vectors from FIPS 180-2 / NIST examples.
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn empty_blob_vector() {
        let d = Digest::empty();
        assert_eq!(d.hash.to_hex(), EMPTY);
        assert_eq!(d.size_bytes, 0);
    }

    #[test]
    fn abc_vector_and_streaming_agree() {
        assert_eq!(Hash::of(b"abc").to_hex(), ABC);
        let mut h = DigestHasher::new();
        h.update(b"a");
        h.update(b"");
        h.update(b"bc");
        assert_eq!(h.finish(), Digest::of(b"abc"));
    }

    #[test]
    fn rejects_non_canonical_hashes() {
        assert!(Hash::parse_hex(&ABC.to_uppercase()).is_err());
        assert!(Hash::parse_hex(&ABC[..63]).is_err());
        assert!(Hash::parse_hex(&format!("{ABC}0")).is_err());
        assert!(Hash::parse_hex(&format!(" {}", &ABC[1..])).is_err());
        assert!(Hash::parse_hex(&format!("g{}", &ABC[1..])).is_err());
        assert!(Hash::parse_hex("").is_err());
    }

    #[test]
    fn size_parsing_is_strict() {
        assert_eq!(Digest::parse_size("0").unwrap(), 0);
        assert_eq!(Digest::parse_size("1048576").unwrap(), 1_048_576);
        assert!(Digest::parse_size("").is_err());
        assert!(Digest::parse_size("01").is_err());
        assert!(Digest::parse_size("-1").is_err());
        assert!(Digest::parse_size("+1").is_err());
        assert!(Digest::parse_size("1e3").is_err());
        assert!(Digest::parse_size("18446744073709551616").is_err());
        assert_eq!(
            Digest::parse_size("18446744073709551615").unwrap(),
            u64::MAX
        );
    }

    #[test]
    fn digest_text_and_json_round_trip() {
        let d = Digest::of(b"hello");
        let text = d.to_string();
        assert_eq!(Digest::parse(&text).unwrap(), d);
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<Digest>(&json).unwrap(), d);
        assert!(serde_json::from_str::<Digest>(r#"{"hash":"ab","size_bytes":1}"#).is_err());
        let extra = format!(r#"{{"hash":"{EMPTY}","size_bytes":0,"x":1}}"#);
        assert!(serde_json::from_str::<Digest>(&extra).is_err());
    }

    proptest! {
        #[test]
        fn hex_round_trip(bytes in proptest::array::uniform32(any::<u8>())) {
            let h = Hash::from_bytes(bytes);
            prop_assert_eq!(Hash::parse_hex(&h.to_hex()).unwrap(), h);
        }

        #[test]
        fn chunked_hash_matches_one_shot(data in proptest::collection::vec(any::<u8>(), 0..4096), split in 0usize..4096) {
            let split = split.min(data.len());
            let mut h = DigestHasher::new();
            h.update(&data[..split]);
            h.update(&data[split..]);
            prop_assert_eq!(h.finish(), Digest::of(&data));
        }

        #[test]
        fn arbitrary_strings_never_panic(s in ".{0,80}") {
            let _ = Digest::parse(&s);
            let _ = Hash::parse_hex(&s);
        }
    }
}
