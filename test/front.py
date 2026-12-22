#!/usr/bin/env python3
"""Client-cost harness: what the page costs on the visitor's device, measured in headless Chromium.

  ./scripts/dev.sh front cost [--check] [--json FILE]   numbers per viewport (docs/CLIENT_COST.md)
  ./scripts/dev.sh front shots DIR                      deterministic screenshots, one PNG per case
  ./scripts/dev.sh front diff DIR_A DIR_B [--max N]     compare two sets of screenshots pixel by pixel
  ./scripts/dev.sh front sync                           the page's copy of the state, when it asks, and
                                                        every view under the content security policy

How it sees inside the page without a debugging protocol: the real server runs on a free port with
a temporary data folder, and a small proxy stands in front of it, the way a caching proxy would.
The proxy forwards everything unchanged, except that it adds the two parts of test/front_probe.js
to the HTML of `GET /`. The probe counts things and POSTs the result to /__probe, where the proxy
keeps it. Every Chromium start holds the machine-wide lock, so only one browser runs at a time.
It needs nothing but the Python standard library.

The page keeps its content security policy behind the proxy (docs/CSP.md): the proxy forwards the
server's `Content-Security-Policy` and adds to `script-src` the hashes of exactly the two scripts it
injected, so everything else the page does runs under the policy the server sent. In `sync`, the
injected script records every `securitypolicyviolation` the browser reports, and any one of them
fails the step it happened in. `FRONT_CSP_DROP=TEXT` removes TEXT from the forwarded policy, to see
the harness fail on a policy that is too strict (docs/CSP.md, "How it is checked").
"""
import base64
import csv
import gzip
import hashlib
import http.client
import http.server
import io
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
sys.path.insert(0, str(ROOT / "scripts"))
import harness  # noqa: E402  (scripts/harness.py: the full journal, servers for the weight of a visit)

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
    "page_bytes": 51828, "page_bytes_gz": 19513, "script_bytes": 36201, "script_bytes_gz": 14879,
    "style_bytes": 11026, "style_bytes_gz": 3472,
    "nodes": 362, "svg_nodes": 75, "anims": 14, "raf_s": 0, "timer_s": 8, "put_s": 8, "put_s_covered": 0,
    "inner_load": 28226, "inner_click": 0, "inner_key": 0, "inner_dialog": 23739,
    "nodes_dialog": 406, "anims_dialog": 26, "raf_s_dialog": 0, "timer_s_dialog": 8,
    "small_targets": 0, "unnamed": 0, "small_targets_own": 0, "unnamed_own": 0,
    "overflow_x": 0, "view_overflow_x": 0,
    "focus_after_coin": True, "focus_in_dialog": True, "focus_after_close": True, "row_kept": True,
    "asks_h_active": 226, "asks_h_idle": 15, "asks_h_hidden": 0, "wakes_h_hidden": 0,
    "ask_req_bytes": 457, "ask_req_headers": 12, "ask_resp_bytes": 60,
}
BUDGET_320 = {"overflow_x": 0, "view_overflow_x": 0}

# Keys in print order: sizes from Python, then everything the probe reports.
KEYS = ["page_bytes", "page_bytes_gz", "script_bytes", "script_bytes_gz", "style_bytes", "style_bytes_gz",
        "sync_ms", "ready_ms", "nodes", "svg_nodes", "anims", "raf_s", "timer_s", "put_s", "put_s_covered",
        "scene_ms", "inner_load", "inner_click", "inner_key", "row_kept", "inner_dialog", "focus_after_coin",
        "nodes_dialog", "anims_dialog", "raf_s_dialog", "timer_s_dialog", "focus_in_dialog", "focus_after_close", "overflow_x",
        "view_overflow_x", "small_targets", "unnamed", "small_targets_own", "unnamed_own",
        "tab_order", "live", "search_say", "dialog_name", "tab_dialog", "err_walk", "tab_dialog_own", "arm",
        "asks_h_active", "asks_h_idle", "asks_h_hidden", "wakes_h_hidden", "ask_req_bytes", "ask_req_headers",
        "ask_resp_bytes",
        # the weight of a visit (visit_wire): printed, not limited
        "page_req_bytes", "page_resp_empty", "page_resp_46", "page_resp_full",
        "asks_2min", "asks_5min",
        "old_state_req_bytes", "old_state_resp_empty", "old_state_resp_46", "old_state_resp_full",
        "old_poll_req_bytes", "old_poll_inm", "old_poll_resp_bytes", "old_mine_req_bytes", "old_mine_resp_bytes"]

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

    def start(self, extra_env=None):
        # LIMITS=off: the browser and the probes are all 127.0.0.1 (src/limit.rs, docs/HTTP.md).
        env = {"ADDR": f"127.0.0.1:{self.port}", "DATA": str(self.data), "PATH": "/usr/bin:/bin", "LIMITS": "off",
               **(extra_env or {})}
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
        # raw_asks: every question (GET /s/<N>) exactly as the browser sent it, request line and
        # headers, to weigh it. fake: if set, the body the next GET /s/<N> is answered with
        # (200, no Cache-Control) instead of the server's answer, once.
        self.raw_asks, self.fake = [], None
        # mark: where the log stood when the page last fetched /__mark (the requests of one
        # action are the log after it). hold: if set, the next GET /s/<N> is held for a moment,
        # {"before": s, "fn": f} before it is forwarded (f, a change of the server, runs after the
        # wait), or {"after": s} after the server answered it: a question the visitor's own
        # action overtakes.
        self.mark, self.hold = 0, None
        # policies: the Content-Security-Policy of every GET / 200 as the server sent it ("" when
        # it sent none); `sync` fails if the page ever came without one.
        self.policies = []
        # wire: one entry per entry of `log`, (request, answer bytes): the request exactly as the
        # browser sent it (request line, headers, body) and the length of the server's answer to
        # it, head and body, as the server wrote it to the socket. A GET is sent again to the
        # server byte for byte (its Accept-Encoding included, which the forwarded copy lacks); a
        # POST is forwarded byte for byte, so its answer is the one the browser gets. None for an
        # answer the proxy made up (`fake`). This is how docs/STATE-PROTOCOL.md, "Measured",
        # weighs a visit.
        self.wire = []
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
        if path == "/__mark":
            self.mark = len(self.log)
            self.answer(h, 204, [], b"")
            return
        hold = None
        raw = h.raw_requestline + b"".join(f"{k}: {v}\r\n".encode("latin-1") for k, v in h.headers.items()) + b"\r\n"
        if path.startswith("/s/"):
            hold, self.hold = self.hold, None
            if hold and hold.get("before"):
                time.sleep(hold["before"])
                if hold.get("fn"):
                    hold["fn"]()
            self.raw_asks.append(raw)
            if self.fake is not None:
                data, self.fake = self.fake, None
                self.log.append((h.command, h.path, 200, data))
                self.wire.append((raw, None))
                self.answer(h, 200, [], data)
                return
        if h.command == "POST":
            # A POST changes the server, so it is sent once: exactly as the browser sent it.
            answer = exchange(self.upstream, raw + body)
            r = http.client.HTTPResponse(Replay(answer))
            r.begin()
            data, weight = r.read(), len(answer)
        else:
            # Accept-Encoding is never forwarded, so the HTML arrives uncompressed and can be edited.
            sent = {k: h.headers[k] for k in ("Cookie", "Content-Type", "If-None-Match") if h.headers.get(k)}
            conn = http.client.HTTPConnection("127.0.0.1", self.upstream, timeout=10)
            conn.request(h.command, h.path, body=body or None, headers=sent)
            r = conn.getresponse()
            data = r.read()
            conn.close()
            # The same request once more, byte for byte, to weigh the answer the browser would get.
            weight = len(exchange(self.upstream, raw + body))
        self.log.append((h.command, h.path, r.status, data if h.path.startswith("/s") else b""))
        self.wire.append((raw + body, weight))
        if hold and hold.get("after"):
            time.sleep(hold["after"])
        keep = ("Content-Type", "Set-Cookie", "ETag", "Cache-Control", "Content-Disposition")
        headers = [(k, v) for k, v in r.getheaders() if k.title() in [x.title() for x in keep]]
        if r.status == 200 and path == "/":
            q = urllib.parse.parse_qs(query)
            own = q.get("own") == ["1"] or q.get("scene", [""])[0] in ("own", "qr")
            if q.get("bare") == ["1"]:
                # An empty state slot, as the server sends it when the state may not be embedded
                # (#71): the page must fall back to GET /s.
                data = re.sub(rb'(<script id="s0" type="text/plain">)[^<]*(</script>)', rb"\1\2", data, count=1)
            i = data.find(b"<script")
            head, tail = self.inject
            if own:
                # The page asks /api/mine only on a device that registered (static/js/state.js,
                # hasMine); this one holds a cookie it got from the proxy, so it gets the flag too.
                head = "try{localStorage.setItem('mine','1')}catch{}\n" + head
            data = data[:i] + b"<script>" + head.encode() + b"</script>" + data[i:] + b"<script>" + tail.encode() + b"</script>"
            # The server's policy, plus the hashes of the two injected scripts and nothing else.
            policy = r.getheader("Content-Security-Policy") or ""
            self.policies.append(policy)
            if policy:
                policy = policy.replace(os.environ.get("FRONT_CSP_DROP") or "\0", "")
                extra = "".join(f" 'sha256-{base64.b64encode(hashlib.sha256(x.encode()).digest()).decode()}'" for x in (head, tail))
                policy = re.sub(r"script-src([^;]*)", lambda m: "script-src" + m.group(1) + extra, policy, count=1)
                headers.append(("Content-Security-Policy", policy))
            if q.get("old") == ["1"] or q.get("scene") == ["old"]:
                # Imitates a browser that does not know light-dark(): an unknown function makes
                # every declaration that uses it invalid, and the @supports test false.
                data = data.replace(b"light-dark(", b"light-dork(")
            if own:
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


def exchange(port, request):
    """Sends request bytes to the server over a raw socket; returns every byte of its answer. The
    server closes the connection after one answer, so the answer ends where the stream ends."""
    with socket.create_connection(("127.0.0.1", port), timeout=10) as c:
        c.sendall(request)
        answer = b""
        while chunk := c.recv(65536):
            answer += chunk
    return answer


class Replay:
    """The bytes of an answer, as a socket from which http.client.HTTPResponse can read them."""

    def __init__(self, data):
        self.data = data

    def makefile(self, *_):
        return io.BytesIO(self.data)


def weigh(entries):
    """(requests, bytes up, bytes down) of entries of Proxy.wire; an answer the proxy made up
    counts its request and not its answer."""
    return len(entries), sum(len(q) for q, _ in entries), sum(a or 0 for _, a in entries)


# ---------- Chromium, always under the machine-wide lock ----------

def chromium_cost(proxy, url, size, limit=45, downloads=None):
    """Loads one page and waits up to 45 s for the probe's report. No --virtual-time-budget:
    it would falsify the clocks. The debugging port only keeps headless Chromium alive.
    `downloads`: a folder where the browser saves downloads without asking (set in the throw-away
    profile's preferences, so nothing lands in the user's own Downloads folder)."""
    tmp = tempfile.mkdtemp(prefix="marathon-front-")
    if downloads:
        (Path(tmp) / "Default").mkdir()
        (Path(tmp) / "Default" / "Preferences").write_text(json.dumps({
            "download": {"default_directory": str(downloads), "prompt_for_download": False, "directory_upgrade": True},
            "profile": {"default_content_setting_values": {"automatic_downloads": 1}}}))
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
                for k in ("small_targets_own", "unnamed_own", "raf_s_dialog", "timer_s_dialog", "tab_dialog_own", "arm"):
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
        if vp == "390x844":
            row.update(rates(proxy, srv))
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


# ---------- sync: the page's copy of the state against the server, and when it asks ----------

def page_constants(srv):
    """BASE, CAP and FRESH (ms) as the served page defines them (static/js/state.js)."""
    page = srv.request("GET", "/")[2].decode()
    m = re.search(r"const BASE=([\d.e]+),CAP=([\d.e]+),FRESH=([\d.e]+);", page)
    if not m:
        raise RuntimeError("the page defines no BASE, CAP and FRESH")
    return [float(x) for x in m.groups()]


def sync(proxy, srv):
    """Three pages, one after the other, all 390x844.

    A: the copy of the state. The page is loaded with its state slot emptied by the proxy, so it
    must fall back to GET /s (#71). It (owning registration 46 through its cookie) stays open while
    the server changes. After every step the page asks (its own `ask`, called now) and reports what
    it shows; that must equal GET /api/state. The waits are longer than the 5 s the browser may keep
    an answer of /s/<N> (Cache-Control: max-age=5), so every question reaches the server, except
    after the page's own cancel, which must go past the cache by itself. The last step answers
    with a format the page does not know: it must say so and never ask again.

    B: loaded with the state in the page, as the server sends it: GET / must be the only request
    of the first load. Then when the page asks (docs/STATE-PROTOCOL.md, "When the page asks"), on the simulated clock
    of test/front_sync.js: every transition of the schedule, checked from the timers the page
    plans and the questions it asks. Its last step fakes FINAL in the proxy.

    C: FINAL from the server's own clock, on a second server (`server_final`). Returns the
    failures of all three."""
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        people = list(csv.DictReader(f))
    names = ["Polumaraton", "Trka na 10 km", "Maraton"]
    session = {}
    BASE, CAP, FRESH = page_constants(srv)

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

    def sign_up(i=47):
        c = people[i]
        session.pop("s", None)
        account("register", {"username": f"sync_{i}", "password": f"password {i}", "jmbg": c["jmbg"],
                             "name": f'{c["first_name"]} {c["last_name"]}', "email": f"sync{i}@example.rs"})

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

    def unknown():
        proxy.fake = b"2\n"

    def expected():
        s = srv.request("GET", "/api/state")[2]
        s = json.loads(s)
        rows = [[e[0], e[1], 1 if len(e) > 3 and e[3] else 0, 0] for e in s["list"]]
        vtaken = [sum(1 for e in s["list"] if e[2] == i and len(e) > 3 and e[3]) for i in range(3)]
        free = [r["capacity"] - r["taken"] for r in s["races"]]
        vfree = [s["vip"] - v for v in vtaken]
        coins = [f"{names[i]}, {free[i]} slobodnih mesta, {vfree[i]} VIP" for i in range(3)]
        return {"rows": rows, "info": f"3 TRKE · {sum(free)} SLOBODNIH MESTA · {sum(vfree)} VIP", "coins": coins}

    # The page's own timer may have asked the same URL a moment before the first `poll`: the
    # browser then answers from its 5 s cache and the page learns nothing. That is the staleness
    # the protocol allows, so the step asks once more after the wait.
    poll = [["poll"], ["sleep", 5500], ["poll"], ["sleep", 1500]]

    def same(r, filtered=False):
        """The page shows what GET /api/state holds. `filtered`: the list is filtered by a race
        (after the page's own registration), so which rows are hidden is not compared, and the
        info line speaks of that race alone (the coins still hold every race's free places)."""
        want, seen = expected(), r["seen"]
        if filtered:
            seen = {**seen, "rows": [x[:3] + [0] for x in seen["rows"]], "info": want["info"]}
        if seen == want:
            return None
        # Only what differs: the rows from the first one that differs, the other keys in full.
        i = next((i for i, (a, b) in enumerate(zip(seen["rows"], want["rows"])) if a != b),
                 min(len(seen["rows"]), len(want["rows"])))
        page = {k: v for k, v in seen.items() if k != "rows" and v != want.get(k)}
        server = {k: v for k, v in want.items() if k != "rows" and v != seen.get(k)}
        page["rows"], server["rows"] = seen["rows"][i:i + 4], want["rows"][i:i + 4]
        return f'page   {json.dumps(page, ensure_ascii=False)[:600]}\n       server {json.dumps(server, ensure_ascii=False)[:600]}'

    def stopped(r):
        if r["seen"]["info"] != "OSVEŽI STRANICU":
            return f'the info line is {r["seen"]["info"]!r}, not OSVEŽI STRANICU'
        if len(r["asks"]) != 1:
            return f'{len(r["asks"])} questions, expected exactly 1 (the one answered "2")'
        if r["pend"]:
            return f'a question is still planned: {r["pend"]}'
        return None

    # (name, server change before the actions, actions, check of the report after them)
    def fallback(r):
        """The slot was emptied by the proxy (`bare=1`): one GET /s, without Referer."""
        a = r["asks"]
        if [x["url"] for x in a] != ["/s"]:
            return f'expected one GET /s, got {[x["url"] for x in a]}'
        if a[0]["referrer"] != "":
            return f'the question sends a Referer (referrer {a[0]["referrer"]!r})'
        return None

    steps_a = [
        ("first load with an empty state slot: the page falls back to one GET /s without Referer", None, [], fallback),
        ("first load: the page shows the server's state", None, [], same),
        ("a guest registers", lambda: register(46, "10"), poll, same),
        ("an account is opened (nothing public)", sign_up, poll, same),
        ("a VIP registration", vip, poll, same),
        ("an edit to another race (remove + put)", move, poll, same),
        ("the page cancels its own registration", None, [["click", None], ["sleep", 1500]], same),
        ("35 changes while the page did not ask", many, poll, same),
        ("the server restarted", restart, poll, same),
        ("a registration after the restart", lambda: register(83, "21"), poll, same),
        # wait out the browser's cache, so that the next question reaches the proxy
        ("an unknown format: the page says so and never asks again", unknown,
         [["sleep", 5500], ["poll"], ["sleep", 1000], ["touch"], ["hide"], ["show"], ["online"], ["pageshow"],
          ["go"], ["close"], ["poll"], ["sleep", 1500]], stopped),
    ]

    # ---- B: the schedule, on the simulated clock ----
    def near(ms, nominal):
        """A planned wait within 0.5 to 1.5 times its nominal value (the jitter)."""
        return 0.5 * nominal - 1 <= ms <= 1.5 * nominal + 1

    def pending(r, nominal):
        if len(r["pend"]) != 1:
            return f'{len(r["pend"])} planned questions, expected 1'
        if not near(r["pend"][0], nominal):
            return f'the next question is planned in {r["pend"][0] / 1000:.1f} s, not 0.5 to 1.5 x {nominal / 1000:g} s'
        return None

    def now_ask(r, cache="default"):
        """Exactly one question, asked at once (at the time of the report, by no timer)."""
        mine = [a for a in r["asks"] if a["t"] == r["now"] and a["by"] is None]
        if len(mine) != 1:
            return f'{len(mine)} questions at once, expected 1 ({r["asks"]})'
        if mine[0]["cache"] != cache:
            return f'the question used cache {mine[0]["cache"]!r}, expected {cache!r}'
        return None

    loaded = [0]  # where proxy.log stood when page B was opened

    def first(r):
        """The state came inside the page (#71): no question, and no request at all but GET /."""
        if r["asks"]:
            return f'expected no state request, got {[x["url"] for x in r["asks"]]}'
        sent = [p for _, p, _, _ in proxy.log[loaded[0]:]]
        if sent != ["/"]:
            return f'expected the one request GET /, the browser sent {sent}'
        note[0] = "weight: " + weighed(proxy.wire[loaded[0]:])
        return same(r) or pending(r, BASE)

    times = []

    def backoff(r):
        a = r["asks"]
        if len(a) != 8 or any(x["by"] is None for x in a):
            return f'expected 8 questions by the timer, got {[(x["t"], x["by"]) for x in a]}'
        nominal = [min(BASE * 2 ** i, CAP) for i in range(8)]
        for x, n in zip(a, nominal):
            if not near(x["by"], n):
                return f'a wait of {x["by"] / 1000:.1f} s where 0.5 to 1.5 x {n / 1000:g} s was due'
        factors = {round(x["by"] / n, 4) for x, n in zip(a, nominal)}
        if len(factors) < 2:
            return f"no jitter: every wait is {factors} times its nominal value"
        times.extend(x["t"] / 1000 for x in a)
        return pending(r, CAP)

    def changed(r):
        a = r["asks"]
        if len(a) != 1 or a[0].get("status") != 200 or len(a[0]["body"].split("\n")) < 3:
            return f'expected one answer with a change, got {[(x["url"], x.get("status"), x.get("body")) for x in a]}'
        return same(r) or pending(r, BASE)

    def header_only(r):
        a = r["asks"]
        if len(a) != 1 or a[0].get("status") != 200 or a[0]["body"].count("\n") != 1:
            return f'expected one answer with the header alone, got {[(x["url"], x.get("status"), x.get("body")) for x in a]}'
        return pending(r, 2 * BASE)

    def hidden(r):
        if r["asks"]:
            return f'{len(r["asks"])} questions from a hidden tab'
        return f'a question is planned while hidden: {r["pend"]}' if r["pend"] else None

    def woken(r):
        return now_ask(r) or pending(r, 2 * BASE)

    last = [None]

    def touched(r, earlier=False):
        """A touch or a key never asks; it leaves the next question within 0.5 to 1.5 x BASE and,
        with `earlier`, no later than it was before."""
        mine = [a for a in r["asks"] if a["by"] is None]
        if mine:
            return f'{len(mine)} questions sent by touches or keys, expected none'
        error = pending(r, BASE)
        if not error and earlier and r["pend"][0] > last[0]:
            error = f'a touch pushed the next question back from {last[0] / 1000:.1f} s to {r["pend"][0] / 1000:.1f} s'
        if not error:
            last[0] = r["pend"][0]
        return error

    def popup(r):
        return now_ask(r) or pending(r, BASE)

    # ---- the visitor's own actions (#41): what each one costs, and that the copy stays right ----
    def lookup(i, mail=None):
        """The start numbers of person i, in the order of the server's list."""
        c = people[i]
        body = srv.request("POST", "/api/lookup", {"jmbg": c["jmbg"], "email": mail or f'runner{c["jmbg"][-5:]}@example.rs'})[2]
        return [x["num"] for x in json.loads(body)]

    def requests():
        """The requests in the proxy's log since the page's last /__mark, sorted, /s/<N> as one."""
        return sorted(f'{m} {re.sub(r"^/s/[0-9]+$", "/s/<N>", p)}' for m, p, _, _ in proxy.log[proxy.mark:])

    held, logged, note = set(), [False], [None]

    def acted(*wants, gain=None, drop=False, login=None, fresh=0):
        """After one own action: the requests are one of `wants`; `fresh` questions went past
        the browser's cache (a list: the number for each of `wants`); the page shows the server's state; the next question is BASE away;
        and the page shows the visitor's own registrations as the server holds them: the rows
        marked as its own (the cookie's, `held`, and the account's), PRIJAVA or MOJ QR, and the
        numbers under MOJE PRIJAVE."""
        def check(r):
            proxy.hold = None
            if gain is not None:
                held.update(lookup(gain))
            if drop:
                held.clear()
            if login is not None:
                logged[0] = login
            acct = lookup(47, "sync47@example.rs") if logged[0] else []
            session["areg"] = acct[-1] if acct else None
            got = requests()
            note[0] = "requests: " + ", ".join(got) + "; weight: " + weighed(proxy.wire[proxy.mark:])
            if got not in [sorted(w) for w in wants]:
                return f"the requests were {got}, expected {' or '.join(str(sorted(w)) for w in wants)}"
            past = len([a for a in r["asks"] if a["cache"] == "no-cache"])
            due = fresh[[sorted(w) for w in wants].index(got)] if isinstance(fresh, list) else fresh
            if past != due:
                return f"{past} questions past the cache, expected {due}"
            error = same(r, True)
            if error:
                return error
            mine = sorted(held | set(acct))
            o = r["own"]
            if sorted(o["mine"]) != mine:
                return f'the rows marked as own are {sorted(o["mine"])}, the server holds {mine}'
            if o["go"] != ("Moj QR kod" if mine else "Prijava"):
                return f'the button is {o["go"]!r} with own registrations {mine}'
            if o["acct"] != acct:
                return f'MOJE PRIJAVE lists {o["acct"]}, the account holds {acct}'
            return pending(r, BASE)
        return check

    def guest(i, race):
        """The page's form filled as person i would, for race i (0 = 21 km, 1 = 10 km, 2 = 42 km)."""
        c = people[i]
        return ["form", race, "M", False, f'{c["first_name"]} {c["last_name"]}', c["jmbg"],
                f'runner{c["jmbg"][-5:]}@example.rs']

    def hold(**how):
        proxy.hold = how

    mark, settle = ["mark"], ["sleep", 300]

    def closed(r):
        a = r["asks"]
        if not any(x.get("body", "").startswith("11") for x in a):
            return "the faked state did not reach the page"
        return pending(r, CAP)

    def final(r):
        if len(r["asks"]) != 1:
            return f'{len(r["asks"])} questions, expected exactly 1 (the one answered FINAL)'
        return f'a question is still planned: {r["pend"]}' if r["pend"] else None

    def fake_closed():
        """The real state, with every race's start moved to 1970: every race is closed."""
        body = srv.request("GET", "/s")[2].decode().split("\n")
        body[1] = " ".join(",".join([w.split(",")[0], "0"] + w.split(",")[2:]) if w[0].isdigit() else w
                           for w in body[1].split(" "))
        proxy.fake = "\n".join(body).encode()

    def fake_final():
        ver = srv.request("GET", "/s")[2].decode().split("\n")[0][2:]
        proxy.fake = f"12{ver}\n".encode()

    later = ["advance", FRESH + 1]
    steps_b = [
        ("first load with the state in the page: one request (GET /) and no state question; "
         "the first question 0.5 to 1.5 x BASE later", None, [], first),
        ("a page left alone: 8 questions, every wait twice the last, up to CAP", None, [["until", 8]], backoff),
        ("a change: the wait is BASE again", lambda: register(84, "10"), [["sleep", 5500], ["until", 1]], changed),
        ("a message with the header alone counts as nothing new", lambda: sign_up(85),
         [["sleep", 5500], ["until", 1]], header_only),
        ("a hidden tab: no question and no timer for an hour", None, [["hide"], ["advance", 3600000]], hidden),
        ("visible again: one question at once, then 2 x BASE", None, [["show"]], woken),
        ("touches and keys (a name typed) after the wait grew: no question, the timer comes forward to BASE",
         None, [["until", 3]] + [["touch"], ["key"]] * 10, touched),
        ("more touches: no question, the timer never goes back", None, [["touch"]] * 10,
         lambda r: touched(r, True)),
        ("a touch after FRESH: still no question", None, [later, ["touch"]], lambda r: touched(r, True)),
        # the timer the touches left (7.5 to 22.5 s) asks first, so that the next one is 15 s or more away
        ("online: one question at once", None, [["until", 1], later, ["online"]], woken),
        ("pageshow (back-forward cache): one question at once", None, [later, ["pageshow"]], woken),
        ("opening the popup asks at once, closing it plans BASE", None, [later, ["go"], ["close"], ["sleep", 50]], popup),
        # The places these take: 10 km 1 (back after the cancel), 42 km 2, 10 km 2, 21 km 2, so one
        # regular place stays free and the wait after an own action is BASE, not CAP.
        ("a guest registers through the form, the copy at the version before: applied, no other request",
         None, [mark, guest(86, 1), settle], acted(["POST /api/register"], gain=86)),
        ("the guest cancels it from the list: applied, no other request",
         None, [mark, ["cancel", None], settle], acted(["POST /api/mine/cancel"], drop=True)),
        ("another visitor registered just before: the answer is two versions ahead, one question past the cache",
         lambda: register(87, "42"), [mark, guest(88, 1), settle],
         acted(["POST /api/register", "GET /s/<N>"], gain=88, fresh=1)),
        ("a question answered before the own registration arrives after it: dropped, the copy stays right",
         lambda: (register(89, "42"), hold(after=1.0)), [mark, ["during", guest(90, 1)], settle],
         # The browser may hold the question past the cache until the first one is answered
         # (its cache lock): the first one then fits, the second is dropped and asked again from
         # the newer version, because the copy is still below the own action's version.
         acted(["GET /s/<N>", "POST /api/register", "GET /s/<N>"],
               ["GET /s/<N>", "POST /api/register", "GET /s/<N>", "GET /s/<N>"], gain=90, fresh=[1, 2]),
         ),
        ("a question answered after the own registration and another one: applied over the own change",
         # the wait first: the browser must not answer the question from its 5 s cache
         lambda: hold(before=1.0, fn=lambda: register(92, "21")), [["sleep", 5500], mark, ["during", guest(91, 0)], settle],
         acted(["GET /s/<N>", "POST /api/register"], gain=91)),
        ("logging in: the answer brings the account's registrations, no other request", None,
         [["until", 3], mark, ["login", "sync_47", "password 47"], settle],
         acted(["POST /api/account/login"], login=True)),
        ("a VIP registration through the account: no other request", None,
         [mark, ["form", 0, "M", True], settle], acted(["POST /api/account/reg"])),
        ("an edit to another race (a new start number): no other request", None,
         lambda: [mark, ["edit", session["areg"], 1, "L"], settle], acted(["POST /api/account/reg/edit"])),
        ("cancelling through the account: no other request", None,
         lambda: [mark, ["cancel", session["areg"]], settle], acted(["POST /api/account/reg/cancel"])),
        ("logging out after the wait grew: no request but the log-out, the wait is BASE", None,
         [["until", 3], mark, ["logout"], settle], acted(["POST /api/account/logout"], login=False)),
        ("no open race with a free place: the wait is CAP at once", fake_closed,
         [["sleep", 5500], later, ["online"]], closed),
        ("FINAL: one answer, then never a question or a timer again", fake_final,
         [["sleep", 5500], later, ["online"], ["hide"], ["show"], ["touch"], ["online"], ["pageshow"],
          ["advance", 3600000]], final),
    ]

    bad = []

    def runner(steps, via=None):
        """`via`: the proxy the page talks to, when it is not the one of parts A and B (part C)."""
        target = via or proxy

        def on_sync(report):
            k = report["step"]
            name, _, _, check = steps[k]
            error = check(report) or violations(report)
            if error:
                bad.append(name)
            asked = "; ".join(f'{a["url"]} {a.get("status")}' for a in report["asks"][:6]) or "no question"
            more = f' +{len(report["asks"]) - 6}' if len(report["asks"]) > 6 else ""
            print(f'  {"FAIL" if error else "ok  "} {name}  [{asked}{more}]')
            if note[0]:
                print("       " + note[0])
                note[0] = None
            if error:
                print("       " + error)
            if k + 1 == len(steps):
                target.reports.append({"done": True})
                target.got.set()
                return {"done": True}
            _, change, actions, _ = steps[k + 1]
            if change:
                change()
            if callable(actions):
                actions = actions()
            return {"do": [[a[0], session["own"]] if a == ["click", None] else a for a in actions]}
        return on_sync

    status, _, mine = srv.request("GET", "/api/mine", headers={"Cookie": proxy.cookie})
    session["own"] = json.loads(mine)[0]["num"]
    proxy.inject = (SYNC_HEAD, SYNC_TAIL)
    print("A: the copy of the state")
    proxy.on_sync = runner(steps_a)
    chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/?own=1&bare=1", "390x844", limit=150)
    print(f"B: when the page asks (BASE {BASE / 1000:g} s, CAP {CAP / 1000:g} s, FRESH {FRESH / 1000:g} s, simulated clock)")
    proxy.on_sync = runner(steps_b)
    loaded[0] = len(proxy.log)
    chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/#sim", "390x844", limit=150)
    if times:
        print("  the first 8 questions of a page left alone, seconds after loading: "
              + ", ".join(f"{t:.1f}" for t in times))
    if any(p.startswith("/api/state") for _, p, _, _ in proxy.log):
        bad.append("the page requested /api/state")
        print("  FAIL the page requested /api/state")
    server_final(srv.binary, people, runner, note)
    return bad + unprotected(proxy)


def violations(report):
    """Every content security policy violation the browser reported since the last step
    (test/front_sync.js records the `securitypolicyviolation` events): any one is a failure."""
    if report.get("faults"):
        return "actions that could not run: " + "; ".join(report["faults"])
    found = report.get("csp")
    if found is None:
        return "the report has no list of policy violations (is test/front_sync.js injected?)"
    return "content security policy violations: " + "; ".join(found) if found else None


def unprotected(proxy):
    """A page that came without a policy cannot show that the policy lets it work."""
    if not proxy.policies or not all(proxy.policies):
        print("  FAIL GET / came without a Content-Security-Policy")
        return ["GET / came without a Content-Security-Policy"]
    return []


# ---------- views: every view of the page under the content security policy ----------

def views(proxy, srv):
    """C: one page, 390x844, on a server of its own, walked through every view a visitor can
    reach, with real clicks on the page's own buttons (a submit button press is a real form
    submission, which form-action 'none' would block if the page did not handle it): the QR view,
    a registration and its receipt download, the lookup, logging in, the account's icon actions
    (QR, receipt, edit, cancel), cancelling from the list, an error in the form, all of it in
    the light theme and the main views again in the night theme. Every step fails on a policy
    violation (`violations`), and on the view it should show not being there. Returns the failures."""
    with open(ROOT / "data" / "citizens.csv", encoding="utf-8") as f:
        people = list(csv.DictReader(f))
    guest, owner = people[50], people[47]
    gname, gjmbg, gmail = f'{guest["first_name"]} {guest["last_name"]}', guest["jmbg"], "views50@example.rs"
    status, _, _ = srv.request("POST", "/api/account/register", {
        "username": "views_47", "password": "password 47", "jmbg": owner["jmbg"],
        "name": f'{owner["first_name"]} {owner["last_name"]}', "email": "views47@example.rs"})
    if status not in (200, 201):
        return [f"opening the account for the views answered {status}"]
    dl = Path(tempfile.mkdtemp(prefix="marathon-front-dl-"))

    def shows(view, **more):
        """The popup is open on `view` (an id of a .view, or "" for closed), and every key of `more`
        has that value in the report (a callable: is true for it)."""
        def check(r):
            if r["view"] != view:
                return f'the popup shows {r["view"]!r}, expected {view!r}'
            for k, want in more.items():
                got = r["v"].get(k)
                if not (want(got) if callable(want) else got == want):
                    return f'{k} is {got!r}'
            return None
        return check

    def downloaded(prefix, *must):
        def check(r):
            files = sorted(dl.glob(prefix + "*.txt"))
            if not files:
                return f"no {prefix}*.txt in the download folder ({sorted(x.name for x in dl.iterdir())})"
            text = files[-1].read_text(encoding="utf-8")
            missing = [m for m in must if m not in text]
            if missing:
                return f"{files[-1].name} lacks {missing}"
            for x in files:
                x.unlink()
            return None
        return check

    def requested(path_start, status=200):
        def check(r):
            hits = [st for _, p, st, _ in proxy.log if p.startswith(path_start)]
            return None if status in hits else f"no {path_start} answered {status} (got {hits})"
        return check

    def both(*checks):
        return lambda r: next((e for e in (c(r) for c in checks) if e), None)

    wait = ["sleep", 400]
    form = lambda race, shirt: [["tap", f'#pick .tok[data-i="{race}"]'], ["tapText", "#sizes", shirt]]
    guest_fields = [["fill", "f-name", gname], ["fill", "f-jmbg", gjmbg], ["fill", "f-mail", gmail]]
    steps = [
        ("C1 first load with the state in the page, light theme", None, [],
         lambda r: None if r["seen"]["rows"] else "the list is empty: did the page's script run?"),
        ("C2 the QR view of this device's registration", None, [["tap", "#go"], wait], shows("qrv", qr=True)),
        ("C3 NOVA PRIJAVA: a guest registers through the form (a real press of POTVRDI)", None,
         [["tap", "#again"], *form(1, "M"), *guest_fields, ["tap", "#submit"], ["sleep", 800]],
         shows("done", txt=lambda h: (h or "").startswith("data:text/plain"))),
        ("C4 the receipt of the done view downloads (a data: link)", None, [["tap", "#txt"], ["sleep", 1500]],
         downloaded("potvrda-", "Startni broj", gjmbg)),
        ("C5 MOJE PRIJAVE: a lookup by JMBG and e-mail", None,
         [["close"], ["tap", "#me"], ["fill", "m-jmbg", gjmbg], ["fill", "m-mail", gmail],
          ["tap", '#my button[type="submit"]'], ["sleep", 800]], shows("my", found=lambda n: n and n >= 1)),
        ("C6 logging in through ULAZ", None,
         [["tap", '#my [data-a="l"]'], ["fill", "a-u", "views_47"], ["fill", "a-p", "password 47"], ["tap", "#a-go"],
          ["sleep", 800]], shows("my", who=lambda t: t and "VIEWS_47" in t.upper())),
        ("C7 a VIP registration through the account", None,
         [["close"], ["tap", "#go"], ["tap", "#again"], *form(0, "M"), ["tap", "#packs > :last-child"],
          ["tap", "#submit"], ["sleep", 800]], shows("done")),
        ("C8 the account's QR icon", None,
         [["close"], ["tap", "#me"], ["tap", '#m-a [data-a="q"]'], wait], shows("qrv", qr=True)),
        ("C9 the account's receipt icon downloads the file from the server", None,
         [["close"], ["tap", "#me"], ["tap", "#m-a a.cx[download]"], ["sleep", 1500]],
         both(downloaded("potvrda-", "Startni broj", "VIP"), requested("/api/account/receipt/"))),
        ("C10 the account's pencil: an edit to another race", None,
         [["tap", '#m-a [data-a="e"]'], *form(1, "L"), ["tap", "#submit"], ["sleep", 800]],
         shows("done", done=lambda t: t and "IZMENJENO" in t)),
        ("C11 the account's cancel icon, pressed twice", None,
         [["close"], ["tap", "#me"], ["tap2", '#m-a [data-a="c"]'], ["sleep", 800]],
         both(shows("my"), requested("/api/account/reg/cancel"))),
        ("C12 night theme: the QR view", None, [["close"], ["theme", "dark"], ["tap", "#go"], wait],
         shows("qrv", qr=True, theme="dark")),
        ("C13 night theme: MOJE PRIJAVE and logging out", None,
         [["close"], ["tap", "#me"], wait, ["tap", '#m-a [data-a="o"]'], ["sleep", 800]],
         both(shows("my", who=lambda t: not t), requested("/api/account/logout"))),
        ("C14 night theme: POTVRDI on an empty form shows an error and shakes", None,
         [["close"], ["tap", "#go"], ["tap", "#again"], ["tap", "#submit"], wait],
         shows("form", err=lambda t: bool(t))),
        ("C15 night theme: cancelling this device's registration from the list, two presses", None,
         [["close"], ["tap2", "#people li.mine .cx"], ["sleep", 800]],
         both(shows(""), requested("/api/mine/cancel"))),
        ("C16 light theme again", None, [["theme", "light"], wait], shows("", theme="light")),
    ]
    bad = []

    def on_sync(report):
        k = report["step"]
        name, _, _, check = steps[k]
        error = violations(report) or check(report)
        if error:
            bad.append(name)
        print(f'  {"FAIL" if error else "ok  "} {name}')
        if error:
            print("       " + error)
        if k + 1 == len(steps):
            proxy.reports.append({"done": True})
            proxy.got.set()
            return {"done": True}
        return {"do": steps[k + 1][2]}

    print("C: every view under the content security policy")
    proxy.inject, proxy.on_sync = (SYNC_HEAD, SYNC_TAIL), on_sync
    try:
        chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/?own=1", "390x844", limit=150, downloads=dl)
    finally:
        shutil.rmtree(dl, ignore_errors=True)
    return bad + unprotected(proxy)


def weighed(entries):
    """The weight of entries of Proxy.wire as one line: requests, bytes up, bytes down (HTTP only)."""
    n, up, down = weigh(entries)
    made_up = sum(1 for _, a in entries if a is None)
    return f"{n} request(s), {up} B up, {down} B down" + (f" ({made_up} answer(s) made up by the proxy, not counted)" if made_up else "")


def server_final(binary, people, runner, note):
    """C: FINAL from the server itself, not from the proxy. A server of its own whose clock
    starts one minute before the last race closes (FAKE_NOW 2027-04-16T07:59, docs/STATE-PROTOCOL.md
    "The final state"); the page is loaded while the state is not final, on the simulated clock,
    so it asks nothing by itself. When the server's own clock has passed the moment (up to 60 s
    of real time: FAKE_NOW has whole minutes), the page's next question is answered FINAL by the
    server (`12<V>`), and after that not one question or timer in an hour of touches, returns and
    events. Then a second page is loaded after the moment: its one request is GET /, and it asks
    nothing in an hour. `note` is the line `runner` prints under a step: here the weight of the
    requests (docs/STATE-PROTOCOL.md, "Measured"). A failed step is recorded by `runner` with the
    failures of parts A and B."""
    mark = [0]  # where proxy.wire stood when the measured part began
    print("C: FINAL from the server's clock (FAKE_NOW one minute before the last race closes)")
    data = Path(tempfile.mkdtemp(prefix="marathon-front-final-"))
    shutil.copy(ROOT / "data" / "citizens.csv", data / "citizens.csv")
    srv = Server(binary, data)
    srv.start({"FAKE_NOW": "2027-04-16T07:59"})
    started = time.time()
    proxy = None
    try:
        for i in range(3):
            c = people[i]
            status, _, body = srv.request("POST", "/api/register", {
                "name": f'{c["first_name"]} {c["last_name"]}', "jmbg": c["jmbg"],
                "email": f'runner{c["jmbg"][-5:]}@example.rs', "race": "42", "shirt": "M"})
            assert status == 201, (i, status, body)
        proxy = Proxy(srv.port, "")

        def body_of(path):
            return srv.request("GET", path)[2]

        def before(r):
            if r["asks"]:
                return f'{len(r["asks"])} questions at load, expected none (the state is in the page)'
            if not body_of("/s").startswith(b"11"):
                return "the server is final already: the page was loaded too late"
            return None if len(r["pend"]) == 1 else f'{len(r["pend"])} planned questions, expected 1'

        def until_final():
            while time.time() < started + 75 and not body_of("/s").startswith(b"13"):
                time.sleep(0.25)
            print(f"       the server's /s carries FINAL {time.time() - started:.1f} s after its start")

        def final(r):
            a = r["asks"]
            got = proxy.wire[mark[0]:]
            note[0] = f"weight: the question answered FINAL {weighed(got[:1])}; after it {weighed(got[1:])}"
            if len(a) != 1:
                return f'{len(a)} questions, expected exactly 1 (the one the server answered FINAL)'
            if a[0].get("status") != 200 or not a[0].get("body", "").startswith("12"):
                return f'the question was answered {a[0].get("status")} {a[0].get("body", "")[:20]!r}, not 12<V>'
            return f'a question is still planned: {r["pend"]}' if r["pend"] else None

        steps = [
            ("one minute before: the state in the page is not final, one question planned", None, [], before),
            ("the server's clock passes the moment: the next question is answered FINAL, then nothing for an hour",
             lambda: (until_final(), mark.__setitem__(0, len(proxy.wire))), [["poll"], ["sleep", 1000], ["touch"], ["hide"], ["show"], ["online"], ["pageshow"],
                           ["go"], ["close"], ["advance", 3600000]], final),
        ]
        proxy.inject, proxy.on_sync = (SYNC_HEAD, SYNC_TAIL), runner(steps, proxy)
        chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/#sim", "390x844", limit=150)

        # A visitor who comes after the moment: the page holds FINAL, so it never asks.
        def fresh(r):
            got = proxy.wire[mark[0]:]
            note[0] = "weight: " + weighed(got)
            if [q.split(b" ")[1] for q, _ in got] != [b"/"]:
                return f'expected the one request GET /, the browser sent {[q.split(b" ")[1] for q, _ in got]}'
            if r["asks"] or r["pend"]:
                return f'{len(r["asks"])} questions and {len(r["pend"])} planned, expected none'
            return None

        def idle(r):
            got = proxy.wire[mark[0]:]
            note[0] = "weight: " + weighed(got)
            return f'{len(got)} requests in an hour, expected none' if got or r["asks"] or r["pend"] else None

        steps = [
            ("a page loaded after the moment: one request (GET /), no question planned", None, [], fresh),
            ("an hour of that page with touches, returns and events: no request", lambda: mark.__setitem__(0, len(proxy.wire)),
             [["touch"], ["hide"], ["show"], ["online"], ["pageshow"], ["go"], ["close"], ["advance", 3600000]], idle),
        ]
        proxy.on_sync = runner(steps, proxy)
        mark[0] = len(proxy.wire)
        chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/#sim", "390x844", limit=150)
    finally:
        if proxy:
            proxy.stop()
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)


# ---------- questions per hour and the weight of one question (part of `cost`) ----------

def rates(proxy, srv):
    """One more load at 390x844 on the simulated clock with the jitter fixed at 1.0
    (test/front_sync.js, `#sim,half`): questions in one hour of a tab left alone (from loading),
    of a hidden tab (and its timer callbacks, `wakes_h_hidden`), and of a tab touched every 2 s.
    Then the last question that reached the proxy is sent again to the server over a raw socket:
    its request bytes (request line and headers as Chromium sent them; Host is 127.0.0.1 and a
    five-digit port, 15 characters), the names of its headers, and the bytes of the answer."""
    hour = 3600000
    out = {}
    # The idle hour is counted in three parts, so that a visit of two and of five minutes are
    # weighed as well: from loading to 2 min, 2 to 5 min, 5 to 60 min.
    plan = [  # (key counted from the report after the previous actions, actions)
        (None, [["advance", 120000]]),
        ("idle_2min", [["advance", 180000]]),
        ("idle_5min", [["advance", hour - 300000]]),
        ("idle_rest", [["hide"], ["advance", hour]]),
        ("asks_h_hidden", [["show"], ["touches", 2000, hour]]),
        ("asks_h_active", [["legacy"]]),
        ("legacy", None),
    ]
    fired, parts, start = [0], {}, [len(proxy.wire)]

    def on_sync(report):
        k = report["step"]
        key, actions = plan[k]
        if key:
            out[key] = len(report["asks"])
            # What reached the proxy during this part: the questions (and, in the first part, the
            # page itself), as the browser sent them and as the server answered.
            parts[key] = proxy.wire[start[0]:]
            start[0] = len(proxy.wire)
        if key == "asks_h_hidden":
            out["wakes_h_hidden"] = report["fired"] - fired[0]
        fired[0] = report["fired"]
        if actions is None:
            proxy.reports.append({"done": True})
            proxy.got.set()
            return {"done": True}
        return {"do": actions}

    proxy.inject, proxy.on_sync = (SYNC_HEAD, SYNC_TAIL), on_sync
    try:
        chromium_cost(proxy, f"http://127.0.0.1:{proxy.port}/#sim,half", "390x844", limit=150)
    finally:
        proxy.inject, proxy.on_sync = (HEAD, TAIL), None
    # asks_: questions counted in the page, from loading (2 and 5 minutes, the first hour)
    out["asks_2min"] = out.pop("idle_2min")
    out["asks_5min"] = out["asks_2min"] + out.pop("idle_5min")
    out["asks_h_idle"] = out["asks_5min"] + out.pop("idle_rest")
    del out["legacy"]
    out.update(visit_wire(srv, parts))
    raw = proxy.raw_asks[-1]
    out["ask_req_bytes"] = len(raw)
    names = [line.split(b":")[0].decode() for line in raw.split(b"\r\n")[1:] if line]
    out["ask_req_headers"] = [len(names), names]
    with socket.create_connection(("127.0.0.1", srv.port), timeout=10) as c:
        c.sendall(raw)
        answer = b""
        while chunk := c.recv(65536):
            answer += chunk
    out["ask_resp_bytes"] = len(answer)
    return out


def visit_wire(srv, parts):
    """The weight of a first visit and of the old page's requests, from the requests the browser
    sent during `rates` (docs/STATE-PROTOCOL.md, "Measured"): `_req_` keys are request bytes as the
    browser sent them, `_resp_` keys the server's whole answer, HTTP only (no TCP/IP).

    The page: the browser's GET / of the first part, answered by this server (46 runners) and
    sent once more, byte for byte, to a server with no registrations and to one with every place
    taken (scripts/harness.py, the journal docs/STATE-PROTOCOL.md calls "90 places").

    `legacy`: what the page of docs/BASELINE.md asked, sent by this same browser with the same
    calls (`fetch('/api/state')` twice, then `fetch('/api/mine')`), so that "before" has measured
    request bytes too. The answers are this server's; those of the baseline's server are in
    docs/BASELINE.md. `old_poll_inm` says whether the second question revalidated with
    If-None-Match, as it should with an ETag and `Cache-Control: no-cache`: through this proxy
    (whose answers are HTTP/1.0, Python's http.server) Chromium 153 does not, and gets the whole
    state again (docs/STATE-PROTOCOL.md, "Measured")."""
    out = {}
    first = parts["idle_2min"]
    page = [(q, a) for q, a in first if q.startswith(b"GET / ") or q.startswith(b"GET /#")]
    if len(page) != 1:
        raise RuntimeError(f"expected one GET / in the first part, got {[q.split(b' ')[1] for q, _ in first]}")
    request = page[0][0]
    out["page_req_bytes"] = len(request)
    out["page_resp_46"] = page[0][1]
    old = parts["legacy"]
    if len(old) != 3:
        raise RuntimeError(f"expected 3 legacy requests, got {[q.split(b' ')[1] for q, _ in old]}")
    for empty in (True, False):
        data = harness.new_data_dir(journal=None if empty else harness.full_journal(srv.binary))
        other = harness.Server(srv.binary, data).start()
        try:
            suffix = "empty" if empty else "full"
            out["page_resp_" + suffix] = len(exchange(other.port, request))
            out["old_state_resp_" + suffix] = len(exchange(other.port, old[0][0]))
        finally:
            other.stop()
            shutil.rmtree(data, ignore_errors=True)
    # The questions of the parts are not weighed here: on the simulated clock they follow each other
    # within real milliseconds, so the browser answers most of them from its 5 s cache and only a
    # few reach the proxy. In real time they are at least 7.5 s apart and every one reaches the
    # server; one of them is weighed below (ask_req_bytes, ask_resp_bytes).
    out["old_state_req_bytes"], out["old_state_resp_46"] = len(old[0][0]), old[0][1]
    out["old_poll_req_bytes"], out["old_poll_resp_bytes"] = len(old[1][0]), old[1][1]
    out["old_poll_inm"] = b"\r\nif-none-match:" in old[1][0].lower()
    out["old_mine_req_bytes"], out["old_mine_resp_bytes"] = len(old[2][0]), old[2][1]
    return out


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
        bad = with_server(binary, sync) + with_server(binary, views)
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
