# Security policy

Supported: `main` and the latest tagged version (currently `v0.1.0`). Fixes
land on `main` and ship in the next tag. No part of BuildCache has had an
external security review.

## Reporting a vulnerability

Please report suspected vulnerabilities privately, through GitHub's private
vulnerability reporting for this repository (Security tab → "Report a
vulnerability") if it is enabled. If it is not, open an issue that asks for
a private channel, without including details of the problem.

Useful details: the affected commit, the configuration (with tokens
removed), steps to reproduce, and the impact you observed.

## Scope

In scope: the server, client, CLI and storage code in this repository, and
the shipped configuration examples. The trust model, the controls and the
known limitations (for example: no TLS, no token expiry, unauthenticated
health endpoints by design) are documented in
[docs/security.md](docs/security.md). A report that one of those
limitations exists is not a vulnerability, but a way to bypass a documented
control is.
