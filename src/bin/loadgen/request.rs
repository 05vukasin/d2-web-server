//! Request templates and the bytes that go on the wire.
//!
//! A request is: request line, `Host: <ADDR>`, the header profile, the extra headers of the
//! template, an empty line, the body. Every line ends with CR LF.

use std::net::SocketAddr;
use std::time::Duration;

use crate::exchange::{exchange, header_value};

/// The headers a current desktop browser sends with a `fetch()` to the same origin, one per line,
/// stored with LF endings. `build` appends CR LF to each line. About 350 bytes: the size and
/// number of headers is what the server's parser pays for, so the tool must send what a browser
/// sends, not a 60-byte minimum.
pub const BROWSER_HEADERS: &str = include_str!("browser_headers.txt");

/// Which headers go between `Host` and the template's own headers.
pub enum Headers {
    /// The lines of `browser_headers.txt`.
    Browser,
    /// No lines at all.
    Minimal,
}

pub struct Template {
    pub name: &'static str,
    pub method: &'static str,
    pub target: &'static str,
    /// For a conditional request: the name of the request whose `ETag` it sends back.
    pub base: Option<&'static str>,
    /// Form body; empty for a GET. A non-empty body gets `Content-Type` and `Content-Length`.
    pub body: &'static str,
}

pub const TEMPLATES: [Template; 6] = [
    Template { name: "page", method: "GET", target: "/", base: None, body: "" },
    Template { name: "page-304", method: "GET", target: "/", base: Some("page"), body: "" },
    Template { name: "state", method: "GET", target: "/api/state", base: None, body: "" },
    Template { name: "state-304", method: "GET", target: "/api/state", base: Some("state"), body: "" },
    Template {
        name: "register-full",
        method: "POST",
        target: "/api/register",
        base: None,
        body: "name=Ana+Petrovi%C4%87&jmbg=0101990715557&email=load%40example.rs&race=21&shirt=M",
    },
    Template { name: "not-found", method: "GET", target: "/nope", base: None, body: "" },
];

/// What `probe` sends when no `--request` is given. `register-full` is left out on purpose:
/// on a race that is not full it would create a registration.
pub const DEFAULT_PROBE: [&str; 5] = ["page", "page-304", "state", "state-304", "not-found"];

/// Used when a priming response has no `ETag` (for example the minimal reference server).
const FALLBACK_ETAG: &str = "\"0\"";

pub fn find(name: &str) -> Option<&'static Template> {
    // A reference to a constant is promoted to a `'static` one, so the result can outlive the call.
    let all: &'static [Template; 6] = &TEMPLATES;
    all.iter().find(|t| t.name == name)
}

/// Appends one header line and its CR LF.
fn line(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// Assembles the bytes of one request. `etag` is used only by templates that have a `base`.
pub fn build(t: &Template, addr: &str, headers: &Headers, etag: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(512 + t.body.len());
    line(&mut out, &format!("{} {} HTTP/1.1", t.method, t.target));
    line(&mut out, &format!("Host: {addr}"));
    if let Headers::Browser = headers {
        for h in BROWSER_HEADERS.lines() {
            line(&mut out, h);
        }
    }
    if t.base.is_some() {
        line(&mut out, &format!("If-None-Match: {}", etag.unwrap_or(FALLBACK_ETAG)));
    }
    if !t.body.is_empty() {
        line(&mut out, "Content-Type: application/x-www-form-urlencoded");
        line(&mut out, &format!("Content-Length: {}", t.body.len()));
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(t.body.as_bytes());
    out
}

/// Looks up the template `name` and returns the request bytes to send. For a conditional request
/// it first sends the base request once and learns the `ETag` from its answer ("priming").
/// The error string names the request and the failure.
pub fn prepare(name: &str, addr: &SocketAddr, headers: &Headers, timeout: Duration) -> Result<Vec<u8>, String> {
    let t = find(name).ok_or_else(|| format!("request={name} error=unknown"))?;
    let host = addr.to_string();
    let Some(base_name) = t.base else {
        return Ok(build(t, &host, headers, None));
    };
    // Every template with a base names an existing template (see TEMPLATES), but a typo in the
    // table must not panic, so report it like any other failure.
    let base = find(base_name).ok_or_else(|| format!("request={name} error=unknown"))?;
    let mut buf = Vec::new();
    let outcome = exchange(addr, &build(base, &host, headers, None), timeout, &mut buf)
        .map_err(|f| format!("request={name} error={}", f.name()))?;
    let head = &buf[..outcome.head_bytes];
    let etag = header_value(head, "etag").unwrap_or(FALLBACK_ETAG).to_string();
    Ok(build(t, &host, headers, Some(&etag)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "127.0.0.1:7878";

    #[test]
    fn browser_request_sizes() {
        let b = Headers::Browser;
        assert_eq!(build(find("state").unwrap(), HOST, &b, None).len(), 404);
        assert_eq!(build(find("page").unwrap(), HOST, &b, None).len(), 395);
        let etag = "\"0123456789abcdef\"";
        assert_eq!(build(find("state-304").unwrap(), HOST, &b, Some(etag)).len(), 439);
    }

    #[test]
    fn every_line_ends_with_crlf() {
        for t in TEMPLATES.iter() {
            for h in [Headers::Browser, Headers::Minimal] {
                let r = build(t, HOST, &h, Some("\"x\""));
                let head_len = r.len() - t.body.len();
                let head = &r[..head_len];
                assert!(head.ends_with(b"\r\n\r\n"), "{}", t.name);
                // Every LF in the head is preceded by a CR, and no CR stands alone.
                for (i, &c) in head.iter().enumerate() {
                    if c == b'\n' {
                        assert!(i > 0 && head[i - 1] == b'\r', "{}", t.name);
                    }
                    if c == b'\r' {
                        assert_eq!(head.get(i + 1), Some(&b'\n'), "{}", t.name);
                    }
                }
            }
        }
    }

    #[test]
    fn post_has_matching_content_length() {
        let t = find("register-full").unwrap();
        let r = build(t, HOST, &Headers::Browser, None);
        let end = r.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = &r[..end];
        let declared: usize = header_value(head, "content-length").unwrap().parse().unwrap();
        assert_eq!(declared, r.len() - end);
        assert_eq!(&r[end..], t.body.as_bytes());
    }
}
