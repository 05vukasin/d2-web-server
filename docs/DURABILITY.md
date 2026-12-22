# Durability: "an acknowledged registration is never lost"

This page defends one sentence. It says exactly what the sentence promises and what it does not,
the order of the steps that keeps the promise, what the disk charges for it (measured), each
failure the code survives with the test that shows it, what is not tested and how the owner tests
it, and what to do when the server refuses to start. Every function, message and file name below
is in the code as it is now (`src/journal.rs`, `src/store.rs`, `src/helpers.rs`, `src/main.rs`).

## 1. The claim

**Promised.** Once a client has received the answer to a change (a registration, a cancellation,
an edit, a new account), that change is in the journal `registrations.log` and is applied again at
every later start: after the process is killed (`kill -9` included), after the operating system
crashes, and after a power cut, **provided the drive does what a flush request asks**.

**Not promised: the converse.** A change can be on disk although its client never got the answer.
The server can die after the sync and before the reply, or the client can give up while the
helper thread still waits for the disk. The client then sees a network error. A second attempt
answers `409 day_taken` (the same JMBG already holds a race that day) and the registration shows
up in the public list and, for a logged-in user, under MOJE PRIJAVE. The guarantee goes one way
only: acknowledged means stored. Stored does not always mean acknowledged.

**Also not promised.** The journal is one file on one disk. Nothing in the server protects against
a dead disk, a deleted file, or a drive (or a virtual disk) that answers a flush without really
writing. Section 3 explains each, and section 10 covers the copy elsewhere that they need.

## 2. One registration, step by step

The event loop never waits. `router::needs_helper` sends `POST /api/register` to one of the two
helper threads (`helpers::HELPERS = 2`, src/helpers.rs), and the loop keeps answering everybody
else while the helper waits for the disk. On the helper:

1. **Checks that need no lock.** `App::register`: JMBG, e-mail, the citizen and the name, whether
   the race is still open. Then the random token and payment reference are made, before any lock
   is taken, so that a failure here never happens while the lock is held.
2. **Lock and check.** `App::add` takes the state **write** lock and checks for a free place
   (`409 full`) and the one-race-per-day rule (`409 day_taken`), then picks the start number.
   Because the check and the write happen under one lock, two clients can never take the same
   last place.
3. **Build the record.** `App::commit` asks the server-wide limit of changes
   (`limit::allow_change`), then `App::log` calls `Journal::append`, which builds the whole line
   with `encode_event` (fields, TAB, CRC-32, LF). If a field is refused, nothing has been written.
4. **One write, then fdatasync.** `Journal::append` writes the whole line with one `write` call
   (`write_all`) and then calls `sync_data`, which is `fdatasync(2)`. These are the only two
   system calls the journal costs per change (counted with `strace -f` below).
5. **Memory, publish, answer.** Only when `sync_data` has returned without an error:
   `State::apply` changes the state in memory, `Published::publish` swaps in the prepared
   responses of the new version, `App::compact_if_needed` checks whether the journal should be
   rewritten, the lock is released, and the helper hands the `201` to the loop, which sends it.

**Why this order.** Each step is safe to interrupt:

- Killed before step 4 ends: nothing is in memory and nobody got an answer. At worst half a line
  is in the file. The next start cuts it off (section 6).
- Killed after step 4 and before the answer: the change is on disk, and it is applied at the next
  start. This is the "stored, not acknowledged" case from section 1.
- If memory were changed first, a reader could see a registration that a crash then erases. If the
  answer went first, a crash after it would lose a change the client was told about. Both would
  break the sentence.

If step 4 fails (a full disk, an I/O error), the file is cut back to its previous length,
memory does not change, and the client gets `500 {"error":"storage"}`.

**Who waits for the disk.** Only other changes, because they need the same write lock. Readers of
the public state (`GET /`, `GET /s`, `GET /api/state`) take no state lock: they read the prepared
set through `Published`, so they never wait for an fsync. A request that reads private state
(`App::mine`, an account's own registrations) takes the read lock and can wait for at most the
change in progress.

## 3. What fsync guarantees and where it stops

In words you can repeat at the defence:

- **`write`** only copies the bytes into the operating system's memory (the page cache). If only
  our process dies, they still reach the disk, because the kernel owns them now. If the machine
  loses power, they are gone.
- **`fdatasync`** (`sync_data` in Rust) returns once the kernel has sent the data, and the new
  file length, to the drive, **and** has told the drive to empty its own volatile write cache
  (a flush command, or writes marked "force unit access"). It skips the modification time, which
  nothing here needs. That is the only difference from `fsync` (`sync_all`).
- **A new name needs its directory synced too.** A file's name lives in the directory, so
  creating or renaming a file survives a power cut only after the directory is synced.
  `Journal::open` therefore syncs the data folder at every start, and `Journal::replace_file`
  syncs it right after the rename.
- **Where it stops.**
  - *The drive's own cache.* The laptop's drive has a volatile write cache that is switched on
    (`/sys/block/nvme0n1/queue/write_cache` reads `write back`). This is exactly why fdatasync
    must reach the drive: a `write` that only reached the drive's cache can still be lost. A
    drive that keeps its promise empties that cache before it reports the flush as done.
  - *A lying device.* A drive, a RAID controller or a hypervisor that reports a flush as done
    without doing it (some cheap drives, a virtual disk set up for speed such as QEMU's
    `cache=unsafe`) breaks the promise. Software cannot detect this. Only pulling the power can
    (section 8). The reference virtual machine uses `cache=writeback`, which passes each flush on
    as an `fdatasync` of `disk.raw` on the laptop (`deploy/vm.sh`, docs/DEPLOYMENT.md).
  - *A dead disk, a deleted or overwritten file.* fsync cannot help against these. They need a
    copy on another machine (section 10).
- **After a failed fsync, never retry.** On Linux, after fsync has reported an error, the kernel
  may already have dropped the unwritten pages and marked them clean, so the next fsync can
  report success for data that never reached the disk. `Journal::append` therefore never retries.
  It cuts the file back to the last length known to be on disk (`set_len`, then `sync_data`).
  If even that fails, it sets `failed` and refuses every later change until a restart, printing
  `journal: writing failed (...) and could not be undone; no further changes are accepted until
  the server is restarted`.
- **On tmpfs it does nothing.** tmpfs is memory. fdatasync returns at once, and everything is
  gone at power-off. The system temporary directory on the laptop is tmpfs (`findmnt -T /tmp`:
  `tmpfs`), and every test in `test/` keeps its data folders there. The tests prove the logic,
  not the cost.

## 4. What it costs (measured on the laptop)

The disk decides this number, not our code. That is why it is the one timing worth taking on a
shared laptop.

**Where.** The laptop is a Micron 2400 NVMe SSD, `MTFDKBA1T0QFM` (`/sys/block/nvme0n1/device/model`),
with its write cache on (`write back`), and the partition `/dev/nvme0n1p2` is formatted btrfs
(`noatime,compress=zstd:1,ssd,discard=async`), mounted on `/home`. Kernel 6.18.52-1-cachyos-lts.
The data was written into a folder I made for this under `~/.cache` and deleted afterwards (264 KB
at most). For comparison, the same was measured on tmpfs (`/tmp`). The measurements ran on
2026-12-22 between 22:28 and 22:35, under the machine-wide lock `~/.cache/d2-web-server/heavy.lock`
that `scripts/dev.sh` uses, so no build or benchmark of another worktree ran at the same moment.

**A. The two system calls alone** (`python3 test/fsync_time.py DIR 1000`: 1,000 appends of
160 B, each `os.write` + `os.fdatasync`, the same two calls as `Journal::append`; three runs on
btrfs):

| per append, ms | min | median | p99 | max |
|---|---|---|---|---|
| btrfs, write + fdatasync, run 1 | 1.261 | 1.562 | 2.829 | 7.659 |
| btrfs, write + fdatasync, run 2 | 1.277 | 1.504 | 2.846 | 7.356 |
| btrfs, write + fdatasync, run 3 | 1.303 | 1.498 | 2.504 | 11.309 |
| btrfs, write only | 0.004 | 0.005 | 0.011 to 0.016 | 0.029 to 0.062 |
| tmpfs, write + fdatasync | 0.002 | 0.002 | 0.011 | 0.027 |

A synced append costs **1.5 ms median** on this disk, about 300 times a write alone. On tmpfs it
costs 0.002 ms: fdatasync does nothing there, and the script says so
(`... is on tmpfs: fsync does nothing here. Point this script at the folder where the real journal lives.`).

**B. The real server, system calls per registration** (`strace -f -T` of `.bin/server` with
`DATA` on btrfs while 90 people registered one after the other). The journal costs exactly
**2 system calls per registration**: `write(5, "R\t…", 150 to 160)` and `fdatasync(5)`. The whole
registration costs 16: 10 on the loop thread (`epoll_wait`, `accept4`, `recvfrom`, `futex` to wake
a helper, `epoll_ctl`, `accept4` answering `EAGAIN`, `epoll_wait` woken by the helper's eventfd,
`read` of that eventfd, `sendto` of the 201, `close`), and 6 on the helper (two `read`s of
`/dev/urandom` for the token and the payment reference, the `write` and the `fdatasync`, the
eventfd `write` and the `futex` wait for the next job). This trace was taken without the heavy
lock, while another worktree's load test ran, so only its counts are exact. Its times are for
orientation: under strace, `fdatasync(5)` took 2.18 ms median (1.16 min). The time from the end of the fdatasync to the eventfd write, which is
`State::apply` plus building the prepared responses (`prepare`) under the lock, took 0.80 ms
median on btrfs and 0.74 ms on tmpfs.

**C. The real server, time per registration seen by a client** (90 registrations, a new
connection each; client in Python on the same laptop; two runs each, fresh data folder each run):

| per registration, ms | min | median | p90 | max | 90 in a row |
|---|---|---|---|---|---|
| btrfs | 2.17 to 2.22 | 2.53 to 2.57 | 2.72 to 3.07 | 7.4 to 7.7 | 234 to 241 |
| tmpfs | 0.87 to 0.88 | 1.01 to 1.03 | 1.16 to 1.17 | 2.9 to 3.4 | 94 to 96 |

The disk adds about **1.5 ms per registration**, the fdatasync of part A. The rest (about 1 ms) is
the client, TCP on loopback, the hand-off to the helper and `prepare`.

**D. 90 people pressing the button at the same instant** (90 threads released together; three
runs each):

| ms | first answer | median | last answer |
|---|---|---|---|
| btrfs | 16.8 to 17.3 | 101.6 to 106.4 | 190.8 to 194.0 |
| tmpfs | 11.3 to 11.7 | 37.0 to 38.3 | 65.8 to 66.2 |

**What it implies.** Changes go through the state write lock one at a time, and the lock is held
for the fdatasync plus `State::apply` and `prepare`: about 1.5 + 0.75 ms here. So this laptop
completes at most about **450 changes per second** (1 / 2.2 ms). Part D agrees: 90 in 191 ms is
470 per second, against about 1,360 per second on tmpfs. The **two helper threads do not raise
this**. Both wait at the same lock. The second helper exists so that a registration never waits
behind a log-in's half second of password hashing (`App::hash_gate`), not to write in parallel.

Is that enough? The server-wide limit of changes (`limit::CHANGES`: a burst of 210, then one every
5 s, at most 17,280 records a day) means a burst of 210 changes holds the lock for about 0.5 s in
total, and a full day at the limit holds it for about 38 s. The races have 105
places (30 + 40 + 20 regular, 5 VIP each), and filling all of them costs the lock about 0.23 s for
the life of the site. The last of 90 simultaneous registrations waits 0.19 s, far below the 1.8 s
(90 × 20 ms) up to which the decision of #83 to sync inside the lock was justified.

**These are the laptop's numbers.** The reference virtual machine has one vCPU and a virtio disk
whose flushes become `fdatasync` calls on a file of the laptop's btrfs, so its numbers will be
different (most likely higher). They are the owner's to take, with the same script inside the
guest:

```
deploy/vm.sh ssh sudo -u d2 python3 - /var/lib/d2 1000 < test/fsync_time.py
```

| machine | file system, drive | median write + fdatasync | p99 | measured |
|---|---|---|---|---|
| laptop | btrfs on Micron 2400 NVMe, write cache on | 1.50 to 1.56 ms | 2.5 to 2.8 ms | 2026-12-22 |
| reference virtual machine | ext4 on virtio (`cache=writeback`) | *to be measured by the owner* | | |

## 5. The file format

One record per line: `<fields joined by TAB> TAB <CRC-32 of those bytes, 8 lower-case hex digits> LF`.
No field may contain a byte below 0x20 or 0x7F, so a TAB or LF is always a separator. Records
`R`, `C`, `E` and `A` carry a sequence number `seq`, one higher than the record before. A missing
or repeated line is therefore noticed even when its checksum is fine. These lines were accepted by
the server as one journal (synthetic people from data/citizens.csv, made-up hashes; the 64 hex
digits of the password hash are shortened to `a1a1…a1` here):

```
H	1	5f3a9c0e11d2b7a4	0	101	201	301	c5851f39
R	1	101	0	M	0101990715557	Ana	Petrović	ana@example.rs	1800000000	5947d7c33d783f94b3b4c1a96ebc8991ed28f1b069b71e03376cba8caa98a720	ABCD1234	0	f9fc8dc8
A	2	1	nikola_79	3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f	600000	a1a1…a1	2311979710405	Nikola	Ilić	nikola@example.rs	1800000100	d7caa889
R	3	201	1	L	2311979710405	Nikola	Ilić	nikola@example.rs	1800000200	c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4	EF567890	1	c4c9f7ea
E	4	201	301	2	XL	39079cbc
C	5	101	1800000600	dd8bc01f
```

- `H`: format version 1, journal id (16 hex digits), `base_seq`, next start number of each race.
- `R`: seq, start number, race (0 = 21 km, 1 = 10 km, 2 = 42 km), shirt, JMBG, first and last name,
  e-mail, time, SHA-256 of the cancellation code (never the code itself), payment reference,
  VIP flag.
- `A`: seq, account id, user name, salt, PBKDF2 rounds, password hash (never the password), JMBG,
  names, e-mail, time.
- `E`: seq, old start number, new start number, race, shirt (an edit by a logged-in user).
- `C`: seq, start number, time of the cancellation.

The full description is at the top of `src/journal.rs`. After a rewrite (section 6) the header
carries `base_seq` equal to the current version, followed by the live `A` and `R` records with that
same seq ("snapshot records").

## 6. What happens at start

`Journal::open` takes the lock on the data folder first (`lock`), deletes a leftover
`registrations.log.new`, reads the whole file and runs `scan` on it. Then it acts on the verdict:

| Verdict (`scan`) | What it means | What the server does | Message | Exit status |
|---|---|---|---|---|
| `Clean` | every byte belongs to an intact record | replays every record with `State::apply` | | runs |
| `TornTail` | intact records, then one unfinished record at the very end: a crash during a write that no client was told about | copies the bytes to `registrations.log.cut` (synced), cuts them off (synced), runs | `journal: removed <n> bytes of an unfinished record at the end of <path>. The server stopped in the middle of a write; no client was told that it succeeded. The bytes are kept in <path>.cut` | runs |
| `Damaged` | a line fails its checksum and more than one unfinished record follows it: a crash cannot cause this | refuses, changes nothing | `cannot start: journal: <path> is damaged at line <n> and intact records follow it. A crash cannot cause this, so the server will not guess what the line was. Restore a backup, or run "<program> salvage" to keep every intact record.` | 3 |
| `Foreign` | checksums fine, but the content is not this version's (old format without checksums, sequence number out of order, unsupported format version, ...) | refuses, changes nothing | `cannot start: journal: <path>, line <n>: <reason>. The file is intact but this version of the server cannot use it.` | 3 |
| folder locked | another server (or a salvage) uses the folder | refuses | `cannot start: another server is already using <dir>` | 1 |

An empty file, or a header that was never finished, starts a new journal with a new random id.
After the replay, `App::open` rewrites the journal to its live content whenever it holds dead
records (`Journal::rewrite`, printing `journal: rewritten, <n> records removed, version <v>`). While
running, the same happens once 256 records are dead (`COMPACT_AFTER`). The rewrite never changes
the version. It writes `registrations.log.new`, syncs it, renames it over the journal and syncs
the folder (`Journal::replace_file`), so after a crash at any point the name leads to the old or
the new file, never to a mix.

Exit status 3 means "a person must look at the journal". `deploy/guest/d2.service` has
`RestartPreventExitStatus=2 3`, so systemd does not loop on it.

## 7. The failures it survives, and the test for each

Run them all with `./scripts/dev.sh check`. Each one can also be run on its own, live, during the
defence: the Rust tests with `./scripts/dev.sh test <name>` (a part of the name is enough), the
Python ones after a build with `./scripts/dev.sh build`:

```
python3 -c 'import sys; sys.path.insert(0, "test"); import durability; durability.run(".bin/server")'   # all of test/durability.py
python3 -c 'import sys, shutil; sys.path.insert(0, "test"); import durability; f = []; durability.kill_test(".bin/server", f); [shutil.rmtree(d) for d in f]'   # one part
```

| Failure | What must hold | Test |
|---|---|---|
| A cut at every byte | a journal cut at any byte length reads as `Clean` or `TornTail`, never loses an earlier record | `journal::tests::truncation_at_every_byte`; with the real server: "an unfinished last record is removed and kept aside (...)" in `durability._run` (1 byte, inside a two-byte letter, in the middle, without its LF, inside the checksum) |
| Damage in the middle | every single bit flip is detected; damage before intact records is `Damaged`, never cut off as a torn tail | `journal::tests::every_single_bit_flip_is_detected`, `damage_in_the_middle_is_not_a_torn_tail`, `two_unfinished_lines_are_not_a_torn_tail`; "damage in the middle stops the server" (exit 3, file unchanged) |
| A gap or a repeat | a missing or repeated line is refused | `journal::tests::sequence_gap_is_refused`, `repeated_record_is_refused` |
| `kill -9` at any point | every acknowledged registration is back after the restart, none twice, at most one unacknowledged per client thread, start numbers continue | `durability.kill_test`: 8 client threads, SIGKILL after 1, 7, 23, 50 and 80 acknowledgements |
| `kill -9` during a rewrite | the folder holds the old or the new journal, never a mix, and the next start ends with exactly the new one | `durability.crash_points` (22 crash points: every line boundary, ±1 byte, mid-line, after the rename); `journal::tests::leftover_new_file_is_removed_at_open`; "rewrite: kill -9 right after a rewrite loses nothing" (`durability.while_running`) |
| A full disk | the client gets `500 storage`, memory does not change, no half record stays, the next attempt fails cleanly, success once there is room | `durability.full_disk`: `RLIMIT_FSIZE` makes the kernel accept 60 bytes of the record and refuse the rest, as a full disk does |
| A failed rewrite | the server keeps the old journal untouched, appends to it once there is room, rewrites at the next start | `durability.full_disk_during_rewrite`; `store::tests::rewrite_keeps_the_state_and_the_version` |
| A second server on the same folder | it refuses (exit 1) and the first keeps answering | `durability.second_instance` |
| A panic that poisons state | the process stops (`helpers::stop_if_poisoned`: `fatal: a request panicked while changing shared state; stopping so that a restart replays the journal`, then `abort`), and the restart brings back every acknowledged registration | `store::tests::a_panic_under_a_lock_is_detected`, `store::tests::a_panic_under_a_lock_stops_the_server_and_the_journal_brings_it_back`; a panic with no lock held: `helpers::tests::a_panicking_job_still_answers` |
| A stop (SIGTERM) during a registration | the registration being written gets its 201; a new server on the folder lists it | `test/conns.py`, section "shutdown" (docs/EVENT_LOOP.md, "Shutdown") |
| Damage salvaged | every intact record kept, the original kept, lost lines named by number and offset only | `durability.salvage`, `durability.every_kind` |

## 8. What is not tested, and the power-cut procedure

**Not tested by any automatic test: a real power cut.** After SIGKILL the operating system keeps
running and still holds everything the process wrote, synced or not. The kill test therefore
proves the order of the steps (journal, then answer) and the recovery code. It would pass even if
`sync_data` were deleted. Only cutting the power of a real or virtual machine shows that the sync
reaches the drive and that the drive keeps it. Nothing here does that on the development laptop,
and no agent runs it against the virtual machine. It is a procedure for the owner:

1. Build and deploy as usual (`./scripts/dev.sh build`, `deploy/vm.sh start && deploy/vm.sh wait`,
   `deploy/deploy.sh`). The server runs in the guest at `10.77.0.2:8080`. For the test, add
   `LIMITS=off` to `/etc/d2/env` in the guest and restart the service: otherwise one address may
   register 40 times and then once every 4 s. Remove the line again afterwards.
2. On the **laptop** (another machine, as seen from the guest), start the client:
   `python3 test/powercut_client.py register http://10.77.0.2:8080 acked.txt`. It registers the
   people of data/citizens.csv one after the other and appends the start number of every `201`
   to `acked.txt`, synced, before it sends the next request.
3. After a second or two, while registrations are still arriving, cut the guest's power:
   `deploy/vm.sh kill` (SIGKILL to QEMU: the guest loses its page cache and every write it had
   not flushed). This is not `deploy/vm.sh stop`, which is a clean shutdown and proves nothing.
   The client stops by itself after 5 network errors.
4. `deploy/vm.sh start && deploy/vm.sh wait`. Look at `deploy/vm.sh ssh journalctl -u d2 -b`:
   at most one `journal: removed <n> bytes of an unfinished record` line is allowed.
5. `python3 test/powercut_client.py check http://10.77.0.2:8080 acked.txt`: it prints
   `missing 0 []` and exits 0 when every acknowledged number is in `/api/state`. "listed but
   never acknowledged" may be above 0 (stored, but the answer was lost in the cut).
6. Before the next run, empty the data folder in the guest (`sudo systemctl stop d2`, move
   `/var/lib/d2/registrations.log*` aside, `sudo systemctl start d2`) and delete `acked.txt`.
   Repeat five times and record the results here:

| Date | Run | Acknowledged | Missing after restart | Extra | Unfinished record cut |
|---|---|---|---|---|---|
| | 1 | | | | |
| | 2 | | | | |
| | 3 | | | | |
| | 4 | | | | |
| | 5 | | | | |

What this proves, and what it does not: the guest's fdatasync goes through virtio and QEMU's
`cache=writeback` to an `fdatasync` of `disk.raw` on the laptop. A run with nothing missing shows
that this chain keeps every acknowledged change when the guest dies. It does not show what the
laptop's own drive does when the laptop loses power. That would need pulling the laptop's power
and is out of scope.

## 9. When the server refuses to start

- **Exit status 1, `cannot start: another server is already using <dir>`.** Another server holds
  the folder. Stop it (`systemctl stop d2`, or find it with `pgrep -a d2-web-server`). There is no lock
  file to delete. The kernel releases the lock when that process ends, even after `kill -9`.
- **Exit status 3, `... is damaged at line <n> ...`.** Damage that a crash cannot cause (a bad
  disk, a hand edit, a copy gone wrong). The server changed nothing. Two ways out:
  1. Restore a backup (section 10), or
  2. salvage, typed once by a person, with no server running on the folder:
     `DATA=<folder> ./d2-web-server salvage` (on the virtual machine:
     `sudo -u d2 DATA=/var/lib/d2 /opt/d2/current/d2-web-server salvage`). `store::salvage` keeps
     every intact record (`scan_lenient`), writes a clean journal with a new id and the same
     version through the same atomic replace, keeps the damaged original as
     `registrations.log.damaged` (a hard link, so the original always has a name), and prints
     `kept <n> records`, `lost <n> lines` with each line's number, byte offset and length (never
     its contents), `dropped`, the result per race and the next start numbers. Exit 0: start the
     server. Compare the result with a backup first. A lost line may have been a registration, a
     cancellation, an edit or an account, and only a person can tell which. On an intact journal
     it prints `journal: nothing to salvage, the server can start` and changes nothing.
- **Exit status 3, `... line <n>: <reason>. The file is intact but this version of the server
  cannot use it.`** The file belongs to another version of the format. Salvage does not apply
  (it refuses with the same message). Use the server version that wrote it, or rebuild the journal.
- **The server runs but every change answers `500 storage`.** The disk is full, or a write could
  not be undone (`journal: writing failed ...`). Free space, then restart: the journal holds
  everything that was acknowledged.

## 10. Backup and restore

The journal is only ever appended to or replaced as a whole by a rename. A plain
`cp data/registrations.log <elsewhere>` at any moment therefore gives a file the server can start
from. At worst its last record is unfinished, and the start cuts it off. During a rewrite `cp`
opens either the old file or the new one, both complete. To restore: stop the server, put the copy
in place as `registrations.log`, start. What is lost is whatever happened after the copy was made.
`deploy/deploy.sh` keeps such a copy in `/var/lib/d2/backup` before every update (the newest 10).
That folder is on the same disk, so it protects against a bad update, not against a dead disk. For
that the copy must go to another machine (`deploy/vm.sh ssh sudo cat /var/lib/d2/registrations.log > …`).

## 11. Files in the data folder

| File | When it exists | Safe to delete |
|---|---|---|
| `registrations.log` | always: the journal | never |
| `registrations.log.cut` | after a start that cut off an unfinished record: those bytes, kept for inspection | yes |
| `registrations.log.new` | only during a rewrite. A leftover is deleted at the next start | yes, with the server stopped |
| `registrations.log.damaged` (or `.damaged-<unix time>`) | after a salvage: the damaged original | once the salvage is checked |

All of them hold JMBGs and e-mail addresses. The journal, `.cut` and `.new` are created with mode
0600. `.damaged` is a second name of the journal's own file, so it has the same mode.
