# ADR 0006: Immutable action manifests

Status: accepted (2026-12)

## Context

Two builders can publish results for the same key. If the second silently
replaced the first, non-deterministic builds would go unnoticed and clients
could observe different results for the same key over time.

## Decision

An action entry never changes. Publishing the identical manifest again is a
no-op (`200`); publishing a different one for an existing key is refused
with `409 conflict`. Entries are removed only by explicit invalidation,
TTL expiry, LRU eviction, or the loss or quarantine of a blob it
references.

## Consequences

- Non-determinism is detected and reported instead of hidden.
- The first published result wins. If it was wrong, an operator invalidates
  it (`buildcache action delete`).
- A manifest is accepted only when every blob it references is present, so
  an entry is never published ahead of its outputs.
