#!/usr/bin/env python3
"""The benchmark runner: pinned cores, preflight checks, repetitions, interleaved comparisons.

  bench.py list                                      the scenarios, one line each
  bench.py preflight SCENARIO                        only the checks; exit status 3 if one refuses
  bench.py run SCENARIO [--reps N] [--force] [--smoke] [--machine NAME]
  bench.py suite [--reps N] [--force] [--machine NAME]
  bench.py compare SCENARIO [--base PATH] [--reps N] [--force] [--smoke]
                   [--a-env KEY=VALUE]... [--b-env KEY=VALUE]...
  bench.py report [SCENARIO]                         Markdown table of docs/bench/log.txt
  bench.py selftest                                  checks the deciding parts; starts nothing

Run it as `./scripts/dev.sh bench ...`, which builds first and holds the machine-wide lock, so
that no build or browser starts in the middle of a measurement. Standard library only.

Only the maintainer benchmarks, once, on a quiet machine (CLAUDE.md, rule 4). Everyone else uses
`--smoke`: one short repetition, no preflight, nothing written to the log, and numbers that must
not be quoted anywhere. The procedure, what each check protects against and how to read the
output: docs/BENCHMARKING.md.

The script never changes a system setting. Where a setting would make the numbers better it
prints the command the owner may run, and the command that undoes it.
"""
import http.client
import json
import math
import os
import platform
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.parse
from datetime import datetime, timezone
from pathlib import Path

import harness

ROOT = harness.ROOT
SERVER = ROOT / ".bin" / "server"
LOADGEN = ROOT / ".bin" / "loadgen"
LOG = ROOT / "docs" / "bench" / "log.txt"
# Data folders live on the real disk, not in /tmp: /tmp is often tmpfs (memory), where `fsync`
# costs nothing and `register-ok` would measure nothing. They are removed after every repetition.
SHARED = Path(os.environ.get("MARATHON_SHARED", Path.home() / ".cache" / "d2-web-server"))

REFUSED = 3  # exit status when a preflight check refuses the run

# ---- Scenarios ----------------------------------------------------------------------------------
#
# kind "cost": open loop at a fixed rate well below saturation. The server does the same work in
#   every run, so CPU time per request is the stable number. Valid only with bottleneck=none.
# kind "peak": closed loop, 64 connections. The most requests one CPU can finish. Valid only with
#   bottleneck=server. Expected to be noisier.
# kind "change": an accepted registration and its cancellation, timed from Python; dominated by
#   `fsync` of the journal.
# `filled`: the three races are full (journal prepared once with harness.full_journal), so that
#   `register-full` is refused and `mix` gets its expected statuses.

SCENARIOS = {
    "cost-poll": dict(kind="cost", mode="open", request="state-304", rate=5000, warmup=3, duration=20,
                      server_cpus=1, filled=True,
                      about="CPU time and latency of one \"anything new?\" at moderate load"),
    "cost-page": dict(kind="cost", mode="open", request="page", rate=2000, warmup=3, duration=20,
                      server_cpus=1, filled=True, about="the same for the page"),
    "cost-mix": dict(kind="cost", mode="open", request="mix", rate=5000, warmup=3, duration=20,
                     server_cpus=1, filled=True, about="the same for the assumed traffic mix"),
    "peak-poll": dict(kind="peak", mode="closed", request="state-304", conns=64, warmup=2, duration=10,
                      server_cpus=1, filled=True, about="the most \"anything new?\" one CPU can finish"),
    "peak-page": dict(kind="peak", mode="closed", request="page", conns=64, warmup=2, duration=10,
                      server_cpus=1, filled=True, about="the most pages one CPU can finish"),
    "peak-mix": dict(kind="peak", mode="closed", request="mix", conns=64, warmup=2, duration=10,
                     server_cpus=1, filled=True, about="the most requests of the mix one CPU can finish"),
    "peak-register-full": dict(kind="peak", mode="closed", request="register-full", conns=64, warmup=2,
                               duration=10, server_cpus=1, filled=True,
                               about="cost of a refused registration, the common case when registration opens"),
    "peak-poll-3cpu": dict(kind="peak", mode="closed", request="state-304", conns=64, warmup=2, duration=10,
                           server_cpus=3, filled=True, about="as peak-poll, server on three CPUs: scaling over cores"),
    "register-ok": dict(kind="change", mode="python", count=30, server_cpus=1, filled=False,
                        about="time of an accepted change (register, then cancel, 30 times), dominated by fsync"),
}

SUITE = ["cost-poll", "cost-page", "peak-poll", "peak-page", "peak-mix"]

# The metrics summarised for each kind. The first one decides `NOISY` and the comparison verdict.
KEY_METRICS = {
    "cost": ["srv_cpu_us", "p50_us", "p99_us"],
    "peak": ["rps", "p99_us", "srv_util"],
    "change": ["register_ms", "cancel_ms", "register_max_ms"],
}
HIGHER_IS_BETTER = {"rps"}

# How every printed number was obtained; printed under every summary.
HOW = {
    "srv_cpu_us": "server CPU time (utime+stime of /proc/PID/stat, every thread) from just before the "
                  "generator started to just after it exited, divided by `issued` (warm-up included), in microseconds",
    "p50_us": "median latency of the measured window, from the generator's histogram; in open loop "
              "measured from the moment the request was due (docs/LOADGEN.md)",
    "p99_us": "99th percentile latency, same source as p50_us",
    "rps": "successful exchanges in the measured window divided by its length, counted by the generator",
    "srv_util": "server CPU time divided by (wall time of the generator's life x number of server CPUs)",
    "register_ms": "median wall time of one POST /api/register from Python (connect to close), on the data folder's disk",
    "cancel_ms": "median wall time of one POST /api/mine/cancel, same source",
    "register_max_ms": "the slowest of the registrations of one repetition",
}

# Preflight thresholds.
BUSY_MAX = 0.05            # a planned CPU busier than this, over one second, refuses
LOAD1_MAX = 2.0            # 1-minute load average
MEM_MIN_KB = 1024 * 1024   # MemAvailable
SWAP_MAX_PAGES = 256       # pages swapped in or out during the idle second (1 MB of 4 KB pages)
THROTTLING_PROFILES = {"low-power", "quiet", "cool"}

# --smoke: one repetition this short. Its numbers are not results.
SMOKE = dict(warmup=0.5, duration=1.0, count=3)


# ---- CPU plan -----------------------------------------------------------------------------------

def parse_cpulist(text):
    """'0-3,8' -> [0, 1, 2, 3, 8], the format of /sys and of `taskset -c`."""
    cpus = []
    for part in text.strip().split(","):
        if not part:
            continue
        lo, _, hi = part.partition("-")
        cpus += range(int(lo), int(hi or lo) + 1)
    return cpus


def format_cpulist(cpus):
    """[8, 9, 10, 11] -> '8-11'; [2, 4, 6] -> '2,4,6'."""
    cpus, parts, i = sorted(cpus), [], 0
    while i < len(cpus):
        j = i
        while j + 1 < len(cpus) and cpus[j + 1] == cpus[j] + 1:
            j += 1
        parts.append(str(cpus[i]) if i == j else f"{cpus[i]}-{cpus[j]}")
        i = j + 1
    return ",".join(parts)


def read_siblings(root=Path("/")):
    """thread_siblings_list of every online logical CPU, in CPU order."""
    base = root / "sys/devices/system/cpu"
    found = []
    for d in base.glob("cpu[0-9]*"):
        f = d / "topology" / "thread_siblings_list"
        if f.exists():
            found.append((int(d.name[3:]), f.read_text().strip()))
    return [text for _, text in sorted(found)]


class PlanError(Exception):
    pass


def cpu_plan(server_cpus, siblings=None):
    """Which logical CPUs the server and the generator get.

    Logical CPUs that share a physical core (SMT siblings) are grouped into cores, sorted by their
    lowest CPU number. Core 0 is left to the operating system and the desktop. The server gets the
    first logical CPU of cores 1 .. server_cpus; their siblings stay idle, because a busy sibling
    takes half of the core's execution units. The generator gets every logical CPU of the last
    n / 2 cores. Pure apart from reading /sys when `siblings` is None."""
    if siblings is None:
        siblings = read_siblings()
    cores = sorted({tuple(parse_cpulist(s)) for s in siblings})
    n = len(cores)
    if n < 4:
        raise PlanError(f"{n} physical cores; the plan needs at least 4 (one for the system, one for the "
                        "server, two for the generator)")
    server_cores = cores[1:1 + server_cpus]
    gen_cores = cores[n - n // 2:]
    if set(server_cores) & set(gen_cores):
        raise PlanError(f"{n} physical cores are too few for a server on {server_cpus} CPUs and a "
                        f"generator on {n // 2} cores without overlap")
    server = [core[0] for core in server_cores]
    idle = [cpu for core in server_cores for cpu in core[1:]]
    gen = [cpu for core in gen_cores for cpu in core]
    return {"server": format_cpulist(server), "gen": format_cpulist(gen), "idle": format_cpulist(idle),
            "server_list": server, "gen_list": gen, "idle_list": idle, "cores": n}


# ---- Preflight ----------------------------------------------------------------------------------

def cpu_glob(cpus):
    """'cpu2' or 'cpu{2,4,6}': the part of a /sys path for these CPUs, as a shell expands it."""
    return f"cpu{cpus[0]}" if len(cpus) == 1 else "cpu{" + ",".join(map(str, cpus)) + "}"


def read(path):
    """The stripped text of a file, or None if it cannot be read (absent, or not allowed)."""
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def cpu_times(stat_text):
    """{cpu number: (busy jiffies, total jiffies)} from the text of /proc/stat."""
    out = {}
    for line in stat_text.splitlines():
        words = line.split()
        if not words or not words[0].startswith("cpu") or words[0] == "cpu":
            continue
        v = [int(x) for x in words[1:]]
        # user nice system idle iowait irq softirq steal (guest time is already inside user).
        total = sum(v[:8])
        idle = v[3] + (v[4] if len(v) > 4 else 0)
        out[int(words[0][3:])] = (total - idle, total)
    return out


def busy_fractions(before, after):
    """{cpu: share of the interval it was busy} from two /proc/stat texts."""
    a, b = cpu_times(before), cpu_times(after)
    out = {}
    for cpu in a.keys() & b.keys():
        dt = b[cpu][1] - a[cpu][1]
        out[cpu] = (b[cpu][0] - a[cpu][0]) / dt if dt > 0 else 0.0
    return out


def vmstat_swap(text):
    """pswpin + pswpout of /proc/vmstat: pages swapped in and out since boot."""
    total = 0
    for line in (text or "").splitlines():
        name, _, value = line.partition(" ")
        if name in ("pswpin", "pswpout"):
            total += int(value)
    return total


def run_limits(conns, rate):
    """`loadgen limits`: (exit status, output), or None when the generator is missing."""
    if not LOADGEN.exists():
        return None
    p = subprocess.run([str(LOADGEN), "limits", "--conns", str(conns), "--rate", str(rate)],
                       capture_output=True, text=True, timeout=30)
    return p.returncode, p.stdout + p.stderr


def limit_args(scen, smoke=False):
    """(connections in flight, rate) a scenario needs, for `loadgen limits`."""
    if scen["mode"] == "closed":
        return scen["conns"], 0
    if scen["mode"] == "open":
        return 256, scen["rate"]  # 256 = loadgen's default --workers
    return 1, 0


def preflight(plan, scen, root=Path("/"), pause=None, limits=None, env=None):
    """Every check before a session. Returns (checks, advice, facts).

    `checks` is a list of (verdict, name, text); verdict is `refuse`, `ok`, `note` or `unknown`
    (could not be read). Only `refuse` stops a run. `advice` is a list of (what, command, undo)
    the owner may choose to run; nothing is ever run. `facts` go into the session's log line.
    `root`, `pause` and `limits` exist so the self-test can feed faked /sys and /proc."""
    pause = pause or (lambda: time.sleep(1.0))
    limits = limits or run_limits
    env = harness.SERVER_ENV if env is None else env
    checks, advice, facts = [], [], {}
    sysd, proc = root / "sys", root / "proc"
    server = plan["server_list"] if plan else []

    # Power. Firmware lowers the power limit on battery, so the clock is lower and less steady.
    mains = []
    for d in sorted((sysd / "class/power_supply").glob("*")):
        if read(d / "type") == "Mains":
            mains.append(read(d / "online"))
    if not mains or all(m is None for m in mains):
        checks.append(("unknown", "power", "no mains supply entry in /sys/class/power_supply (desktop or VM?)"))
        facts["mains"] = "na"
    elif any(m == "1" for m in mains):
        checks.append(("ok", "power", "on mains"))
        facts["mains"] = "1"
    else:
        checks.append(("refuse", "power", "on battery: plug in the charger"))
        facts["mains"] = "0"

    # Clock: governor, energy preference, frequency cap, firmware profile, boost.
    governors = {}
    for cpu in server:
        governors[cpu] = read(sysd / f"devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor")
    known = {c: g for c, g in governors.items() if g is not None}
    facts["governor"] = ",".join(sorted(set(known.values()))) or "na"
    if not server:
        checks.append(("unknown", "governor", "no server CPUs planned"))
    elif not known:
        checks.append(("unknown", "governor", "cpufreq/scaling_governor not readable"))
    elif any(g != "performance" for g in known.values()):
        bad = format_cpulist([c for c, g in known.items() if g != "performance"])
        now = sorted(set(known.values()))[0]
        checks.append(("refuse", "governor", f"CPU {bad} governor is {now}, not performance"))
        target = f"/sys/devices/system/cpu/{cpu_glob(server)}/cpufreq/scaling_governor"
        advice.append(("governor performance on the server's CPUs (a power daemon may set it back)",
                       f"echo performance | sudo tee {target}", f"echo {now} | sudo tee {target}"))
    else:
        checks.append(("ok", "governor", "performance"))

    for cpu in server:
        epp = read(sysd / f"devices/system/cpu/cpu{cpu}/cpufreq/energy_performance_preference")
        if epp is not None and epp != "performance":
            checks.append(("refuse", "energy preference", f"CPU {cpu} energy_performance_preference is {epp}; "
                           "the governor performance sets it to performance"))
            break
    for cpu in server:
        cap = read(sysd / f"devices/system/cpu/cpu{cpu}/cpufreq/scaling_max_freq")
        top = read(sysd / f"devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq")
        if cap and top and cap.isdigit() and top.isdigit() and int(cap) < int(top):
            checks.append(("refuse", "frequency cap", f"CPU {cpu} scaling_max_freq {cap} kHz is below its maximum {top} kHz"))
            advice.append(("lift the frequency cap",
                           f"echo {top} | sudo tee /sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_max_freq",
                           f"echo {cap} | sudo tee /sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_max_freq"))
            break

    profile = read(sysd / "firmware/acpi/platform_profile")
    facts["profile"] = profile or "na"
    if profile is None:
        checks.append(("unknown", "firmware profile", "/sys/firmware/acpi/platform_profile not present"))
    elif profile in THROTTLING_PROFILES:
        choices = (read(sysd / "firmware/acpi/platform_profile_choices") or "").split()
        want = "performance" if "performance" in choices else "balanced"
        checks.append(("refuse", "firmware profile", f"platform_profile is {profile}: the firmware caps the power"))
        advice.append((f"firmware profile {want}",
                       f"echo {want} | sudo tee /sys/firmware/acpi/platform_profile",
                       f"echo {profile} | sudo tee /sys/firmware/acpi/platform_profile"))
    else:
        checks.append(("ok", "firmware profile", profile))

    boost = read(sysd / "devices/system/cpu/cpufreq/boost")
    boost_file = "/sys/devices/system/cpu/cpufreq/boost"
    if boost is None and server:
        # Newer kernels have one boost file per CPU instead of the global one.
        boost = read(sysd / f"devices/system/cpu/cpu{server[0]}/cpufreq/boost")
        boost_file = f"/sys/devices/system/cpu/{cpu_glob(server)}/cpufreq/boost"
    facts["boost"] = boost or "na"
    if boost is None:
        checks.append(("unknown", "boost", "no cpufreq boost file"))
    elif boost == "1":
        checks.append(("note", "boost", "on: the clock also depends on temperature; numbers of one session "
                       "are comparable, numbers of different days less so"))
        advice.append(("optional, a steadier clock at a lower speed: frequency boost off",
                       f"echo 0 | sudo tee {boost_file}", f"echo 1 | sudo tee {boost_file}"))
    else:
        checks.append(("ok", "boost", "off"))

    # Idle CPUs and swapping, over the same second.
    stat1, swap1 = read(proc / "stat"), read(proc / "vmstat")
    pause()
    stat2, swap2 = read(proc / "stat"), read(proc / "vmstat")
    planned = sorted(set(server) | set(plan["idle_list"] if plan else []) | set(plan["gen_list"] if plan else []))
    if stat1 is None or stat2 is None:
        checks.append(("unknown", "idle CPUs", "/proc/stat not readable"))
    elif not planned:
        checks.append(("unknown", "idle CPUs", "no CPUs planned"))
    else:
        busy = busy_fractions(stat1, stat2)
        hot = [f"{c} {busy[c] * 100:.0f} %" for c in planned if busy.get(c, 0.0) > BUSY_MAX]
        if hot:
            checks.append(("refuse", "idle CPUs", "busy over one second (more than "
                           f"{BUSY_MAX * 100:.0f} %): CPU " + ", ".join(hot) + "; stop the other programs"))
        else:
            checks.append(("ok", "idle CPUs", f"CPUs {format_cpulist(planned)} below {BUSY_MAX * 100:.0f} % "
                           "busy over one second"))
    if swap1 is None or swap2 is None:
        checks.append(("unknown", "swapping", "/proc/vmstat not readable"))
    else:
        moved = vmstat_swap(swap2) - vmstat_swap(swap1)
        if moved > SWAP_MAX_PAGES:
            checks.append(("refuse", "swapping", f"{moved} pages swapped in or out in one second; close programs"))
        else:
            checks.append(("ok", "swapping", f"{moved} pages swapped in or out in one second"))

    loadavg = read(proc / "loadavg")
    if loadavg is None:
        checks.append(("unknown", "load", "/proc/loadavg not readable"))
        facts["load1"] = "na"
    else:
        load1 = float(loadavg.split()[0])
        facts["load1"] = f"{load1:.2f}"
        if load1 > LOAD1_MAX:
            checks.append(("refuse", "load", f"1-minute load average {load1:.2f} is above {LOAD1_MAX}; "
                           "stop the other work and wait a minute"))
        else:
            checks.append(("ok", "load", f"1-minute load average {load1:.2f}"))

    meminfo = read(proc / "meminfo") or ""
    avail = next((int(l.split()[1]) for l in meminfo.splitlines() if l.startswith("MemAvailable:")), None)
    if avail is None:
        checks.append(("unknown", "memory", "MemAvailable not found in /proc/meminfo"))
    elif avail < MEM_MIN_KB:
        checks.append(("refuse", "memory", f"MemAvailable {avail // 1024} MB is below {MEM_MIN_KB // 1024} MB"))
    else:
        checks.append(("ok", "memory", f"MemAvailable {avail // 1024} MB"))

    # The operating system's limits for this scenario (docs/OS_LIMITS.md).
    conns, rate = limit_args(scen)
    result = limits(conns, rate)
    if result is None:
        checks.append(("unknown", "os limits", "the load generator is missing; run ./scripts/dev.sh build"))
    else:
        status, text = result
        lines = text.splitlines()
        fails = [l for l in lines if l.startswith("limit ") and " fail" in l]
        warns = [l for l in lines if l.startswith("limit ") and " warn" in l]
        if status != 0 or fails:
            checks.append(("refuse", "os limits", f"loadgen limits --conns {conns} --rate {rate}: "
                           + ("; ".join(l[6:] for l in fails) or f"exit status {status}") + " (docs/OS_LIMITS.md)"))
        else:
            checks.append(("ok", "os limits", f"loadgen limits --conns {conns} --rate {rate}: no fail"))
        for l in warns:
            checks.append(("note", "os limits", l[6:]))

    # The server's own limits: with them on, the generator (one address) measures the 429.
    if env.get("LIMITS") != "off":
        checks.append(("refuse", "rate limits", f"LIMITS={env.get('LIMITS')}: a benchmark must run with LIMITS=off"))
    else:
        checks.append(("ok", "rate limits", "LIMITS=off"))

    conntrack = read(proc / "sys/net/netfilter/nf_conntrack_count")
    facts["conntrack"] = "1" if conntrack is not None else "0"
    ct_max = read(proc / "sys/net/netfilter/nf_conntrack_max")
    if conntrack is not None and ct_max and conntrack.isdigit() and ct_max.isdigit() \
            and int(conntrack) > int(ct_max) // 2:
        # A full table drops new connections, which shows up as one-second SYN retransmissions.
        # Entries of closed connections expire after 120 s, so waiting empties it.
        checks.append(("refuse", "connection tracking", f"table {conntrack} of {ct_max} entries in use, more than "
                       "half: earlier load is still tracked; wait two minutes"))
    if conntrack is not None:
        checks.append(("note", "connection tracking", "active on loopback: every connection costs a table "
                       "entry (docs/OS_LIMITS.md)"))
        advice.append(("optional, exempt loopback from connection tracking for the session",
                       "sudo nft add table inet d2bench && "
                       "sudo nft add chain inet d2bench pre '{ type filter hook prerouting priority raw; }' && "
                       "sudo nft add chain inet d2bench out '{ type filter hook output priority raw; }' && "
                       "sudo nft add rule inet d2bench pre iif lo notrack && "
                       "sudo nft add rule inet d2bench out oif lo notrack",
                       "sudo nft delete table inet d2bench"))

    # Said out loud, so nobody believes they were checked.
    checks.append(("unknown", "thermal throttling", "not checked: no unprivileged counter for it on this CPU"))
    checks.append(("unknown", "later activity", "not checked: a program that starts after these checks; "
                   "the summary's spread and the bottleneck field show it afterwards"))
    return checks, advice, facts


def print_preflight(checks, advice):
    for verdict, name, text in checks:
        print(f"preflight {verdict:<7} {name}: {text}")
    for what, command, undo in advice:
        print(f"may run   ({what})\n            {command}\n  undo      {undo}")


# ---- One repetition -----------------------------------------------------------------------------

def new_data_dir(journal):
    """A data folder on the real disk with a copy of data/citizens.csv and, if given, a journal."""
    base = SHARED / "bench"
    base.mkdir(parents=True, exist_ok=True)
    data = Path(tempfile.mkdtemp(prefix="data-", dir=base))
    shutil.copy(harness.CITIZENS, data / "citizens.csv")
    if journal is not None:
        (data / "registrations.log").write_bytes(journal)
    return data


def fs_type(path):
    """The filesystem type of the mount that holds `path` (from /proc/mounts), e.g. btrfs."""
    best, kind = "", "na"
    path = str(Path(path).resolve())
    for line in (read("/proc/mounts") or "").splitlines():
        words = line.split()
        if len(words) > 2 and (path == words[1] or path.startswith(words[1].rstrip("/") + "/")) \
                and len(words[1]) >= len(best):
            best, kind = words[1], words[2]
    return kind


def server_reading(pid):
    """What the kernel knows about the server right now: CPU ticks of the whole process (threads
    that exited included), context switches summed over its threads, memory and thread count."""
    user, sys_ = harness.proc_cpu_ticks(pid)
    ctx = 0
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            for line in (task / "status").read_text().splitlines():
                if line.startswith(("voluntary_ctxt_switches:", "nonvoluntary_ctxt_switches:")):
                    ctx += int(line.split()[1])
        except OSError:
            pass  # a thread ended while we looked
    st = harness.proc_status(pid)
    return {"user": user, "sys": sys_, "ctx": ctx, "rss": st.get("VmRSS", 0), "threads": st.get("Threads", 0)}


def splice(run_line):
    """The generator's result line without its first word, with its `scenario` renamed `request`
    (the bench line has its own `scenario`, the name in SCENARIOS). Returns a list of (key, value)."""
    pairs = []
    for word in run_line.split()[1:]:
        key, _, value = word.partition("=")
        pairs.append(("request" if key == "scenario" else key, value))
    return pairs


def bottleneck(srv_util, gen_util, late, requests, os_limited):
    """Who limited this repetition. `os` comes first: a result with os_limited=1 describes the
    operating system whatever else happened (docs/OS_LIMITS.md)."""
    if os_limited:
        return "os"
    if srv_util >= 0.95:
        return "server"
    if gen_util >= 0.85 or (requests and late > 0.01 * requests):
        return "generator"
    return "none"


def timing(scen, smoke):
    if smoke:
        return SMOKE["warmup"], SMOKE["duration"], SMOKE["count"]
    return scen.get("warmup", 0), scen.get("duration", 0), scen.get("count", 0)


def one_rep(binary, name, plan, journal, smoke=False, env=None):
    """Starts a fresh server, sends the load, stops the server. Returns the list of (key, value)
    that follows `rep=` and `reps=` on the bench line. Never raises for a failed generator: the
    repetition is recorded with failed=1."""
    scen = SCENARIOS[name]
    warmup, duration, count = timing(scen, smoke)
    srv_n = len(plan["server_list"]) if plan else os.cpu_count()
    gen_n = len(plan["gen_list"]) if plan else os.cpu_count()
    # One event loop per server CPU: on one CPU, one loop, like the 1 vCPU reference machine.
    server_env = {"LOOPS": str(srv_n), **(env or {})}
    data = new_data_dir(journal if scen["filled"] else None)
    srv = harness.Server(binary, data, cpus=plan["server"] if plan else None, env=server_env)
    fields = [("server", os.path.relpath(binary, ROOT)), ("loops", server_env["LOOPS"]),
              ("data_fs", fs_type(data))]
    try:
        srv.start()
        before = server_reading(srv.pid)
        if scen["mode"] == "python":
            gen_fields, issued, gen_cpu_s, wall, failed = register_ok(srv, plan, count)
            late, requests, os_limited = 0, issued, 0
        else:
            gen_fields, issued, gen_cpu_s, wall, failed = run_loadgen(srv, scen, plan, warmup, duration)
            g = dict(gen_fields)
            late, requests = int(g.get("late", 0) or 0), int(g.get("requests", 0) or 0)
            os_limited = g.get("os_limited") == "1"
        after = server_reading(srv.pid)
    finally:
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)

    tick_us = 1_000_000 / os.sysconf("SC_CLK_TCK")  # clock ticks per second: never assume 100
    user_us = (after["user"] - before["user"]) * tick_us
    sys_us = (after["sys"] - before["sys"]) * tick_us
    per = max(issued, 1)
    srv_util = (user_us + sys_us) / 1e6 / (wall * srv_n) if wall > 0 else 0.0
    gen_util = gen_cpu_s / (wall * gen_n) if wall > 0 else 0.0
    fields += gen_fields
    fields += [
        ("failed", "1" if failed else "0"),
        ("srv_cpu_user_us", f"{user_us / per:.2f}"),
        ("srv_cpu_sys_us", f"{sys_us / per:.2f}"),
        ("srv_cpu_us", f"{(user_us + sys_us) / per:.2f}"),
        ("srv_util", f"{srv_util:.2f}"),
        ("gen_util", f"{gen_util:.2f}"),
        ("srv_ctxsw", f"{(after['ctx'] - before['ctx']) / per:.2f}"),
        ("srv_rss_kb", str(after["rss"])),
        ("srv_threads", str(after["threads"])),
        ("bottleneck", bottleneck(srv_util, gen_util, late, requests, os_limited)),
    ]
    return fields


def run_loadgen(srv, scen, plan, warmup, duration):
    """The generator on its CPUs. Returns (fields, issued, its CPU seconds, wall seconds, failed)."""
    cmd = (["taskset", "-c", plan["gen"]] if plan else []) + [
        str(LOADGEN), "run", srv.addr, "--scenario", scen["request"],
        "--warmup", str(warmup), "--duration", str(duration)]
    cmd += ["--conns", str(scen["conns"])] if scen["mode"] == "closed" else ["--rate", str(scen["rate"])]
    with tempfile.TemporaryFile() as err:
        start = time.monotonic()
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=err, text=True)
        out = p.stdout.read()
        # wait4 instead of wait: it also returns the child's resource usage. `taskset` replaces
        # itself with the generator (exec), so this is the generator's own CPU time.
        _, status, usage = os.wait4(p.pid, 0)
        wall = time.monotonic() - start
        p.returncode = os.waitstatus_to_exitcode(status)
        p.stdout.close()
        err.seek(0)
        problem = err.read().decode(errors="replace").strip()
    lines = [l for l in out.splitlines() if l.startswith("run ")]
    fields = splice(lines[-1]) if lines else []
    failed = p.returncode != 0 or not lines
    if failed:
        print(f"  generator failed (exit status {p.returncode}): {(lines[-1] if lines else problem)[:300]}")
    issued = int(dict(fields).get("issued", 0) or 0)
    return fields, issued, usage.ru_utime + usage.ru_stime, wall, failed


def post(port, path, form):
    """One POST on a new connection. Returns (status, parsed JSON, milliseconds)."""
    body = urllib.parse.urlencode(form)
    start = time.perf_counter()
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        c.request("POST", path, body, {"Content-Type": "application/x-www-form-urlencoded"})
        r = c.getresponse()
        data = r.read()
    finally:
        c.close()
    ms = (time.perf_counter() - start) * 1000
    try:
        parsed = json.loads(data or b"{}")
    except ValueError:
        parsed = {}
    return r.status, parsed, ms


def register_ok(srv, plan, count):
    """`register-ok`: on an empty state, `count` times register the first person of
    data/citizens.csv on race 21 and cancel with the returned number and code. This process plays
    the client, moved onto the generator's CPUs for the duration."""
    import csv
    with open(harness.CITIZENS, encoding="utf-8") as f:
        c = next(csv.DictReader(f))
    form = {"name": f'{c["first_name"]} {c["last_name"]}', "jmbg": c["jmbg"],
            "email": "bench@example.rs", "race": "21", "shirt": "M"}
    old = os.sched_getaffinity(0)
    if plan:
        os.sched_setaffinity(0, plan["gen_list"])
    reg_ms, cancel_ms, failed, issued = [], [], False, 0
    t0, r0 = time.monotonic(), resource.getrusage(resource.RUSAGE_SELF)
    try:
        for _ in range(count):
            status, d, ms = post(srv.port, "/api/register", form)
            issued += 1
            if status != 201:
                print(f"  register answered {status} {d}")
                failed = True
                break
            reg_ms.append(ms)
            status, d2, ms = post(srv.port, "/api/mine/cancel",
                                  {"num": d["registration"]["num"], "code": d["code"]})
            issued += 1
            if status != 200:
                print(f"  cancel answered {status} {d2}")
                failed = True
                break
            cancel_ms.append(ms)
    finally:
        r1, wall = resource.getrusage(resource.RUSAGE_SELF), time.monotonic() - t0
        os.sched_setaffinity(0, old)
    cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime)
    med = lambda v: f"{statistics.median(v):.2f}" if v else "na"
    top = lambda v: f"{max(v):.2f}" if v else "na"
    fields = [("mode", "python"), ("request", "register-cancel"), ("count", str(count)), ("issued", str(issued)),
              ("requests", str(issued)), ("ok", str(len(reg_ms) + len(cancel_ms))),
              ("register_ms", med(reg_ms)), ("register_max_ms", top(reg_ms)),
              ("cancel_ms", med(cancel_ms)), ("cancel_max_ms", top(cancel_ms))]
    return fields, issued, cpu, wall, failed


# ---- Statistics ---------------------------------------------------------------------------------

def summary(values):
    """(median, min, max, spread %). Spread = (max - min) / median: one sentence to explain, and
    five values are too few for a standard deviation."""
    med = statistics.median(values)
    lo, hi = min(values), max(values)
    spread = (hi - lo) / med * 100 if med else float("inf")
    return med, lo, hi, spread


def separated(a, b):
    """True when every value of b is below every value of a, or every value above."""
    return max(b) < min(a) or min(b) > max(a)


def chance_separated(na, nb):
    """If both servers were equal, every way of choosing which na of the na+nb results belong to A
    would be equally likely; 2 of those ways are separated. 5 against 5: 2 / 252 = 0.8 %."""
    return 2 / math.comb(na + nb, na)


def interleave(reps):
    """A B B A A B B A ...: 2 x reps runs, each side `reps` times, so that a slow drift (the
    laptop warming up) hits both sides equally."""
    pattern = "ABBA"
    return [pattern[i % 4] for i in range(2 * reps)]


def verdict(metric, a, b):
    """One line: better / worse / no measurable difference, for B against A."""
    ma, mb = statistics.median(a), statistics.median(b)
    change = (mb - ma) / ma * 100 if ma else float("inf")
    chance = chance_separated(len(a), len(b))
    if not separated(a, b):
        return (f"no measurable difference (A {fmt(min(a))} .. {fmt(max(a))}, "
                f"B {fmt(min(b))} .. {fmt(max(b))} overlap)")
    if chance >= 0.01:
        return (f"too few repetitions: separated, but {len(a)} against {len(b)} are separated by chance "
                f"{chance * 100:.1f} % of the time when nothing changed; use --reps 5 or more")
    lower = mb < ma
    good = (not lower) if metric in HIGHER_IS_BETTER else lower
    return (f"{'better' if good else 'worse'}, {change:+.1f} % (separated, {len(a)} against {len(b)}; "
            f"by chance {chance * 100:.1f} % of the time)")


def fmt(v):
    return str(int(v)) if float(v).is_integer() else f"{v:.2f}"


def metric_values(rows, metric):
    out = []
    for r in rows:
        if r.get("failed") == "1":
            continue
        try:
            out.append(float(r[metric]))
        except (KeyError, ValueError):
            pass
    return out


def summary_line(name, commit, rows):
    """`cost-poll  d738b4b  5 reps   srv_cpu_us 17.30 [17.11 .. 17.52] spread 2.4 %  ...`, and the
    spread of the first key metric (None when it has no values)."""
    parts, first = [f"{name}  {commit}  {len(rows)} reps"], None
    for i, m in enumerate(KEY_METRICS[SCENARIOS[name]["kind"]] if name in SCENARIOS else []):
        v = metric_values(rows, m)
        if not v:
            parts.append(f"{m} na")
            continue
        med, lo, hi, spread = summary(v)
        if i == 0:
            first = spread
        parts.append(f"{m} {fmt(med)} [{fmt(lo)} .. {fmt(hi)}] spread {spread:.1f} %")
    return "   ".join(parts), first


def print_how(name):
    print("how obtained: median of the repetitions that did not fail, [minimum .. maximum], "
          "spread = (max - min) / median")
    for m in KEY_METRICS[SCENARIOS[name]["kind"]]:
        print(f"  {m}: {HOW[m]}")


# ---- Sessions -----------------------------------------------------------------------------------

def now():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def git_facts():
    def git(*args):
        p = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True)
        return p.stdout.strip() if p.returncode == 0 else ""
    commit = git("rev-parse", "--short", "HEAD") or "na"
    # The log itself is not counted: after a session it is always changed until committed.
    dirty = git("status", "--porcelain", "--", ".", ":(exclude)docs/bench/log.txt")
    return commit, "1" if dirty else "0"


def cpu_model():
    for line in (read("/proc/cpuinfo") or "").splitlines():
        if line.startswith("model name"):
            return line.split(":", 1)[1].strip()
    return platform.processor() or "na"


def as_line(pairs):
    return " ".join(f"{k}={v}" for k, v in pairs)


def log_append(text):
    LOG.parent.mkdir(parents=True, exist_ok=True)
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(text + "\n")


def plan_for(name, smoke):
    """The CPU plan, or None when unpinned (only with --smoke). Exits with status 3 if impossible."""
    try:
        return cpu_plan(SCENARIOS[name]["server_cpus"])
    except PlanError as e:
        if smoke:
            print(f"cpu plan: not pinned ({e})")
            return None
        print(f"refused: {e}")
        sys.exit(REFUSED)


def print_plan(plan):
    if plan:
        print(f"cpu plan: {plan['cores']} physical cores; server on CPU {plan['server']} "
              f"(sibling {plan['idle'] or '-'} left idle), generator on CPUs {plan['gen']}, "
              "core 0 left to the system; both started through taskset -c")


def check_or_exit(names, plans, force):
    """Preflight for every scenario of the session. Returns (quiet, facts); exits with status 3
    when a check refuses and --force was not given."""
    reasons, facts = [], {}
    for name in names:
        checks, advice, f = preflight(plans[name], SCENARIOS[name])
        facts = facts or f
        print(f"preflight for {name}")
        print_preflight(checks, advice)
        reasons += [f"{name}: {n}: {t}" for v, n, t in checks if v == "refuse"]
    if reasons and not force:
        print("\nrefused, nothing was measured. Reasons:")
        for r in reasons:
            print(f"  - {r}")
        print("Fix them (docs/BENCHMARKING.md, \"Before a session\") and start again, or pass --force "
              "to run anyway; the session is then logged with quiet=0.")
        sys.exit(REFUSED)
    return ("0" if reasons else "1"), facts


def session_header(plans, facts, quiet, machine):
    commit, dirty = git_facts()
    plan = next(iter(plans.values()))
    pairs = [("commit", commit), ("dirty", dirty), ("machine", machine), ("kernel", platform.release()),
             ("cpu", '"' + cpu_model() + '"'),
             ("srv_cpus", ";".join(sorted({p["server"] for p in plans.values() if p}))),
             ("gen_cpus", plan["gen"] if plan else "na"),
             ("governor", facts.get("governor", "na")), ("boost", facts.get("boost", "na")),
             ("profile", facts.get("profile", "na")), ("mains", facts.get("mains", "na")),
             ("load1", facts.get("load1", "na")), ("quiet", quiet), ("conntrack", facts.get("conntrack", "na"))]
    return f"# {now()} " + as_line(pairs)


def run_scenarios(names, reps, force, smoke, machine):
    commit = git_facts()[0]
    if smoke:
        reps = 1
        print("SMOKE RUN: one short repetition, no preflight, nothing logged. Its numbers are not results "
              "and must not be quoted anywhere.")
    plans = {n: plan_for(n, smoke) for n in names}
    for n in names:
        print_plan(plans[n])
    quiet, facts = ("0", {}) if smoke else check_or_exit(names, plans, force)
    harness.raise_open_files()
    journal = harness.full_journal(SERVER) if any(SCENARIOS[n]["filled"] for n in names) else None
    if not smoke:
        log_append(session_header(plans, facts, quiet, machine))
    for name in names:
        scen, rows = SCENARIOS[name], []
        for rep in range(1, reps + 1):
            pairs = [("date", now()), ("commit", commit), ("scenario", name), ("rep", str(rep)), ("reps", str(reps))]
            pairs += one_rep(SERVER, name, plans[name], journal, smoke)
            row = dict(pairs)
            rows.append(row)
            line = "bench " + as_line(pairs)
            print(("smoke " if smoke else "") + line)
            if not smoke:
                log_append(line)
            want = {"cost": "none", "peak": "server"}.get(scen["kind"])
            if row["failed"] == "1":
                print(f"  WARNING: repetition {rep} failed; it is kept, not dropped")
            elif want and row["bottleneck"] != want:
                print(f"  WARNING: a {scen['kind']} result is valid only with bottleneck={want}; "
                      f"this one says bottleneck={row['bottleneck']}")
        text, spread = summary_line(name, commit, rows)
        print(("SMOKE, NOT A RESULT: " if smoke else "") + text)
        print_how(name)
        if spread is not None and spread > 10 and not smoke:
            print("NOISY: repeat this session")
            log_append(f"# noisy=1 scenario={name} spread={spread:.1f}")


def parse_env(values):
    out = {}
    for v in values:
        key, eq, value = v.partition("=")
        if not eq:
            sys.exit(f"expected KEY=VALUE, got {v}")
        out[key] = value
    return out


def compare(name, base, reps, force, smoke, a_env, b_env):
    """A = --base (and --a-env), B = .bin/server (and --b-env), alternately A B B A ... in one
    session. Not logged: the verdict block is what goes into a pull request."""
    base = Path(base).resolve()
    if not base.exists():
        sys.exit(f"no such server: {base}")
    if smoke:
        print("SMOKE RUN: short repetitions, no preflight. The verdict below is not a result.")
    plan = plan_for(name, smoke)
    print_plan(plan)
    if not smoke:
        check_or_exit([name], {name: plan}, force)
    harness.raise_open_files()
    journal = harness.full_journal(SERVER) if SCENARIOS[name]["filled"] else None
    sides = {"A": (base, a_env), "B": (SERVER, b_env)}
    rows = {"A": [], "B": []}
    order = interleave(reps)
    print("order: " + " ".join(order))
    for i, side in enumerate(order, 1):
        binary, env = sides[side]
        pairs = [("side", side), ("run", str(i))] + one_rep(binary, name, plan, journal, smoke, env)
        rows[side].append(dict(pairs))
        print(("smoke " if smoke else "") + "compare " + as_line(pairs))
    metric = KEY_METRICS[SCENARIOS[name]["kind"]][0]
    label = lambda s: os.path.relpath(sides[s][0], ROOT) + "".join(f" {k}={v}" for k, v in sides[s][1].items())
    print()
    print(("SMOKE, NOT A RESULT: " if smoke else "") + f"compare {name}  A={label('A')}  B={label('B')}")
    a, b = metric_values(rows["A"], metric), metric_values(rows["B"], metric)
    for side, v in (("A", a), ("B", b)):
        if v:
            med, lo, hi, _ = summary(v)
            print(f"{side} {metric} {fmt(med)} [{fmt(lo)} .. {fmt(hi)}]")
        else:
            print(f"{side} {metric} na (every repetition failed)")
    print("verdict: " + (verdict(metric, a, b) if a and b else "none: a side has no values"))
    print(f"how obtained: {metric} is {HOW[metric]}; median [minimum .. maximum] of each side; the runs "
          "alternated A B B A so that drift hits both sides")


def report(only=None):
    """Markdown table: one row per (commit, scenario), from the most recent session that has it."""
    if not LOG.exists():
        sys.exit(f"no log at {LOG}")
    session, latest = 0, {}
    for line in LOG.read_text(encoding="utf-8").splitlines():
        if line.startswith("# ") and line[2:3].isdigit():
            session += 1
            continue
        if not line.startswith("bench "):
            continue
        row = dict(w.split("=", 1) for w in line.split()[1:] if "=" in w)
        name = row.get("scenario")
        if name not in SCENARIOS or (only and name != only):
            continue
        key = (row.get("commit"), name)
        if key not in latest or latest[key][0] < session:
            latest[key] = (session, [])
        if latest[key][0] == session:
            latest[key][1].append(row)
    print("| commit | scenario | reps | metric: median [min .. max], spread |")
    print("|---|---|---:|---|")
    for (commit, name), (_, rows) in latest.items():
        text, _ = summary_line(name, commit, rows)
        metrics = text.split("   ", 1)[1] if "   " in text else ""
        print(f"| {commit} | {name} | {len(rows)} | {metrics.replace('   ', '<br>')} |")


# ---- Self-test: the parts that decide, without starting anything --------------------------------

def selftest():
    laptop = [f"{2 * (i // 2)}-{2 * (i // 2) + 1}" for i in range(16)]  # Ryzen 7 7735U, lscpu -e
    p = cpu_plan(1, laptop)
    assert (p["server"], p["gen"], p["idle"]) == ("2", "8-15", "3"), p
    p3 = cpu_plan(3, laptop)
    assert (p3["server"], p3["gen"], p3["idle"]) == ("2,4,6", "8-15", "3,5,7"), p3
    for few in (["0", "1", "2"], ["0-1", "0-1", "2-3", "2-3"]):
        try:
            cpu_plan(1, few)
            raise AssertionError("expected a refusal")
        except PlanError:
            pass
    try:
        cpu_plan(3, [str(i) for i in range(6)])  # 6 cores: server 1-3 and generator 3-5 would overlap
        raise AssertionError("expected an overlap refusal")
    except PlanError:
        pass
    assert parse_cpulist("0-2,8") == [0, 1, 2, 8] and format_cpulist([2, 4, 6, 8, 9, 10]) == "2,4,6,8-10"

    med, lo, hi, spread = summary([5, 1, 3, 2, 4])
    assert (med, lo, hi, round(spread, 1)) == (3, 1, 5, 133.3), spread
    assert separated([1, 2, 3], [4, 5, 6]) and not separated([1, 2, 5], [4, 5, 6])
    assert 2 / math.comb(10, 5) < 0.01 and chance_separated(5, 5) == 2 / 252
    assert interleave(5) == list("ABBAABBAAB") and interleave(2) == list("ABBA")
    assert interleave(5).count("A") == 5
    assert verdict("srv_cpu_us", [17.1, 17.3, 17.5, 17.2, 17.4], [12.0, 12.1, 11.9, 12.3, 12.05]).startswith("better, -30.")
    assert verdict("rps", [100, 101, 102, 99, 100], [90, 91, 92, 89, 90]).startswith("worse")
    assert verdict("rps", [100, 101], [110, 111]).startswith("too few")
    assert verdict("srv_cpu_us", [1, 2, 5], [4, 5, 6]).startswith("no measurable")

    assert bottleneck(0.97, 0.2, 0, 100, False) == "server"
    assert bottleneck(0.5, 0.9, 0, 100, False) == "generator"
    assert bottleneck(0.5, 0.2, 2, 100, False) == "generator"
    assert bottleneck(0.97, 0.2, 0, 100, True) == "os"
    assert bottleneck(0.1, 0.2, 1, 100, False) == "none"
    assert splice("run mode=open scenario=state-304 issued=7")[1] == ("request", "state-304")

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        stat_quiet = "cpu  1 1 1 1 0 0 0 0\n" + "".join(f"cpu{c} 100 0 100 10000 0 0 0 0 0 0\n" for c in range(16))

        def tree(mains, governor, load, avail_kb, profile="balanced", conntrack=None):
            def w(rel, text):
                f = root / rel
                f.parent.mkdir(parents=True, exist_ok=True)
                f.write_text(text)
            w("sys/class/power_supply/AC0/type", "Mains\n")
            w("sys/class/power_supply/AC0/online", mains + "\n")
            w("sys/class/power_supply/BAT0/type", "Battery\n")
            for c in range(16):
                w(f"sys/devices/system/cpu/cpu{c}/cpufreq/scaling_governor", governor + "\n")
                w(f"sys/devices/system/cpu/cpu{c}/cpufreq/scaling_max_freq", "2701000\n")
                w(f"sys/devices/system/cpu/cpu{c}/cpufreq/cpuinfo_max_freq", "2701000\n")
            w("sys/devices/system/cpu/cpufreq/boost", "1\n")
            w("sys/firmware/acpi/platform_profile", profile + "\n")
            w("sys/firmware/acpi/platform_profile_choices", "low-power balanced performance\n")
            w("proc/stat", stat_quiet)
            w("proc/vmstat", "pswpin 10\npswpout 20\n")
            w("proc/loadavg", f"{load} 0.10 0.05 1/500 1234\n")
            w("proc/meminfo", f"MemTotal: 14000000 kB\nMemAvailable: {avail_kb} kB\n")
            if conntrack is not None:
                w("proc/sys/net/netfilter/nf_conntrack_max", "262144\n")
                w("proc/sys/net/netfilter/nf_conntrack_count", f"{conntrack}\n")

        def busy_second():  # CPU 9 (a generator CPU) is 50 % busy between the two readings
            (root / "proc/stat").write_text(stat_quiet.replace("cpu9 100 0 100 10000", "cpu9 150 0 150 10100"))

        ok_limits = lambda conns, rate: (0, "limit nofile_soft=1048576 ok\nlimits fail=0 warn=0\n")
        bad_limits = lambda conns, rate: (1, "limit port_range=32768-32800 ports=32 fail too few\nlimits fail=1 warn=0\n")
        scen = SCENARIOS["cost-poll"]

        tree("1", "performance", "0.12", 8_000_000)
        checks, advice, facts = preflight(p, scen, root, pause=lambda: None, limits=ok_limits, env={"LIMITS": "off"})
        refused = [n for v, n, _ in checks if v == "refuse"]
        assert refused == [], checks
        assert facts["mains"] == "1" and facts["governor"] == "performance" and facts["conntrack"] == "0"
        assert any(n == "thermal throttling" and v == "unknown" for v, n, _ in checks)

        shutil.rmtree(root / "sys")
        tree("0", "powersave", "3.50", 500_000, profile="low-power", conntrack=261813)
        checks, advice, facts = preflight(p, scen, root, pause=busy_second, limits=bad_limits, env={"LIMITS": "on"})
        refused = {n for v, n, _ in checks if v == "refuse"}
        assert refused == {"power", "governor", "firmware profile", "idle CPUs", "load", "memory",
                           "os limits", "rate limits", "connection tracking"}, refused
        assert any("CPU 9 50 %" in t for v, n, t in checks if n == "idle CPUs"), checks
        # Every refusal of a setting comes with the command to change it and the command to undo it.
        cmds = " ".join(c + " " + u for _, c, u in advice)
        assert "echo performance | sudo tee /sys/devices/system/cpu/cpu2/cpufreq/scaling_governor" in cmds, cmds
        assert "echo powersave | sudo tee" in cmds and "echo low-power | sudo tee /sys/firmware/acpi/platform_profile" in cmds

        # Nothing readable at all: every check says it could not check, none refuses.
        shutil.rmtree(root / "sys")
        shutil.rmtree(root / "proc")
        checks, _, _ = preflight(p, scen, root, pause=lambda: None, limits=lambda c, r: None, env={"LIMITS": "off"})
        assert not [n for v, n, _ in checks if v == "refuse"], checks
        assert {"power", "governor", "idle CPUs", "load", "memory", "os limits"} <= {n for v, n, _ in checks if v == "unknown"}

    # The log: a session line, its repetitions, then `report` keeps only the latest session of
    # each (commit, scenario). Written to a temporary file, never to docs/bench/log.txt.
    global LOG
    real_log = LOG
    with tempfile.TemporaryDirectory() as tmp:
        LOG = Path(tmp) / "log.txt"
        LOG.write_text(real_log.read_text() if real_log.exists() else "")
        header = session_header({"cost-poll": p}, {"governor": "performance", "mains": "1"}, "1", "laptop")
        assert header.startswith("# 2") and " quiet=1 " in header and "srv_cpus=2 gen_cpus=8-15" in header, header
        assert os.path.expanduser("~") not in header and platform.node() not in header.split()
        lines = [header] + [f"bench date=x commit=abc scenario=cost-poll rep={i} reps=3 srv_cpu_us={v} p50_us=90 p99_us=200"
                            for i, v in ((1, 99), (2, 99), (3, 99))]
        lines += [header] + [f"bench date=x commit=abc scenario=cost-poll rep={i} reps=3 srv_cpu_us={v} p50_us=90 p99_us=200"
                             for i, v in ((1, 17), (2, 18), (3, 19))]
        for line in lines:
            log_append(line)
        import io, contextlib
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            report()
        table = out.getvalue()
        assert "| abc | cost-poll | 3 | srv_cpu_us 18 [17 .. 19] spread 11.1 %" in table, table
    LOG = real_log

    print("bench ok")


# ---- Command line -------------------------------------------------------------------------------

def options(args, flags, valued, repeated=()):
    """A tiny argument parser: returns (positional, {option: value}); exits with status 2 on an
    unknown option."""
    pos, opt = [], {r: [] for r in repeated}
    i = 0
    while i < len(args):
        a = args[i]
        if a in flags:
            opt[a] = True
        elif a in valued or a in repeated:
            if i + 1 >= len(args):
                usage()
            if a in repeated:
                opt[a].append(args[i + 1])
            else:
                opt[a] = args[i + 1]
            i += 1
        elif a.startswith("--"):
            usage()
        else:
            pos.append(a)
        i += 1
    return pos, opt


def usage():
    print(__doc__.split("\n\n")[1], file=sys.stderr)
    sys.exit(2)


def scenario_arg(pos):
    if len(pos) != 1 or pos[0] not in SCENARIOS:
        print(f"unknown scenario; one of: {', '.join(SCENARIOS)}", file=sys.stderr)
        sys.exit(2)
    return pos[0]


def reps_of(opt):
    try:
        reps = int(opt.get("--reps", 5))
    except ValueError:
        usage()
    if reps < 1:
        usage()
    return reps


def main():
    # Line by line, so that a long session can be watched while it runs (and through a pipe).
    sys.stdout.reconfigure(line_buffering=True)
    args = sys.argv[1:]
    if not args:
        usage()
    cmd, rest = args[0], args[1:]
    if cmd == "selftest":
        selftest()
    elif cmd == "list":
        for name, s in SCENARIOS.items():
            if s["mode"] == "python":
                load = f"Python, one client, {s['count']} x register + cancel, empty state"
            else:
                how = f"open loop {s['rate']} req/s" if s["mode"] == "open" else f"closed loop {s['conns']} conns"
                load = f"{how}, {s['request']}, {s['warmup']} + {s['duration']} s, server on {s['server_cpus']} CPU"
            print(f"{name:<19} {s['kind']:<6} {load:<62} {s['about']}")
    elif cmd == "preflight":
        pos, _ = options(rest, set(), set())
        name = scenario_arg(pos)
        plan = plan_for(name, smoke=False)
        print_plan(plan)
        checks, advice, _ = preflight(plan, SCENARIOS[name])
        print_preflight(checks, advice)
        if any(v == "refuse" for v, _, _ in checks):
            sys.exit(REFUSED)
    elif cmd == "run":
        pos, opt = options(rest, {"--force", "--smoke"}, {"--reps", "--machine"})
        run_scenarios([scenario_arg(pos)], reps_of(opt), "--force" in opt, "--smoke" in opt,
                      opt.get("--machine", "laptop"))
    elif cmd == "suite":
        pos, opt = options(rest, {"--force", "--smoke"}, {"--reps", "--machine"})
        if pos:
            usage()
        run_scenarios(SUITE, reps_of(opt), "--force" in opt, "--smoke" in opt, opt.get("--machine", "laptop"))
    elif cmd == "compare":
        pos, opt = options(rest, {"--force", "--smoke"}, {"--reps", "--base"}, ("--a-env", "--b-env"))
        compare(scenario_arg(pos), opt.get("--base", str(SERVER)), reps_of(opt), "--force" in opt,
                "--smoke" in opt, parse_env(opt["--a-env"]), parse_env(opt["--b-env"]))
    elif cmd == "report":
        pos, _ = options(rest, set(), set())
        report(pos[0] if pos else None)
    else:
        usage()


if __name__ == "__main__":
    main()
