# Observability

The server writes structured logs (text or JSON, `log.format`) and exposes
Prometheus metrics at `GET /metrics` (OpenMetrics text). Example alert rules
and a Grafana dashboard live in [`deploy/`](../deploy).

**Verification status.** The metric families below are checked by an
automated test that scrapes a running server
(`documented_metric_families_are_exported` in
[`crates/cache-server/src/tests.rs`](../crates/cache-server/src/tests.rs)).
The alert rules and the dashboard are **syntax-checked only**: they have not
been loaded into Prometheus or imported into Grafana, and no alert delivery
has been tested.

## Access policy

| `auth.mode` | `metrics.public` | `/metrics` requires |
|---|---|---|
| `none` (loopback only) | — | nothing |
| `token` | `false` (default) | an admin token |
| `token` | `true` | nothing; use only when the listener is reachable solely by the scraper |

Metrics never carry namespaces, action keys, digests or tokens as labels.
Label values come from fixed sets: HTTP method (`GET`, `HEAD`, `PUT`, `POST`,
`DELETE`, `OTHER`), route *template* (or `unmatched`), status code, and small
outcome enums.

## Logs

One line per request, emitted after the response:

| Field | Meaning |
|---|---|
| `request_id` | Also returned in the `x-request-id` header and in error bodies |
| `op` | Fixed operation name: `get_blob`, `put_blob`, `stat_blob`, `verify_blob`, `get_action`, `put_action`, `delete_action`, `admin_*`, `healthz`, `readyz`, `metrics`, `other` |
| `method`, `route`, `status` | Clamped method, route template, HTTP status |
| `ns` | Namespace, only when it is a valid namespace name (empty otherwise) |
| `outcome` | `hit`, `miss`, `created`, `already_present`, `deleted`, `ok`/`corrupt`/`missing` (verify), or the error code (`conflict`, `forbidden`, `insufficient_storage`, …) |
| `bytes` | Request body size for `PUT`/`POST`, response size for `GET`, else 0 |
| `duration_ms` | Time until the response head was produced (a streamed download continues after it) |

Events emitted while a request is handled (for example a storage failure)
are inside a `request` span carrying the same `request_id`. Startup recovery,
GC (`gc`), scrub (`scrub`) and reconcile (`reconcile`) passes each log one
line with their counts and duration; a scheduled pass that changed nothing
logs at debug level. Tokens, blob content and request bodies are never
logged. `BUILDCACHE_LOG` sets the filter (default `info`).

## Metrics

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `buildcache_http_requests_total` | counter | `method`, `route`, `status` | Requests by clamped method, route template and status |
| `buildcache_http_request_duration_seconds` | histogram | `route` | Time to response head (0.5 ms … 16 s buckets) |
| `buildcache_cache_lookups_total` | counter | `kind` (`action`\|`blob`), `result` (`hit`\|`miss`) | Server-side lookups. Client-side bypasses are not visible here; see the `run` report |
| `buildcache_blob_uploads_total` | counter | `outcome` | `created`, `already_present`, `digest_mismatch`, `too_large`, `insufficient_storage`, `namespace_quota`, `timeout`, `client_error`, `internal_error` |
| `buildcache_action_publishes_total` | counter | `outcome` | `created`, `already_present`, `conflict`, `missing_blobs`, … |
| `buildcache_admission_rejects_total` | counter | `reason` (`upload_slots`\|`download_slots`) | Requests refused with 503 because the transfer queue was full |
| `buildcache_uploaded_bytes_total` | counter | — | Verified bytes received in blob uploads |
| `buildcache_downloaded_bytes_total` | counter | — | Bytes streamed to clients |
| `buildcache_active_uploads` | gauge | — | Uploads holding a transfer slot (pending uploads) |
| `buildcache_active_downloads` | gauge | — | Downloads holding a transfer slot |
| `buildcache_reserved_bytes` | gauge | — | Capacity reserved by in-flight uploads |
| `buildcache_stored_bytes` | gauge | — | Unique physical bytes stored (sum of blob sizes) |
| `buildcache_stored_blobs` | gauge | — | Number of stored blobs |
| `buildcache_stored_actions` | gauge | — | Number of action entries |
| `buildcache_logical_bytes` | gauge | — | Sum of output sizes over all action entries (a blob counted once per reference) |
| `buildcache_dedup_ratio` | gauge | — | `logical_bytes / stored_bytes`; 1.0 when empty. 3.0 means each stored byte is referenced three times on average |
| `buildcache_capacity_bytes` | gauge | — | Configured capacity |
| `buildcache_storage_errors_total` | counter | — | Internal storage failures (SQLite or filesystem) that produced a 500 |
| `buildcache_gc_runs_total` | counter | — | Completed (non-dry-run) GC passes |
| `buildcache_gc_deleted_blobs_total` | counter | — | Blobs deleted by GC |
| `buildcache_gc_deleted_bytes_total` | counter | — | Bytes reclaimed by GC |
| `buildcache_gc_evicted_actions_total` | counter | — | Action entries removed by expiry or LRU eviction |
| `buildcache_gc_last_run_timestamp_seconds` | gauge | — | Unix time of the last completed GC pass (0 if none yet) |
| `buildcache_corruption_events_total` | counter | — | Blobs found missing or not matching their digest (reads, duplicate uploads, scrub, verify) |
| `buildcache_blob_verifications_total` | counter | `outcome` (`ok`\|`corrupt`\|`missing`) | Re-hashes requested by clients after a failed download check |
| `buildcache_scrub_blobs_checked_total` | counter | — | Blobs re-hashed by scrub passes |
| `buildcache_build_info` | gauge | `version` | Constant 1 |
| `buildcache_start_time_seconds` | gauge | — | Unix time the server started |

Store gauges and storage counters are refreshed on each scrape.

Not measured by the server: client-side bypasses and restore failures (they
appear in the `buildcache run` JSON report: `result`, `reason`, `warnings`),
and local work saved by hits. A hit's `restore_ms` is not "time saved": the
saving is the build time the hit avoided, which is only known when the same
step is also built (see [benchmarks](benchmarks.md)).

## Example queries

```promql
# Action-cache hit ratio over 5 minutes (server view)
sum(rate(buildcache_cache_lookups_total{kind="action",result="hit"}[5m]))
  / sum(rate(buildcache_cache_lookups_total{kind="action"}[5m]))

# p95 latency per route (time to response head)
histogram_quantile(0.95,
  sum by (le, route) (rate(buildcache_http_request_duration_seconds_bucket[5m])))

# Share of requests that failed with an internal error
sum(rate(buildcache_http_requests_total{status="500"}[5m]))
  / sum(rate(buildcache_http_requests_total[5m]))

# Capacity utilization and deduplication
buildcache_stored_bytes / buildcache_capacity_bytes
buildcache_dedup_ratio

# Throughput
rate(buildcache_uploaded_bytes_total[5m])
rate(buildcache_downloaded_bytes_total[5m])

# Seconds since the last GC pass
time() - buildcache_gc_last_run_timestamp_seconds
```

## Alerts

[`deploy/prometheus/alerts.yml`](../deploy/prometheus/alerts.yml) defines:

| Alert | Condition | First response |
|---|---|---|
| `BuildCacheDown` | scrape target down for 2 min | check the process and `/readyz` |
| `BuildCacheCapacityHigh` | stored/capacity > 95 % for 15 min (GC normally keeps it below the 90 % high-water mark) | everything left is referenced or inside the grace period: raise capacity, lower the action TTL, or invalidate a namespace |
| `BuildCacheInsufficientStorage` | any 507 for 10 min | same as above; check namespace quotas |
| `BuildCacheInternalErrors` | > 1 % of requests return 500 for 10 min | server log by `request_id`; disk full, permissions, database locked |
| `BuildCacheStorageErrors` | any storage error in 10 min | as above |
| `BuildCacheCorruptionDetected` | any corruption event in 1 h | run `buildcache scrub`; inspect `quarantine/`; check the disk |
| `BuildCacheGcStalled` | no completed GC pass for 30 min while up for 30 min | `gc.interval_secs = 0`? GC errors in the log? |
| `BuildCacheOverloaded` | > 1 admission reject/s for 10 min | raise transfer slots or add capacity; check slow clients |

## SLO examples

Targets for a team-internal deployment, **not** measured or achieved SLAs:

- 99.5 % of action lookups per 30 days answer without a 5xx other than 503
  (overload is a deliberate, retryable signal that clients degrade on).
- p95 action lookup under 50 ms on the same LAN, measured as time to
  response head.
- Zero corrupt artifacts restored: enforced by client-side digest
  verification on every download, not by the server.
