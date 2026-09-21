//! A pure-Rust client for [seatd]'s seat-management protocol.
//!
//! seatd is a minimal seat manager: a compositor connects to its Unix socket,
//! opens a seat, and asks for DRM and evdev devices by path. seatd opens them
//! with its own privileges and passes the file descriptors back over the
//! socket. When the user switches to another VT or session, seatd tells the
//! client to stop using its devices ([`Event::Disable`]), waits for the
//! acknowledgement ([`Seat::disable_seat`]), and later hands the seat back
//! ([`Event::Enable`]).
//!
//! This crate implements exactly that client side, with no C library and no
//! `unsafe`. The connection is a [`UnixStream`]; received descriptors arrive
//! as [`OwnedFd`] through [`rustix`]'s safe `recvmsg`.
//!
//! ```no_run
//! # // The crate is empty off Unix, so the example's main must be too.
//! # #[cfg(not(unix))] fn main() {}
//! # #[cfg(unix)]
//! # fn main() -> Result<(), seatd_client::Error> {
//! use seatd_client::{Event, Seat};
//!
//! let mut seat = Seat::open()?;
//! let (card, card_fd) = seat.open_device("/dev/dri/card0")?;
//! loop {
//!     seat.dispatch(None)?;
//!     while let Some(event) = seat.next_event() {
//!         match event {
//!             Event::Enable => { /* resume rendering and input */ }
//!             Event::Disable => {
//!                 /* release DRM master, stop reading input, then: */
//!                 seat.disable_seat()?;
//!             }
//!         }
//!     }
//! }
//! # }
//! ```
//!
//! Two protocol rules shape the API. Enable and disable notifications are
//! unsolicited and may arrive between a request and its reply, so they are
//! queued and read through [`Seat::next_event`] rather than delivered from
//! inside a call. And a disable must be acknowledged with
//! [`Seat::disable_seat`] once the client has stopped touching its devices;
//! seatd holds the session switch until then.
//!
//! [seatd]: https://git.sr.ht/~kennylevinsen/seatd

#![cfg(unix)]

mod protocol;

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendFlags};

use protocol::{HEADER_LEN, Header};

/// Where seatd listens when `SEATD_SOCK` is not set.
///
/// seatd's default build uses this path; a build configured with
/// `-Ddefaultpath` differs, and `SEATD_SOCK` covers those.
pub const DEFAULT_SOCKET_PATH: &str = "/run/seatd.sock";

/// The environment variable that overrides [`DEFAULT_SOCKET_PATH`].
pub const SOCKET_ENV: &str = "SEATD_SOCK";

/// seatd's handle for a device opened through [`Seat::open_device`].
///
/// It names the device to [`Seat::close_device`]; the file descriptor that
/// came with it is the caller's to use and to drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId(pub i32);

/// An unsolicited notification from seatd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The seat is active: devices may be used, DRM master may be taken.
    Enable,
    /// The seat is being taken away. Stop using every device, then call
    /// [`Seat::disable_seat`]; seatd waits for that acknowledgement before it
    /// completes the switch.
    Disable,
}

/// Why a call failed.
#[derive(Debug)]
pub enum Error {
    /// The socket failed.
    Io(io::Error),
    /// seatd answered the request with an error, carrying this errno.
    Seatd(Errno),
    /// seatd closed the connection.
    Disconnected,
    /// seatd sent something the protocol does not allow at that point.
    Protocol(&'static str),
    /// The device path is longer than seatd accepts, or contains a NUL.
    InvalidPath,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "seatd socket: {e}"),
            Self::Seatd(errno) => write!(f, "seatd refused the request: {errno}"),
            Self::Disconnected => f.write_str("seatd closed the connection"),
            Self::Protocol(what) => write!(f, "seatd protocol violation: {what}"),
            Self::InvalidPath => f.write_str("device path is too long or contains a NUL"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Seatd(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<Errno> for Error {
    fn from(e: Errno) -> Self {
        Self::Io(e.into())
    }
}

/// A convenience alias for results from this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Received bytes (`iov`) per `recvmsg`. One seat message is at most
/// 4 + 2 + 256 bytes, so a few messages fit.
const RECV_CHUNK: usize = 1024;
/// File descriptors accepted per `recvmsg`. seatd sends one per
/// `DEVICE_OPENED`; a chunk holds far fewer of those than this.
const RECV_FDS: usize = 16;

/// An open seat: one connection to seatd.
///
/// Dropping it closes the socket; seatd then closes the seat and every device
/// it opened for this client. [`Seat::close`] does the same but waits for the
/// server's acknowledgement.
#[derive(Debug)]
pub struct Seat {
    stream: UnixStream,
    name: String,
    /// Bytes received but not yet consumed, oldest first.
    inbox: Vec<u8>,
    /// Descriptors received but not yet claimed by a `DEVICE_OPENED` reply.
    fds: VecDeque<OwnedFd>,
    events: VecDeque<Event>,
    /// A `PING` is in flight; another is not needed to wake the fd.
    awaiting_pong: bool,
}

impl Seat {
    /// Connects to seatd at `$SEATD_SOCK`, or [`DEFAULT_SOCKET_PATH`] when the
    /// variable is unset, and opens the seat.
    ///
    /// # Errors
    ///
    /// The socket is missing or refuses the connection, seatd refuses the
    /// seat (for example, the process is not in the `seat` group, or the seat
    /// is already taken), or the handshake is malformed.
    pub fn open() -> Result<Self> {
        match std::env::var_os(SOCKET_ENV) {
            Some(path) => Self::open_at(path),
            None => Self::open_at(DEFAULT_SOCKET_PATH),
        }
    }

    /// Connects to seatd at `path` and opens the seat.
    ///
    /// # Errors
    ///
    /// As [`Seat::open`].
    pub fn open_at(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_stream(UnixStream::connect(path)?)
    }

    /// Opens the seat over an already connected socket.
    ///
    /// For callers that obtained the connection another way, and for tests
    /// that script a server over [`UnixStream::pair`]. The stream is switched
    /// to non-blocking mode; this type does its own waiting.
    ///
    /// # Errors
    ///
    /// seatd refuses the seat, or the handshake is malformed.
    pub fn from_stream(stream: UnixStream) -> Result<Self> {
        stream.set_nonblocking(true)?;
        let mut seat = Self {
            stream,
            name: String::new(),
            inbox: Vec::new(),
            fds: VecDeque::new(),
            events: VecDeque::new(),
            awaiting_pong: false,
        };
        let payload = seat.request(
            protocol::CLIENT_OPEN_SEAT,
            &[],
            protocol::SERVER_SEAT_OPENED,
        )?;
        seat.name = parse_seat_name(&payload)?;
        Ok(seat)
    }

    /// The seat's name as seatd reports it, `seat0` on a single-seat machine.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Asks seatd to open the device at `path` and hand over its descriptor.
    ///
    /// seatd accepts DRM nodes (`/dev/dri/*`), evdev nodes (`/dev/input/*`)
    /// and hidraw nodes; anything else is refused with `EPERM`. The descriptor
    /// is the caller's; for a DRM node seatd has already made it master while
    /// the seat is enabled, and drops master across a disable.
    ///
    /// # Errors
    ///
    /// The path is not acceptable ([`Error::InvalidPath`]), seatd refuses it
    /// ([`Error::Seatd`]), or the connection fails.
    pub fn open_device(&mut self, path: impl AsRef<Path>) -> Result<(DeviceId, OwnedFd)> {
        use std::os::unix::ffi::OsStrExt;

        let bytes = path.as_ref().as_os_str().as_bytes();
        // path_len counts the terminating NUL, and the server checks that
        // exactly one NUL sits at the end.
        let len = bytes.len() + 1;
        if len > protocol::MAX_PATH_LEN || bytes.contains(&0) {
            return Err(Error::InvalidPath);
        }
        let len = u16::try_from(len).map_err(|_| Error::InvalidPath)?;

        let mut payload = Vec::with_capacity(2 + bytes.len() + 1);
        payload.extend_from_slice(&len.to_ne_bytes());
        payload.extend_from_slice(bytes);
        payload.push(0);

        let reply = self.request(
            protocol::CLIENT_OPEN_DEVICE,
            &payload,
            protocol::SERVER_DEVICE_OPENED,
        )?;
        if reply.len() != 4 {
            return Err(Error::Protocol("DEVICE_OPENED payload is not one int"));
        }
        let id = protocol::read_i32(&reply)
            .ok_or(Error::Protocol("DEVICE_OPENED payload is not one int"))?;
        let fd = self.fds.pop_front().ok_or(Error::Protocol(
            "DEVICE_OPENED arrived without a descriptor",
        ))?;
        Ok((DeviceId(id), fd))
    }

    /// Tells seatd the device is no longer in use.
    ///
    /// Drop the descriptor too; seatd only forgets its own copy.
    ///
    /// # Errors
    ///
    /// seatd does not know the id ([`Error::Seatd`] with `EBADF`), or the
    /// connection fails.
    pub fn close_device(&mut self, device: DeviceId) -> Result<()> {
        let reply = self.request(
            protocol::CLIENT_CLOSE_DEVICE,
            &device.0.to_ne_bytes(),
            protocol::SERVER_DEVICE_CLOSED,
        )?;
        expect_empty(&reply, "DEVICE_CLOSED")
    }

    /// Asks seatd to switch to another session (VT), numbered as the kernel
    /// numbers VTs.
    ///
    /// A successful reply means seatd accepted the request; the switch itself
    /// arrives as [`Event::Disable`], which the client acknowledges.
    ///
    /// # Errors
    ///
    /// seatd refuses ([`Error::Seatd`]), or the connection fails.
    pub fn switch_session(&mut self, session: i32) -> Result<()> {
        let reply = self.request(
            protocol::CLIENT_SWITCH_SESSION,
            &session.to_ne_bytes(),
            protocol::SERVER_SESSION_SWITCHED,
        )?;
        expect_empty(&reply, "SESSION_SWITCHED")
    }

    /// Acknowledges an [`Event::Disable`]: the client has stopped using its
    /// devices and seatd may complete the switch.
    ///
    /// # Errors
    ///
    /// seatd refuses (for example, no disable was pending), or the
    /// connection fails.
    pub fn disable_seat(&mut self) -> Result<()> {
        let reply = self.request(
            protocol::CLIENT_DISABLE_SEAT,
            &[],
            protocol::SERVER_SEAT_DISABLED,
        )?;
        expect_empty(&reply, "SEAT_DISABLED")
    }

    /// Closes the seat and waits for seatd to confirm.
    ///
    /// # Errors
    ///
    /// seatd refuses, or the connection fails. The socket is closed either
    /// way.
    pub fn close(mut self) -> Result<()> {
        let reply = self.request(
            protocol::CLIENT_CLOSE_SEAT,
            &[],
            protocol::SERVER_SEAT_CLOSED,
        )?;
        expect_empty(&reply, "SEAT_CLOSED")
    }

    /// Reads whatever seatd has sent and queues its events.
    ///
    /// With `None`, blocks until at least one message arrives. With a
    /// duration, waits at most that long; `Some(Duration::ZERO)` only drains
    /// what is already readable. Returns how many events were queued.
    ///
    /// Call this when the seat's fd polls readable, then drain
    /// [`Seat::next_event`].
    ///
    /// # Errors
    ///
    /// The connection fails or closes, or seatd sends a reply when no request
    /// is pending ([`Error::Protocol`]).
    pub fn dispatch(&mut self, timeout: Option<Duration>) -> Result<usize> {
        let mut queued = self.drain_background()?;
        if queued > 0 {
            // Something was already waiting; read the rest without blocking
            // so a caller that only polls the fd sees everything now. A
            // hangup found here is reported by the next call, after the
            // events that arrived before it have been handed over.
            match self.fill(Some(Duration::ZERO)) {
                Ok(true) => queued += self.drain_background()?,
                Ok(false) | Err(Error::Disconnected) => {}
                Err(e) => return Err(e),
            }
            return Ok(queued);
        }
        if self.fill(timeout)? {
            queued += self.drain_background()?;
        }
        Ok(queued)
    }

    /// The oldest queued event, if any.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Whether events are queued.
    #[must_use]
    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Sends a request, then reads until its reply, queueing any events that
    /// arrive first. Returns the reply payload.
    fn request(&mut self, opcode: u16, payload: &[u8], reply: u16) -> Result<Vec<u8>> {
        self.send(&protocol::message(opcode, payload))?;
        let (header, body) = loop {
            if let Some(found) = self.take_reply()? {
                break found;
            }
            self.fill(None)?;
        };
        let result = if header.opcode == reply {
            Ok(body)
        } else if header.opcode == protocol::SERVER_ERROR {
            let errno = protocol::read_i32(&body)
                .filter(|_| body.len() == 4)
                .ok_or(Error::Protocol("ERROR payload is not one int"))?;
            Err(Error::Seatd(Errno::from_raw_os_error(errno)))
        } else {
            Err(Error::Protocol("reply has the wrong opcode"))
        };
        // Events that arrived before the reply are queued, but the fd will
        // not poll readable for them. A ping makes it readable again, so a
        // caller that only watches the fd still gets to dispatch them; libseat
        // does the same.
        if !self.events.is_empty() && !self.awaiting_pong {
            self.send(&protocol::message(protocol::CLIENT_PING, &[]))?;
            self.awaiting_pong = true;
        }
        result
    }

    /// Consumes background messages from the inbox. Stops at the first
    /// message that is a reply and returns it whole, or `None` when the inbox
    /// holds no complete reply.
    fn take_reply(&mut self) -> Result<Option<(Header, Vec<u8>)>> {
        loop {
            let Some(header) = Header::peek(&self.inbox) else {
                return Ok(None);
            };
            let total = HEADER_LEN + usize::from(header.size);
            if self.inbox.len() < total {
                return Ok(None);
            }
            if self.handle_background(header)? {
                self.inbox.drain(..total);
                continue;
            }
            let body = self.inbox[HEADER_LEN..total].to_vec();
            self.inbox.drain(..total);
            return Ok(Some((header, body)));
        }
    }

    /// Consumes every complete background message in the inbox and returns
    /// how many events that queued. A reply with no request pending is a
    /// protocol error.
    fn drain_background(&mut self) -> Result<usize> {
        let mut queued = 0;
        loop {
            let Some(header) = Header::peek(&self.inbox) else {
                return Ok(queued);
            };
            let total = HEADER_LEN + usize::from(header.size);
            if self.inbox.len() < total {
                return Ok(queued);
            }
            if !self.handle_background(header)? {
                return Err(Error::Protocol("reply arrived with no request pending"));
            }
            if matches!(
                header.opcode,
                protocol::SERVER_ENABLE_SEAT | protocol::SERVER_DISABLE_SEAT
            ) {
                queued += 1;
            }
            self.inbox.drain(..total);
        }
    }

    /// Acts on a background message and reports whether it was one. Does not
    /// consume it.
    fn handle_background(&mut self, header: Header) -> Result<bool> {
        let event = match header.opcode {
            protocol::SERVER_ENABLE_SEAT => Event::Enable,
            protocol::SERVER_DISABLE_SEAT => Event::Disable,
            protocol::SERVER_PONG => {
                if header.size != 0 {
                    return Err(Error::Protocol("PONG carries a payload"));
                }
                self.awaiting_pong = false;
                return Ok(true);
            }
            _ => return Ok(false),
        };
        if header.size != 0 {
            return Err(Error::Protocol("seat event carries a payload"));
        }
        self.events.push_back(event);
        Ok(true)
    }

    /// Writes `bytes` whole, waiting for the socket when it is full.
    fn send(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            match rustix::net::send(&self.stream, bytes, SendFlags::NOSIGNAL) {
                Ok(0) | Err(Errno::PIPE | Errno::CONNRESET) => return Err(Error::Disconnected),
                Ok(n) => bytes = &bytes[n..],
                Err(Errno::AGAIN | Errno::INTR) => {
                    self.wait(PollFlags::OUT, None)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Waits up to `timeout` for the socket to be readable and reads once.
    /// Returns whether anything was read.
    fn fill(&mut self, timeout: Option<Duration>) -> Result<bool> {
        if !self.wait(PollFlags::IN, timeout)? {
            return Ok(false);
        }
        let mut buf = [0u8; RECV_CHUNK];
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(RECV_FDS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = match rustix::net::recvmsg(
            &self.stream,
            &mut [IoSliceMut::new(&mut buf)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Ok(r) => r,
            Err(Errno::AGAIN | Errno::INTR) => return Ok(false),
            Err(Errno::CONNRESET) => return Err(Error::Disconnected),
            Err(e) => return Err(e.into()),
        };
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = message {
                self.fds.extend(fds);
            }
        }
        if received.bytes == 0 {
            return Err(Error::Disconnected);
        }
        self.inbox.extend_from_slice(&buf[..received.bytes]);
        Ok(true)
    }

    /// Polls the socket for `flags`. Returns whether it is ready; `false`
    /// only on timeout.
    fn wait(&self, flags: PollFlags, timeout: Option<Duration>) -> Result<bool> {
        let timespec = timeout.map(|d| Timespec {
            tv_sec: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(d.subsec_nanos()),
        });
        let mut fds = [PollFd::new(&self.stream, flags)];
        loop {
            match rustix::event::poll(&mut fds, timespec.as_ref()) {
                Ok(0) => return Ok(false),
                Ok(_) => break,
                Err(Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let revents = fds[0].revents();
        if revents.intersects(PollFlags::ERR | PollFlags::HUP) && !revents.intersects(flags) {
            return Err(Error::Disconnected);
        }
        Ok(true)
    }
}

impl AsFd for Seat {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

fn expect_empty(reply: &[u8], what: &'static str) -> Result<()> {
    if reply.is_empty() {
        Ok(())
    } else {
        Err(Error::Protocol(what))
    }
}

/// Decodes a `SEAT_OPENED` payload: `u16 seat_name_len` then the name.
/// seatd counts the NUL in the length; libseat also accepts a name sent
/// without one, and so does this.
fn parse_seat_name(payload: &[u8]) -> Result<String> {
    const BAD: Error = Error::Protocol("SEAT_OPENED payload is malformed");
    let len = usize::from(protocol::read_u16(payload).ok_or(BAD)?);
    let name = payload.get(2..).ok_or(BAD)?;
    if name.len() != len || len == 0 || len > protocol::MAX_SEAT_LEN {
        return Err(BAD);
    }
    let name = name.strip_suffix(&[0]).unwrap_or(name);
    if name.contains(&0) {
        return Err(BAD);
    }
    String::from_utf8(name.to_vec()).map_err(|_| BAD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seat_name_with_and_without_nul() {
        assert_eq!(
            parse_seat_name(&[6, 0, b's', b'e', b'a', b't', b'0', 0]).unwrap(),
            "seat0"
        );
        assert_eq!(
            parse_seat_name(&[5, 0, b's', b'e', b'a', b't', b'0']).unwrap(),
            "seat0"
        );
        assert!(parse_seat_name(&[6, 0, b's', b'e', b'a', b't', b'0']).is_err());
        assert!(parse_seat_name(&[0, 0]).is_err());
        assert!(parse_seat_name(&[3, 0, b'a', 0, 0]).is_err());
    }
}
