# Security and trust model

What BuildCache protects, whom it trusts, how, and where it stops. Reporting
a vulnerability: [SECURITY.md](../SECURITY.md).

## What is at stake

1. **Integrity of cached results.** A poisoned entry (wrong outputs under a
   valid key) is copied into every build that hits it. This is the main risk.
2. **Confidentiality** of a namespace's contents, which may include
   proprietary binaries.
3. **Availability**: a full disk or an overloaded server slows every build,
   though clients fall back to building locally.
4. **Tokens.** A write token is the ability to poison a namespace.

## Who is trusted with what

| Actor | Typical grant | Can |
|---|---|---|
| Trusted CI (main branch) | read + write on `main` | publish results everyone on `main` consumes |
| Untrusted builds (pull requests, forks) | read on `main`, or read + write on their own namespace | get hits; never publish into `main` |
| Operators | admin | stats, metrics, GC, scrub, reconcile |
| Anyone on the network | nothing | reach `/healthz` and `/readyz` only |

The server re-hashes every uploaded byte and checks every manifest's
references, so a client cannot store bytes under the wrong digest or
reference blobs that do not exist. It **cannot** check that a writer ran the
build it claims: a writer can publish any outputs under any key it can
compute. Write access is therefore the trust boundary. Give it only to builds
whose inputs you already trust, and use separate namespaces per trust
domain. The CAS is per namespace, so one namespace's writer cannot affect
another's blobs.

## Controls

**Integrity**
- Uploads are staged, hashed and length-checked server-side; a mismatch
  publishes nothing. Duplicate uploads re-hash the stored copy.
- Clients verify the SHA-256 and size of every download before any file
  appears, and restore exactly the declared outputs (a manifest naming other
  paths is refused). Paths are portable relative paths: no `..`, absolute
  paths, drive letters or reserved names, and the client refuses paths that
  pass through symbolic links or junctions.
- Manifests are immutable: a different result for an existing key gets
  `409 conflict`. Corrupt blobs found by scrub or `verify` are quarantined
  and their entries invalidated; the server acts on its own re-hash, never on
  a client's claim.

**Authentication and authorization**
- Bearer tokens in the `Authorization` header only; never in query strings
  or on the command line (the CLI reads the token from an environment
  variable).
- The server keeps only SHA-256 hashes of tokens and compares a presented
  token against every entry in constant time, without early exit. Tokens
  shorter than 24 characters are refused at startup.
- Grants are per namespace and per scope (read, write), with a separate admin
  flag. A request outside a token's namespaces gets `403` whether or not the
  namespace exists.
- **Fail closed:** the server refuses to start on a non-loopback address
  unless token authentication is configured. `auth.mode = "none"` is for
  loopback development only.
- `/metrics` requires an admin token unless `metrics.public = true`.

**Resource limits**
- Maximum blob and manifest size, upload and download admission with a queue
  timeout (`503` after it), per-transfer deadlines, global capacity and
  optional per-namespace quotas (`507`). A namespace over its quota never
  triggers eviction of other namespaces' data.

**Filesystem and logs**
- Server-side paths are built only from integer namespace ids and
  re-encoded hashes, never from request strings.
- Logs and metrics contain no tokens, no payload bytes and no unbounded
  labels (tested).

## Known limitations

- **No TLS.** The server speaks plain HTTP. Across a network, terminate TLS
  in front of it; otherwise tokens and cached binaries travel in clear text.
- **No token expiry or online rotation.** Tokens live in configuration;
  revoking or rotating one means editing it and restarting the server.
- **Rejected bodies.** Requests refused by authentication (`401`/`403`) are
  not drained, so a client sending a large body may see a connection reset
  instead of the status code.
- **No per-token rate limits** beyond the shared admission limits and quotas.
- **Access logs, not an audit log.** Each request is logged with its id,
  operation, namespace, status, outcome, size and duration, but not with the
  caller's identity, and nothing is tamper-evident.
- **Secret-dependent builds** must not use a shared namespace. Hashing a
  secret into the key does not make the outputs safe to share
  ([cache-key.md](cache-key.md)).
- The container image and the Linux build have not been run, and no external
  security review has taken place.
