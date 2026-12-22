//! Counts heap allocations per thread. Compiled into the test build only.
//!
//! In the test build every allocation of the program goes through `Counting`, which is the
//! system allocator with two counters in front. The counters are kept per thread, so a test can
//! measure exactly what one thread did between two calls to `snapshot`, even while the test
//! harness runs other tests on other threads. The release binary does not contain this module.
//! What is counted and how the budgets are kept: `docs/COUNTERS.md`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

pub struct Counting;

thread_local! {
    // `const` initialisers and no destructor: reading these never allocates,
    // which matters because we are inside the allocator.
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

fn count(size: usize) {
    // try_with: while a thread is being torn down its thread-locals may be gone; then we do not count.
    let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
    let _ = BYTES.try_with(|c| c.set(c.get() + size as u64));
}

// SAFETY: every method forwards its arguments unchanged to the system allocator, which upholds
// the `GlobalAlloc` contract; counting touches only two thread-local integers and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size); // growing a Vec or a String is a visit to the allocator too
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// (allocations, bytes) made by the calling thread so far.
pub fn snapshot() -> (u64, u64) {
    (ALLOCS.with(Cell::get), BYTES.with(Cell::get))
}

#[cfg(test)]
mod tests {
    use super::snapshot;
    use crate::http;
    use crate::prepared::Reader;
    use crate::request::{self, Parsed};
    use crate::store::App;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// The most allocations one request of each kind may make.
    /// Lower a budget in the pull request that removes allocations.
    /// Raising one needs a sentence in the pull request saying what was bought with it.
    const BUDGET_STATE_304: u64 = 0;
    const BUDGET_STATE_200: u64 = 0;
    const BUDGET_STATE_HEAD: u64 = 0;
    const BUDGET_PAGE_200: u64 = 0;
    const BUDGET_PAGE_304: u64 = 0;
    const BUDGET_STATE_SINCE_CURRENT: u64 = 0;
    const BUDGET_REGISTER_REJECTED: u64 = 42;

    /// The header lines a real browser sends (the `browser` profile of the load generator).
    const BROWSER_HEADERS: &str = include_str!("bin/loadgen/browser_headers.txt");

    /// Request line, `Host`, the browser headers, `extra` header lines, an empty line, the body.
    /// Every line ends with CR LF, as on the wire.
    fn request(request_line: &str, extra: &[&str], body: &str) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(request_line);
        out.push_str("\r\nHost: 127.0.0.1:7878\r\n");
        for line in BROWSER_HEADERS.lines().chain(extra.iter().copied()) {
            out.push_str(line);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        out.push_str(body);
        out.into_bytes()
    }

    /// Answers one request on this thread, the way a worker does once the bytes are in its
    /// buffer, and returns the response bytes together with the allocations and bytes this
    /// thread asked for while answering.
    ///
    /// No socket: the window covers `request::parse` and `http::answer_prepared`, or
    /// `http::answer_dynamic` when there is no prepared answer, and nothing else. Reading and
    /// writing a socket does not allocate; what it costs is counted in system calls, not here.
    /// The worker's own state (its pointer to the prepared set, its output buffer) is made
    /// before the window, as a worker makes it once before its first connection.
    fn answer_once(app: &App, bytes: &[u8]) -> (Vec<u8>, u64, u64) {
        let mut reader = Reader::new(&app.published);
        let mut out = Vec::with_capacity(4 * 1024); // the worker's output buffer, made once
        let set = reader.current(&app.published);

        // Nothing between these two snapshots may allocate except the server itself.
        let before = snapshot();
        let hot = match request::parse(bytes) {
            Parsed::Complete(req) => match http::answer_prepared(&req, set) {
                Some(hot) => Some(hot),
                None => {
                    http::answer_dynamic(&req, app, set, &mut out);
                    None
                }
            },
            other => panic!("the test request does not parse: {:?}", other),
        };
        let after = snapshot();

        let response = match hot {
            Some(hot) => hot.bytes().to_vec(),
            None => out,
        };
        (response, after.0 - before.0, after.1 - before.1)
    }

    /// Answers the same request twice and returns the second measurement: the first use of some
    /// standard-library facilities allocates once per process or per thread, and that must not
    /// make the count depend on which test ran first.
    fn measure(app: &App, request: &[u8]) -> (Vec<u8>, u64, u64) {
        answer_once(app, request);
        answer_once(app, request)
    }

    /// An empty data folder of its own for each test; `Citizens::open` accepts one without files.
    fn open_app(name: &str) -> (Arc<App>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("d2-alloc-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        crate::crypto::init().unwrap(); // a new journal's id is random; every Linux has /dev/urandom
        let app = App::open(dir.to_str().unwrap()).unwrap(); // temp_dir is valid UTF-8 here
        (Arc::new(app), dir)
    }

    fn status(response: &[u8]) -> u16 {
        let text = String::from_utf8_lossy(response);
        text.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    fn etag(response: &[u8]) -> String {
        let text = String::from_utf8_lossy(response);
        text.lines()
            .find_map(|l| l.strip_prefix("ETag: "))
            .expect("the response has an ETag")
            .trim()
            .to_string()
    }

    /// Prints the line, then checks the status and the budget.
    fn report(name: &str, response: &[u8], allocs: u64, bytes: u64, want_status: u16, budget: u64) {
        println!("alloc request={} allocs={} bytes={}", name, allocs, bytes);
        assert_eq!(status(response), want_status, "status of {}", name);
        assert!(allocs <= budget, "{}: {} allocations, over the budget of {}", name, allocs, budget);
    }

    #[test]
    fn alloc_state_304() {
        let (app, dir) = open_app("state-304");
        let (first, _, _) = answer_once(&app, &request("GET /api/state HTTP/1.1", &[], ""));
        let if_none_match = format!("If-None-Match: {}", etag(&first));
        let req = request("GET /api/state HTTP/1.1", &[&if_none_match], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("state-304", &response, allocs, bytes, 304, BUDGET_STATE_304);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn alloc_state_200() {
        let (app, dir) = open_app("state-200");
        let req = request("GET /api/state HTTP/1.1", &[], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("state-200", &response, allocs, bytes, 200, BUDGET_STATE_200);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn alloc_state_head() {
        let (app, dir) = open_app("state-head");
        let (get, _, _) = answer_once(&app, &request("GET /api/state HTTP/1.1", &[], ""));
        let req = request("HEAD /api/state HTTP/1.1", &[], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("state-head", &response, allocs, bytes, 200, BUDGET_STATE_HEAD);
        // The head of the GET answer, byte for byte, and nothing after it.
        assert!(response.ends_with(b"\r\n\r\n") && get.starts_with(&response), "HEAD is the head of GET");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn alloc_page_200() {
        let (app, dir) = open_app("page-200");
        let req = request("GET / HTTP/1.1", &[], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("page-200", &response, allocs, bytes, 200, BUDGET_PAGE_200);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn alloc_page_304() {
        let (app, dir) = open_app("page-304");
        let (first, _, _) = answer_once(&app, &request("GET / HTTP/1.1", &[], ""));
        let if_none_match = format!("If-None-Match: {}", etag(&first));
        let req = request("GET / HTTP/1.1", &[&if_none_match], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("page-304", &response, allocs, bytes, 304, BUDGET_PAGE_304);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `GET /s/<current>`, "anything new?" when nothing is: the prepared 204. A new server is at
    /// version 0.
    #[test]
    fn alloc_state_since_current() {
        let (app, dir) = open_app("state-since-current");
        let req = request("GET /s/0 HTTP/1.1", &[], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("state-since-current", &response, allocs, bytes, 204, BUDGET_STATE_SINCE_CURRENT);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn alloc_register_rejected() {
        let (app, dir) = open_app("register-rejected");
        // 0101990715558: a valid date, but the control digit should be 7.
        let body = "name=Ana&jmbg=0101990715558&email=a&race=21&shirt=M";
        let content_length = format!("Content-Length: {}", body.len());
        let extra = ["Content-Type: application/x-www-form-urlencoded", content_length.as_str()];
        let req = request("POST /api/register HTTP/1.1", &extra, body);
        let (response, allocs, bytes) = measure(&app, &req);
        report("register-rejected", &response, allocs, bytes, 400, BUDGET_REGISTER_REJECTED);
        let _ = std::fs::remove_dir_all(dir);
    }
}
