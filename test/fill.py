#!/usr/bin/env python3
"""Fills and empties registrations through the real API of a running server.

  python3 test/fill.py half      fill every race to one half
  python3 test/fill.py all       fill every place
  python3 test/fill.py empty     remove everything: every registration and every account
  python3 test/fill.py status    only show how full the races are

Another server:               python3 test/fill.py all --url http://127.0.0.1:8080
A deployed server over SSH:   python3 test/fill.py empty --url https://example.org --ssh host

`empty` cannot go through the API, which on purpose has no way to delete an account or somebody
else's registration. On a deployed server (the virtual machine of deploy/vm.sh, or `--ssh host`)
it stops the service, moves the journal to /var/lib/d2/reset-backup/ (one copy) and starts the
service again with an empty one. On any other server it can only cancel what it registered.
People from the big database: python3 test/fill.py all --citizens data/sample.csv
"""
import csv
import json
import random
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CITIZENS = ROOT / "data" / "citizens.csv"
TOKENS = Path(__file__).resolve().parent / "tokens.json"
SATURDAY = {"21", "10"}  # these two races share a day: one person may enter only one of them
# People kept free for a live demonstration: the script never registers them, whichever list it
# reads, so they can be entered by hand afterwards. All are synthetic, from data/citizens.csv.
RESERVED = {
    "0101990715557", "1206985714747", "0803993717377", "2311979710405", "3007001715068",
    "1402998713352", "0509004716655", "1503950712045", "0606010711784",
}


def call(url, data=None):
    """Returns (status, json). POST when there is data, GET otherwise. A 429 (the rate limits of
    a server started without LIMITS=off) waits for its Retry-After and tries again."""
    body = urllib.parse.urlencode(data).encode() if data else None
    while True:
        try:
            with urllib.request.urlopen(urllib.request.Request(url, data=body), timeout=10) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            if e.code != 429:
                return e.code, json.loads(e.read() or b"{}")
            wait = int(e.headers.get("Retry-After", "1"))
            print(f"  429: waiting {wait} s (start the server with LIMITS=off to fill quickly)")
            time.sleep(wait)


def state(base):
    return call(base + "/api/state")[1]


def show(base):
    s = state(base)
    for r in s["races"]:
        bar = "#" * r["taken"] + "." * (r["capacity"] - r["taken"])
        print(f'  {r["km"]:>2} km  {r["taken"]:>2}/{r["capacity"]:<2}  {bar}')
    print(f'  on the start list: {len(s["list"])}')


def load_tokens():
    return json.loads(TOKENS.read_text()) if TOKENS.exists() else {}


def fill(base, share, citizens_file):
    with open(citizens_file, encoding="utf-8") as f:
        citizens = [c for c in csv.DictReader(f) if c["jmbg"] not in RESERVED]
    random.Random(2027).shuffle(citizens)
    tokens = load_tokens()
    tried = {"sat": set(), "sun": set()}  # who has already been tried for which day
    registered = 0

    for r in state(base)["races"]:
        km, day = r["km"], "sat" if r["km"] in SATURDAY else "sun"
        need = int(r["capacity"] * share) - r["taken"]
        for c in citizens:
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
                "shirt": random.choice(["S", "M", "L", "XL"]),
            })
            if status == 201:
                tokens[str(d["registration"]["num"])] = d["code"]
                need -= 1
                registered += 1
            elif status != 409:  # 409 = already registered that day, or full: try the next person
                print(f'  {c["first_name"]} {c["last_name"]}: {status} {d.get("error", "")}')
        if need > 0:
            print(f"  {km} km: {need} more needed (not enough citizens in {citizens_file.name})")

    TOKENS.write_text(json.dumps(tokens, indent=1))
    print(f"Newly registered: {registered}")


# What `empty` runs on a deployed server. The data folder is closed to other users, hence sudo.
WIPE = (
    "set -e; sudo systemctl stop d2; sudo mkdir -p /var/lib/d2/reset-backup; "
    "if sudo test -f /var/lib/d2/registrations.log; then "
    "sudo mv -f /var/lib/d2/registrations.log /var/lib/d2/reset-backup/registrations.log; fi; "
    "sudo rm -f /var/lib/d2/registrations.log.new; sudo systemctl start d2"
)
VM_HOST = "10.77.0.2"  # the guest of deploy/vm.sh


def wipe(base, ssh_host):
    """Removes every registration and account of a deployed server. False when `base` is not one."""
    if ssh_host:
        command = ["ssh", "-o", "BatchMode=yes", ssh_host, WIPE]
    elif urllib.parse.urlparse(base).hostname == VM_HOST:
        command = [str(ROOT / "deploy" / "vm.sh"), "ssh", WIPE]
    else:
        return False
    subprocess.run(command, check=True)
    for _ in range(50):  # the service needs a moment to listen again
        try:
            state(base)
            break
        except (urllib.error.URLError, ConnectionError):
            time.sleep(0.2)
    if TOKENS.exists():
        TOKENS.unlink()  # the codes belong to registrations that no longer exist
    print("Removed: every registration and every account")
    return True


def empty(base):
    tokens = load_tokens()
    left = {}
    for num, code in tokens.items():
        status, d = call(base + "/api/mine/cancel", {"num": num, "code": code})
        # 403 = the registration no longer exists (already cancelled, or the journal was deleted)
        if status not in (200, 403):
            left[num] = code
            print(f'  {num}: {status} {d.get("error", "")}')
    if left:
        TOKENS.write_text(json.dumps(left, indent=1))
    elif TOKENS.exists():
        TOKENS.unlink()
    print(f"Cancelled: {len(tokens) - len(left)}")


def option(args, name, default):
    if name in args:
        i = args.index(name)
        value = args[i + 1]
        del args[i:i + 2]
        return value
    return default


def main():
    args = sys.argv[1:]
    base = option(args, "--url", "http://127.0.0.1:7878").rstrip("/")
    citizens_file = Path(option(args, "--citizens", CITIZENS))
    ssh_host = option(args, "--ssh", "")
    mode = args[0] if args else ""
    if mode not in ("half", "all", "empty", "status"):
        sys.exit(__doc__)
    try:
        if mode == "half":
            fill(base, 0.5, citizens_file)
        elif mode == "all":
            fill(base, 1.0, citizens_file)
        elif mode == "empty":
            if not wipe(base, ssh_host):
                empty(base)
                print("  (only what this script registered; a deployed server is emptied fully, see --ssh)")
        show(base)
    except urllib.error.URLError as e:
        sys.exit(f"The server at {base} is not answering ({e.reason}). Start it with: ./scripts/dev.sh run")


if __name__ == "__main__":
    main()
