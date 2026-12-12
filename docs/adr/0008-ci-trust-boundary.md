# ADR 0008: Write access is the CI trust boundary

Status: accepted (2026-12)

## Context

The server can verify that bytes match digests and that manifests reference
existing blobs. It cannot verify that a writer actually ran the build it
claims. A pull request from a fork that can publish to `main` can poison
every later build on `main`.

## Decision

Tokens are scoped per namespace with separate read and write grants and a
separate admin flag. The documented setup gives trusted CI (protected
branches) write access to `main`, untrusted builds read-only access or their
own namespace, and binds tokens in Jenkins with Credentials Binding. Clients
still verify every download and restore only declared outputs.

## Consequences

- An untrusted build can benefit from hits but cannot change what others
  receive.
- Anyone holding a write token for a namespace is trusted with its
  integrity; protect those tokens like signing keys.
- Secret-dependent builds need their own namespace, because outputs can
  embed secrets regardless of how the key is computed.
