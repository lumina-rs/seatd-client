# Contributing to seatd-client

We welcome contributions from humans, AI agents, and organizations alike.
seatd-client speaks the client side of [seatd]'s seat-management protocol from
Rust: open a seat, take DRM and evdev file descriptors from it, follow session
switches, hand the seat back. It is the protocol only. It is not a logind
client, not an input or DRM layer, and it names no compositor or toolkit.

[seatd]: https://git.sr.ht/~kennylevinsen/seatd

## Reporting Bugs and Requesting Features

You don't need a patch to contribute. A request that hangs, an fd that never
arrives, an event delivered out of order, and ideas all belong in the
[issue tracker](https://github.com/lumina-rs/seatd-client/issues). (Security
vulnerabilities are the one exception — see
[Reporting Vulnerabilities](#reporting-vulnerabilities).)

A protocol bug is only actionable if we can replay it, so include:

- **The seatd version** and how it was started (`seatd -u`, systemd unit,
  `SEATD_SOCK` set or not).
- **The sequence of calls** on the `Seat`, and whether it sits in a
  `poll`/`epoll` loop or blocks in `dispatch`.
- **What you expected and what you got.** A `strace -f -e trace=network`
  excerpt of the socket beats a description: the wire is four-byte headers
  and native-endian ints, and most bugs are visible in it.
- **Whether a scripted server reproduces it.** `tests/fake_server.rs` drives
  the client over a socketpair; a failing script there is the best bug
  report this crate can receive.

## Invariants

These come from seatd's own source and each one is load-bearing. A change
that breaks any of them can pass the suite against a forgiving script and
still deadlock against a real server.

- **`path_len` and `seat_name_len` count the terminating NUL.** The server
  checks `strnlen(path, path_len) == path_len - 1`; a length without the NUL
  is a protocol error on its side. Seat names are accepted with or without
  the NUL because libseat accepts both.
- **`ENABLE_SEAT` and `DISABLE_SEAT` arrive unsolicited, including between a
  request and its reply.** They are queued and never dropped. After a reply,
  if events are queued, a `PING` goes out so the socket polls readable again
  for a caller that only watches the fd. libseat does the same, and a caller
  in an event loop deadlocks without it.
- **Queued events are delivered before a hangup is reported.** A reply, the
  events after it, and the server's close can all land in one read.
  `dispatch` returns what it queued; the `Disconnected` is the next call's.
- **A `DISABLE_SEAT` event must be answered with `disable_seat()`.** seatd
  holds the session switch until the acknowledgement. The API keeps that
  visible rather than acknowledging on the client's behalf, because the
  client has to stop touching its devices first.
- **A reply with no request pending is a protocol error**, not something to
  skip. The server never sends one, so it means the stream is out of step.

## Code Standards

- **No unsafe code.** `unsafe_code = "forbid"` in `Cargo.toml` covers every
  target. Fds arrive as `OwnedFd` through rustix's safe `recvmsg`. A
  dependency that expands `unsafe` from a macro is reviewed, not trusted to
  the lint.
- **No panics in library paths.** `unwrap_used`, `expect_used`, `panic`, and
  `indexing_slicing` are denied in `Cargo.toml`. A malformed message from the
  server is input, not a bug in the caller — return `Error::Protocol`. Panics
  belong in tests.
- **No C dependencies.** Not linking `libseat` is the reason this crate
  exists.
- **Document public items.** The library is consumed by people who will only
  see the rustdoc.
- **Comments explain why, not what.** The invariants above are exactly the
  kind of thing worth a comment; narration of the next line is not.

## Before You Open a PR

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
cargo deny check
```

The suite is scripted-server only. A change to the wire format or the
request/reply loop should also be tried against a live seatd on a TTY; say in
the PR whether it was.

You don't need to edit `CHANGELOG.md` in your PR (concurrent PRs conflict on it);
summarize any user-visible change in your PR description and a maintainer will
update `## [Unreleased]` on merge.

## Reporting Vulnerabilities

If you find a security issue, please report it privately via GitHub Security
Advisories on the repository. Do not open a public issue for security
vulnerabilities. This crate parses bytes from a privileged local daemon, so
anything reachable from a malformed or hostile message counts.

## AI-assisted contributions

Using AI to write a patch is welcome here, and needs no apology or disclaimer
in the pull request — it is how most of this codebase was written. What does
not change: you own what you submit, you can explain why it works, and it
meets the same bar as everything else in this repo. A patch nobody can explain
is the problem, whatever wrote it.

## License

By contributing, you agree that your contributions will be dual-licensed under
MIT and Apache 2.0, at the user's option.
