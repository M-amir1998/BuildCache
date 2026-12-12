# Cold/warm build demo

`bash scripts/demo.sh` (Git Bash on Windows) starts a local server on
`127.0.0.1:18080` with a store under `demo-work/`, copies
[`examples/fixture`](../examples/fixture) into isolated workspaces and runs:

| Step | What happens |
|---|---|
| 1 cold, ws1 | miss → `rustc -C opt-level=3` compile → upload outputs → publish manifest |
| 2 warm, ws2 (fresh copy) | hit → download into staging → verify SHA-256 → move into place |
| 3 changed input, ws2 | one comment appended to `src/crc.rs` → new key → miss → compile |
| 4 corrupted blob, ws3 | one byte of the stored executable flipped on the server's disk → download fails verification → local rebuild, no republish |
| 5 server stopped, ws1 | lookup fails → bypass → local build |

After **every** step the fixture's downstream test (`fixture --self-test`)
runs and must print `self-test ok`; a cache hit never skips it.

## Measured result

One run on the development machine (Windows 11, Intel Core i5-1335U, Rust
1.95.0, debug build of `buildcache`, loopback HTTP), measured on the
milestone 7 working tree (parent commit `3797efe`):

| Step | Result | Total ms | Build ms | Restore ms | Downloaded bytes |
|---|---|---:|---:|---:|---:|
| 1 cold, ws1 | miss | 356.2 | 287.7 | 0.0 | 0 |
| 2 warm, isolated ws2 | hit | 70.4 | 0.0 | 12.4 | 146 432 |
| 3 changed input, ws2 | miss | 407.0 | 326.3 | 0.0 | 0 |
| 4 corrupted blob, ws3 | miss | 365.5 | 302.2 | 5.7 | 0 |
| 5 server down, ws1 | bypass | 2455.4 | 298.5 | 0.0 | 0 |

`total_ms` includes computing the key: hashing the inputs and running the
toolchain fingerprint command `rustc -vV`, which costs tens of milliseconds
on its own.

How to read it:

- The fixture is deliberately small, so the absolute saving is about 0.3 s per
  step. The saving grows with compile cost and shrinks with output size.
- In step 4 the corruption is caught by the client's digest check. The build
  falls back to a local compile and does not trust or republish over the
  corrupt entry. Repairing the server copy is the job of `scrub`
  (milestone 8).
- Step 5 shows the cost of an unreachable cache: two 1 s connect attempts.
- Timings vary from run to run. Repeated, statistically summarised
  measurements are in [benchmarks.md](benchmarks.md).

## Reproducibility of the fixture build

The cached step is **not bit-reproducible** on Windows/MSVC: compiling
identical sources in two directories produced executables with different
SHA-256 values. The linker embeds the absolute path of the `.pdb` file, which
is also written but not declared as an output. This does not affect
correctness — a warm build restores the bytes the first builder produced,
verified by digest. It does have two observable consequences:

- If two cold builders race on the same key, the second publish is rejected
  with `409 conflict`. The second builder keeps its own (equally valid)
  output and reports a non-determinism warning.
- Benchmarks of the cold path must use a fresh store per repetition.

[`examples/fixture/report.toml`](../examples/fixture/report.toml) adds a
second cached stage that uses the compiled program as a generator. Its key
depends on the stage-one binary's digest, so it hits in another workspace
only when that binary was itself restored from the cache.

The same scenarios are automated in
[`crates/cache-cli/tests/run.rs`](../crates/cache-cli/tests/run.rs). Those
tests also cover changed environment, failed builds, strict mode and
manifests that list undeclared outputs.
