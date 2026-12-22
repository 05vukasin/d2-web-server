//! HTTP/1.1 on top of raw TCP: reading one request into the worker's fixed buffer and writing
//! the response. One connection carries exactly one request and one response.
//! The request path, the limits and the statuses: `docs/HTTP.md`.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::prepared::{self, Wire};
use crate::request::{self, Parsed};
use crate::router;
use crate::store::App;

/// The longest a client may take to send its whole request, counted from the moment a worker
/// takes the connection. Every legitimate request fits in one TCP segment; three seconds cover
/// one lost segment (retransmitted after at most a second) and a second loss on a fast path.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(3);
/// The longest one write may wait without the client accepting any of our response.
pub const WRITE_STALL: Duration = Duration::from_secs(3);
/// The output buffer keeps its memory between requests, up to this much. One larger answer
/// (a long list) gives its memory back afterwards instead of pinning it for good.
const OUT_KEEP: usize = 16 * 1024;
/// What the output buffer starts with: every answer except the longest lists fits.
const OUT_START: usize = 4 * 1024;

/// The body of a response built for one request. The hot routes do not use it: their whole
/// response is prepared in advance (`src/prepared.rs`).
pub enum Body {
    Owned(Vec<u8>),
}

impl Body {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Body::Owned(b) => b,
        }
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Body,
}

impl Response {
    pub fn new(status: u16, content_type: &'static str, body: Body) -> Response {
        Response { status, content_type, headers: Vec::new(), body }
    }

    pub fn text(status: u16, text: &str) -> Response {
        Response::new(status, "text/plain; charset=utf-8", Body::Owned(text.as_bytes().to_vec()))
    }

    pub fn json(status: u16, json: String) -> Response {
        Response::new(status, "application/json; charset=utf-8", Body::Owned(json.into_bytes()))
    }

    pub fn with_header(mut self, name: &'static str, value: String) -> Response {
        self.headers.push((name, value));
        self
    }
}

/// What the router answers: a prepared response shared by all workers, or one built for this
/// request.
pub enum Reply<'a> {
    Prepared(&'a Wire),
    Dynamic(Response),
}

/// One per worker thread, made once when the worker starts: the application, the worker's own
/// pointer to the current set of prepared responses, and its two buffers. The buffers are
/// reused for every connection, so serving a request does not allocate them again.
pub struct Worker {
    app: Arc<App>,
    reader: prepared::Reader,
    /// The bytes of the request being read. It still holds the previous request's bytes (maybe a
    /// JMBG) beyond `len` until they are overwritten; nothing ever reads past `len`.
    buf: Box<[u8; request::REQUEST_BUFFER]>,
    /// The response built for one request, sent with one `write_all`.
    out: Vec<u8>,
}

impl Worker {
    pub fn new(app: Arc<App>) -> Worker {
        let reader = prepared::Reader::new(&app.published);
        // Allocated zeroed and converted, so the 6 KB never pass through the stack. The vector
        // has exactly REQUEST_BUFFER bytes, so the conversion to the array type cannot fail.
        let buf = vec![0u8; request::REQUEST_BUFFER].into_boxed_slice().try_into().unwrap();
        Worker { app, reader, buf, out: Vec::with_capacity(OUT_START) }
    }

    /// Serves one TCP connection: one request, one response, then close.
    ///
    /// There is no keep-alive on purpose. The page loads once, and after that a client only
    /// asks "anything new?" every now and then. An open connection would keep a worker busy
    /// between two such questions, doing nothing but waiting.
    ///
    /// `req` borrows `self.buf`, `set` borrows `self.reader` and the answer is built in
    /// `self.out`. That is why the fields are used one by one here and no `&mut self` method is
    /// called while the request is alive.
    pub fn serve(&mut self, mut stream: TcpStream, peer: SocketAddr) -> io::Result<()> {
        // abuse-protection: refuse or count the peer here, before anything is read.
        let _ = peer;
        let started = Instant::now();
        stream.set_write_timeout(Some(WRITE_STALL))?;

        // Read until the parser has a final answer. Usually the whole request arrives in the
        // first read, so this is one `set_read_timeout` and one `read`.
        let mut len = 0;
        let parsed = loop {
            match request::parse(&self.buf[..len]) {
                Parsed::Incomplete => {}
                Parsed::Complete(req) => break Ok(req),
                Parsed::Invalid(status) => break Err(status),
            }
            // Whatever is left of the three seconds is the longest this read may wait, so a
            // client that sends one byte at a time cannot hold the worker longer than that.
            let left = REQUEST_DEADLINE.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok(()); // out of time: nobody to answer, close quietly
            }
            stream.set_read_timeout(Some(left))?;
            // `parse` answers `Incomplete` only while `len < REQUEST_BUFFER` (its contract in
            // src/request.rs), so `self.buf[len..]` is never empty here and a read of 0 bytes
            // always means the client closed.
            match stream.read(&mut self.buf[len..]) {
                Ok(0) => return Ok(()), // the client closed
                Ok(n) => len += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                // The client stayed silent until the deadline: close quietly.
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(()),
                Err(e) => return Err(e),
            }
        };

        let reply = match parsed {
            Ok(req) => {
                // `set` borrows `self.reader`; `self.app` is a different field, so both can be used here.
                let set = self.reader.current(&self.app.published);
                router::route(&req, &self.app, set)
            }
            Err(status) => Reply::Dynamic(Response::text(status, "bad request\n")),
        };
        match reply {
            // A prepared response is already the finished bytes: one write, no copy, no allocation.
            Reply::Prepared(wire) => stream.write_all(wire.bytes()),
            Reply::Dynamic(resp) => {
                build(&mut self.out, &resp);
                let written = stream.write_all(&self.out);
                if self.out.capacity() > OUT_KEEP {
                    self.out = Vec::new();
                }
                written
            }
        }
        // `stream` goes out of scope here, which closes the connection.
    }
}

/// A response built for one request, assembled in `out` by the same three functions that build
/// the prepared ones.
fn build(out: &mut Vec<u8>, resp: &Response) {
    let body = resp.body.bytes();
    prepared::begin(out, resp.status); // clears `out` first
    // A 304 has no body, so it needs no type: the answer to "anything new?" should be as short
    // as possible. (`end` leaves out its length.)
    if resp.status != 304 {
        prepared::header(out, "Content-Type", resp.content_type);
    }
    for (name, value) in &resp.headers {
        prepared::header(out, name, value);
    }
    prepared::end(out, resp.status, body);
}
