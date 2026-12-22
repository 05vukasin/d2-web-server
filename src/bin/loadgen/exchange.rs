//! One exchange: connect, send the whole request with one write, read until the server closes
//! the connection, then check what arrived.
//!
//! The server answers one request per connection and closes, so "end of stream" is the normal
//! end of a response. We read to the end instead of stopping at `Content-Length`: a server that
//! forgets to close must show up as `timeout`, not as a fast success.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

pub struct Outcome {
    pub status: u16,
    pub head_bytes: usize,
    pub body_bytes: usize,
    /// Time to establish the TCP connection.
    pub connect: Duration,
    /// Time from just before connect to end of stream.
    pub total: Duration,
}

/// Why an exchange failed. The load modes keep one counter per kind, so that a run can say
/// what went wrong ("out of local ports" and "the server reset us" mean opposite things).
#[derive(Debug, PartialEq)]
pub enum Failure {
    /// Nothing listens: `ConnectionRefused` while connecting.
    Connect,
    /// `TimedOut` or `WouldBlock` in connect, write or read.
    Timeout,
    /// Reset, broken pipe, aborted, or closed before a complete head.
    Reset,
    /// The generator's machine ran out of local ports (`AddrNotAvailable`, `AddrInUse`).
    Ports,
    /// The answer does not start with `HTTP/1.1 ` and a three-digit status.
    Malformed,
    /// `Content-Length` disagrees with the body that arrived.
    Length,
    /// Any other I/O error.
    Other,
}

impl Failure {
    pub const COUNT: usize = 7;

    pub fn name(&self) -> &'static str {
        match self {
            Failure::Connect => "connect",
            Failure::Timeout => "timeout",
            Failure::Reset => "reset",
            Failure::Ports => "ports",
            Failure::Malformed => "malformed",
            Failure::Length => "length",
            Failure::Other => "other",
        }
    }

    /// Position in an array of `COUNT` counters.
    pub fn index(&self) -> usize {
        match self {
            Failure::Connect => 0,
            Failure::Timeout => 1,
            Failure::Reset => 2,
            Failure::Ports => 3,
            Failure::Malformed => 4,
            Failure::Length => 5,
            Failure::Other => 6,
        }
    }
}

/// Classifies an I/O error of the write or read phase.
fn io_failure(kind: ErrorKind) -> Failure {
    match kind {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => Failure::Timeout,
        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted => Failure::Reset,
        _ => Failure::Other,
    }
}

/// Classifies an I/O error of the connect phase.
fn connect_failure(kind: ErrorKind) -> Failure {
    match kind {
        ErrorKind::ConnectionRefused => Failure::Connect,
        ErrorKind::AddrNotAvailable | ErrorKind::AddrInUse => Failure::Ports,
        other => io_failure(other),
    }
}

/// Performs one exchange. `buf` is cleared first and reused between calls, so that a run does
/// not allocate per request; on return it holds the raw response.
pub fn exchange(addr: &SocketAddr, request: &[u8], timeout: Duration, buf: &mut Vec<u8>) -> Result<Outcome, Failure> {
    buf.clear();
    let start = Instant::now();
    let mut stream = TcpStream::connect_timeout(addr, timeout).map_err(|e| connect_failure(e.kind()))?;
    let connect = start.elapsed();
    stream.set_read_timeout(Some(timeout)).map_err(|e| io_failure(e.kind()))?;
    stream.set_write_timeout(Some(timeout)).map_err(|e| io_failure(e.kind()))?;
    stream.write_all(request).map_err(|e| io_failure(e.kind()))?;

    let mut chunk = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                // When a server closes a socket while unread request bytes are still in its
                // receive buffer, Linux sends a reset instead of a normal close, and we can see
                // it after the whole response has arrived. If the response is complete, that is
                // a success; otherwise it is the failure the error says.
                let failure = io_failure(e.kind());
                if failure == Failure::Reset && complete(buf) {
                    break;
                }
                return Err(failure);
            }
        }
    }
    let total = start.elapsed();
    let (status, head_bytes, body_bytes) = check(buf)?;
    Ok(Outcome { status, head_bytes, body_bytes, connect, total })
}

/// True when `raw` holds a whole response: a valid head and either a satisfied
/// `Content-Length` or a 304 with an empty body.
fn complete(raw: &[u8]) -> bool {
    let Ok((status, head_bytes, body_bytes)) = check(raw) else {
        return false;
    };
    let head = &raw[..head_bytes];
    header_value(head, "content-length").is_some() || (status == 304 && body_bytes == 0)
}

/// Checks a raw response and returns (status, head bytes, body bytes). The head ends at the
/// first empty line and includes it.
pub fn check(raw: &[u8]) -> Result<(u16, usize, usize), Failure> {
    let prefix = b"HTTP/1.1 ";
    if raw.len() < prefix.len() + 3 || !raw.starts_with(prefix) {
        // Nothing at all, or the start of a status line cut short: the server closed early.
        if raw.len() < prefix.len() + 3 && prefix.starts_with(raw) {
            return Err(Failure::Reset);
        }
        return Err(Failure::Malformed);
    }
    let digits = &raw[prefix.len()..prefix.len() + 3];
    if !digits.iter().all(|d| d.is_ascii_digit()) {
        return Err(Failure::Malformed);
    }
    let status = digits.iter().fold(0u16, |n, d| n * 10 + (d - b'0') as u16);
    // A status line that is not followed by a complete head means the server closed too early.
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(Failure::Reset);
    };
    let head_bytes = end + 4;
    let body_bytes = raw.len() - head_bytes;
    if let Some(v) = header_value(&raw[..head_bytes], "content-length") {
        if v.parse::<usize>().ok() != Some(body_bytes) {
            return Err(Failure::Length);
        }
    }
    Ok((status, head_bytes, body_bytes))
}

/// The value of the first header called `name` (compared case-insensitively), trimmed.
/// `head` is the response head; the status line never matches because it has no `name:` prefix.
pub fn header_value<'a>(head: &'a [u8], name: &str) -> Option<&'a str> {
    for line in head.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        if line[..colon].eq_ignore_ascii_case(name.as_bytes()) {
            return std::str::from_utf8(&line[colon + 1..]).ok().map(|v| v.trim());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_accepts_a_304_without_length() {
        let raw = b"HTTP/1.1 304 Not Modified\r\nETag: \"abc\"\r\nConnection: close\r\n\r\n";
        assert_eq!(check(raw), Ok((304, raw.len(), 0)));
        assert!(complete(raw));
    }

    #[test]
    fn check_rejects_a_wrong_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort";
        assert_eq!(check(raw), Err(Failure::Length));
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nshort";
        assert_eq!(check(raw), Ok((200, raw.len() - 5, 5)));
    }

    #[test]
    fn check_rejects_garbage() {
        assert_eq!(check(b"SSH-2.0-OpenSSH\r\n\r\n"), Err(Failure::Malformed));
        assert_eq!(check(b"HTTP/1.1 2x0 OK\r\n\r\n"), Err(Failure::Malformed));
        assert_eq!(check(b"HTTP/1.0 200 OK\r\n\r\n"), Err(Failure::Malformed));
        // Closed before a complete head is a reset, not garbage.
        assert_eq!(check(b""), Err(Failure::Reset));
        assert_eq!(check(b"HTTP/1.1 200 OK\r\nContent-Le"), Err(Failure::Reset));
    }

    #[test]
    fn header_value_ignores_case() {
        let head = b"HTTP/1.1 200 OK\r\nETag:  \"x1\" \r\ncontent-length: 7\r\n\r\n";
        assert_eq!(header_value(head, "etag"), Some("\"x1\""));
        assert_eq!(header_value(head, "ETAG"), Some("\"x1\""));
        assert_eq!(header_value(head, "Content-Length"), Some("7"));
        assert_eq!(header_value(head, "location"), None);
    }

    #[test]
    fn failure_indices_are_distinct() {
        let all = [
            Failure::Connect,
            Failure::Timeout,
            Failure::Reset,
            Failure::Ports,
            Failure::Malformed,
            Failure::Length,
            Failure::Other,
        ];
        for (i, f) in all.iter().enumerate() {
            assert_eq!(f.index(), i);
        }
        assert_eq!(all.len(), Failure::COUNT);
    }
}
