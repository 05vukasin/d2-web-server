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
    use crate::store::App;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::Arc;

    /// The most allocations one request of each kind may make.
    /// Lower a budget in the pull request that removes allocations.
    /// Raising one needs a sentence in the pull request saying what was bought with it.
    const BUDGET_STATE_304: u64 = 0;
    const BUDGET_STATE_200: u64 = 0;
    const BUDGET_PAGE_200: u64 = 0;
    const BUDGET_PAGE_304: u64 = 0;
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

    /// Serves one request on this thread and returns the response bytes together with the
    /// allocations and bytes this thread asked for while serving it.
    ///
    /// The window covers only the call that serves the connection: the client thread, the
    /// accept and everything before and after are outside it. This is the one place that calls
    /// the server; when the way a connection is served changes, only this function changes.
    fn serve_once(app: &Arc<App>, request: Vec<u8>) -> (Vec<u8>, u64, u64) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap(); // a free port on loopback
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(&request).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            response
        });
        let (stream, peer) = listener.accept().unwrap();
        // A worker thread makes its `Worker` once, before its first connection.
        let mut worker = http::Worker::new(Arc::clone(app));

        // Nothing between these two snapshots may allocate except the server itself.
        let before = snapshot();
        let served = worker.serve(stream, peer);
        let after = snapshot();

        served.unwrap();
        let response = client.join().unwrap();
        (response, after.0 - before.0, after.1 - before.1)
    }

    /// Serves the same request twice and returns the second measurement: the first use of some
    /// standard-library facilities allocates once per process or per thread, and that must not
    /// make the count depend on which test ran first.
    fn measure(app: &Arc<App>, request: &[u8]) -> (Vec<u8>, u64, u64) {
        serve_once(app, request.to_vec());
        serve_once(app, request.to_vec())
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
        let (first, _, _) = serve_once(&app, request("GET /api/state HTTP/1.1", &[], ""));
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
        let (first, _, _) = serve_once(&app, request("GET / HTTP/1.1", &[], ""));
        let if_none_match = format!("If-None-Match: {}", etag(&first));
        let req = request("GET / HTTP/1.1", &[&if_none_match], "");
        let (response, allocs, bytes) = measure(&app, &req);
        report("page-304", &response, allocs, bytes, 304, BUDGET_PAGE_304);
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
