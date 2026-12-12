# ADR 0007: Coordinating garbage collection with uploads and reads

Status: accepted (2026-12)

## Context

GC must never delete a blob that a reader is streaming, that a manifest
references, or that a client uploaded moments ago and is about to reference.
It also must not delete the bytes of a concurrent re-upload.

## Decision

- One GC pass at a time (an async mutex).
- Mark, then delete: candidates are marked `deleting` in one write
  transaction (unreferenced, last access older than the grace period, not
  pinned); marked rows are invisible to readers and to `put_action`.
- Delete each marked blob under its stripe lock after re-checking that it is
  still marked and unpinned. An upload of the same bytes takes the stripe
  and resurrects the row, and the re-check then skips it.
- Readers pin blobs while streaming; uploads reserve space before reading.
- Eviction counts every unreferenced byte toward its target, including bytes
  still inside the grace period, so repeated passes cannot empty the cache.

## Consequences

- The race table in [storage.md](../storage.md) holds, and a stress test
  runs GC concurrently with uploads, publishes and reads.
- Unreferenced blobs live at least the grace period (default 900 s).
- A crash after marking is finished at the next start.
