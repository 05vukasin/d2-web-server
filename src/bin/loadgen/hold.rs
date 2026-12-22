//! `loadgen hold`: open many connections and keep them open for a while.
//!
//!   hold ready conns=1000 failed=0
//!   hold done
//!
//! It measures nothing itself. While the connections are held, `scripts/counters.py` reads the
//! server's memory and descriptors in `/proc`, so the difference is what one open connection costs
//! the server. With `--partial` every connection first sends the start of a request that never
//! ends, so the server has begun reading it: the state a slow or hostile client leaves behind.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// The beginning of a request: a request line and one header, but not the empty line that would
/// end the head. A server that waits for the rest keeps whatever it has read so far.
const PARTIAL: &[u8] = b"GET /api/state HTTP/1.1\r\nHost: x\r\n";

/// Opens `conns` connections one after another, keeps them for `hold`, then closes them all.
/// Returns true when every connection was opened (and, with `partial`, written to).
pub fn run(addr: &SocketAddr, conns: usize, hold: Duration, partial: bool) -> bool {
    let mut open: Vec<TcpStream> = Vec::with_capacity(conns);
    let mut failed = 0;
    for _ in 0..conns {
        // One at a time: the point is the number of connections at the end, not how fast they
        // arrive, and a burst could overflow the server's accept queue and count as failures.
        match TcpStream::connect(addr) {
            Ok(mut stream) => {
                if partial && stream.write_all(PARTIAL).is_err() {
                    failed += 1;
                    continue;
                }
                open.push(stream);
            }
            Err(_) => failed += 1,
        }
    }
    println!("hold ready conns={} failed={}", open.len(), failed);
    // The caller waits for this line before it measures; without a flush it could sit in the
    // buffer until the program ends, because standard output to a pipe is not flushed per line.
    let _ = std::io::stdout().flush();
    std::thread::sleep(hold);
    // Dropping a TcpStream closes it.
    drop(open);
    println!("hold done");
    failed == 0
}
