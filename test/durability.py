"""Durability checks of the journal (data/registrations.log): its checksummed format, the repair
of an unfinished last record, the refusal to start on damage or on an old format, one server per
data folder, kill -9 in the middle of a burst of registrations, and a write that fails half way
as on a full disk.

test/e2e.py calls `run(binary)`; every check here uses data folders of its own. The checksums
are verified with `zlib.crc32`, an implementation independent of src/crc32.rs, so these checks
also prove the server's CRC-32.

The folders live in the system temporary directory, which is often a RAM disk: fdatasync returns
at once there. These checks are about logic, not about what fsync costs.
"""
import csv
import http.client
import resource
import shutil
import signal
import stat
import subprocess
import tempfile
import threading
import time
import zlib
from pathlib import Path

from e2e import ROOT, Server, check

# Four people from data/citizens.csv. The last one has "ć" in the name, so the last record of
# the journal contains a two-byte letter to cut through.
PEOPLE = [
    {"name": "Ana Petrović", "jmbg": "0101990715557", "email": "ana@example.rs"},
    {"name": "Marko Jovanović", "jmbg": "1206985714747", "email": "marko@example.rs"},
    {"name": "Stefan Pavlović", "jmbg": "1402998713352", "email": "stefan@example.rs"},
    {"name": "Jelena Nikolić", "jmbg": "0803993717377", "email": "jelena@example.rs"},
]
LATER = {"name": "Nikola Ilić", "jmbg": "2311979710405", "email": "nikola@example.rs"}
JOURNAL = "registrations.log"


def read_journal(path):
    """The journal's lines, each with its line feed."""
    return Path(path).read_bytes().splitlines(keepends=True)


def crc_ok(line):
    """True when a line ends with TAB, the CRC-32 of everything before that TAB as 8 lower-case
    hexadecimal digits, and LF."""
    if not line.endswith(b"\n"):
        return False
    payload, _, crc = line[:-1].rpartition(b"\t")
    return crc == f"{zlib.crc32(payload):08x}".encode()


def new_folder():
    data = Path(tempfile.mkdtemp(prefix="marathon-durability-"))
    shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
    return data


def register(srv, person):
    return srv.json("POST", "/api/register", {**person, "race": "21", "shirt": "M"})


def numbers(srv):
    return [r[0] for r in srv.json("GET", "/api/state")[2]["list"]]


def refused(binary, data):
    """Starts the server on a folder it must refuse. Returns (exit status, standard error)."""
    srv = Server(binary, data)
    p = subprocess.run([str(binary)], env=srv.env(), capture_output=True, timeout=5)
    return p.returncode, p.stderr.decode(errors="replace")


def run(binary):
    print("durability")
    folders = []
    try:
        _run(binary, folders)
        started = time.monotonic()
        second_instance(binary, folders)
        kill_test(binary, folders)
        full_disk(binary, folders)
        print(f"  (lock, kill and full-disk checks took {time.monotonic() - started:.1f} s)")
    finally:
        for data in folders:
            shutil.rmtree(data, ignore_errors=True)


def _run(binary, folders):
    def folder(journal=None):
        data = new_folder()
        folders.append(data)
        if journal is not None:
            (data / JOURNAL).write_bytes(journal)
        return data

    # One journal with four registrations made through the API; the other checks start from copies.
    data = folder()
    srv = Server(binary, data)
    srv.start()
    codes = {}
    try:
        for person in PEOPLE:
            status, _, d = register(srv, person)
            codes[d.get("registration", {}).get("num")] = d.get("code", "")
    finally:
        srv.stop()
    path = data / JOURNAL
    lines = read_journal(path)
    journal = b"".join(lines)

    check("the journal starts with a checksummed header",
          lines[0].startswith(b"H\t1\t") and stat.S_IMODE(path.stat().st_mode) == 0o600,
          (lines[0][:30], oct(path.stat().st_mode)))
    check("every line carries a correct CRC-32", len(lines) == 5 and all(crc_ok(l) for l in lines),
          [l[:20] for l in lines if not crc_ok(l)])
    seqs = [int(l.split(b"\t")[1]) for l in lines[1:]]
    check("sequence numbers count up from 1", seqs == [1, 2, 3, 4], seqs)
    earlier = sorted(codes)[:3]

    # An unfinished last record: the trace of a crash in the middle of a write.
    last = lines[-1]
    head = b"".join(lines[:-1])
    letter = last.index("ć".encode())
    cuts = {
        "1 byte left": last[:1],
        "inside a two-byte letter": last[:letter + 1],
        "in the middle": last[:len(last) // 2],
        "without its line feed": last[:-1],
        "inside the checksum": last[:-4],
    }
    repaired = None
    for name, part in cuts.items():
        data = folder(head + part)
        srv = Server(binary, data)
        srv.start()
        try:
            listed = numbers(srv)
        finally:
            srv.stop()
        after = (data / JOURNAL).read_bytes()
        cut = data / (JOURNAL + ".cut")
        kept = cut.read_bytes() if cut.exists() else b""
        check(f"an unfinished last record is removed and kept aside ({name})",
              sorted(listed) == earlier and after == head and after.endswith(b"\n") and kept.endswith(part),
              (listed, len(after), len(head), kept[-20:]))
        repaired = data

    # After a repair, new changes land behind the last intact record and survive a restart.
    srv = Server(binary, repaired)
    srv.start()
    try:
        status, _, d = register(srv, LATER)
        later_num = d.get("registration", {}).get("num")
        first = earlier[0]
        cancel_status = srv.json("POST", "/api/mine/cancel", {"num": first, "code": codes[first]})[0]
        srv.stop()
        srv.start()
        listed = numbers(srv)
    finally:
        srv.stop()
    check("a registration made after such a repair survives the next restart",
          status == 201 and later_num in listed, (status, later_num, listed))
    check("a cancellation made after such a repair survives the next restart",
          cancel_status == 200 and first not in listed and sorted(listed) == sorted(earlier[1:] + [later_num]),
          (cancel_status, listed))

    # Damage anywhere but at the end cannot come from a crash: the server stops and asks a person.
    damaged = bytearray(journal)
    second = len(lines[0]) + len(lines[1])  # where the second of the four records starts
    damaged[second + 2] = ord("9") if damaged[second + 2] != ord("9") else ord("8")  # its seq digit
    data = folder(bytes(damaged))
    code, err = refused(binary, data)
    check("damage in the middle stops the server",
          code == 3 and "line 3" in err and (data / JOURNAL).read_bytes() == bytes(damaged), (code, err))

    # The journal written before checksums existed: refused, never emptied or overwritten.
    old = (b"R\t101\t0\tM\t0101990715557\tAna\tPetrovi\xc4\x87\tana@example.rs\t1800000000\t"
           + b"5" * 64 + b"\tABCD1234\nC\t101\n")
    data = folder(old)
    code, err = refused(binary, data)
    check("an old-format journal is refused, not emptied",
          code == 3 and (data / JOURNAL).read_bytes() == old, (code, err))

    # The version of the state is the same before and after a restart.
    data = folder(journal)
    srv = Server(binary, data)
    srv.start()
    try:
        status = register(srv, LATER)[0]
    finally:
        srv.stop()
    after = read_journal(data / JOURNAL)
    check("the version continues after a restart",
          status == 201 and len(after) == 6 and after[:5] == lines and int(after[-1].split(b"\t")[1]) == 5
          and crc_ok(after[-1]), (status, [l[:12] for l in after]))


def fresh(folders):
    data = new_folder()
    folders.append(data)
    return data


def second_instance(binary, folders):
    """flock on the data directory: a second server on the same folder must not start."""
    data = fresh(folders)
    srv = Server(binary, data)
    srv.start()
    try:
        code, err = refused(binary, data)  # its own free port: only the folder is shared
        check("a second server on the same data folder refuses to start",
              code == 1 and f"cannot start: another server is already using {data}" in err, (code, err))
        status, _, d = srv.json("GET", "/api/state")
        check("the first server keeps answering", status == 200 and d["list"] == [], (status, d))
    finally:
        srv.stop()


def everyone():
    """All people of data/citizens.csv as registration forms. Person i asks for race
    ("21", "10", "42")[i % 3]."""
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        rows = list(csv.DictReader(f))
    return [{"name": f"{r['first_name']} {r['last_name']}", "jmbg": r["jmbg"], "email": f"p{i}@example.rs",
             "race": ("21", "10", "42")[i % 3], "shirt": "M"} for i, r in enumerate(rows)]


# What the kill test does NOT prove: SIGKILL ends the process, but the operating system keeps
# running and still holds everything the process wrote, synced or not. The test therefore proves
# the order of the steps (write to the journal, then answer) and the recovery code. It cannot
# prove that data survives a power cut; only pulling the power of a real or virtual machine can.
THREADS = 8
THRESHOLDS = (1, 7, 23, 50, 80)


def kill_test(binary, folders):
    people = everyone()
    # The last 8 people are kept out of the burst. The burst then holds 112 people: 38 ask for the
    # half marathon (30 places), 37 for the 10 km (40 places), 37 for the marathon (20 places).
    # The 10 km never fills, so a reserved person asking for it can always register afterwards.
    burst, reserve = people[:-THREADS], people[-THREADS:]
    later = next(p for p in reserve if p["race"] == "10")
    for threshold in THRESHOLDS:
        kill_round(binary, fresh(folders), threshold, burst, later)


def kill_round(binary, data, threshold, burst, later):
    srv = Server(binary, data)
    srv.start()
    acked, lock, stop = {}, threading.Lock(), threading.Event()

    def client(people):
        for p in people:
            if stop.is_set():
                return
            try:
                status, _, d = srv.json("POST", "/api/register", p)
            except (OSError, http.client.HTTPException, ValueError):
                continue  # the server died under this request: it was not acknowledged
            if status == 201:
                with lock:
                    acked[d["registration"]["num"]] = d["registration"]["name"]

    threads = [threading.Thread(target=client, args=(burst[i::THREADS],)) for i in range(THREADS)]
    try:
        for t in threads:
            t.start()
        # The threshold of 80 may not be reached if the races fill in an unlucky order: then the
        # kill comes when every client has finished.
        while len(acked) < threshold and any(t.is_alive() for t in threads):
            time.sleep(0.001)
        srv.proc.kill()  # SIGKILL: the server cannot catch it, finish a write or clean up
        srv.proc.wait()
    finally:
        stop.set()
        for t in threads:
            t.join()
        if srv.proc.poll() is None:
            srv.proc.kill()
            srv.proc.wait()
    # A 201 that a client read after the kill was still sent before it, so it counts.
    acked = dict(acked)

    srv.start()  # the same folder
    try:
        rows = srv.json("GET", "/api/state")[2]["list"]
        status, _, d = srv.json("POST", "/api/register", later)
        new = d.get("registration", {}).get("num") if d else None
        after = srv.json("GET", "/api/state")[2]["list"]
    finally:
        srv.stop()
    listed = {r[0]: r[1] for r in rows}
    tag = f"(killed after {len(acked)} acknowledged, threshold {threshold})"
    check(f"kill -9: every acknowledged registration is there after the restart {tag}",
          all(listed.get(num) == name for num, name in acked.items()),
          {num: (name, listed.get(num)) for num, name in acked.items() if listed.get(num) != name})
    check(f"kill -9: nothing is listed twice {tag}", len(listed) == len(rows), sorted(r[0] for r in rows))
    check(f"kill -9: at most one unacknowledged registration per client thread appears {tag}",
          0 <= len(rows) - len(acked) <= THREADS, (len(rows), len(acked)))
    race = next((r[2] for r in after if r[0] == new), None)
    same_race = [r[0] for r in rows if r[2] == race]
    check(f"kill -9: the next start number is new {tag}",
          status == 201 and race is not None and all(new > n for n in same_race), (status, new, same_race))


def full_disk(binary, folders):
    """A limit on the size of any file the server writes (RLIMIT_FSIZE) makes the kernel refuse
    a write half way, as a full disk does: the first bytes are accepted, the rest fails with
    EFBIG. It needs no root rights and no special file system. SIGXFSZ, which the kernel also
    sends, is ignored, and an ignored signal stays ignored across exec."""
    data = fresh(folders)
    path = data / JOURNAL
    srv = Server(binary, data)
    srv.start()  # once without the limit, to measure the header the server writes
    srv.stop()
    header_len = path.stat().st_size
    hard = resource.getrlimit(resource.RLIMIT_FSIZE)[1]

    def limited():
        signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
        # A registration record takes about 150 bytes: 60 are accepted, the rest is refused.
        resource.setrlimit(resource.RLIMIT_FSIZE, (header_len + 60, hard))

    person, other = PEOPLE[0], PEOPLE[1]
    srv.start(preexec_fn=limited)
    try:
        before = path.read_bytes()
        status, _, d = register(srv, person)
        check("full disk: the client is told it failed", status == 500 and d == {"error": "storage"}, (status, d))
        check("full disk: nothing changed in memory", numbers(srv) == [], numbers(srv))
        check("full disk: no half record stays in the file", path.read_bytes() == before,
              (len(before), path.stat().st_size))
        status, _, d = register(srv, other)
        check("full disk: a second attempt fails the same way and the file is still clean",
              status == 500 and d == {"error": "storage"} and path.read_bytes() == before and numbers(srv) == [],
              (status, d, path.stat().st_size))
        # Space is back: lift the limit of the running server.
        resource.prlimit(srv.proc.pid, resource.RLIMIT_FSIZE, (resource.RLIM_INFINITY, hard))
        status, _, d = register(srv, person)
        num = d.get("registration", {}).get("num") if d else None
        check("space is back: the next registration succeeds", status == 201, (status, d))
    finally:
        srv.stop()
    srv.start()
    try:
        listed = numbers(srv)
    finally:
        srv.stop()
    check("full disk: after a restart exactly the successful registration is there",
          num is not None and listed == [num], (num, listed))
