# HTTP protocol (v1)

First-party protocol implemented in
[`crates/cache-server/src/routes.rs`](../crates/cache-server/src/routes.rs).
It is **not** the Bazel remote cache HTTP protocol or REAPI: route shapes,
digest encoding, manifest format and auth conventions differ.

## Conventions

- A digest is `<sha256-lower-hex>/<size-in-bytes>`; both parts appear in blob URLs.
- Namespaces match `[a-z0-9][a-z0-9_-]{0,62}`. Action keys are 64 lower-case hex.
- Authentication: `Authorization: Bearer <token>` when `auth.mode = "token"`.
  Tokens are never accepted in query strings.
- Every response carries `x-request-id`. Errors are JSON:

```json
{"code":"digest_mismatch","message":"...","request_id":"6f1c...-0000002a","missing":[...]}
```

## Endpoints

| Method & path | Scope | Success | Notes |
|---|---|---|---|
| `GET /healthz` | none | 200 | Liveness; does not touch the database |
| `GET /readyz` | none | 200 / 503 | 503 during startup recovery and shutdown drain |
| `GET /metrics` | admin (unless `metrics.public`) | 200 | Prometheus/OpenMetrics text; see [observability.md](observability.md) |
| `HEAD /v1/namespaces/{ns}/blobs/{hash}/{size}` | read | 200 + `Content-Length` | 404 if absent or damaged |
| `GET  /v1/namespaces/{ns}/blobs/{hash}/{size}` | read | 200 stream | `ETag: "<hash>"`, immutable; client must verify |
| `PUT  /v1/namespaces/{ns}/blobs/{hash}/{size}` | write | 201 created / 200 already present | Body is streamed, hashed and length-checked server-side |
| `GET  /v1/namespaces/{ns}/actions/{key}` | read | 200 `ActionEntry` | 404 on miss (incl. expired or broken entries) |
| `PUT  /v1/namespaces/{ns}/actions/{key}` | write | 201 created / 200 unchanged | Body: `ActionResult` JSON |
| `DELETE /v1/namespaces/{ns}/actions/{key}` | write | 204 | Explicit invalidation |
| `POST /v1/namespaces/{ns}/blobs/{hash}/{size}/verify` | read | 200 `{"digest","outcome"}` | Server re-hashes the blob: `ok`, `corrupt` (quarantined, actions invalidated) or `missing` |
| `GET /v1/admin/stats` | admin | 200 | Counts, byte totals and storage event counters (`counters`) |
| `POST /v1/admin/gc?dry_run=` | admin | 200 report | One GC pass (expire, evict, collect) |
| `POST /v1/admin/scrub?dry_run=&max_blobs=` | admin | 200 report | Re-hash up to `max_blobs` (default `gc.scrub_max_blobs_per_run`, max 100 000) |
| `POST /v1/admin/reconcile?dry_run=` | admin | 200 report | Remove orphan files and rows whose file is missing |

`PUT` of an existing blob still reads and verifies the whole body: the server
never vouches for bytes it has not seen. Clients should `HEAD` first and skip
uploads that are already present.

`verify` needs only read scope: it cannot remove good data, because the
server acts on its own re-hash, not on the caller's report. It reads the
whole blob, so it is admitted through the download slots like a `GET`.

When a blob upload is refused before or while its body is read (`503`
overloaded, `413`, a `Content-Length` that disagrees with the digest, `507`)
or a manifest is over the limit (`413`), the server reads and discards the
rest of the body (at most 8 MiB, or the declared blob size for `507`, and at
most 5 s) before replying, so the client sees the status code rather than a
connection reset. Requests refused by authentication (`401`/`403`) are not
drained: a client with a large body may see a reset instead of the status.

## Status codes and retry rules

| Status | `code` | Meaning | Retry? |
|---|---|---|---|
| 400 | `bad_request` | Malformed digest, namespace, key or manifest | No |
| 400 | `digest_mismatch` | Body length or SHA-256 differs from the URL digest | No (re-read the source) |
| 401 | `unauthorized` | Missing or invalid token | No |
| 403 | `forbidden` | Token lacks the scope for this namespace (same answer whether or not it exists) | No |
| 404 | `not_found` | Miss | No |
| 408 | `timeout` | Transfer deadline exceeded | Yes, with backoff |
| 409 | `conflict` | Key already maps to a *different* manifest | No — investigate non-determinism |
| 413 | `payload_too_large` | Blob or manifest above the configured limit | No |
| 422 | `missing_blobs` | Manifest references blobs not present; `missing` lists them | After uploading them |
| 503 | `overloaded` / `unavailable` | Admission queue full; `Retry-After: 1` | Yes, with backoff |
| 507 | `insufficient_storage` | Capacity or namespace quota exhausted | Later |
| 500 | `internal` | Server fault (details only in server logs) | No automatic retry |

## Limits

`storage.max_blob_bytes` (default 64 MiB), `limits.max_manifest_bytes`
(default 1 MiB), `limits.max_concurrent_uploads` / `max_concurrent_downloads`
with `limits.queue_timeout_ms`, and `limits.transfer_timeout_secs` per
transfer. A download producer stops when the deadline passes even if the
client stops reading, releasing its slot and pin.

Not implemented: HTTP Range, compression, resumable uploads, gRPC.
