# Security Policy

## Reporting a Vulnerability

Report privately through [GitHub Security Advisories](https://github.com/lumina-rs/seatd-client/security/advisories/new) — the **Report a vulnerability** button on the Security tab. Please don't open a public issue for a security problem.

Include what you'd want if you were fixing it: what happens, the smallest message sequence that triggers it, and what you think the impact is. A scripted server in the style of `tests/fake_server.rs` helps and is never required.

This is a small project, so expect a person rather than a process: an acknowledgement within a few days, and an honest answer about severity and timing rather than a promised SLA. If a report turns out to be a plain bug, it moves to the public tracker with credit.

## What Counts

This crate talks to seatd, a privileged daemon, over a local socket. The server is trusted by design — it hands out DRM and input devices — but the bytes it sends are still parsed, and a client that misbehaves under a hostile or confused server can leave a session in a bad state. Treat as a vulnerability:

- **Anything reachable from a malformed message**: a panic, an out-of-bounds read, an unbounded allocation, or a loop that doesn't terminate.
- **A file descriptor leak**, where an fd received over the socket is neither handed to the caller nor closed.
- **A lost or misattributed event**, such as a `DISABLE_SEAT` that is dropped or answered before the caller has released its devices, since that decides who holds the display and the input devices.
- **Resolving the socket path from something other than `$SEATD_SOCK` and the compiled-in default.**

There is no `unsafe` in this crate, so memory-safety defects would have to come from a dependency — those still count, and still get reported here first.

Reports that don't count: a panic from an API contract your own code violated, and seatd's own access policy (who may open a seat is the daemon's decision).

## Supported Versions

Pre-1.0 and unreleased. Fixes land on `main`; there are no maintained release branches to backport to.

## Dependency Auditing

The supply chain is checked in CI and you can run the same locally:

```bash
cargo deny check    # advisories, licenses, bans, sources
cargo audit         # RustSec CVE database
```
