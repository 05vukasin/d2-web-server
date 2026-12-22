//! `loadgen probe`: one exchange per named request, one line of exact byte counts each.
//!
//!   probe request=state-304 status=304 req_bytes=439 head_bytes=60 body_bytes=0 total_bytes=60 micros=212
//!   probe request=state-304 error=timeout
//!
//! Everything on a success line is deterministic except `micros`.

use std::net::SocketAddr;
use std::time::Duration;

use crate::exchange::exchange;
use crate::request::{prepare, Headers};

/// Sends every request in `names` once, in order, and prints one line each.
/// Returns true when every request succeeded; a failure does not stop the remaining ones.
pub fn run(addr: &SocketAddr, names: &[String], headers: &Headers, timeout: Duration) -> bool {
    let mut all_ok = true;
    let mut buf = Vec::new();
    for name in names {
        // `prepare` already formats its error as `request=<name> error=<kind>`.
        let request = match prepare(name, addr, headers, timeout) {
            Ok(r) => r,
            Err(e) => {
                println!("probe {e}");
                all_ok = false;
                continue;
            }
        };
        match exchange(addr, &request, timeout, &mut buf) {
            Ok(o) => println!(
                "probe request={name} status={} req_bytes={} head_bytes={} body_bytes={} total_bytes={} micros={}",
                o.status,
                request.len(),
                o.head_bytes,
                o.body_bytes,
                o.head_bytes + o.body_bytes,
                o.total.as_micros()
            ),
            Err(f) => {
                println!("probe request={name} error={}", f.name());
                all_ok = false;
            }
        }
    }
    all_ok
}
