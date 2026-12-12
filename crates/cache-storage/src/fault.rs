//! Test-only crash injection.
//!
//! In test builds, `hit(point)` terminates the process when the environment
//! variable `BUILDCACHE_FAULT` equals `point`. The recovery tests run a child
//! copy of the test binary with that variable set, let it die at the chosen
//! point, then reopen the same store and check the invariants. In non-test
//! builds `hit` compiles to nothing, so no production code path or endpoint
//! can trigger it.
//!
//! The process exits immediately with [`FAULT_EXIT`]: no destructor, unwind
//! or cleanup code runs (temp files stay, locks are released by the OS, the
//! open marker stays). That models a process crash or kill, not power loss —
//! the operating system still writes back its page cache. `exit` is used
//! rather than `abort` so Windows Error Reporting is not invoked.

/// Exit code of a process stopped by fault injection.
#[cfg(test)]
pub(crate) const FAULT_EXIT: i32 = 86;

#[cfg(test)]
pub(crate) fn hit(point: &'static str) {
    if std::env::var("BUILDCACHE_FAULT").ok().as_deref() == Some(point) {
        eprintln!("fault injection: stopping at {point}");
        std::process::exit(FAULT_EXIT);
    }
}

#[cfg(not(test))]
#[inline(always)]
pub(crate) fn hit(_point: &'static str) {}
