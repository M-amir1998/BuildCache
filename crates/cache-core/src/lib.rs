//! Pure data model for BuildCache: content digests, portable paths, result
//! manifests, canonical action keys and wire types. No I/O happens here.
#![forbid(unsafe_code)]

pub mod action;
pub mod digest;
pub mod error;
pub mod manifest;
pub mod path;
pub mod protocol;

pub use action::{ActionKey, ActionSpec, InputFile};
pub use digest::{Digest, DigestHasher, Hash};
pub use error::CoreError;
pub use manifest::{ActionResult, OutputFile};
pub use path::RelPath;
pub use protocol::Namespace;
