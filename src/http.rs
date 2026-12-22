//! HTTP/1.1 on top of raw TCP: reading one request into the worker's fixed buffer and writing
//! the response. One connection carries exactly one request and one response.
//! The request path, the limits and the statuses: `docs/HTTP.md`.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::prepared::{self, Set, Wire};
use crate::request::{self, Method, Parsed, Request};
use crate::{client, errors, router};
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

    /// RFC 8259 section 11 defines no `charset` parameter for JSON: it is always UTF-8.
    pub fn json(status: u16, json: String) -> Response {
        Response::new(status, "application/json", Body::Owned(json.into_bytes()))
    }

    pub fn with_header(mut self, name: &'static str, value: String) -> Response {
        self.headers.push((name, value));
        self
    }
}

/// What the router answers: a response built for this request, or one of the fixed error
/// answers of `src/errors.rs`, which are only copied.
pub enum Reply {
    Built(Response),
    Fixed(&'static [u8]),
}

impl From<Response> for Reply {
    fn from(response: Response) -> Reply {
        Reply::Built(response)
    }
}

/// A prepared answer: send `wire.bytes()[..len]`. For a GET `len` is the whole response, for a
/// HEAD only its head (`Wire::head_len`).
pub struct Hot<'a> {
    pub wire: &'a Wire,
    pub len: usize,
}

impl<'a> Hot<'a> {
    /// The bytes to send. `len` never exceeds the response (`answer_prepared` takes it from the
    /// same `Wire`), so the slice cannot panic.
    pub fn bytes(&self) -> &'a [u8] {
        &self.wire.bytes()[..self.len]
    }
}

/// For GET and HEAD of a published target. Never blocks, never allocates, takes no lock.
///
/// It reads only `req` and `set`: no call into the store or the router, so the event loop
/// (topic event-loop) can call it on its own thread without ever waiting for a disk or a lock.
/// `None` means "not a prepared answer": the caller goes on to `answer_dynamic`.
pub fn answer_prepared<'a>(req: &Request, set: &'a Set) -> Option<Hot<'a>> {
    let head = match req.method {
        Method::Get => false,
        Method::Head => true,
        _ => return None,
    };
    // `find` tries the whole target, then the part before `?`: an unknown query still serves the path.
    let entry = set.find(req.target)?;
    // The 304 or the full response; `accept_encoding` chooses the gzip page when the client takes it.
    let wire = entry.pick(req.if_none_match, req.accept_encoding);
    // RFC 9110 section 9.3.2: HEAD is GET without the body, so it is the GET answer cut after
    // its head. For a 304 the head is the whole answer.
    let len = if head { wire.head_len() } else { wire.bytes().len() };
    Some(Hot { wire, len })
}

/// Everything else. Clears `out` and writes one complete response into it.
/// May block (journal fsync, locks, a disk read) and may allocate.
///
/// A HEAD is routed as a GET and its body cut off afterwards, so the handlers never see HEAD and
/// the headers (`Content-Length` included) are exactly those of the GET.
pub fn answer_dynamic(req: &Request, app: &App, set: &Set, out: &mut Vec<u8>) {
    // Rare: a prepared target that reaches this function anyway (a caller that did not ask
    // `answer_prepared` first). Copying it keeps one output path.
    if let Some(hot) = answer_prepared(req, set) {
        out.clear();
        out.extend_from_slice(hot.bytes());
        return;
    }
    let head = req.method == Method::Head;
    // `GET /s/<N>` for an N with no prepared answer: the full state, already built.
    if matches!(req.method, Method::Get | Method::Head) {
        if let Some(full) = router::state_since(req.path, set) {
            let len = if head { full.head_len() } else { full.bytes().len() };
            out.clear();
            out.extend_from_slice(&full.bytes()[..len]);
            return;
        }
    }
    // `Request` is `Copy`: the copy shares the same slices of the buffer.
    let as_get = Request { method: if head { Method::Get } else { req.method }, ..*req };
    match router::route(&as_get, app) {
        // Bodiless already, so a HEAD gets the same bytes.
        Reply::Fixed(bytes) => {
            out.clear();
            out.extend_from_slice(bytes);
        }
        Reply::Built(response) => {
            let head_len = build(out, &response);
            if head {
                out.truncate(head_len);
            }
        }
    }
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
    /// `TRUSTED_PROXY`, read once: the only peer whose `CF-Connecting-IP` is believed.
    proxy: Option<IpAddr>,
}

impl Worker {
    pub fn new(app: Arc<App>) -> Worker {
        let reader = prepared::Reader::new(&app.published);
        // Allocated zeroed and converted, so the 6 KB never pass through the stack. The vector
        // has exactly REQUEST_BUFFER bytes, so the conversion to the array type cannot fail.
        let buf = vec![0u8; request::REQUEST_BUFFER].into_boxed_slice().try_into().unwrap();
        Worker { app, reader, buf, out: Vec::with_capacity(OUT_START), proxy: client::trusted_proxy() }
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

        match parsed {
            Ok(req) => {
                // `set` borrows `self.reader`; `self.app` and `self.out` are different fields, so
                // all three can be used here.
                let set = self.reader.current(&self.app.published);
                // Who is asking (src/client.rs): the key the rate limits count by. Without a
                // proxy this is the TCP peer, one comparison and no allocation.
                let _client = client::key(client::address(&req, peer.ip(), self.proxy));
                // rate-limit (#61): the limiter is asked here with `_client`, before any answer is chosen.
                match answer_prepared(&req, set) {
                    // A prepared response is already the finished bytes: one write, no copy, no allocation.
                    Some(hot) => stream.write_all(hot.bytes()),
                    None => {
                        answer_dynamic(&req, &self.app, set, &mut self.out);
                        send(&mut stream, &mut self.out)
                    }
                }
            }
            // A request the parser refused: its fixed answer, sent as it is, without `out`.
            Err(status) => stream.write_all(errors::for_status(status)),
        }
        // `stream` goes out of scope here, which closes the connection.
    }
}

/// Sends the response built in `out` with one `write_all`. One larger answer (a long list) gives
/// its memory back afterwards instead of pinning it for good.
fn send(stream: &mut TcpStream, out: &mut Vec<u8>) -> io::Result<()> {
    let written = stream.write_all(out);
    if out.capacity() > OUT_KEEP {
        *out = Vec::new();
    }
    written
}

/// A response built for one request, assembled in `out` by the same three functions that build
/// the prepared ones. Returns the length of the head, where a HEAD answer is cut.
fn build(out: &mut Vec<u8>, resp: &Response) -> usize {
    let body = resp.body.bytes();
    prepared::begin(out, resp.status); // clears `out` first
    // No body, no type (RFC 9110 section 8.3): a 304, a 204 or an empty answer describes nothing.
    if !body.is_empty() {
        prepared::header(out, "Content-Type", resp.content_type);
    }
    for (name, value) in &resp.headers {
        prepared::header(out, name, value);
    }
    prepared::end(out, resp.status, body)
}
