# Footprint: what the executable and the running server are made of

`docs/BASELINE.md` gives three totals: the size of the executable and the resident memory at start
and after load. Totals do not say what is worth shrinking. This report breaks them down, with one
command, so that every claim about memory in this project is a number anyone can reproduce.

## How to run it

```
./scripts/dev.sh footprint           # build, then report on .bin/server
./scripts/dev.sh footprint symbols   # build an unstripped copy, then group its symbols
./scripts/dev.sh footprint matrix    # build eight release profiles, print bytes and seconds of each
./scripts/dev.sh footprint small     # the rows of the smallest build (nightly, see "The smallest build")
./scripts/dev.sh footprint conn [N]  # memory per open connection (N = 10,000 by default)
./scripts/dev.sh footprint check     # the report, then fail if a number is over its budget
./scripts/dev.sh footprint-static    # the same check for the static build (see "Static build")
```

`footprint` (also `footprint report`) runs `scripts/footprint.py report .bin/server` under the
build lock. It reads the ELF section table of the executable itself (no external tool), starts the
server on a free port with a temporary data folder holding a copy of `data/citizens.csv`, waits
until its thread count has not changed for 0.3 s (see "Budget" for why), reads `/proc`, sends a fixed amount of work, reads `/proc` again, then stops the server and removes the
folder, also on failure. It takes well under a second after the build. It is not a benchmark: it
measures bytes, not speed.

`footprint symbols` builds with `--config 'profile.release.strip="none"'` into the worktree's own
target directory (not into `.bin/server`) and groups the output of `nm -S --size-sort -C` by name.
If `nm` is missing it says so and exits with status 2.

## The keys

Every line is `key value unit`, optionally followed by a short explanation. The keys are fixed;
other scripts parse them.

| Key | Meaning |
|---|---|
| `exe.file` | size of the file in bytes |
| `exe.loaded` | sections the loader maps from the file: flag `alloc` set, type not `NOBITS`. Equals `text + data` of `size`; the script checks this when `size` is installed |
| `exe.text` | loaded sections with the executable flag: machine code, PLT, init code |
| `exe.rodata` | the section `.rodata`: constants, string literals, the embedded front end |
| `exe.unwind` | `.eh_frame`, `.eh_frame_hdr`, `.gcc_except_table`: tables that let a panic unwind the stack |
| `exe.reloc` | relocation sections (types REL, RELA, RELR): addresses the loader patches because the executable is position independent |
| `exe.other` | every other loaded section: dynamic linking tables, `.data`, `.init_array`, GOT, notes |
| `exe.not_loaded` | `exe.file - exe.loaded`: symbol tables, section headers, padding. Costs disk, never memory |
| `proc.threads` | `Threads` in `/proc/<pid>/status` |
| `proc.vm_size` | `VmSize`: reserved address space, mostly never touched |
| `proc.rss` | `Rss` in `/proc/<pid>/smaps_rollup`: pages present in memory |
| `proc.rss_anon` | `Anonymous` in `smaps_rollup`: memory that belongs to no file, the part the kernel cannot simply drop |
| `proc.rss_file` | `proc.rss - proc.rss_anon`: pages of files (the executable, the C library), shared with other processes |
| `proc.pss` | `Pss` in `smaps_rollup`: resident memory with every shared page divided among the processes that map it; the fair cost of this process |
| `map.exe` | resident pages of mappings of the executable |
| `map.libc` | resident pages of the C library (`libc.so*`, `libc-*`) |
| `map.other_files` | every other file (loader, `libgcc_s`, `ld.so.cache`) and the kernel's `[vdso]`, `[vvar]`, `[vsyscall]` |
| `map.heap_main` | `[heap]`: the main allocator arena, grown with `brk` |
| `map.heap_arenas` | resident part of the thread arenas of the C library allocator (anonymous, writable, starting at a multiple of 64 MiB) |
| `map.heap_arenas.reserved` | address space of those arenas, including the untouched tails (`---p`, larger than 30 MB) |
| `map.stacks` | `[stack]` and the stacks of the other threads: helpers and loops after the first (anonymous, writable) |
| `map.stacks.reserved` | address space of those stacks |
| `map.other_anon` | every other anonymous mapping: signal stacks, thread-local storage, guard pages |
| `warm.*` | the same key after the work below |

The seven resident `map.*` lines (those without `.reserved`) add up to `proc.rss` exactly; the
script fails otherwise. Both sides come from the same page-table walk (`smaps` and
`smaps_rollup`). `VmRSS` in `/proc/<pid>/status` is deliberately not used: the kernel keeps it in
per-CPU counters that can lag the walk by a few pages, so an exact sum could not be asserted.

The warm block follows 16 client threads sending 64 requests each, every one on a new
connection, every fourth `GET /` and the rest `GET /api/state`, with a set of browser headers of
about 150 bytes. Every answer must be `200`.

The symbol groups, first match wins: `d2_web_server` is this project; `gimli`, `addr2line`,
`miniz_oxide`, `rustc_demangle`, `backtrace`, `object::` the backtrace symbolizer inside `std`;
`core::fmt`, `fmt::` formatting; `unicode`, `to_lowercase`, `to_uppercase` Unicode tables and case
conversion; names starting with `anon.` anonymous read-only data; `std::`, `core::`, `alloc::`,
`hashbrown` the rest of the standard library; anything else is `other`. Zero-initialised symbols
(`b`, `B`) are skipped because they have no bytes in the file.

## Measured on this commit

History: this section was measured on an early commit, when the server was a pool of 16 blocking
worker threads (removed in #32); it is kept for the method and the proportions. The numbers of
today are those of the budget below and of docs/EVENT_LOOP.md, "Before and after".

Measured on the development laptop: rustc 1.100.1, glibc 2.44, Linux 6.18, release build,
`data/citizens.csv` only (no `citizens.bin`), empty journal.

### The executable, 815,792 B (measured)

| Part | Bytes | Loaded into memory |
|---|---|---|
| Machine code (`exe.text`) | 403,339 | yes |
| of which this project's code | 73,407 | |
| of which the backtrace symbolizer inside `std` (gimli, addr2line, miniz_oxide, rustc_demangle) | 171,264 | |
| of which the rest (standard library, formatting, Unicode, start-up code) | about 158,700 | |
| Read-only data (`exe.rodata`), including the front end as served, 35,125 | 94,092 | yes |
| Unwind tables (`exe.unwind`) | 71,076 | yes |
| Relocations (`exe.reloc`) | 25,560 | yes |
| Everything else that is loaded (`exe.other`) | 22,918 | yes |
| Symbol tables (`.symtab` 44,544, `.strtab` 150,749), section headers, padding (`exe.not_loaded`) | 198,807 | no |

The split of the machine code comes from `footprint symbols`, which reads an unstripped build of
the same source; the shipped file has the same code.

### The process right after start (measured)

One run, 17 threads (main, 16 workers of the thread pool of the time):

| Mapping | Reserved kB | Resident kB | Proportional (PSS) kB |
|---|---|---|---|
| The executable | 616 | 552 | 552 |
| `libc.so.6` | 2,376 | 1,532 | 51 |
| Loader, `libgcc_s`, `ld.so.cache`, vdso | 744 | 604 | 34 |
| Main heap | 132 | 52 | 52 |
| 15 thread arenas of the C library allocator | 983,040 | 68 | 68 |
| 16 worker stacks | 32,928 | 128 | 128 |
| Main thread stack | 132 | 8 | 8 |
| Signal stacks, thread-local storage, other anonymous | 172 | 48 | 48 |
| Total | 1,020,140 | 2,992 | 941 |

The full report of another run on the same commit:

```
executable .bin/server
exe.file                      815792 B   file size
exe.loaded                    616985 B   sum of the five lines below
exe.text                      403339 B   loaded sections with the executable flag
exe.rodata                     94092 B   the section named .rodata
exe.unwind                     71076 B   .eh_frame + .eh_frame_hdr + .gcc_except_table
exe.reloc                      25560 B   loaded relocation sections
exe.other                      22918 B   every other loaded section
exe.not_loaded                198807 B   exe.file - exe.loaded
process at start
proc.threads                      17
proc.vm_size                 1020136 kB
proc.rss                        2996 kB
proc.rss_anon                    376 kB
proc.rss_file                   2620 kB
proc.pss                         947 kB
map.exe                          552 kB
map.libc                        1532 kB
map.other_files                  604 kB
map.heap_main                     52 kB
map.heap_arenas                   68 kB
map.heap_arenas.reserved      983040 kB
map.stacks                       140 kB
map.stacks.reserved            32964 kB
map.other_anon                    48 kB
process after 1024 requests
warm.proc.rss                   3824 kB
warm.proc.rss_anon              1164 kB
warm.map.heap_main               120 kB
warm.map.heap_arenas             788 kB
warm.map.stacks                  140 kB
```

### What this says

- 71% of the resident memory (2,136 of 2,996 kB) is shared libraries that every other process on
  the machine shares. The fair share of this process is 0.9 MB, not 3.0 MB.
- Only 376 kB is anonymous memory, the part the kernel cannot simply drop.
- The 1 GB of virtual size is not thread stacks. It is 15 allocator arenas reserving 64 MB each
  (983,040 kB). Stacks reserve 33 MB, and each worker touches 8 kB of its 2 MiB.
- After 1,024 requests (one in four `GET /`) resident memory was 3,824 kB. Almost all of the
  growth is in the arenas, from 68 kB to 788 kB in total, because every worker once held a read
  buffer and a copy of the 35 KB page. Stacks did not grow. It is a high-water mark per thread,
  not a leak.

## Budget

`./scripts/dev.sh footprint check` builds, prints the report, then compares five of its numbers
with the limits in `scripts/footprint.budget` and prints one line per limit. `./scripts/dev.sh
check` runs the same comparison after the end-to-end test, so a pull request that makes the
executable or the server's own memory grow fails its check. `./scripts/dev.sh size` is unchanged;
it is about bytes on the wire.

```
budget scripts/footprint.budget
budget exe.file           706336 of   720896 B   ok, 14560 below
budget exe.loaded         702962 of   720896 B   ok, 17934 below
budget map.exe               612 of      728 kB  ok, 116 below
budget proc.rss_anon         360 of      452 kB  ok, 92 below
budget proc.threads            3 of        3     ok
```

A number over its limit prints `OVER by <n>` on its line, then a sentence naming the number, how
far it is over, how much it grew since the limit was set, and the file to change, and the command
exits 1. A key in the budget that the report does not print exits 2 with the name, so that
renaming a key in the report cannot silently switch a limit off. The environment variable
`FOOTPRINT_BUDGET` names another budget file, for a machine with another C library.

### The five limits

The limits were first set on commit 4067f4d (rustc 1.100.1, glibc 2.44, Linux 6.18), when the server
was a pool of 16 worker threads, and measured again for each change that moved them; the file keeps
each measured value next to its limit, and its header lists those changes. The values below were
measured for #32, the removal of the thread pool, with `LOOPS=1`.

| Key | Measured | Limit | Rule |
|---|---|---|---|
| `exe.file` | 706,336 B | 720,896 B | measured times 1.02, rounded up to a multiple of 4,096 |
| `exe.loaded` | 702,962 B | 720,896 B | the same |
| `map.exe` | 612 kB | 728 kB | at most the whole executable, so the limit of `exe.file` (704 kB) plus 24 kB |
| `proc.rss_anon` | 360 kB | 452 kB | measured times 1.25, rounded up to a multiple of 4 kB |
| `proc.threads` | 3 | 3 | exactly the measured value with `LOOPS=1`: the event loop and its two helpers, `LOOPS` + 2 in general. (17 on commit 4067f4d: the main thread and the 16 workers of the pool.) |

Ranges given elsewhere in this section are from 12 more runs of the report on commit 4067f4d.

GitHub Actions checks the same file. On the same commit the ubuntu-24.04 runner builds an
executable about 1 KB smaller than the laptop's (641,496 B against 642,560 B on 3bef46e), with the
same anonymous memory and threads, so the laptop's limits hold there. An earlier version kept a
second file for the runner because one comparison had set the runner's build of a newer commit
against the laptop's build of an older one; two files for one number then drifted apart and CI
failed for seven merges while every test passed.

### What is not budgeted, and why

- `proc.rss`, `proc.pss`, `proc.vm_size`: two thirds of the resident memory is the shared C
  library, which differs from machine to machine. These numbers measure the machine, not the code.
- The `warm.*` numbers: they depend on how the 1,024 requests happen to spread over the threads
  and their allocator arenas.
- `map.exe` has a loose limit on purpose. Which pages of the executable are resident at start
  depends on what the page cache already holds (the kernel maps cached neighbours of every page it
  faults in), not only on the code: the same file gave 504 to 556 kB in 12 runs. On commit
  e3fd484 a limit of measured plus 8 kB (524 kB), as first planned, failed on the second trial
  run with 552 kB. The limit is therefore the whole mapped executable (572 kB, the sum of `Size`
  of its mappings in `smaps`) plus 8 kB, which
  chance cannot exceed; it fails only when the executable's mappings grow. `exe.loaded` is the
  tight limit on the same thing.
- The server accepts connections as soon as it has bound its port, before all of its threads
  have started. Read at once, the executable of commit e3fd484 (the thread pool of the time) gave
  5 to 17 threads and 364 to 468 kB of anonymous memory (12 runs). The report therefore waits until
  the thread count has not changed for 0.3 s (at most 3 s); after that, 12 runs gave 17 threads and
  464 to 472 kB every time on that commit.

### Changing a limit

- A pull request that makes a number smaller lowers its limit by the same rule and updates the
  measured value in the comment, in both budget files (the CI one from the report in the CI log).
- A pull request that makes a number larger on purpose (a new feature embedded in the executable,
  more threads) raises the limit by the rule, from the new measured value, in
  `scripts/footprint.budget` only, and says in its description which number grew, by how much,
  and why.
- When the check fails unexpectedly, find the cause first. For `exe.*`, compare
  `./scripts/dev.sh footprint symbols` before and after the change. For `proc.rss_anon`, compare
  `map.heap_main`, `map.heap_arenas` and `map.stacks` in the report. For `proc.threads`, look for
  a new `thread::spawn` or a changed number of helpers (`HELPERS`); the report runs `LOOPS=1`.

### Relation to the budget of `counters` (#115)

`./scripts/dev.sh counters --check docs/budgets.tsv` compares its own table of maxima in
`docs/budgets.tsv` (shared with `test/size.py`), and CI runs it. Most of its rows are taken while
the server works: bytes and packets per answer, system calls per request, anonymous memory per
open connection and per request. Two of its rows look like ours, `binary_bytes` and `threads`,
but they have no head-room and are read by its own code. This budget covers what the server is
before any work, with the head-room of the rules above: the file and the loaded part of the
executable, its resident pages, and the anonymous memory and the threads right after start. The
two commands share no code and no file; a pull request can fail either one alone, and one that
changes the executable's size updates both.

## Compiler profile

`Cargo.toml` sets the release profile explicitly (#46). Every line was measured with
`./scripts/dev.sh footprint matrix`, which builds eight variants one after another under the build
lock, sets all five profile keys on the command line of every build (so the result does not depend
on `Cargo.toml`), and does not touch `.bin/server`.

### The matrix (measured)

rustc 1.100.1, on the commit before the profile was added. Seconds are the wall time of each
build of the whole crate (there are no dependencies), from the first run of the matrix, while
other work may have been running on the laptop; they are a rough guide, not a benchmark.

| Row | opt-level | strip | codegen-units | lto | panic | Executable | Seconds |
|---|---|---|---|---|---|---|---|
| A, Cargo's default | 3 | debuginfo | 16 | false | unwind | 818,776 B | 3 |
| B | 3 | symbols | 16 | false | unwind | 621,824 B | 2 |
| C | 3 | symbols | 1 | false | unwind | 598,984 B | 5 |
| D | 3 | symbols | 1 | thin | unwind | 579,784 B | 5 |
| E, adopted | 3 | symbols | 1 | fat | unwind | 552,232 B | 7 |
| F | s | symbols | 1 | fat | unwind | 514,744 B | 7 |
| G | z | symbols | 1 | fat | unwind | 506,448 B | 5 |
| H | 3 | symbols | 1 | fat | abort | 529,696 B | 7 |

Row A is what the project built before this profile existed. Cargo's default for a release build
without debug information is `strip = "debuginfo"`, not `"none"`: with `strip = "none"` the file
keeps the debug information of the precompiled standard library and measured 4,872,240 B. The
plain build of the same commit (`./scripts/dev.sh footprint` before the change) gave 818,768 B,
8 B less than row A. The cause was not investigated; row A still carries the symbol tables,
whose names depend on the build settings, and rows B onwards remove them.
`docs/BASELINE.md` gives 819,392 B for an older commit.

What each step saves:

| Step | Saves |
|---|---|
| `strip = true` (A to B) | 196,952 B, all of it never loaded into memory |
| `codegen-units = 1` (B to C) | 22,840 B |
| `lto = "thin"` (C to D) | 19,200 B |
| `lto = true`, that is fat (C to E) | 46,752 B |
| `opt-level = "s"` (E to F), rejected | 37,488 B |
| `opt-level = "z"` (E to G), rejected | 45,784 B |
| `panic = "abort"` (E to H), rejected | 22,536 B |

### Decisions

- `strip = true` and `codegen-units = 1` are adopted unconditionally. The cost of stripping: a
  backtrace printed with `RUST_BACKTRACE=1` shows addresses instead of function names. The panic
  message and its `file:line` are unaffected, because they are string data, not symbols. A
  profiler needs symbols: `./scripts/dev.sh footprint symbols` builds an unstripped copy.
- The gate for link-time optimisation was: adopt `lto = true` only if row E is at least 30,000 B
  smaller than row C. It is 46,752 B smaller, so `lto = true` is adopted. The second gate, a
  build after touching `src/main.rs` under 60 seconds, also passes (table below).
- `opt-level` stays 3. Our own code is under a fifth of the machine code, so optimising for size
  mostly shrinks the standard library, and it slows the request path (parsing, SHA-256). The
  price of this decision is 37,488 B (`"s"`) or 45,784 B (`"z"`).
- `panic` stays `"unwind"`: a panic in one request ends that request, not every connection in
  progress. The price is 22,536 B. Unit tests always unwind, so row H changes only the server.
  What the server does after a panic is the next section.

## Panic strategy

Rust can either unwind the stack on a panic or abort the process. The choice above is to unwind,
and the catch around each request in the event loop (`advance_guarded`) and in a helper thread
(`work`) turns it into one rule, written once in `helpers::stop_if_poisoned`: **one request dies,
the server stops only if shared state is poisoned.**

| | `panic = "abort"` (row H) | unwinding without a policy (before #49) | unwinding with the policy (now) |
|---|---|---|---|
| Executable | 529,696 B, 22,536 B less | 552,232 B | 552,232 B (row E) |
| A panic with no lock held | the process ends, with every connection in progress | the connection is dropped, the server carries on | the connection is dropped, the server carries on |
| A panic while a lock is held | the process ends | the lock is poisoned; every later `unwrap()` on it panics, so the process stays alive and answers nobody, and a supervisor sees a healthy process. Memory and the journal may disagree until a restart | the process aborts at once; the supervisor restarts it and the journal rebuilds the state |
| One input that panics, repeated | keeps the whole site down | costs one connection each time | costs one connection each time |

What happens, step by step:

- A panic while serving a request, with every lock clean: on a loop, the connection gets the
  fixed 500 if nothing was sent to it yet and is closed, and the panic is counted in the loop's
  once-a-second problem line; on a helper, the client gets the fixed 500 and the helper prints
  `a request handler panicked on a helper thread; its client gets 500, the helper carries on`.
  Either thread then takes the next request.
- A panic that leaves a lock poisoned (the state, the journal, the password-hash gate, the
  sessions or the current set of prepared responses; `App::poisoned` lists them all; the limiter
  and the connection table hold no lock): the data behind it may be half-changed, for example a
  journal line written and the state not yet updated. The loop or the helper prints
  `fatal: a request panicked while changing shared state; stopping so that a restart replays the journal`
  and calls `std::process::abort()`. The systemd unit (`deploy/guest/d2.service`) restarts the
  service after an abort; without a supervisor (on the laptop) the process simply ends with the
  fatal line, which is better than a server that answers nothing.
- In both cases the standard panic hook prints the panic message and its `file:line` first.
- `abort()` skips destructors. Nothing is lost by that: every journal line is written and synced
  before the change it describes takes effect, so the restart replays every acknowledged change.
- Running out of memory does not unwind in Rust: the allocation failure aborts the process,
  whatever the panic strategy is. The same restart and replay apply.

Both halves are proven by unit tests, not by `test/e2e.py`: the server has no route, setting or
other way to make a request panic, and must not have one. `helpers::tests::a_panicking_job_still_answers`
panics in a handler and then has the same helper answer the next job. (Until #32 the thread pool
had its own test of the same rule, `pool::tests::a_panic_with_no_lock_held_costs_one_connection`.)
`store::tests::a_panic_under_a_lock_stops_the_server_and_the_journal_brings_it_back` runs the
test executable again as a child that registers three people and then has a helper thread panic
with the state lock held, between the journal write and the state change; the child must die of `SIGABRT` after the
fatal line, and opening the same folder again must give back all the registrations. The variable
that tells the child where its folder is exists only in the test code.
`store::tests::a_panic_under_a_lock_is_detected` checks `poisoned()` lock by lock.

### Build and test time (measured)

Wall time of `./scripts/dev.sh build` and `./scripts/dev.sh test` right after `touch src/main.rs`,
with the shell's `time`, one run each, on the same laptop. `cargo test --release` pays for
link-time optimisation too.

| Command | Before the profile | After |
|---|---|---|
| `./scripts/dev.sh build` | 2.3 s | 10.0 s |
| `./scripts/dev.sh test` | 6.3 s | 21.2 s |

### The report before and after

| Key | Before | After |
|---|---|---|
| `exe.file` | 818,768 B | 552,232 B |
| `exe.loaded` | 618,462 B | 548,861 B |
| `exe.text` | 405,739 B | 378,186 B |
| `exe.rodata` | 92,340 B | 91,866 B |
| `exe.unwind` | 71,720 B | 46,520 B |
| `exe.reloc` | 25,632 B | 14,112 B |
| `exe.other` | 23,031 B | 18,177 B |
| `exe.not_loaded` | 200,306 B | 3,371 B |
| `proc.rss` | 3,060 kB | 2,964 kB |
| `proc.pss` | 1,008 kB | 901 kB |
| `map.exe` | 612 kB | 516 kB |
| `warm.proc.rss` | 3,848 kB | 3,756 kB |

Stripping changes only the file. Link-time optimisation also shrinks what is loaded, by
69,601 B, and the executable's resident pages by 96 kB.

## The smallest build

An optional second executable, as small as this source can be made without changing a line of
it (#181). The stable build stays what `check`, CI and the deployment use; nothing below changes
it.

```
./scripts/dev.sh build-small       # nightly + rebuilt standard library, copied to ./.bin/server-small
./scripts/dev.sh footprint small   # the rows of the table below, one build after another
```

Both take the machine-wide build lock and build into their own target directory
(`~/.cache/d2-web-server/target-small-<hash of the worktree>`), so a nightly-built file can never
land where the stable build looks for its own, and neither touches `.bin/server`, `Cargo.toml` or
the default toolchain. They need the nightly toolchain with the `rust-src` component; without it
they print one line with the `rustup` command that installs it and exit with status 2. CI does
not run them.

The command that `build-small` runs, verified with `cargo +nightly -Z help` and the standard
library's own `Cargo.toml` files of rustc 1.103.0-nightly (bd0fb336e 2026-12-21); the toolchain
ships no other documentation of these flags, and they are unstable, so a later nightly may rename
them:

```
RUSTFLAGS="-Cforce-unwind-tables=no" cargo +nightly build --release --bin d2-web-server \
  --target x86_64-unknown-linux-gnu \
  --config 'profile.release.panic="immediate-abort"' --config 'profile.release.opt-level="z"' \
  -Z panic-immediate-abort -Z build-std=std,panic_abort -Z build-std-features=
```

`--target` is required by `-Z build-std`, and it keeps `RUSTFLAGS` away from `build.rs`, which
still runs on the precompiled standard library. The rest of the profile (`strip`,
`codegen-units = 1`, `lto = true`) comes from `[profile.release]`. The older
`build-std-features=panic_immediate_abort` no longer exists: in this nightly `core` stops with a
compile error that says to use the panic strategy `immediate-abort` instead.

### One setting at a time (measured)

All rows from commit `feea10d`, one run of `footprint small` (rows N0 to N6) and the two builds of
`build-small` while its settings were being chosen (N7, N8), with `.bin/server` built from the
same commit by `./scripts/dev.sh build`. Seconds are wall time of one build, a rough guide only; N7 waited for the lock, so its time is left out.

| Row | Compiler, standard library | panic | std features | opt-level | unwind tables | Executable | Seconds |
|---|---|---|---|---|---|---|---|
| stable | 1.100.1, precompiled | unwind | | 3 | yes | 648,744 B | 13 |
| N0 | nightly, precompiled | unwind | | 3 | yes | 649,432 B | 9 |
| N1 | nightly, rebuilt | unwind | `panic-unwind` | 3 | yes | 435,808 B | 33 |
| N2 | nightly, rebuilt | abort | none | 3 | yes | 391,632 B | 31 |
| N3 | nightly, rebuilt | immediate-abort | none | 3 | yes | 334,696 B | 33 |
| N4 | nightly, rebuilt | immediate-abort | `optimize_for_size` | 3 | yes | 332,184 B | 33 |
| N5 | nightly, rebuilt | immediate-abort | `optimize_for_size` | s | yes | 277,280 B | 40 |
| N6 | nightly, rebuilt | immediate-abort | `optimize_for_size` | z | yes | 248,376 B | 38 |
| N7 | nightly, rebuilt | immediate-abort | none | z | yes | 249,904 B | |
| **N8, `build-small`** | nightly, rebuilt | immediate-abort | none | z | no | **215,120 B** | 56 |

A rebuild of the standard library (`core`, `alloc`, `std` and their dependencies, then our crate,
with link-time optimisation over all of it) took 31 to 56 s on the development laptop.

What each kept setting saves, and what it costs:

| Step | Saves | What the small executable gives up |
|---|---|---|
| nightly instead of stable (stable to N0) | nothing: 688 B more | a nightly compiler with `rust-src` on the machine that builds it |
| rebuilt standard library (N0 to N1) | 213,624 B | nothing a visitor or the operator sees. The rebuilt `std` leaves out its `backtrace` feature, so the backtrace symbolizer (gimli, addr2line, miniz_oxide, object; 171 KB in the stable file) is not compiled at all, and the rest of `std` is compiled with our profile. A backtrace already showed addresses only, because the stable file is stripped |
| `panic = "abort"` (N1 to N2) | 44,176 B | the panic policy: a panic anywhere ends the process, with every connection in progress (below) |
| `panic = "immediate-abort"` (N2 to N3) | 56,936 B | the panic message and its `file:line`: the process stops on a trap instruction and prints nothing. Running out of memory also ends it without the line `memory allocation of N bytes failed` |
| `opt-level = "z"` (N3 to N7) | 84,792 B | speed, not measured (no benchmarks here). It is the setting the stable build rejects because it slows parsing and SHA-256; `"s"` saves 28,904 B less than `"z"` (N4 to N5 against N4 to N6, both with `optimize_for_size`) |
| no unwind tables (N7 to N8) | 34,784 B | `.eh_frame` (53 KB in the stable file, 68 B left): a debugger or `perf --call-graph dwarf` can no longer walk the stack. Without an unwinder the executable no longer needs `libgcc_s.so.1` either |
| total | **433,624 B**, the small file is 33% of the stable one | |

Measured and rejected: the standard library feature `optimize_for_size` (smaller, slower
algorithms in `core` and `alloc`) saves 2,512 B at `opt-level = 3` (N3 to N4) and 1,528 B at
`"z"` (N7 to N6). Not tried: `-Z fmt-debug=none`, which would change what `{:?}` prints, and
non-position-independent code, rejected for the stable build already (next section).

### The panic policy changes

The stable build unwinds, and the catches of the loop and the helpers turn a panic into "one
request dies" ("Panic strategy" above). The small build cannot unwind, so:

| | stable (`.bin/server`) | small (`.bin/server-small`) |
|---|---|---|
| A panic with no lock held | the connection is dropped, the server carries on | the process ends with every connection in progress, without a message |
| A panic while a lock is held | the fatal line, then `abort()`; restart and journal replay | the process ends without a message; restart and journal replay |
| One input that panics, repeated | costs one connection each time | keeps the whole site down |

What restarts it is the systemd unit, `deploy/guest/d2.service`: `Restart=on-failure` restarts it
one second after it dies of a signal, and the journal brings back every acknowledged
registration, exactly as after an `abort()` of the stable build. The unit's start limit
(`StartLimitBurst=5` in `StartLimitIntervalSec=60`) means that an input that panics on every try
leaves the service stopped after five restarts in a minute. On the laptop nothing restarts it.
The unit tests of the panic policy (`helpers::tests`, `store::tests`) test the stable build and do
not apply to this one. The server has no route that can make it panic, so `test/e2e.py` cannot
tell the two apart.

### The same server (measured)

`python3 test/e2e.py .bin/server-small`: all 265 checks passed (`ALL PASSED`), none skipped. No
check of the end-to-end test depends on the panic strategy. `.bin/server-small --page` prints the
same page as `.bin/server --page`, byte for byte.

### Both reports side by side (measured)

`python3 scripts/footprint.py report` on both executables of commit `feea10d`, one run each:

| Key | stable | small |
|---|---|---|
| `exe.file` | 648,744 B | 215,120 B |
| `exe.loaded` | 645,363 B | 211,969 B |
| `exe.text` | 452,241 B | 120,500 B |
| `exe.rodata` | 105,544 B | 81,046 B |
| `exe.unwind` | 53,056 B | 68 B |
| `exe.reloc` | 15,024 B | 4,152 B |
| `exe.other` | 19,498 B | 6,203 B |
| `proc.rss` at start | 3,336 kB | 2,820 kB |
| `proc.rss_anon` | 592 kB | 560 kB |
| `proc.pss` | 1,213 kB | 783 kB |
| `map.exe` | 608 kB | 208 kB |
| `map.other_files` (loader, `libgcc_s`) | 604 kB | 500 kB |
| `warm.proc.rss` | 3,336 kB | 2,824 kB |

The executable's resident pages fall by 400 kB and `libgcc_s` is no longer mapped; resident
memory at start falls by 516 kB, the fair share (PSS) by 430 kB. Anonymous memory, the part that
grows with load, is almost the same: the small build changes the code, not the data.

## Static build

A second executable of the same source, linked statically against musl instead of dynamically
against the laptop's glibc (#48). The default build needs the C library of the machine it runs
on: `.bin/server` asks the loader for `libc.so.6` and `libgcc_s.so.1`, requires symbol version
`GLIBC_2.34`, and carries the ABI tag of the laptop's glibc (Linux 6.1.0 or newer). The static
build carries its C library inside: no interpreter, no shared library, one file that runs on
x86-64 Linux whatever C library the machine has, or none. It is what `deploy/deploy.sh` pushes
to the virtual machine (docs/DEPLOYMENT.md, "Deploying"). `check`, CI and
`scripts/footprint.budget` stay on the default build.

```
./scripts/dev.sh build-static        # to ./.bin/server-static
./scripts/dev.sh test-static [args]  # the unit tests, built for musl
./scripts/dev.sh e2e-static          # build both, then test/e2e.py and test/conns.py against .bin/server-static
./scripts/dev.sh footprint-static    # the report of .bin/server-static, checked against scripts/footprint-static.budget
./scripts/dev.sh counters-static     # the counters of docs/COUNTERS.md for .bin/server-static
```

All of them take the machine-wide build lock and build into their own target directory
(`~/.cache/d2-web-server/target-static-<hash of the worktree>`). They need the Rust target
`x86_64-unknown-linux-musl`, a one-time `rustup target add x86_64-unknown-linux-musl`; without it
they print two lines saying so and exit with status 2, before building anything. The command is
`cargo build --release --bin d2-web-server --target x86_64-unknown-linux-musl`, with the profile of
`Cargo.toml` and no linker flags: the target links statically by default (`static-pie`, so address
randomisation is kept) with the start-up files and `libc.a` that come with the target itself
(`rustlib/x86_64-unknown-linux-musl/lib/self-contained`), driven by the C compiler that is already
installed. No musl C compiler is needed.

### The same server (measured)

Both executables from commit `3cc6beb`, one run of each suite:

| Check | default (`.bin/server`) | static (`.bin/server-static`) |
|---|---|---|
| `file` | `ELF 64-bit LSB pie executable, x86-64, dynamically linked, interpreter /lib64/ld-linux-x86-64.so.2, for GNU/Linux 6.1.0` | `ELF 64-bit LSB pie executable, x86-64, static-pie linked` |
| `ldd` | `linux-vdso.so.1`, `libgcc_s.so.1`, `libc.so.6`, `ld-linux-x86-64.so.2` | `statically linked` |
| `readelf -lW … \| grep -c INTERP`, `readelf -dW … \| grep -c NEEDED` | 1, 2 | 0, 0 |
| unit tests (`test`, `test-static`) | 201 + 24 passed, 4 ignored | 201 + 24 passed, 4 ignored |
| `test/e2e.py` (with `test/durability.py`) | 385 checks, `ALL PASSED` | 385 checks, `ALL PASSED` |
| `test/conns.py` (`LOOPS=1` and `LOOPS=4`) | 62 checks, all passed | 62 checks, all passed |

The unit tests of `src/sys.rs` call every hand-written C function (`epoll_*`, `accept4`,
`listen`, `eventfd`, `getrlimit`/`setrlimit`, `sigemptyset`/`sigaddset`, `pthread_sigmask`,
`signalfd`); built for musl they show that each declaration, structure and constant there matches
musl too, not only glibc: musl also packs `struct epoll_event` on x86-64 (12 bytes), its
`sigset_t` is also 128 bytes, `rlim_t` is 64 bits, and the flag values are the kernel's. The two
logs list the same checks in the same order. The only differences are timings, the memory each
`conns.py` run measured, and in the kill tests of `test/durability.py` how many registrations
had been acknowledged when the kill landed (one more than the threshold for the default build,
exactly the threshold for the static one in this run): when the kill arrives is a race in the
test, not a property of the build, and every check passed in both. `.bin/server-static --page` prints the same page as
`.bin/server --page`, byte for byte (50,205 B).

### Side by side (measured)

`python3 scripts/footprint.py report` and `python3 scripts/counters.py` on both executables of
commit `3cc6beb`. The report was taken once for the default build and six times for the static
one (the ranges are of those six runs); the counters once each.

| | default, glibc 2.44, dynamic | static, musl |
|---|---|---|
| `exe.file` | 732,832 B | 861,448 B (+128,616 B: musl and the unwinder move inside) |
| `exe.text` / `exe.rodata` / `exe.unwind` | 517,841 / 113,792 / 60,140 B | 625,196 / 129,804 / 63,560 B |
| `proc.threads` | 3 | 3 |
| `proc.rss` at start | 3,180 kB | 944 to 1,024 kB |
| `proc.rss_anon` | 396 kB | 208 to 216 kB |
| `proc.pss` (fair share) at start | 1,075 kB | 980 kB, about the same as its resident figure |
| `proc.vm_size` | 136,012 kB | 1,836 kB |
| `map.exe` | 652 kB | 744 to 828 kB |
| `map.libc` / `map.other_files` | 1,596 / 604 kB | 0 / 4 kB (the vdso) |
| `map.heap_main` / `map.heap_arenas` / reserved by arenas | 220 / 8 / 131,072 kB | 4 / 0 / 0 kB |
| `map.other_anon` | 72 kB | 160 kB (musl's allocator maps small anonymous regions) |
| `warm.proc.rss` after 1,024 requests | 3,180 kB | 984 kB |
| system calls per request, `state-304` and `page` | 6: `accept4` 2, `close`, `epoll_wait`, `recvfrom`, `sendto` | 6: the same, with `epoll_pwait` in place of `epoll_wait` |
| allocations per request, `state-304` and `page-200` | 0 and 0 | 0 and 0 |
| `rss_idle_kb` / `rss_anon_idle_kb` (counters, full races) | 3,320 / 488 kB | 1,040 / 316 kB |
| anonymous memory per open connection (1,000 idle) | 90 B | 94 B |
| per connection that sent half a request | 94 B | 143 B |
| file descriptors per open connection | 1.00 | 1.00 |
| bytes and packets on the wire | the same | the same |
| throughput | to be measured by the maintainer | to be measured by the maintainer |
| runs on | glibc 2.34 or newer | any x86-64 Linux |

Resident memory drops about three times, but the fair share barely moves: the 2.2 MB that
disappear were `libc.so.6`, the loader and `libgcc_s`, pages that every other process on the
machine shares, and the static executable is 92 to 176 kB more resident in their place. So the value of
this build is deployment and predictability, not memory. The classification of the report holds
as it is: there is no `map.libc` and no arena reservation, musl's allocator takes memory from
`[heap]` and from small anonymous mappings (`map.heap_main`, `map.other_anon`), and the resident
lines add up to `proc.rss` in every run. In a static executable every resident page is the
process's own, so `scripts/footprint-static.budget` also limits `proc.rss`, the one key the
default budget leaves out.

Differences between the two C libraries that matter here:

- **Allocator.** musl's allocator (mallocng) has no thread arenas: the 128 MB of reserved address
  space of the default build disappear, and memory is steadier. It serialises allocation between
  threads, so many threads allocating at once are slower. The hot requests make no allocation at
  all (the counters above, both builds), so that cost lands only on the requests that a helper
  thread answers. Connections that hold half a request cost 143 B of anonymous memory each
  instead of 94 B in this one run: the read buffers are the same, the allocator rounds and places
  them differently.
- **System calls.** musl implements `epoll_wait` with the `epoll_pwait` system call and no signal
  mask, which the kernel treats the same. That is the only difference `strace` showed per request.
- **Name resolution.** `ADDR` is an address and a port, which the standard library parses without
  a lookup. A host name there would be resolved by musl itself from `/etc/hosts` and
  `/etc/resolv.conf`, without the name service modules glibc would load. `TRUSTED_PROXY` takes
  addresses only (a name stops the server with exit code 2 on both builds).
- **Threads.** The standard library gives every thread the stack size it asks for (256 KB for the
  helpers and the loops after the first, `src/helpers.rs`, `src/main.rs`) on both C libraries, so
  stacks do not change (`map.stacks` 28 kB on both).
- **Copying.** musl's `memcpy` is plainer than glibc's, which picks a vector version for the
  processor at start. Prepared responses are sent from buffers built once, so the hot path copies
  little either way; the maintainer's throughput comparison will say whether it shows.

**Smallest and static at once.** The smallest build of the previous section rebuilds the standard
library with the nightly compiler. For the musl target that needs the nightly toolchain's own copy
of the target (`rustup target add x86_64-unknown-linux-musl --toolchain nightly`): the start-up
files and `libc.a` come with each toolchain's copy of the target, and the nightly toolchain on the
laptop has only `x86_64-unknown-linux-gnu`. Not installed and not tried, so its size is not
known.

## What is not worth doing, with the numbers

From the planning of this topic (#51). Numbers marked as estimates are not measured yet.

| Idea | What it would save | Why not |
|---|---|---|
| Smaller thread stacks | 0 kB resident; 31 MB of address space | Each worker of the thread pool of the time touched 8 kB of its 2 MiB (measured, unchanged after 3,200 requests). A panic that prints a backtrace needs far more stack than a request. Done since by `event-loop`: the helpers and the loops after the first have 256 KB stacks, and there are `LOOPS` + 2 threads instead of 17. |
| Limiting allocator arenas in code | up to 0.7 MB resident after load, 983 MB of address space | The call is glibc-only and does not exist in musl. The cause disappears with `event-loop` (fewer threads) and `http-core` (no per-request page copy). If needed before then, `MALLOC_ARENA_MAX=2` in the service environment does it with no code. |
| Packing `Registration` | about 25 kB in total | One registration is 136 B inline plus 240 B of heap for its six strings, 376 B (computed from the struct and a sample of 90). Times 105 that is 38.6 kB. |
| `opt-level = "s"` or `"z"` | 37,488 B or 45,784 B (measured, see "Compiler profile") | Slows the request path for 7 to 8% of the file. |
| `panic = "abort"` | 22,536 B (measured, see "Compiler profile") | One panic would stop everything. |
| An executable packer | file only | It unpacks into anonymous memory, so resident memory that the kernel could drop becomes memory it cannot. |
| Static glibc | nothing over musl | Its name resolution loads shared libraries at run time. |
| ASCII-only lower-casing | 13 KB of Unicode tables | The name comparison must handle Č, Ć, Š, Ž and Đ. |
| Packed or no relocations | 22 to 25 KB | Costs address randomisation or raises the glibc requirement to 2.36. |
| A custom allocator, `no_std`, own start-up code | tens of KB | Cannot be explained at the defence and loses `std::net`. |

## Memory per connection and capacity

The server process needs 3 to 4 MB, under 1% of a 1 GB machine. How many visitors fit is
therefore decided by what one open connection costs, in our process and in the kernel, by the
kernel's cap on all TCP buffers together, and by the open file limit. This section measures each
of them without root access and turns them into a capacity.

### The usual shortcut is wrong

Multiplying connections by the socket buffer sizes overstates the cost by more than ten times.
`tcp_rmem` (`4096 131072 33554432`) and `tcp_wmem` (`4096 16384 4194304`) are a minimum, a
starting value for automatic tuning and a maximum: limits, not allocations. A connection that holds
500 waiting bytes is charged about one page, not 131 KB (measured below).

### How it is measured

`./scripts/dev.sh footprint conn [N]` builds, then runs `scripts/footprint.py conn .bin/server N`
under the build lock, because for a few seconds it holds tens to hundreds of megabytes of kernel
memory. N is 10,000 unless given. It first raises its own soft limit on open files up to the hard
limit (no privilege needed, nothing outside this process and the server it starts changes) and
lowers N if the limit is still below `2N + 100`, saying so. Every socket and the server are closed
in `finally` blocks. Sockets are closed with `SO_LINGER` set to zero, which sends a reset instead
of the usual goodbye, so that no socket waits in `TIME_WAIT`: otherwise four rounds of 10,000
would exhaust the 28,232 local ports (`ip_local_port_range` is `32768 60999`).

| Key | Meaning |
|---|---|
| `kernel.tcp_rmem`, `kernel.tcp_wmem` | `/proc/sys/net/ipv4/tcp_rmem` and `tcp_wmem`: minimum, start and maximum of one buffer, bytes |
| `kernel.tcp_mem` | `/proc/sys/net/ipv4/tcp_mem`: low, pressure and maximum of all TCP buffers together, pages of 4,096 B |
| `limit.nofile` | soft limit on open files of the measuring process (and the server it starts) |
| `conn.kernel.idle` | the script listens on loopback, connects N clients and accepts each, so it holds both ends of N connections. Growth of `Slab` in `/proc/meminfo` divided by N. Three rounds; the median is printed, followed by all three |
| `conn.kernel.idle.unreclaim` | the same rounds, growth of `SUnreclaim` (the part of `Slab` the kernel cannot give back under pressure) |
| `conn.kernel.queued.<size>` | with N connections open, one message of `<size>` bytes is sent on each client and not read. Growth of `mem` on the `TCP:` line of `/proc/net/sockstat`, times 4,096, divided by N. Then drained, and the next size |
| `conn.server.idle` | `.bin/server` started as in the report; growth of its `RssAnon` per connection after N silent connections and one second, divided by the number still open, which the line also prints (`still open k of N`) |

The sizes are the answers and requests of this project: 74 B is a `304` answer, 500 B a browser
request, 2,800 B the state, 13,751 B the page compressed, 35,277 B the page as served today.

Loopback is not a network card. On loopback the receiver acknowledges at once, so the sender's
copy is released almost immediately and `conn.kernel.queued` is the receiving side's charge. A
real network card also accounts each packet somewhat differently (one buffer per segment of
about 1,448 B rather than one per 64 KB). The queued numbers are therefore good to a few kilobytes,
not to the byte.

### Measured (Linux 6.18.52, the development laptop with 15 GB)

Two consecutive runs with N = 10,000 (the acceptance criterion asks for both):

```
memory per connection, N = 10000, Linux 6.18.52-1-cachyos-lts
kernel.tcp_rmem            4096 131072 33554432 B   min, start, max of one receive buffer
kernel.tcp_wmem            4096 16384 4194304 B   min, start, max of one send buffer
kernel.tcp_mem             180753 241006 361506 pg  all TCP buffers: low, pressure, max
limit.nofile                 1048576     open files per process (hard limit 1048576)
conn.kernel.idle                6810 B   Slab growth per connection, both ends; rounds 7297, 6810, 6761
conn.kernel.idle.unreclaim      5405 B   SUnreclaim growth, same rounds 5750, 5405, 5362
conn.kernel.queued.74           4194 B   sockstat mem growth per connection, 74 B waiting unread
conn.kernel.queued.500          3670 B   sockstat mem growth per connection, 500 B waiting unread
conn.kernel.queued.2800         3985 B   sockstat mem growth per connection, 2800 B waiting unread
conn.kernel.queued.13751       16360 B   sockstat mem growth per connection, 13751 B waiting unread
conn.kernel.queued.35277       36776 B   sockstat mem growth per connection, 35277 B waiting unread
conn.server.idle                  23 B   RssAnon growth per silent connection, still open 10000 of 10000
```

```
conn.kernel.idle                6957 B   Slab growth per connection, both ends; rounds 6993, 6452, 6957
conn.kernel.idle.unreclaim      5420 B   SUnreclaim growth, same rounds 5420, 5030, 5466
conn.kernel.queued.74           3775 B   sockstat mem growth per connection, 74 B waiting unread
conn.kernel.queued.500          4089 B   sockstat mem growth per connection, 500 B waiting unread
conn.kernel.queued.2800         4089 B   sockstat mem growth per connection, 2800 B waiting unread
conn.kernel.queued.13751       16253 B   sockstat mem growth per connection, 13751 B waiting unread
conn.kernel.queued.35277       36874 B   sockstat mem growth per connection, 35277 B waiting unread
conn.server.idle                  23 B   RssAnon growth per silent connection, still open 10000 of 10000
```

The two `conn.kernel.idle` medians differ by 2%. The python part takes about 90 seconds with
N = 10,000 and about 20 seconds with N = 2,000. With N = 2,000 the idle number is unreliable
(one run gave 2,273 B): `Slab` grows in whole slab pages, and a small N mostly fills pages left
half empty by the round before. Use N = 10,000 for numbers that go into documents.

What the numbers say:

- **An idle connection costs about 3.4 KB of kernel memory per end** (6,957 B for both ends,
  measured; half of it, computed). That is the socket, its inode, the file and the directory entry.
  Almost all of it (5.4 of 7.0 KB) is unreclaimable.
- **Waiting bytes are charged in whole pages.** Anything up to 2,800 B costs about one page,
  4 KB; 13,751 B costs four pages, 16 KB; 35,277 B costs nine pages, 37 KB. Small values below
  4,096 (3,670 B) come from the kernel's per-CPU batching of this counter, which is why N is large.
- **A silent connection cost our server 23 B** (measured, history) while it waited in the queue of
  the thread pool this program had until #32: one `TcpStream` in the channel, and only 16 were
  being read. In the event loop every one of them is being read, and the same report gives 97 B
  (docs/EVENT_LOOP.md, "Before and after"): its slot of the connection table and its deadline.

### What one connection costs in our process today (computed from `src/event_loop.rs`, `src/conns.rs`)

| Piece | Bytes |
|---|---|
| Slot of the connection table, per connection, with its deadline (`src/conns.rs`) | 88 |
| Request line and headers | 0: slices of the loop's read buffer |
| Read buffer, one per loop, reused for every connection | 6,144 |
| Output buffer, one per loop, reused; prepared answers (the `304`, the state, the page) do not use it | 4,096, kept up to 16,384 |
| Buffer of a request that arrives in pieces, per such connection, only while it is read | up to 6,144 |

The read and output buffers belong to the loops, not to the connections: they are made once per
loop and reused, so serving more connections does not add to them. (In the thread pool this
program had until #32 they were made once per worker, 16 times, and a waiting connection cost 23 B
in the channel.) For the scenarios U = 4,096 B is assumed, the per-connection budget of
`event-loop`.

### The formula

```
per_connection = K + U + R + S

K  kernel structures of one established connection (socket, inode, file)       measured here
U  our memory for it (read buffer, connection record)                          today: computed above
R  kernel buffer for request bytes that arrived and were not read yet          measured here
S  kernel buffer for response bytes written and not acknowledged yet           measured here

connections_by_memory  = (RAM - operating system - server process) / per_connection
connections_by_buffers = tcp_mem[1] * 4096 / (R + S)       where the kernel starts to squeeze buffers
connections_by_files   = open file limit - about 20

capacity = the smallest of the three
```

A connection carries one request and is closed, so the number open at once is the arrival rate
times the lifetime of one connection, roughly three network round trips:

```
open_at_once = requests_per_second * lifetime        so   requests_per_second = capacity / lifetime
```

### Inputs for the reference machine (1 GB)

| Input | Value | Kind |
|---|---|---|
| K | 3,479 B: half of `conn.kernel.idle` 6,957 B, because the server holds one end | measured, halved |
| U | 4,096 B | assumption (`event-loop`) |
| R(500) | 4,089 B (`conn.kernel.queued.500`) | measured |
| S(74) | 3,775 B (`conn.kernel.queued.74`) | measured on the receiving side; the unacknowledged copy on the sender is charged the same way, estimate |
| S(35,277) | 36,874 B | as above |
| S(13,751) | 16,253 B | as above |
| Available memory | 750 MB = 750,000,000 B (RAM minus operating system minus server process) | estimate |
| `tcp_mem[1]` | 15,616 pages = 63,963,136 B (61 MiB). On the laptop it is 6.2% of RAM; the same share of 1 GB | estimate; `deployment` reads the real value |
| Open file limit | 1,024 for a service by default, so 1,004 connections | default; `deployment` decides |
| Lifetime of a connection | 0.2 s | assumption |

### Three scenarios

**1. A silent connection waiting for its timeout: K + U**

```
per_connection         = 3,479 + 4,096                    = 7,575 B
connections_by_memory  = 750,000,000 / 7,575              = 99,009
connections_by_buffers = no bytes waiting                  = no limit
connections_by_files   = 1,024 - 20                       = 1,004
capacity               = 1,004 (files); 99,009 with the file limit raised
requests per second    = 1,004 / 0.2 = 5,020;  99,009 / 0.2 = 495,045
```

A silent connection is not a request, and it lives until the timeout (3 s today), not 0.2 s:
1,004 / 3 = 334 new silent connections per second already fill the file limit.

**2. An "anything new?" exchange in progress: K + U + R(500) + S(74)**

```
per_connection         = 3,479 + 4,096 + 4,089 + 3,775    = 15,439 B
connections_by_memory  = 750,000,000 / 15,439             = 48,578
connections_by_buffers = 63,963,136 / (4,089 + 3,775)     = 8,134
connections_by_files   = 1,004
capacity               = 1,004 (files); 8,134 (buffers) with the file limit raised
requests per second    = 1,004 / 0.2 = 5,020;  8,134 / 0.2 = 40,670
```

**3. A first visit in progress: K + U + R(500) + S(page)**

The page as it is today, 35,277 B:

```
per_connection         = 3,479 + 4,096 + 4,089 + 36,874   = 48,538 B
connections_by_memory  = 750,000,000 / 48,538             = 15,452
connections_by_buffers = 63,963,136 / (4,089 + 36,874)    = 1,561
connections_by_files   = 1,004
capacity               = 1,004 (files); 1,561 (buffers) with the file limit raised
requests per second    = 1,004 / 0.2 = 5,020;  1,561 / 0.2 = 7,805
```

A compressed page, 13,751 B:

```
per_connection         = 3,479 + 4,096 + 4,089 + 16,253   = 27,917 B
connections_by_memory  = 750,000,000 / 27,917             = 26,865
connections_by_buffers = 63,963,136 / (4,089 + 16,253)    = 3,144
connections_by_files   = 1,004
capacity               = 1,004 (files); 3,144 (buffers) with the file limit raised
requests per second    = 1,004 / 0.2 = 5,020;  3,144 / 0.2 = 15,720
```

These are bytes turned into an upper bound, not a throughput measurement: CPU time per request is
not in the formula. Memory (`connections_by_memory`) is never the smallest of the three.

### Relation to `counters` (#115)

`./scripts/dev.sh counters` prints `anon_bytes_per_open_conn` and `anon_bytes_per_half_request`
from 1,000 connections, as one row of a table that CI compares against a budget. It is the same
kind of number as `conn.server.idle` here (growth of the server's anonymous memory per open
connection), taken with fewer connections so that it fits a quick check. This command is the
deeper measurement behind the capacity formula: it adds the kernel's side (K, R, S), the limits,
and the count of connections still open. Neither calls the other, and neither shares code with the other.

### Findings for other topics

- **The open file limit is the first cap.** At the default 1,024 it allows 1,004 connections, below
  every other limit in every scenario (`deployment`).
- **A client that sends data we never read pins kernel memory.** It can hold up to `tcp_rmem[1]`,
  131,072 B, per connection, 38 times K (`abuse-protection`, `event-loop`).
- **Compressing the page shrinks S for a first visit by 56%** (36,874 B to 16,253 B, measured),
  which doubles `connections_by_buffers` for first visits, from 1,561 to 3,144 (`http-core`).
- After `event-loop` lands, run this again: U then becomes a measured number.
