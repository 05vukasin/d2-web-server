//! `loadgen`: the load generator of this project, standard library only.
//!
//! It is a separate binary of the same crate and deliberately shares no code with the server:
//! a load generator that used the server's parser would share its mistakes.
//! See `docs/LOADGEN.md` for what it measures and why.
//!
//! Reading order:
//! 1. `main.rs`     (this file) the command line and the dispatch to a sub-command
//! 2. `request.rs`  request templates, the header profiles, learning an ETag ("priming")
//! 3. `exchange.rs` one exchange: connect, send, read until close, check, classify failures
//! 4. `hist.rs`     the fixed-size latency histogram used by the load modes
//! 5. `probe.rs`    the `probe` sub-command: one exchange per request, exact byte counts

// Parts of these two (the histogram, failure counters, connect time) are used only by the load
// modes that a later task adds; until then the compiler would call them dead code.
#[allow(dead_code)]
mod exchange;
#[allow(dead_code)]
mod hist;
mod probe;
mod request;

use std::net::SocketAddr;
use std::process::exit;
use std::time::Duration;

use request::Headers;

const USAGE: &str = "\
usage:
  loadgen probe ADDR [--request NAME]... [--headers browser|minimal] [--timeout MS]

  ADDR     IP:PORT, for example 127.0.0.1:7878 (no host names)
  NAME     page, page-304, state, state-304, register-full, not-found
           (default: page page-304 state state-304 not-found)
";

/// Prints the usage text to standard error and exits with status 2 (bad command line).
fn usage() -> ! {
    eprint!("{USAGE}");
    exit(2);
}

/// Finds `--name value`, removes both words from `args` and returns the value.
/// A `--name` without a value is a bad command line.
fn option(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    if i + 1 >= args.len() {
        usage();
    }
    let value = args.remove(i + 1);
    args.remove(i);
    Some(value)
}

/// Like `option`, for an option that may be given several times; values keep their order.
fn options(args: &mut Vec<String>, name: &str) -> Vec<String> {
    let mut values = Vec::new();
    while let Some(v) = option(args, name) {
        values.push(v);
    }
    values
}

/// `IP:PORT` only. `SocketAddr::from_str` does no name resolution, which is what we want.
fn address(text: &str) -> SocketAddr {
    text.parse().unwrap_or_else(|_| usage())
}

fn main() {
    // Skip the program name; what is left is the sub-command and its arguments.
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let command = args.remove(0);
    match command.as_str() {
        "probe" => {
            let names = options(&mut args, "--request");
            let headers = match option(&mut args, "--headers").as_deref() {
                None | Some("browser") => Headers::Browser,
                Some("minimal") => Headers::Minimal,
                Some(_) => usage(),
            };
            let timeout = match option(&mut args, "--timeout") {
                None => 5000,
                Some(ms) => ms.parse::<u64>().unwrap_or_else(|_| usage()),
            };
            // Exactly one word must be left: the address. Anything else is an unknown argument.
            if args.len() != 1 {
                usage();
            }
            let addr = address(&args[0]);
            let names = if names.is_empty() {
                request::DEFAULT_PROBE.iter().map(|n| n.to_string()).collect()
            } else {
                names
            };
            for n in &names {
                if request::find(n).is_none() {
                    usage();
                }
            }
            let ok = probe::run(&addr, &names, &headers, Duration::from_millis(timeout));
            exit(if ok { 0 } else { 1 });
        }
        // Later tasks add `run`, `limits`, `kernel`, `hold` and `floor` here.
        _ => usage(),
    }
}
