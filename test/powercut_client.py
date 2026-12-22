"""The client of the power-cut test (docs/DURABILITY.md, section 8). Runs on the laptop, never in
the machine whose power is cut, so the list of acknowledged numbers survives the cut.

    python3 test/powercut_client.py register URL ACKED   # until the server stops answering
    python3 test/powercut_client.py check URL ACKED      # after the restart

`register` registers the people of data/citizens.csv one after the other (race by turn, so the
races fill evenly) and appends the start number of every 201 to ACKED, flushed and fsynced before
the next request: a number is in the file only if its 201 arrived. A 429 waits for Retry-After.
It stops after 5 network errors in a row (the machine is gone) or when every person was tried.
`check` reads /api/state and prints which acknowledged numbers are missing (must be none) and how
many listed numbers were never acknowledged (allowed: stored, but the answer was lost).
Standard library only.
"""
import csv
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

PEOPLE = Path(__file__).resolve().parent.parent / "data" / "citizens.csv"


def register(url, acked):
    with open(PEOPLE, encoding="utf-8") as f:
        rows = list(csv.DictReader(f))
    errors = 0
    with open(acked, "a") as out:
        for i, r in enumerate(rows):
            form = {"name": f"{r['first_name']} {r['last_name']}", "jmbg": r["jmbg"],
                    "email": f"p{i}@example.rs", "race": ("21", "10", "42")[i % 3], "shirt": "M"}
            while True:
                try:
                    req = urllib.request.Request(url + "/api/register", urllib.parse.urlencode(form).encode())
                    with urllib.request.urlopen(req, timeout=5) as resp:
                        num = json.load(resp)["registration"]["num"]
                    out.write(f"{num}\n")
                    out.flush()
                    os.fsync(out.fileno())
                    print("acknowledged", num, flush=True)
                except urllib.error.HTTPError as e:
                    if e.code == 429:
                        time.sleep(int(e.headers.get("Retry-After", "1")))
                        continue
                    print("refused", e.code, flush=True)  # full, day_taken: the next person
                except (OSError, ValueError, KeyError) as e:
                    errors += 1
                    print("network error", e, flush=True)
                    if errors >= 5:
                        return
                    time.sleep(1)
                    continue
                errors = 0
                break


def check(url, acked):
    with urllib.request.urlopen(url + "/api/state", timeout=5) as resp:
        listed = {row[0] for row in json.load(resp)["list"]}
    want = {int(line) for line in Path(acked).read_text().split()}
    missing = sorted(want - listed)
    print(f"acknowledged {len(want)}, listed {len(listed)}, missing {len(missing)} {missing}, "
          f"listed but never acknowledged {len(listed - want)}")
    sys.exit(1 if missing else 0)


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("register", "check"):
        sys.exit(__doc__.split("\n\n")[1])
    (register if sys.argv[1] == "register" else check)(sys.argv[2].rstrip("/"), sys.argv[3])
