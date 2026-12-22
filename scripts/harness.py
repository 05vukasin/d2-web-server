#!/usr/bin/env python3
"""Shared helpers for scripts that measure a running server (standard library only).

Used by `scripts/counters.py` (docs/COUNTERS.md) and by the benchmark runner. It starts a server
on a free port with a temporary data folder, fills every race through the real API, and reads
the numbers the kernel keeps about a process (`/proc`) and about the loopback device (`/sys`).

  python3 scripts/harness.py selftest [SERVER]   start, fill, check that every race is full, stop

SERVER defaults to .bin/server (build it with ./scripts/dev.sh build).
"""
import json
import os
import resource
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CITIZENS = ROOT / "data" / "citizens.csv"

# The one place where environment variables for a measured server are set. A setting that would
# distort a measurement (for example rate limiting) is switched off here, for every script at once.
# LOOPS is 1 unless it is set: the server's own default follows the core count, and a measured
# number must not change from one machine to another (`LOOPS=4 ./scripts/dev.sh counters`).
# LIMITS is off unless it is set: the load generator is one address, and with the limits on it
# would measure the 429 (`LIMITS=on ./scripts/dev.sh counters` does that on purpose).
SERVER_ENV = {"LOOPS": os.environ.get("LOOPS", "1"), "LIMITS": os.environ.get("LIMITS", "off")}

# Two races share Saturday: one person may enter only one of them (the same rule as test/fill.py).
SATURDAY = {"21", "10"}
SHIRTS = ["S", "M", "L", "XL"]


def free_port():
    """A port nobody listens on right now. The kernel picks it; we close the socket at once."""
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def raise_open_files():
    """Raises this process's soft limit of open files as far as allowed (at most 65,536).

    Children inherit the limit, so a server and a load generator started afterwards can hold
    1,000 connections even where the soft limit is 1,024 (CI). Changes nothing system-wide."""
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    want = 65536 if hard == resource.RLIM_INFINITY else min(hard, 65536)
    if want > soft:
        resource.setrlimit(resource.RLIMIT_NOFILE, (want, hard))


# The full journal is the same for every server of one run; it is computed once and cached here.
_full_journal = None


def new_data_dir(journal=None):
    """A temporary data folder with a copy of data/citizens.csv and, if given, a journal."""
    data = Path(tempfile.mkdtemp(prefix="marathon-harness-"))
    shutil.copy(CITIZENS, data / "citizens.csv")
    if journal is not None:
        (data / "registrations.log").write_bytes(journal)
    return data


class Server:
    """One server process on a free port.

    `wrapper` is a list of words put in front of the command, e.g. ["strace", "-f", "-c", "-o", f].
    `cpus` is a CPU list for `taskset -c`. `pid` is always the server's own pid, also when a
    wrapper forked it, because /proc readings and SIGTERM must reach the server, not the wrapper.
    """

    def __init__(self, binary, data_dir, wrapper=None, cpus=None, env=None):
        self.binary, self.data_dir = str(binary), Path(data_dir)
        self.wrapper, self.cpus = wrapper or [], cpus
        self.env = {**SERVER_ENV, **(env or {})}
        self.port = free_port()
        self.addr = f"127.0.0.1:{self.port}"
        self.proc = None
        self.pid = None

    def start(self, timeout=None):
        """Starts the server and waits until its port accepts a connection."""
        if timeout is None:
            # A traced server starts much more slowly.
            timeout = 5.0 if self.wrapper else 2.0
        command = []
        if self.cpus is not None:
            command += ["taskset", "-c", self.cpus]
        command += self.wrapper + [self.binary]
        env = {"ADDR": self.addr, "DATA": str(self.data_dir), "PATH": "/usr/bin:/bin", **self.env}
        self.proc = subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + timeout
        while True:
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=0.2).close()
                break
            except OSError:
                if self.proc.poll() is not None or time.monotonic() > deadline:
                    self.proc.kill()
                    self.proc.wait()
                    raise RuntimeError(f"the server did not start: {' '.join(command)}")
                time.sleep(0.05)
        # `taskset` replaces itself with the next program (exec), so without a wrapper the
        # process we started IS the server. A wrapper such as strace forks it as a child.
        self.pid = self._child(self.proc.pid) if self.wrapper else self.proc.pid
        return self

    @staticmethod
    def _child(parent):
        """The pid of the one child of `parent`."""
        children = Path(f"/proc/{parent}/task/{parent}/children")
        if children.exists():
            words = children.read_text().split()
            if words:
                return int(words[0])
        # Kernels built without that file: look for a process whose parent is `parent`.
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                stat = (entry / "stat").read_text()
            except OSError:
                continue  # the process ended while we looked
            if int(stat[stat.rindex(")") + 2:].split()[1]) == parent:
                return int(entry.name)
        raise RuntimeError(f"no child of process {parent}")

    def stop(self):
        """SIGTERM to the server, then wait for the outer process (a wrapper ends after it)."""
        if self.proc is None:
            return
        try:
            os.kill(self.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc = None

    def url(self, path):
        return f"http://{self.addr}{path}"


def call(url, form=None):
    """Returns (status, parsed JSON). POST when there is a form, GET otherwise."""
    body = urllib.parse.urlencode(form).encode() if form else None
    try:
        with urllib.request.urlopen(urllib.request.Request(url, data=body), timeout=10) as r:
            return r.status, json.loads(r.read())
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"{}")


def races(port):
    return call(f"http://127.0.0.1:{port}/api/state")[1]["races"]


def fill_all(port):
    """Registers people from data/citizens.csv, in file order, until every race is full.

    Unlike test/fill.py it writes no tokens file and uses no randomness, so every run produces the
    same registrations and therefore the same state. Answers with status 409 (already registered
    that day, or the race is full) are skipped. Returns the number of new registrations."""
    import csv

    with open(CITIZENS, encoding="utf-8") as f:
        citizens = list(csv.DictReader(f))
    base = f"http://127.0.0.1:{port}"
    tried = {"sat": set(), "sun": set()}
    registered = 0
    for race in races(port):
        km, day = race["km"], "sat" if race["km"] in SATURDAY else "sun"
        need = race["capacity"] - race["taken"]
        for i, c in enumerate(citizens):
            if need <= 0:
                break
            if c["jmbg"] in tried[day]:
                continue
            tried[day].add(c["jmbg"])
            status, d = call(base + "/api/register", {
                "name": f'{c["first_name"]} {c["last_name"]}',
                "jmbg": c["jmbg"],
                "email": f'runner{c["jmbg"][-5:]}@example.rs',
                "race": km,
                "shirt": SHIRTS[i % len(SHIRTS)],
            })
            # Any other refusal (for example an age rule of one race) just means: the next person.
            # Whether every race ended full is checked by the caller.
            if status == 201:
                need -= 1
                registered += 1
    return registered


def full_journal(server_binary):
    """The bytes of a journal in which every race is full; computed once per process."""
    global _full_journal
    if _full_journal is None:
        data = new_data_dir()
        # Filled from one address: always without the rate limits, whatever LIMITS says.
        server = Server(server_binary, data, env={"LIMITS": "off"}).start()
        try:
            fill_all(server.port)
            if not all(r["taken"] == r["capacity"] for r in races(server.port)):
                raise RuntimeError("data/citizens.csv has too few people to fill every race")
        finally:
            server.stop()
        _full_journal = (data / "registrations.log").read_bytes()
        shutil.rmtree(data, ignore_errors=True)
    return _full_journal


# ---- What the kernel knows about a process and about loopback -----------------------------------

def proc_status(pid):
    """The numeric fields of /proc/PID/status: sizes in kB (e.g. VmRSS, RssAnon), counts as is."""
    fields = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        name, _, value = line.partition(":")
        words = value.split()
        if words and words[0].isdigit():
            fields[name] = int(words[0])
    return fields


def proc_cpu_ticks(pid):
    """(utime, stime) of /proc/PID/stat in clock ticks. The second field, the program name in
    parentheses, may contain spaces, so the line is split after the last ")"."""
    stat = Path(f"/proc/{pid}/stat").read_text()
    rest = stat[stat.rindex(")") + 2:].split()
    # `rest` starts at field 3 (state); utime and stime are fields 14 and 15.
    return int(rest[11]), int(rest[12])


def proc_io(pid):
    """/proc/PID/io as a dict, e.g. syscr and syscw: read-like and write-like system calls."""
    io = {}
    for line in Path(f"/proc/{pid}/io").read_text().splitlines():
        name, _, value = line.partition(":")
        io[name] = int(value)
    return io


def fd_count(pid):
    """Open file descriptors of the process: entries of /proc/PID/fd."""
    return len(os.listdir(f"/proc/{pid}/fd"))


def lo_counters():
    """(packets, bytes) received by the loopback device. Every packet crosses loopback exactly
    once and is counted once, at IP level (IP header, TCP header and payload)."""
    base = Path("/sys/class/net/lo/statistics")
    return int((base / "rx_packets").read_text()), int((base / "rx_bytes").read_text())


def loadgen(binary, *args):
    """Runs the load generator and returns its last `key=value` line as a dict.
    Raises if it exits with a failure, printing what it said."""
    p = subprocess.run([str(binary), *map(str, args)], capture_output=True, text=True, timeout=120)
    lines = [l for l in p.stdout.splitlines() if "=" in l]
    if p.returncode != 0 or not lines:
        raise RuntimeError(f"loadgen {' '.join(map(str, args))} failed: {p.stdout}{p.stderr}")
    return dict(w.split("=", 1) for w in lines[-1].split()[1:] if "=" in w)


def selftest(binary):
    raise_open_files()
    server = Server(binary, new_data_dir(journal=full_journal(binary))).start()
    try:
        state = races(server.port)
        assert all(r["taken"] == r["capacity"] for r in state), state
        assert proc_status(server.pid)["Threads"] >= 1
        assert fd_count(server.pid) >= 3
        assert lo_counters()[0] > 0
    finally:
        server.stop()
        shutil.rmtree(server.data_dir, ignore_errors=True)
    print("harness ok")


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] != "selftest":
        sys.exit(__doc__)
    selftest(sys.argv[2] if len(sys.argv) > 2 else ROOT / ".bin" / "server")
