# ADR 0005: A first-party HTTP protocol first

Status: accepted (2026-12)

## Context

Existing build tools speak the Bazel HTTP cache protocol or the gRPC-based
Remote Execution API. Implementing either faithfully is a large compatibility
project; implementing it partially and claiming compatibility would be
misleading.

## Decision

Define a small first-party HTTP/1.1 protocol
([protocol.md](../protocol.md)): digest-addressed blob routes, action routes
with JSON manifests, JSON errors with stable codes, bearer tokens in headers
only. Ship a first-party client and a `run` adapter that use it.

## Consequences

- Easy to inspect with standard tools, easy to test end to end, and the
  semantics (verification, conflicts, missing blobs) are explicit.
- No third-party build tool can use the server without an adapter; a Bazel
  or REAPI adapter is on the roadmap and would need real compatibility
  tests before being claimed.
