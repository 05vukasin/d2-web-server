//! HTTP/1.1 answers: which bytes answer one parsed request, a prepared response or one built for
//! it. Reading the request and writing the answer are the event loop's (src/event_loop.rs); one
//! connection carries exactly one request and one response.
//! The request path, the limits and the statuses: `docs/HTTP.md`.

use crate::prepared::{self, Set, Wire};
use crate::request::{Method, Request};
use crate::router;
use crate::store::App;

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
/// can call it on its own thread without ever waiting for a disk or a lock.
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
