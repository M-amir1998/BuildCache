# ADR 0003: Atomic publication of verified blobs

Status: accepted (2026-12)

## Context

A cache that serves a partially written or unverified file poisons every
build that hits it. Crashes can happen at any point of an upload.

## Decision

Uploads stream into a private staging file in `tmp/` (same filesystem as
`cas/`) while being hashed and counted. Only if the length and SHA-256 match
the declared digest is the file fsynced, renamed into `cas/` with a
**no-clobber** rename under the blob's stripe lock (and the directory synced
on POSIX), and only then is the metadata row committed.

## Consequences

- A row never refers to bytes that were not completely written and verified.
- A crash between rename and commit leaves an invisible orphan; it is
  adopted after re-verification by a later upload, or removed by the
  reconcile that runs after an unclean shutdown.
- Every new blob costs an fsync, visible in small-upload latency
  ([benchmarks.md](../benchmarks.md)). Power-loss durability depends on the
  disk honouring flushes and is not tested.
