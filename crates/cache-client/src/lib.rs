//! BuildCache client library: a verified HTTP client for the `/v1` protocol.
#![forbid(unsafe_code)]

pub mod client;
pub mod error;

pub use client::{CacheClient, ClientConfig, RetryPolicy};
pub use error::{ClientError, Result};

#[cfg(test)]
mod tests;
