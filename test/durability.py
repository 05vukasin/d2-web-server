"""Durability checks of the journal (data/registrations.log): its checksummed format, the repair
of an unfinished last record, and the refusal to start on damage or on an old format.

test/e2e.py calls `run(binary)`; every check here uses data folders of its own. The checksums
are verified with `zlib.crc32`, an implementation independent of src/crc32.rs, so these checks
also prove the server's CRC-32.

The folders live in the system temporary directory, which is often a RAM disk: fdatasync returns
at once there. These checks are about logic, not about what fsync costs.
"""
import shutil
import stat
import subprocess
import tempfile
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
