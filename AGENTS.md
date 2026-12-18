# Agent Context for seatd-client

`seatd-client` speaks the client side of [seatd]'s protocol from Rust, without
linking `libseat` and without `unsafe`. It is the piece a display server or a
kiosk runtime needs on a machine where seatd, not logind, hands out DRM and
evdev file descriptors.

[seatd]: https://git.sr.ht/~kennylevinsen/seatd

## Scope

- **Only seatd's protocol.** This is not a logind abstraction and does not copy
  libseat's dual backend; a logind client is a different crate with a different
  transport (D-Bus).
- **Toolkit-agnostic.** It names no compositor, engine or toolkit. The API is
  seatd's vocabulary: seat, device, session, enable, disable.
- **No third-party types in the public API.** `rustix` is strictly a private
  implementation detail; `Error::Seatd` wraps `std::io::Error` (constructed via
  `io::Error::from_raw_os_error`), and public enums (`Event`, `Error`) are
  `#[non_exhaustive]` so `rustix` upgrades or new variants never break SemVer.
- **`unsafe_code = "forbid"`** in `Cargo.toml`, for every target. Fds cross the
  socket as `OwnedFd` through rustix's safe `recvmsg`; there is no reason for
  the lint to move, and a dependency that expands `unsafe` from a macro is
  reviewed rather than trusted to it.
- **Panic-free library code.** `unwrap_used`, `expect_used`, `panic`, and
  `indexing_slicing` are denied in `Cargo.toml` (tests opt out locally).

## Protocol facts, verified against seatd's source (2026-09-21)

- Wire structs are the C structs in `include/protocol.h`, native-endian:
  header `{u16 opcode, u16 size}`, `int` fields are `i32`.
- `path_len` and `seat_name_len` **count the terminating NUL**; the server
  checks `strnlen(path, path_len) == path_len - 1`. libseat tolerates a seat
  name sent without its NUL and so does this crate.
- Socket: `$SEATD_SOCK` (when set and non-empty), else `/run/seatd.sock`
  (`/var/run/seatd.sock` on builds configured that way; the env var covers
  those).
- `ENABLE_SEAT` / `DISABLE_SEAT` are unsolicited and can arrive between a
  request and its reply (or immediately behind a reply in the same `recvmsg`).
  They are queued, never dropped, and delivered through `Seat::next_event`.
  After a reply (except `CLOSE_SEAT`), if events are queued or a trailing
  message sits buffered in `inbox`, a `PING` is sent so the socket becomes
  readable again for a caller that only polls the fd; this mirrors
  `libseat/backend/seatd.c`.
- A `DISABLE_SEAT` event must be acknowledged with `Seat::disable_seat`
  (`CLIENT_DISABLE_SEAT` → `SERVER_SEAT_DISABLED`) once the client has stopped
  touching its devices; seatd delays the session switch until then.
- A `SERVER_ERROR` reply carries an errno (`i32`), surfaced as
  `Error::Seatd(io::Error)`.

## Testing

`tests/fake_server.rs` scripts a seatd over `UnixStream::pair()` and checks
the bytes on the wire, fd passing, `FD_CLOEXEC`, protocol bounds, and the
event-ordering rules above. It runs on Unix (Linux, BSD, macOS); `cargo test`
on non-Unix targets compiles an empty crate.

## Commits

No `Co-Authored-By:` or `Claude-Session:` trailers on commits in this repo. A
session URL is account-scoped metadata that does not belong in a public
history. Write the message as the author of the change.

Keep `CHANGELOG.md` `## [Unreleased]` current: every user-visible feature, fix,
or breaking change gets a bullet under `## [Unreleased]` (`### Breaking`,
`### Added`, `### Changed`, or `### Fixed`) in the same commit. Skip purely
internal chores, CI tweaks, and refactors.
