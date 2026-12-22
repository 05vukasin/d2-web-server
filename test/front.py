#!/usr/bin/env python3
"""Client-cost harness: what the page costs on the visitor's device, measured in headless Chromium.

  ./scripts/dev.sh front cost [--check] [--json FILE]   numbers per viewport (docs/CLIENT_COST.md)
  ./scripts/dev.sh front shots DIR                      deterministic screenshots, one PNG per case
  ./scripts/dev.sh front diff DIR_A DIR_B [--max N]     compare two sets of screenshots pixel by pixel
  ./scripts/dev.sh front sync                           the page's copy of the state against the server

How it sees inside the page without a debugging protocol: the real server runs on a free port with
a temporary data folder, and a small proxy stands in front of it, the way a caching proxy would.
The proxy forwards everything unchanged, except that it adds the two parts of test/front_probe.js
to the HTML of `GET /`. The probe counts things and POSTs the result to /__probe, where the proxy
keeps it. Every Chromium start holds the machine-wide lock, so only one browser runs at a time.
It needs nothing but the Python standard library.
"""
import csv
import gzip
import http.client
import http.server
import json
import os
import re
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHARED = Path(os.environ.get("MARATHON_SHARED") or Path.home() / ".cache" / "d2-web-server")
LOCK = str(SHARED / "heavy.lock")
PROBE = (ROOT / "test" / "front_probe.js").read_text(encoding="utf-8")
HEAD, TAIL = PROBE.split("//---TAIL---\n")
SYNC_HEAD, SYNC_TAIL = (ROOT / "test" / "front_sync.js").read_text(encoding="utf-8").split("//---TAIL---\n")

VIEWPORTS = ["320x568", "390x844", "1280x800"]
RUNS = 3  # loads per viewport; every key that does not end in _ms must repeat exactly

# Limits for `cost --check`, at 390x844 (plus the two overflow keys at 320x568, below).
# A number may not exceed its limit; a key set to True must be true. Every limit is the value
# measured last (docs/CLIENT_COST.md, "Changes"). A change that improves a number
# tightens its limit in the same pull request, so the improvement cannot be lost by accident.
BUDGET = {
    "page_bytes": 46564, "page_bytes_gz": 17283, "script_bytes": 31260, "script_bytes_gz": 12752,
    "style_bytes": 10863, "style_bytes_gz": 3428,
    "nodes": 2935, "svg_nodes": 2652, "anims": 73, "raf_s": 0, "timer_s": 8, "put_s": 8, "put_s_covered": 0,
    "inner_load": 267148, "inner_click": 129302, "inner_key": 0, "inner_dialog": 144391,
    "nodes_dialog": 5556, "anims_dialog": 144, "raf_s_dialog": 0, "timer_s_dialog": 8,
    "small_targets": 0, "unnamed": 0, "small_targets_own": 0, "unnamed_own": 0,
    "overflow_x": 0, "view_overflow_x": 0,
    "focus_after_coin": False, "focus_in_dialog": True, "focus_after_close": True, "row_kept": True,
}
BUDGET_320 = {"overflow_x": 0, "view_overflow_x": 0}

# Keys in print order: sizes from Python, then everything the probe reports.
KEYS = ["page_bytes", "page_bytes_gz", "script_bytes", "script_bytes_gz", "style_bytes", "style_bytes_gz",
        "sync_ms", "ready_ms", "nodes", "svg_nodes", "anims", "raf_s", "timer_s", "put_s", "put_s_covered",
        "scene_ms", "inner_load", "inner_click", "inner_key", "row_kept", "inner_dialog", "focus_after_coin",
        "nodes_dialog", "anims_dialog", "raf_s_dialog", "timer_s_dialog", "focus_in_dialog", "focus_after_close", "overflow_x",
        "view_overflow_x", "small_targets", "unnamed", "small_targets_own", "unnamed_own"]

SHOT_SIZES = ["320x568", "360x740", "390x844", "430x932", "844x390", "1280x800"]
SCENES = ["page", "sel", "list", "dialog", "error", "own", "qr", "my"]
DARK_TOO = {"390x844", "1280x800"}
# `old`: the page as a browser without light-dark() sees it (the proxy renames the function).
# Its fallback follows only the system setting, not data-theme, so it is taken in light only.
OLD_SHOT = ("390x844", "light")


# ---------- the real server (the same small class as in test/e2e.py) ----------

class Server:
    def __init__(self, binary, data):
        self.binary, self.data = binary, data
        self.port = free_port()
        self.proc = None

    def start(self):
        env = {"ADDR": f"127.0.0.1:{self.port}", "DATA": str(self.data), "PATH": "/usr/bin:/bin"}
        self.proc = subprocess.Popen([str(self.binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def fill(srv):
    """Registers citizens 1-15 for race 21, 16-35 for 10 and 36-46 for 42 (file order), shirt M,
    the e-mail built as test/fill.py builds it. Returns the cookie of registration 46: the proxy
    hands it to the browser for the scenes where the browser owns a registration."""
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        rows = list(csv.DictReader(f))[:46]
    cookie = ""
    for n, c in enumerate(rows, 1):
        race = "21" if n <= 15 else "10" if n <= 35 else "42"
        status, h, body = srv.request("POST", "/api/register", {
            "name": f'{c["first_name"]} {c["last_name"]}', "jmbg": c["jmbg"],
            "email": f'runner{c["jmbg"][-5:]}@example.rs', "race": race, "shirt": "M"})
        if status != 201:
            raise RuntimeError(f"registering citizen {n} answered {status}: {body[:80]!r}")
        cookie = h.get("set-cookie", "").split(";")[0]
    return cookie


# ---------- the proxy ----------

class Proxy:
    """Forwards every request to the server; adds the probe to the HTML of GET /."""

    def __init__(self, upstream, cookie):
        self.upstream, self.cookie = upstream, cookie
        self.reports = []
        # `sync` mode: another script is injected, POST /__sync goes to on_sync, and every
        # request the page makes is logged as (method, path, status, body).
        self.inject, self.on_sync, self.log = (HEAD, TAIL), None, []
        self.got = threading.Event()
        proxy = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                proxy.handle(self)

            do_POST = do_HEAD = do_GET

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", free_port()), Handler)
        self.port = self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def stop(self):
        self.httpd.shutdown()
        self.httpd.server_close()

    def handle(self, h):
        body = h.rfile.read(int(h.headers.get("Content-Length") or 0))
        path, _, query = h.path.partition("?")
        if h.command == "POST" and path == "/__probe":
            self.reports.append(json.loads(body))
            self.got.set()
            self.answer(h, 204, [], b"")
            return
        if h.command == "POST" and path == "/__sync":
            self.answer(h, 200, [("Content-Type", "application/json")], json.dumps(self.on_sync(json.loads(body))).encode())
            return
        # Accept-Encoding is never forwarded, so the HTML arrives uncompressed and can be edited.
        sent = {k: h.headers[k] for k in ("Cookie", "Content-Type", "If-None-Match") if h.headers.get(k)}
        conn = http.client.HTTPConnection("127.0.0.1", self.upstream, timeout=10)
        conn.request(h.command, h.path, body=body or None, headers=sent)
        r = conn.getresponse()
        data = r.read()
        conn.close()
        self.log.append((h.command, h.path, r.status, data if h.path.startswith("/s") else b""))
        keep = ("Content-Type", "Set-Cookie", "ETag", "Cache-Control", "Content-Disposition")
        headers = [(k, v) for k, v in r.getheaders() if k.title() in [x.title() for x in keep]]  # drops CSP too
        if r.status == 200 and path == "/":
            i = data.find(b"<script")
            head, tail = self.inject
            data = data[:i] + b"<script>" + head.encode() + b"</script>" + data[i:] + b"<script>" + tail.encode() + b"</script>"
            q = urllib.parse.parse_qs(query)
            if q.get("old") == ["1"] or q.get("scene") == ["old"]:
                # Imitates a browser that does not know light-dark(): an unknown function makes
                # every declaration that uses it invalid, and the @supports test false.
                data = data.replace(b"light-dark(", b"light-dork(")
            if q.get("own") == ["1"] or q.get("scene", [""])[0] in ("own", "qr"):
                headers.append(("Set-Cookie", self.cookie + "; SameSite=Strict; Path=/api/mine"))
        self.answer(h, r.status, headers, data)

    @staticmethod
    def answer(h, status, headers, data):
        h.send_response(status)
        for k, v in headers:
            h.send_header(k, v)
        h.send_header("Content-Length", str(len(data)))
        h.send_header("Connection", "close")
        h.end_headers()
        if h.command != "HEAD":
            h.wfile.write(data)


# ---------- Chromium, always under the machine-wide lock ----------

def chromium_cost(proxy, url, size, limit=45):
    """Loads one page and waits up to 45 s for the probe's report. No --virtual-time-budget:
    it would falsify the clocks. The debugging port only keeps headless Chromium alive."""
    tmp = tempfile.mkdtemp(prefix="marathon-front-")
    proxy.got.clear()
    before = len(proxy.reports)
    p = subprocess.Popen(["flock", LOCK, "timeout", "--foreground", "90", "chromium", "--headless=new", "--disable-gpu",
                          "--hide-scrollbars", "--no-first-run", "--user-data-dir=" + tmp,
                          "--window-size=" + size.replace("x", ","), "--remote-debugging-port=0", url],
                         start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        # The lock may be held by someone else's build: wait for it before the 45 s start counting.
        deadline = None
        while len(proxy.reports) == before:
            if p.poll() is not None:
                raise RuntimeError(f"Chromium exited before the probe reported ({url} at {size})")
            if deadline is None and lock_is_ours(p.pid):
                deadline = time.time() + limit
            if deadline and time.time() > deadline:
                raise RuntimeError(f"no report from the probe within {limit} s ({url} at {size})")
            proxy.got.wait(0.25)
        return proxy.reports[-1]
    finally:
        try:
            os.killpg(p.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        p.wait(timeout=10)
        shutil.rmtree(tmp, ignore_errors=True)


def lock_is_ours(flock_pid):
    """flock starts its command only once it holds the lock: then it has a child process."""
    try:
        return bool(Path(f"/proc/{flock_pid}/task/{flock_pid}/children").read_text().strip())
    except OSError:
        return True


def chromium_shot(url, size, out):
    """The flags of `dev.sh shot`, plus reduced motion (nothing moves) and a throw-away profile."""
    tmp = tempfile.mkdtemp(prefix="marathon-front-")
    try:
        subprocess.run(["flock", LOCK, "timeout", "90", "chromium", "--headless=new", "--disable-gpu",
                        "--hide-scrollbars", "--force-prefers-reduced-motion", "--virtual-time-budget=4000",
                        "--user-data-dir=" + tmp, "--window-size=" + size.replace("x", ","),
                        "--screenshot=" + str(out), url], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ---------- cost ----------

def sizes(srv):
    """Size of the served document and of the text inside its <script> and <style> elements."""
    _, _, page = srv.request("GET", "/")
    script = b"".join(re.findall(rb"<script[^>]*>(.*?)</script>", page, re.S))
    style = b"".join(re.findall(rb"<style[^>]*>(.*?)</style>", page, re.S))
    out = {}
    for key, data in (("page_bytes", page), ("script_bytes", script), ("style_bytes", style)):
        out[key] = len(data)
        out[key + "_gz"] = len(gzip.compress(data, 9))
    return out


def normal(report):
    """Rates are rounded to whole callbacks per second (a 4 s window may catch one more frame);
    lists become [count, names]."""
    out = {}
    for k, v in report.items():
        if k in ("raf_s", "timer_s", "put_s", "put_s_covered", "raf_s_dialog", "timer_s_dialog"):
            v = round(v)
        elif isinstance(v, list):
            v = [len(v), sorted(v)]
        out[k] = v
    return out


def cost(proxy, srv):
    base = f"http://127.0.0.1:{proxy.port}/"
    fixed = sizes(srv)
    results = {}
    for vp in VIEWPORTS:
        runs = [normal(chromium_cost(proxy, base, vp)) for _ in range(RUNS)]
        if vp == "390x844":
            own = normal(chromium_cost(proxy, base + "?own=1", vp))
            for r in runs:
                for k in ("small_targets_own", "unnamed_own", "raf_s_dialog", "timer_s_dialog"):
                    r[k] = own[k]
        row = dict(fixed)
        for k in runs[0]:
            values = [r[k] for r in runs]
            if k.endswith("_ms"):
                row[k] = round(statistics.median(values), 3)
            elif any(v != values[0] for v in values):
                raise RuntimeError(f"{vp} {k} differs between loads: {values}")
            else:
                row[k] = values[0]
        results[vp] = row
    return results


def show(results):
    for vp, row in results.items():
        for k in KEYS:
            if k not in row:
                continue
            v = row[k]
            text = f"{v[0]}  {' '.join(v[1])}" if isinstance(v, list) else str(v)
            print(f"{vp:<9} {k:<18} {text}")


def check(results):
    """Returns the list of broken limits."""
    bad = []
    for table, vp in ((BUDGET, "390x844"), (BUDGET_320, "320x568")):
        for k, limit in table.items():
            v = results[vp][k]
            v = v[0] if isinstance(v, list) else v
            if isinstance(limit, bool):
                if limit and v is not True:
                    bad.append(f"{vp} {k}: {v}, expected true")
            elif v > limit:
                bad.append(f"{vp} {k}: {v} > {limit}")
    return bad


# ---------- shots ----------

def shots(proxy, out):
    out.mkdir(parents=True, exist_ok=True)
    n = 0
    for size in SHOT_SIZES:
        for theme in ["light", "dark"] if size in DARK_TOO else ["light"]:
            for scene in SCENES:
                name = f"{size}-{scene}-{theme}.png"
                # `my`: the link /#moje opens "my registrations" (static/js/boot.js).
                hash = "#moje" if scene == "my" else ""
                chromium_shot(f"http://127.0.0.1:{proxy.port}/?scene={scene}&theme={theme}{hash}", size, out / name)
                n += 1
                print(f"  {name}")
    size, theme = OLD_SHOT
    name = f"{size}-old-{theme}.png"
    chromium_shot(f"http://127.0.0.1:{proxy.port}/?scene=old&theme={theme}", size, out / name)
    n += 1
    print(f"  {name}")
    print(f"{n} screenshots in {out}")


# ---------- sync: the page's copy of the state against the server ----------

def sync(proxy, srv):
    """One page (390x844, owning registration 46 through its cookie) stays open while the server
    changes. After every step the page asks (its own 15 s function, called now) and reports what it
    shows; that must equal GET /api/state. The waits are longer than the 5 s the browser may keep
    an answer of /s/<N> (Cache-Control: max-age=5), so every question reaches the server, except
    after the page's own cancel, which must go past the cache by itself. Returns the failures."""
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        people = list(csv.DictReader(f))
    names = ["Polumaraton", "Trka na 10 km", "Maraton"]
    session = {}

    def register(i, race):
        c = people[i]
        status, _, body = srv.request("POST", "/api/register", {
            "name": f'{c["first_name"]} {c["last_name"]}', "jmbg": c["jmbg"],
            "email": f'runner{c["jmbg"][-5:]}@example.rs', "race": race, "shirt": "M"})
        assert status == 201, (i, status, body)

    def account(path, form):
        status, h, body = srv.request("POST", "/api/account/" + path, form, {"Cookie": session["s"]} if "s" in session else {})
        assert status in (200, 201), (path, status, body)
        if h.get("set-cookie"):
            session["s"] = h["set-cookie"].split(";")[0]
        return json.loads(body)

    def sign_up():
        c = people[47]
        account("register", {"username": "sync_47", "password": "password 47", "jmbg": c["jmbg"],
                             "name": f'{c["first_name"]} {c["last_name"]}', "email": "sync47@example.rs"})

    def vip():
        session["num"] = account("reg", {"race": "21", "shirt": "M", "package": "vip"})["registration"]["num"]

    def move():
        account("reg/edit", {"num": session["num"], "race": "42", "shirt": "L"})

    def many():
        # 35 changes while the page does not ask: more than the 32 the server can answer as a list.
        for i in range(48, 83):
            register(i, "21" if i < 60 else "10" if i < 75 else "42")

    def restart():
        srv.stop()
        srv.start()

    # (what the step does, the server change, what the page does next); the observation after
    # step k is checked at the start of step k + 1.
    steps = [
        ("first load", lambda: register(46, "10"), "poll"),
        ("a guest registers", sign_up, "poll"),
        ("an account is opened (nothing public)", vip, "poll"),
        ("a VIP registration", move, "poll"),
        ("an edit to another race (remove + put)", None, "click"),
        ("the page cancels its own registration", many, "poll"),
        ("35 changes while the page did not ask", restart, "poll"),
        ("the server restarted", lambda: register(83, "21"), "poll"),
        ("a registration after the restart", None, None),
    ]
    bad, marks = [], [0]

    def expected():
        s = srv.request("GET", "/api/state")[2]
        s = json.loads(s)
        rows = [[e[0], e[1], 1 if len(e) > 3 and e[3] else 0, 0] for e in s["list"]]
        vtaken = [sum(1 for e in s["list"] if e[2] == i and len(e) > 3 and e[3]) for i in range(3)]
        free = [r["capacity"] - r["taken"] for r in s["races"]]
        vfree = [s["vip"] - v for v in vtaken]
        coins = [f"{names[i]}, {free[i]} slobodnih mesta, {vfree[i]} VIP" for i in range(3)]
        return {"rows": rows, "info": f"3 TRKE · {sum(free)} SLOBODNIH MESTA · {sum(vfree)} VIP", "coins": coins}

    def on_sync(report):
        k = report["step"]
        name, change, then = steps[k]
        want, got = expected(), report["seen"]
        asked = [(m, p, st, b) for m, p, st, b in proxy.log[marks[0]:] if p.startswith(("/s", "/api/state"))]
        marks[0] = len(proxy.log)
        ok = got == want
        if not ok:
            bad.append(name)
        answers = "; ".join(f"{p} {st} {len(b)} B {b[:3].decode()!r}" for _, p, st, b in asked) or "no question"
        print(f'  {"ok  " if ok else "FAIL"} {name}: {len(got["rows"])} rows  [{answers}]')
        if not ok:
            print(f"       page   {json.dumps(got, ensure_ascii=False)[:600]}\n       server {json.dumps(want, ensure_ascii=False)[:600]}")
        if change:
            change()
        if then is None:
            proxy.reports.append({"done": True})
            proxy.got.set()
            return {"done": True}
        if then == "click":
            return {"click": session["own"], "wait": 1500}
        return {"poll": True, "wait": 5500}

    status, _, mine = srv.request("GET", "/api/mine", headers={"Cookie": proxy.cookie})
    session["own"] = json.loads(mine)[0]["num"]
    proxy.inject, proxy.on_sync = (SYNC_HEAD, SYNC_TAIL), on_sync
    chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/?own=1", "390x844", limit=120)
    if any(p.startswith("/api/state") for _, p, _, _ in proxy.log):
        bad.append("the page requested /api/state")
        print("  FAIL the page requested /api/state")
    return bad


# ---------- diff: a small PNG decoder ----------

def png_pixels(path):
    """Returns (width, height, rows of bytes) for an 8-bit RGB or RGBA, non-interlaced PNG."""
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{path} is not a PNG")
    pos, idat = 8, b""
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos:pos + 8])
        chunk = data[pos + 8:pos + 8 + length]
        if kind == b"IHDR":
            w, h, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", chunk)
            if depth != 8 or color not in (2, 6) or interlace:
                raise ValueError(f"{path}: only 8-bit RGB or RGBA, not interlaced")
            bpp = 3 if color == 2 else 4
        elif kind == b"IDAT":
            idat += chunk
        pos += 12 + length
    raw = zlib.decompress(idat)
    stride, rows, prev = w * bpp, [], bytearray(w * bpp)
    for y in range(h):
        kind, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0  # the byte to the left
            b = prev[i]                            # the byte above
            c = prev[i - bpp] if i >= bpp else 0   # the byte above-left
            if kind == 1:    # Sub: difference from the left
                line[i] = (line[i] + a) & 255
            elif kind == 2:  # Up: difference from above
                line[i] = (line[i] + b) & 255
            elif kind == 3:  # Average: difference from the mean of left and above
                line[i] = (line[i] + (a + b) // 2) & 255
            elif kind == 4:  # Paeth: difference from whichever of the three is closest to a + b - c
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
            # kind 0, None: the byte is stored as it is
        rows.append(bytes(line))
        prev = line
    return w, h, bpp, rows


def diff(dir_a, dir_b, most):
    names = sorted({p.name for p in dir_a.glob("*.png")} | {p.name for p in dir_b.glob("*.png")})
    bad = 0
    for name in names:
        a, b = dir_a / name, dir_b / name
        if not (a.exists() and b.exists()):
            print(f"{name:<32} only in {dir_a if a.exists() else dir_b}")
            bad += 1
            continue
        wa, ha, pa, ra = png_pixels(a)
        wb, hb, pb, rb = png_pixels(b)
        if (wa, ha) != (wb, hb):
            print(f"{name:<32} sizes differ: {wa}x{ha} and {wb}x{hb}")
            bad += 1
            continue
        count, box = 0, [wa, ha, -1, -1]
        for y in range(ha):
            if ra[y] == rb[y] and pa == pb:
                continue
            for x in range(wa):
                if ra[y][x * pa:x * pa + 3] != rb[y][x * pb:x * pb + 3] or \
                        (ra[y][x * pa + 3] if pa == 4 else 255) != (rb[y][x * pb + 3] if pb == 4 else 255):
                    count += 1
                    box = [min(box[0], x), min(box[1], y), max(box[2], x), max(box[3], y)]
        where = f"  box {box[0]},{box[1]} to {box[2]},{box[3]}" if count else ""
        print(f"{name:<32} {count} differing pixels{where}")
        bad += count > most
    return bad


# ---------- main ----------

def option(args, name, default):
    if name in args:
        i = args.index(name)
        value = args[i + 1]
        del args[i:i + 2]
        return value
    return default


def with_server(binary, work):
    data = Path(tempfile.mkdtemp(prefix="marathon-front-data-"))
    shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
    srv = Server(binary, data)
    srv.start()
    proxy = None
    try:
        proxy = Proxy(srv.port, fill(srv))
        return work(proxy, srv)
    finally:
        if proxy:
            proxy.stop()
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)


def main():
    args = sys.argv[1:]
    if len(args) < 2:
        sys.exit(__doc__)
    binary, mode, args = Path(args[0]).resolve(), args[1], args[2:]
    if mode == "diff":
        most = int(option(args, "--max", "0"))
        if len(args) != 2:
            sys.exit(__doc__)
        sys.exit(1 if diff(Path(args[0]), Path(args[1]), most) else 0)
    if mode not in ("cost", "shots", "sync"):
        sys.exit(__doc__)
    if not shutil.which("chromium"):
        print("Chromium is not installed (no `chromium` on PATH), so the page cannot be measured.")
        sys.exit(2)
    if not binary.exists():
        sys.exit(f"{binary} does not exist. Run ./scripts/dev.sh front, which builds it first.")
    if mode == "shots":
        if len(args) != 1:
            sys.exit(__doc__)
        with_server(binary, lambda proxy, srv: shots(proxy, Path(args[0])))
        return
    if mode == "sync":
        bad = with_server(binary, sync)
        print("sync: " + ("ok" if not bad else f"{len(bad)} step(s) differ"))
        sys.exit(1 if bad else 0)
    json_file = option(args, "--json", None)
    results = with_server(binary, cost)
    show(results)
    if json_file:
        Path(json_file).write_text(json.dumps(results, indent=1, ensure_ascii=False) + "\n")
    if "--check" in args:
        bad = check(results)
        for line in bad:
            print("OVER BUDGET  " + line)
        print("budget: " + ("ok" if not bad else f"{len(bad)} limit(s) exceeded"))
        sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
