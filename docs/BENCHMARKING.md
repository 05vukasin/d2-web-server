# Benchmarking

`scripts/bench.py`, run as `./scripts/dev.sh bench ...`, produces the throughput, CPU and latency
numbers this project quotes: "how many requests per second, how many visitors, and how do you
know". Before it existed, two runs of the same test on this laptop differed by 40 %
(`docs/BASELINE.md`: about 117,000 and about 70,000 requests per second), so no change smaller than
that could be shown to help. The runner removes the causes it can and refuses to start while the
others are present:

- the server and the load generator run on **disjoint, pinned CPUs** instead of fighting for all 16;
- **preflight checks** refuse a meaningless setup: on battery, a busy or swapping machine, a CPU
  clock that is held down, operating-system limits that would be hit, rate limits switched on;
- every measurement is **repeated** (5 times by default) and printed with its **spread**;
- two builds or two settings are **compared alternately** (A B B A ...) in one session, so that
  slow drift hits both;
- every printed number says **how it was obtained**.

## Who runs it, and when

Rule 4 of `CLAUDE.md`: only the maintainer benchmarks, one session at a time. Numbers taken while
other work runs on the same laptop are meaningless. The real session happens **once, at the end of
the project**, on the owner's signal, with the laptop on mains power and nothing else running.

Everyone else (implementers, CI) uses only:

- `python3 scripts/bench.py selftest`: checks the parts that decide (CPU plan, preflight against
  faked `/sys` and `/proc`, statistics, comparison order, the log), starts nothing; CI runs it;
- `--smoke`: one repetition of 0.5 s warm-up and 1 s of load, no preflight, **nothing written to the
  log**. It shows that the runner works. Its numbers are not results and must not be quoted in a
  pull request, the log or any document; the output says so on every line that carries them.

The runner holds the machine-wide lock of `scripts/dev.sh` for the whole session (`build` first
takes and releases it by itself), so no build or headless browser can start in the middle of a
measurement. A second `./scripts/dev.sh build` started during a session waits until it ends.

## Commands

```
./scripts/dev.sh bench list
./scripts/dev.sh bench preflight SCENARIO
./scripts/dev.sh bench run SCENARIO [--reps N] [--force] [--smoke] [--machine NAME]
./scripts/dev.sh bench suite [--reps N] [--force]
./scripts/dev.sh bench compare SCENARIO [--base PATH] [--reps N] [--force] [--smoke]
                               [--a-env KEY=VALUE]... [--b-env KEY=VALUE]...
./scripts/dev.sh bench report [SCENARIO]
```

- `preflight` runs only the checks and prints them (exit status 3 if one refuses). It sends no load.
- `run` and `suite` refuse with exit status 3 and the list of reasons when a check fails, unless
  `--force` is given; a forced session is logged with `quiet=0`.
- `compare` runs A = `--base` (default `.bin/server`) and B = `.bin/server`. `--a-env` and `--b-env`
  set environment variables of the server for one side, so two **settings** can be compared with
  the same binary, e.g. `--a-env LIMITS=on --b-env LIMITS=off`.
- `report` prints a Markdown table from `docs/bench/log.txt`: one row per (commit, scenario), from
  the most recent session that has it.
- `--machine` names the machine in the log (default `laptop`). No host name and no user name are
  ever written: the repository is public.

## The final session, step by step

1. **Before the session.**
   - Stop every other coding agent and every build; check that `pgrep -a cargo` prints nothing.
   - Close the browser and heavy applications (IDE indexers, chat clients, video).
   - Stop containers: `docker ps -q | xargs -r docker stop`.
   - Plug in the charger and leave it in.
   - Wait at least one minute after the last heavy work, so that the load average falls, and two
     minutes after the last load test, so that the connection-tracking table empties.
2. `./scripts/dev.sh build`, then `./scripts/dev.sh bench preflight cost-poll`. Every `refuse` line
   says what is wrong. Lines `may run` print a command the owner **may** choose to run and the
   command that **undoes** it (governor, firmware power profile, frequency cap, optional boost off,
   optional connection tracking off on loopback). The runner never runs them itself. Run the undo
   lines after the session.
3. When `preflight` refuses nothing: `./scripts/dev.sh bench suite`. It takes about 7 minutes
   (5 scenarios x 5 repetitions x 12 to 23 s, plus start-up). Leave the laptop alone: no typing, no
   mouse, screen may stay on.
4. If a summary line is followed by `NOISY: repeat this session`, find out what disturbed it
   (`preflight` again) and run the suite again. A noisy session stays in the log, marked `noisy=1`.
5. The noise floor: `./scripts/dev.sh bench compare cost-poll --base .bin/server` (the A/A test,
   below). Write its spread into the section "Noise floor" at the end of this page.
6. `./scripts/dev.sh bench run register-ok` and, for scaling over cores,
   `./scripts/dev.sh bench run peak-poll-3cpu`.
7. `./scripts/dev.sh bench report` and paste the table into the section "Throughput and latency" of
   `docs/BASELINE.md`; commit `docs/bench/log.txt` together with it.
8. Run the undo lines printed in step 2.

## CPU plan

The runner reads `/sys/devices/system/cpu/cpu*/topology/thread_siblings_list` and groups the
logical CPUs into physical cores, sorted by their lowest CPU number. With `n` cores (at least 4):

- core 0 is left to the operating system and the desktop;
- the server gets the **first logical CPU of core 1**; its sibling is left idle. Two logical CPUs
  of one core share its execution units and caches, so a busy sibling would take a varying part of
  the server's core. For `peak-poll-3cpu` the server gets the first logical CPU of cores 1, 2, 3;
- the generator gets every logical CPU of the last `n / 2` cores.

On the laptop (Ryzen 7 7735U, 8 cores, CPUs 2k and 2k+1 share a core) that is: server on CPU 2
(CPU 3 idle), generator on CPUs 8-15; for three server CPUs: 2, 4, 6. Both programs are started
through `taskset -c`. The plan is printed before the first repetition and written to the log.

The server is started with `LOOPS` equal to its number of CPUs (one event loop on one CPU, like the
1 vCPU reference machine) and `LIMITS=off` (from `harness.SERVER_ENV`). It therefore has one loop
thread per CPU plus its two helper threads; `srv_threads` shows the count.

## Scenarios

Every repetition starts a fresh server on a free port with its own data folder. The data folder is
on the real disk (`~/.cache/d2-web-server/bench/`), not in `/tmp`, which is often memory (tmpfs)
where `fsync` costs nothing; its filesystem is logged as `data_fs`. It is removed after the
repetition. In the scenarios marked filled, all three races are full (journal prepared once with
`harness.full_journal`).

| Scenario | Load | Answers the question |
|---|---|---|
| `cost-poll` | open loop, 5,000 req/s, `state-304`, 3 s warm-up + 20 s | CPU time and latency of one "anything new?" at moderate load |
| `cost-page` | open loop, 2,000 req/s, `page`, 3 + 20 s | the same for the page |
| `cost-mix` | open loop, 5,000 req/s, `mix`, 3 + 20 s | the same for the assumed traffic mix |
| `peak-poll` | closed loop, 64 connections, `state-304`, 2 + 10 s | the most requests one CPU can finish |
| `peak-page` | closed loop, 64 connections, `page`, 2 + 10 s | the same for the page |
| `peak-mix` | closed loop, 64 connections, `mix`, 2 + 10 s | the same for the mix |
| `peak-register-full` | closed loop, 64 connections, `register-full`, 2 + 10 s | cost of a refused registration, the common case when registration opens |
| `peak-poll-3cpu` | as `peak-poll`, server on three CPUs | scaling over cores |
| `register-ok` | Python, one client: 30 times register then cancel, on an empty state | time of an accepted change, dominated by `fsync` |

`suite` runs `cost-poll`, `cost-page`, `peak-poll`, `peak-page`, `peak-mix`.

The page polls with `GET /s/<N>` (a 60-byte `204`) since the state is inside the page; the load
generator has no request for it yet. `state-304` (`GET /api/state` with the current ETag, a 60-byte
`304`) is the nearest request it has and stands in for "anything new?".

### Cost versus peak

The **cost** scenarios are the primary instrument. At a fixed rate well below saturation the server
does the same work in every run, so *CPU time per request* (`srv_cpu_us`) is far more stable than
"how many requests fit into a second". A cost result is valid only with `bottleneck=none`.

The **peak** scenarios give the headline number: the most requests one CPU can finish. They depend
on everything at once (the server, the generator, the kernel, the clock) and are expected to be
noisier. A peak result is valid only with `bottleneck=server`: if the server's CPU was not full,
something else limited the run and the number describes that.

## Preflight: what each check protects against

The checks read only what an unprivileged user can read and change nothing. A value that cannot be
read is printed as `unknown` and refuses nothing; the list says what was not checked.

| Check | Source | Refuses when | Protects against |
|---|---|---|---|
| power | `/sys/class/power_supply/*/online` of entries of type `Mains` | a mains entry exists and reads 0 | firmware lowers the power limit on battery: a lower and less steady clock |
| governor | `cpufreq/scaling_governor` of the server's CPUs | not `performance` | a governor that lowers the clock when it thinks the CPU is idle; with one request every 200 microseconds it often is |
| energy preference | `cpufreq/energy_performance_preference` | present and not `performance` | the same, decided by the CPU's own firmware (`amd-pstate-epp`) |
| frequency cap | `scaling_max_freq` against `cpuinfo_max_freq` | the cap is below the maximum | a clock held down by a setting left behind |
| firmware profile | `/sys/firmware/acpi/platform_profile` | `low-power`, `quiet` or `cool` | the laptop firmware capping the package power |
| boost | `cpufreq/boost` | never (a note) | with boost on, the clock depends on temperature; numbers of one session compare, numbers of different days less so |
| idle CPUs | two readings of `/proc/stat` one second apart | any planned CPU (server, its sibling, generator) is more than 5 % busy | another program sharing the CPUs the measurement relies on |
| swapping | `pswpin` + `pswpout` of `/proc/vmstat` over the same second | more than 256 pages moved | page faults that wait for the disk, charged to whatever runs |
| load | `/proc/loadavg` | 1-minute average above 2.0 | a busy machine in general, also on CPUs outside the plan |
| memory | `MemAvailable` in `/proc/meminfo` | below 1 GB | swapping during the run |
| os limits | `loadgen limits --conns <threads or workers> --rate <rate>` | it reports a `fail` | a run that measures the kernel's limits instead of the server (`docs/OS_LIMITS.md`) |
| rate limits | `LIMITS` in `harness.SERVER_ENV` | not `off` | the generator is one address; with the limits on it measures the `429` |
| connection tracking | `nf_conntrack_count` and `nf_conntrack_max` | more than half the table is in use | a full table drops new connections: one-second SYN retransmissions that look like a slow server |

Not checked, and said so in the output: thermal throttling (no unprivileged counter on this CPU),
and a program that starts after the checks. Both show up afterwards in the spread and in the
`bottleneck` field.

Connection tracking is also printed as a note whenever it is active on loopback: every connection
then costs a table entry for up to 120 s. The `may run` line offers the `nft` rule of
`docs/OS_LIMITS.md` that exempts loopback, and its undo.

## Reading a result line

Each repetition prints one `bench` line (and writes it to the log):

```
bench date=... commit=... scenario=cost-poll rep=1 reps=5 server=.bin/server loops=1 data_fs=btrfs
      mode=open request=state-304 ... p50_us=... p99_us=... ... os_limited=0
      failed=0 srv_cpu_user_us=... srv_cpu_sys_us=... srv_cpu_us=... srv_util=... gen_util=...
      srv_ctxsw=... srv_rss_kb=... srv_threads=... bottleneck=none
```

(One line in reality; the format, not a measurement.) The middle is the load generator's result
line without its first word (`docs/LOADGEN.md`); its `scenario` field is renamed `request`, because
the bench line has its own `scenario`. The runner adds:

| Field | Definition |
|---|---|
| `srv_cpu_user_us`, `srv_cpu_sys_us`, `srv_cpu_us` | server CPU time (user, system, both) in microseconds from just before the generator started to just after it exited, divided by `issued` (every exchange, warm-up and priming included). From `utime` and `stime` of `/proc/PID/stat`, which cover every thread, also threads that ended; in clock ticks (`os.sysconf("SC_CLK_TCK")`, 10 ms on Linux). A 23-second cost run uses hundreds of ticks, so the resolution is better than 0.5 % |
| `srv_util` | server CPU time divided by (wall time of the generator's life x number of server CPUs) |
| `gen_util` | the same for the generator: its CPU time from `wait4`, over its CPUs |
| `srv_ctxsw` | voluntary plus involuntary context switches of all server threads (`/proc/PID/task/*/status`) per issued exchange |
| `srv_rss_kb`, `srv_threads` | resident memory and thread count of the server at the end of the run |
| `bottleneck` | `os` if `os_limited=1`; else `server` if `srv_util` is at least 0.95; else `generator` if `gen_util` is at least 0.85 or `late` exceeds 1 % of `requests`; else `none` |
| `failed` | 1 when the generator exited with a failure. The repetition is kept, never dropped, and left out of the summary |

`register-ok` has no generator line; it reports `count`, `issued`, `ok`, and the median and the
maximum in milliseconds of each `POST`: `register_ms`, `register_max_ms`, `cancel_ms`,
`cancel_max_ms`, measured in Python around one `http.client` exchange (connect to close).

A `bench` line whose result is not valid for its kind (see Cost versus peak) is printed with a
`WARNING` and logged as it is.

## Median and spread

After the last repetition the runner prints, for the scenario's key metrics, the **median**, the
**minimum and maximum**, and the **spread** = (max - min) / median:

```
cost-poll  <commit>  5 reps   srv_cpu_us <median> [<min> .. <max>] spread <s> %   p50_us ...   p99_us ...
```

| Kind | Key metrics (the first decides) |
|---|---|
| cost | `srv_cpu_us`, `p50_us`, `p99_us` |
| peak | `rps`, `p99_us`, `srv_util` |
| change | `register_ms`, `cancel_ms`, `register_max_ms` |

The median, because one disturbed repetition must not move the result; the full range rather than
a standard deviation, because five values are too few for one and the range can be explained in a
sentence. If the spread of the first key metric is above 10 %, the runner prints
`NOISY: repeat this session` and logs `noisy=1`. Under every summary it prints how each metric was
obtained.

## Comparison: when is a difference real

`compare` runs the two sides alternately in one session, in the order A B B A A B B A A B (for
`--reps 5`), so that slow drift such as the laptop warming up hits both equally. For the first key
metric:

- **separated** means every value of B is below every value of A, or every value above.
- If the two sides were in fact equal, each of the 252 ways of choosing which five of the ten
  results belong to B would be equally likely, and only 2 of them are separated. A separated result
  therefore happens by chance less than once in a hundred sessions: **2 / 252 = 0.8 %**.
- Verdict: `better` or `worse` when separated (lower is better for CPU time and latency, higher for
  requests per second), with the change of the medians in percent; otherwise
  `no measurable difference`, with both ranges. With fewer repetitions the chance is larger
  (2 against 2: 2 / 6 = 33 %), and a separated result is reported as `too few repetitions` instead
  of a verdict.

```
compare cost-poll  A=<base>  B=.bin/server
A srv_cpu_us <median> [<min> .. <max>]
B srv_cpu_us <median> [<min> .. <max>]
verdict: better, -<x> % (separated, 5 against 5; by chance 0.8 % of the time)
```

Comparisons are not written to the log; the verdict block is what goes into a pull request. Numbers
from different sessions (different days, different commits in the log) show history; they must not
be used to decide whether a change helped.

### The A/A test

`compare cost-poll --base .bin/server` compares a binary with itself. Its verdict should be
`no measurable difference`, and the spread it shows is the **noise floor** of this machine: a
change smaller than it cannot be shown by this method, however many sessions are run.

## What the numbers show, and what they do not

They show how two versions of the server, or two settings, compare under identical conditions on
this laptop, and the CPU time one request costs here. They do **not** show the capacity of the
reference machine or what a visitor over the Internet experiences:

- **Loopback is not a network.** On loopback the kernel's receive processing for a packet runs on
  the CPU of the **sender**: part of the server's network cost is paid on the generator's CPUs and
  part of the generator's on the server's. There is no wire, no latency, no packet loss and no
  network card. The capacity of the reference machine is measured on that machine, with the
  generator elsewhere (topic `deployment`).
- **The load generator shares the machine.** It runs on other physical cores, but it shares the
  memory bus, the last-level cache, the kernel and the power budget with the server. `gen_util`
  and `bottleneck` show when it was the limit.
- **CPU time depends on the clock.** The laptop boosts, and its clock depends on temperature.
  Compare only within one session.
- **Connection tracking on loopback** (`docs/OS_LIMITS.md`): every connection creates a tracking
  entry that a server without such firewall rules does not pay. Its effect is unknown until
  measured; the `may run` line of the preflight switches it off for one session.

## The log

`docs/bench/log.txt` is append-only and committed by the maintainer. A session writes one comment
line, then one `bench` line per repetition, and a `# noisy=1 ...` line after a noisy scenario:

```
# <UTC time> commit=<short> dirty=0 machine=laptop kernel=<release> cpu="AMD Ryzen 7 7735U" srv_cpus=2 gen_cpus=8-15 governor=performance boost=1 profile=performance mains=1 load1=<x> quiet=1 conntrack=1
```

`commit` and `dirty` come from `git rev-parse --short HEAD` and `git status --porcelain` (the log
itself is not counted). A dirty tree is allowed and logged. A smoke run never writes to the log.

## Noise floor

Measured in the session of 2026-12-23 (commit 03be348, the laptop on mains in the `performance`
profile, the clock held at 2.7 GHz by the firmware, run with `--force` for that reason):
`bench compare cost-poll --base .bin/server`, the same executable on both sides, ten interleaved
runs. A: `srv_cpu_us` 30.09 [29.65 .. 30.87]. B: 30.17 [29.65 .. 31.30]. Verdict of the runner: no
measurable difference. The ranges are about 4 % wide, so a change smaller than that cannot be shown
by one such comparison. The session's results are in [RESULTS.md](RESULTS.md).
