# Results

What this server does, measured. One quiet session on 2026-12-23, commit `03be348`, every number
with the command that printed it. The method is in [BENCHMARKING.md](BENCHMARKING.md), the raw
lines are in [bench/log.txt](bench/log.txt).

## At a glance

| | |
|---|---|
| **Requests per second, one CPU core** | **39,255** |
| **Requests per second, three cores** | **86,606** |
| **Requests per second, a 1 vCPU / 1 GB virtual machine** | **8,928** |
| **Failed requests in every run of the session** | **0** |
| Server CPU time per request | 30 µs, of which about 2 µs is our own code |
| Typical answer at moderate load | 71 µs on the laptop, 139 µs in the virtual machine |
| One accepted registration, written and synced to disk | 2.03 ms |
| Memory of the server process | about 1 MB resident (static build) |
| Executable | 732,832 B; smallest build 256,256 B |
| First visit | 1 request, a 20,168 B answer |
| "Anything new?" | 60 B, no allocation, 6 system calls |

```
requests per second

one core, loopback      ██████████████████                         39,255
three cores, loopback   ████████████████████████████████████████   86,606
1 vCPU / 1 GB machine   ████                                        8,928
```

## The machines

### The laptop (server and load generator on separate cores)

| | |
|---|---|
| CPU | AMD Ryzen 7 7735U, 8 cores, 16 threads, 16 MiB L3 |
| Memory | 14 GiB |
| Disk | Micron 2400 NVMe, btrfs |
| System | Linux 6.18 (CachyOS), rustc 1.100.1 |
| Power | on mains, firmware profile `performance`, governor `performance` |
| Clock | **held at 2.7 GHz** by the firmware for the whole session (the CPU's base frequency; its maximum is 4.8 GHz). Numbers at full frequency would be higher. |
| Server | one event loop, pinned to CPU 2 (its sibling 3 left idle); CPUs 2, 4, 6 for the three-core run |
| Load generator | pinned to CPUs 8 to 15, 64 connections, a new TCP connection for every request |
| Network | loopback, exempted from connection tracking for the session |

### The reference machine (a small server, the way it would be rented)

| | |
|---|---|
| Virtual CPUs | **1**, pinned to one thread of the laptop (CPU 14) |
| Memory | **1 GiB** (the guest sees 967 MB) |
| Disk | 4 GiB |
| System | Debian 13, kernel 6.12, QEMU 11.1 with KVM |
| Network | a virtual Ethernet link (virtio, a tap device); the load comes from the laptop over it |
| Server | the statically linked build (861,448 B), one event loop, started by systemd |

## Throughput

Five repetitions each; median, then the range. "Spread" is (max - min) / median.

| What | Median | Range | Spread |
|---|---:|---|---:|
| "Anything new?" (`state-304`), one core | **39,255 /s** | 39,143 .. 39,402 | 0.7 % |
| The whole page, one core | 37,715 /s | 37,563 .. 37,862 | 0.8 % |
| The assumed mix of traffic, one core | 38,607 /s | 38,502 .. 38,694 | 0.5 % |
| "Anything new?", three cores | **86,606 /s** | 85,629 .. 86,924 | 1.5 % |
| Slowest 1 % of answers at the peak, one core | 1.76 ms | 1.76 .. 1.79 | 1.8 % |

Three cores give 2.2 times one core, not 3 times.

The runner marks every peak row `bottleneck=none`: the server's threads used 61 % of their core
and the generator 23 % of its cores, so neither was full by the process accounting. Part of the
network work of the kernel is charged to no process on this kernel
([PROFILING.md](PROFILING.md)), which is the likely reason, but it was not shown here. Read the
peak numbers as "at least this much".

## Cost and latency at moderate load

An open loop at a fixed rate, so that latency is not queueing behind the generator's own
connections.

| What | Median | Range | Spread |
|---|---:|---|---:|
| Server CPU per "anything new?" at 5,000 /s | 30.0 µs | 29.65 .. 30.61 | 3.2 % |
| Server CPU per page at 2,000 /s | 31.1 µs | 30.87 .. 32.17 | 4.2 % |
| Typical answer (p50), both | 71 µs | 69 .. 81 | |
| Slowest 1 % (p99), "anything new?" | 101 µs | 87 .. 121 | |
| Slowest 1 % (p99), page | 135 µs | 87 .. 139 | |
| One registration, on disk before the answer | 2.03 ms | 2.01 .. 2.06 | 2.5 % |
| One cancellation | 1.99 ms | 1.98 .. 2.05 | 3.5 % |

At the peak the server spends about 16 µs of CPU per request instead of 30: under pressure one
wake-up accepts several connections.

**Noise floor.** The same executable measured against itself, ten interleaved runs: 30.09 µs
[29.65 .. 30.87] against 30.17 µs [29.65 .. 31.30]. No measurable difference, as it should be; a
change smaller than about 4 % cannot be shown by this session's method.

## The 1 vCPU / 1 GB machine

`deploy/load.sh`, 64 connections as fast as they go, from the laptop's other cores.

| What | Result |
|---|---:|
| "Anything new?", three runs | 8,939 /s, 8,908 /s, 8,928 /s |
| The whole page | 9,040 /s |
| Typical answer at 4,000 /s | 139 µs |
| Slowest 1 % at 4,000 /s | 203 µs |
| Requests answered correctly | 722,129 of 722,129 |
| Connections the guest's kernel turned away | 0 of 754,374 accepted since it started |
| Server process after all of it | 948 kB resident, 224 kB of its own data, 3 threads |

The same server that answers 39,000 requests a second on one core over loopback answers 8,900 in
the virtual machine. The server's code did not get slower: in an earlier run the guest's one CPU
was fully busy with 5 % in user space and 93 % in its kernel. A virtual network card, and a guest
kernel that opens and closes a TCP connection for every request, are the cost. That is what a
small rented server looks like, which is why it is the reference.

## How close is that to what the machine can do?

A program that only accepts a connection, sends 60 fixed bytes and closes (`src/bin/floor.rs`)
costs one core 28.0 to 28.5 µs per request. This server costs 29.5 to 31.5 µs. It runs at
**90 to 95 % of the floor**; all the code this project wrote is about 2 µs of each request
([PROFILING.md](PROFILING.md)).

Two measurements say the same from other sides:

- Moving from a pool of 16 threads (10 system calls per request) to event loops (6) did not change
  the throughput of one core. The kernel's work for a TCP connection is nearly all of the cost.
- io_uring could remove at most 1.8 to 3.1 µs of the 30 µs, 7 to 12 % ([EVENT_LOOP.md](EVENT_LOOP.md)).
  It was measured and not built.

So the remaining lever is not in this program. It is the decision to answer one request per
connection, which buys a server with no per-client state and almost no memory.

## What one visitor costs

Measured with a real browser through a proxy that weighs every request
([STATE-PROTOCOL.md](STATE-PROTOCOL.md), "Measured: what one visitor costs"). Bytes are both
directions together.

| Situation | At the start of the project | Now |
|---|---|---|
| First visit, every place taken | 3 requests, 39,817 B | **1 request, 20,743 B** |
| An hour of a tab nobody touches | 240 requests, 145,200 B | **15 requests, 7,755 B** |
| An hour of a tab in use | 240 requests, 145,200 B | 226 requests, 116,842 B |
| A two-minute visit | 11 requests, 44,657 B | **4 requests, 22,294 B** |
| One registration | 3 requests | **1 request, 1,796 B** |
| An hour after registration has closed | 240 requests, 145,200 B | **0** |

Arithmetic, not a measurement: an idle tab asks 15 times an hour, so the 8,928 requests a second
of the reference machine are the questions of about two million open idle tabs, counting CPU only.
New visitors are a different matter: each first visit is 20 KB, and a 100 Mbit/s link carries about
560 of them a second ([COST_MODEL.md](COST_MODEL.md)). The link runs out long before the CPU.

## Size and memory

| | At the start | Now |
|---|---:|---:|
| Executable, default build | 819,392 B | 732,832 B |
| Executable, smallest build (`./scripts/dev.sh build-small`) | | **256,256 B** |
| Executable, static build (`./scripts/dev.sh build-static`) | | 861,448 B |
| Threads | 17 | 3 with one loop (loops + 2) |
| Server's own memory after start | about 400 kB | about 400 kB (224 kB in the static build) |
| Connections handled at the same moment | 16 | 16,384, about 90 B each |
| Citizens database, 8.1 million people | 40.6 MB | 24.8 MB (24.5 bits each; the bound is 20.1) |
| Elements in the page | 3,382 | 362 |

The executable is larger than at its smallest (574 KB, before accounts): accounts, VIP places,
editing, the event loops, rate limits and the page's own growth were added since.

## Before and now

| | At the start | Now |
|---|---|---|
| System calls per request | 10 (measured on the thread pool; the first estimate was 7) | 6 |
| Allocations per hot request | about 33 | 0 |
| "Anything new?" answer | 74 B | 60 B |
| A registration behind 32 silent clients | waits 5.8 s | 0.001 s |
| A cut in the journal mid-record | the server would not start, or lost an acknowledged registration | repaired; 0 lost in every test |
| Spread between two runs of the same benchmark | about 40 % | under 2 % |
| Unit tests | 13 | 225 |
| End-to-end checks | 49 | 385, plus 62 for connections and a live browser comparison |

## What these numbers do not show

- **Loopback is not a network.** No packet left the laptop; there is no loss, no delay and no
  real client. The virtual machine adds a virtual link, which is still not the Internet.
- **The load generator shares the machine.** It ran on other cores, but on the same memory bus and
  the same caches.
- **The clock was held at 2.7 GHz.** The session is consistent with itself; another day at another
  frequency will give other numbers.
- **The virtual machine's runs are single runs of 20 s**, not the pinned, repeated procedure of the
  laptop's numbers. Their three repetitions agree within 0.4 %.
- **Registrations are limited by the disk**, about 450 to 470 a second on this NVMe
  ([DURABILITY.md](DURABILITY.md)), and by design by the rate limits; the throughput above is
  for reading.
- **No public load test was run.** Through the tunnel the site was only opened and used by hand.

## Run it again

```
# the laptop: checks first, then about 7 minutes
./scripts/dev.sh build
./scripts/dev.sh bench preflight cost-poll      # says what is wrong and prints the commands to fix it
./scripts/dev.sh bench suite
./scripts/dev.sh bench compare cost-poll --base .bin/server    # the noise floor
./scripts/dev.sh bench run register-ok
./scripts/dev.sh bench run peak-poll-3cpu
./scripts/dev.sh bench report

# the virtual machine
./scripts/dev.sh build-static
deploy/vm.sh net-up && deploy/vm.sh fetch && deploy/vm.sh create    # once
deploy/vm.sh start && deploy/vm.sh wait
deploy/deploy.sh
deploy/mode.sh load
deploy/btop.sh guest            # in another terminal: watch the machine
deploy/load.sh 20               # as fast as it goes, 20 s
deploy/load.sh 20 state-304 4000
deploy/mode.sh default
```

This session ran the laptop's commands with `--force`, because two checks refused: the frequency
cap the firmware would not lift, and a few percent of activity on otherwise idle CPUs (the
terminal this was run from).
