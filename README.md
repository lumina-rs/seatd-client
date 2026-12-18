# seatd-client

A pure-Rust client for [seatd]'s seat-management protocol. Open a seat, take
DRM and evdev file descriptors from it, follow session switches, and hand the
seat back. No C library is linked, and the crate contains no `unsafe`: the
socket is `std`'s `UnixStream`, and the file descriptors arrive as `OwnedFd`
through [rustix]'s safe `recvmsg`.

[seatd]: https://git.sr.ht/~kennylevinsen/seatd
[rustix]: https://crates.io/crates/rustix

This is the client side only. It is the counterpart to seatd's own `libseat`
backend, not to its logind one; a compositor that must run under either
chooses between this crate and a logind client at startup.

## Use

Requires **Rust 1.85+** (Edition 2024). The crate is Unix-only (`#![cfg(unix)]`; empty on non-Unix targets):

```toml
[dependencies]
seatd-client = "0.1"
```

```rust,no_run
use seatd_client::{Event, Seat};

let mut seat = Seat::open()?;                        // $SEATD_SOCK or /run/seatd.sock
let (card, card_fd) = seat.open_device("/dev/dri/card0")?;

loop {
    seat.dispatch(None)?;                            // block until the server speaks
    while let Some(event) = seat.next_event() {
        match event {
            Event::Enable => { /* seat is ours: (re)acquire DRM master, resume input */ }
            Event::Disable => {
                /* stop touching devices, then acknowledge */
                seat.disable_seat()?;
            }
            _ => {}
        }
    }
}
# Ok::<(), seatd_client::Error>(())
```

`Seat` implements `AsFd`, so it can sit in a `poll`/`epoll`/`calloop` loop
alongside the DRM and input fds; when it becomes readable, call `dispatch`
with a zero timeout and drain `next_event`.

Two rules the protocol imposes, which the API keeps visible:

- `Event::Disable` **must** be answered with `disable_seat()` once the client
  has stopped using its devices. seatd holds the session switch until it is.
- Enable/disable events can arrive while a request is waiting for its reply.
  They are queued, not lost; drain `next_event` after every call.

## Status

Written against seatd's `protocol.h` and `libseat/backend/seatd.c` as of
2026-09-21, tested against a scripted server over a socketpair. Not yet run
against a live seatd.

## Contributing

Bug reports and feature requests are welcome — open an [issue](https://github.com/lumina-rs/seatd-client/issues) or see [CONTRIBUTING.md](CONTRIBUTING.md).

## AI built, human stewarded

This crate is written with AI, and stewarded by a person. Direction, scope,
review, and the decision to merge anything are human, and someone who can say
why the code is there answers for it when it turns out to be wrong.

That is said here rather than left to be inferred from the commit history.
Judge it the way you would judge any dependency you are thinking of taking on:
read the source, run the tests, point it at the thing you actually need to
build. Where it falls short, [open an issue](https://github.com/lumina-rs/seatd-client/issues)
and it gets fixed.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
