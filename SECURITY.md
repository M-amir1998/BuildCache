# Security policy

BuildCache has not published a release. Only the `main` branch is
maintained, and no part of it has had an external security review.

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
