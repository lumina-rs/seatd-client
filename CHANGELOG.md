# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Added a `miri` verification job in `.github/workflows/ci.yml` running `cargo miri test --lib` over the pure-Rust wire protocol and framing tests.

## [0.1.0] - 2026-12-17

### Added
- Pure-Rust client for seatd's seat-management protocol (`Seat`, `DeviceId`, `Event`, `Error`, `Result`) with `#![forbid(unsafe_code)]`, panic-free library lints, and zero third-party types in the public API.
- Seat opening via `$SEATD_SOCK` or `/run/seatd.sock`, explicit socket paths (`Seat::open_at`), and pre-connected `UnixStream` handles (`Seat::from_stream`).
- Device fd acquisition and release (`Seat::open_device`, `Seat::close_device`) with `FD_CLOEXEC` enforcement, `MSG_CTRUNC` checking, and stray-fd rejection.
- Session switching (`Seat::switch_session`), disable acknowledgement (`Seat::disable_seat`), graceful close (`Seat::close`), non-blocking/timed/blocking `Seat::dispatch`, `AsFd` polling integration, and `CLIENT_PING` wakeup for events arriving alongside replies.
- Scripted-server integration test suite covering wire framing, fd passing, event ordering, protocol bounds, and hangup handling across Unix targets.
