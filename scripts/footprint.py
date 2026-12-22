#!/usr/bin/env python3
"""Footprint report: what the executable and the running server are made of.

  ./scripts/dev.sh footprint            builds, then runs `report .bin/server`
  ./scripts/dev.sh footprint symbols    builds an unstripped copy, then runs `symbols` on it
  ./scripts/dev.sh footprint conn [N]   builds, then runs `conn .bin/server N` (default 10,000)

  python3 scripts/footprint.py report  BINARY
  python3 scripts/footprint.py symbols BINARY
  python3 scripts/footprint.py conn    BINARY [N]

`report` prints one `key value unit` line per number, in three blocks (executable, process at
start, process after a fixed amount of work). The keys are fixed: other scripts parse them.
`conn` measures the memory one open connection costs, in the kernel and in the server.
See docs/FOOTPRINT.md for what each key means. It needs nothing but the Python standard library.
"""
import http.client
import os
import resource
import socket
import statistics
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# The server is started with the Server class of the end-to-end test, so both start it the same
# way (empty environment, free port). Importing it must not leave a __pycache__ behind.
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / "test"))
from e2e import Server  # noqa: E402

MIB = 1024 * 1024


def line(key, value, unit="", meaning=""):
    print(f"{key:<26} {value:>9} {unit:<3} {meaning}".rstrip())


# ---------------------------------------------------------------- executable

SHF_WRITE, SHF_ALLOC, SHF_EXECINSTR = 0x1, 0x2, 0x4
SHT_NOBITS = 8                      # occupies memory but no bytes in the file (.bss, .tbss)
RELOCATION_TYPES = (4, 9, 19)       # SHT_RELA, SHT_REL, SHT_RELR
UNWIND = (".eh_frame", ".eh_frame_hdr", ".gcc_except_table")


def sections(path):
    """Yields (name, type, flags, size) for every section of a 64-bit little-endian ELF file."""
    data = Path(path).read_bytes()
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        sys.exit(f"{path}: not a 64-bit little-endian ELF file")
    shoff, = struct.unpack_from("<Q", data, 0x28)
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3A)
    table = []
    for i in range(shnum):
        # name offset (4), type (4), flags (8), address (8), file offset (8), size (8)
        table.append(struct.unpack_from("<IIQQQQ", data, shoff + i * shentsize))
    names_offset = table[shstrndx][4]
    for name_off, stype, flags, _addr, _off, size in table:
        start = names_offset + name_off
        name = data[start:data.index(b"\0", start)].decode()
        yield name, stype, flags, size


def executable_block(binary, shown):
    parts = {"text": 0, "rodata": 0, "unwind": 0, "reloc": 0, "other": 0}
    for name, stype, flags, size in sections(binary):
        if not flags & SHF_ALLOC or stype == SHT_NOBITS:
            continue                        # not loaded from the file
        if flags & SHF_EXECINSTR:
            parts["text"] += size
        elif name == ".rodata":
            parts["rodata"] += size
        elif name in UNWIND:
            parts["unwind"] += size
        elif stype in RELOCATION_TYPES:
            parts["reloc"] += size
        else:
            parts["other"] += size
    file_size = os.stat(binary).st_size
    loaded = sum(parts.values())
    cross_check_with_size(binary, loaded)
    print(f"executable {shown}")
    line("exe.file", file_size, "B", "file size")
    line("exe.loaded", loaded, "B", "sum of the five lines below")
    line("exe.text", parts["text"], "B", "loaded sections with the executable flag")
    line("exe.rodata", parts["rodata"], "B", "the section named .rodata")
    line("exe.unwind", parts["unwind"], "B", ".eh_frame + .eh_frame_hdr + .gcc_except_table")
    line("exe.reloc", parts["reloc"], "B", "loaded relocation sections")
    line("exe.other", parts["other"], "B", "every other loaded section")
    line("exe.not_loaded", file_size - loaded, "B", "exe.file - exe.loaded")


def cross_check_with_size(binary, loaded):
    """`size` (binutils) prints text, data, bss; text + data is what is loaded from the file."""
    if shutil.which("size") is None:
        return
    out = subprocess.run(["size", str(binary)], capture_output=True, text=True, check=True).stdout
    text, data = (int(v) for v in out.splitlines()[1].split()[:2])
    if text + data != loaded:
        sys.exit(f"exe.loaded is {loaded}, but `size` says text + data = {text + data}")


# ---------------------------------------------------------------- process

def kb_fields(path):
    """`Name:   123 kB` lines of a /proc file as a dict of integers."""
    out = {}
    for row in Path(path).read_text().splitlines():
        name, _, rest = row.partition(":")
        value = rest.split()
        if value and value[0].isdigit():
            out[name] = int(value[0])
    return out


def classify(binary):
    """Returns a function that names the `map.*` bucket of one smaps mapping."""
    exe = os.path.realpath(binary)

    def bucket(path, perms, start, size):
        # glibc can name anonymous mappings `[anon: ...]`; they are still anonymous.
        if path.startswith("[anon"):
            path = ""
        if path == exe:
            return "map.exe", None
        if path:
            base = os.path.basename(path)
            if base.startswith("libc.so") or base.startswith("libc-"):
                return "map.libc", None
            if path == "[heap]":
                return "map.heap_main", None
            if path == "[stack]":
                return "map.stacks", "map.stacks.reserved"
            return "map.other_files", None     # other files and [vdso], [vvar], [vsyscall]
        if perms.startswith("---"):
            # Address space reserved and never usable as it is: an arena's untouched tail
            # (64 MiB minus what is in use) or a guard page.
            return "map.other_anon", ("map.heap_arenas.reserved" if size > 30 * MIB else None)
        if "w" in perms and start % (64 * MIB) == 0:
            # The C library aligns each thread arena to 64 MiB.
            return "map.heap_arenas", "map.heap_arenas.reserved"
        if "w" in perms and size >= MIB:
            return "map.stacks", "map.stacks.reserved"
        return "map.other_anon", None

    return bucket


RESIDENT = ("map.exe", "map.libc", "map.other_files", "map.heap_main", "map.heap_arenas",
            "map.stacks", "map.other_anon")


def process_numbers(pid, bucket):
    status = kb_fields(f"/proc/{pid}/status")
    rollup = kb_fields(f"/proc/{pid}/smaps_rollup")
    maps = {k: 0 for k in RESIDENT}
    reserved = {"map.heap_arenas.reserved": 0, "map.stacks.reserved": 0}
    current = None
    for row in Path(f"/proc/{pid}/smaps").read_text().splitlines():
        fields = row.split()
        if "-" in fields[0] and not fields[0].endswith(":"):
            # Header: start-end perms offset dev inode [path]
            lo, hi = (int(x, 16) for x in fields[0].split("-"))
            path = " ".join(fields[5:]).removesuffix(" (deleted)")
            current, extra = bucket(path, fields[1], lo, hi - lo)
            if extra:
                reserved[extra] += (hi - lo) // 1024
        elif fields[0] == "Rss:":
            maps[current] += int(fields[1])
    # Rss, anonymous and file-backed come from smaps_rollup, the same page-table walk as the
    # mapping lines. VmRSS in /proc/<pid>/status comes from per-CPU counters that the kernel
    # updates lazily, so it can differ from the walk by a few pages.
    rss = rollup["Rss"]
    anon = rollup["Anonymous"]
    total = sum(maps.values())
    if total != rss:
        # smaps and smaps_rollup are two reads a moment apart, and a running server touches
        # pages in between. Report the per-mapping walk, which is what the lines below show.
        print(f"note: smaps_rollup said {rss} kB, the per-mapping walk {total} kB; using the walk",
              file=sys.stderr)
        rss = total
    return {
        "proc.threads": (status["Threads"], ""),
        "proc.vm_size": (status["VmSize"], "kB"),
        "proc.rss": (rss, "kB"),
        "proc.rss_anon": (anon, "kB"),
        "proc.rss_file": (rss - anon, "kB"),
        "proc.pss": (rollup["Pss"], "kB"),
        "map.exe": (maps["map.exe"], "kB"),
        "map.libc": (maps["map.libc"], "kB"),
        "map.other_files": (maps["map.other_files"], "kB"),
        "map.heap_main": (maps["map.heap_main"], "kB"),
        "map.heap_arenas": (maps["map.heap_arenas"], "kB"),
        "map.heap_arenas.reserved": (reserved["map.heap_arenas.reserved"], "kB"),
        "map.stacks": (maps["map.stacks"], "kB"),
        "map.stacks.reserved": (reserved["map.stacks.reserved"], "kB"),
        "map.other_anon": (maps["map.other_anon"], "kB"),
    }


# What a desktop browser sends, about 150 bytes besides the request line and Host.
BROWSER_HEADERS = {
    "User-Agent": "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
    "Accept": "*/*",
    "Accept-Language": "sr-RS,sr;q=0.9,en;q=0.5",
    "Accept-Encoding": "gzip, deflate, br",
}
CLIENTS, PER_CLIENT = 16, 64


def warm_up(port):
    """A fixed amount of work, not a benchmark: 16 clients, 64 requests each, each on a new
    connection; every fourth one is GET /, the rest GET /api/state."""
    errors = []

    def client():
        for i in range(PER_CLIENT):
            path = "/" if i % 4 == 0 else "/api/state"
            try:
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                conn.request("GET", path, headers=BROWSER_HEADERS)
                r = conn.getresponse()
                r.read()
                conn.close()
                if r.status != 200:
                    errors.append(f"GET {path}: {r.status}")
            except OSError as e:
                errors.append(f"GET {path}: {e}")

    threads = [threading.Thread(target=client) for _ in range(CLIENTS)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if errors:
        sys.exit(f"{len(errors)} of {CLIENTS * PER_CLIENT} requests failed, first: {errors[0]}")


def report(shown):
    binary = Path(shown).resolve()
    executable_block(binary, shown)
    bucket = classify(binary)
    data = Path(tempfile.mkdtemp(prefix="marathon-footprint-"))
    srv = None
    try:
        shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
        srv = Server(binary, data)
        srv.start()
        start = process_numbers(srv.proc.pid, bucket)
        print("process at start")
        for key, (value, unit) in start.items():
            line(key, value, unit)
        warm_up(srv.port)
        warm = process_numbers(srv.proc.pid, bucket)
        print(f"process after {CLIENTS * PER_CLIENT} requests")
        for key in ("proc.rss", "proc.rss_anon", "map.heap_main", "map.heap_arenas", "map.stacks"):
            value, unit = warm[key]
            line("warm." + key, value, unit)
    finally:
        if srv is not None and srv.proc is not None:
            srv.proc.kill()
            srv.proc.wait(timeout=5)
        shutil.rmtree(data, ignore_errors=True)


# ---------------------------------------------------------------- memory per connection

PAGE = os.sysconf("SC_PAGE_SIZE")
# Message sizes for `conn.kernel.queued.<size>` (docs/FOOTPRINT.md says where each comes from):
# a 304 answer, a browser request, the state, the page compressed, the page as it is today.
QUEUED_SIZES = (74, 500, 2800, 13751, 35277)
# Closing with SO_LINGER {on, 0 s} sends a reset instead of the usual goodbye, so no socket
# lingers in TIME_WAIT. Otherwise every round would leave N client ports blocked for a minute,
# and four rounds of 10,000 would run out of the 28,000 local ports.
RESET_ON_CLOSE = struct.pack("ii", 1, 0)


def sysctl(name):
    return Path("/proc/sys/net/ipv4/" + name).read_text().split()


def meminfo():
    """Slab and SUnreclaim from /proc/meminfo, in bytes."""
    kb = kb_fields("/proc/meminfo")
    return kb["Slab"] * 1024, kb["SUnreclaim"] * 1024


def sockstat_tcp():
    """The `TCP:` line of /proc/net/sockstat as a dict: inuse, orphan, tw, alloc, mem (pages)."""
    for row in Path("/proc/net/sockstat").read_text().splitlines():
        if row.startswith("TCP:"):
            f = row.split()[1:]
            return {f[i]: int(f[i + 1]) for i in range(0, len(f), 2)}
    sys.exit("/proc/net/sockstat has no TCP line")


def close_all(socks):
    for s in socks:
        try:
            s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, RESET_ON_CLOSE)
        except OSError:
            pass                            # already reset by the other end
        s.close()
    socks.clear()


def wait_for_sockets(target, seconds=10.0):
    """Waits until the kernel's count of TCP sockets in use is back near `target`."""
    deadline = time.monotonic() + seconds
    while sockstat_tcp()["inuse"] > target + 20 and time.monotonic() < deadline:
        time.sleep(0.05)


def open_pairs(n, socks):
    """Opens n loopback connections to a listener of our own and accepts each one, so that this
    process holds both ends. Returns (clients, accepted); every socket is also put into `socks`
    (the listener first) so the caller can close everything, also on failure."""
    listener = socket.socket()
    socks.append(listener)
    listener.bind(("127.0.0.1", 0))
    listener.listen(128)
    addr = listener.getsockname()
    clients, accepted = [], []
    for _ in range(n):
        # One connect, one accept: the backlog never fills, so no handshake is ever retried.
        c = socket.create_connection(addr)
        socks.append(c)
        clients.append(c)
        a, _ = listener.accept()
        socks.append(a)
        accepted.append(a)
    listener.close()                        # the accepted sockets do not need it
    return clients, accepted


def kernel_idle(n, rounds=3):
    """Growth of Slab per established, idle connection, both ends together."""
    slab, unreclaim = [], []
    for _ in range(rounds):
        socks = []
        try:
            start_inuse = sockstat_tcp()["inuse"]
            before = meminfo()
            open_pairs(n, socks)
            after = meminfo()
            slab.append((after[0] - before[0]) / n)
            unreclaim.append((after[1] - before[1]) / n)
        finally:
            close_all(socks)
        wait_for_sockets(start_inuse)
    return slab, unreclaim


def drain(sock, size):
    """Reads exactly `size` bytes that are already waiting."""
    left = size
    while left:
        chunk = sock.recv(min(left, 65536))
        if not chunk:
            break
        left -= len(chunk)


def kernel_queued(n):
    """TCP buffer memory per connection while one message of each size waits unread.
    Returns {size: bytes per connection}."""
    out = {}
    socks = []
    try:
        clients, accepted = open_pairs(n, socks)
        for c in clients:
            # A queued message must never block us: the receive window is far larger than the
            # largest message, but if it is not, fail after a few seconds instead of hanging.
            c.settimeout(5)
        for size in QUEUED_SIZES:
            message = b"x" * size
            time.sleep(0.2)                 # let the previous drain settle
            before = sockstat_tcp()["mem"]
            for c in clients:
                c.sendall(message)
            time.sleep(0.2)                 # every byte acknowledged, so only the receiver holds it
            after = sockstat_tcp()["mem"]
            out[size] = (after - before) * PAGE / n
            for a in accepted:
                drain(a, size)
    finally:
        start_inuse = sockstat_tcp()["inuse"] - len(socks)
        close_all(socks)
        wait_for_sockets(start_inuse)
    return out


def rss_anon_kb(pid):
    return kb_fields(f"/proc/{pid}/status")["RssAnon"]


def server_idle(binary, n):
    """Growth of the server's RssAnon per connection held open and silent.
    Returns (bytes per connection still open, number still open)."""
    data = Path(tempfile.mkdtemp(prefix="marathon-footprint-"))
    srv = None
    socks = []
    try:
        shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
        srv = Server(binary, data)
        srv.start()
        time.sleep(0.2)
        before = rss_anon_kb(srv.proc.pid)
        for _ in range(n):
            socks.append(socket.create_connection(("127.0.0.1", srv.port)))
        time.sleep(1)
        still_open = 0
        for s in socks:
            s.setblocking(False)
            try:
                if s.recv(1) == b"":
                    continue                # the server closed it
            except BlockingIOError:
                pass                        # nothing to read and not closed: still open
            except OSError:
                continue                    # reset by the server
            still_open += 1
        after = rss_anon_kb(srv.proc.pid)
        per_conn = (after - before) * 1024 / still_open if still_open else 0
        return per_conn, still_open
    finally:
        close_all(socks)
        if srv is not None and srv.proc is not None:
            srv.proc.kill()
            srv.proc.wait(timeout=5)
        shutil.rmtree(data, ignore_errors=True)


def conn(shown, n):
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    # Raising the soft limit up to the hard one needs no privilege and changes only this process
    # and the server it starts. The hard limit itself is left alone.
    if soft != hard:
        resource.setrlimit(resource.RLIMIT_NOFILE, (hard, hard))
    nofile = resource.getrlimit(resource.RLIMIT_NOFILE)[0]
    if nofile != resource.RLIM_INFINITY and nofile < 2 * n + 100:
        lowered = (nofile - 100) // 2
        print(f"note: the open file limit is {nofile}, so N is lowered from {n} to {lowered}")
        n = lowered
    print(f"memory per connection, N = {n}, Linux {os.uname().release}")
    line("kernel.tcp_rmem", " ".join(sysctl("tcp_rmem")), "B", "min, start, max of one receive buffer")
    line("kernel.tcp_wmem", " ".join(sysctl("tcp_wmem")), "B", "min, start, max of one send buffer")
    line("kernel.tcp_mem", " ".join(sysctl("tcp_mem")), "pg", "all TCP buffers: low, pressure, max")
    line("limit.nofile", nofile, "", f"open files per process (hard limit {hard})")

    slab, unreclaim = kernel_idle(n)
    line("conn.kernel.idle", round(statistics.median(slab)), "B",
         "Slab growth per connection, both ends; rounds " + ", ".join(str(round(v)) for v in slab))
    line("conn.kernel.idle.unreclaim", round(statistics.median(unreclaim)), "B",
         "SUnreclaim growth, same rounds " + ", ".join(str(round(v)) for v in unreclaim))

    for size, per_conn in kernel_queued(n).items():
        line(f"conn.kernel.queued.{size}", round(per_conn), "B",
             f"sockstat mem growth per connection, {size} B waiting unread")

    per_conn, still_open = server_idle(Path(shown).resolve(), n)
    line("conn.server.idle", round(per_conn), "B",
         f"RssAnon growth per silent connection, still open {still_open} of {n}")


# ---------------------------------------------------------------- symbols

# Checked in this order: the first group whose pattern occurs in the demangled name wins.
GROUPS = [
    ("this project", ("d2_web_server",)),
    ("backtrace symbolizer", ("gimli", "addr2line", "miniz_oxide", "rustc_demangle", "backtrace",
                              "object::")),
    ("formatting", ("core::fmt", "fmt::")),
    ("Unicode and case", ("unicode", "to_lowercase", "to_uppercase")),
    ("anonymous data", ()),          # names starting with `anon.`, see group_of
    ("rest of std", ("std::", "core::", "alloc::", "hashbrown")),
    ("other", ()),
]
CODE_TYPES = "tTwWi"


def group_of(name):
    for group, patterns in GROUPS:
        if group == "anonymous data":
            if name.startswith("anon."):
                return group
        elif any(p in name for p in patterns):
            return group
    return "other"


def symbols(binary):
    if shutil.which("nm") is None:
        print("nm is missing (it comes with binutils)", file=sys.stderr)
        sys.exit(2)
    out = subprocess.run(["nm", "-S", "--size-sort", "-C", str(binary)],
                         capture_output=True, text=True, check=True).stdout
    code = {g: 0 for g, _ in GROUPS}
    data = {g: 0 for g, _ in GROUPS}
    ours = []
    for row in out.splitlines():
        parts = row.split(maxsplit=3)
        if len(parts) < 4:
            continue
        _addr, size, kind, name = parts
        if kind in "bB":
            continue                    # zero-initialised: no bytes in the file
        size = int(size, 16)
        group = group_of(name)
        (code if kind in CODE_TYPES else data)[group] += size
        if group == "this project":
            ours.append((size, kind, name))
    print(f"symbols {binary}")
    print(f"{'group':<22} {'code B':>9} {'data B':>9}")
    for group, _ in GROUPS:
        print(f"{group:<22} {code[group]:>9} {data[group]:>9}")
    print(f"{'total':<22} {sum(code.values()):>9} {sum(data.values()):>9}")
    print()
    print("largest symbols of this project")
    for size, kind, name in sorted(ours, reverse=True)[:25]:
        print(f"{size:>9} {kind} {name}")


def main():
    args = sys.argv[1:]
    if not (len(args) == 2 and args[0] in ("report", "symbols")
            or len(args) in (2, 3) and args[0] == "conn"):
        sys.exit("usage: footprint.py report|symbols BINARY, or footprint.py conn BINARY [N]")
    if not Path(args[1]).exists():
        sys.exit(f"{args[1]} does not exist. Run ./scripts/dev.sh footprint, which builds it.")
    if args[0] == "conn":
        conn(args[1], int(args[2]) if len(args) == 3 else 10000)
    else:
        (report if args[0] == "report" else symbols)(args[1])


if __name__ == "__main__":
    main()
