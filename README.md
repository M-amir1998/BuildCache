# BuildCache

A single-node remote build cache written in Rust: content-addressable blob storage, an action cache of immutable result manifests, verified transfers, quotas and a cache-aware build runner.

**Status: P0 usable prerelease (unreleased).** See [PROJECT_STATUS.md](PROJECT_STATUS.md) for what is implemented, tested and verified.

## Quickstart

Requires Rust 1.95+ (`rustc`, `cargo`). Commands work in PowerShell and bash.

```sh
cargo build -p cache-cli
target/debug/buildcache serve --config configs/server.example.toml     # terminal 1
target/debug/buildcache --server http://127.0.0.1:8080 run --config examples/fixture/buildcache.toml   # terminal 2: miss, then hit
```

Run the second command twice: the first run compiles the fixture and uploads the result (`miss`), the second restores it after verifying every digest (`hit`). `bash scripts/demo.sh` runs the full cold / warm / changed-input / corruption / server-down scenario; see [docs/demo.md](docs/demo.md).

## Documentation

- [Protocol](docs/protocol.md) · [CLI and `run` config](docs/cli.md) · [Cache keys and hermeticity](docs/cache-key.md) · [Storage and durability](docs/storage.md)
- [Demo](docs/demo.md) · [Observability](docs/observability.md) · [Benchmarks](docs/benchmarks.md): a warm hit restores the example fixture's build in 85 ms; compiling it takes 445 ms (loopback, 3 repetitions)
- [CI, Jenkins and containers](docs/ci.md): local CI scripts run every step; the Jenkinsfile, Dockerfile and compose file are supplied but not yet run

## License

MIT — see [LICENSE](LICENSE).
