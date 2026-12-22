#!/usr/bin/env python3
"""Footprint report: what the executable and the running server are made of.

  ./scripts/dev.sh footprint            builds, then runs `report .bin/server`
  ./scripts/dev.sh footprint symbols    builds an unstripped copy, then runs `symbols` on it

  python3 scripts/footprint.py report  BINARY
  python3 scripts/footprint.py symbols BINARY

`report` prints one `key value unit` line per number, in three blocks (executable, process at
start, process after a fixed amount of work). The keys are fixed: other scripts parse them.
See docs/FOOTPRINT.md for what each key means. It needs nothing but the Python standard library.
"""
import http.client
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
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
    if len(sys.argv) != 3 or sys.argv[1] not in ("report", "symbols"):
        sys.exit("usage: footprint.py report|symbols BINARY")
    if not Path(sys.argv[2]).exists():
        sys.exit(f"{sys.argv[2]} does not exist. Run ./scripts/dev.sh footprint, which builds it.")
    (report if sys.argv[1] == "report" else symbols)(sys.argv[2])


if __name__ == "__main__":
    main()
