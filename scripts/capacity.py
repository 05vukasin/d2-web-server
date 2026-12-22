#!/usr/bin/env python3
"""Cost of one visitor and the capacity it leaves: how many visits per second the link, the
processor and the memory each allow, and which of them runs out first.

    python3 scripts/capacity.py [--set symbol=value]... [--selftest]

The inputs live in docs/cost_inputs.tsv, one symbol per line, each marked as measured, estimate,
assumption, bound or placeholder. `--set` overrides an input for a "what if" question. The
formulas are the ones in docs/COST_MODEL.md, one function each, under the same names.
Only the standard library is used.
"""
import math
import os
import sys

TABLE = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "docs", "cost_inputs.tsv"))
KINDS = ("measured", "estimate", "assumption", "bound", "placeholder")


def fail(message):
    """Bad input is a usage error: a clear message and exit status 2."""
    print("capacity: " + message, file=sys.stderr)
    sys.exit(2)


def load(path):
    """Reads the table into {symbol: value} and {symbol: kind}."""
    values, kinds = {}, {}
    with open(path, encoding="utf-8") as f:
        lines = f.read().splitlines()
    if not lines or lines[0].split("\t") != ["symbol", "value", "unit", "kind", "source"]:
        fail(path + ": the first line must be: symbol value unit kind source (tab-separated)")
    for number, line in enumerate(lines[1:], start=2):
        if not line.strip():
            continue
        cols = line.split("\t")
        if len(cols) != 5:
            fail("%s:%d: expected 5 tab-separated columns, found %d" % (path, number, len(cols)))
        symbol, value, _unit, kind, _source = cols
        if kind not in KINDS:
            fail("%s:%d: kind %r is not one of %s" % (path, number, kind, ", ".join(KINDS)))
        try:
            values[symbol] = float(value)
        except ValueError:
            fail("%s:%d: %s: %r is not a number" % (path, number, symbol, value))
        kinds[symbol] = kind
    return values, kinds


# The inputs the formulas read. Every one must be in the table.
NEEDED = (
    "visit_requests visit_minutes poll_period_s visible_share req_bytes page_resp_bytes "
    "state_resp_bytes poll_resp_bytes packets_fixed tcpip_header_bytes syn_extra_bytes "
    "mss_payload link_mbit_down link_mbit_up rtt_ms client_kbit cpu_us_page cpu_us_state "
    "cpu_us_poll cpu_target_util ram_mb os_reserved_mb rss_idle_kb kernel_bytes_per_conn "
    "user_bytes_per_conn tw_bytes max_tw_buckets max_orphans"
).split()


# ---- One exchange of r response bytes on a fresh connection --------------------------------
# A small exchange is 10 packets, five each way; every further data segment adds one packet
# down and, because the receiver acknowledges every second segment, half a packet up.

def segments(i, r): return max(1, math.ceil(r / i["mss_payload"]))
def down(i, r): return r + i["tcpip_header_bytes"] * (5 + segments(i, r) - 1) + i["syn_extra_bytes"] / 2
def up(i, r): return i["req_bytes"] + i["tcpip_header_bytes"] * (5 + (segments(i, r) - 1) / 2) + i["syn_extra_bytes"] / 2
def packets(i, r): return i["packets_fixed"] + (segments(i, r) - 1) * 1.5


# ---- One visit --------------------------------------------------------------------------------

def polls(i): return i["visit_minutes"] * 60 * i["visible_share"] / i["poll_period_s"]


def kinds(i):
    """[(name, count per visit, response bytes, CPU microseconds)]: the requests of one visit."""
    out = [("page", 1, i["page_resp_bytes"], i["cpu_us_page"])]
    if i["visit_requests"] >= 2:
        out.append(("state", 1, i["state_resp_bytes"], i["cpu_us_state"]))
    out.append(("poll", polls(i), i["poll_resp_bytes"], i["cpu_us_poll"]))
    return out


def visit_down(i): return sum(n * down(i, r) for _, n, r, _ in kinds(i))
def visit_up(i): return sum(n * up(i, r) for _, n, r, _ in kinds(i))
def visit_cpu_s(i): return sum(n * cpu / 1e6 for _, n, _, cpu in kinds(i))
def visit_reqs(i): return sum(n for _, n, _, _ in kinds(i))


# ---- Memory: how long each connection lives on the server (Little's law) ----------------------
# One round trip for the handshake, one for request and response, plus the time a slow client
# needs to drain the response; meanwhile the kernel holds on average half of it.

def T(i, r): return 2 * i["rtt_ms"] / 1000 + r * 8 / (i["client_kbit"] * 1000)
def in_flight(i): return sum(n * T(i, r) for _, n, r, _ in kinds(i))
def mem_per_rate(i): return in_flight(i) * (i["kernel_bytes_per_conn"] + i["user_bytes_per_conn"]) + sum(n * T(i, r) * r / 2 for _, n, r, _ in kinds(i))
def mem_avail(i): return (i["ram_mb"] - i["os_reserved_mb"]) * 2**20 - i["rss_idle_kb"] * 1024 - i["max_tw_buckets"] * i["tw_bytes"]


# ---- Limits: new visits per second each resource allows ---------------------------------------

def limit_down(i): return i["link_mbit_down"] * 1e6 / 8 / visit_down(i)
def limit_up(i): return i["link_mbit_up"] * 1e6 / 8 / visit_up(i)
def limit_cpu(i): return i["cpu_target_util"] / visit_cpu_s(i) if visit_cpu_s(i) > 0 else math.inf
def limit_memory(i): return mem_avail(i) / mem_per_rate(i)
def limit_orphans(i): return i["max_orphans"] / in_flight(i)


def limits(i):
    return {"down": limit_down(i), "up": limit_up(i), "cpu": limit_cpu(i),
            "memory": limit_memory(i), "orphans": limit_orphans(i)}


def binding(i):
    """The resource that runs out first, and the rate of new visits it allows."""
    name = min(limits(i).items(), key=lambda kv: kv[1])[0]
    return name, limits(i)[name]


def rate(i): return binding(i)[1]
def visitors(i): return rate(i) * i["visit_minutes"] * 60
def requests_s(i): return rate(i) * visit_reqs(i)


# ---- Report ------------------------------------------------------------------------------------

def fmt(x, places=1):
    return "inf" if x == math.inf else "{:,.{}f}".format(x, places)


def report(i, kind_of):
    out = ["# Capacity report", "", "## 1. One exchange (fresh connection)", "",
           "| Kind | Response bytes | Segments | Bytes down | Bytes up | Packets |",
           "|---|---:|---:|---:|---:|---:|"]
    for name, _, r, _ in kinds(i):
        out.append("| %s | %s | %d | %s | %s | %s |" % (name, fmt(r, 0), segments(i, r), fmt(down(i, r)), fmt(up(i, r)), fmt(packets(i, r))))
    out += ["", "## 2. One visit (%s minutes, %s polls)" % (fmt(i["visit_minutes"], 0), fmt(polls(i))), "",
            "| Requests | Bytes down | Bytes up | CPU microseconds |", "|---:|---:|---:|---:|",
            "| %s | %s | %s | %s |" % (fmt(visit_reqs(i)), fmt(visit_down(i)), fmt(visit_up(i)), fmt(visit_cpu_s(i) * 1e6)),
            "", "## 3. One minute of an open tab", ""]
    per_min = 60 * i["visible_share"] / i["poll_period_s"]
    r = i["poll_resp_bytes"]
    out += ["| Requests | Bytes down | Bytes up | CPU microseconds | Memory held between polls |",
            "|---:|---:|---:|---:|---:|",
            "| %s | %s | %s | %s | 0 (no connection stays open) |" % (fmt(per_min), fmt(per_min * down(i, r)), fmt(per_min * up(i, r)), fmt(per_min * i["cpu_us_poll"])),
            "", "## 4. Limits (new visits per second)", "",
            "| Resource | Visits per second |", "|---|---:|"]
    name, best = binding(i)
    for resource, value in limits(i).items():
        out.append("| %s | %s%s |" % (resource, fmt(value), " (binding)" if resource == name else ""))
    out += ["", "Binding resource: **%s**, %s new visits per second; %s visitors present at the same time "
            "(Little's law: rate x %s minutes); %s requests per second." % (name, fmt(best), fmt(visitors(i), 0), fmt(i["visit_minutes"], 0), fmt(requests_s(i), 0)),
            "", "Connections in flight per (visit per second): %s; memory per (visit per second): %s bytes; "
            "memory available: %s bytes." % (fmt(in_flight(i), 4), fmt(mem_per_rate(i), 0), fmt(mem_avail(i), 0)),
            "", "## 5. Warnings", "",
            "These inputs are not measurements; any limit that depends on them is illustrative:", ""]
    for symbol, kind in kind_of.items():
        if kind in ("placeholder", "estimate"):
            out.append("- `%s` = %s (%s)" % (symbol, fmt(i[symbol], 2).rstrip("0").rstrip("."), kind))
    return "\n".join(out)


# ---- Self-test ---------------------------------------------------------------------------------

def check(label, got, want, errors):
    if abs(got - want) > 0.5:
        errors.append("%s: got %.4f, expected %s" % (label, got, want))


# The inputs the expected values below were computed from, where the table has since replaced
# them by measurements (docs/STATE-PROTOCOL.md, "Measured"). The self-test checks the formulas, so
# it keeps these; the report uses the table.
PINNED = {"visit_requests": 2, "poll_period_s": 15, "req_bytes": 450, "page_resp_bytes": 35277}


def selftest(base):
    errors = []
    base = {**base, **PINNED}
    i = dict(base)
    for r, d, u in ((35277, 36793, 1342), (2804, 3124, 744), (74, 342, 718)):
        check("down(%d)" % r, down(i, r), d, errors)
        check("up(%d)" % r, up(i, r), u, errors)
    check("segments(35277)", segments(i, 35277), 25, errors)
    check("visit requests", visit_reqs(i), 22, errors)
    check("visit down", visit_down(i), 46455, errors)
    check("visit up", visit_up(i), 16446, errors)
    check("visit cpu us", visit_cpu_s(i) * 1e6, 880, errors)
    per_min = 60 * i["visible_share"] / i["poll_period_s"]
    check("minute down", per_min * down(i, i["poll_resp_bytes"]), 1312, errors)
    check("minute up", per_min * up(i, i["poll_resp_bytes"]), 2872, errors)
    if abs(in_flight(i) - 2.0741) > 0.0005:
        errors.append("in_flight: got %.6f, expected 2.0741" % in_flight(i))
    check("mem_per_rate", mem_per_rate(i), 14876, errors)
    check("mem_avail", mem_avail(i), 807297024, errors)
    for name, want in (("down", 269.1), ("up", 760.1), ("cpu", 795.5), ("memory", 54269), ("orphans", 1974.9)):
        check("limit " + name, limits(i)[name], want, errors)
    if binding(i)[0] != "down":
        errors.append("binding: got %s, expected down" % binding(i)[0])
    check("visitors", visitors(i), 80723, errors)
    check("requests per second", requests_s(i), 5920, errors)

    j = dict(base, visit_requests=1, page_resp_bytes=12549)
    check("state inline: visit down", visit_down(j), 19793, errors)
    check("state inline: limit down", limit_down(j), 631.5, errors)
    check("state inline: visitors", visitors(j), 189461, errors)

    k = dict(base, poll_period_s=60)
    check("poll 60 s: visit requests", visit_reqs(k), 7, errors)
    check("poll 60 s: limit down", limit_down(k), 301.0, errors)

    k = dict(base, link_mbit_down=1000)
    if binding(k)[0] != "up":
        errors.append("1000 Mbit/s down: binding %s, expected up" % binding(k)[0])

    if errors:
        print("capacity FAILED\n  " + "\n  ".join(errors))
        sys.exit(1)
    print("capacity ok")


def main(argv):
    values, kind_of = load(TABLE)
    missing = [s for s in NEEDED if s not in values]
    if missing:
        fail("missing from %s: %s" % (TABLE, ", ".join(missing)))
    do_selftest = False
    args = list(argv)
    while args:
        arg = args.pop(0)
        if arg == "--selftest":
            do_selftest = True
        elif arg == "--set" or arg.startswith("--set="):
            pair = arg[len("--set="):] if arg.startswith("--set=") else (args.pop(0) if args else "")
            symbol, sep, value = pair.partition("=")
            if not sep:
                fail("--set needs symbol=value, got %r" % pair)
            if symbol not in values:
                fail("--set: unknown symbol %r (see %s)" % (symbol, TABLE))
            try:
                values[symbol] = float(value)
            except ValueError:
                fail("--set %s: %r is not a number" % (symbol, value))
        else:
            fail("unknown argument %r; usage: capacity.py [--set symbol=value]... [--selftest]" % arg)
    if do_selftest:
        # The self-test always uses the table as committed; overrides would change the expected values.
        selftest(load(TABLE)[0])
    else:
        print(report(values, kind_of))


if __name__ == "__main__":
    main(sys.argv[1:])
