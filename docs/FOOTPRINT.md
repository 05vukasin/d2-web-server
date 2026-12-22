# Footprint: what the executable and the running server are made of

`docs/BASELINE.md` gives three totals: the size of the executable and the resident memory at start
and after load. Totals do not say what is worth shrinking. This report breaks them down, with one
command, so that every claim about memory in this project is a number anyone can reproduce.

## How to run it

```
./scripts/dev.sh footprint           # build, then report on .bin/server
./scripts/dev.sh footprint symbols   # build an unstripped copy, then group its symbols
```

`footprint` (also `footprint report`) runs `scripts/footprint.py report .bin/server` under the
build lock. It reads the ELF section table of the executable itself (no external tool), starts the
server on a free port with a temporary data folder holding a copy of `data/citizens.csv`, reads
`/proc`, sends a fixed amount of work, reads `/proc` again, then stops the server and removes the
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
| `map.stacks` | `[stack]` and the worker stacks (anonymous, writable, at least 1 MiB) |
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

One run, 17 threads (main, 16 workers):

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

## What is not worth doing, with the numbers

From the planning of this topic (#51). Numbers marked as estimates are not measured yet.

| Idea | What it would save | Why not |
|---|---|---|
| Smaller thread stacks | 0 kB resident; 31 MB of address space | Each worker touches 8 kB of its 2 MiB (measured, unchanged after 3,200 requests). A panic that prints a backtrace needs far more stack than a request. `event-loop` reduces the threads anyway. |
| Limiting allocator arenas in code | up to 0.7 MB resident after load, 983 MB of address space | The call is glibc-only and does not exist in musl. The cause disappears with `event-loop` (fewer threads) and `http-core` (no per-request page copy). If needed before then, `MALLOC_ARENA_MAX=2` in the service environment does it with no code. |
| Packing `Registration` | about 25 kB in total | One registration is 136 B inline plus 240 B of heap for its six strings, 376 B (computed from the struct and a sample of 90). Times 105 that is 38.6 kB. |
| `opt-level = "s"` or `"z"` | 15 to 25 KB (estimate; measured in the matrix) | Slows the request path for 3% of the file. |
| `panic = "abort"` | 15 to 35 KB (estimate; measured in the matrix) | One panic would stop everything. |
| Removing the backtrace symbolizer | 171 KB | Needs a nightly compiler and a rebuilt standard library; breaks "a plain Rust installation builds it". |
| An executable packer | file only | It unpacks into anonymous memory, so resident memory that the kernel could drop becomes memory it cannot. |
| Static glibc | nothing over musl | Its name resolution loads shared libraries at run time. |
| ASCII-only lower-casing | 13 KB of Unicode tables | The name comparison must handle Č, Ć, Š, Ž and Đ. |
| Packed or no relocations | 22 to 25 KB | Costs address randomisation or raises the glibc requirement to 2.36. |
| A custom allocator, `no_std`, own start-up code | tens of KB | Cannot be explained at the defence and loses `std::net`. |
