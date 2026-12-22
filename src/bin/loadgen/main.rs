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
//! 6. `run.rs`      the `run` sub-command: closed-loop and open-loop load, one result line
//! 7. `limits.rs`   the `limits` and `kernel` sub-commands: operating-system limits and counters
//! 8. `hold.rs`     the `hold` sub-command: keep many connections open while memory is read

// Parts of these two (the histogram, failure counters, connect time) are used only by the load
// modes that a later task adds; until then the compiler would call them dead code.
#[allow(dead_code)]
mod exchange;
#[allow(dead_code)]
mod hist;
mod hold;
mod limits;
mod probe;
mod request;
mod run;

use std::net::SocketAddr;
use std::process::exit;
use std::time::Duration;

use exchange::exchange;
use request::Headers;
use run::{Limit, Mode, Plan, Prepared};

const USAGE: &str = "\
usage:
  loadgen probe ADDR [--request NAME]... [--headers browser|minimal] [--timeout MS]
  loadgen run ADDR --scenario NAME|mix (--conns C | --rate R [--workers W])
              [--warmup SECONDS] (--duration SECONDS | --requests N)
              [--headers browser|minimal] [--timeout MS]
  loadgen hold ADDR --conns N --seconds SECONDS [--partial]

  ADDR     IP:PORT, for example 127.0.0.1:7878 (no host names)
  NAME     page, page-304, state, state-304, register-full, not-found
           (default for probe: page page-304 state state-304 not-found)
  mix      5 % page, 4 % state, 1 % register-full, 90 % state-304
  C        closed loop: 1 to 4096 connections, each waits for its answer
  R        open loop: 1 to 1000000 requests per second on a fixed schedule;
           W workers, 1 to 8192 (default 256)
  SECONDS  may have decimals; --warmup defaults to 2, --duration to 10
  N        run: exactly N exchanges, no warm-up (closed loop only);
           hold: N connections, 1 to 1000000, opened one after another and kept
  --partial  hold: each connection sends half a request head and stops
  loadgen limits [--conns N] [--rate R]
  loadgen kernel

  limits   checks the operating system's limits for N connections in flight
           (default 256) at R requests per second (default 0: not given);
           exits with 1 if any limit fails
  kernel   prints the kernel's TCP counters once, as absolute values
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

/// The value of `--name` parsed as a whole number in `low..=high`; `None` when not given.
fn number(args: &mut Vec<String>, name: &str, low: u64, high: u64) -> Option<u64> {
    let text = option(args, name)?;
    match text.parse::<u64>() {
        Ok(n) if (low..=high).contains(&n) => Some(n),
        _ => usage(),
    }
}

/// The value of `--name` as a number of seconds, decimals allowed, never negative.
fn seconds(args: &mut Vec<String>, name: &str) -> Option<Duration> {
    let text = option(args, name)?;
    let secs = text.parse::<f64>().unwrap_or_else(|_| usage());
    Some(Duration::try_from_secs_f64(secs).unwrap_or_else(|_| usage()))
}

/// `loadgen run`: parse and check the options, prime every request kind, run, print one line.
fn run_command(mut args: Vec<String>) -> ! {
    let scenario = option(&mut args, "--scenario").unwrap_or_else(|| usage());
    let conns = number(&mut args, "--conns", 1, 4096);
    let rate = number(&mut args, "--rate", 1, 1_000_000);
    let workers = number(&mut args, "--workers", 1, 8192);
    let warmup = seconds(&mut args, "--warmup");
    let duration = seconds(&mut args, "--duration");
    let count = number(&mut args, "--requests", 1, u64::MAX);
    let headers_name = option(&mut args, "--headers").unwrap_or_else(|| "browser".to_string());
    let headers = match headers_name.as_str() {
        "browser" => Headers::Browser,
        "minimal" => Headers::Minimal,
        _ => usage(),
    };
    let timeout = match option(&mut args, "--timeout") {
        None => 5000,
        Some(ms) => ms.parse::<u64>().unwrap_or_else(|_| usage()),
    };
    let timeout = Duration::from_millis(timeout);
    // Exactly one word must be left: the address.
    if args.len() != 1 {
        usage();
    }
    let addr = address(&args[0]);

    // Exactly one of --conns and --rate; --workers only with --rate.
    let mode = match (conns, rate, workers) {
        (Some(c), None, None) => Mode::Closed { conns: c as usize },
        (None, Some(r), w) => Mode::Open { rate: r, workers: w.unwrap_or(256) as usize },
        _ => usage(),
    };
    // --requests only in closed loop, never with --duration or --warmup (a counted run has no
    // warm-up, so that its counters cover exactly N exchanges).
    let (warmup, limit) = match (count, duration, warmup, &mode) {
        (Some(n), None, None, Mode::Closed { .. }) => (Duration::ZERO, Limit::Count(n)),
        (None, d, w, _) => {
            let d = d.unwrap_or(Duration::from_secs(10));
            if d.is_zero() {
                usage();
            }
            (w.unwrap_or(Duration::from_secs(2)), Limit::Time(d))
        }
        _ => usage(),
    };

    // The request kinds of the scenario and which one each exchange sends.
    let (names, slots): (Vec<&'static str>, Vec<usize>) = if scenario == "mix" {
        (run::MIX.to_vec(), run::mix_slots())
    } else {
        match request::find(&scenario) {
            Some(t) => (vec![t.name], vec![0]),
            None => usage(),
        }
    };

    // Priming: prepare each kind and send it once. The status of that answer is what the whole
    // run expects from this kind; a run measures a steady state, so whatever came first must stay.
    let mut primed = 0;
    let mut buf = Vec::new();
    let mut requests = Vec::with_capacity(names.len());
    for name in names {
        let bytes = match request::prepare(name, &addr, &headers, timeout) {
            Ok(b) => b,
            Err(e) => {
                // `prepare` says `request=<name> error=<failure>`; take the failure from it.
                let failure = e.rsplit_once("error=").map_or("other", |(_, f)| f);
                println!("run error={failure} request={name}");
                exit(1);
            }
        };
        // A conditional request was prepared by sending its base request once.
        if request::find(name).is_some_and(|t| t.base.is_some()) {
            primed += 1;
        }
        primed += 1;
        let expected = match exchange(&addr, &bytes, timeout, &mut buf) {
            Ok(o) => o.status,
            Err(f) => {
                println!("run error={} request={name}", f.name());
                exit(1);
            }
        };
        requests.push(Prepared { name, bytes, expected });
    }

    let plan = Plan { addr, requests, slots, mode, warmup, limit, timeout };
    let (mut totals, measured, dropped, kernel) = run::run(&plan);
    totals.issued += primed;
    println!("{}", run::format_line(&scenario, &headers_name, &plan, &totals, measured, dropped, &kernel));
    exit(if totals.ok > 0 { 0 } else { 1 });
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
        "run" => run_command(args),
        "limits" => {
            // The bounds keep `2 * N`, `N + 64` and `R * 60` far from overflowing.
            let conns = number(&mut args, "--conns", 1, 1 << 40).unwrap_or(256);
            let rate = number(&mut args, "--rate", 0, 1 << 40).unwrap_or(0);
            if !args.is_empty() {
                usage();
            }
            exit(if limits::report(conns, rate) { 0 } else { 1 });
        }
        "kernel" => {
            if !args.is_empty() {
                usage();
            }
            println!("{}", limits::Kernel::read().absolute_line());
            exit(0);
        }
        "hold" => {
            let partial = match args.iter().position(|a| a == "--partial") {
                Some(i) => {
                    args.remove(i);
                    true
                }
                None => false,
            };
            let conns = number(&mut args, "--conns", 1, 1_000_000).unwrap_or_else(|| usage());
            let hold = seconds(&mut args, "--seconds").unwrap_or_else(|| usage());
            if args.len() != 1 {
                usage();
            }
            let addr = address(&args[0]);
            let ok = hold::run(&addr, conns as usize, hold, partial);
            exit(if ok { 0 } else { 1 });
        }
        // Later tasks add `floor` here.
        _ => usage(),
    }
}
