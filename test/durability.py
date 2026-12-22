"""Durability checks of the journal (data/registrations.log): its checksummed format, the repair
of an unfinished last record, the refusal to start on damage or on an old format, one server per
data folder, kill -9 in the middle of a burst of registrations, a write that fails half way
as on a full disk, and the rewrite of the journal to its live content (at start, and after 256
dead records while running) with a crash and a full disk at every point of it, and the salvage
command for a journal that is damaged in the middle.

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
        rewrite(binary, folders)
        salvage(binary, folders)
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


# ---- The rewrite (#10) --------------------------------------------------------------------------

PASSWORD = "correct horse 79"
NEW = JOURNAL + ".new"


def session_cookie(headers):
    """`s=<token>; HttpOnly; ...` -> {"Cookie": "s=<token>"}"""
    return {"Cookie": headers.get("set-cookie", "").split(";")[0]}


def fields(line):
    return line.split(b"\t")


def rewrite(binary, folders):
    """A journal with every kind of record (registrations, a VIP place, an edit, an account, a
    cancellation) is rewritten at the next start. Then: what a crash at every point of the
    rewrite leaves behind, a full disk during it, and the rewrite while running."""
    print("journal rewrite")
    data = fresh(folders)
    path = data / JOURNAL
    srv = Server(binary, data)
    srv.start()
    try:
        codes, who = {}, {}
        for p in PEOPLE[:3]:
            d = register(srv, p)[2]
            codes[d["registration"]["num"]] = d["code"]
            who[d["registration"]["num"]] = p
        status, h, d = srv.json("POST", "/api/account/register",
                                {**LATER, "username": "nikola_79", "password": PASSWORD})
        cookie = session_cookie(h)
        d = srv.json("POST", "/api/account/reg", {"race": "10", "shirt": "M", "package": "vip"}, cookie)[2]
        vip_num = d["registration"]["num"]
        edit_status, _, d = srv.json("POST", "/api/account/reg/edit", {"num": vip_num, "race": "42", "shirt": "XL"},
                                     cookie)
        cancelled = max(codes)  # the highest half-marathon number: the counter has passed it
        cancel_status = srv.json("POST", "/api/mine/cancel", {"num": cancelled, "code": codes[cancelled]})[0]
        state = srv.request("GET", "/api/state")[2]
        mine = srv.json("GET", "/api/account/me", headers=cookie)[2]
    finally:
        srv.stop()
    old = path.read_bytes()
    last_seq = int(fields(read_journal(path)[-1])[1])
    check("rewrite: the history has seven changes, among them an edit and a cancellation",
          status == 201 and edit_status == 200 and cancel_status == 200 and last_seq == 7,
          (status, edit_status, cancel_status, last_seq))

    srv.start()
    try:
        new = path.read_bytes()
        state_after = srv.request("GET", "/api/state")[2]
        status, h, _ = srv.json("POST", "/api/account/login", {"username": "nikola_79", "password": PASSWORD})
        mine_after = srv.json("GET", "/api/account/me", headers=session_cookie(h))[2]
        later = register(srv, PEOPLE[3])[2].get("registration", {}).get("num")
        grown = read_journal(path)
    finally:
        srv.stop()
    lines = new.splitlines(keepends=True)
    gone = who[cancelled]
    check("rewrite: after a restart the journal holds only the header, the account and the live registrations",
          len(lines) == 1 + 1 + 3 and all(crc_ok(l) for l in lines)
          and [l[:2] for l in lines] == [b"H\t", b"A\t", b"R\t", b"R\t", b"R\t"], [l[:12] for l in lines])
    check("rewrite: a cancelled person's JMBG and e-mail are gone from the file after a restart",
          gone["jmbg"].encode() not in new and gone["email"].encode() not in new
          and gone["jmbg"].encode() in old, gone["name"])
    check("rewrite: the same public state (registrations, VIP mark, edited race) after the rewrite",
          state_after == state and f'[{d["registration"]["num"]},"{LATER["name"]}",2,1]'.encode() in state,
          (state, state_after))
    check("rewrite: the user logs in with the same password and sees the same edited registration",
          status == 200 and mine_after == mine and [(r["race"], r["shirt"]) for r in mine["registrations"]] == [("42", "XL")],
          (status, mine, mine_after))
    check("rewrite: start numbers continue after a rewrite (the cancelled number is not given again)",
          later == cancelled + 1, (later, cancelled))
    base_seq = int(fields(lines[0])[3])
    check("rewrite: the version continues after a rewrite",
          base_seq == last_seq and all(int(fields(l)[1]) == base_seq for l in lines[1:])
          and int(fields(grown[-1])[1]) == base_seq + 1 == last_seq + 1 and grown[:-1] == lines,
          (base_seq, last_seq, grown[-1][:12]))

    crash_points(binary, folders, old, new, state)
    full_disk_during_rewrite(binary, folders, old, new, state, later)
    while_running(binary, folders)
    check("rewrite: no registrations.log.new is left in any data folder",
          not any((f / NEW).exists() for f in folders), [str(f) for f in folders if (f / NEW).exists()])


def crash_points(binary, folders, old, new, state):
    """kill -9 cannot lose what was written (the kernel keeps it), so the folder after a kill at
    any point of the rewrite is one of these: the old journal and a .new holding any prefix of
    the new one (steps 1 and 2: unlink, create, write, fsync), or the new journal alone (after
    the rename). Each is started once; the server must list the same state and end up with
    exactly the new journal, byte for byte. A power cut adds nothing: the new file is synced
    before the rename, and an unsynced rename leaves the old name, as in the first case."""
    ends = [0]
    for line in new.splitlines(keepends=True):
        ends.append(ends[-1] + len(line))
    cuts = set(ends) | {e + 1 for e in ends[:-1]} | {e - 1 for e in ends[1:]}
    cuts |= {(a + b) // 2 for a, b in zip(ends, ends[1:])}
    cuts.add(None)  # None: the rename has happened, only the new journal is there
    bad = []
    for cut in sorted(cuts, key=lambda c: -1 if c is None else c):
        data = fresh(folders)
        (data / JOURNAL).write_bytes(new if cut is None else old)
        if cut is not None:
            (data / NEW).write_bytes(new[:cut])
        srv = Server(binary, data)
        srv.start()
        try:
            listed = srv.request("GET", "/api/state")[2]
        finally:
            srv.stop()
        if listed != state or (data / JOURNAL).read_bytes() != new or (data / NEW).exists():
            bad.append(cut)
    check(f"rewrite: kill -9 at any point of it leaves the old or the new journal, never a mix "
          f"({len(cuts)} crash points)", not bad, bad)


def full_disk_during_rewrite(binary, folders, old, new, state, later):
    """The rewrite at start, with one byte less room than the new journal needs (RLIMIT_FSIZE,
    as in `full_disk`): the write into .new fails half way. The old journal stays in use and the
    server runs. The new file is always smaller than the old one, so this limit can only hit
    the rewrite; while running, the same code (`replace_file`) handles the same error."""
    data = fresh(folders)
    path = data / JOURNAL
    path.write_bytes(old)
    hard = resource.getrlimit(resource.RLIMIT_FSIZE)[1]

    def limited():
        signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
        resource.setrlimit(resource.RLIMIT_FSIZE, (len(new) - 1, hard))

    srv = Server(binary, data)
    srv.start(preexec_fn=limited)
    try:
        listed = srv.request("GET", "/api/state")[2]
        check("rewrite on a full disk: the server runs on the old journal, untouched",
              listed == state and path.read_bytes() == old and not (data / NEW).exists(),
              (path.stat().st_size, len(old)))
        resource.prlimit(srv.proc.pid, resource.RLIMIT_FSIZE, (resource.RLIM_INFINITY, hard))
        num = register(srv, PEOPLE[3])[2].get("registration", {}).get("num")
        appended = read_journal(path)
    finally:
        srv.stop()
    check("rewrite on a full disk: once there is room, the next change is appended to the old journal",
          num == later and b"".join(appended[:-1]) == old and int(fields(appended[-1])[1]) == 8, (num, later))
    srv.start()
    try:
        listed = numbers(srv)
    finally:
        srv.stop()
    check("rewrite on a full disk: the next start rewrites it", num in listed
          and len(read_journal(path)) == len(new.splitlines()) + 1, listed)


def while_running(binary, folders):
    """One person registers and cancels 140 times, alternating between the half marathon and the
    10 km race (70 numbers of each block, so no race runs out). Every 256 dead records the
    journal is rewritten without a restart."""
    started = time.monotonic()
    data = fresh(folders)
    path = data / JOURNAL
    srv = Server(binary, data)
    srv.start()
    sizes, ok = [], True
    try:
        for i in range(140):
            p = {**PEOPLE[0], "race": ("21", "10")[i % 2], "shirt": "M"}
            status, _, d = srv.json("POST", "/api/register", p)
            ok = ok and status == 201
            if status == 201:
                num = d["registration"]["num"]
                ok = ok and srv.json("POST", "/api/mine/cancel", {"num": num, "code": d["code"]})[0] == 200
            if i % 10 == 9:
                sizes.append(len(read_journal(path)))
        header = read_journal(path)[0]
        acked = [register(srv, p)[2].get("registration", {}).get("num") for p in PEOPLE[1:3]]
        srv.proc.kill()  # SIGKILL, right after the rewrite and two more registrations
        srv.proc.wait()
        srv.start()
        listed = numbers(srv)
    finally:
        srv.stop()
    check("rewrite: the journal never exceeds live + 256 records while running",
          ok and all(n <= 256 + 1 for n in sizes) and int(fields(header)[3]) > 0, (ok, sizes, header[:30]))
    check("rewrite: kill -9 right after a rewrite loses nothing",
          None not in acked and sorted(listed) == sorted(acked), (acked, listed))
    print(f"  (the 140 cycles and the kill took {time.monotonic() - started:.1f} s)")


# ---- Salvage (#12) ------------------------------------------------------------------------------

def run_salvage(binary, data):
    """`DATA=<data> d2-web-server salvage`. Returns (exit status, standard output and error)."""
    env = Server(binary, data).env()
    p = subprocess.run([str(binary), "salvage"], env=env, capture_output=True, timeout=5)
    return p.returncode, (p.stdout + p.stderr).decode(errors="replace")


def damage(journal, n):
    """The journal with one character of line n (counted from 1) changed: a digit of its seq."""
    lines = journal.splitlines(keepends=True)
    line = bytearray(lines[n - 1])
    line[2] = ord("9") if line[2] != ord("9") else ord("8")
    lines[n - 1] = bytes(line)
    return b"".join(lines)


def replay(journal):
    """What a salvage must keep, computed here independently of the server: every line with a
    correct CRC-32, replayed in file order. Returns ({start number: (name, race)}, usernames)."""
    regs, users = {}, set()
    for line in journal.splitlines(keepends=True):
        if not crc_ok(line):
            continue
        f = line[:-1].decode().split("\t")
        if f[0] == "R" and int(f[2]) not in regs:
            regs[int(f[2])] = (f"{f[6]} {f[7]}", int(f[3]))
        elif f[0] == "C":
            regs.pop(int(f[2]), None)
        elif f[0] == "E" and int(f[2]) in regs and (f[2] == f[3] or int(f[3]) not in regs):
            regs[int(f[3])] = (regs.pop(int(f[2]))[0], int(f[4]))
        elif f[0] == "A":
            users.add(f[3])
    return regs, users


def private_values(journal):
    """Every JMBG, e-mail address and password hash in a journal: none may appear in a report."""
    values = set()
    for line in journal.splitlines(keepends=True):
        f = line.split(b"\t")
        if f[0] == b"R" and len(f) > 8:
            values |= {f[5], f[8]}
        elif f[0] == b"A" and len(f) > 10:
            values |= {f[6], f[7], f[10]}
    return values


def salvage(binary, folders):
    print("journal salvage")
    started = time.monotonic()
    data = fresh(folders)
    path = data / JOURNAL
    srv = Server(binary, data)
    srv.start()
    try:
        made = [register(srv, p)[2] for p in PEOPLE + [LATER]]
        gone = made[3]["registration"]["num"]
        cancel_status = srv.json("POST", "/api/mine/cancel", {"num": gone, "code": made[3]["code"]})[0]
    finally:
        srv.stop()
    intact = path.read_bytes()
    lines = read_journal(path)
    check("salvage: the journal holds five registrations and one cancellation",
          cancel_status == 200 and [l[:1] for l in lines] == [b"H"] + [b"R"] * 5 + [b"C"], [l[:12] for l in lines])
    broken = damage(intact, 3)
    path.write_bytes(broken)
    reports = []

    code, err = refused(binary, data)
    check("the server refuses the damaged journal and names the salvage command",
          code == 3 and "line 3" in err and f'"{binary} salvage"' in err, (code, err))

    code, out = run_salvage(binary, data)
    reports.append(out)
    check("salvage reports the lost line",
          code == 0 and f"line 3, offset {len(lines[0]) + len(lines[1])}, {len(lines[2])} bytes" in out
          and "lost     1 lines" in out and "kept     5 records" in out, (code, out))
    check("salvage keeps the damaged original", (data / (JOURNAL + ".damaged")).read_bytes() == broken)

    new = read_journal(path)
    old_seq = max(int(fields(l)[1]) for l in lines[1:])
    check("salvage gives the journal a new id and keeps the version",
          all(crc_ok(l) for l in new) and fields(new[0])[2] != fields(lines[0])[2]
          and int(fields(new[0])[3]) == old_seq == 6, (new[0], lines[0]))

    expected, _ = replay(broken)
    srv.start()
    try:
        rows = srv.json("GET", "/api/state")[2]["list"]
        lost_person = PEOPLE[1]  # line 3 is the second registration
        status, _, d = register(srv, lost_person)
        later = d.get("registration", {}).get("num") if d else None
    finally:
        srv.stop()
    check("the server starts after salvage and lists the registrations of the intact records",
          {r[0]: (r[1], r[2]) for r in rows} == expected and len(expected) == 3, (rows, expected))
    half = [int(fields(l)[2]) for l in lines if l.startswith(b"R\t")]
    check("start numbers continue after salvage",
          status == 201 and later is not None and all(later > n for n in half), (status, later, half))

    data2 = fresh(folders)
    (data2 / JOURNAL).write_bytes(intact)
    code, out = run_salvage(binary, data2)
    reports.append(out)
    check("salvage on an intact journal changes nothing",
          code == 0 and "nothing to salvage" in out and (data2 / JOURNAL).read_bytes() == intact
          and sorted(p.name for p in data2.iterdir()) == ["citizens.csv", JOURNAL], (code, out))

    srv = Server(binary, data2)
    srv.start()
    try:
        code, out = run_salvage(binary, data2)
    finally:
        srv.stop()
    check("salvage refuses while a server is running",
          code == 1 and "another server is already using" in out and not (data2 / (JOURNAL + ".damaged")).exists(),
          (code, out))
    print(f"  (the salvage checks of the issue took {time.monotonic() - started:.1f} s)")

    journal = every_kind(binary, folders, reports)
    secrets = private_values(broken) | private_values(journal)
    check("no salvage report holds a JMBG, an e-mail address or a password hash",
          secrets and not any(v.decode() in r for v in secrets for r in reports),
          [v for v in secrets for r in reports if v.decode() in r])


def every_kind(binary, folders, reports):
    """A journal with every record kind: snapshot records (an account and registrations, one a VIP
    place) written by a rewrite at start, then a registration, an account, an edit and a
    cancellation. It is damaged in three places, one at a time; after each salvage the server
    starts and every kept registration and account is there."""
    data = fresh(folders)
    path = data / JOURNAL
    srv = Server(binary, data)
    srv.start()
    try:
        codes = {}
        for p in PEOPLE[:3]:
            d = register(srv, p)[2]
            codes[d["registration"]["num"]] = d["code"]
        cookie = session_cookie(srv.json("POST", "/api/account/register",
                                         {**LATER, "username": "nikola_79", "password": PASSWORD})[1])
        vip = srv.json("POST", "/api/account/reg", {"race": "10", "shirt": "M", "package": "vip"}, cookie)[2]
        first = min(codes)
        srv.json("POST", "/api/mine/cancel", {"num": first, "code": codes.pop(first)})
        srv.stop()
        srv.start()  # the rewrite at start: snapshot records
        # Sessions live in memory only: log in again after the restart.
        cookie = session_cookie(srv.json("POST", "/api/account/login",
                                         {"username": "nikola_79", "password": PASSWORD})[1])
        d = register(srv, PEOPLE[3])[2]
        srv.json("POST", "/api/account/register", {**PEOPLE[0], "username": "ana_90", "password": PASSWORD})
        srv.json("POST", "/api/account/reg/edit", {"num": vip["registration"]["num"], "race": "42", "shirt": "XL"},
                 cookie)
        srv.json("POST", "/api/mine/cancel", {"num": d["registration"]["num"], "code": d["code"]})
    finally:
        srv.stop()
    journal = path.read_bytes()
    kinds = [l[:1] for l in read_journal(path)]
    base = int(fields(read_journal(path)[0])[3])
    check("salvage: the journal holds snapshot records and every record kind",
          kinds == [b"H", b"A", b"R", b"R", b"R", b"R", b"A", b"E", b"C"] and base > 0
          and [int(fields(l)[1]) for l in read_journal(path)[1:5]] == [base] * 4, (kinds, base))

    for name, n in [("in the middle, an edit", 8), ("at a snapshot record", 3), ("in an account record", 7)]:
        data = fresh(folders)
        broken = damage(journal, n)
        (data / JOURNAL).write_bytes(broken)
        code, out = run_salvage(binary, data)
        reports.append(out)
        expected, users = replay(broken)
        srv = Server(binary, data)
        srv.start()
        try:
            rows = srv.json("GET", "/api/state")[2]["list"]
            logins = {u: srv.json("POST", "/api/account/login", {"username": u, "password": PASSWORD})[0]
                      for u in ("nikola_79", "ana_90")}
        finally:
            srv.stop()
        check(f"salvage, damage {name}: every kept registration and account is there",
              code == 0 and f"line {n}," in out and {r[0]: (r[1], r[2]) for r in rows} == expected
              and {u for u, s in logins.items() if s == 200} == users and len(users) == (1 if n == 7 else 2),
              (code, out, rows, expected, logins, users))
    return journal
