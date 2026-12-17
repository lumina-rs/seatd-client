//! A scripted seatd over a socketpair, checking the bytes on the wire, fd
//! passing and the ordering rules for unsolicited events.

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::error::Error as _;
use std::io::{self, IoSlice, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rustix::io::Errno;
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
use seatd_client::{Error, Event, Seat};

const SERVER: u16 = 1 << 15;
const CLIENT_OPEN_SEAT: u16 = 1;
const CLIENT_CLOSE_SEAT: u16 = 2;
const CLIENT_OPEN_DEVICE: u16 = 3;
const CLIENT_CLOSE_DEVICE: u16 = 4;
const CLIENT_DISABLE_SEAT: u16 = 5;
const CLIENT_SWITCH_SESSION: u16 = 6;
const CLIENT_PING: u16 = 7;
const SERVER_SEAT_OPENED: u16 = SERVER | 1;
const SERVER_SEAT_CLOSED: u16 = SERVER | 2;
const SERVER_DEVICE_OPENED: u16 = SERVER | 3;
const SERVER_DEVICE_CLOSED: u16 = SERVER | 4;
const SERVER_DISABLE_SEAT: u16 = SERVER | 5;
const SERVER_ENABLE_SEAT: u16 = SERVER | 6;
const SERVER_PONG: u16 = SERVER | 7;
const SERVER_SESSION_SWITCHED: u16 = SERVER | 8;
const SERVER_SEAT_DISABLED: u16 = SERVER | 9;
const SERVER_ERROR: u16 = SERVER | 0x7FFF;

/// The server end of the pair, with the primitives a script needs.
struct Server(UnixStream);

impl Server {
    fn message(opcode: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&opcode.to_ne_bytes());
        out.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_ne_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn send(&mut self, opcode: u16, payload: &[u8]) {
        self.0.write_all(&Self::message(opcode, payload)).unwrap();
    }

    fn send_with_fd(&mut self, opcode: u16, payload: &[u8], fd: &impl AsFd) {
        self.send_with_fds(opcode, payload, &[fd.as_fd()]);
    }

    fn send_with_fds(&mut self, opcode: u16, payload: &[u8], fds: &[std::os::fd::BorrowedFd<'_>]) {
        let bytes = Self::message(opcode, payload);
        let mut space = [std::mem::MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
        let sent = rustix::net::sendmsg(
            &self.0,
            &[IoSlice::new(&bytes)],
            &mut control,
            SendFlags::empty(),
        )
        .unwrap();
        assert_eq!(sent, bytes.len());
    }

    /// Reads exactly one client message and returns `(opcode, payload)`.
    fn recv(&mut self) -> (u16, Vec<u8>) {
        let mut header = [0u8; 4];
        self.0.read_exact(&mut header).unwrap();
        let opcode = u16::from_ne_bytes([header[0], header[1]]);
        let size = u16::from_ne_bytes([header[2], header[3]]);
        let mut payload = vec![0u8; usize::from(size)];
        self.0.read_exact(&mut payload).unwrap();
        (opcode, payload)
    }

    fn expect(&mut self, opcode: u16, payload: &[u8]) {
        assert_eq!(self.recv(), (opcode, payload.to_vec()));
    }

    fn seat_opened_bytes(name: &[u8]) -> Vec<u8> {
        let mut payload = u16::try_from(name.len()).unwrap().to_ne_bytes().to_vec();
        payload.extend_from_slice(name);
        Self::message(SERVER_SEAT_OPENED, &payload)
    }

    fn seat_opened(&mut self, name: &[u8]) {
        self.0.write_all(&Self::seat_opened_bytes(name)).unwrap();
    }

    /// The handshake every script starts with.
    fn handshake(&mut self) {
        self.expect(CLIENT_OPEN_SEAT, &[]);
        self.seat_opened(b"seat0\0");
    }
}

/// Runs `script` as the server against a fresh pair and returns the client
/// end plus the script's thread.
fn scripted(script: impl FnOnce(Server) + Send + 'static) -> (UnixStream, thread::JoinHandle<()>) {
    let (client, server) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let handle = thread::spawn(move || script(Server(server)));
    (client, handle)
}

fn open_device_payload(path: &str) -> Vec<u8> {
    let mut payload = u16::try_from(path.len() + 1)
        .unwrap()
        .to_ne_bytes()
        .to_vec();
    payload.extend_from_slice(path.as_bytes());
    payload.push(0);
    payload
}

#[test]
fn handshake_reports_the_seat_name() {
    let (client, server) = scripted(|mut s| s.handshake());
    let seat = Seat::from_stream(client).unwrap();
    assert_eq!(seat.name(), "seat0");
    server.join().unwrap();
}

#[test]
fn seat_name_without_nul_is_accepted() {
    let (client, server) = scripted(|mut s| {
        s.expect(CLIENT_OPEN_SEAT, &[]);
        s.seat_opened(b"seat1");
    });
    assert_eq!(Seat::from_stream(client).unwrap().name(), "seat1");
    server.join().unwrap();
}

#[test]
fn refused_seat_is_the_servers_errno() {
    let (client, server) = scripted(|mut s| {
        s.expect(CLIENT_OPEN_SEAT, &[]);
        s.send(SERVER_ERROR, &Errno::ACCESS.raw_os_error().to_ne_bytes());
    });
    match Seat::from_stream(client) {
        Err(ref err @ Error::Seatd(ref io_err)) => {
            assert_eq!(io_err.raw_os_error(), Some(Errno::ACCESS.raw_os_error()));
            assert_eq!(io_err.kind(), io::ErrorKind::PermissionDenied);
            assert!(err.source().is_some());
        }
        other => panic!("expected a seatd error, got {other:?}"),
    }
    server.join().unwrap();
}

#[test]
fn open_device_sends_the_nul_counted_path_and_receives_the_fd() {
    let (theirs, mine) = UnixStream::pair().unwrap();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        s.expect(CLIENT_OPEN_DEVICE, &open_device_payload("/dev/dri/card0"));
        s.send_with_fd(SERVER_DEVICE_OPENED, &7i32.to_ne_bytes(), &theirs);
        // Keep the server's copy open until CLOSE_DEVICE (matching real seatd,
        // and avoiding macOS XNU's unp_gc flushing an AF_UNIX fd closed while
        // in flight over SCM_RIGHTS under concurrent tests).
        s.expect(CLIENT_CLOSE_DEVICE, &7i32.to_ne_bytes());
        drop(theirs);
        s.send(SERVER_DEVICE_CLOSED, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    let (id, fd) = seat.open_device("/dev/dri/card0").unwrap();
    assert_eq!(id.as_raw(), 7);
    assert_eq!(id.to_string(), "7");

    // Received descriptor must always have FD_CLOEXEC set.
    let flags = rustix::io::fcntl_getfd(&fd).unwrap();
    assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));

    // The descriptor is the far end of `mine`: bytes cross it.
    let mut received = UnixStream::from(fd);
    (&mine).write_all(b"scanout").unwrap();
    let mut buf = [0u8; 7];
    received.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"scanout");

    seat.close_device(id).unwrap();
    server.join().unwrap();
}

#[test]
fn open_device_refused_by_the_server() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_OPEN_DEVICE, &open_device_payload("/etc/shadow"));
        s.send(SERVER_ERROR, &Errno::PERM.raw_os_error().to_ne_bytes());
    });
    let mut seat = Seat::from_stream(client).unwrap();
    match seat.open_device("/etc/shadow") {
        Err(Error::Seatd(io_err)) => {
            assert_eq!(io_err.raw_os_error(), Some(Errno::PERM.raw_os_error()));
            assert_eq!(io_err.kind(), io::ErrorKind::PermissionDenied);
        }
        other => panic!("expected EPERM, got {other:?}"),
    }
    server.join().unwrap();
}

#[test]
fn invalid_paths_are_refused_locally() {
    let (client, server) = scripted(|mut s| s.handshake());
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(seat.open_device(""), Err(Error::InvalidPath)));
    assert!(matches!(
        seat.open_device("/dev/dri\0card0"),
        Err(Error::InvalidPath)
    ));
    let long = format!("/dev/{}", "x".repeat(300));
    assert!(matches!(seat.open_device(&long), Err(Error::InvalidPath)));
    // Exactly 256 with the NUL is the limit; 255 characters pass validation.
    let edge = "x".repeat(256);
    assert!(matches!(seat.open_device(&edge), Err(Error::InvalidPath)));
    server.join().unwrap();
}

#[test]
fn events_between_request_and_reply_are_queued_and_the_fd_is_woken() {
    let (theirs, _mine) = UnixStream::pair().unwrap();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        s.expect(
            CLIENT_OPEN_DEVICE,
            &open_device_payload("/dev/input/event0"),
        );
        // A switch lands while the reply is pending.
        s.send(SERVER_DISABLE_SEAT, &[]);
        s.send_with_fd(SERVER_DEVICE_OPENED, &3i32.to_ne_bytes(), &theirs);
        // The client must ping so its fd polls readable for the queued event.
        s.expect(CLIENT_PING, &[]);
        s.send(SERVER_PONG, &[]);
        // Then it acknowledges the disable once it has read the event.
        s.expect(CLIENT_DISABLE_SEAT, &[]);
        s.send(SERVER_SEAT_DISABLED, &[]);
        s.send(SERVER_ENABLE_SEAT, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    let (id, _fd) = seat.open_device("/dev/input/event0").unwrap();
    assert_eq!(id.as_raw(), 3);
    assert!(seat.has_events());
    assert_eq!(seat.next_event(), Some(Event::Disable));
    assert_eq!(seat.next_event(), None);

    // The pong is a background message: dispatch consumes it without an event.
    let n = seat.dispatch(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(n, 0);

    seat.disable_seat().unwrap();
    assert_eq!(seat.dispatch(None).unwrap(), 1);
    assert_eq!(seat.next_event(), Some(Event::Enable));
    server.join().unwrap();
}

#[test]
fn event_piggybacked_behind_reply_wakes_pollers() {
    let (client, server) = scripted(|mut s| {
        s.expect(CLIENT_OPEN_SEAT, &[]);
        // Real seatd commonly writes SEAT_OPENED and ENABLE_SEAT back-to-back.
        let mut combined = Server::seat_opened_bytes(b"seat0\0");
        combined.extend(Server::message(SERVER_ENABLE_SEAT, &[]));
        s.0.write_all(&combined).unwrap();
        // Because both arrived in one read, the client must send PING so a
        // poll-driven caller wakes up to dispatch ENABLE_SEAT.
        s.expect(CLIENT_PING, &[]);
        s.send(SERVER_PONG, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    let mut fds = [rustix::event::PollFd::new(
        &seat,
        rustix::event::PollFlags::IN,
    )];
    let timeout = rustix::event::Timespec {
        tv_sec: 2,
        tv_nsec: 0,
    };
    assert_eq!(rustix::event::poll(&mut fds, Some(&timeout)).unwrap(), 1);
    assert_eq!(seat.dispatch(Some(Duration::ZERO)).unwrap(), 1);
    assert_eq!(seat.next_event(), Some(Event::Enable));
    server.join().unwrap();
}

#[test]
fn close_with_queued_events_does_not_ping_closed_socket() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_CLOSE_SEAT, &[]);
        s.send(SERVER_DISABLE_SEAT, &[]);
        s.send(SERVER_SEAT_CLOSED, &[]);
        // Server closes immediately after confirming close (as seatd does).
    });
    let seat = Seat::from_stream(client).unwrap();
    seat.close().unwrap();
    server.join().unwrap();
}

#[test]
fn dispatch_times_out_when_the_server_is_quiet() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_CLOSE_SEAT, &[]);
        s.send(SERVER_SEAT_CLOSED, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert_eq!(seat.dispatch(Some(Duration::from_millis(20))).unwrap(), 0);
    assert_eq!(seat.dispatch(Some(Duration::ZERO)).unwrap(), 0);
    seat.close().unwrap();
    server.join().unwrap();
}

#[test]
fn several_events_in_one_read_are_all_queued() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        let mut burst = Server::message(SERVER_DISABLE_SEAT, &[]);
        burst.extend(Server::message(SERVER_ENABLE_SEAT, &[]));
        burst.extend(Server::message(SERVER_DISABLE_SEAT, &[]));
        s.0.write_all(&burst).unwrap();
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert_eq!(seat.dispatch(None).unwrap(), 3);
    assert_eq!(seat.next_event(), Some(Event::Disable));
    assert_eq!(seat.next_event(), Some(Event::Enable));
    assert_eq!(seat.next_event(), Some(Event::Disable));
    server.join().unwrap();
}

#[test]
fn burst_larger_than_recv_chunk_is_drained_completely() {
    const COUNT: usize = 400; // 1600 bytes > 1024-byte RECV_CHUNK
    let (client, server) = scripted(|mut s| {
        s.handshake();
        let mut burst = Vec::with_capacity(COUNT * 4);
        for i in 0..COUNT {
            let op = if i % 2 == 0 {
                SERVER_ENABLE_SEAT
            } else {
                SERVER_DISABLE_SEAT
            };
            burst.extend(Server::message(op, &[]));
        }
        s.0.write_all(&burst).unwrap();
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert_eq!(seat.dispatch(None).unwrap(), COUNT);
    for i in 0..COUNT {
        let expected = if i % 2 == 0 {
            Event::Enable
        } else {
            Event::Disable
        };
        assert_eq!(seat.next_event(), Some(expected));
    }
    assert_eq!(seat.next_event(), None);
    server.join().unwrap();
}

#[test]
fn switch_session_carries_the_vt_number() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_SWITCH_SESSION, &2i32.to_ne_bytes());
        s.send(SERVER_SESSION_SWITCHED, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    seat.switch_session(2).unwrap();
    server.join().unwrap();
}

#[test]
fn a_reply_with_nothing_pending_is_a_protocol_error() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.send(SERVER_SESSION_SWITCHED, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(seat.dispatch(None), Err(Error::Protocol(_))));
    server.join().unwrap();
}

#[test]
fn wrong_reply_opcode_is_a_protocol_error() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_SWITCH_SESSION, &1i32.to_ne_bytes());
        s.send(SERVER_DEVICE_CLOSED, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(seat.switch_session(1), Err(Error::Protocol(_))));
    server.join().unwrap();
}

#[test]
fn oversized_or_unknown_header_is_rejected_without_waiting_for_payload() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        // Send ONLY the 4-byte header claiming 65535 bytes of payload on an
        // event that must have size 0, then stay silent until client drops.
        let mut header = Vec::new();
        header.extend_from_slice(&SERVER_ENABLE_SEAT.to_ne_bytes());
        header.extend_from_slice(&u16::MAX.to_ne_bytes());
        s.0.write_all(&header).unwrap();
        let _ = s.0.read(&mut [0u8; 1]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(
        seat.dispatch(Some(Duration::from_secs(2))),
        Err(Error::Protocol(_))
    ));
    drop(seat);
    server.join().unwrap();
}

#[test]
fn unexpected_fd_is_rejected_and_not_leaked() {
    let (extra, _keep) = UnixStream::pair().unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        // Wait until the client finishes `from_stream`: on Linux, `recvmsg` can
        // coalesce a non-ancillary write with a following SCM_RIGHTS sendmsg,
        // which would reject the stray fd during handshake instead of dispatch.
        ready_rx.recv().unwrap();
        s.send_with_fd(SERVER_ENABLE_SEAT, &[], &extra);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    ready_tx.send(()).unwrap();
    assert!(matches!(seat.dispatch(None), Err(Error::Protocol(_))));
    server.join().unwrap();
}

#[test]
fn unexpected_fd_on_non_device_reply_is_rejected() {
    let (extra, _keep) = UnixStream::pair().unwrap();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        s.expect(CLIENT_SWITCH_SESSION, &1i32.to_ne_bytes());
        s.send_with_fd(SERVER_SESSION_SWITCHED, &[], &extra);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(seat.switch_session(1), Err(Error::Protocol(_))));
    server.join().unwrap();
}

#[test]
fn extra_fd_on_open_device_is_rejected() {
    let (fd1, _k1) = UnixStream::pair().unwrap();
    let (fd2, _k2) = UnixStream::pair().unwrap();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        s.expect(CLIENT_OPEN_DEVICE, &open_device_payload("/dev/dri/card0"));
        s.send_with_fds(
            SERVER_DEVICE_OPENED,
            &1i32.to_ne_bytes(),
            &[fd1.as_fd(), fd2.as_fd()],
        );
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(
        seat.open_device("/dev/dri/card0"),
        Err(Error::Protocol(_))
    ));
    server.join().unwrap();
}

#[test]
fn event_flood_is_bounded() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_SWITCH_SESSION, &1i32.to_ne_bytes());
        let msg = Server::message(SERVER_ENABLE_SEAT, &[]);
        for _ in 0..2000 {
            if s.0.write_all(&msg).is_err() {
                break;
            }
        }
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(seat.switch_session(1), Err(Error::Protocol(_))));
    drop(seat);
    server.join().unwrap();
}

#[test]
fn server_hangup_is_disconnected() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_SWITCH_SESSION, &1i32.to_ne_bytes());
        // Drop the server end without answering.
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert!(matches!(seat.switch_session(1), Err(Error::Disconnected)));
    assert!(matches!(seat.dispatch(None), Err(Error::Disconnected)));
    server.join().unwrap();
}

#[test]
fn a_split_message_is_reassembled() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        s.expect(CLIENT_SWITCH_SESSION, &4i32.to_ne_bytes());
        let bytes = Server::message(SERVER_SESSION_SWITCHED, &[]);
        s.0.write_all(&bytes[..1]).unwrap();
        thread::sleep(Duration::from_millis(30));
        s.0.write_all(&bytes[1..]).unwrap();
    });
    let mut seat = Seat::from_stream(client).unwrap();
    seat.switch_session(4).unwrap();
    server.join().unwrap();
}

#[test]
fn a_split_event_in_blocking_dispatch_is_reassembled() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        let bytes = Server::message(SERVER_ENABLE_SEAT, &[]);
        s.0.write_all(&bytes[..2]).unwrap();
        thread::sleep(Duration::from_millis(30));
        s.0.write_all(&bytes[2..]).unwrap();
    });
    let mut seat = Seat::from_stream(client).unwrap();
    assert_eq!(seat.dispatch(None).unwrap(), 1);
    assert_eq!(seat.next_event(), Some(Event::Enable));
    server.join().unwrap();
}

#[test]
fn seat_is_pollable_by_fd() {
    let (client, server) = scripted(|mut s| {
        s.handshake();
        thread::sleep(Duration::from_millis(30));
        s.send(SERVER_ENABLE_SEAT, &[]);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    let mut fds = [rustix::event::PollFd::new(
        &seat,
        rustix::event::PollFlags::IN,
    )];
    assert_eq!(rustix::event::poll(&mut fds, None).unwrap(), 1);
    assert_eq!(seat.dispatch(Some(Duration::ZERO)).unwrap(), 1);
    assert_eq!(seat.next_event(), Some(Event::Enable));
    server.join().unwrap();
}

#[test]
fn max_length_255_byte_path_is_accepted() {
    let path = format!("/dev/{}", "a".repeat(250));
    assert_eq!(path.len(), 255);
    let expected = open_device_payload(&path);
    assert_eq!(expected.len(), 2 + 256);

    let (theirs, _mine) = UnixStream::pair().unwrap();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        s.expect(CLIENT_OPEN_DEVICE, &expected);
        s.send_with_fd(SERVER_DEVICE_OPENED, &42i32.to_ne_bytes(), &theirs);
    });
    let mut seat = Seat::from_stream(client).unwrap();
    let (id, _fd) = seat.open_device(&path).unwrap();
    assert_eq!(id.as_raw(), 42);
    server.join().unwrap();
}

#[test]
fn nonblocking_dispatch_with_partial_message_does_not_block() {
    let (sent_first_tx, sent_first_rx) = mpsc::channel();
    let (send_rest_tx, send_rest_rx) = mpsc::channel();
    let (client, server) = scripted(move |mut s| {
        s.handshake();
        let bytes = Server::message(SERVER_ENABLE_SEAT, &[]);
        s.0.write_all(&bytes[..2]).unwrap();
        sent_first_tx.send(()).unwrap();
        send_rest_rx.recv().unwrap();
        s.0.write_all(&bytes[2..]).unwrap();
    });
    let mut seat = Seat::from_stream(client).unwrap();
    sent_first_rx.recv().unwrap();
    // Only 2 bytes have been written; non-blocking dispatch must return Ok(0)
    // immediately instead of blocking on the remaining 2 bytes.
    assert_eq!(seat.dispatch(Some(Duration::ZERO)).unwrap(), 0);
    send_rest_tx.send(()).unwrap();
    assert_eq!(seat.dispatch(None).unwrap(), 1);
    assert_eq!(seat.next_event(), Some(Event::Enable));
    server.join().unwrap();
}

#[test]
fn public_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync + Unpin>() {}
    assert_send_sync::<Seat>();
    assert_send_sync::<seatd_client::DeviceId>();
    assert_send_sync::<Event>();
    assert_send_sync::<Error>();
}
