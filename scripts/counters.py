#!/usr/bin/env python3
"""Deterministic counters of the server: bytes, packets, system calls, allocations and memory.

  python3 scripts/counters.py SERVER LOADGEN [--check FILE] [--no-alloc]

Normally run as `./scripts/dev.sh counters [--check docs/budgets.tsv] [--no-alloc]`, which builds
first. Prints a Markdown table, the non-zero system calls per request, and one machine-readable line
`counters key=value ...`. With --check it compares every counter with its ceiling in FILE, prints
one line per violation and exits with status 1 if there is any. --no-alloc skips the allocation
rows (they run the unit tests, which take the build lock).

None of these numbers depends on how busy the machine is, so running this is not benchmarking
(CLAUDE.md, rule 4). It prints no timings on purpose. Definitions: docs/COUNTERS.md.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import harness

ROOT = harness.ROOT

# How many exchanges one measurement covers. Every per-request number is the difference of two
# runs divided by the difference of their sizes, so whatever does not grow with the number of
# requests (start-up, shutdown, the load generator's priming exchanges) cancels out.
SMALL, LARGE = 1, 1001             # packets and /proc/PID/io, on one server
TRACE_SMALL, TRACE_LARGE = 200, 1200  # strace, one fresh server per run
HELD = 1000                        # connections held for the memory rows

# Filled in by the measurements; printed below the table.
notes = []


def server(args, full=True, wrapper=None):
    """A started server whose three races are full (or empty, with full=False)."""
    journal = harness.full_journal(args.server) if full else None
    return harness.Server(args.server, harness.new_data_dir(journal=journal), wrapper=wrapper).start()


def finish(srv):
    srv.stop()
    shutil.rmtree(srv.data_dir, ignore_errors=True)


def run(args, addr, scenario, n):
    """`loadgen run` with one connection and exactly n exchanges (plus its priming)."""
    return harness.loadgen(args.loadgen, "run", addr, "--scenario", scenario, "--conns", 1, "--requests", n)


# ---- Size of the program ------------------------------------------------------------------------

def binary_bytes(args):
    return Path(args.server).stat().st_size, f"size of {Path(args.server).name}"


def rust_lines_server(args):
    lines = sum(len(p.read_bytes().splitlines()) for p in sorted((ROOT / "src").glob("*.rs")))
    return lines, "lines of src/*.rs"


# ---- Bytes on the wire --------------------------------------------------------------------------

def probe(args):
    """`loadgen probe` of the page, the state and the unchanged state against a full server."""
    srv = server(args)
    try:
        p = subprocess.run([args.loadgen, "probe", srv.addr, "--request", "page", "--request", "state",
                            "--request", "state-304"], capture_output=True, text=True, timeout=60)
    finally:
        finish(srv)
    found = {}
    for line in p.stdout.splitlines():
        fields = dict(w.split("=", 1) for w in line.split()[1:] if "=" in w)
        if "error" not in fields:
            found[fields["request"]] = fields
    if len(found) != 3:
        raise RuntimeError(f"loadgen probe failed: {p.stdout}{p.stderr}")
    return found


def byte_rows(args):
    found = probe(args)
    how, full = "loadgen probe", "loadgen probe, all places taken"
    return [
        ("page_head_bytes", int(found["page"]["head_bytes"]), how),
        ("page_body_bytes", int(found["page"]["body_bytes"]), how),
        ("state_head_bytes", int(found["state"]["head_bytes"]), full),
        ("state_body_bytes", int(found["state"]["body_bytes"]), full),
        ("state_304_bytes", int(found["state-304"]["total_bytes"]), how),
        ("req_bytes_state_304", int(found["state-304"]["req_bytes"]), "loadgen probe, browser headers"),
    ]


# ---- Packets on loopback ------------------------------------------------------------------------

def lo_delta(args, addr, scenario, n):
    """Loopback (packets, bytes) during one run. Other programs use loopback too, so first wait
    until the counters stand still for half a second (at most three tries)."""
    for _ in range(3):
        a = harness.lo_counters()
        time.sleep(0.5)
        if harness.lo_counters() == a:
            break
        time.sleep(1)
    before = harness.lo_counters()
    run(args, addr, scenario, n)
    after = harness.lo_counters()
    return after[0] - before[0], after[1] - before[1]


def lo_per_exchange(args, srv, scenario):
    """Smallest of three measurements of each run size: foreign traffic only ever adds."""
    small = min(lo_delta(args, srv.addr, scenario, SMALL) for _ in range(3))
    large = min(lo_delta(args, srv.addr, scenario, LARGE) for _ in range(3))
    n = LARGE - SMALL
    return (large[0] - small[0]) / n, (large[1] - small[1]) / n


def packet_rows(args):
    srv = server(args)
    try:
        p304, b304 = lo_per_exchange(args, srv, "state-304")
        ppage, bpage = lo_per_exchange(args, srv, "page")
    finally:
        finish(srv)
    how = f"loopback counters, {LARGE - SMALL} sequential exchanges"
    return [
        ("packets_state_304", f"{p304:.2f}", how),
        ("ip_bytes_state_304", f"{b304:.1f}", "loopback counters, includes TCP/IP headers, both directions"),
        ("packets_page", f"{ppage:.2f}", "as above; loopback has a 64 KB MTU, see docs/COUNTERS.md"),
        ("ip_bytes_page", f"{bpage:.1f}", "as above"),
    ]


# ---- System calls -------------------------------------------------------------------------------

def strace_counts(path):
    """{name: calls} from the summary of `strace -c`; 'total' is the last line."""
    counts = {}
    for line in Path(path).read_text().splitlines():
        words = line.split()
        # A data line: % time, seconds, usecs/call, calls, [errors], name. Calls is the fourth.
        if len(words) >= 5 and words[3].isdigit():
            counts[words[-1]] = int(words[3])
    return counts


def traced(args, scenario, n):
    out = Path(tempfile.mkdtemp(prefix="marathon-strace-")) / "summary"
    srv = server(args, wrapper=["strace", "-f", "-c", "-o", str(out)])
    try:
        run(args, srv.addr, scenario, n)
    finally:
        # strace writes its summary only when the traced program has ended.
        finish(srv)
    counts = strace_counts(out)
    shutil.rmtree(out.parent, ignore_errors=True)
    return counts


def syscall_rows(args):
    names = [("syscalls_state_304", "state-304"), ("syscalls_page", "page")]
    if shutil.which("strace") is None:
        return [(key, None, "strace is not installed") for key, _ in names]
    rows = []
    n = TRACE_LARGE - TRACE_SMALL
    for key, scenario in names:
        small, large = traced(args, scenario, TRACE_SMALL), traced(args, scenario, TRACE_LARGE)
        rows.append((key, f"{(large.get('total', 0) - small.get('total', 0)) / n:.1f}",
                     "strace -f -c, difference of two runs"))
        diff = {k: (large.get(k, 0) - small.get(k, 0)) / n for k in large.keys() | small.keys() if k != "total"}
        per_call = ", ".join(f"{k} {v:.1f}" for k, v in sorted(diff.items()) if round(v, 1) != 0)
        notes.append(f"System calls per request, {scenario}: {per_call}")
    return rows


def rw_syscall_rows(args):
    """The fallback that needs no tool: read-like and write-like calls counted in /proc/PID/io."""
    srv = server(args)
    try:
        def delta(n):
            before = harness.proc_io(srv.pid)
            run(args, srv.addr, "state-304", n)
            after = harness.proc_io(srv.pid)
            return (after["syscr"] + after["syscw"]) - (before["syscr"] + before["syscw"])
        small, large = delta(SMALL), delta(LARGE)
    finally:
        finish(srv)
    return [("rw_syscalls_state_304", f"{(large - small) / (LARGE - SMALL):.1f}",
             "/proc/PID/io, read and write calls only; recv and send are not counted")]


# ---- Allocations --------------------------------------------------------------------------------

def alloc_rows(args):
    keys = [("allocs_state_304", "state-304"), ("allocs_page_200", "page-200")]
    if args.no_alloc:
        return []
    # dev.sh takes the build lock by itself; this script must not hold it (it would wait for ever).
    # COUNTERS_TEST=test-static (set by `dev.sh counters-static`) runs them built for musl.
    command = os.environ.get("COUNTERS_TEST", "test")
    p = subprocess.run([str(ROOT / "scripts" / "dev.sh"), command, "alloc_", "--", "--nocapture", "--test-threads=1"],
                       capture_output=True, text=True, cwd=ROOT)
    found = dict(re.findall(r"^alloc request=(\S+) allocs=(\d+)", p.stdout, re.M))
    if p.returncode != 0:
        return [(key, None, "the alloc_ unit tests failed") for key, _ in keys]
    return [(key, int(found[name]) if name in found else None, "unit tests alloc_*") for key, name in keys]


# ---- Memory and threads -------------------------------------------------------------------------

def idle_rows(args):
    srv = server(args)
    try:
        # `start` connected once; the server has accepted its first connection.
        time.sleep(0.5)
        status = harness.proc_status(srv.pid)
    finally:
        finish(srv)
    return [
        ("threads", status["Threads"], "/proc/PID/status"),
        ("rss_idle_kb", status["VmRSS"], "VmRSS after start"),
        ("rss_anon_idle_kb", status["RssAnon"], "RssAnon after start"),
    ]


def held(args, partial):
    """(anonymous bytes, descriptors) per connection while HELD connections are open."""
    srv = server(args)
    try:
        anon, fds = harness.proc_status(srv.pid)["RssAnon"], harness.fd_count(srv.pid)
        command = [args.loadgen, "hold", srv.addr, "--conns", str(HELD), "--seconds", "2"]
        hold = subprocess.Popen(command + (["--partial"] if partial else []), stdout=subprocess.PIPE, text=True)
        ready = hold.stdout.readline()
        if not ready.startswith("hold ready") or "failed=0" not in ready:
            hold.kill()
            hold.wait()
            raise RuntimeError(f"loadgen hold: {ready.strip()}")
        # The server closes a silent connection 5 to 6 seconds after accept (DEADLINE_SECS): read soon.
        time.sleep(0.3)
        anon2, fds2 = harness.proc_status(srv.pid)["RssAnon"], harness.fd_count(srv.pid)
        hold.communicate(timeout=30)
    finally:
        finish(srv)
    return (anon2 - anon) * 1024 / HELD, (fds2 - fds) / HELD


def conn_rows(args):
    anon, fds = held(args, partial=False)
    anon_half, _ = held(args, partial=True)
    return [
        ("anon_bytes_per_open_conn", round(anon), f"{HELD} idle connections, RssAnon"),
        ("anon_bytes_per_half_request", round(anon_half), f"{HELD} connections that sent half a request"),
        ("fds_per_open_conn", f"{fds:.2f}", "entries in /proc/PID/fd"),
    ]


# ---- Budgets ------------------------------------------------------------------------------------

def check_budgets(path, values):
    """One line per counter above its ceiling; a counter that is `na` never fails."""
    violations = 0
    for line in Path(path).read_text().splitlines()[1:]:
        if not line.strip():
            continue
        key, ceiling = line.split("\t")[:2]
        if key not in values:
            print(f"budget {key}: no such counter")
            violations += 1
        elif values[key] is not None and float(values[key]) > float(ceiling):
            print(f"budget {key}: {values[key]} is over the ceiling of {ceiling}")
            violations += 1
    return violations


class Args:
    pass


def main():
    words = sys.argv[1:]
    args = Args()
    args.no_alloc = "--no-alloc" in words
    words = [w for w in words if w != "--no-alloc"]
    args.check = None
    if "--check" in words:
        i = words.index("--check")
        if i + 1 >= len(words):
            sys.exit(__doc__)
        args.check = words[i + 1]
        del words[i:i + 2]
    if len(words) != 2:
        sys.exit(__doc__)
    args.server, args.loadgen = words
    harness.raise_open_files()

    rows = [("binary_bytes", *binary_bytes(args)), ("rust_lines_server", *rust_lines_server(args))]
    for group in (byte_rows, packet_rows, syscall_rows, rw_syscall_rows, alloc_rows, idle_rows, conn_rows):
        rows += group(args)

    print("| Counter | Value | How |")
    print("|---|---|---|")
    for key, value, how in rows:
        print(f"| {key} | {'na' if value is None else value} | {how} |")
    print()
    for note in notes:
        print(note)
    print("counters " + " ".join(f"{k}={'na' if v is None else v}" for k, v, _ in rows))
    sys.stdout.flush()

    if args.check:
        if check_budgets(args.check, {k: v for k, v, _ in rows}):
            sys.exit(1)


if __name__ == "__main__":
    main()
