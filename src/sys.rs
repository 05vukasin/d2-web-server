//! The Linux system calls that `std` does not offer, behind a safe interface.
//!
//! This is the only file in the project allowed to contain `unsafe` (`main.rs` denies it
//! everywhere else). It declares about a dozen C functions from glibc by hand, because the
//! project uses no crates, and wraps each in a function that cannot be misused from safe code.
//!
//! What is here and why:
//! - `Epoll`: one thread asks the kernel which of many sockets are ready, instead of parking
//!   one thread in `read` per socket.
//! - `accept`: `accept4` returns a socket that is already non-blocking and close-on-exec.
//! - `set_backlog`: `std` hard-codes the listen backlog to 128; calling `listen` again raises it.
//! - `raise_descriptor_limit`: every connection is a descriptor; the default soft limit is low.
//! - `Waker`: an `eventfd` another thread can write to, to wake a loop blocked in `epoll_wait`.
//! - `Signals`: a `signalfd`, so SIGINT/SIGTERM arrive as a readable descriptor in the loop.
//!
//! Every constant and structure layout below was checked against the headers in /usr/include
//! of the development machine; the header is named next to each one.

// The event loop (src/event_loop.rs) uses Epoll, accept, set_backlog, raise_descriptor_limit and
// (since #30) Signals; its helper threads (src/helpers.rs) use Waker. `add_shared` and
// EPOLLEXCLUSIVE wait for several loops (#31); this allowance goes with them.
#![allow(dead_code)]

#[cfg(not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
compile_error!("this server needs Linux on x86_64 or aarch64 (epoll)");

use std::ffi::{c_int, c_uint, c_void};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::ptr::null_mut;

// ---------------------------------------------------------------------------------------------
// Structures shared with the kernel / glibc
// ---------------------------------------------------------------------------------------------

/// `struct epoll_event` from /usr/include/linux/eventpoll.h and /usr/include/sys/epoll.h.
/// On x86_64 the headers mark it `__attribute__((packed))` (see /usr/include/bits/epoll.h), so
/// it is 12 bytes with `data` at offset 4, for compatibility with 32-bit programs. On aarch64 it
/// has natural alignment: 16 bytes with `data` at offset 8. The assertions below pin both.
///
/// Never take a reference to a field of this struct (`&ev.data`, or `println!("{}", ev.data)`,
/// which borrows): on x86_64 the field may be unaligned. Copy it first: `let token = ev.data;`.
#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(packed))]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

const _: () = assert!(
    std::mem::size_of::<EpollEvent>() == if cfg!(target_arch = "x86_64") { 12 } else { 16 }
);
const _: () = assert!(
    std::mem::offset_of!(EpollEvent, data) == if cfg!(target_arch = "x86_64") { 4 } else { 8 }
);

/// `struct rlimit` from /usr/include/bits/resource.h: two `rlim_t`, which is `unsigned long`
/// (/usr/include/bits/typesizes.h), so 64 bits on both supported targets.
#[repr(C)]
struct RLimit {
    cur: u64,
    max: u64,
}

/// glibc's `sigset_t` from /usr/include/bits/types/__sigset_t.h: 1024 bits stored as
/// `unsigned long __val[1024 / 64]`, so 16 words, 128 bytes. Only glibc functions touch it.
#[repr(C)]
struct SigSet([u64; 16]);

const _: () = assert!(std::mem::size_of::<SigSet>() == 128);

/// `struct signalfd_siginfo` (/usr/include/sys/signalfd.h) is padded to exactly 128 bytes;
/// each read from a signalfd returns whole records of this size.
const SIGINFO_SIZE: usize = 128;

// ---------------------------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------------------------

// Close-on-exec: the descriptor is not inherited by programs we might start.
// /usr/include/bits/epoll.h, bits/socket_type.h, bits/eventfd.h, bits/signalfd.h
// (all equal to O_CLOEXEC in /usr/include/asm-generic/fcntl.h).
const EPOLL_CLOEXEC: c_int = 0o2000000;
const SOCK_CLOEXEC: c_int = 0o2000000;
const EFD_CLOEXEC: c_int = 0o2000000;
const SFD_CLOEXEC: c_int = 0o2000000;

// Non-blocking: a read or write that cannot proceed returns EAGAIN instead of waiting.
// /usr/include/bits/socket_type.h, bits/eventfd.h, bits/signalfd.h
// (all equal to O_NONBLOCK in /usr/include/asm-generic/fcntl.h).
const SOCK_NONBLOCK: c_int = 0o4000;
const EFD_NONBLOCK: c_int = 0o4000;
const SFD_NONBLOCK: c_int = 0o4000;

// epoll_ctl operations, /usr/include/linux/eventpoll.h and sys/epoll.h.
const EPOLL_CTL_ADD: c_int = 1;
const EPOLL_CTL_DEL: c_int = 2;
const EPOLL_CTL_MOD: c_int = 3;

// Event bits, /usr/include/linux/eventpoll.h and sys/epoll.h.
const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
/// Wake only one of the epoll instances waiting on this descriptor (Linux 4.5+).
const EPOLLEXCLUSIVE: u32 = 1 << 28;

/// /usr/include/bits/resource.h
const RLIMIT_NOFILE: c_int = 7;
/// /usr/include/bits/sigaction.h
const SIG_BLOCK: c_int = 0;

/// Ctrl+C. /usr/include/bits/signum-generic.h
pub const SIGINT: i32 = 2;
/// Polite termination request (`kill`, systemd). /usr/include/bits/signum-generic.h
pub const SIGTERM: i32 = 15;

/// Interest bits for `Epoll::add` / `Epoll::modify`.
pub const READABLE: u32 = EPOLLIN;
pub const WRITABLE: u32 = EPOLLOUT;

// How many ready events one `wait` can report. More are simply reported by the next `wait`.
const MAX_EVENTS: usize = 256;

// ---------------------------------------------------------------------------------------------
// The C functions (glibc). Edition 2024 requires `unsafe extern`: declaring a foreign function
// is itself a promise that the signature is right, and these are copied from the man pages.
// ---------------------------------------------------------------------------------------------

unsafe extern "C" {
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(epfd: c_int, op: c_int, fd: c_int, event: *mut EpollEvent) -> c_int;
    fn epoll_wait(epfd: c_int, events: *mut EpollEvent, maxevents: c_int, timeout_ms: c_int) -> c_int;
    fn accept4(fd: c_int, addr: *mut c_void, addrlen: *mut u32, flags: c_int) -> c_int;
    fn listen(fd: c_int, backlog: c_int) -> c_int;
    fn eventfd(initval: c_uint, flags: c_int) -> c_int;
    fn getrlimit(resource: c_int, rlim: *mut RLimit) -> c_int;
    fn setrlimit(resource: c_int, rlim: *const RLimit) -> c_int;
    fn sigemptyset(set: *mut SigSet) -> c_int;
    fn sigaddset(set: *mut SigSet, signum: c_int) -> c_int;
    fn pthread_sigmask(how: c_int, set: *const SigSet, old: *mut SigSet) -> c_int;
    fn signalfd(fd: c_int, mask: *const SigSet, flags: c_int) -> c_int;
}

/// The C convention: a negative return means failure and the reason is in `errno`.
fn check(ret: c_int) -> io::Result<c_int> {
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(ret) }
}

// ---------------------------------------------------------------------------------------------
// epoll
// ---------------------------------------------------------------------------------------------

/// One readiness event, copied out of the kernel's array.
pub struct Event {
    /// The number given to `add`; the caller uses it to find its connection.
    pub token: u64,
    pub readable: bool,
    pub writable: bool,
    /// Error or hang-up. The kernel reports these whatever the interest was.
    pub failed: bool,
}

/// An epoll instance plus the array `wait` fills in.
pub struct Epoll {
    fd: OwnedFd,
    events: Vec<EpollEvent>,
}

impl Epoll {
    pub fn new() -> io::Result<Epoll> {
        // SAFETY: no pointers; epoll_create1 only returns a new descriptor or -1.
        let raw = check(unsafe { epoll_create1(EPOLL_CLOEXEC) })?;
        // SAFETY: `raw` is a descriptor the kernel just created for us and nobody else owns it,
        // so OwnedFd may take ownership and close it on drop.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Epoll { fd, events: Vec::with_capacity(MAX_EVENTS) })
    }

    // The one place epoll_ctl is called.
    fn control(&self, op: c_int, fd: BorrowedFd<'_>, events: u32, token: u64) -> io::Result<()> {
        // For EPOLL_CTL_DEL the event is ignored, but kernels before 2.6.9 required a non-null
        // pointer, so one is always passed.
        let mut event = EpollEvent { events, data: token };
        // SAFETY: both descriptors are open for the whole call (`self.fd` is owned by `self`,
        // `fd` is borrowed). `event` is a valid local the kernel only reads during the call.
        check(unsafe { epoll_ctl(self.fd.as_raw_fd(), op, fd.as_raw_fd(), &mut event) })?;
        Ok(())
    }

    /// Starts watching `fd`. `interest` is READABLE, WRITABLE, both, or 0 (errors only).
    /// Level-triggered: a ready descriptor is reported by every `wait` until it is drained.
    pub fn add(&self, fd: BorrowedFd<'_>, interest: u32, token: u64) -> io::Result<()> {
        self.control(EPOLL_CTL_ADD, fd, interest, token)
    }

    /// For a listening socket shared by several loops: READABLE | EPOLLEXCLUSIVE, so a new
    /// connection wakes one loop instead of all of them (the "thundering herd").
    /// The kernel refuses `modify` on such an entry with EINVAL; only `remove` works.
    pub fn add_shared(&self, fd: BorrowedFd<'_>, token: u64) -> io::Result<()> {
        self.control(EPOLL_CTL_ADD, fd, EPOLLIN | EPOLLEXCLUSIVE, token)
    }

    /// Changes the interest and token of a descriptor already added.
    pub fn modify(&self, fd: BorrowedFd<'_>, interest: u32, token: u64) -> io::Result<()> {
        self.control(EPOLL_CTL_MOD, fd, interest, token)
    }

    /// Stops watching `fd`. Closing the last descriptor of a socket also removes it.
    pub fn remove(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        self.control(EPOLL_CTL_DEL, fd, 0, 0)
    }

    /// Blocks up to `timeout_ms` (-1 = until something happens). Returns how many events
    /// are ready. A signal interrupting the wait is not an error: it returns Ok(0).
    pub fn wait(&mut self, timeout_ms: i32) -> io::Result<usize> {
        // Forget the previous round before the kernel overwrites the array.
        self.events.clear();
        // SAFETY: the pointer and capacity describe memory owned by `self.events`, which lives
        // for the whole call; the kernel writes at most MAX_EVENTS (= the capacity) entries.
        let ret = unsafe {
            epoll_wait(self.fd.as_raw_fd(), self.events.as_mut_ptr(), MAX_EVENTS as c_int, timeout_ms)
        };
        let count = match check(ret) {
            Ok(n) => n as usize,
            Err(e) if e.kind() == ErrorKind::Interrupted => return Ok(0),
            Err(e) => return Err(e),
        };
        // SAFETY: epoll_wait returned `count` <= capacity and initialised exactly the first
        // `count` entries. EpollEvent is plain integers, so any bytes are a valid value.
        unsafe { self.events.set_len(count) };
        Ok(count)
    }

    /// The `index`-th event of the last `wait` (index < the number it returned).
    pub fn event(&self, index: usize) -> Event {
        // Copy the (possibly packed) struct, then its fields by value: never a reference.
        let raw = self.events[index];
        let bits = raw.events;
        let token = raw.data;
        Event {
            token,
            readable: bits & EPOLLIN != 0,
            writable: bits & EPOLLOUT != 0,
            failed: bits & (EPOLLERR | EPOLLHUP) != 0,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Sockets and limits
// ---------------------------------------------------------------------------------------------

/// glibc's `struct sockaddr_storage` (/usr/include/bits/socket.h, `_SS_SIZE` = 128 in
/// bits/sockaddr.h, aligned to `unsigned long`): room for any socket address. It is kept as
/// plain bytes and decoded by `peer_address` without further `unsafe`.
#[repr(C, align(8))]
struct SockAddrStorage([u8; 128]);

const _: () = assert!(std::mem::size_of::<SockAddrStorage>() == 128);

// Address families, /usr/include/bits/socket.h.
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;

/// Decodes the bytes accept4 wrote. Layouts from /usr/include/netinet/in.h:
/// - `sockaddr_in`:  family u16 (host order) | port u16 (network order) | address 4 bytes
/// - `sockaddr_in6`: family u16 (host order) | port u16 (network order) | flowinfo u32
///   (network order) | address 16 bytes | scope_id u32 (host order)
/// `len` is how many bytes the kernel filled in; a short or unknown address gives None.
fn peer_address(storage: &SockAddrStorage, len: usize) -> Option<SocketAddr> {
    let b = &storage.0;
    if len < 2 {
        return None;
    }
    let family = u16::from_ne_bytes([b[0], b[1]]);
    let port = u16::from_be_bytes([b[2], b[3]]);
    if family == AF_INET && len >= 8 {
        let ip = Ipv4Addr::new(b[4], b[5], b[6], b[7]);
        Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
    } else if family == AF_INET6 && len >= 28 {
        let flowinfo = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&b[8..24]);
        let scope_id = u32::from_ne_bytes([b[24], b[25], b[26], b[27]]);
        Some(SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(octets), port, flowinfo, scope_id)))
    } else {
        None
    }
}

/// Ok(None) means nobody is waiting. The stream is already non-blocking.
/// The listener should be non-blocking too, or this waits for a client.
/// The peer's address comes from the same system call, so it costs no extra `getpeername`.
pub fn accept(listener: &TcpListener) -> io::Result<Option<(TcpStream, SocketAddr)>> {
    loop {
        let mut storage = SockAddrStorage([0; 128]);
        let mut len = std::mem::size_of::<SockAddrStorage>() as u32;
        // SAFETY: the listener is borrowed, so its descriptor stays open for the call.
        // `storage` and `len` are valid locals; `len` tells the kernel the buffer is 128 bytes,
        // so it never writes past it, and it stores the real address length back into `len`.
        let ret = unsafe {
            accept4(
                listener.as_raw_fd(),
                storage.0.as_mut_ptr() as *mut c_void,
                &mut len,
                SOCK_NONBLOCK | SOCK_CLOEXEC,
            )
        };
        match check(ret) {
            Ok(raw) => {
                // SAFETY: `raw` is a new descriptor accept4 created for us and nobody else owns
                // it; TcpStream takes ownership and closes it on drop.
                let stream = unsafe { TcpStream::from_raw_fd(raw) };
                // A TCP listener only accepts IPv4 or IPv6 peers, so this always decodes; if the
                // kernel ever said otherwise, the stream is dropped (closed) and an error returned.
                let Some(peer) = peer_address(&storage, len as usize) else {
                    return Err(io::Error::new(ErrorKind::InvalidData, "unknown peer address family"));
                };
                return Ok(Some((stream, peer)));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
            // A signal arrived, or the client gave up before we accepted: try the next one.
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::ConnectionAborted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Calling listen() again on a listening socket only changes its backlog.
/// The kernel silently caps the value at /proc/sys/net/core/somaxconn.
pub fn set_backlog(listener: &TcpListener, backlog: i32) -> io::Result<()> {
    // SAFETY: no pointers; the listener is borrowed, so its descriptor is open for the call.
    check(unsafe { listen(listener.as_raw_fd(), backlog) })?;
    Ok(())
}

/// Raises the soft descriptor limit towards `wanted`, never above the hard limit.
/// Returns the soft limit now in force.
pub fn raise_descriptor_limit(wanted: u64) -> io::Result<u64> {
    let mut limit = RLimit { cur: 0, max: 0 };
    // SAFETY: `limit` is a valid local of the layout glibc expects; it is only written.
    check(unsafe { getrlimit(RLIMIT_NOFILE, &mut limit) })?;
    if limit.cur < wanted {
        // RLIM_INFINITY is u64::MAX, so `min` also handles an unlimited hard limit.
        limit.cur = wanted.min(limit.max);
        // SAFETY: `limit` is a valid local; setrlimit only reads it.
        check(unsafe { setrlimit(RLIMIT_NOFILE, &limit) })?;
    }
    Ok(limit.cur)
}

// ---------------------------------------------------------------------------------------------
// eventfd: waking a loop from another thread
// ---------------------------------------------------------------------------------------------

/// A kernel counter: `wake` adds 1, which makes the descriptor readable; `drain` resets it.
pub struct Waker {
    file: File,
}

impl Waker {
    pub fn new() -> io::Result<Waker> {
        // SAFETY: no pointers; eventfd only returns a new descriptor or -1.
        let raw = check(unsafe { eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC) })?;
        // SAFETY: `raw` is a descriptor just created for us and owned by nobody else; File
        // takes ownership and closes it on drop.
        let file = unsafe { File::from_raw_fd(raw) };
        Ok(Waker { file })
    }

    pub fn wake(&self) {
        // An eventfd takes exactly 8 bytes. The only failure is "counter is full" (WouldBlock),
        // and then the descriptor is already readable, which is all a wake needs.
        let _ = (&self.file).write(&1u64.to_ne_bytes());
    }

    pub fn drain(&self) {
        // Reading the 8-byte counter resets it to 0. WouldBlock means it already was 0.
        let mut counter = [0u8; 8];
        let _ = (&self.file).read(&mut counter);
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

// ---------------------------------------------------------------------------------------------
// signalfd: signals as a readable descriptor
// ---------------------------------------------------------------------------------------------

pub struct Signals {
    file: File,
}

/// Blocks the signals for the calling thread (threads started later inherit that)
/// and returns a descriptor that becomes readable when one arrives.
pub fn watch_signals(signals: &[i32]) -> io::Result<Signals> {
    let mut set = SigSet([0; 16]);
    // SAFETY: `set` is a valid local of glibc's sigset_t size; sigemptyset only writes it.
    check(unsafe { sigemptyset(&mut set) })?;
    for &signal in signals {
        // SAFETY: as above; sigaddset returns -1 (EINVAL) for a bad signal number.
        check(unsafe { sigaddset(&mut set, signal) })?;
    }
    // SAFETY: `set` is valid and only read; a null `old` means "do not return the old mask".
    // Unlike the other calls, pthread_sigmask returns the error number instead of -1.
    let err = unsafe { pthread_sigmask(SIG_BLOCK, &set, null_mut()) };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err));
    }
    // SAFETY: -1 asks for a new descriptor; `set` is valid and only read during the call.
    let raw = check(unsafe { signalfd(-1, &set, SFD_NONBLOCK | SFD_CLOEXEC) })?;
    // SAFETY: `raw` is a descriptor just created for us and owned by nobody else; File takes
    // ownership and closes it on drop.
    let file = unsafe { File::from_raw_fd(raw) };
    Ok(Signals { file })
}

impl Signals {
    /// Reads pending signal records until none are left; true if there was at least one.
    pub fn drain(&self) -> bool {
        let mut any = false;
        let mut record = [0u8; SIGINFO_SIZE];
        loop {
            match (&self.file).read(&mut record) {
                Ok(n) if n > 0 => any = true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // Ok(0) cannot happen on a signalfd; WouldBlock means "no more"; any other
                // error would repeat forever, so stop in every case.
                _ => return any,
            }
        }
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const SIGUSR2: c_int = 12; // /usr/include/bits/signum-arch.h

    unsafe extern "C" {
        // Sends a signal to the calling thread only. A process-wide `kill` could be delivered
        // to another test thread that has not blocked the signal, and end the test run.
        fn raise(signum: c_int) -> c_int;
    }

    #[test]
    fn event_layout() {
        let event = EpollEvent { events: EPOLLIN, data: 0x0102_0304_0506_0708 };
        if cfg!(target_arch = "x86_64") {
            assert_eq!(std::mem::size_of::<EpollEvent>(), 12);
            assert_eq!(std::mem::offset_of!(EpollEvent, data), 4);
        } else {
            assert_eq!(std::mem::size_of::<EpollEvent>(), 16);
            assert_eq!(std::mem::offset_of!(EpollEvent, data), 8);
        }
        let copy = event;
        let data = copy.data;
        assert_eq!(data, 0x0102_0304_0506_0708);
    }

    #[test]
    fn readable_event_carries_its_token() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut epoll = Epoll::new().unwrap();
        epoll.add(a.as_fd(), READABLE, 0xDEAD_BEEF_1234_5678).unwrap();
        b.write_all(b"x").unwrap();
        assert_eq!(epoll.wait(1000).unwrap(), 1);
        let event = epoll.event(0);
        assert_eq!(event.token, 0xDEAD_BEEF_1234_5678);
        assert!(event.readable);
        assert!(!event.writable);
        assert!(!event.failed);
    }

    #[test]
    fn level_triggered_until_read() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let mut epoll = Epoll::new().unwrap();
        epoll.add(a.as_fd(), READABLE, 1).unwrap();
        b.write_all(b"abc").unwrap();
        assert_eq!(epoll.wait(0).unwrap(), 1);
        assert_eq!(epoll.wait(0).unwrap(), 1, "still ready: nothing was read");
        let mut buf = [0u8; 3];
        a.read_exact(&mut buf).unwrap();
        assert_eq!(epoll.wait(0).unwrap(), 0);
    }

    #[test]
    fn writable_after_modify() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut epoll = Epoll::new().unwrap();
        epoll.add(a.as_fd(), 0, 1).unwrap();
        assert_eq!(epoll.wait(0).unwrap(), 0);
        epoll.modify(a.as_fd(), WRITABLE, 2).unwrap();
        assert_eq!(epoll.wait(0).unwrap(), 1);
        let event = epoll.event(0);
        assert_eq!(event.token, 2);
        assert!(event.writable);
        assert!(!event.readable);
    }

    #[test]
    fn closing_a_descriptor_removes_it() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut epoll = Epoll::new().unwrap();
        epoll.add(a.as_fd(), READABLE, 1).unwrap();
        b.write_all(b"x").unwrap();
        assert_eq!(epoll.wait(0).unwrap(), 1);
        drop(a); // the only descriptor of that socket: epoll forgets it
        assert_eq!(epoll.wait(0).unwrap(), 0);
    }

    #[test]
    fn accept_is_none_when_nobody_waits_then_some() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(accept(&listener).unwrap().is_none());
        // On loopback connect returns after the handshake, so the connection is queued.
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut stream, peer) = accept(&listener).unwrap().expect("a waiting connection");
        assert_eq!(peer, client.local_addr().unwrap());
        let mut buf = [0u8; 1];
        let err = stream.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn peer_address_decodes_ipv4_and_ipv6() {
        // 192.0.2.7:8080 as the kernel writes it (family in host order, port big-endian).
        let mut v4 = SockAddrStorage([0; 128]);
        v4.0[0..2].copy_from_slice(&AF_INET.to_ne_bytes());
        v4.0[2..4].copy_from_slice(&8080u16.to_be_bytes());
        v4.0[4..8].copy_from_slice(&[192, 0, 2, 7]);
        assert_eq!(peer_address(&v4, 16), Some("192.0.2.7:8080".parse().unwrap()));

        // [2001:db8::1]:443 with scope id 3.
        let mut v6 = SockAddrStorage([0; 128]);
        v6.0[0..2].copy_from_slice(&AF_INET6.to_ne_bytes());
        v6.0[2..4].copy_from_slice(&443u16.to_be_bytes());
        v6.0[8..24].copy_from_slice(&"2001:db8::1".parse::<Ipv6Addr>().unwrap().octets());
        v6.0[24..28].copy_from_slice(&3u32.to_ne_bytes());
        let expected = SocketAddrV6::new("2001:db8::1".parse().unwrap(), 443, 0, 3);
        assert_eq!(peer_address(&v6, 28), Some(SocketAddr::V6(expected)));

        // Too short, or a family that is not IP.
        assert_eq!(peer_address(&v4, 4), None);
        let unix = SockAddrStorage([1; 128]);
        assert_eq!(peer_address(&unix, 110), None);
    }

    #[test]
    fn backlog_can_be_raised() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        set_backlog(&listener, 4096).unwrap();
        // Still a working listener afterwards.
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        listener.accept().unwrap();
    }

    #[test]
    fn exclusive_add_works_and_modify_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut epoll = Epoll::new().unwrap();
        epoll.add_shared(listener.as_fd(), 9).unwrap();
        let err = epoll.modify(listener.as_fd(), READABLE, 9).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(22)); // EINVAL
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert_eq!(epoll.wait(1000).unwrap(), 1);
        assert_eq!(epoll.event(0).token, 9);
        epoll.remove(listener.as_fd()).unwrap();
    }

    #[test]
    fn waker_makes_epoll_return() {
        let waker = std::sync::Arc::new(Waker::new().unwrap());
        let mut epoll = Epoll::new().unwrap();
        epoll.add(waker.as_fd(), READABLE, 7).unwrap();
        assert_eq!(epoll.wait(0).unwrap(), 0);
        let other = waker.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            other.wake();
        });
        assert_eq!(epoll.wait(5000).unwrap(), 1);
        assert_eq!(epoll.event(0).token, 7);
        thread.join().unwrap();
        waker.drain();
        assert_eq!(epoll.wait(0).unwrap(), 0);
    }

    #[test]
    fn descriptor_limit_never_drops() {
        let before = raise_descriptor_limit(0).unwrap();
        // Asking for less than the current limit changes nothing.
        assert_eq!(raise_descriptor_limit(1).unwrap(), before);
        let after = raise_descriptor_limit(before.saturating_add(1)).unwrap();
        assert!(after >= before);
    }

    #[test]
    fn blocked_signal_arrives_as_readable() {
        // Blocks SIGUSR2 for this test thread only.
        let signals = watch_signals(&[SIGUSR2]).unwrap();
        let mut epoll = Epoll::new().unwrap();
        epoll.add(signals.as_fd(), READABLE, 3).unwrap();
        assert!(!signals.drain());
        // SAFETY: SIGUSR2 is blocked in this thread, so it stays pending instead of running the
        // default action (terminating the process).
        assert_eq!(unsafe { raise(SIGUSR2) }, 0);
        assert_eq!(epoll.wait(1000).unwrap(), 1);
        assert_eq!(epoll.event(0).token, 3);
        assert!(signals.drain());
        assert!(!signals.drain());
        assert_eq!(epoll.wait(0).unwrap(), 0);
    }
}
