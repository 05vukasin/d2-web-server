#!/usr/bin/env python3
"""End-to-end test: starts the real server on a free port with a temporary data folder
and checks the whole API over HTTP.

  ./scripts/dev.sh e2e                      (builds first, then runs this)
  python3 test/e2e.py path/to/server-binary
  LOOPS=1 python3 test/e2e.py ...          (the same checks with one event loop)

Every check prints one line. The exit code is 0 only if all of them pass.
It needs nothing but the Python standard library (zbarimg, if installed, adds one more check).
"""
import base64
import calendar
import csv
import gzip
import hashlib
import http.client
import json
import os
import re
import resource
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zlib
from pathlib import Path

import gen_citizens

ROOT = Path(__file__).resolve().parent.parent
ANA = {"name": "Ana Petrović", "jmbg": "0101990715557", "email": "ana@example.rs"}   # born 1990: pays the fee
PETAR = {"name": "Petar Simić", "jmbg": "1503950712045", "email": "petar@example.rs"}  # born 1950: no fee

failures = []

# The whole request must arrive within this many seconds: DEADLINE_SECS of src/event_loop.rs. The
# loop closes such a connection between 5 and 6 s.
DEADLINE_SECS = 5


def check(name, ok, detail=""):
    print(f'  {"ok  " if ok else "FAIL"} {name}{"" if ok else "  -> " + str(detail)}')
    if not ok:
        failures.append(name)


class Server:
    def __init__(self, binary, data):
        self.binary, self.data = binary, data
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        self.proc = None

    def env(self, extra_env=None):
        loops = {"LOOPS": os.environ["LOOPS"]} if "LOOPS" in os.environ else {}  # LOOPS=1 python3 test/e2e.py ...
        # The rate limits are off unless a check turns them on ({"LIMITS": "on"}): every test
        # client is 127.0.0.1, and the main run alone registers far more than one address may.
        return {"ADDR": f"127.0.0.1:{self.port}", "DATA": str(self.data), "PATH": "/usr/bin:/bin", "LIMITS": "off",
                **loops, **(extra_env or {})}

    def start(self, extra_env=None, preexec_fn=None, log=None):
        """`preexec_fn` runs in the child before the server starts, e.g. to lower a limit.
        `log`, a path: the server's standard output and error are appended to that file."""
        env = self.env(extra_env)
        out = open(log, "ab") if log else subprocess.DEVNULL
        self.proc = subprocess.Popen([str(self.binary)], env=env, stdout=out, stderr=out,
                                     preexec_fn=preexec_fn)
        if log:
            out.close()  # the child has its own copy of the descriptor
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=0.2).close()
                return
            except OSError:
                time.sleep(0.05)
        raise RuntimeError("the server did not start")

    def stop(self):
        self.proc.terminate()
        self.proc.wait(timeout=5)

    def request(self, method, path, form=None, headers=None):
        """Returns (status, headers dict with lower-case names, body bytes)."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        body = urllib.parse.urlencode(form) if form is not None else None
        conn.request(method, path, body=body, headers=headers or {})
        r = conn.getresponse()
        data = r.read()
        conn.close()
        return r.status, {k.lower(): v for k, v in r.getheaders()}, data

    def json(self, method, path, form=None, headers=None):
        status, hdrs, data = self.request(method, path, form, headers)
        return status, hdrs, (json.loads(data) if data else None)


def cookie_of(headers):
    """`p101=<token>; HttpOnly; ...` -> `p101=<token>`"""
    return headers.get("set-cookie", "").split(";")[0]


def qr_read(code):
    """The text inside a 21x21 QR matrix sent as 126 hex digits (version 1, level M, mask 7).
    It reads the modules back in placement order and does not use the error-correction bytes."""
    rows = [int(code[i:i + 6], 16) for i in range(0, 126, 6)]
    at = lambda r, c: rows[r] >> (20 - c) & 1
    def function(r, c):  # finder patterns with separators and format information, timing patterns, dark module
        return (r < 9 and c < 9) or (r < 9 and c > 12) or (r > 12 and c < 9) or r == 6 or c == 6
    fmt = [at(8, c) for c in (0, 1, 2, 3, 4, 5, 7, 8)] + [at(r, 8) for r in (7, 5, 4, 3, 2, 1, 0)]
    if fmt != [int(b) for b in "100101010100000"]:
        return None
    bits, col, up = [], 20, True
    while col > 0:
        if col == 6:
            col -= 1
        for r in (range(20, -1, -1) if up else range(21)):
            for c in (col, col - 1):
                if not function(r, c):
                    bits.append(at(r, c) ^ (((r + c) % 2 + (r * c) % 3) % 2 == 0))
        up, col = not up, col - 2
    value = lambda start, n: int("".join(map(str, bits[start:start + n])), 2)
    if len(bits) != 208 or value(0, 4) != 4:
        return None
    return bytes(value(12 + 8 * i, 8) for i in range(value(4, 8))).decode()


def qr_pgm(code, scale=8, quiet=4):
    """The same matrix as a greyscale image (PGM) with a quiet zone, for an external decoder."""
    rows = [int(code[i:i + 6], 16) for i in range(0, 126, 6)]
    side = 21 + 2 * quiet
    out = bytearray(b"P5\n%d %d\n255\n" % (side * scale, side * scale))
    for r in range(side):
        line = bytearray()
        for c in range(side):
            dark = quiet <= r < quiet + 21 and quiet <= c < quiet + 21 and rows[r - quiet] >> (20 - (c - quiet)) & 1
            line += (b"\x00" if dark else b"\xff") * scale
        out += bytes(line) * scale
    return bytes(out)


def raw(port, payload, read=True):
    """Sends raw bytes and returns the first line of the answer."""
    with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
        s.sendall(payload)
        if not read:
            return b""
        return s.recv(4096).split(b"\r\n")[0]


# The head of a `GET /s` answer as the response writer produces it: a status line without a
# reason phrase, `Connection`, `Cache-Control: max-age=5` and a two-digit Content-Length, each
# header with no space after the colon (#99; the two switches at the top of src/prepared.rs).
# Only this constant changes when the head style changes: the body bytes below are fixed by
# docs/STATE-PROTOCOL.md.
S_HEAD_BYTES = len(b"HTTP/1.1 200 \r\nConnection:close\r\nCache-Control:max-age=5\r\nContent-Length:64\r\n\r\n")
S_EMPTY_BODY = b"110\n30,1807945200,120,5 40,1807977600,120,5 20,1808028000,120,5\n"
# "Nothing new" (`GET /s/<current version>`), the whole answer: a 204 has neither a body nor a
# Content-Length. Like S_HEAD_BYTES it is what the response writer produces.
S_NOTHING_NEW = b"HTTP/1.1 204 \r\nConnection:close\r\nCache-Control:max-age=5\r\n\r\n"


def raw_post(port, path, form, headers=""):
    """The whole answer to one form POST, read off the socket until the server closes it, so that
    two answers can be compared byte for byte. `headers`: extra lines, each ending with CR LF."""
    body = urllib.parse.urlencode(form).encode()
    with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
        s.sendall(f"POST {path} HTTP/1.1\r\nHost: x\r\n{headers}Content-Length: {len(body)}\r\n\r\n".encode() + body)
        data = b""
        while chunk := s.recv(65536):
            data += chunk
    return data


def raw_answer(port, path, method="GET"):
    """The whole answer to one GET (or `method`), read off the socket until the server closes it."""
    with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
        s.sendall(f"{method} {path} HTTP/1.1\r\nHost: x\r\n\r\n".encode())
        data = b""
        while chunk := s.recv(65536):
            data += chunk
    return data


def since(port, n):
    """`GET /s/<n>`: (status, head, body) off a raw socket."""
    answer = raw_answer(port, f"/s/{n}")
    head, _, body = answer.partition(b"\r\n\r\n")
    parts = head.split(b" ")
    return (int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0), head + b"\r\n\r\n", body


def state_copy(srv):
    """The decoded full state of `GET /s`: the copy a page keeps."""
    return decode_state(raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1].decode(), {})


def version(srv):
    """The version of the state now: the number in the header of `GET /s`."""
    return state_copy(srv)["version"]


def api_list(srv):
    """The list of `GET /api/state` in the shape `decode_state` gives: [number, name, race, vip]."""
    return [[e[0], e[1], e[2], e[3] if len(e) == 4 else 0] for e in srv.json("GET", "/api/state")[2]["list"]]


def catch_up(srv, copy):
    """What a page with `copy` does: asks `GET /s/<its version>` and applies the answer.
    Returns (the new copy, the raw body)."""
    status, _, body = since(srv.port, copy["version"])
    return decode_state(body.decode(), json.loads(json.dumps(copy))), body


def raw_head(port, path, headers=""):
    """A HEAD request over a raw socket, read until the server closes, so that any body bytes the
    server sends are seen (http.client never reads a body after a HEAD).
    `headers`: extra header lines, each ending with CR LF. Returns (status, headers dict with
    lower-case names, every byte after the empty line)."""
    with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
        s.sendall(f"HEAD {path} HTTP/1.1\r\nHost: x\r\n{headers}\r\n".encode())
        data = b""
        while chunk := s.recv(65536):
            data += chunk
    head, _, body = data.partition(b"\r\n\r\n")
    lines = head.decode("latin-1").split("\r\n")
    parts = lines[0].split(" ")
    status = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0
    hdrs = {k.strip().lower(): v.strip() for k, v in (l.split(":", 1) for l in lines[1:] if ":" in l)}
    return status, hdrs, body


def decode_state(text, copy):
    """The reference decoder of the state line format (docs/STATE-PROTOCOL.md): applies one
    message to `copy`, a dict, and returns it. The list holds [number, name, race, vip]."""
    if text == "":
        return copy  # nothing new
    lines = text.split("\n")
    assert lines.pop() == "" and lines[0][0] == "1", "not format 1"
    flags, copy["version"] = int(lines[0][1]), int(lines[0][2:])
    if flags & 1:  # RESET: the config line follows and the records are the whole list
        fields = lines[1].split(" ")
        copy["races"] = [[int(x) for x in f.split(",")] for f in fields if f[0] != "t"]
        copy["skew"] = next((int(f[1:]) for f in fields if f[0] == "t"), 0)
        copy["list"], lines = [], lines[1:]
    copy["final"] = bool(flags & 2)
    for line in lines[1:]:
        num = int(line[1:4] if line[0] == "-" else line[:3])
        at = next((i for i, e in enumerate(copy["list"]) if e[0] == num), None)
        if line[0] == "-":
            copy["list"] = [e for e in copy["list"] if e[0] != num]
        elif at is None:
            copy["list"].append([num, line[4:], int(line[3]) & 3, int(line[3]) >> 2])
        else:
            copy["list"][at] = [num, line[4:], int(line[3]) & 3, int(line[3]) >> 2]
    return copy


def unescape(s):
    """`\\n`, `\\t` and `\\\\` in test/state_vectors.txt stand for a line feed, a tab and a backslash."""
    out, i = "", 0
    while i < len(s):
        if s[i] == "\\":
            out, i = out + {"n": "\n", "t": "\t", "\\": "\\"}[s[i + 1]], i + 2
        else:
            out, i = out + s[i], i + 1
    return out


def vectors_pass():
    """Every case of the shared vectors, decoded, gives the list its changes describe. A `since N`
    message, applied to the list as it was at version N, gives the list of now."""
    wrong, cases, expected, skew, changes, history = [], 0, [], 0, 0, [[]]

    def put(entry):
        at = next((i for i, e in enumerate(expected) if e[0] == entry[0]), None)
        if at is None:
            expected.append(entry)
        else:
            expected[at] = entry

    for line in (ROOT / "test" / "state_vectors.txt").read_text(encoding="utf-8").split("\n"):
        word, _, rest = line.partition(" ")
        if word == "skew":
            skew = int(rest)
        elif word in ("put", "edit"):
            if word == "edit":
                old, rest = rest.split(" ", 1)
                expected = [e for e in expected if e[0] != int(old)]
            num, code, name = rest.split(" ", 2)
            name = "".join(" " if ord(c) < 0x20 else c for c in unescape(name))
            put([int(num), name, int(code) & 3, int(code) >> 2])
        elif word == "remove":
            expected = [e for e in expected if e[0] != int(rest)]
        elif word == "since":
            n, message = rest.split(" ", 1)
            n = int(n)
            if message == "(nothing)":
                if n != changes:
                    wrong.append((line, changes))
                continue
            # A copy at version N (or a stale one for a version that never was), and the races.
            old = [list(e) for e in history[n]] if n < len(history) else [[999, "stale", 0, 0]]
            copy = decode_state(unescape(message), {"list": old, "races": "kept", "skew": skew})
            if (copy["version"], copy["list"], copy["skew"], copy["final"]) != (changes, expected, skew, False):
                wrong.append((line, copy))
        elif word == "full":
            copy = decode_state(unescape(rest), {"list": [[999, "stale", 0, 0]]})
            races = [[30, 1807945200, 120, 5], [40, 1807977600, 120, 5], [20, 1808028000, 120, 5]]
            got = (copy["version"], copy["list"], copy["races"], copy["skew"], copy["final"])
            if got != (changes, expected, races, skew, False):
                wrong.append((rest, copy))
            cases, expected, skew, changes, history = cases + 1, [], 0, 0, [[]]
        if word in ("put", "edit", "remove"):
            changes += 1
            history.append([list(e) for e in expected])
    return cases == 11 and not wrong, (cases, wrong)


def same_runners(srv):
    """(ok, detail): GET /s lists the same runners, races and skew as GET /api/state."""
    s = srv.json("GET", "/api/state")[2]
    answer = raw_answer(srv.port, "/s")
    copy = decode_state(answer.split(b"\r\n\r\n", 1)[1].decode(), {})
    want = [[e[0], e[1], e[2], e[3] if len(e) == 4 else 0] for e in s["list"]]
    races = [[r["capacity"], r["start"], s["vip"]] for r in s["races"]]
    ok = (copy["list"] == want and [[r[0], r[1], r[3]] for r in copy["races"]] == races
          and copy["skew"] == s.get("skew", 0))
    return ok, (copy, s)


# The page with the current state in its slot (#71, docs/PAGE.md). EMPTY_PAGE is the page with an
# empty slot, as `server --page` prints it; main() fills it in.
SLOT = b'<script id="s0" type="text/plain">'
EMPTY_PAGE = b""
BROWSER_ENCODING = "gzip, deflate, br, zstd"


def gunzip_all(gz):
    """The same gzip body through four decoders that share no code with the server: Python's gzip
    and zlib modules, and the system's `gzip -t` and `zcat` (skipped when gzip is not installed).
    Returns {decoder: decoded bytes or the error}; `gzip -t` gives b"ok" when the stream is valid.
    zlib must also end exactly at the end of the body: one member, nothing after its trailer."""
    out = {}
    try:
        out["gzip"] = gzip.decompress(gz)  # also checks the CRC-32 and the length
    except (OSError, EOFError) as e:
        out["gzip"] = e
    d = zlib.decompressobj(16 + zlib.MAX_WBITS)
    try:
        data = d.decompress(gz)
        out["zlib"] = data if d.eof and not d.unused_data else f"eof={d.eof}, {len(d.unused_data)} B after the end"
    except zlib.error as e:
        out["zlib"] = e
    if shutil.which("gzip") and shutil.which("zcat"):
        t = subprocess.run(["gzip", "-t"], input=gz, capture_output=True)
        out["gzip -t"] = b"ok" if t.returncode == 0 else t.stderr
        out["zcat"] = subprocess.run(["zcat"], input=gz, capture_output=True).stdout
    return out


def page_carries_state(srv, moment):
    """GET / (plain and gzip) against GET /s at this moment: the plain page is exactly the page of
    `--page` with the body of /s in its slot (or an empty slot when the state holds a `<`), and
    the gzip page decodes to that same plain page in every decoder. Returns the plain headers."""
    status, h, plain = srv.request("GET", "/")
    gz_status, gz_h, gz = srv.request("GET", "/", headers={"Accept-Encoding": BROWSER_ENCODING})
    state = raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1]
    embedded = state if b"<" not in state else b""
    expected = EMPTY_PAGE.replace(SLOT + b"</script>", SLOT + embedded + b"</script>", 1)
    check(f"the page carries the current state ({moment})",
          status == 200 and plain == expected and (embedded == b"" or SLOT + state + b"</script>" in plain),
          (status, len(plain), len(expected), state[:60]))
    decoded = gunzip_all(gz)
    check(f"gzip page decodes to the plain page ({moment}: {', '.join(decoded)})",
          gz_status == 200 and gz_h.get("content-encoding") == "gzip"
          and all(v == plain for k, v in decoded.items() if k != "gzip -t") and decoded.get("gzip -t", b"ok") == b"ok",
          {k: (v if isinstance(v, (str, Exception)) else len(v)) for k, v in decoded.items()})
    check(f"gzip and plain page carry the same ETag ({moment})",
          h.get("etag") == gz_h.get("etag") and h.get("etag", "").startswith('W/"'), (h.get("etag"), gz_h.get("etag")))
    return h


def main():
    global EMPTY_PAGE
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / ".bin" / "server").resolve()
    if not binary.exists():
        sys.exit(f"{binary} does not exist. Run ./scripts/dev.sh e2e, which builds it first.")
    EMPTY_PAGE = subprocess.run([str(binary), "--page"], capture_output=True, check=True).stdout
    data = Path(tempfile.mkdtemp(prefix="marathon-e2e-"))
    shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
    srv = Server(binary, data)
    srv.start()
    # Started first, checked last: a server one minute before the final moment, which crosses
    # it while the other sections run (FAKE_NOW has minutes only, so crossing takes up to 60 s).
    crossing = section_final_before(binary)
    try:
        run(srv)
    finally:
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)
    # durability.py imports this file as `e2e`; under that name it must be this very module, or
    # its checks would record their failures in a second copy of `failures`.
    sys.modules.setdefault("e2e", sys.modules[__name__])
    import durability
    durability.run(binary)
    big_file(binary)
    section_page_state(binary)
    section_rate_limits(binary)
    section_connection_cap(binary)
    section_cross_site(binary)
    section_final_after(binary, crossing)
    print(f"\n{'ALL PASSED' if not failures else 'FAILED: ' + ', '.join(failures)}")
    sys.exit(1 if failures else 0)


def run(srv):
    print("static files")
    status, h, body = srv.request("GET", "/")
    check("GET / is the HTML page", status == 200 and b"<!doctype html>" in body[:200].lower(), status)
    check("the page has no include line left", b"<!--include" not in body)
    # build.rs drops comment lines, trims every line and drops empty ones (docs/FRONTEND.md).
    page_lines = body.split(b"\n")
    check("the page ends with one newline", body.endswith(b"\n") and not body.endswith(b"\n\n"))
    page_lines = page_lines[:-1]
    check("no line of the page starts or ends with white space",
          all(line == line.strip() for line in page_lines),
          [line for line in page_lines if line != line.strip()][:3])
    check("the page has no comment lines",
          not any(line.startswith((b"/*", b"//", b"<!--")) for line in page_lines),
          [line for line in page_lines if line.startswith((b"/*", b"//", b"<!--"))][:3])
    check("the page has no empty line", b"" not in page_lines)
    # The page reads the public state in the line format (#39): GET /s, then GET /s/<version>.
    check("the page does not request /api/state", b"/api/state" not in body and b"'/s/'" in body)
    check("the page has an ETag", "etag" in h, h)
    page_etag0 = page_carries_state(srv, "no registrations").get("etag")
    check("the page ETag is unchanged when nothing changed",
          page_etag0 == h.get("etag") == srv.request("GET", "/")[1].get("etag"), (page_etag0, h.get("etag")))
    status, _, _ = srv.request("GET", "/", headers={"If-None-Match": h.get("etag", "")})
    check("GET / with its ETag answers 304", status == 304, status)
    # http.client sends `Accept-Encoding: identity`, so everything above got the plain page.
    plain, plain_headers = body, h
    check("plain request gets no Content-Encoding", "content-encoding" not in plain_headers, plain_headers)
    status, gz_headers, gz_body = srv.request("GET", "/", headers={"Accept-Encoding": "gzip, deflate, br, zstd"})
    check("gzip page: Content-Encoding is gzip", status == 200 and gz_headers.get("content-encoding") == "gzip",
          (status, gz_headers))
    try:
        decoded = gzip.decompress(gz_body)  # also checks the CRC-32 and the length
    except (OSError, EOFError) as e:
        decoded = e
    check("gzip page decodes to the plain page", decoded == plain, len(gz_body))
    check("both variants carry Vary and the same ETag",
          plain_headers.get("vary") == gz_headers.get("vary") == "Accept-Encoding"
          and plain_headers.get("etag") == gz_headers.get("etag")
          and plain_headers.get("etag", "").startswith('W/"'),
          (plain_headers, gz_headers))
    status, h304, body304 = srv.request("GET", "/", headers={"If-None-Match": plain_headers.get("etag", ""),
                                                            "Accept-Encoding": "gzip"})
    check("304 carries Vary, ETag and Cache-Control",
          status == 304 and body304 == b"" and h304.get("vary") == "Accept-Encoding"
          and h304.get("etag") == plain_headers.get("etag")
          and h304.get("cache-control") == "max-age=0, s-maxage=1",
          (status, h304))
    status, _, _ = srv.request("GET", "/", headers={"If-None-Match": plain_headers.get("etag", "").removeprefix("W/")})
    check("If-None-Match without W/ still answers 304", status == 304, status)
    # The content security policy (#64, docs/CSP.md): the one inline script by its SHA-256.
    policy = plain_headers.get("content-security-policy", "")
    scripts = re.findall(rb"<script>(.*?)</script>", plain, re.S)
    digest = base64.b64encode(hashlib.sha256(scripts[0]).digest()).decode() if scripts else "?"
    check("the page allows only its own script",
          len(scripts) == 1 and f"script-src 'sha256-{digest}';" in policy and policy.count("'sha256-") == 1
          and "default-src 'none';" in policy and "unsafe-eval" not in policy and "'self'" not in policy.split("script-src")[1].split(";")[0],
          (policy, digest))
    check("the page may not be framed", "frame-ancestors 'none'" in policy, policy)
    check("both page variants carry the same policy",
          policy and gz_headers.get("content-security-policy") == policy, gz_headers)
    etag_state = srv.request("GET", "/api/state")[1].get("etag", "")
    hot = [h304, srv.request("GET", "/api/state")[1], srv.request("GET", "/api/state", headers={"If-None-Match": etag_state})[1],
           srv.request("GET", "/s")[1]]
    check("security headers cost nothing on the hot path (304 of /, both answers of /api/state, /s)",
          not any("content-security-policy" in x or "x-content-type-options" in x for x in hot), hot)
    check("the page draws the QR code itself and loads no second script",
          b"qr.js" not in body and b"createElement('script')" not in body)
    gone, unknown = srv.request("GET", "/qr.js"), srv.request("GET", "/nope")
    check("GET /qr.js is gone (404, the same answer as any unknown path)",
          gone[0] == 404 and (gone[0], gone[2]) == (unknown[0], unknown[2]), (gone[0], gone[2]))
    check("unknown path answers 404", srv.request("GET", "/nope")[0] == 404)
    check("wrong method answers 405", srv.request("POST", "/api/state", {})[0] == 405)
    # #99: lean heads. RFC 9112 section 4 makes the reason phrase optional; the space after the
    # code is required. RFC 9110 section 15.5.6: a 405 names the methods the target takes.
    first = raw(srv.port, b"GET /api/state HTTP/1.1\r\n\r\n")
    check("the status line is the code and a space, no reason phrase", first == b"HTTP/1.1 200 ", first)
    wrong_get, wrong_post = srv.request("POST", "/api/state", {}), srv.request("GET", "/api/register")
    check("405 names the allowed methods",
          wrong_get[1].get("allow") == "GET, HEAD" and wrong_post[1].get("allow") == "POST"
          and srv.request("POST", "/api/account/me", {})[1].get("allow") == "GET, HEAD"
          and srv.request("GET", "/api/account/login")[1].get("allow") == "POST",
          (wrong_get[1], wrong_post[1]))
    nope = srv.request("GET", "/nope")
    check("errors have no body",
          all(r[2] == b"" and r[1].get("content-length") == "0" and "content-type" not in r[1]
              for r in [nope, wrong_get, wrong_post, srv.request("GET", "/api/account/nope")]),
          (nope, wrong_get, wrong_post))
    with socket.create_connection(("127.0.0.1", srv.port), timeout=5) as sock:
        sock.sendall(b"GARBAGE\r\n\r\n")
        garbage = b""
        while chunk := sock.recv(4096):
            garbage += chunk
    check("a refused request gets the constant bodiless 400",
          garbage.startswith(b"HTTP/1.1 400 \r\n") and garbage.endswith(b"Content-Length:0\r\n\r\n"), garbage)
    status, h_mine, _ = srv.request("GET", "/api/mine")
    _, h_state, _ = srv.request("GET", "/api/state")
    check("JSON has no charset parameter",
          status == 200 and h_mine.get("content-type") == "application/json"
          and h_state.get("content-type") == "application/json", (h_mine, h_state))
    # HEAD (RFC 9110 section 9.3.2): the status line and headers of the GET answer, no body.
    status, hh, hbody = raw_head(srv.port, "/")
    check("HEAD / has the headers of GET and no body",
          status == 200 and hbody == b"" and hh.get("content-length") == str(len(plain))
          and hh.get("etag") == plain_headers.get("etag"), (status, hh, hbody[:40]))
    _, state_headers, _ = srv.request("GET", "/api/state")
    status, hh, hbody = raw_head(srv.port, "/api/state", f"If-None-Match: {state_headers.get('etag', '')}\r\n")
    check("HEAD /api/state with its ETag answers 304", status == 304 and hbody == b"", (status, hh, hbody))
    s_get = raw_answer(srv.port, "/s")
    s_head = raw_answer(srv.port, "/s", "HEAD")
    check(f"HEAD /s is the {S_HEAD_BYTES}-byte head of GET /s", len(s_head) == S_HEAD_BYTES
          and s_get.startswith(s_head) and s_head.endswith(b"\r\n\r\n"), s_head)
    status, hh, hbody = raw_head(srv.port, "/nope")
    check("HEAD of an unknown path answers 404", status == 404 and hbody == b""
          and hh.get("content-length") == str(len(srv.request("GET", "/nope")[2])), (status, hh, hbody))
    status, hh, hbody = raw_head(srv.port, "/api/register")
    check("HEAD /api/register answers 405", status == 405 and hbody == b"", (status, hh, hbody))

    print("state")
    status, h, s = srv.json("GET", "/api/state")
    check("three races with their capacities", [(r["km"], r["capacity"]) for r in s["races"]] == [("21", 30), ("10", 40), ("42", 20)], s["races"])
    check("races start empty", all(r["taken"] == 0 for r in s["races"]) and s["list"] == [])
    check("state has no skew on the real clock", "skew" not in s, s.keys())
    check("local start time is given", s["races"][0]["local"] == "2027-04-17T09:00", s["races"][0])
    etag = h["etag"]
    status, h304, body = srv.request("GET", "/api/state", headers={"If-None-Match": etag})
    check("unchanged state answers 304 with no body", status == 304 and body == b"", (status, body))
    status, _, body = srv.request("GET", "/api/state", headers={"If-None-Match": "W/" + etag})
    check("a weak ETag (as a CDN sends it) answers 304", status == 304 and body == b"", (status, body))
    status, _, body = srv.request("GET", "/api/state", headers={"If-None-Match": '"x", ' + etag})
    check("a list of ETags answers 304", status == 304 and body == b"", (status, body))
    status, _, _ = srv.request("GET", "/api/state", headers={"If-None-Match": '"0000000000000000"'})
    check("another ETag answers 200", status == 200, status)

    print("state lines (GET /s)")
    answer = raw_answer(srv.port, "/s")
    check(f"GET /s on an empty server is exactly {S_HEAD_BYTES + len(S_EMPTY_BODY)} bytes",
          len(answer) == S_HEAD_BYTES + len(S_EMPTY_BODY) and answer.endswith(b"\r\n\r\n" + S_EMPTY_BODY)
          and len(answer.split(b"\r\n\r\n", 1)[0]) + 4 == S_HEAD_BYTES, answer)
    check("GET /s says max-age=5 and has no Content-Type", b"\r\nCache-Control:max-age=5\r\n" in answer
          and b"content-type" not in answer.lower(), answer)
    check("POST /s answers 405", srv.request("POST", "/s", {})[0] == 405)

    print("changes since a version (GET /s/<N>)")
    copy0 = state_copy(srv)
    check(f"GET /s/<current> is exactly the {len(S_NOTHING_NEW)}-byte 204",
          raw_answer(srv.port, f"/s/{copy0['version']}") == S_NOTHING_NEW, raw_answer(srv.port, "/s/0"))
    check("HEAD /s/<current> is the same 204", raw_answer(srv.port, "/s/0", "HEAD") == S_NOTHING_NEW)
    malformed = {p: raw(srv.port, f"GET {p} HTTP/1.1\r\nHost: x\r\n\r\n".encode())
                 for p in ["/s/", "/s/abc", "/s/-1", "/s/12345678901", "/s/1x", "/s/1/"]}
    check("malformed versions answer 404",
          all(first.startswith(b"HTTP/1.1 404") for first in malformed.values()), malformed)
    check("a version above u32::MAX gets the full state",
          raw_answer(srv.port, "/s/4294967296") == raw_answer(srv.port, "/s"), raw_answer(srv.port, "/s/4294967296"))
    ok, detail = vectors_pass()
    check("the Python decoder passes the shared vectors", ok, detail)
    # The page's own decoder (static/js/state.js, the module file itself) over the same vectors.
    if shutil.which("node"):
        r = subprocess.run(["node", str(ROOT / "test" / "page_decoder.js")], capture_output=True, text=True)
        check("the page's decoder passes the shared vectors (node)", r.returncode == 0, r.stdout + r.stderr)
    else:
        print("  skip the page's decoder passes the shared vectors (node is not installed)")

    print("registration rules")
    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M", "jmbg": "0101990715558"})
    check("wrong control digit is rejected", (status, d["error"]) == (400, "bad_jmbg"), (status, d))
    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M", "email": "ana@example"})
    check("bad e-mail is rejected", (status, d["error"]) == (400, "bad_email"), (status, d))
    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M", "name": "Ana Petrovic"})
    check("name must match the citizens database", (status, d["error"]) == (403, "not_verified"), (status, d))
    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M", "jmbg": "0101990715549"})
    check("valid JMBG that is not in the database", (status, d.get("error")) == (403, "not_verified"), (status, d))
    # #63: the two failures must not be told apart, or a wrong name would reveal that a JMBG exists.
    wrong_name = raw_post(srv.port, "/api/register", {**ANA, "race": "21", "shirt": "M", "name": "Ana Petrovic"})
    unknown_jmbg = raw_post(srv.port, "/api/register", {**ANA, "race": "21", "shirt": "M", "jmbg": "0101990715549"})
    check("a wrong name and an unknown JMBG get the same answer, byte for byte",
          wrong_name == unknown_jmbg and wrong_name.endswith(b'\r\n\r\n{"error":"not_verified"}'), (wrong_name, unknown_jmbg))
    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "5", "shirt": "M"})
    check("unknown race is rejected", (status, d["error"]) == (400, "bad_race"), (status, d))
    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "XXL"})
    check("unknown shirt size is rejected", (status, d["error"]) == (400, "bad_shirt"), (status, d))

    status, h, d = srv.json("POST", "/api/register", {**ANA, "name": "  ana   PETROVIĆ ", "race": "21", "shirt": "M"})
    reg = d.get("registration", {})
    check("registration succeeds (name case and spacing do not matter)", status == 201 and reg.get("num") == 101, (status, d))
    # #41: the page applies its own registration at this version and asks nothing more.
    check("register answers with the new version (the one in /s)", d.get("v") == version(srv), (d.get("v"), version(srv)))
    check("runner born 1990 pays the fee", reg.get("fee") is True, reg)
    page_etag1 = page_carries_state(srv, "after one registration").get("etag")
    check("the page ETag changes when the state changes", page_etag1 != page_etag0, (page_etag0, page_etag1))
    # Revalidation (docs/PAGE.md): a copy taken before the change is no longer current, so its tag
    # gets the whole new page; the current tag still gets the 113-byte 304.
    old_copy = srv.request("GET", "/", headers={"If-None-Match": page_etag0})
    new_copy = srv.request("GET", "/", headers={"If-None-Match": page_etag1})
    check("an ETag from before the change gets the whole new page, the current one a 304",
          old_copy[0] == 200 and old_copy[1].get("etag") == page_etag1 and new_copy[0] == 304,
          (old_copy[0], old_copy[1].get("etag"), new_copy[0]))
    check("status is open", reg.get("status") == "open", reg)
    check("receipt lists the required fields", all(x in d.get("receipt", "") for x in ["Startni broj", "101", "Petrović", ANA["jmbg"], ANA["email"], "17.04.2027. 09:00", "Startnina"]), d.get("receipt"))
    ana_cookie, ana_code = cookie_of(h), d.get("code", "")
    check("the answer with the code is not stored (Cache-Control: no-store)", h.get("cache-control") == "no-store", h)
    check("cookie is HttpOnly and limited to /api/mine", "httponly" in h.get("set-cookie", "").lower() and "Path=/api/mine" in h.get("set-cookie", ""), h.get("set-cookie"))

    print("QR code")
    qr = reg.get("qr", "")
    try:
        int(qr, 16)
        is_hex = True
    except ValueError:
        is_hex = False
    check("the registration carries a QR matrix of 126 hex digits", len(qr) == 126 and is_hex, qr)
    qr_text = f'{reg.get("num")} {reg.get("ref")}'
    check("the QR code holds the start number and the payment reference, nothing else",
          is_hex and len(qr) == 126 and qr_read(qr) == qr_text, (qr_read(qr) if is_hex and len(qr) == 126 else None, qr_text))
    if shutil.which("zbarimg") is not None and is_hex and len(qr) == 126:
        decoded = subprocess.run(["zbarimg", "-q", "--raw", "-"], input=qr_pgm(qr), capture_output=True).stdout.decode().strip()
        check("an independent decoder reads the QR code (zbarimg)", decoded == qr_text, decoded)
    elif shutil.which("zbarimg") is None:
        print("  skip an independent decoder reads the QR code (zbarimg is not installed)")
    else:
        check("an independent decoder reads the QR code (zbarimg)", False, qr)

    status, _, d = srv.json("POST", "/api/register", {**ANA, "race": "10", "shirt": "M"})
    check("second registration on the same day is rejected", (status, d["error"]) == (409, "day_taken"), (status, d))
    status, h, d = srv.json("POST", "/api/register", {**ANA, "race": "42", "shirt": "L"})
    check("registration on the other day succeeds", status == 201 and d["registration"]["num"] == 301, (status, d))
    ana_cookie2 = cookie_of(h)
    status, _, d = srv.json("POST", "/api/register", {**PETAR, "race": "21", "shirt": "S"})
    check("runner aged 77 on race day pays no fee", status == 201 and d["registration"]["fee"] is False, (status, d))
    petar_code = d.get("code", "")

    print("state after registrations")
    status, h2, s = srv.json("GET", "/api/state", headers={"If-None-Match": etag})
    check("changed state answers 200 with a new ETag", status == 200 and h2["etag"] != etag, (status, h2.get("etag")))
    check("the list shows number, name and race only", [101, "Ana Petrović", 0] in s["list"] and len(s["list"]) == 3, s["list"])
    check("no JMBG or e-mail leaks into the public state", ANA["jmbg"] not in json.dumps(s) and "example.rs" not in json.dumps(s))
    check("the public state has no QR data", b'"qr"' not in srv.request("GET", "/api/state")[2])
    lines = raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1]
    check("GET /s after three registrations", lines == S_EMPTY_BODY.replace(b"110", b"113", 1)
          + "1010Ana Petrović\n3012Ana Petrović\n1020Petar Simić\n".encode(), lines)
    check("GET /s lists the same runners as /api/state", *same_runners(srv))
    check("no JMBG or e-mail in /s", all(x.encode() not in lines for x in
          [ANA["jmbg"], PETAR["jmbg"], ANA["email"], PETAR["email"], "@"]), lines)
    copy3 = state_copy(srv)
    v = copy3["version"]
    status, head, body = since(srv.port, v - 1)
    check("GET /s/<older> answers only the changes",
          (status, body) == (200, f"10{v}\n1020Petar Simić\n".encode()) and len(head) == S_HEAD_BYTES, (status, head, body))
    caught, body = catch_up(srv, copy0)
    check("changes applied to an older copy give the list of /api/state",
          not body.startswith(b"11") and caught["list"] == api_list(srv) and caught["version"] == v, (body, caught))
    check("a version from the future gets the full state",
          raw_answer(srv.port, f"/s/{v + 1}") == raw_answer(srv.port, "/s"), raw_answer(srv.port, f"/s/{v + 1}"))
    answers = [raw_answer(srv.port, p) for p in [f"/s/{v}", f"/s/{v - 1}", f"/s/{v + 1}", "/s"]]
    check("state answers have max-age=5 and no ETag",
          all(b"\r\nCache-Control:max-age=5\r\n" in a.split(b"\r\n\r\n")[0] + b"\r\n"
              and not any(h in a.split(b"\r\n\r\n")[0].lower() for h in [b"etag", b"content-type", b"\r\ndate"])
              for a in answers), answers)

    print("own registrations")
    both = f"{ana_cookie}; {ana_cookie2}"
    status, _, mine = srv.json("GET", "/api/mine", headers={"Cookie": both})
    check("cookies give access to own registrations", status == 200 and sorted(m["num"] for m in mine) == [101, 301], mine)
    check("without a cookie the list is empty", srv.json("GET", "/api/mine")[2] == [])
    check("a forged cookie gives nothing", srv.json("GET", "/api/mine", headers={"Cookie": "p101=" + "0" * 32})[2] == [])
    status, h, body = srv.request("GET", "/api/mine/receipt/101", headers={"Cookie": both})
    check("receipt downloads as a text file", status == 200 and "attachment" in h.get("content-disposition", "") and b"Kod za otkazivanje" in body, (status, h))
    check("the receipt is not sniffed", h.get("x-content-type-options") == "nosniff", h)
    check("receipt is refused without the cookie", srv.request("GET", "/api/mine/receipt/101")[0] == 403)
    status, hh, hbody = raw_head(srv.port, "/api/mine", f"Cookie: {both}\r\n")
    get_mine = srv.request("GET", "/api/mine", headers={"Cookie": both})[2]
    check("HEAD /api/mine answers 200 with no body", status == 200 and hbody == b""
          and hh.get("content-length") == str(len(get_mine)) and hh.get("cache-control") == "no-store",
          (status, hh, hbody[:40]))
    status, hh, hbody = raw_head(srv.port, "/api/mine/receipt/101", f"Cookie: {both}\r\n")
    get_receipt = srv.request("GET", "/api/mine/receipt/101", headers={"Cookie": both})[2]
    check("HEAD of a receipt answers 200 with the headers of GET and no body",
          status == 200 and hbody == b"" and hh.get("content-length") == str(len(get_receipt))
          and "attachment" in hh.get("content-disposition", ""), (status, hh, hbody[:40]))
    status, _, found = srv.json("POST", "/api/lookup", {"jmbg": ANA["jmbg"], "email": ANA["email"]})
    check("lookup by JMBG and e-mail finds both", status == 200 and len(found) == 2, found)
    check("own registrations carry the same QR matrix",
          any(m["num"] == 101 and m.get("qr") == reg.get("qr") for m in mine), mine)
    check("a lookup answer has no QR matrix (it encodes the payment reference)",
          len(found) == 2 and all("qr" not in f for f in found), found)
    check("lookup with the wrong e-mail finds nothing", srv.json("POST", "/api/lookup", {"jmbg": ANA["jmbg"], "email": "x@example.rs"})[2] == [])
    section_lookup(srv)

    print("cancelling")
    status, _, d = srv.json("POST", "/api/mine/cancel", {"num": 101})
    check("cancel without cookie or code is refused", (status, d["error"]) == (403, "missing_code"), (status, d))
    status, _, d = srv.json("POST", "/api/mine/cancel", {"num": 101, "code": petar_code})
    check("cancel with somebody else's code is refused", (status, d["error"]) == (403, "bad_code"), (status, d))
    status, h, d = srv.json("POST", "/api/mine/cancel", {"num": 101}, headers={"Cookie": both})
    check("cancel with the cookie succeeds", status == 200 and "Max-Age=0" in h.get("set-cookie", ""), (status, h.get("set-cookie")))
    v_first = d.get("v")
    status, _, d = srv.json("POST", "/api/mine/cancel", {"num": 102, "code": petar_code})
    check("cancel with the code from the receipt succeeds", status == 200, (status, d))
    check("cancel answers with the new version (the one in /s)",
          d == {"ok": True, "v": version(srv)} and v_first == d["v"] - 1, (v_first, d, version(srv)))
    s = srv.json("GET", "/api/state")[2]
    check("cancelled places are free again", s["races"][0]["taken"] == 0 and [r[0] for r in s["list"]] == [301], s)
    status, _, body = since(srv.port, v)
    v_cancelled = state_copy(srv)["version"]
    check("a cancellation is a remove record",
          (status, body) == (200, f"10{v_cancelled}\n-101\n-102\n".encode()), (status, body))
    page_carries_state(srv, "after a cancellation")

    print("persistence")
    srv.stop()
    srv.start()
    s = srv.json("GET", "/api/state")[2]
    check("state survives a restart", [r[0] for r in s["list"]] == [301] and s["races"][2]["taken"] == 1, s)
    # The journal is rewritten at start (it held cancelled registrations), so the changes before
    # the restart may be gone: an older copy gets the changes or the full state, never a wrong list.
    caught, body = catch_up(srv, copy3)
    check("version and recent changes survive a restart",
          raw_answer(srv.port, f"/s/{v_cancelled}") == S_NOTHING_NEW
          and caught["list"] == api_list(srv) and caught["version"] == v_cancelled, (body, caught))
    status, _, d = srv.json("POST", "/api/register", {**PETAR, "race": "21", "shirt": "S"})
    check("start numbers are not reused after a restart", status == 201 and d["registration"]["num"] == 103, (status, d))
    code_103 = d.get("code", "")

    print("race for the last places (30 people at once, 19 places left)")
    people = []
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        for line in list(f)[1:]:
            j, first, last = line.strip().split(",")
            if j != ANA["jmbg"]:
                people.append({"name": f"{first} {last}", "jmbg": j, "email": "x@example.rs"})
    results = []

    def go(p):
        results.append(srv.json("POST", "/api/register", {**p, "race": "42", "shirt": "M"})[0])

    threads = [threading.Thread(target=go, args=(p,)) for p in people[:30]]
    [t.start() for t in threads]
    [t.join() for t in threads]
    check("exactly 19 succeed and 11 are told it is full", (results.count(201), results.count(409)) == (19, 11), (results.count(201), results.count(409)))
    s = srv.json("GET", "/api/state")[2]
    nums = [r[0] for r in s["list"] if r[2] == 2]
    check("the marathon is exactly full with unique numbers", s["races"][2]["taken"] == 20 and len(set(nums)) == 20, s["races"][2])
    status, _, d = srv.json("POST", "/api/register", {**people[40], "race": "42", "shirt": "M"})
    check("one more is rejected as full", (status, d["error"]) == (409, "full"), (status, d))

    print("protocol limits")
    check("garbage request line answers 400", raw(srv.port, b"GARBAGE\r\n\r\n").startswith(b"HTTP/1.1 400"))
    check("oversized header answers 431", raw(srv.port, b"GET / HTTP/1.1\r\nX: " + b"a" * 9000 + b"\r\n\r\n").startswith(b"HTTP/1.1 431"))
    check("oversized body answers 413", raw(srv.port, b"POST /api/register HTTP/1.1\r\nContent-Length: 999999\r\n\r\n").startswith(b"HTTP/1.1 413"))
    body = urllib.parse.urlencode({"jmbg": ANA["jmbg"], "email": ANA["email"]}).encode()
    check("header names are case-insensitive", raw(srv.port, b"POST /api/lookup HTTP/1.1\r\ncontent-length: %d\r\n\r\n%s" % (len(body), body)).startswith(b"HTTP/1.1 200"))
    two_pieces = b"GET /api/state HTTP/1.1\r\nHost: x\r\n\r\n"
    with socket.create_connection(("127.0.0.1", srv.port), timeout=5) as conn:
        conn.sendall(two_pieces[:20])
        time.sleep(0.05)
        conn.sendall(two_pieces[20:])
        first = conn.recv(4096).split(b"\r\n")[0]
    check("a request sent in two pieces is answered", first.startswith(b"HTTP/1.1 200"), first)
    check("bare LF line endings are accepted", raw(srv.port, b"GET /api/state HTTP/1.1\n\n").startswith(b"HTTP/1.1 200"))

    def lookup_with_body(size):
        """POST /api/lookup with Ana's JMBG and e-mail, padded with one more field to `size` bytes."""
        body = urllib.parse.urlencode({"jmbg": ANA["jmbg"], "email": ANA["email"]}).encode() + b"&pad="
        body += b"a" * (size - len(body))
        return raw(srv.port, b"POST /api/lookup HTTP/1.1\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
    first, over = lookup_with_body(2048), lookup_with_body(2049)
    check("a body of 2048 bytes is accepted and 2049 answers 413",
          first.startswith(b"HTTP/1.1 200") and over.startswith(b"HTTP/1.1 413"), (first, over))
    small_headers = b"".join(b"X-H%03d: %s\r\n" % (i, b"b" * 10) for i in range(250))  # 20 B each
    check("a head of 5000 bytes made of small headers answers 431",
          raw(srv.port, b"GET / HTTP/1.1\r\n" + small_headers + b"\r\n").startswith(b"HTTP/1.1 431"))
    check("Transfer-Encoding answers 501", raw(srv.port, b"POST /api/register HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").startswith(b"HTTP/1.1 501"))
    check("HTTP/2.0 answers 505", raw(srv.port, b"GET / HTTP/2.0\r\n\r\n").startswith(b"HTTP/1.1 505"))
    check("a lower-case method answers 400", raw(srv.port, b"get / HTTP/1.1\r\n\r\n").startswith(b"HTTP/1.1 400"))
    with socket.create_connection(("127.0.0.1", srv.port), timeout=10) as conn:
        conn.sendall(b"GET / HT")
        t = time.time()
        try:
            answer = conn.recv(4096)
        except OSError as e:  # a reset instead of a close would also show up here
            answer = repr(e).encode()
        waited = time.time() - t
    check(f"a client that never finishes its request is dropped after {DEADLINE_SECS} seconds",
          answer == b"" and DEADLINE_SECS - 0.5 <= waited <= DEADLINE_SECS + 1.5, (answer, waited))
    silent = [socket.create_connection(("127.0.0.1", srv.port)) for _ in range(4)]
    t = time.time()
    ok = srv.request("GET", "/api/state")[0] == 200
    check("a few silent connections do not block other clients", ok and time.time() - t < 1.0, time.time() - t)
    [c.close() for c in silent]

    section_number_range(srv, people)

    section_since_far(srv, people)

    section_clock(srv, code_103, people)

    section_trusted_proxy(srv)

    section_accounts(srv, people)

    section_vip_edit_cancel(srv, people)

    section_out_of_fds(srv.binary)

    loadgen_checks(srv, Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / ".bin" / "server").resolve().parent / "loadgen")


def big_file(binary):
    """citizens.bin written by the Python writer (test/gen_citizens.py) and read by the Rust
    reader, through the HTTP API: four hand-made people in two days and two regions, on a server
    with its own data folder. The fourth person is the corner of the 24-bit record (serial 999 and
    the last name of two lists); the second has Ana's JMBG with another name, so citizens.csv must win."""
    print("citizens.bin")
    g = gen_citizens
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-bin-"))
    srv = None
    try:
        (folder / "citizens.csv").write_text("jmbg,first_name,last_name\n0101990715557,Ana,Petrović\n", encoding="utf-8")
        n_last = len(g.LAST)
        # Records inside a block are ordered by region, then serial number.
        day0 = g.block([2, 1], [g.record(10, 2, 17, n_last), g.record(555, 1, 0, n_last), g.record(3, 19, 7, n_last)])
        day1 = g.block([0, 1], [g.record(999, 103, 143, n_last)])
        g.write_file(folder / "citizens.bin", 7305, [71, 72], g.MALE, g.FEMALE, g.LAST, [day0, day1])
        srv = Server(binary, folder)
        srv.start()

        def register(jmbg, name, race="21"):
            status, _, d = srv.json("POST", "/api/register", {"name": name, "jmbg": jmbg, "email": "x@example.rs",
                                                              "race": race, "shirt": "M"})
            return status, d or {}

        status, d = register("0101990710105", "Stefan Mitrović")
        check("a person who is only in citizens.bin can register",
              status == 201 and d.get("registration", {}).get("name") == "Stefan Mitrović", (status, d))
        status, d = register("0201990729994", "Živka Čolić", "42")
        check("the last serial number and the last names in the lists decode correctly",
              status == 201 and d.get("registration", {}).get("name") == "Živka Čolić", (status, d))
        status, d = register("0101990720038", "Goran Petrović")
        # Since #63 a wrong name and an unknown JMBG give the same `not_verified`; that the decoder
        # tells them apart is in the unit tests of src/citizens.rs.
        check("a wrong name for a person in citizens.bin is not verified",
              (status, d.get("error")) == (403, "not_verified"), (status, d))
        status, d = register("0101990710008", "Stefan Mitrović")
        check("a free serial number is not verified", (status, d.get("error")) == (403, "not_verified"), (status, d))
        status, d = register("0101990730106", "Stefan Mitrović")
        check("a region the file does not hold is not verified",
              (status, d.get("error")) == (403, "not_verified"), (status, d))
        answers = [register(j, "Stefan Mitrović") for j in ("3112989710102", "0301990710104")]
        check("days before and after the file are not verified",
              all((s, d.get("error")) == (403, "not_verified") for s, d in answers), answers)
        milica = register("0101990715557", "Milica Jovanović")
        ana = register("0101990715557", "Ana Petrović", "10")
        check("citizens.csv wins over citizens.bin",
              (milica[0], milica[1].get("error")) == (403, "not_verified") and ana[0] == 201, (milica, ana))
    finally:
        if srv is not None and srv.proc is not None:
            srv.stop()
        shutil.rmtree(folder, ignore_errors=True)

    # The server opens its data before it binds the socket, so the address does not matter.
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-bin-"))
    try:
        (folder / "citizens.csv").write_text("jmbg,first_name,last_name\n0101990715557,Ana,Petrović\n", encoding="utf-8")
        (folder / "citizens.bin").write_bytes(b"GRD1" + bytes(60))
        try:
            r = subprocess.run([str(binary)], env={"ADDR": "127.0.0.1:0", "DATA": str(folder), "PATH": "/usr/bin:/bin"},
                               capture_output=True, timeout=5)
            ok, detail = r.returncode != 0 and b"format version 1" in r.stderr, (r.returncode, r.stderr)
        except subprocess.TimeoutExpired:
            ok, detail = False, "the server kept running for 5 seconds with a GRD1 file"
        check("a citizens.bin of another format version stops the server", ok, detail)
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def section_page_state(binary):
    """The page with the state inside it at the two corners the main run does not reach: every
    place taken, and names made of every character the state format can carry, one of them with
    a `<`, which must leave the slot empty (the page then fetches GET /s). A server of its own,
    with a citizens.csv of two invented people; the full state comes from scripts/harness.py."""
    print("the page carries the state")
    # Every printable ASCII character except the comma, which separates the fields of
    # citizens.csv, and `<`; then letters of two and three bytes in UTF-8.
    every = "".join(chr(c) for c in range(0x21, 0x7f) if chr(c) not in ",<")
    people = [("0101990715557", "Ana", every + "ćčšđžĆČŠĐŽ€"), ("1503950712045", "Petar", "Si<mić")]
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-page-"))
    srv = None
    try:
        (folder / "citizens.csv").write_text("jmbg,first_name,last_name\n"
                                             + "".join(f"{j},{f},{l}\n" for j, f, l in people), encoding="utf-8")
        srv = Server(binary, folder)
        srv.start()
        cookies = []
        for jmbg, first, last in people:
            status, h, d = srv.json("POST", "/api/register", {"name": f"{first} {last}", "jmbg": jmbg,
                                                              "email": "x@example.rs", "race": "21", "shirt": "M"})
            check(f"{first} registers", status == 201, (status, d))
            cookies.append(cookie_of(h))
            state = raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1]
            if first == "Ana":
                check("a name with every character the format carries is in /s as it is",
                      f"{first} {last}".encode() in state, state)
                page_carries_state(srv, "a name with every printable character but `<`")
        _, _, plain = srv.request("GET", "/")
        check("a `<` in the state leaves the slot empty", plain == EMPTY_PAGE and b"Si<mi" in state, len(plain))
        page_carries_state(srv, "a name with `<`: empty slot")
        status, _, _ = srv.json("POST", "/api/mine/cancel", {"num": 102}, headers={"Cookie": cookies[1]})
        check("the runner with `<` cancels", status == 200, status)
        page_carries_state(srv, "the `<` cancelled: the state is embedded again")
    finally:
        if srv:
            srv.stop()
        shutil.rmtree(folder, ignore_errors=True)
    # The races filled one registration at a time, in the order of scripts/harness.py
    # (`fill_all`), and the gzip page decoded after EVERY registration (#72): about 90 different
    # states, each a different fixed Huffman block for HEAD + state in front of the same tail.
    sys.path.insert(0, str(ROOT / "scripts"))
    import harness
    data = harness.new_data_dir()
    srv = Server(binary, data)
    srv.start()
    try:
        with open(harness.CITIZENS, encoding="utf-8") as f:
            citizens = list(csv.DictReader(f))
        tried = {"sat": set(), "sun": set()}
        states, wrong = 0, []
        for race in srv.json("GET", "/api/state")[2]["races"]:
            km, day = race["km"], "sat" if race["km"] in harness.SATURDAY else "sun"
            need = race["capacity"] - race["taken"]
            for i, c in enumerate(citizens):
                if need <= 0:
                    break
                if c["jmbg"] in tried[day]:
                    continue
                tried[day].add(c["jmbg"])
                status, _, _ = srv.json("POST", "/api/register", {
                    "name": f'{c["first_name"]} {c["last_name"]}', "jmbg": c["jmbg"],
                    "email": f'runner{c["jmbg"][-5:]}@example.rs', "race": km,
                    "shirt": harness.SHIRTS[i % len(harness.SHIRTS)]})
                if status != 201:
                    continue  # an age rule of the race, say: the next person
                need -= 1
                states += 1
                plain = srv.request("GET", "/")[2]
                gz = srv.request("GET", "/", headers={"Accept-Encoding": BROWSER_ENCODING})[2]
                state = raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1]
                decoded = gunzip_all(gz)
                if (SLOT + state + b"</script>" not in plain or decoded.get("gzip -t", b"ok") != b"ok"
                        or any(v != plain for k, v in decoded.items() if k != "gzip -t")):
                    wrong.append((states, {k: (v if isinstance(v, (str, Exception)) else len(v)) for k, v in decoded.items()}))
        check(f"the gzip page decodes to the plain page with the state after every one of {states} registrations",
              states >= 90 and not wrong, (states, wrong[:3]))
        races = srv.json("GET", "/api/state")[2]["races"]
        check("every regular place is taken", all(r["taken"] == r["capacity"] for r in races), races)
        page_carries_state(srv, "every place taken")
    finally:
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)


def section_cross_site(binary):
    """POSTs a browser marks as sent from another site (#63, `router::cross_site`), on a server of
    its own: refused before any work, while our own page (`same-origin`), a client without the
    header and curl go through, and the lookup and the registration still work for them."""
    print("cross-site requests")
    data = Path(tempfile.mkdtemp(prefix="marathon-e2e-cross-"))
    shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
    srv = Server(binary, data)
    srv.start()
    try:
        v0, list0 = version(srv), api_list(srv)
        refused = {site: srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M"}, {"Sec-Fetch-Site": site})
                   for site in ("cross-site", "same-site", "none")}
        check("a cross-site POST is refused with 403 cross_site (also same-site and none)",
              all((s, d) == (403, {"error": "cross_site"}) for s, _, d in refused.values()), refused)
        check("a refused POST changes nothing", (version(srv), api_list(srv)) == (v0, list0), (version(srv), api_list(srv)))
        status, _, d = srv.json("POST", "/api/lookup", {"jmbg": ANA["jmbg"], "email": ANA["email"]}, {"Sec-Fetch-Site": "cross-site"})
        check("a cross-site lookup is refused", (status, d) == (403, {"error": "cross_site"}), (status, d))
        status, _, d = srv.json("POST", "/api/account/login", {"username": "nobody", "password": "whatever1"},
                                {"Sec-Fetch-Site": "cross-site"})
        check("a cross-site log-in is refused before any password is hashed", (status, d) == (403, {"error": "cross_site"}), (status, d))
        status, _, d = srv.json("GET", "/api/mine", headers={"Sec-Fetch-Site": "cross-site"})
        check("a cross-site GET is not refused", (status, d) == (200, []), (status, d))

        status, h, d = srv.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M"}, {"Sec-Fetch-Site": "same-origin"})
        check("a same-origin POST registers (201)", status == 201 and d.get("registration", {}).get("num") == 101, (status, d))
        status, _, d = srv.json("POST", "/api/register", {**PETAR, "race": "21", "shirt": "M"})
        check("a POST without the header registers (201)", status == 201 and d.get("registration", {}).get("num") == 102, (status, d))
        status, _, found = srv.json("POST", "/api/lookup", {"jmbg": ANA["jmbg"], "email": ANA["email"]}, {"Sec-Fetch-Site": "same-origin"})
        check("an honest visitor's lookup still finds the registration",
              status == 200 and [f.get("num") for f in found] == [101], (status, found))
        if shutil.which("curl"):
            r = subprocess.run(["curl", "-s", "-w", "\n%{http_code}", "--data-urlencode", f"jmbg={PETAR['jmbg']}",
                                "--data-urlencode", f"email={PETAR['email']}", f"http://127.0.0.1:{srv.port}/api/lookup"],
                               capture_output=True, text=True, timeout=10)
            body, _, code = r.stdout.rpartition("\n")
            found = json.loads(body) if code == "200" else body
            check("curl (no Sec-Fetch-Site) gets its lookup", code == "200" and [f.get("num") for f in found] == [102], r.stdout)
        else:
            print("  skip curl (no Sec-Fetch-Site) gets its lookup (curl is not installed)")
    finally:
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)


def section_rate_limits(binary):
    """The rate limits (src/limit.rs, docs/HTTP.md "Rate limits"), on servers of their own with
    the limits on. Every test client is 127.0.0.1, so the logical clients are told apart by the
    trusted proxy's header: TRUSTED_PROXY=127.0.0.1 and CF-Connecting-IP. Only reads are counted
    per loop; their checks use a server with one loop, the others the default number."""
    print("rate limits")
    unknown = {"jmbg": "1206985714747", "email": "marko@example.rs"}  # in the citizens file, never registered
    on, proxy = {"LIMITS": "on"}, {"LIMITS": "on", "TRUSTED_PROXY": "127.0.0.1"}
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-limits-"))
    servers = []

    def server(name, env, log=None):
        data = folder / name
        data.mkdir()
        shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
        srv = Server(binary, data)
        srv.start(env, log=log)
        servers.append(srv)
        return srv

    def at(address, **more):
        return {"CF-Connecting-IP": address, **more}

    def lookups(srv, n, headers):
        """The statuses of `n` lookups of a person with no registration, sent without pause;
        `headers` is a dict, or a function of the attempt's number that returns one."""
        out = []
        for i in range(n):
            status, h, body = srv.request("POST", "/api/lookup", unknown, headers(i) if callable(headers) else headers)
            out.append((status, h, body))
        return out

    try:
        # Limits off: said at start-up, and nothing is refused (the main run above relies on it).
        off = server("off", {"LIMITS": "off"}, log=folder / "off.log")
        check("LIMITS=off warns at start-up", "WARNING: rate limits are off" in (folder / "off.log").read_text())
        statuses = [s for s, _, _ in lookups(off, 20, {})]
        check("with LIMITS=off twenty wrong lookups all answer 200", statuses == [200] * 20, statuses)
        off.stop()
        servers.remove(off)

        c = server("c", proxy)
        got = lookups(c, 60, at("198.51.100.1"))
        statuses = [s for s, _, _ in got]
        check("ten wrong lookups, then 429", statuses.count(200) == 10 and statuses.count(429) >= 45
              and statuses[:10] == [200] * 10, statuses)
        refused = next(((h, body) for s, h, body in got if s == 429), ({}, b""))
        h, body = refused
        check("429 says when to come back and must not be cached",
              h.get("retry-after") == "4" and h.get("cache-control") == "no-store"
              and h.get("content-type") == "application/json" and body == b'{"error":"rate_limited"}', refused)
        status, _, d = c.json("POST", "/api/lookup", unknown, headers=at("198.51.100.2"))
        check("another address is not affected", (status, d) == (200, []), (status, d))

        got = [s for s, _, _ in lookups(c, 15, at("2001:db8:1:2::1"))]
        same = [s for s, _, _ in lookups(c, 1, at("2001:db8:1:2::ffff"))]
        other = [s for s, _, _ in lookups(c, 1, at("2001:db8:1:3::1"))]
        check("one IPv6 subscriber is one client", got[-1] == 429 and same == [429] and other == [200],
              (got, same, other))

        # Sign-ups with an empty form are refused (400) before any password hash, but each one
        # spends a token of the log-in bucket: 20 in a burst.
        statuses = [c.request("POST", "/api/account/register", {}, at("198.51.100.3"))[0] for _ in range(21)]
        status, h, _ = c.request("POST", "/api/account/register", {}, at("198.51.100.3"))
        check("log-in and sign-up attempts have a bucket of their own: 20, then 429",
              statuses == [400] * 20 + [429] and h.get("retry-after") == "10", (statuses, h))
        status, _, _ = c.request("POST", "/api/lookup", unknown, at("198.51.100.3"))
        check("an empty log-in bucket leaves the writes alone", status == 200, status)

        rounds_ok, slow = True, None
        for i in range(105):
            address = f"10.9.{i // 100}.{i % 100 + 1}"
            status, _, d = c.json("POST", "/api/register", {**ANA, "race": "21", "shirt": "M"}, headers=at(address))
            if status != 201:
                rounds_ok, slow = False, (i, "register", status, d)
                break
            status, _, d = c.json("POST", "/api/mine/cancel", {"num": d["registration"]["num"], "code": d["code"]},
                                  headers=at(address))
            if status != 200:
                rounds_ok, slow = False, (i, "cancel", status, d)
                break
        check("the whole server accepts 210 changes in a burst, from 105 addresses", rounds_ok, slow)
        extra = [c.request("POST", "/api/register", {**who, "race": "21", "shirt": "M"}, at(f"10.9.9.{n}"))
                 for n, who in ((1, ANA), (2, PETAR))]
        limited = [h for s, h, _ in extra if s == 429]
        check("after them the server refuses changes from a fresh address: 429, Retry-After: 5",
              limited and limited[0].get("retry-after") == "5" and limited[0].get("cache-control") == "no-store",
              [(s, b) for s, _, b in extra])

        b = server("b", on)
        statuses = [s for s, _, _ in lookups(b, 60, lambda i: {"CF-Connecting-IP": f"203.0.113.{i + 1}",
                                                              "X-Forwarded-For": f"192.0.2.{i + 1}"})]
        check("a client cannot escape by inventing an address header", statuses.count(200) <= 10, statuses)

        r = server("r", {**proxy, "LOOPS": "1"})
        statuses = [r.request("GET", "/api/state", headers=at("198.51.100.4"))[0] for _ in range(600)]
        check("reads are limited too: 240 in a burst, then 429",
              statuses.count(200) >= 240 and statuses.count(429) >= 1, (statuses.count(200), statuses.count(429)))
        status, h, _ = r.request("GET", "/", headers=at("198.51.100.4"))
        check("a refused read says to come back in a second", status == 429 and h.get("retry-after") == "1", (status, h))
        status = r.request("GET", "/api/state", headers=at("198.51.100.5"))[0]
        check("a flood of reads from one address does not refuse another", status == 200, status)
        time.sleep(0.1)  # 20 reads per second: two tokens are back
        status = r.request("GET", "/api/state", headers=at("198.51.100.4"))[0]
        check("after a short wait the reader is served again", status == 200, status)
    finally:
        for srv in servers:
            srv.stop()
        shutil.rmtree(folder, ignore_errors=True)


def section_connection_cap(binary):
    """The cap on open connections per client (src/limit.rs `Gate`, docs/HTTP.md "Open connections
    per client"), on servers of their own with the limits on and one loop, where the count is
    exact. On Linux every 127.x.y.z is loopback, so 127.0.0.2 is a second client without any setup."""
    print("open connections per client")
    per_client = 64  # limit::PER_CLIENT
    get = b"GET /api/state HTTP/1.1\r\nHost: x\r\n\r\n"
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-cap-"))
    servers, held = [], []

    def server(name, env):
        data = folder / name
        data.mkdir()
        shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
        srv = Server(binary, data)
        srv.start({"LIMITS": "on", "LOOPS": "1", **env})
        servers.append(srv)
        return srv

    def connect(srv, source):
        sock = socket.create_connection(("127.0.0.1", srv.port), timeout=5, source_address=(source, 0))
        held.append(sock)
        return sock

    def served(srv, source):
        """True if a GET on a new connection from `source` gets its 200. The loop accepts in the
        order of the kernel's queue, so every connection made before this one is in its table then."""
        with socket.create_connection(("127.0.0.1", srv.port), timeout=5, source_address=(source, 0)) as s:
            s.sendall(get)
            try:
                return s.recv(64).startswith(b"HTTP/1.1 200 ")
            except OSError:
                return False

    def closed(socks, wait):
        """How many of `socks` the server has closed within `wait` seconds: a closed one is readable."""
        poller = select.poll()  # not select.select: it fails for descriptor numbers over 1,023
        for sock in socks:
            poller.register(sock, select.POLLIN)
        return len(poller.poll(wait * 1000))

    try:
        srv = server("cap", {})
        mine = [connect(srv, "127.0.0.2") for _ in range(per_client)]
        check("another address is served while one holds its 64 silent connections", served(srv, "127.0.0.1"))
        check("all 64 connections of one address are kept", closed(mine, 0.2) == 0, closed(mine, 0))
        extra = connect(srv, "127.0.0.2")
        extra.settimeout(1)
        try:
            got = extra.recv(64)
        except OSError as e:
            got = repr(e).encode()
        check("the 65th connection of one address is closed at once, with nothing sent", got == b"", got)
        mine.pop().close()
        time.sleep(0.2)  # the loop sees the close and gives the seat back
        check("after one of them closes, that address is served again", served(srv, "127.0.0.2"))
        for sock in held:
            sock.close()
        held.clear()

        # Behind the tunnel every visitor arrives from the trusted proxy: it is never capped.
        p = server("proxy", {"TRUSTED_PROXY": "127.0.0.1"})
        tunnel = [connect(p, "127.0.0.1") for _ in range(per_client + 8)]
        check("the trusted proxy holds 72 connections and is still served",
              served(p, "127.0.0.1") and closed(tunnel, 0.2) == 0, closed(tunnel, 0))
    finally:
        for sock in held:
            sock.close()
        for srv in servers:
            srv.stop()
        shutil.rmtree(folder, ignore_errors=True)


def section_lookup(srv):
    """"My registrations" by JMBG and e-mail: malformed fields are named, not answered with []."""
    print("lookup")
    status, _, d = srv.json("POST", "/api/lookup", {"jmbg": "0101990715558", "email": ANA["email"]})
    check("lookup rejects a malformed JMBG", (status, d) == (400, {"error": "bad_jmbg"}), (status, d))
    status, _, d = srv.json("POST", "/api/lookup", {"jmbg": ANA["jmbg"], "email": "ana@example"})
    check("lookup rejects a malformed e-mail", (status, d) == (400, {"error": "bad_email"}), (status, d))
    status, _, found = srv.json("POST", "/api/lookup", {"jmbg": ANA["jmbg"], "email": ANA["email"]})
    keys = {"num", "name", "race", "shirt", "fee", "status"}
    check("lookup lists number, race, shirt, fee and status", status == 200 and found and keys <= set(found[0]), (status, found))
    check("lookup does not reveal the payment reference", found and all("ref" not in f for f in found), found)
    # Marko is in the citizens file but has not registered (yet: the race for the last places comes later).
    status, _, found = srv.json("POST", "/api/lookup", {"jmbg": "1206985714747", "email": "marko@example.rs"})
    check("lookup of a person with no registration is an empty list", (status, found) == (200, []), (status, found))


def section_number_range(srv, people):
    """Start numbers stay inside the race's block of 99 however often places are freed, and a
    typed cancellation code wins over a stale cookie. Uses half-marathon places only; PETAR
    keeps number 103 throughout."""
    print("start numbers")
    person = people[60]
    nums, ok = [], True
    for _ in range(120):
        status, _, d = srv.json("POST", "/api/register", {**person, "race": "21", "shirt": "M"})
        if status != 201:
            ok = False
            break
        num = d["registration"]["num"]
        nums.append(num)
        if srv.json("POST", "/api/mine/cancel", {"num": num, "code": d["code"]})[0] != 200:
            ok = False
            break
    check("120 register and cancel rounds stay inside the race's numbers",
          ok and len(nums) == 120 and all(101 <= n <= 199 for n in nums) and 103 not in nums,
          (len(nums), [n for n in nums if not 101 <= n <= 199 or n == 103][:5]))

    status, _, d = srv.json("POST", "/api/register", {**people[61], "race": "21", "shirt": "M"})
    num = d.get("registration", {}).get("num")
    status, _, d = srv.json("POST", "/api/mine/cancel", {"num": num, "code": d.get("code", "")},
                            headers={"Cookie": f"p{num}=" + "0" * 32})
    check("a typed code works even with a stale cookie", status == 200, (status, d))


def section_since_far(srv, people):
    """A copy more than 32 versions behind gets the full state: 17 register and cancel pairs are
    34 changes. They are in the half marathon, whose numbers `section_number_range` has already
    moved on; the clock section still expects the 10 km race's first number."""
    print("changes since a version far behind")
    old = state_copy(srv)
    person = people[62]
    ok = True
    for _ in range(17):
        status, _, d = srv.json("POST", "/api/register", {**person, "race": "21", "shirt": "M"})
        num = d.get("registration", {}).get("num")
        ok = ok and status == 201 and srv.json("POST", "/api/mine/cancel", {"num": num, "code": d.get("code", "")})[0] == 200
    v = state_copy(srv)["version"]
    full = raw_answer(srv.port, "/s")
    status, _, body = since(srv.port, v - 1)
    check("a version more than 32 behind gets the full state",
          ok and v == old["version"] + 34 and raw_answer(srv.port, f"/s/{old['version']}") == full
          and raw_answer(srv.port, f"/s/{v - 33}") == full
          and (status, body) == (200, f"10{v}\n-{num}\n".encode()), (ok, v, old["version"], status, body))
    caught, body = catch_up(srv, old)
    check("the full state brings a copy far behind to the list of /api/state",
          body.startswith(b"11") and caught["list"] == api_list(srv) and caught["version"] == v, body[:40])


def section_clock(srv, petar_code, people):
    """The test clock (FAKE_NOW): the 48-hour rule and the statuses, which the real clock
    cannot reach before April 2027. `petar_code` cancels PETAR's half-marathon number 103."""
    print("clock")

    def status_of(person, num):
        found = srv.json("POST", "/api/lookup", {"jmbg": person["jmbg"], "email": person["email"]})[2]
        return next((r.get("status") for r in found if r.get("num") == num), None)

    srv.stop()
    srv.start({"FAKE_NOW": "2027-04-15T09:00"})
    # 2027-04-15 09:00 in Belgrade is summer time (+2h): 07:00 UTC.
    expected = calendar.timegm((2027, 4, 15, 7, 0, 0)) - time.time()
    s = srv.json("GET", "/api/state")[2]
    check("state carries the clock skew", abs(s.get("skew", 0) - expected) < 60, (s.get("skew"), expected))
    ok, detail = same_runners(srv)
    check("GET /s carries the same clock skew (t<seconds>)", ok and detail[0]["skew"] != 0, detail)
    status, _, d = srv.json("POST", "/api/register", {**people[44], "race": "21", "shirt": "M"})
    check("registration is refused from 48 hours before the start", (status, d.get("error")) == (409, "closed"), (status, d))
    status, _, d = srv.json("POST", "/api/register", {**people[45], "race": "10", "shirt": "M"})
    check("a race that is still open accepts", status == 201 and d["registration"]["num"] == 201, (status, d))
    check("lookup shows locked in the last 48 hours", status_of(PETAR, 103) == "locked", status_of(PETAR, 103))
    status, _, d = srv.json("POST", "/api/mine/cancel", {"num": 103, "code": petar_code})
    check("cancelling is refused in the last 48 hours", (status, d.get("error")) == (409, "cancel_closed"), (status, d))

    srv.stop()
    srv.start({"FAKE_NOW": "2027-04-17T09:01"})
    check("lookup shows finished after the start", status_of(PETAR, 103) == "finished", status_of(PETAR, 103))
    check("lookup shows locked for tomorrow's race", status_of(ANA, 301) == "locked", status_of(ANA, 301))

    srv.stop()
    p = subprocess.run([str(srv.binary)], env=srv.env({"FAKE_NOW": "2027-04-15 09:00"}),
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
    check("a malformed FAKE_NOW stops the server with exit code 2", p.returncode == 2, p.returncode)
    # IO chose the thread pool until #32 removed it: a leftover setting is refused, not ignored.
    p = subprocess.run([str(srv.binary)], env=srv.env({"IO": "threads"}),
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=10)
    check("IO=threads stops the server with exit code 2 and says the setting no longer exists",
          p.returncode == 2 and b"IO no longer exists" in p.stderr, (p.returncode, p.stderr[-200:]))

    srv.start()


# The final state (docs/STATE-PROTOCOL.md, "The final state"): from 2027-04-16 08:00 in Belgrade
# (06:00 UTC), 48 hours before the marathon, the last race to close, nothing public can change.
# `GET /s/<V>` once final: a 200 whose body is the header alone (5 bytes for a two-digit version).
S_FINAL_HEAD = b"HTTP/1.1 200 \r\nConnection:close\r\nCache-Control:max-age=86400\r\nContent-Length:5\r\n\r\n"


def final_people():
    """Citizens 1 to 4 of data/citizens.csv as the forms want them."""
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        rows = list(csv.DictReader(f))[:4]
    return [{"name": f'{r["first_name"]} {r["last_name"]}', "jmbg": r["jmbg"], "email": f"final{i}@example.rs"}
            for i, r in enumerate(rows)]


def final_server(binary, fake_now):
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-final-"))
    shutil.copy(ROOT / "data" / "citizens.csv", folder / "citizens.csv")
    srv = Server(binary, folder)
    srv.start({"FAKE_NOW": fake_now})
    return srv, folder


def final_call(srv, path, form, session=None):
    status, h, body = srv.request("POST", path, form, {"Cookie": "s=" + session} if session else {})
    return status, h.get("set-cookie", "").split(";")[0].removeprefix("s="), json.loads(body) if body else {}


def cache_of(answer):
    head = answer.split(b"\r\n\r\n", 1)[0].decode("latin-1")
    return next((l.split(":", 1)[1] for l in head.split("\r\n") if l.lower().startswith("cache-control:")), None)


def section_final_before(binary):
    """A server whose clock starts one minute before the final moment (FAKE_NOW 07:59): every
    rule is still open for the marathon, and the state is not final. Returns what
    `section_final_after` needs to check the same server after it crossed the moment."""
    print("one minute before the final moment")
    srv, folder = final_server(binary, "2027-04-16T07:59")
    started = time.time()
    ana, petar, vesna, _ = final_people()
    status, _, d = final_call(srv, "/api/register", {**ana, "race": "42", "shirt": "M"})
    check("final-1min: the marathon still takes a registration", status == 201, (status, d))
    status, _, d = final_call(srv, "/api/register", {**petar, "race": "42", "shirt": "M"})
    petar_num, petar_code = d.get("registration", {}).get("num"), d.get("code")
    check("final-1min: and a second one", status == 201, (status, d))
    status, session, d = final_call(srv, "/api/account/register", {"username": "final_v", "password": "password final",
                                                                   **vesna})
    status, _, d = final_call(srv, "/api/account/reg", {"race": "42", "shirt": "M"}, session)
    vesna_num = d.get("registration", {}).get("num")
    check("final-1min: a registration through an account", status == 201, (status, d))
    status, _, d = final_call(srv, "/api/account/reg/edit", {"num": vesna_num, "race": "42", "shirt": "L"}, session)
    check("final-1min: an edit is accepted", status == 200, (status, d))
    status, _, d = final_call(srv, "/api/mine/cancel", {"num": petar_num, "code": petar_code})
    check("final-1min: a cancellation is accepted", status == 200, (status, d))
    status, _, d = final_call(srv, "/api/register", {**petar, "race": "42", "shirt": "M"})
    petar_num, petar_code = d.get("registration", {}).get("num"), d.get("code")
    check("final-1min: the freed place is taken again", status == 201, (status, d))
    full = raw_answer(srv.port, "/s")
    v = decode_state(full.split(b"\r\n\r\n", 1)[1].decode(), {})["version"]
    check("final-1min: /s is a RESET without FINAL, max-age=5",
          full.split(b"\r\n\r\n", 1)[1].startswith(f"11{v}\n".encode()) and cache_of(full) == "max-age=5", full[:120])
    check("final-1min: /s/<current> is the empty 204", raw_answer(srv.port, f"/s/{v}") == S_NOTHING_NEW,
          raw_answer(srv.port, f"/s/{v}"))
    page = raw_answer(srv.port, "/")
    check("final-1min: the page is cached for a second by shared caches only",
          cache_of(page) == "max-age=0, s-maxage=1", cache_of(page))
    # Watches /s four times a second from now on, while the other sections run, and notes when it
    # first carries FINAL. Nothing else is asked of this server until `section_final_after`.
    seen = {}

    def watch():
        while time.time() < started + 75:
            try:
                if raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1].startswith(b"13"):
                    seen["at"] = time.time() - started
                    return
            except OSError:
                pass
            time.sleep(0.25)

    watcher = threading.Thread(target=watch, daemon=True)
    watcher.start()
    return {"srv": srv, "folder": folder, "v": v, "session": session, "vesna": vesna_num,
            "petar": (petar_num, petar_code), "watcher": watcher, "seen": seen}


def section_final_after(binary, crossing):
    """The same server after its clock passed the final moment while it ran (no request made it
    final: the event loop's timer did), and a server started one minute after it (FAKE_NOW
    08:01). Both must answer FINAL with a day of caching and refuse every public change."""
    print("the final moment")
    srv, v = crossing["srv"], crossing["v"]
    try:
        # FAKE_NOW is whole minutes, so the moment comes at most 60 s after the start; the loop
        # wakes up to a second after it, and the watcher looks four times a second.
        crossing["watcher"].join()
        at = crossing["seen"].get("at")
        body = raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1]
        check("the running server turned final by itself when its clock passed the moment",
              at is not None and at <= 62 and body.startswith(f"13{v}\n".encode()), (at, body[:20]))
        print(f"       FINAL first seen {at if at is None else round(at, 1)} s after the start at 07:59 (FAKE_NOW)")
        final_checks(srv, crossing, v, "crossed")
    finally:
        srv.stop()
        shutil.rmtree(crossing["folder"], ignore_errors=True)

    print("one minute after the final moment")
    srv, folder = final_server(binary, "2027-04-16T08:01")
    try:
        final_checks(srv, {"session": None, "vesna": None, "petar": (None, None)}, 0, "final+1min")
    finally:
        srv.stop()
        shutil.rmtree(folder, ignore_errors=True)


def final_checks(srv, known, v, label):
    """Every answer of a final server, `v` the version it should hold."""
    full = raw_answer(srv.port, "/s")
    head, _, body = full.partition(b"\r\n\r\n")
    check(f"{label}: /s carries FINAL (flags 3) and max-age=86400",
          body.startswith(f"13{v}\n".encode()) and cache_of(full) == "max-age=86400", full[:120])
    nothing = raw_answer(srv.port, f"/s/{v}")
    want = S_FINAL_HEAD.replace(b"Length:5", f"Length:{len(str(v)) + 3}".encode()) + f"12{v}\n".encode()
    check(f"{label}: /s/<current> is the final header alone (200, {len(want)} B)", nothing == want, nothing)
    if v > 0:
        older = raw_answer(srv.port, f"/s/{v - 1}")
        check(f"{label}: an older copy gets its changes with FINAL, cached for a day",
              older.split(b"\r\n\r\n", 1)[1].startswith(f"12{v}\n".encode()) and cache_of(older) == "max-age=86400", older)
    far = raw_answer(srv.port, f"/s/{v + 5}")
    check(f"{label}: a version from the future gets the final full state", far == full, far[:120])
    page = raw_answer(srv.port, "/")
    check(f"{label}: the page carries the final state and is cached for a day",
          cache_of(page) == "max-age=86400" and body in page, cache_of(page))
    etag = next(l.split(":", 1)[1] for l in page.split(b"\r\n\r\n", 1)[0].decode("latin-1").split("\r\n")
                if l.lower().startswith("etag:"))
    with socket.create_connection(("127.0.0.1", srv.port), timeout=5) as c:
        c.sendall(f"GET / HTTP/1.1\r\nHost: x\r\nIf-None-Match: {etag}\r\n\r\n".encode())
        not_modified = b""
        while chunk := c.recv(65536):
            not_modified += chunk
    check(f"{label}: a 304 of the page is {len(not_modified)} B with a day of caching",
          not_modified.startswith(b"HTTP/1.1 304 ") and cache_of(not_modified) == "max-age=86400", not_modified)
    print(f"       bytes: /s {len(full)} (head {len(head) + 4}), /s/<V> {len(nothing)}, page plain {len(page)}, "
          f"page 304 {len(not_modified)}")

    ana, _, _, other = final_people()
    status, _, d = final_call(srv, "/api/register", {**other, "race": "42", "shirt": "M"})
    check(f"{label}: registering is refused with closed", (status, d.get("error")) == (409, "closed"), (status, d))
    num, code = known["petar"]
    if num:
        status, _, d = final_call(srv, "/api/mine/cancel", {"num": num, "code": code})
        check(f"{label}: cancelling is refused with cancel_closed", (status, d.get("error")) == (409, "cancel_closed"), (status, d))
    if known["session"]:
        session, vnum = known["session"], known["vesna"]
        status, _, d = final_call(srv, "/api/account/reg/edit", {"num": vnum, "race": "42", "shirt": "S"}, session)
        check(f"{label}: an edit is refused with edit_closed", (status, d.get("error")) == (409, "edit_closed"), (status, d))
        status, _, d = final_call(srv, "/api/account/reg/cancel", {"num": vnum}, session)
        check(f"{label}: cancelling through the account is refused", (status, d.get("error")) == (409, "cancel_closed"),
              (status, d))
    # A new account changes nothing public: it is still accepted and makes a version, and the
    # state stays final with the same runners.
    status, _, d = final_call(srv, "/api/account/register", {"username": "final_late", "password": "password late", **ana})
    after = raw_answer(srv.port, "/s").split(b"\r\n\r\n", 1)[1]
    check(f"{label}: a new account is still accepted and the state stays final",
          status == 201 and after.startswith(f"13{v + 1}\n".encode()) and after.split(b"\n", 1)[1] == body.split(b"\n", 1)[1],
          (status, d, after[:20]))


def section_trusted_proxy(srv):
    """TRUSTED_PROXY (src/client.rs): which mode is active is printed at start-up, a malformed
    value stops the server, and a CF-Connecting-IP header, believed or not, changes no answer.
    Whom the server believes is proved by the unit tests of src/client.rs; it shows in answers
    only once the limits use it."""
    print("trusted proxy")
    folder = Path(tempfile.mkdtemp(prefix="marathon-e2e-proxy-"))
    try:
        srv.stop()
        srv.start({"TRUSTED_PROXY": "127.0.0.1"}, log=folder / "proxy.log")
        log = (folder / "proxy.log").read_text()
        check("TRUSTED_PROXY prints the proxy mode at start-up",
              "CF-Connecting-IP when the TCP peer is 127.0.0.1" in log, log)
        plain = srv.request("GET", "/api/state")
        ok = all(srv.request("GET", "/api/state", headers={"CF-Connecting-IP": value}) == plain
                 for value in ("198.51.100.7", "2001:db8::1", "nope", "198.51.100.7, 203.0.113.9"))
        with socket.create_connection(("127.0.0.1", srv.port), timeout=5) as s:
            s.sendall(b"GET /api/state HTTP/1.1\r\nCF-Connecting-IP: 198.51.100.7\r\n"
                      b"CF-Connecting-IP: 203.0.113.9\r\n\r\n")
            twice = s.recv(64)
        check("a CF-Connecting-IP header, once, twice or malformed, changes no answer",
              ok and plain[0] == 200 and twice.startswith(b"HTTP/1.1 200"), (plain[0], twice))
        srv.stop()

        p = subprocess.run([str(srv.binary)], env=srv.env({"TRUSTED_PROXY": "proxy.example"}),
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
        check("a malformed TRUSTED_PROXY stops the server with exit code 2", p.returncode == 2, p.returncode)

        srv.start(log=folder / "plain.log")
        log = (folder / "plain.log").read_text()
        check("without TRUSTED_PROXY the client is the TCP peer, and it says so",
              "the TCP peer (TRUSTED_PROXY is not set)" in log, log)
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def section_accounts(srv, people):
    """User accounts (sign-up, log-in, sessions) and registering while logged in. Uses people[70]
    to people[79], the half marathon and the 10 km race (the marathon is full by now). Every
    sign-up and log-in costs one password hash, so accounts are made once and reused.

    The server runs with its output going to a file, so the checks can show that no password,
    no username and no JMBG ever reaches a log line."""
    print("accounts")
    log = srv.data / "server-output.log"
    srv.stop()
    srv.start(log=log)
    answers = []  # every answer body of this section, searched for the passwords at the end

    def call(method, path, form=None, session=None, cookie=None):
        headers = {}
        if session is not None:
            headers["Cookie"] = "s=" + session
        if cookie is not None:
            headers["Cookie"] = cookie
        status, h, body = srv.request(method, path, form, headers)
        answers.append(body)
        is_json = h.get("content-type", "").startswith("application/json")
        return status, h, (json.loads(body) if is_json else body)

    def session_of(h):
        """`s=<token>; HttpOnly; ...` -> `<token>`"""
        return h.get("set-cookie", "").split(";")[0].removeprefix("s=")

    def person(i, username, password):
        p = people[i]
        return {"username": username, "password": password, "name": p["name"], "jmbg": p["jmbg"],
                "email": f"runner{i}@example.rs"}

    pw_a, pw_b = "correct horse 70", "battery staple 74"
    a = person(70, "Runner_A", pw_a)
    b = person(74, "runner_b", pw_b)

    status, _, d = call("POST", "/api/account/register", {**a, "username": "ab"})
    check("account: a short username is rejected", (status, d) == (400, {"error": "bad_username"}), (status, d))
    status, _, d = call("POST", "/api/account/register", {**a, "password": "short"})
    check("account: a short password is rejected", (status, d) == (400, {"error": "bad_password"}), (status, d))
    status, _, d = call("POST", "/api/account/register", {**a, "name": people[71]["name"]})
    check("account: a wrong name for the JMBG is rejected", (status, d) == (403, {"error": "not_verified"}), (status, d))
    wrong_name = raw_post(srv.port, "/api/account/register", {**a, "name": people[71]["name"]})
    unknown_jmbg = raw_post(srv.port, "/api/account/register", {**a, "jmbg": "0101990715565"})
    check("account: a wrong name and an unknown JMBG get the same answer, byte for byte",
          wrong_name == unknown_jmbg and wrong_name.endswith(b'\r\n\r\n{"error":"not_verified"}'), (wrong_name, unknown_jmbg))

    _, h_before, state_before = srv.request("GET", "/api/state")
    status, h, d = call("POST", "/api/account/register", a)
    session_a = session_of(h)
    check("account: sign-up succeeds and logs in at once, with its registrations and the new version",
          status == 201 and d == {"account": {"username": "runner_a", "name": people[70]["name"]}, "registrations": [],
                                  "v": version(srv)} and len(session_a) == 32
          and call("GET", "/api/account/me", session=session_a)[0] == 200, (status, d, h.get("set-cookie")))
    attrs = [x.strip() for x in h.get("set-cookie", "").split(";")[1:]]
    check("account: the session cookie is HttpOnly, SameSite=Strict and limited to /api/account",
          sorted(attrs) == sorted(["HttpOnly", "SameSite=Strict", "Path=/api/account", "Max-Age=604800"]), attrs)
    check("account: answers are never cached", h.get("cache-control") == "no-store", h.get("cache-control"))
    _, h_after, state_after = srv.request("GET", "/api/state")
    check("account: nothing about accounts is in the public state",
          h_after.get("etag") == h_before.get("etag") and state_after == state_before
          and b"runner_a" not in state_after.lower() and b"runner70" not in state_after,
          (h_before.get("etag"), h_after.get("etag")))

    status, _, d = call("POST", "/api/account/register", {**person(71, "RUNNER_a", "another one 71")})
    check("account: the same username in other letter case is taken", (status, d) == (409, {"error": "username_taken"}), (status, d))
    status, _, d = call("POST", "/api/account/register", {**a, "username": "runner_a2"})
    check("account: the same JMBG under another username is taken", (status, d) == (409, {"error": "jmbg_taken"}), (status, d))

    results = []

    def sign_up(i):
        results.append(call("POST", "/api/account/register", person(i, "same_moment", f"password {i}"))[:3:2])

    threads = [threading.Thread(target=sign_up, args=(i,)) for i in (72, 73)]
    [t.start() for t in threads]
    [t.join() for t in threads]
    codes = sorted(r[0] for r in results)
    check("account: two sign-ups at once for one username, exactly one succeeds",
          codes == [201, 409] and {"error": "username_taken"} in [r[1] for r in results], results)

    status, _, d = call("GET", "/api/account/me")
    check("account: me without a session answers 401", (status, d) == (401, {"error": "no_session"}), (status, d))
    status, _, d = call("GET", "/api/account/me", session="0" * 32)
    check("account: an unknown session answers 401", (status, d) == (401, {"error": "no_session"}), (status, d))
    status, _, d = call("GET", "/api/account/me", session=session_a)
    check("account: me names the logged-in user",
          status == 200 and d.get("account") == {"username": "runner_a", "name": people[70]["name"]}
          and d.get("registrations") == [], (status, d))

    wrong = call("POST", "/api/account/login", {"username": "runner_a", "password": pw_a + "!"})
    check("account: a wrong password is refused", wrong[0] == 403 and wrong[2] == {"error": "bad_login"}, wrong[::2])
    unknown = call("POST", "/api/account/login", {"username": "nobody_here", "password": pw_a})
    check("account: an unknown user is refused with the same code",
          (unknown[0], unknown[2]) == (wrong[0], wrong[2]) and answers[-1] == answers[-2], (unknown[::2], wrong[::2]))
    by_email = call("POST", "/api/account/login", {"username": a["email"], "password": pw_a})
    check("account: an e-mail address in place of the username is refused with the same code",
          (by_email[0], by_email[2]) == (wrong[0], wrong[2]), by_email[::2])

    status, h, d = call("POST", "/api/account/login", {"username": "  RUNNER_A ", "password": pw_a})
    session_a2 = session_of(h)
    status_me, _, me = call("GET", "/api/account/me", session=session_a2)
    check("account: log in gives a working session",
          status == 200 and d.get("account", {}).get("username") == "runner_a" and session_a2 != session_a
          and status_me == 200 and me.get("account", {}).get("username") == "runner_a", (status, d, status_me))
    status, h, d = call("POST", "/api/account/logout", session=session_a2)
    after = call("GET", "/api/account/me", session=session_a2)[0]
    check("account: log out ends the session on the server",
          (status, d) == (200, {"ok": True}) and "Max-Age=0" in h.get("set-cookie", "") and after == 401,
          (status, d, h.get("set-cookie"), after))
    status, _, d = call("POST", "/api/account/logout")
    check("account: log out without a session still answers 200", (status, d) == (200, {"ok": True}), (status, d))

    status, _, d = call("POST", "/api/account/reg", {"race": "21", "shirt": "L"})
    check("account: reg without a session answers 401", (status, d) == (401, {"error": "no_session"}), (status, d))
    status, h, d = call("POST", "/api/account/reg", {"race": "21", "shirt": "L"}, session=session_a)
    reg_a = (d or {}).get("registration", {})
    receipt_a = (d or {}).get("receipt", "")
    check("account: registration needs only race and shirt",
          status == 201 and reg_a.get("race") == "21" and reg_a.get("name") == people[70]["name"]
          and people[70]["jmbg"] in receipt_a and a["email"] in receipt_a and "Kod za otkazivanje" not in receipt_a
          and "code" not in d and "set-cookie" not in h, (status, d))
    status, _, d = call("POST", "/api/account/reg", {"race": "10", "shirt": "L"}, session=session_a)
    check("account: one registration per day also holds when logged in", (status, d) == (409, {"error": "day_taken"}), (status, d))
    status, _, d = call("POST", "/api/account/reg", {"race": "5", "shirt": "L"}, session=session_a)
    check("account: an unknown race is rejected", (status, d) == (400, {"error": "bad_race"}), (status, d))
    status, _, d = call("POST", "/api/account/reg", {"race": "42", "shirt": "L"}, session=session_a)
    check("account: a full race is refused when logged in", (status, d) == (409, {"error": "full"}), (status, d))
    status, _, d = call("GET", "/api/account/me", session=session_a)
    regs = (d or {}).get("registrations", [])
    check("account: me lists own registrations with status",
          status == 200 and [(r["num"], r["status"]) for r in regs] == [(reg_a.get("num"), "open")]
          and regs[0].get("qr") == reg_a.get("qr") and len(reg_a.get("qr", "")) == 126, (status, d))

    # B registers without an account first, then signs up with the same JMBG and e-mail.
    status, _, d = call("POST", "/api/register", {"name": b["name"], "jmbg": b["jmbg"], "email": b["email"],
                                                  "race": "10", "shirt": "S"})
    num_b = (d or {}).get("registration", {}).get("num")
    status, h, _ = call("POST", "/api/account/register", b)
    session_b = session_of(h)
    status_me, _, d = call("GET", "/api/account/me", session=session_b)
    nums_b = [r["num"] for r in (d or {}).get("registrations", [])]
    check("account: a registration made earlier without an account appears in me",
          status == 201 and status_me == 200 and nums_b == [num_b], (status, status_me, nums_b, num_b))
    check("account: one account does not see another account's registrations",
          reg_a.get("num") not in nums_b, nums_b)
    # B's session cannot cancel A's registration: the cancel path knows only codes and p-cookies,
    # and an account registration has no code (`-` is not a token whose hash anything matches).
    tries = [call("POST", "/api/mine/cancel", {"num": reg_a.get("num")}, session=session_b)[0],
             call("POST", "/api/mine/cancel", {"num": reg_a.get("num"), "code": "-"}, session=session_b)[0],
             call("POST", "/api/mine/cancel", {"num": reg_a.get("num")},
                  cookie=f"s={session_b}; p{reg_a.get('num')}=-")[0]]
    still = [r["num"] for r in call("GET", "/api/account/me", session=session_a)[2].get("registrations", [])]
    check("account: another account cannot cancel the registration",
          tries == [403, 403, 403] and still == [reg_a.get("num")], (tries, still))

    status, _, _ = call("POST", "/api/account/me")
    status2, _, _ = call("GET", "/api/account/nothing")
    check("account: a wrong method answers 405 and an unknown path 404", (status, status2) == (405, 404), (status, status2))

    journal = (srv.data / "registrations.log").read_bytes()
    passwords = [pw_a, pw_b, pw_a + "!", "another one 71", "password 72", "password 73"]
    check("account: the password is not in the journal",
          journal.count(b"\nA\t") >= 3 and not any(p.encode() in journal for p in passwords),
          [p for p in passwords if p.encode() in journal])
    check("account: no answer contains a password",
          not any(p.encode() in body for body in answers for p in passwords))

    print("accounts after a restart")
    srv.stop()
    srv.start(log=log)
    status, _, d = call("GET", "/api/account/me", session=session_a)
    check("account: sessions end with the server", (status, d) == (401, {"error": "no_session"}), (status, d))
    status, h, d = call("POST", "/api/account/login", {"username": "runner_a", "password": pw_a})
    status_me, _, me = call("GET", "/api/account/me", session=session_of(h))
    check("account: log in works after a restart, and its answer brings the registrations of me",
          status == 200 and status_me == 200 and [r["num"] for r in me.get("registrations", [])] == [reg_a.get("num")]
          and d.get("registrations") == me.get("registrations"),
          (status, d, status_me))
    status, _, d = call("POST", "/api/account/register", person(75, "runner_a", "yet another 75"))
    check("account: the username is still taken after a restart", (status, d) == (409, {"error": "username_taken"}), (status, d))

    srv.stop()
    output = log.read_bytes()
    secrets = passwords + ["yet another 75", "runner_a", "runner_b", "same_moment", people[70]["jmbg"], people[74]["jmbg"]]
    check("account: no password, username or JMBG reaches the server's output",
          b"accounts" in output and not any(x.encode() in output for x in secrets),
          [x for x in secrets if x.encode() in output])
    srv.start()


def section_vip_edit_cancel(srv, people):
    """VIP places, editing and cancelling by a logged-in user (issue #21). Uses people[80] to
    people[91]. At the start the marathon's 20 regular places are all taken (by the race for the
    last places) and no VIP place is. Every sign-up and log-in costs one password hash, so each
    account is made once and its session reused."""
    print("vip places")

    def call(method, path, form=None, session=None, cookie=None):
        headers = {"Cookie": cookie} if cookie else ({"Cookie": "s=" + session} if session else {})
        status, h, body = srv.request(method, path, form, headers)
        is_json = h.get("content-type", "").startswith("application/json")
        return status, h, (json.loads(body) if is_json else body)

    def sign_up(i):
        p = people[i]
        _, h, _ = call("POST", "/api/account/register", {"username": f"vip_{i}", "password": f"password {i}",
                                                         "name": p["name"], "jmbg": p["jmbg"],
                                                         "email": f"runner{i}@example.rs"})
        return h.get("set-cookie", "").split(";")[0].removeprefix("s=")

    def log_in(i):
        _, h, _ = call("POST", "/api/account/login", {"username": f"vip_{i}", "password": f"password {i}"})
        return h.get("set-cookie", "").split(";")[0].removeprefix("s=")

    def reg(session, race, package=None, shirt="M"):
        form = {"race": race, "shirt": shirt, **({"package": package} if package is not None else {})}
        status, _, d = call("POST", "/api/account/reg", form, session=session)
        return status, (d or {}).get("registration", {}), d

    def edit(session, num, race, shirt="M"):
        status, _, d = call("POST", "/api/account/reg/edit", {"num": num, "race": race, "shirt": shirt}, session=session)
        return status, d

    def state():
        return srv.json("GET", "/api/state")[2]

    def vip_in(s, race):
        """The numbers of the race's VIP entries in the public list."""
        return [e[0] for e in s["list"] if e[2] == race and len(e) == 4 and e[3] == 1]

    def mine_of(session):
        return {r["num"]: r for r in call("GET", "/api/account/me", session=session)[2].get("registrations", [])}

    s = state()
    check("vip: state lists 5 VIP places per race", s.get("vip") == 5 and vip_in(s, 0) == vip_in(s, 1) == vip_in(s, 2) == [],
          {k: v for k, v in s.items() if k != "list"})

    guest = {**people[91], "email": "runner91@example.rs"}
    status, _, d = srv.json("POST", "/api/register", {**guest, "race": "21", "shirt": "M", "package": "vip"})
    num_guest = (d or {}).get("registration", {}).get("num")
    entry = next((e for e in state()["list"] if e[0] == num_guest), None)
    check("vip: a registration without an account is regular",
          status == 201 and d["registration"].get("vip") is False and entry is not None and len(entry) == 3, (status, d, entry))

    v = [sign_up(i) for i in range(80, 85)]  # five accounts for the five VIP places of the marathon
    x, y, z, e1, e2 = (sign_up(i) for i in (85, 86, 87, 88, 89))
    check("vip: every account of this section signs up", all(len(t) == 32 for t in v + [x, y, z, e1, e2]))

    status, _, d = reg(x, "42", "gold")
    check("vip: an unknown package is rejected", (status, d) == (400, {"error": "bad_package"}), (status, d))

    taken_before = state()["races"][2]["taken"]
    five = [reg(t, "42", "vip") for t in v]
    sixth = reg(x, "42", "vip")
    check("vip: five VIP registrations succeed, the sixth is told full",
          [r[0] for r in five] == [201] * 5 and all(r[1].get("vip") is True for r in five)
          and (sixth[0], sixth[2]) == (409, {"error": "full"}), ([r[::2] for r in five], sixth[::2]))
    s = state()
    vip_42 = [r[1].get("num") for r in five]
    check("vip: VIP places do not use regular places",
          taken_before == s["races"][2]["taken"] == s["races"][2]["capacity"] == 20 and sorted(vip_in(s, 2)) == sorted(vip_42),
          (taken_before, s["races"][2], vip_in(s, 2)))
    check("vip: the public list marks VIP entries",
          all(len(e) == 4 and e[3] == 1 for e in s["list"] if e[0] in vip_42)
          and all(len(e) == 3 for e in s["list"] if e[0] not in vip_42),
          [e for e in s["list"] if e[2] == 2][-6:])
    check("vip: GET /s marks the same VIP entries (bit 2 of the code)", *same_runners(srv))
    check("vip: the receipt names the package",
          "Startni paket:       VIP\n" in five[0][2].get("receipt", ""), five[0][2].get("receipt"))

    # Four of the five VIP places of the 10 km race, then three accounts at once for the last one.
    vip_10 = [reg(t, "10", "vip") for t in v[:4]]
    results = {}

    def go(name, session):
        results[name] = reg(session, "10", "vip")

    threads = [threading.Thread(target=go, args=(n, t)) for n, t in (("x", x), ("y", y), ("z", z))]
    [t.start() for t in threads]
    [t.join() for t in threads]
    codes = sorted(r[0] for r in results.values())
    s = state()
    check("vip: three accounts race for the last VIP place, exactly one wins",
          [r[0] for r in vip_10] == [201] * 4 and codes == [201, 409, 409] and len(vip_in(s, 1)) == 5
          and all(r[2] == {"error": "full"} for r in results.values() if r[0] == 409),
          (codes, vip_in(s, 1)))
    winner = next((n for n, r in results.items() if r[0] == 201), "x")
    loser = next((n for n, r in results.items() if r[0] == 409), "y")
    sessions = {"x": x, "y": y, "z": z}

    print("editing")
    status, r1, d = reg(e1, "21")
    n1, receipt_1 = r1.get("num"), d.get("receipt", "")
    check("edit: a regular registration's receipt names the package",
          status == 201 and r1.get("vip") is False and "Startni paket:       običan\n" in d.get("receipt", ""), (status, d))
    status, d = edit(None, n1, "21", "XL")
    check("edit: needs a session", (status, d) == (401, {"error": "no_session"}), (status, d))
    other, missing = edit(e2, n1, "21", "XL"), edit(e1, 999, "21", "XL")
    check("edit: somebody else's registration answers 404",
          other == missing == (404, {"error": "no_registration"}) and mine_of(e1).get(n1, {}).get("shirt") == "M",
          (other, missing))
    answers = [call("POST", "/api/account/reg/edit", {"race": "21", "shirt": "M"}, session=e1)[::2],
               edit(e1, n1, "5"), edit(e1, n1, "21", "XXL")]
    check("edit: a missing number, an unknown race and an unknown shirt are named",
          answers == [(400, {"error": "missing_num"}), (400, {"error": "bad_race"}), (400, {"error": "bad_shirt"})], answers)

    _, h_before, body_before = srv.request("GET", "/api/state")
    status, d = edit(e1, n1, "21", "XL")
    _, h_after, body_after = srv.request("GET", "/api/state")
    check("edit: shirt only keeps the start number and the public state",
          status == 200 and d["registration"]["num"] == n1 and d["registration"]["shirt"] == "XL"
          and body_after == body_before and h_after.get("etag") == h_before.get("etag"), (status, d))

    journal = srv.data / "registrations.log"
    size = journal.stat().st_size
    status, d = edit(e1, n1, "21", "XL")
    check("edit: nothing to change writes nothing, and reports no version",
          status == 200 and d["registration"]["num"] == n1 and journal.stat().st_size == size and "v" not in d, (status, d))

    def receipt_line(receipt, label):
        return next((line for line in receipt.splitlines() if line.startswith(label)), None)

    before = state()["races"]
    status, d = edit(e1, n1, "10", "XL")
    r2 = (d or {}).get("registration", {})
    n2 = r2.get("num")
    s = state()
    nums = [e[0] for e in s["list"]]
    check("edit: between the two Saturday races is allowed", status == 200, (status, d))
    check("edit: a new race gives a number from that race's block and frees the old place",
          status == 200 and r2.get("race") == "10" and 201 <= n2 <= 299 and n1 not in nums and n2 in nums
          and s["races"][0]["taken"] == before[0]["taken"] - 1 and s["races"][1]["taken"] == before[1]["taken"] + 1,
          (status, d, before, s["races"]))
    date_line = receipt_line(receipt_1, "Datum prijave")
    check("edit: registration date, payment reference and package do not change",
          status == 200 and r2.get("ref") == r1.get("ref") and r2.get("vip") is False and date_line is not None
          and receipt_line(d["receipt"], "Datum prijave") == date_line, (r1, r2))

    # V0 holds a VIP place in the marathon (Sunday) and one in the 10 km race (Saturday). Moving
    # the marathon one to the half marathon finds a free VIP place there, but Saturday is taken.
    status, d = edit(v[0], vip_42[0], "21")
    check("edit: onto a day that already has a registration is refused",
          (status, d) == (409, {"error": "day_taken"}) and mine_of(v[0]).get(vip_42[0], {}).get("race") == "42",
          (status, d))
    status, d = edit(e1, n2, "42", "XL")
    check("edit: into a race with no free place is refused, and the old place is kept",
          (status, d) == (409, {"error": "full"}) and mine_of(e1).get(n2, {}).get("race") == "10" and n2 in
          [e[0] for e in state()["list"]], (status, d))
    status, r3, _ = reg(e2, "21", "vip")
    n3 = r3.get("num")
    status, d = edit(e2, n3, "10")
    check("edit: a VIP registration needs a VIP place in the new race",
          r3.get("vip") is True and (status, d) == (409, {"error": "full"}) and state()["races"][1]["taken"] < 40
          and mine_of(e2).get(n3, {}).get("race") == "21", (r3, status, d))

    print("cancelling by session")
    win_num = results[winner][1].get("num")
    status, _, d = call("POST", "/api/account/reg/cancel", {"num": win_num})
    check("cancel: needs a session", (status, d) == (401, {"error": "no_session"}), (status, d))
    status, _, d = call("POST", "/api/account/reg/cancel", {}, session=e1)
    check("cancel: a missing number is named", (status, d) == (400, {"error": "missing_num"}), (status, d))
    status, _, d = call("POST", "/api/account/reg/cancel", {"num": win_num}, session=e1)
    check("cancel: somebody else's registration answers 404",
          (status, d) == (404, {"error": "no_registration"}) and win_num in vip_in(state(), 1), (status, d))
    status, _, d = call("POST", "/api/account/reg/cancel", {"num": win_num}, session=sessions[winner])
    freed = vip_in(state(), 1)
    moved = edit(e2, n3, "10")
    check("cancel: by session frees the place",
          (status, d) == (200, {"ok": True, "v": version(srv) - 1}) and win_num not in freed and len(freed) == 4
          and moved[0] == 200 and moved[1]["registration"]["vip"] is True and 201 <= moved[1]["registration"]["num"] <= 299,
          (status, d, freed, moved))
    status, _, d = call("POST", "/api/account/reg/cancel", {"num": win_num}, session=sessions[winner])
    check("cancel: a cancelled number answers 404", (status, d) == (404, {"error": "no_registration"}), (status, d))

    status, h, body = call("GET", f"/api/account/receipt/{n2}", session=e1)
    others = [call("GET", f"/api/account/receipt/{n2}", session=e2)[0], call("GET", "/api/account/receipt/999", session=e1)[0]]
    nobody = call("GET", f"/api/account/receipt/{n2}")[0]
    check("receipt: downloads for the owner, 404 for others, 401 without a session",
          status == 200 and f'filename="potvrda-{n2}.txt"' in h.get("content-disposition", "")
          and f"Startni broj:        {n2}\n".encode() in body and b"Kod za otkazivanje" not in body
          and h.get("cache-control") == "no-store" and h.get("x-content-type-options") == "nosniff"
          and others == [404, 404] and nobody == 401,
          (status, h, others, nobody))

    # A registration made without an account keeps its code and cookie working as before; once
    # the same person signs up, the account may move it, and the code follows it to the new number.
    print("guests next to accounts")
    g = {**people[90], "email": "runner90@example.rs"}
    status, h, d = srv.json("POST", "/api/register", {**g, "race": "21", "shirt": "S"})
    g1, g_code, g_cookie = (d or {}).get("registration", {}).get("num"), (d or {}).get("code", ""), cookie_of(h)
    mine = srv.json("GET", "/api/mine", headers={"Cookie": g_cookie})[2]
    check("guest: the cookie on /api/mine still shows the registration, as regular",
          status == 201 and [(m["num"], m["vip"]) for m in mine] == [(g1, False)], (status, mine))
    g_session = sign_up(90)
    status, d = edit(g_session, g1, "10", "S")
    g2 = (d or {}).get("registration", {}).get("num")
    stale = srv.json("GET", "/api/mine", headers={"Cookie": g_cookie})[2]
    status_c, _, d_c = srv.json("POST", "/api/mine/cancel", {"num": g2, "code": g_code})
    check("guest: after an edit the old cookie is stale and the code cancels the new number",
          status == 200 and g2 != g1 and stale == [] and (status_c, d_c) == (200, {"ok": True, "v": version(srv)})
          and g2 not in [e[0] for e in state()["list"]], (status, d, stale, status_c, d_c))

    # The loser of the race takes a half-marathon place, for the 48-hour checks below.
    status, r4, _ = reg(sessions[loser], "21")
    n4 = r4.get("num")

    print("vip and edits after a restart")
    body_before = srv.request("GET", "/api/state")[2]
    srv.stop()
    srv.start()
    body_after = srv.request("GET", "/api/state")[2]
    check("vip and edits survive a restart",
          status == 201 and body_after == body_before and b",1]" in body_after and f"[{n2},".encode() in body_after,
          (status, body_before[-200:], body_after[-200:]))

    srv.stop()
    srv.start({"FAKE_NOW": "2027-04-15T09:00"})  # the half marathon has closed, the 10 km race has not
    s_loser, s_e1 = log_in({"x": 85, "y": 86, "z": 87}[loser]), log_in(88)
    status, d = edit(s_loser, n4, "21", "XL")
    check("edit is refused in the last 48 hours", (status, d) == (409, {"error": "edit_closed"}), (status, d))
    status, d = edit(s_e1, n2, "21", "XL")
    check("edit into a closed race is refused", (status, d) == (409, {"error": "closed"}), (status, d))
    status, _, d = call("POST", "/api/account/reg/cancel", {"num": n4}, session=s_loser)
    check("cancel by session is refused in the last 48 hours",
          (status, d) == (409, {"error": "cancel_closed"}) and n4 in [e[0] for e in state()["list"]], (status, d))
    srv.stop()
    srv.start()


def section_out_of_fds(binary):
    """A server with only 40 file descriptors, flooded with idle connections. Tokens used to
    open /dev/urandom per registration, so a full descriptor table failed the registration and
    poisoned the state lock for good. Runs on its own server and data folder.

    The event loop keeps half of 40 descriptors spare and closes the oldest silent connection to make
    room (docs/EVENT_LOOP.md), so the flood comes first and R connects into it: R is the newest."""
    print("out of file descriptors")
    data = Path(tempfile.mkdtemp(prefix="marathon-e2e-fds-"))
    shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
    srv = Server(binary, data)
    srv.start(preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (40, 40)))
    flood = []
    try:
        # 1) 80 idle connections: more than the server has descriptors for. The kernel completes
        #    the handshakes the server cannot accept and keeps them in the listen queue.
        flood = [socket.create_connection(("127.0.0.1", srv.port), timeout=5) for _ in range(80)]
        time.sleep(0.3)
        # 2) R connects during the flood, after every one of the 80.
        r = socket.create_connection(("127.0.0.1", srv.port), timeout=5)
        # 3) A complete registration on R, well within the server's deadline.
        body = urllib.parse.urlencode({**ANA, "race": "10", "shirt": "M"}).encode()
        r.sendall(b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-www-form-urlencoded\r\n"
                  + b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
        try:
            answer = r.recv(4096)
        except OSError as e:
            answer = repr(e).encode()
        r.close()
        check("during a flood of silent connections a client that connects and registers gets 201",
              answer.startswith(b"HTTP/1.1 201"), answer[:80])

        [c.close() for c in flood]
        flood = []
        time.sleep(0.3)
        try:
            status, _, mine = srv.json("GET", "/api/mine")
        except (OSError, http.client.HTTPException, ValueError) as e:
            status, mine = None, repr(e)
        check("the server still answers /api/mine after the flood", (status, mine) == (200, []), (status, mine))
    finally:
        [c.close() for c in flood]
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)


def loadgen_checks(srv, binary):
    """The load generator (docs/LOADGEN.md) against the running server: exact sizes, 304, refusal,
    and a short closed-loop and open-loop run (a correctness check, not a measurement)."""
    print("load generator")
    if not binary.exists():
        print(f"  skipped: {binary} does not exist")
        return

    def probe(*args):
        p = subprocess.run([str(binary), "probe", *args], capture_output=True, text=True, timeout=60)
        lines = [dict(f.split("=", 1) for f in line.split()[1:]) for line in p.stdout.splitlines()]
        return p.returncode, lines

    # A normal client: one GET /, read until the server closes. It advertises the same
    # compression as loadgen's browser profile so that both get the same representation.
    with socket.create_connection(("127.0.0.1", srv.port), timeout=5) as s:
        s.sendall(b"GET / HTTP/1.1\r\nHost: x\r\nAccept-Encoding: gzip, deflate, br, zstd\r\n\r\n")
        size = 0
        while chunk := s.recv(65536):
            size += len(chunk)
    code, lines = probe(f"127.0.0.1:{srv.port}")
    by_name = {l.get("request"): l for l in lines}
    page = by_name.get("page", {})
    check("loadgen probe gets the same page size as a normal client",
          code == 0 and len(lines) == 5 and page.get("status") == "200"
          and int(page.get("head_bytes", -1)) + int(page.get("body_bytes", -1)) == size,
          (code, size, lines))
    s304 = by_name.get("state-304", {})
    check("loadgen probe gets 304 with no body for the unchanged state",
          s304.get("status") == "304" and s304.get("body_bytes") == "0", s304)
    code, lines = probe("127.0.0.1:1")
    check("loadgen probe reports a refused connection and exits with 1",
          code == 1 and len(lines) == 5 and all(l.get("error") == "connect" for l in lines), (code, lines))

    def run(*args):
        p = subprocess.run([str(binary), "run", f"127.0.0.1:{srv.port}", *args], capture_output=True, text=True, timeout=60)
        lines = p.stdout.splitlines()
        fields = dict(f.split("=", 1) for f in lines[0].split()[1:]) if len(lines) == 1 else {}
        return p.returncode, fields

    code, r = run("--scenario", "state-304", "--conns", "2", "--requests", "200")
    errors = [v for k, v in r.items() if k.startswith("err_")]
    check("loadgen closed loop completes 200 requests without errors",
          code == 0 and r.get("mode") == "closed" and r.get("requests") == "200" and r.get("ok") == "200"
          and len(errors) == 8 and all(v == "0" for v in errors), (code, r))
    # The kernel's counters are machine-wide, so other traffic can add to them; the server is on
    # this machine, so the run's own 200 connections must at least show up as passive opens.
    check("loadgen run reports kernel counters and os_limited=0 for a small run",
          code == 0 and r.get("os_limited") == "0" and int(r.get("k_passive_opens", "0").replace("na", "0")) >= 200
          and all(k in r for k in ("k_listen_overflows", "k_syn_retrans", "k_conntrack")), (code, r))
    code, r = run("--scenario", "state-304", "--rate", "200", "--workers", "8", "--warmup", "0", "--duration", "1")
    check("loadgen open loop keeps its schedule at 200 requests per second",
          code == 0 and r.get("mode") == "open" and 190 <= int(r.get("ok", -1)) <= 200 and r.get("dropped") == "0", (code, r))


if __name__ == "__main__":
    main()
