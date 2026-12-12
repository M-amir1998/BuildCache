//! Test-only crash injection.
//!
//! In test builds, `hit(point)` aborts the process when the environment
//! variable `BUILDCACHE_FAULT` equals `point`. The recovery tests run a child
//! copy of the test binary with that variable set, let it die at the chosen
//! point, then reopen the same store and check the invariants. In non-test
//! builds `hit` compiles to nothing, so no production code path or endpoint
//! can trigger it.

#[cfg(test)]
pub(crate) fn hit(point: &'static str) {
    if std::env::var("BUILDCACHE_FAULT").ok().as_deref() == Some(point) {
        eprintln!("fault injection: aborting at {point}");
        std::process::abort();
    }
}

#[cfg(not(test))]
#[inline(always)]
pub(crate) fn hit(_point: &'static str) {}
