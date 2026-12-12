# ADR 0001: Single-node scope

Status: accepted (2026-12)

## Context

A build cache can be a single process on one disk, or a replicated
service. Replication brings consensus or at least careful anti-entropy,
cross-node GC and partition handling, and it is hard to test well on one
16 GB laptop.

## Decision

One server process owns one store directory on a local filesystem. An OS
lock on `LOCK` refuses a second process on the same root. Network
filesystems are not supported.

## Consequences

- Crash consistency, GC and races can be reasoned about and tested
  exhaustively in-process (fault injection, kill tests, race stress).
- No high availability: while the server is down, clients build locally
  (`bypass`). The cache being disposable makes this acceptable.
- Scaling out means a different design, listed on the roadmap, not a
  configuration change.
