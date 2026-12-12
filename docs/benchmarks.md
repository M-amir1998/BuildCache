# Benchmarks

Measured on one laptop, over loopback, on 2026-12-12 at commit `cd61245`.
These numbers describe this implementation on this machine. They are not a
comparison with other caches and they do not predict performance over a real
network.

![Fixture build: compiler alone, cache disabled, cold and warm](assets/bench-build.svg)

## Reproduce

```sh
cargo build --release --locked -p cache-cli -p cache-bench
target/release/buildcache-bench --reps 3 --publish docs/benchmarks
python scripts/plot_bench.py      # needs matplotlib; reads only docs/benchmarks/summary.json
```

The full run takes about a minute. `--quick --reps 1` is a smoke test that CI
runs; its numbers are not measurements. Raw trials (`raw.jsonl`), the run's
own summary and the temporary stores are written under `bench-results/`,
which is git-ignored. The committed files are
[summary.json](benchmarks/summary.json) (every series, with the environment)
and [summary.csv](benchmarks/summary.csv) (one row per series). Every plot is
drawn from `summary.json`, and the script produces identical SVG bytes on
every run.

## Machine

| Item | Value |
|---|---|
| CPU | 13th Gen Intel Core i5-1335U (12 logical CPUs; laptop, power management on) |
| RAM | 16 GB (15.6 GiB) |
| OS | Windows 11 Pro 10.0.26300, 64-bit, NTFS on NVMe |
| Toolchain | rustc 1.95.0, release profile (`codegen-units = 4`) |
| Network | loopback; client and server on the same machine, sharing the CPUs |
| Commit | `cd61245`, clean tree (recorded in `summary.json`) |

## Method

- **Real components.** Each run starts the real `buildcache serve` binary
  with a fresh store directory and drives it with the real `cache-client`
  library (the code behind the CLI). The build comparison runs the real
  `buildcache run` process. Nothing is mocked.
- **Repetitions.** Every workload runs 3 times, each time against a fresh
  server and store. Percentiles are computed within each repetition. The
  tables give the **median across repetitions**, with min–max in brackets
  where shown. No repetition was discarded; failed trials are recorded in
  `summary.json` (`failed_trials`), and this run had none.
- **Percentiles.** Nearest rank. p99 is reported only for series with at
  least 100 samples per repetition, otherwise "–".
- **Clock and warm-up.** All latency is measured with the monotonic clock
  (`std::time::Instant`) around one client call, including the client's
  SHA-256 verification of what it sends or receives. Each transfer series starts with 2 untimed requests.
  Each build comparison starts with one untimed cache-disabled build, so the
  first timed mode does not alone pay for cold compiler and file caches.
- **Payloads.** Seeded (`--seed 42`) pseudo-random bytes, distinct per
  request, so nothing is compressible and "cold" uploads really are new.
- **Durability is on.** The server runs with its normal settings: every new
  blob is fsynced and published atomically, and SQLite uses
  `synchronous=FULL`. Cold writes pay for that.
- **No client retries.** The benchmark client makes one attempt per request,
  so rejections (`503`, `507`) are counted, not hidden by retries. Errors and
  rejections are counted separately; this run had 0 errors.
- **Resources.** The server's peak memory is the operating system's peak
  working set for the process (Windows `PeakWorkingSet64`; Linux reads
  `VmHWM`). Server CPU is CPU seconds divided by wall seconds, so 1.0 means
  one core fully busy. Client-side resources are not measured.

## Results

### Blob transfers (one sequential client)

![Blob transfer throughput by payload size](assets/bench-transfers.svg)

| Workload | Size | n/rep | p50 ms (min–max) | p95 ms | p99 ms | MiB/s (min–max) |
|---|---|---|---|---|---|---|
| cold_upload | 1 KiB | 200 | 5.82 (3.89–6.30) | 7.73 | 8.32 | 0.2 (0.2–0.2) |
| duplicate_upload | 1 KiB | 200 | 1.87 (1.55–2.40) | 3.25 | 5.04 | 0.5 (0.4–0.6) |
| warm_download | 1 KiB | 200 | 0.78 (0.63–0.78) | 1.05 | 1.23 | 1.2 (1.2–1.5) |
| cold_upload | 64 KiB | 200 | 4.40 (4.22–6.59) | 7.20 | 9.26 | 12.9 (9.3–13.4) |
| duplicate_upload | 64 KiB | 200 | 2.17 (1.90–2.86) | 3.03 | 3.43 | 28.4 (21.3–29.5) |
| warm_download | 64 KiB | 200 | 0.63 (0.63–0.99) | 1.03 | 1.66 | 80.8 (52.2–80.8) |
| cold_upload | 1 MiB | 64 | 7.17 (7.16–10.38) | 11.90 | – | 117.1 (85.2–120.7) |
| duplicate_upload | 1 MiB | 64 | 7.27 (6.46–7.62) | 20.14 | – | 113.6 (108.1–125.4) |
| warm_download | 1 MiB | 64 | 2.51 (2.11–2.87) | 3.32 | – | 376.4 (332.1–443.0) |
| cold_upload | 8 MiB | 8 | 27.64 (27.06–36.88) | 31.53 | – | 266.8 (203.5–274.7) |
| duplicate_upload | 8 MiB | 8 | 35.27 (30.86–40.70) | 45.16 | – | 204.1 (185.9–239.2) |
| warm_download | 8 MiB | 8 | 22.09 (19.61–31.55) | 43.29 | – | 284.0 (257.5–300.5) |

Every warm download was verified against its digest (`verified` in the
summary equals the sample count).

- Small cold uploads cost about 4–6 ms regardless of size: the cost is the
  fsync of the new file and the SQLite commit, not the bytes.
- A duplicate upload still sends the whole body. The server stages, verifies
  and fsyncs it like any upload, then re-hashes its stored copy before it
  answers, so it never confirms a copy that has silently decayed (a decayed
  copy is repaired from the upload). At 8 MiB this extra hash makes a
  duplicate slower than a new write. `buildcache run` avoids the cost: it
  checks which blobs exist before uploading.
- The server streams downloads from disk; the client hashes every byte and
  rejects a mismatch. On one client this reaches roughly 280–380 MiB/s from
  1 MiB upward.

### Action manifests

| Workload | n/rep | p50 ms (min–max) | p95 ms | p99 ms | ops/s | observed hit rate |
|---|---|---|---|---|---|---|
| action_publish (4 outputs) | 200 | 1.48 (1.08–1.66) | 2.23 | 2.60 | 632 | – |
| action_lookup hit | 400 | 0.85 (0.48–0.93) | 1.42 | 1.72 | 1204 | 1.000 (1.000–1.000) |
| action_lookup miss | 400 | 0.19 (0.17–0.29) | 0.37 | 0.45 | 4613 | 0.000 (0.000–0.000) |
| action_lookup mixed_80_20 | 400 | 0.46 (0.45–0.49) | 1.08 | 1.43 | 1976 | 0.797 (0.797–0.833) |

The mixed series draws hits with probability 0.8 from the seeded generator;
the rate shown is the one observed. A hit returns and parses the manifest;
a miss is a small JSON `404` error.

**Deduplication accounting.** The 200 published actions reference 4 outputs
each, drawn from a pool of 100 distinct 64 KiB blobs: 50 MiB of logical
output stored as 6.25 MiB of physical blobs, a ratio of 8.0. The ratio is set
by how the workload was built. It shows that the server's logical/physical
accounting is correct (measured as before/after deltas of the server's
statistics); it is not a claim about how much real builds share.

### Concurrent downloads (64 KiB)

![Concurrent 64 KiB downloads](assets/bench-concurrency.svg)

| Clients | requests/rep | p50 ms (min–max) | p95 ms | p99 ms | aggregate MiB/s (min–max) | requests/s |
|---|---|---|---|---|---|---|
| 1 | 64 | 0.71 (0.68–0.81) | 1.07 | – | 82 (72–85) | 1304 |
| 4 | 256 | 0.83 (0.72–0.84) | 1.40 | 2.64 | 252 (213–266) | 4040 |
| 8 | 512 | 1.19 (1.02–1.21) | 1.98 | 2.57 | 387 (303–451) | 6190 |
| 16 | 1024 | 2.21 (1.78–2.47) | 3.53 | 4.39 | 421 (376–500) | 6731 |

Throughput grows to about 8 clients and then flattens while latency keeps
rising. The clients (with their digest checks) and the server share
the same 12 logical CPUs, so this curve understates what a dedicated
server machine would sustain.

During the transfer, action and concurrency workloads together, the server
process peaked at **15.5 MiB** working set (15.5–16.0) and kept an average of
**0.90 cores** busy (0.88–0.93).

### Bounded saturation

32 clients download 4 MiB blobs back to back, without backoff, from a server
configured with 2 download slots and a 20 ms admission queue: far more demand
than it admits.

| Admitted per rep | Rejected (`503`) | Reject rate (min–max) | Admitted p50 ms (min–max) | Admitted p95 ms | Errors |
|---|---|---|---|---|---|
| 64 / 99 / 93 | 1280 in total | 0.818 (0.807–0.875) | 30.64 (30.53–33.36) | 37.56 | 0 |

Admission control does what it is for: excess requests are refused within
the queue timeout instead of queueing without bound, and admitted requests
keep a bounded latency. Server memory stayed at a 13.2 MiB peak working set
(12.9–13.3) with 2.43 cores busy. Real clients retry with backoff; these
deliberately do not.

### Garbage collection under capacity pressure

96 uploads of 1 MiB, each followed by publishing an action that references
it, into a store with 32 MiB capacity (low-water mark 75%) and no grace
period. Scheduled GC is disabled, so every collection is triggered by an
upload that needs room.

| Uploads | Upload p50 ms (min–max) | p95 ms | GC runs | Actions evicted | Bytes deleted | Rejected (`507`) | Final physical bytes |
|---|---|---|---|---|---|---|---|
| 96 per rep | 10.94 (8.63–17.96) | 25.15 | 8 | 64 | 64 MiB | 0 | 32 MiB |

All three repetitions gave identical GC counts. Each collection brought the
store from capacity down to the low-water mark (24 MiB, by evicting the 8
least recently used actions and their blobs), the store never exceeded its
capacity, no upload was refused, and no publish found its blob missing. The
p95 includes the uploads that waited for a collection.

### Build: cache disabled vs cold vs warm

The example fixture (`examples/fixture`, a small Rust program compiled with
`rustc`) built in a fresh workspace three ways, timed as the wall-clock of
the whole `buildcache run` process. The fixture's self-test runs after every
build, outside the timed region, and passed every time.

| Mode | Result | Wall-clock ms (min–max) | key ms | compile ms | upload ms | restore ms | bytes moved |
|---|---|---|---|---|---|---|---|
| cache disabled | bypass | 531 (522–532) | 67 | 445 | 0.0 | 0.0 | 0 KiB |
| cold cache | miss | 504 (501–541) | 54 | 433 | 12.2 | 0.0 | 150 KiB |
| warm cache | hit | 85 (79–87) | 57 | 0 | 0.0 | 8.1 | 150 KiB |

"Cache disabled" is `buildcache run` with no server configured. It still
computes the action key (55–67 ms) before it runs the compiler, so the
baseline without any cache machinery is the compile step alone, as timed by
the runner: 445 ms (443–463), the gray bar in the chart.

- A warm hit takes 85 ms where the compile step alone takes 445 ms: **5.3×
  less wall-clock** (6.3× against the runner without a server). Most of what
  is left is computing the action key, which runs the toolchain once
  (`rustc -vV`) to identify it.
- A miss costs the key computation plus the upload. The cold run took
  504 ms, about 60 ms more than the compile step alone (key 54 ms, upload
  12 ms). Against the runner without a server, which computes the key as
  well, the difference is smaller than the run-to-run variation.
- The fixture is deliberately tiny. Larger compile steps save more per hit;
  larger outputs cost more to restore.

## Limits and caveats

- **Loopback only.** There is no network latency, bandwidth limit or packet
  loss. Over a real network, small requests would be dominated by round
  trips and large ones by bandwidth.
- **Shared CPU.** Client and server compete for the same cores, and the
  laptop scales its clock with load and temperature.
- **Run-to-run variation.** Within one invocation the min–max ranges above
  are usually tight. Between two complete invocations on the same day,
  with identical transfer code, some medians differed by up to 1.5× (for
  example 1 MiB cold upload: 10.8 ms in one run, 7.2 ms in this one).
  Differences smaller than that between separate runs should not be read as
  real.
- **Antivirus.** Windows Defender real-time protection was left at its
  default and scans newly written files; its share of cold-write cost was not
  isolated.
- **Windows only.** No Linux measurement exists. The Linux resource readers
  compile but have not been run.
- **No TLS.** The server speaks plain HTTP; TLS termination would add cost.
- **Not measured.** Client memory and CPU, long-running soak behaviour,
  multi-gigabyte stores, and contention between namespaces.
