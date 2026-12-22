//! HTTP/1.1 on top of raw TCP: reading a request within fixed limits and writing a response.
//! One connection carries exactly one request and one response.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use crate::prepared::{self, Wire};
use crate::router;
use crate::store::App;

const MAX_LINE: u64 = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_BODY: usize = 64 * 1024;
/// The longest we wait for a client to send its request, or to accept our response.
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// Header names are case-insensitive.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// All cookies as (name, value) pairs: `Cookie: a=1; b=2`.
    pub fn cookies(&self) -> Vec<(&str, &str)> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("Cookie"))
            .flat_map(|(_, v)| v.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .collect()
    }

    /// One field of a form body such as `name=Ana&race=21`, URL-decoded.
    pub fn form_value(&self, name: &str) -> String {
        String::from_utf8_lossy(&self.body)
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| url_decode(k) == name)
            .map(|(_, v)| url_decode(v))
            .unwrap_or_default()
    }
}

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

enum ReqError {
    /// The client went away or stayed silent: nobody to answer.
    Closed,
    /// The client sent something invalid: answer with this status code.
    Bad(u16),
    Io(io::Error),
}

impl From<io::Error> for ReqError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::InvalidData => ReqError::Bad(400),
            // The client stayed silent longer than TIMEOUT: close quietly.
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => ReqError::Closed,
            _ => ReqError::Io(e),
        }
    }
}

/// One per worker thread: the application, and the worker's own pointer to the current set of
/// prepared responses.
pub struct Worker {
    app: Arc<App>,
    reader: prepared::Reader,
}

impl Worker {
    pub fn new(app: Arc<App>) -> Worker {
        let reader = prepared::Reader::new(&app.published);
        Worker { app, reader }
    }

    /// Serves one TCP connection: one request, one response, then close.
    ///
    /// There is no keep-alive on purpose. The page loads once, and after that a client only
    /// asks "anything new?" every now and then. An open connection would keep a worker busy
    /// between two such questions, doing nothing but waiting.
    pub fn serve(&mut self, stream: TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let mut reader = BufReader::new(&stream);

        let req = match read_request(&mut reader) {
            Ok(req) => req,
            Err(ReqError::Closed) => return Ok(()),
            Err(ReqError::Io(e)) => return Err(e),
            Err(ReqError::Bad(code)) => return write_dynamic(&stream, &Response::text(code, "bad request\n")),
        };
        // `set` borrows `self.reader`; `self.app` is a different field, so both can be used here.
        let set = self.reader.current(&self.app.published);
        match router::route(&req, &self.app, set) {
            // A prepared response is already the finished bytes: one write, no copy, no allocation.
            Reply::Prepared(wire) => (&stream).write_all(wire.bytes()),
            Reply::Dynamic(resp) => write_dynamic(&stream, &resp),
        }
        // `stream` goes out of scope here, which closes the connection.
    }
}

/// Reads one line, but never more than MAX_LINE bytes, however much the client sends.
fn read_line_limited(reader: &mut BufReader<&TcpStream>, line: &mut String) -> Result<(), ReqError> {
    line.clear();
    let n = reader.by_ref().take(MAX_LINE).read_line(line)?;
    if n == 0 {
        return Err(ReqError::Closed);
    }
    if !line.ends_with('\n') {
        return Err(ReqError::Bad(431));
    }
    Ok(())
}

fn read_request(reader: &mut BufReader<&TcpStream>) -> Result<Request, ReqError> {
    let mut line = String::new();

    // Request line: METHOD TARGET VERSION. We need the first two, without the `?query`.
    read_line_limited(reader, &mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().ok_or(ReqError::Bad(400))?.to_string();
    let target = parts.next().ok_or(ReqError::Bad(400))?;
    let path = target.split('?').next().unwrap_or("/").to_string();

    // Headers, up to the empty line.
    let mut headers = Vec::new();
    loop {
        read_line_limited(reader, &mut line)?;
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if headers.len() == MAX_HEADERS {
            return Err(ReqError::Bad(431));
        }
        let (k, v) = l.split_once(':').ok_or(ReqError::Bad(400))?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }

    let mut req = Request { method, path, headers, body: Vec::new() };

    // Body: exactly Content-Length bytes, but never more than MAX_BODY.
    let len: usize = match req.header("Content-Length") {
        Some(v) => v.parse().map_err(|_| ReqError::Bad(400))?,
        None => 0,
    };
    if len > MAX_BODY {
        return Err(ReqError::Bad(413));
    }
    req.body = vec![0; len];
    reader.read_exact(&mut req.body)?;
    Ok(req)
}

/// A response built for this request, assembled in one buffer by the same three functions that
/// build the prepared ones, and sent with a single `write_all`.
fn write_dynamic(mut stream: &TcpStream, resp: &Response) -> io::Result<()> {
    let body = resp.body.bytes();
    let mut out = Vec::with_capacity(256 + body.len());
    prepared::begin(&mut out, resp.status);
    // A 304 has no body, so it needs no type: the answer to "anything new?" should be as short
    // as possible. (`end` leaves out its length.)
    if resp.status != 304 {
        prepared::header(&mut out, "Content-Type", resp.content_type);
    }
    for (name, value) in &resp.headers {
        prepared::header(&mut out, name, value);
    }
    prepared::end(&mut out, resp.status, body);
    stream.write_all(&out)
}

/// `%C4%87` -> `ć`, `+` -> space.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(hi * 16 + lo);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::url_decode;

    #[test]
    fn decodes_form_values() {
        assert_eq!(url_decode("Ana+Petrovi%C4%87"), "Ana Petrović");
        assert_eq!(url_decode("100%"), "100%");
        assert_eq!(url_decode("%zz"), "%zz");
    }
}
