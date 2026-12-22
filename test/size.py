#!/usr/bin/env python3
"""Bytes on the wire of the page, and the first-flight line it must stay under.

  python3 test/size.py PATH_TO_SERVER

Normally run as `./scripts/dev.sh size` (and as the last step of `./scripts/dev.sh check`). It
starts the server on a free port with a temporary data folder, twice: with no registrations and
with every place taken. Each time it asks for `GET /` over a raw socket, once with the
`Accept-Encoding` a browser sends and once without, so header bytes are counted exactly as the
client receives them. Nothing printed depends on timing. Exits with status 1 when a check fails.

The first TCP flight is 10 segments of 1,448 B = 14,480 B (RFC 6928; 1,448 is the payload of an
Ethernet segment with the timestamp option). A page under it reaches the browser in one round
trip after the handshake. Where its ceilings live and how they relate: docs/FRONTEND.md, "Size".
"""
import gzip
import shutil
import socket
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import harness  # noqa: E402  (scripts/harness.py: Server, full journal, temporary data folder)

FIRST_FLIGHT = 10 * 1448
BUDGETS = ROOT / "docs" / "budgets.tsv"
BROWSER = "gzip, deflate, br, zstd"

# The page for a client that does not accept gzip (curl, scripts). The gzip page's ceilings are
# NOT here: they are `page_head_bytes` and `page_body_bytes` in docs/budgets.tsv, the one table
# that CI also checks (`./scripts/dev.sh counters --check docs/budgets.tsv`).
# Rules: the measured value rounded up to the next multiple of 100. A pull request that lowers the
# page lowers this number too; one that raises it says in its description how many bytes it added
# and why.
PLAIN_BUDGET = 52500  # 52468 with headers (384 since the Content-Security-Policy of #64, +210), body 52084, with dead code and repetition taken out (#109: -629), body 50269 at empty state; 52887 with headers, body 52713, with the keyboard and screen reader (#108: +1649), body 50898 at empty state; 51173 at full state with the own changes kept by the page (#41: +1335), 49358 at empty state; 49838 with #71


def fetch(port, path, accept=None):
    """(head bytes, body bytes) of one GET, read off the socket as they arrive."""
    request = f"GET {path} HTTP/1.1\r\nHost: x\r\n"
    if accept:
        request += f"Accept-Encoding: {accept}\r\n"
    with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
        s.sendall((request + "\r\n").encode())
        data = b""
        while b"\r\n\r\n" not in data:
            chunk = s.recv(65536)
            if not chunk:
                raise RuntimeError(f"{path}: the connection closed before the end of the head")
            data += chunk
        end = data.index(b"\r\n\r\n") + 4
        head, body = data[:end], data[end:]
        length = None
        for line in head.decode("latin-1").split("\r\n")[1:]:
            name, _, value = line.partition(":")
            if name.strip().lower() == "content-length":
                length = int(value)
        if length is None:
            raise RuntimeError(f"{path}: no Content-Length in {head!r}")
        while len(body) < length:
            chunk = s.recv(65536)
            if not chunk:
                raise RuntimeError(f"{path}: the connection closed after {len(body)} of {length} bytes")
            body += chunk
    return head, body[:length]


def ceilings():
    """{key: max} from docs/budgets.tsv."""
    rows = {}
    for line in BUDGETS.read_text().splitlines()[1:]:
        if line.strip():
            key, value = line.split("\t")[:2]
            rows[key] = int(float(value))
    return rows


def measure(binary, full):
    data = harness.new_data_dir(journal=harness.full_journal(binary) if full else None)
    srv = harness.Server(binary, data).start()
    try:
        gz = fetch(srv.port, "/", BROWSER)
        plain = fetch(srv.port, "/")
        state = fetch(srv.port, "/s", BROWSER)
    finally:
        srv.stop()
        shutil.rmtree(data, ignore_errors=True)
    # RFC 9112 section 5: the space after the colon is optional, and the server sends none (#99).
    if b"\r\ncontent-encoding:gzip\r\n" not in gz[0].lower().replace(b": ", b":"):
        raise RuntimeError("the page was not sent gzip-compressed")
    if gzip.decompress(gz[1]) != plain[1]:
        raise RuntimeError("the gzip page does not decode to the plain page")
    return gz, plain, state


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    binary = sys.argv[1]
    limits = ceilings()
    gz_budget = limits["page_head_bytes"] + limits["page_body_bytes"]
    failures = []

    def row(name, encoding, state, response, budget=None):
        head, body = len(response[0]), len(response[1])
        line = f"{name:<15} {encoding:<5}  {state:<5}  headers {head:>4}  body {body:>6}  total {head + body:>6}"
        if budget is not None:
            verdict = "ok" if head + body <= budget else f"OVER by {head + body - budget}"
            line += f"   budget {budget:>6}  {verdict}"
            if head + body > budget:
                failures.append((name, encoding, state, head + body - budget))
        print(line)
        return head + body

    print(f"{'binary':<15} {Path(binary).stat().st_size:>51}")
    worst = 0
    for full in (False, True):
        state_name = "full" if full else "empty"
        gz, plain, state = measure(binary, full)
        worst = max(worst, row("GET /", "gzip", state_name, gz, gz_budget))
        row("GET /", "plain", state_name, plain, PLAIN_BUDGET)
    state_total = row("GET /s", "", "full", state)
    page = gzip.decompress(gz[1])
    # The page needs the state as a second request unless it carries the state inside (#71).
    requests = 1 if b'<script id="s0" type="text/plain">1' in page else 2
    print(f"first visit, full state: {requests} requests, {worst + (state_total if requests == 2 else 0)} bytes")
    if worst <= FIRST_FLIGHT:
        print(f"first flight (10 x 1448 = {FIRST_FLIGHT}): page fits with {FIRST_FLIGHT - worst} to spare")
    else:
        print(f"first flight (10 x 1448 = {FIRST_FLIGHT}): page exceeded by {worst - FIRST_FLIGHT}")

    status = 0
    for name, encoding, state_name, over in failures:
        status = 1
        if encoding == "gzip":
            print(f"\nFAIL: {name} ({encoding}, {state_name}) is {over} bytes over page_head_bytes + "
                  f"page_body_bytes in docs/budgets.tsv.\n  Make the change smaller (docs/FRONTEND.md, "
                  f"\"Size\"), or raise page_body_bytes in docs/budgets.tsv and say in the pull request "
                  f"how many bytes you added and why.")
        else:
            print(f"\nFAIL: {name} ({encoding}, {state_name}) is {over} bytes over PLAIN_BUDGET in "
                  f"test/size.py.\n  Make the change smaller, or raise PLAIN_BUDGET and say in the pull "
                  f"request how many bytes you added and why.")
    # A ceiling may pass the first flight only when the page itself already has (issue #70, rule 4).
    if gz_budget > FIRST_FLIGHT and worst <= FIRST_FLIGHT:
        status = 1
        print(f"\nFAIL: page_head_bytes + page_body_bytes in docs/budgets.tsv is {gz_budget}, above the "
              f"first flight of {FIRST_FLIGHT}, while the page needs only {worst}.\n  Lower page_body_bytes "
              f"to at most {FIRST_FLIGHT - limits['page_head_bytes']}.")
    sys.exit(status)


if __name__ == "__main__":
    main()
