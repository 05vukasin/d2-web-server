#!/usr/bin/env python3
"""Where the CPU time of one request goes: the server next to the kernel floor (docs/PROFILING.md).

  python3 scripts/profile.py SERVER FLOOR LOADGEN [--prof SERVER_PROF] [--reps N] [--smoke]
  python3 scripts/profile.py selftest
  flock ~/.cache/d2-web-server/heavy.lock python3 scripts/profile.py syscall [--reps N]

Run it through `./scripts/dev.sh profile [--reps N] [--smoke]`, which builds everything and holds
the machine-wide lock for the whole run: the load runs here are short, but they are load, and two
of them at once would measure each other.

For the real server and for `floor` (src/bin/floor.rs, accept, read, write, close) it prints:

  1. system calls per request (`strace -f -c`, difference of two sequential runs);
  2. user-space instructions and cycles per request
     (`perf stat`, difference of two sequential runs; only what an unprivileged user may count);
  3. CPU time per request by thread and by user/kernel under two loads, from /proc, with the
     spread over N repetitions, and what the server's core did meanwhile (/proc/stat);
  4. the memory map of each process after the load (/proc/PID/smaps), grouped;
  5. with --prof, the user-space functions of the server under load (`perf record`, cycles:u).

The server runs on one core (SERVER_CPU), its SMT sibling is left out, and the load generator runs
on the other cores. Every number is a cost per request, not a throughput claim; the `rps` column
says only how hard the load was. Nothing here changes a system setting.

`syscall` is a separate, short measurement for the io_uring question (docs/EVENT_LOOP.md, "Would
io_uring make this faster?"): the cost of one crossing into the kernel and back for a system call
that does no work, `getppid` and `getpgid` in a loop (`perf bench syscall`), on the server's core,
with the spread over N repetitions and the CPU's speculative-execution mitigations, which set most
of that cost. It builds nothing and needs only `perf`; take the machine-wide lock yourself, as the
line above does, so no build or load runs on the laptop meanwhile.
"""
import os
import re
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import harness  # noqa: E402
from counters import strace_counts  # noqa: E402

SERVER_CPU = 2           # the core the measured server runs on
SMALL, LARGE = 200, 2200  # sequential requests of the two runs whose difference is taken
TICK = os.sysconf("SC_CLK_TCK")

# The two loads of the CPU split. "open" is a steady 5,000 requests/s on a fixed schedule, far
# below what either server can do, so each request is served by a loop that was asleep; "closed"
# is 64 connections that send again as soon as they are answered, so the server's core is full and
# the loop serves many connections per wake-up.
#
# Every request is a new connection, and the kernel's connection tracking keeps an entry for each
# for two minutes after it closed (nf_conntrack_max is 262,144 here). A run that opens too many
# connections fills that table and the kernel then drops new connections of EVERY program on the
# machine (seen while writing this script). So a repetition is about 10,000 (open) or 20,000
# (closed) connections, and `wait_for_conntrack` pauses before a run while the table is too full.
LOADS = {
    "open 5000/s": ["--rate", "5000", "--workers", "64", "--warmup", "0.5", "--duration", "2"],
    "closed 64": ["--conns", "64", "--requests", "20000"],
}
SMOKE_LOADS = {
    "open 5000/s": ["--rate", "5000", "--workers", "64", "--warmup", "0.2", "--duration", "0.5"],
    "closed 64": ["--conns", "64", "--requests", "3000"],
}
CONNTRACK = Path("/proc/sys/net/netfilter")


def wait_for_conntrack(need=30000):
    """Waits (at most 150 s) until the connection-tracking table has room for `need` more."""
    try:
        limit = int((CONNTRACK / "nf_conntrack_max").read_text())
    except OSError:
        return   # no connection tracking on this machine
    deadline = time.monotonic() + 150
    while time.monotonic() < deadline:
        count = int((CONNTRACK / "nf_conntrack_count").read_text())
        if count + need < limit // 2:
            return
        print(f"  (waiting: connection tracking holds {count} of {limit} entries)", flush=True)
        time.sleep(10)


def cpus_for_loadgen():
    """Every core this process may use, except the server's core and its SMT siblings."""
    mine = os.sched_getaffinity(0)
    sibling_file = Path(f"/sys/devices/system/cpu/cpu{SERVER_CPU}/topology/thread_siblings_list")
    taken = {SERVER_CPU}
    if sibling_file.exists():
        for part in sibling_file.read_text().strip().split(","):
            lo, _, hi = part.partition("-")
            taken |= set(range(int(lo), int(hi or lo) + 1))
    rest = sorted(mine - taken)
    if SERVER_CPU not in mine or len(rest) < 2:
        sys.exit(f"profile needs core {SERVER_CPU} and at least two more cores")
    return ",".join(map(str, rest))


def start(binary, wrapper=None, pinned=True):
    data = harness.new_data_dir(journal=harness.full_journal(SERVER))
    return harness.Server(binary, data, wrapper=wrapper, cpus=str(SERVER_CPU) if pinned else None).start(timeout=10)


def finish(srv):
    srv.stop()
    shutil.rmtree(srv.data_dir, ignore_errors=True)


def loadgen(addr, *args):
    """Runs the load generator on its own cores. Returns (result dict, its user s, its system s)."""
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    p = subprocess.run(["taskset", "-c", LOADGEN_CPUS, LOADGEN, "run", addr, "--scenario", "state-304",
                        *map(str, args)], capture_output=True, text=True, timeout=120)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    lines = [l for l in p.stdout.splitlines() if l.startswith("run ")]
    if p.returncode != 0 or not lines:
        raise RuntimeError(f"loadgen failed: {p.stdout}{p.stderr}")
    result = dict(w.split("=", 1) for w in lines[-1].split()[1:])
    if int(result["ok"]) != int(result["requests"]):
        raise RuntimeError(f"not every exchange succeeded: {lines[-1]}")
    return result, after.ru_utime - before.ru_utime, after.ru_stime - before.ru_stime


def sequential(addr, n):
    return loadgen(addr, "--conns", 1, "--requests", n)[0]


# ---- 1. System calls ------------------------------------------------------------------------------

def syscalls(binary):
    """{name: calls per request}, 'total' included, from the difference of two traced runs."""
    counts = []
    for n in (SMALL, LARGE):
        out = Path(tempfile.mkdtemp(prefix="marathon-profile-")) / "strace"
        srv = start(binary, wrapper=["strace", "-f", "-c", "-o", str(out)], pinned=False)
        try:
            sequential(srv.addr, n)
        finally:
            finish(srv)   # strace writes its summary when the program has ended
        counts.append(strace_counts(out))
        shutil.rmtree(out.parent, ignore_errors=True)
    small, large = counts
    return {k: (large.get(k, 0) - small.get(k, 0)) / (LARGE - SMALL) for k in large.keys() | small.keys()}


# ---- 2. perf stat ---------------------------------------------------------------------------------

# Only user-space counts: with perf_event_paranoid 2 the kernel's part may not be counted, and a
# software event such as task-clock or context-switches gets the same ":u" limit and then counts
# nothing useful (context switches happen in the kernel). CPU time comes from /proc below.
PERF_EVENTS = "instructions:u,cycles:u"


def perf_stat(binary):
    """{event: value per request} from the difference of two runs under `perf stat`; it counts
    every thread of the server (perf follows the threads it creates). None without perf."""
    if shutil.which("perf") is None:
        return None
    totals = []
    for n in (SMALL, LARGE):
        out = Path(tempfile.mkdtemp(prefix="marathon-profile-")) / "stat"
        srv = start(binary, wrapper=["perf", "stat", "-x", ",", "-o", str(out), "-e", PERF_EVENTS, "--"])
        try:
            sequential(srv.addr, n)
        finally:
            finish(srv)
        values = {}
        for line in out.read_text().splitlines():
            words = line.split(",")
            if len(words) > 2 and words[0] and not line.startswith("#"):
                try:
                    values[words[2]] = float(words[0])
                except ValueError:
                    values[words[2]] = None   # "<not supported>" or "<not counted>"
        totals.append(values)
        shutil.rmtree(out.parent, ignore_errors=True)
    small, large = totals
    per = {}
    for k in large:
        if large[k] is None or small.get(k) is None:
            per[k] = None
        else:
            per[k] = (large[k] - small[k]) / (LARGE - SMALL)
    return per


# ---- 3. CPU by thread -----------------------------------------------------------------------------

def group_name(name):
    """`loop-3` and `helper-0` are summed with their siblings: a trailing -<digits> is dropped."""
    return re.sub(r"-\d+$", "", name)


def threads(pid):
    """{tid: (name, utime ticks, stime ticks, ns on a CPU, context switches)}, all in one pass."""
    out = {}
    for tid in os.listdir(f"/proc/{pid}/task"):
        base = Path(f"/proc/{pid}/task/{tid}")
        stat = (base / "stat").read_text()
        rest = stat[stat.rindex(")") + 2:].split()
        status = harness.proc_status(f"{pid}/task/{tid}")
        out[tid] = ((base / "comm").read_text().strip(), int(rest[11]), int(rest[12]),
                    int((base / "schedstat").read_text().split()[0]),
                    status["voluntary_ctxt_switches"] + status["nonvoluntary_ctxt_switches"])
    return out


def core_ticks(cpu):
    """user, nice, system, idle, iowait, irq, softirq, steal of one core in /proc/stat."""
    for line in Path("/proc/stat").read_text().splitlines():
        if line.startswith(f"cpu{cpu} "):
            return [int(x) for x in line.split()[1:9]]
    raise RuntimeError(f"no cpu{cpu} in /proc/stat")


def cpu_split(binary, load):
    """One repetition: the server under one load. Returns a dict of per-request numbers."""
    srv = start(binary)
    try:
        sequential(srv.addr, 100)   # first-use costs (page faults, allocator set-up) out of the way
        wait_for_conntrack()   # before the first reading: a wait must not count as the run
        t0, c0 = threads(srv.pid), core_ticks(SERVER_CPU)
        wall = time.monotonic()
        result, lg_user, lg_sys = loadgen(srv.addr, *LOADS[load])
        wall = time.monotonic() - wall
        t1, c1 = threads(srv.pid), core_ticks(SERVER_CPU)
        maps = memory_map(srv.pid, binary)
        hwm = harness.proc_status(srv.pid)["VmHWM"]
    finally:
        finish(srv)
    # `issued` counts every exchange of the run, priming and warm-up included: all of them fell
    # between the two readings.
    n = int(result["issued"])
    groups = {}
    for tid, (name, ut, st, ns, cs) in t1.items():
        _, ut0, st0, ns0, cs0 = t0.get(tid, (name, 0, 0, 0, 0))
        g = groups.setdefault(group_name(name), [0, 0, 0, 0, 0])
        g[0] += ut - ut0
        g[1] += st - st0
        g[2] += ns - ns0
        g[3] += cs - cs0
        g[4] += 1
    rows = {}
    for name, (ut, st, ns, cs, count) in groups.items():
        cpu_us = ns / 1000 / n
        user = ut / (ut + st) if ut + st else 0.0
        rows[name] = {"threads": count, "cpu_us": cpu_us, "user_us": cpu_us * user,
                      "sys_us": cpu_us * (1 - user), "ctxsw": cs / n}
    # The server's core as a whole. With CONFIG_IRQ_TIME_ACCOUNTING (this kernel) the time spent in
    # interrupts and softirqs is NOT charged to the thread that happened to be running, so the
    # per-thread numbers above leave it out. On loopback the softirq on the server's core is
    # mostly the receive side of what the server sends (the client's socket being woken), so it is
    # the same for every server that sends the same packets; it is printed separately.
    dc = [b - a for a, b in zip(c0, c1)]
    us = 1e6 / TICK / n   # one tick of /proc/stat, in microseconds per request
    busy = sum(dc) - dc[3] - dc[4]
    # A dropped connection (a full table somewhere in the kernel) shows as a SYN sent again a
    # second later: the run then idles, and the numbers of the whole core are wrong for it.
    limited = result.get("os_limited") == "1" or result.get("k_syn_retrans", "0") not in ("0", "na")
    return {"rows": rows, "n": n, "rps": n / wall, "core_busy": busy / max(sum(dc), 1), "limited": limited,
            "core_us": busy * us, "core_softirq_us": (dc[5] + dc[6]) * us,
            "core_other_us": busy * us - (dc[5] + dc[6]) * us - sum(v["cpu_us"] for v in rows.values()),
            "loadgen_us": (lg_user + lg_sys) * 1e6 / n, "loadgen_sys": lg_sys / max(lg_user + lg_sys, 1e-9),
            "maps": maps, "hwm": hwm}


def spread(values):
    """'median (min to max)' with one decimal."""
    if len(values) == 1:
        return f"{values[0]:.1f}"
    return f"{statistics.median(values):.1f} ({min(values):.1f}-{max(values):.1f})"


def print_split(name, reps):
    print(f"\n{name}: CPU microseconds per request, median (min-max) of {len(reps)}")
    print(f"{'thread':16} {'n':>2} {'cpu_us':>18} {'user_us':>16} {'sys_us':>18} {'ctxsw/req':>16}")
    names = sorted(reps[0]["rows"], key=lambda k: -reps[0]["rows"][k]["cpu_us"])
    for t in names + ["total"]:
        def col(key):
            if t == "total":
                return spread([sum(r["rows"][x][key] for x in r["rows"]) for r in reps])
            return spread([r["rows"].get(t, {key: 0.0})[key] for r in reps])
        count = sum(v["threads"] for v in reps[0]["rows"].values()) if t == "total" else reps[0]["rows"][t]["threads"]
        print(f"{t:16} {count:>2} {col('cpu_us'):>18} {col('user_us'):>16} {col('sys_us'):>18} {col('ctxsw'):>16}")
    user = [sum(r["rows"][x]["user_us"] for x in r["rows"]) / sum(r["rows"][x]["cpu_us"] for x in r["rows"]) * 100
            for r in reps]
    print(f"user share {spread(user)} %   requests per rep {reps[0]['n']}   "
          f"rps (load only, not a benchmark) {spread([r['rps'] for r in reps])}")
    clean = [r for r in reps if not r["limited"]]
    if len(clean) < len(reps):
        print(f"{len(reps) - len(clean)} repetition(s) hit an operating-system limit (SYN sent again): "
              f"left out of the core line below; the thread rows above are not affected")
    if clean and "closed" in name:
        print(f"server core: busy {spread([r['core_busy'] * 100 for r in clean])} %, "
              f"{spread([r['core_us'] for r in clean])} us per request = the threads above "
              f"+ irq and softirq {spread([r['core_softirq_us'] for r in clean])} "
              f"+ other programs {spread([r['core_other_us'] for r in clean])}")
    elif clean:
        # The core is mostly idle at this load and other programs on the laptop use it, so only
        # the interrupt part, which this traffic dominates, is shown.
        print(f"server core: irq and softirq {spread([r['core_softirq_us'] for r in clean])} us per request "
              f"(the core is mostly idle at this load; its total is not shown)")
    print(f"load generator (other cores): {spread([r['loadgen_us'] for r in reps])} us per request, "
          f"{spread([r['loadgen_sys'] * 100 for r in reps])} % of it kernel")


# ---- 4. Memory map --------------------------------------------------------------------------------

def mapping_group(path, perms, exe):
    """The rule of docs/PROFILING.md. An anonymous mapping that starts on a 64 MiB boundary is an
    arena of the C library's allocator (as in scripts/footprint.py)."""
    if path.startswith("[anon"):
        path = ""
    if path == exe:
        return "executable (data, bss)" if "w" in perms else "executable (code, read-only data)"
    if path == "[heap]":
        return "heap (main arena)"
    if path == "[stack]":
        return "main thread stack"
    if path in ("[vdso]", "[vvar]", "[vvar_vclock]", "[vsyscall]"):
        return "kernel-provided (vdso, vvar)"
    if path:
        return "C library" if os.path.basename(path).startswith("libc.so") else "other libraries, loader"
    return "anonymous"


def memory_map(pid, binary, text=None):
    """{group: [size kB, rss kB, private dirty kB]} from /proc/PID/smaps (or from `text`)."""
    exe = os.path.realpath(binary)
    groups, current, size = {}, None, 0
    lines = text.splitlines() if text is not None else Path(f"/proc/{pid}/smaps").read_text().splitlines()
    for row in lines:
        fields = row.split()
        if not fields:
            continue
        if "-" in fields[0] and not fields[0].endswith(":"):
            lo, hi = (int(x, 16) for x in fields[0].split("-"))
            path = " ".join(fields[5:]).removesuffix(" (deleted)")
            name = mapping_group(path, fields[1], exe)
            if name == "anonymous":
                if fields[1].startswith("---"):
                    name = "anonymous, reserved (guards, arena tails)"
                elif lo % (64 << 20) == 0:
                    name = "anonymous, thread arenas"
                else:
                    # The helpers' stacks (spawned with a small stack), thread-local storage,
                    # the tail of .bss after the executable, the C library's own variables.
                    name = "anonymous, other (stacks of threads, TLS)"
            current = groups.setdefault(name, [0, 0, 0])
            current[0] += (hi - lo) // 1024
        elif fields[0] == "Rss:":
            current[1] += int(fields[1])
        elif fields[0] == "Private_Dirty:":
            current[2] += int(fields[1])
    return groups


def print_maps(title, reps):
    print(f"\n{title}: memory map after the load (last repetition), kB")
    print(f"{'mapping':44} {'size':>9} {'rss':>6} {'private_dirty':>14}")
    maps = reps[-1]["maps"]
    for name in sorted(maps, key=lambda k: -maps[k][1]):
        size, rss, dirty = maps[name]
        print(f"{name:44} {size:>9} {rss:>6} {dirty:>14}")
    print(f"{'total':44} {sum(v[0] for v in maps.values()):>9} {sum(v[1] for v in maps.values()):>6} "
          f"{sum(v[2] for v in maps.values()):>14}")
    print(f"peak resident (VmHWM) {reps[-1]['hwm']} kB")


# ---- 5. perf record, user space -------------------------------------------------------------------

def perf_record(prof):
    out = Path(tempfile.mkdtemp(prefix="marathon-profile-")) / "perf.data"
    srv = start(prof, wrapper=["perf", "record", "-q", "-e", "cycles:u", "-F", "4999", "-g", "-o", str(out), "--"])
    try:
        sequential(srv.addr, 100)
        wait_for_conntrack()
        loadgen(srv.addr, *LOADS["closed 64"])
    finally:
        finish(srv)   # perf writes its file once the server has ended
    for sort in ("dso", "dso,symbol"):
        p = subprocess.run(["perf", "report", "-i", str(out), "--stdio", "--no-children", "-g", "none",
                            "--sort", sort, "--percent-limit", "1"], capture_output=True, text=True)
        rows = [l for l in p.stdout.splitlines() if l.strip() and not l.startswith("#")]
        print(f"\nperf record -e cycles:u, closed 64, sorted by {sort} (share of USER time only):")
        print("\n".join(rows[:30]) or p.stderr)
    shutil.rmtree(out.parent, ignore_errors=True)


# ---- Self-test and main ---------------------------------------------------------------------------

FIXTURE = """\
55d000000000-55d000010000 r--p 00000000 00:1f 1 /x/server
Rss:                  40 kB
Private_Dirty:         0 kB
55d000010000-55d000090000 r-xp 00010000 00:1f 1 /x/server
Rss:                 400 kB
Private_Dirty:         0 kB
55d000090000-55d000094000 rw-p 00090000 00:1f 1 /x/server
Rss:                  16 kB
Private_Dirty:        16 kB
55d000200000-55d000221000 rw-p 00000000 00:00 0 [heap]
Rss:                 132 kB
Private_Dirty:       132 kB
7f0000000000-7f0000021000 rw-p 00000000 00:00 0
Rss:                   8 kB
Private_Dirty:         8 kB
7ffff7fc1000-7ffff7fc3000 r-xp 00000000 00:00 0 [vdso]
Rss:                   8 kB
Private_Dirty:         0 kB
"""


def selftest():
    assert group_name("loop-12") == "loop" and group_name("helper-0") == "helper"
    assert group_name("d2-web-server") == "d2-web-server"
    got = memory_map(0, "/x/server", text=FIXTURE)
    assert got == {"executable (code, read-only data)": [576, 440, 0], "executable (data, bss)": [16, 16, 16],
                   "heap (main arena)": [132, 132, 132], "anonymous, thread arenas": [132, 8, 8],
                   "kernel-provided (vdso, vvar)": [8, 8, 0]}, got
    print("profile ok")


# One no-work system call, in a loop of LOOPS calls, per repetition. 2,000,000 calls take about
# one second here. `perf bench syscall basic` calls getppid(2), `getpgid` calls getpgid(0): both
# only read a field of the calling process, so what is timed is the crossing itself (the entry,
# the mitigations on the way in and out, the return), not any work behind it.
SYSCALL_LOOPS = 2_000_000


def syscall_cost(reps):
    """Prints nanoseconds per no-work system call on SERVER_CPU, median (lowest to highest)."""
    if shutil.which("perf") is None:
        sys.exit("syscall: perf is not installed")
    print(f"syscall {time.strftime('%Y-%m-%d %H:%M')} kernel {os.uname().release} core {SERVER_CPU} "
          f"load average {os.getloadavg()[0]:.2f}")
    vuln = Path("/sys/devices/system/cpu/vulnerabilities")
    if vuln.is_dir():
        print("mitigations (only the ones that are not 'Not affected'):")
        for f in sorted(vuln.iterdir()):
            text = f.read_text().strip()
            if text != "Not affected":
                print(f"  {f.name}: {text}")
    for bench in ("basic", "getpgid"):
        ns = []
        for _ in range(reps):
            out = subprocess.run(["taskset", "-c", str(SERVER_CPU), "perf", "bench", "syscall", bench,
                                  "--loop", str(SYSCALL_LOOPS)], capture_output=True, text=True).stdout
            m = re.search(r"([0-9.]+) usecs/op", out)
            if m is None:
                sys.exit(f"syscall: unexpected output of perf bench syscall {bench}:\n{out}")
            ns.append(float(m.group(1)) * 1000)
        call = "getppid" if bench == "basic" else "getpgid"
        print(f"  {call:8} ns per call, {reps} x {SYSCALL_LOOPS:,}: {statistics.median(ns):.0f} "
              f"({min(ns):.0f} to {max(ns):.0f})")


def main():
    global SERVER, LOADGEN, LOADGEN_CPUS, LOADS
    words = sys.argv[1:]
    if words == ["selftest"]:
        return selftest()
    if words[:1] == ["syscall"]:
        reps = int(words[words.index("--reps") + 1]) if "--reps" in words else 5
        return syscall_cost(reps)
    reps, prof = 3, None
    if "--smoke" in words:
        words.remove("--smoke")
        reps, LOADS = 1, SMOKE_LOADS
    if "--reps" in words:
        i = words.index("--reps")
        reps = int(words[i + 1])
        del words[i:i + 2]
    if "--prof" in words:
        i = words.index("--prof")
        prof = words[i + 1]
        del words[i:i + 2]
    if len(words) != 3:
        sys.exit(__doc__)
    SERVER, floor, LOADGEN = words
    LOADGEN_CPUS = cpus_for_loadgen()
    harness.raise_open_files()
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    print(f"profile {time.strftime('%Y-%m-%d %H:%M')} commit {commit} server core {SERVER_CPU} "
          f"load generator cores {LOADGEN_CPUS} load average {os.getloadavg()[0]:.2f}")
    targets = [("server", SERVER), ("floor", floor)]

    if shutil.which("strace"):
        print(f"\nsystem calls per request (strace -f -c, {LARGE} - {SMALL} sequential requests):")
        for name, binary in targets:
            per = syscalls(binary)
            names = ", ".join(f"{k} {v:.1f}" for k, v in sorted(per.items()) if k != "total" and round(v, 1))
            print(f"  {name:7} {per.get('total', 0):5.1f}: {names}")
    else:
        print("\nsystem calls: strace is not installed")

    print(f"\nperf stat per request ({LARGE} - {SMALL} sequential requests, every thread):")
    for name, binary in targets:
        per = perf_stat(binary)
        if per is None:
            print("  perf is not installed")
            break
        print(f"  {name:7} " + "   ".join(f"{k} {'na' if v is None else f'{v:,.0f}'}" for k, v in per.items()))

    results = {}
    for load in LOADS:
        for name, binary in targets:
            results[(name, load)] = [cpu_split(binary, load) for _ in range(reps)]
            print_split(f"{name}, {load}", results[(name, load)])
    for name, _ in targets:
        print_maps(name, results[(name, "closed 64")])

    if prof:
        if shutil.which("perf") is None:
            print("\nperf is not installed: no function profile")
        else:
            perf_record(prof)


if __name__ == "__main__":
    main()
