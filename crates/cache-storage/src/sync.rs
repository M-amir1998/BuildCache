//! In-process coordination primitives.
//!
//! * [`Stripes`] — a fixed array of mutexes indexed by a hash of
//!   `(namespace, blob hash)`. Publication, repair and GC deletion of one
//!   blob hold its stripe, so they never interleave. Memory is bounded
//!   (the stripe count is fixed) and a thread only ever holds one stripe,
//!   so stripes cannot deadlock with each other. Lock order when combined
//!   with the database: stripe first, then the SQLite writer.
//! * [`Pins`] — reference counts of blobs being streamed to readers. GC
//!   skips pinned blobs, so an in-progress download is never cut short by a
//!   deletion.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cache_core::Hash;

pub(crate) const STRIPES: usize = 256;

#[derive(Debug)]
pub(crate) struct Stripes {
    locks: Vec<Mutex<()>>,
}

impl Stripes {
    pub fn new() -> Self {
        Stripes {
            locks: (0..STRIPES).map(|_| Mutex::new(())).collect(),
        }
    }

    pub fn lock(&self, ns_id: i64, hash: &Hash) -> MutexGuard<'_, ()> {
        let b = hash.as_bytes();
        let idx = (usize::from(b[0]) ^ usize::from(b[31]) ^ (ns_id as usize)) % STRIPES;
        self.locks[idx]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

type PinMap = HashMap<(i64, Hash), u32>;

#[derive(Debug, Default)]
pub(crate) struct Pins {
    map: Arc<Mutex<PinMap>>,
}

impl Pins {
    pub fn pin(&self, ns_id: i64, hash: Hash) -> PinGuard {
        let mut m = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        *m.entry((ns_id, hash)).or_insert(0) += 1;
        PinGuard {
            map: Arc::clone(&self.map),
            key: (ns_id, hash),
        }
    }

    pub fn is_pinned(&self, ns_id: i64, hash: &Hash) -> bool {
        let m = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        m.contains_key(&(ns_id, *hash))
    }

    pub fn count(&self) -> usize {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Releases a pin when dropped (RAII), including on cancellation.
#[derive(Debug)]
pub struct PinGuard {
    map: Arc<Mutex<PinMap>>,
    key: (i64, Hash),
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        let mut m = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = m.get_mut(&self.key) {
            *c -= 1;
            if *c == 0 {
                m.remove(&self.key);
            }
        }
    }
}
