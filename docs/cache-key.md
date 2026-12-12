# Action keys and hermeticity assumptions

An action key is `SHA-256(canonical_encoding(ActionSpec))`, implemented in
[`crates/cache-core/src/action.rs`](../crates/cache-core/src/action.rs).

## What is in the key

| Component | Encoding | Ordering |
|---|---|---|
| Encoding version (`1`) and magic | raw prefix | — |
| `os`, `arch` | string | — |
| `adapter_version` | string | — |
| `argv` | list of strings | **preserved** |
| `working_dir` (workspace-relative, `""` = root) | string | — |
| Allow-listed environment | name + SHA-256(value) | sorted by name |
| Toolchain fingerprints | name + value | sorted by name |
| Extra configuration | name + value | sorted by name |
| Declared inputs | path, content hash, size, executable bit | sorted by path |
| Declared outputs | path | sorted |

Every field is tagged and length-prefixed (u64 big-endian), and list counts
are encoded, so different specs cannot collide by concatenation
(`["ab","c"]` ≠ `["a","bc"]`). Bumping `ACTION_ENCODING_VERSION` makes every
old key miss — the safe failure mode.

## What is deliberately not in the key

- Timestamps, hostnames, user names and absolute checkout paths. Two isolated
  workspaces with the same declared inputs produce the same key.
- Raw environment values. Values are hashed, and `buildcache key --explain`
  prints only a 12-hex prefix of the hash.

## Assumptions the caller must uphold

The cache can only be as correct as the declaration:

1. **All inputs are declared.** Undeclared files the command reads (headers,
   config files in the home directory, network resources) are invisible to the
   key. Changing them will not cause a miss.
2. **The toolchain fingerprint identifies the compiler.** The `run` adapter
   fingerprints tools by hashing the output of a configured command (for
   example `rustc -vV`). That identifies the version, not reproducibility.
3. **Commands are hermetic enough.** Commands run without a shell; shell
   features (globbing, pipes, `$VAR` expansion) are not interpreted. Side
   effects other than declared output files are not cached.
4. **Secret-dependent builds are excluded from shared caches.** Hashing a
   secret in the key does not make the *outputs* safe to share.

5. **Same key does not mean same bytes.** A compiler can produce different
   bytes from identical declared inputs (for example MSVC embeds the absolute
   `.pdb` path). The cache keeps whichever result was published first.

The `run` adapter also adds its own execution settings to the key
(`config.run.clean_env`); user config keys must not use the `run.` prefix.

A non-deterministic command is detected rather than hidden: if two builders
publish different outputs for the same key, the second publish is rejected
with `409 conflict` instead of silently overwriting the first.

## Path policy

Declared inputs and outputs are portable relative paths (see
[`path.rs`](../crates/cache-core/src/path.rs)): forward slashes only; no
absolute paths, `.`/`..`, drive letters, UNC prefixes, backslashes, colons,
control characters, Windows reserved names (`CON`, `NUL`, `COM1`, …), or
trailing dots/spaces. A set of paths must also be free of duplicates,
case-folding collisions and file-vs-directory prefix conflicts.
