# `buildcache` CLI

```text
buildcache [--server URL] [--namespace NS] [--token-env VAR] [--json] <command>
```

| Command | Purpose |
|---|---|
| `serve --config server.toml` | Run the cache server (see [`configs/server.example.toml`](../configs/server.example.toml)) |
| `doctor [--config server.toml]` | Validate a server config and storage root; with `--server`, check reachability |
| `digest FILE` | Print `<sha256>/<size>` of a local file |
| `put FILE` | Upload a file as a blob (skipped if already present) |
| `get DIGEST -o FILE` | Download a verified blob; refuses to overwrite `FILE` |
| `action get KEY` / `action put KEY MANIFEST.json` / `action delete KEY` | Action-cache entries |
| `key --config buildcache.toml [--explain]` | Compute an action key and list its non-secret components |
| `run --config buildcache.toml [--strict] [--no-upload]` | Run a build step through the cache |
| `stats` | Server statistics (admin scope) |
| `gc [--dry-run] [--offline server.toml]` | One garbage-collection pass (admin scope) |
| `scrub [--dry-run] [--max-blobs N] [--offline server.toml]` | Re-hash stored blobs; exit 5 if any were damaged |
| `reconcile [--dry-run] [--offline server.toml]` | Remove orphan files and entries whose file is missing |
| `verify DIGEST` | Ask the server to re-hash one blob; exit 0 ok, 5 corrupt (now quarantined), 3 missing |

`--offline` opens the store named in a server config directly, for use
while the server is stopped; it exits 4 if the server still holds the lock.

Global options can also come from `BUILDCACHE_SERVER` and
`BUILDCACHE_NAMESPACE`. The bearer token is read from the environment
variable named by `--token-env` (default `BUILDCACHE_TOKEN`) and is never
accepted as a command-line argument. `BUILDCACHE_LOG` sets the log filter.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success (including cache hit) |
| 1 | Other error |
| 2 | Invalid input, configuration or usage |
| 3 | Miss on a direct lookup (`get`, `action get`, `action delete`) |
| 4 | Cache server unavailable |
| 5 | Integrity failure (downloaded bytes did not match the digest; `scrub`/`verify` found damage) |
| 6 | Rejected by the server (auth, conflict, quota, …) |
| *n* | `run`: the build command's own exit code when the build fails |

## `run` configuration

The workspace root is the directory that contains `buildcache.toml`.

```toml
[server]                      # optional; --server / --namespace override
url = "http://127.0.0.1:8080"
namespace = "main"

[action]
argv = ["rustc", "-O", "-o", "out/app{exe}", "src/main.rs"]  # no shell
working_dir = "."             # workspace-relative
inputs = ["src"]              # files or directories, walked recursively
outputs = ["out/app{exe}"]    # regular files only
env = ["PROFILE"]             # allow-list; set values are hashed into the key
clean_env = false             # true: run with only allow-listed vars + PATH etc.

[action.toolchain]            # name -> argv whose stdout fingerprints the tool
rustc = ["rustc", "-vV"]

[action.config]               # extra key material
profile = "release"
```

`{exe}` expands to `.exe` on Windows and to nothing elsewhere.

Behaviour:

- The command's **stdout is forwarded to stderr**, so stdout carries only the
  adapter's report. A relative program path that contains `/`
  (`out/tool{exe}`) is resolved against the action's working directory.
  `clean_env` is part of the key.

- **Hit:** every output is downloaded into a private
  `.buildcache-staging-*` directory inside the workspace, verified against
  its digest, then moved into place. Only exactly the declared outputs are
  restored; a manifest listing anything else is ignored. If any step fails,
  already-moved outputs are removed and the build runs locally.
- **Miss:** existing declared outputs are deleted, parent directories are
  created, the command runs, and on exit code 0 the declared outputs are
  hashed, uploaded (missing blobs only) and the manifest is published.
  A failed build is reported with its exit code and never cached.
- **Cache unavailable:** the build runs locally and nothing is uploaded
  (`result: bypass`). With `--strict` the command fails with exit code 4.
  `run` uses a 1 s connect timeout and at most 2 attempts so an unreachable
  cache costs about 2 s.
- **Conflict:** if the server already holds a different result for the key,
  the local build is kept and a warning reports likely non-determinism or an
  undeclared input.
- **Untrusted contexts:** use `--no-upload` (and a read-only token) so that
  builds from untrusted code can read but never populate the cache. With a
  read-only token and no `--no-upload`, the build still succeeds and the
  refused publish is reported as `published: failed`.
- **Links:** inputs, outputs and `working_dir` must not pass through a
  symbolic link or (Windows) junction anywhere below the workspace root, and
  inputs must not be links themselves. Such a path is rejected before
  anything is read, deleted or written, so a link committed to a repository
  cannot make the adapter read or overwrite files outside the workspace.

The JSON report (`--json`) contains the key, result, reason, timings
(`key_ms`, `lookup_ms`, `restore_ms`, `build_ms`, `upload_ms`, `total_ms`),
byte counts, publication outcome and warnings.
