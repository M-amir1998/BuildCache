//! BuildCache client library: a verified HTTP client for the `/v1` protocol
//! and the local build adapter used by `buildcache run`.
#![forbid(unsafe_code)]

pub mod client;
pub mod error;
pub mod run;

pub use client::{CacheClient, ClientConfig, RetryPolicy};
pub use error::{ClientError, Result};

#[cfg(test)]
mod tests;
