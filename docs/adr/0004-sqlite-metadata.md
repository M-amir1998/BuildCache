# ADR 0004: SQLite for metadata

Status: accepted (2026-12)

## Context

Blob rows, action entries, references, access times and GC marks must
change together atomically, survive crashes, and support queries such as
"unreferenced blobs older than the grace period, oldest first".

## Decision

Use SQLite (bundled through `rusqlite`) in WAL mode with `synchronous=FULL`
and foreign keys, one writer connection and a small reader pool. Schema
changes are ordered migrations keyed by `PRAGMA user_version`; a newer
schema than the binary supports is refused.

## Consequences

- Transactions give all-or-nothing manifests and GC marking; the foreign key
  from references to blobs makes deleting a referenced blob impossible even
  if a query were wrong.
- Single-writer throughput is bounded; at this scale writes are short and
  file I/O dominates.
- No external database to operate. Backups need the server stopped, or the
  store is simply rebuilt.
