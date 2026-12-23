# Deployment

## The reference machine

Every number in `docs/BASELINE.md` was taken on the laptop's loopback interface, with 16 logical
CPUs and the load generator competing with the server for them. The reference machine is a
fixed, repeatable stand-in for a cheap cloud server: a KVM virtual machine with **one vCPU and
1 GB of memory**, running Debian 13, connected to the laptop by a real (virtual) Ethernet link.

What it is not:

- **Not as slow as a cloud vCPU.** Its vCPU is one full core of the laptop's Ryzen 7 7735U. One core
  of this laptop is probably 1.5 to 2.5 times faster than a vCPU of a cheap cloud server (an
  estimate, not a measurement). Throughput on the reference machine is therefore an upper bound
  for such a server; memory use and bytes on the wire carry over unchanged.
- **Not on the Internet.** It has no gateway and no DNS. Only the laptop talks to it.

Everything is driven by one script, `deploy/vm.sh`. It installs nothing on the laptop and prints
every command before running it, so every QEMU option can be read and explained.
`D2_DRY_RUN=1 deploy/vm.sh <subcommand>` prints the commands without running any of them.

## Decisions

| Topic | Decision | Reason |
|---|---|---|
| Hypervisor | plain `qemu-system-x86_64` with KVM, driven by the script | libvirt is not installed and would add a daemon and XML; one visible command line can be explained at the defence |
| Guest | Debian 13 "genericcloud" amd64, pinned build `20261217-2695` | systemd and glibc, as on a typical cheap cloud server; has cloud-init and virtio drivers; the server is deployed as the statically linked `.bin/server-static` (musl inside), so it does not depend on the guest's glibc at all (the default `.bin/server` needs `GLIBC_2.34` or newer) |
| Image format | the raw disk from `debian-13-genericcloud-amd64-<build>.tar.xz` (218 MB download, 3.0 GB sparse) | needs no `qemu-img`; a raw file is the simplest thing to explain |
| Disk size | 4 GiB (`truncate -s 4G`), the guest grows its root partition on first boot | the system uses about 1.1 GB (estimate), the citizens file 40.6 MB |
| First-boot setup | cloud-init, NoCloud data source, seed on a vfat image labelled `CIDATA` built with `mkfs.vfat` and `mcopy` | no root, no ISO tools ([NoCloud](https://docs.cloud-init.io/en/latest/reference/datasources/nocloud.html)) |
| Network | one tap device `d2tap0`, laptop `10.77.0.1/24`, guest `10.77.0.2/24`, static, vhost-net | a real interface Wireshark can capture (below) |
| Guest Internet access | none | nothing in the guest needs it; a guest that cannot open connections cannot reach the laptop or the home network if it is ever compromised while public |
| CPU placement | the vCPU thread is pinned to logical CPU 14; QEMU's other threads to 12 and 13; CPU 15 (the sibling of 14) stays free | one full physical core for the guest, repeatable from run to run; load generators use CPUs 0 to 11 |

**Why a tap device and not QEMU's user-mode networking.** With user-mode networking QEMU itself
terminates TCP: a capture on the laptop would show connections to a forwarded port on
`127.0.0.1`, not the guest's packets; every client would appear to the server as `10.0.2.2`; and
QEMU's single-threaded user-space network stack would become the bottleneck long before the
server. A tap device is an ordinary layer-2 interface on the laptop: Wireshark on `d2tap0` shows
ARP, the three-way handshake, the real MSS and window, every segment and every FIN. The price is one
privileged command to create it. No bridge is needed for a single guest: the tap is a
point-to-point Ethernet link with an address on each end.

**Why the guard rules.** `10.77.0.1` is the laptop. Without rules the guest could connect to
anything the laptop listens on. `deploy/vm/guard.nft` is a separate nftables table that drops TCP
connection attempts (SYN without ACK) and UDP coming **from** the tap, and never routes guest
traffic onwards. Replies to connections the laptop opened carry SYN+ACK or ACK and pass; ICMP
passes, so `ping` works. The forward chain matters because the laptop has `net.ipv4.ip_forward = 1`
(Docker turns it on). The rules are stateless on purpose: they look at TCP flags, not at
connection tracking.

### Fixed names

| What | Value |
|---|---|
| State directory on the laptop | `${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}` (outside the repository, shared by all worktrees) |
| Tap, laptop address, guest address | `d2tap0`, `10.77.0.1`, `10.77.0.2` |
| Guest MAC, host name | `52:54:00:d2:00:02`, `d2-vm` |
| Admin user in the guest | `ops`: SSH key only, `sudo` without password |
| Service user in the guest | `d2`: system user, no shell |
| Guest directories | `/opt/d2/releases`, `/etc/d2` (root); `/var/lib/d2`, `/var/lib/d2/backup` (owner `d2`, mode 0750) |
| SSH | `ssh -F <state dir>/ssh_config d2-vm`, or simply `deploy/vm.sh ssh` |

Every setting at the top of `deploy/vm.sh` can be overridden from the environment with a `D2_`
prefix (`D2_MEM_MB=2048`, `D2_VCPU_CPU=6`, ...). The prefix keeps generic variables such as `TAP`
or `PREFIX` that may already be set in a shell from changing the machine by accident. The tap name
is the exception: `guard.nft` names `d2tap0` literally, so `net-up` refuses another name.

## Subcommands

| Subcommand | Who | What it does |
|---|---|---|
| `help` | anyone | lists the subcommands |
| `net-up` | **owner, sudo** | creates `d2tap0`, gives it `10.77.0.1/24`, loads the guard rules; safe to repeat |
| `net-down` | **owner, sudo** | deletes the guard table and the tap device |
| `fetch` | **owner** | downloads the pinned image (218 MB) and `SHA512SUMS`, verifies, extracts `disk.raw` |
| `seed` | anyone | builds `seed.img` from `deploy/vm/` (and the SSH key if it is missing) |
| `create` | **owner** | fresh disk from the base image, SSH key, `ssh_config`, seed |
| `start [--no-offload]` | **owner** | boots the machine in the background and pins the vCPU thread |
| `wait` | owner | waits until SSH answers and cloud-init reports `done` (up to 180 s) |
| `status` | anyone | running or not, pid, CPU pinning, whether the tap exists |
| `ssh [command]` | owner | runs a command in the guest, or opens a shell |
| `console` | owner | prints the serial console log (boot messages, cloud-init) |
| `stop` | owner | presses the ACPI power button, waits up to 30 s |
| `kill` | owner | SIGKILL to QEMU: a guest crash, for durability tests |
| `destroy` | owner | deletes disk, seed, keys, `known_hosts`, `ssh_config`, logs; keeps the downloaded image; asks for `yes` unless `D2_YES=1` |

**What `kill` simulates.** The guest loses everything that was only in its own memory: its page
cache and every write it had not flushed. Data the guest had already flushed is in `disk.raw` on
the laptop's disk, because the disk uses `cache=writeback`, which passes each guest flush on as an
`fdatasync` of `disk.raw` (never `cache=unsafe`, which drops flushes). So `kill` is a crash of the
guest, not a power cut of the laptop.

**`--no-offload`.** By default the virtual network card uses checksum and segmentation offload:
the guest hands "segments" of up to 64 KB to the link, and that is what Wireshark on `d2tap0` shows,
although such segments never exist on a real wire. That is the right setting for load tests. For a
capture for the networking course, start with `--no-offload`: the guest then sends real MSS-sized
segments with real checksums.

## First time

Run from the repository root, in this order. The interactive shell is fish, which is fine: every
command is a bash script or a plain program.

1. **Create the network link** (sudo asks for the password):

   ```
   deploy/vm.sh net-up
   ```

   It prints and runs:

   ```
   + sudo ip tuntap add dev d2tap0 mode tap user <your user name>
   + sudo ip addr add 10.77.0.1/24 dev d2tap0
   + sudo ip link set dev d2tap0 up
   + sudo nft -f /…/deploy/vm/guard.nft
   ```

   Check: `ip -br addr show d2tap0` shows `d2tap0 … 10.77.0.1/24`. The state is `DOWN` or
   `NO-CARRIER` until the machine runs; that is normal for a tap with nothing attached.

2. **Download the image** (218 MB, once; an interrupted download resumes):

   ```
   deploy/vm.sh fetch
   ```

   Expected: curl's progress, then `debian-13-genericcloud-amd64-<build>.tar.xz: OK`, then the extraction of
   `disk.raw` (a few seconds). `ls -ls ~/.local/share/d2-vm/base/disk.raw` shows a 3.0 GB file that
   occupies about 1 GB.

3. **Create the machine:**

   ```
   deploy/vm.sh create
   ```

   Expected: the copy of the disk, `ssh-keygen`, the `ssh_config` text, then `mkfs.fat …` and the
   `mcopy` of `user-data`, `meta-data` and `network-config` into `seed.img`.

4. **Start it and wait for the first boot:**

   ```
   deploy/vm.sh start
   deploy/vm.sh wait
   ```

   `start` prints the whole QEMU command and returns at once; its last line is taskset's report:
   `pid <tid>'s current affinity list: 12,13` / `pid <tid>'s new affinity list: 14`. `wait` prints
   when SSH answers, then `status: done`, then `ready after N s` (record N: that is the time from
   start to a configured machine).

5. **Check it:**

   ```
   deploy/vm.sh ssh nproc            # 1
   deploy/vm.sh ssh free -m          # total about 960
   deploy/vm.sh ssh df -h /          # about 4 GB
   deploy/vm.sh ssh id d2            # uid=… (d2) gid=… (d2)
   deploy/vm.sh status               # vCPU thread … current affinity list: 14
   ```

   And the guard: from the guest a connection to the laptop must fail, and the first rule's counter
   must go up:

   ```
   deploy/vm.sh ssh "timeout 3 bash -c 'echo > /dev/tcp/10.77.0.1/22'; echo exit \$?"   # exit 124 or 1
   sudo nft list table inet d2guard                                                     # counter packets 1 … on the first rule
   ```

## Every day

```
deploy/vm.sh net-up      # only after a reboot of the laptop: the tap does not survive it
deploy/vm.sh start
deploy/vm.sh wait
…
deploy/vm.sh stop
```

To start again from a clean machine: `deploy/vm.sh destroy`, then `create`, `start`, `wait`. The
downloaded image is kept, so this needs no network. A new instance id in the seed makes cloud-init
set the fresh disk up again.

## Troubleshooting

- **The machine does not answer.** `deploy/vm.sh console` shows the serial console: kernel messages,
  then cloud-init's output. Errors in `user-data` appear there.
- **`start` says the tap does not exist.** Run `deploy/vm.sh net-up` (after every reboot).
- **NetworkManager takes over the tap** (the address disappears, or it tries DHCP on it):
  `nmcli device set d2tap0 managed no`, then `deploy/vm.sh net-up` again.
- **`ssh` complains about a changed host key** after `destroy` and `create`: it should not, because
  `destroy` deletes the machine's own `known_hosts`. Delete `~/.local/share/d2-vm/known_hosts` by hand
  if it happens.
- **`stop` does not finish in 30 s**: the guest ignored the power button (it is still booting).
  `deploy/vm.sh kill` cuts it off.
- **The disk on btrfs.** `fetch` runs `chattr +C` on a new state directory, so files created in it
  are not copy-on-write: a disk image would otherwise fragment heavily, and guest fsync times would
  not be honest. On other file systems the command fails and the script goes on.

## What each privileged command does

Only `net-up` and `net-down` use `sudo`, and only for these commands:

| Command | Effect |
|---|---|
| `sudo ip tuntap add dev d2tap0 mode tap user $USER` | creates the tap device and lets your ordinary user attach to it, so QEMU runs without root |
| `sudo ip addr add 10.77.0.1/24 dev d2tap0` | gives the laptop's end of the link its address; the route to `10.77.0.0/24` follows from it |
| `sudo ip link set dev d2tap0 up` | switches the interface on |
| `sudo nft -f deploy/vm/guard.nft` | loads (or replaces) the `inet d2guard` table described above; touches no other table |
| `sudo nft delete table inet d2guard` | removes only that table |
| `sudo ip link delete d2tap0` | removes the tap device and its address |

Nothing else changes on the laptop: no package is installed, no service is enabled, and nothing
survives a reboot.

## Public test and watching

Putting the guest on the public Internet for a short test (a Cloudflare tunnel on the laptop,
`deploy/tunnel.sh`) and watching it live with `btop` (`deploy/btop.sh`) are in
[docs/PUBLIC-TEST.md](PUBLIC-TEST.md). That is the only place where something is installed on the
laptop (`cloudflared`), and the runbook says how to remove it.

## Deploying

The server runs in the guest as the systemd service `d2` under the unprivileged user `d2`. One
script puts a build there: `deploy/deploy.sh`. It never builds; it takes the executable that
`./scripts/dev.sh build-static` left in `.bin/server-static`: the same server linked statically
against musl, one file that needs no library from the guest (docs/FOOTPRINT.md, "Static build").
The default `.bin/server` is linked against the laptop's glibc and starts only on a machine with a
new enough one, so the script refuses it: before anything is contacted, `file` must say
`statically linked` or `static-pie linked` and `ldd` must say `statically linked` or
`not a dynamic executable`.

```
./scripts/dev.sh e2e-static      # builds .bin/server-static and runs the whole end-to-end test on it
deploy/deploy.sh                 # same as: deploy/deploy.sh push .bin/server-static
```

Running it is **owner-run**: it talks to the running virtual machine (start it first with
`deploy/vm.sh start && deploy/vm.sh wait`). `D2_DRY_RUN=1 deploy/deploy.sh push .bin/server-static` prints
all 12 steps with every command and contacts nothing. Each step prints one line `[N/12] …`
followed by the commands it runs:

| Step | What happens |
|---|---|
| 1 | Local checks: the file exists, `file` says `ELF 64-bit` and `x86-64`, `file` and `ldd` both say it is statically linked (anything else stops here), its SHA-256, the release id `<UTC YYYYMMDD-HHMMSS>-<first 12 hex digits of the SHA-256>`; `data/citizens.csv` must exist, a missing `data/citizens.bin` is a warning |
| 2 | `ssh … d2-vm true`; a clear error if the guest does not answer |
| 3 | If the service is active: the number of entries in `list` of `GET /api/state`; the size of the journal and the SHA-256 of exactly that many bytes |
| 4 | `sudo cp --preserve` of the journal to `/var/lib/d2/backup/registrations.log.<time>`; only the newest 10 backups are kept |
| 5 | `scp` of the executable to `/tmp`, `sudo install -D -o root -g root -m 0755` into `/opt/d2/releases/<release id>/` |
| 6 | `citizens.csv` and `citizens.bin` (these two names, nothing else) are uploaded only if their SHA-256 differs; installed under a temporary name in `/var/lib/d2` and renamed onto the final name |
| 7 | `d2.service` and `env` are installed if they differ, then `systemctl daemon-reload` and `systemctl enable d2` |
| 8 | `/opt/d2/previous` is pointed at the release that was current; `/opt/d2/current` is replaced atomically (`ln -sfn` to `current.new`, then `mv -T` over `current`) |
| 9 | A poller on the laptop requests `/api/state` every 20 ms (200 ms timeout) while `systemctl restart d2` runs; it stops after 10 successes in a row following a failure, or after 10 s, and prints "unavailable for about N ms" |
| 10 | Verification: `systemctl is-active d2` is `active`, `/api/state` answers `200`, the counters after are at least the counters before, and the old bytes of the journal still have the old SHA-256 (a mismatch there is only a warning, because a later durability change may rewrite the journal at start) |
| 11 | Only if step 10 failed: `current` and `previous` go back to what they were, restart, verify again, the last 30 lines of `journalctl -u d2`, the path of the journal backup, exit status 1 |
| 12 | Release directories beyond the newest 5 are deleted, never the current or the previous one |

A successful run ends with `verified`.

## Updating

An update is the same command with a new build: `./scripts/dev.sh e2e-static && deploy/deploy.sh`. A
release directory is never changed after it is written; a new build gets a new directory, and the
only thing that changes is where the link `/opt/d2/current` points. The data is uploaded only when
it changed. The unit and the settings are installed only when they changed.

The update is "stop, then start", not "start the new server next to the old one": two servers on
the same data folder would each keep their own copy of the state in memory and could both hand out
the same last place. The cost is a short gap, which step 9 measures.

Measured unavailable time: not measured yet (owner: record the number printed by step 9 here).

## Rolling back

```
deploy/deploy.sh rollback
```

It swaps `/opt/d2/current` and `/opt/d2/previous` (each atomically), restarts and verifies (steps 8
to 10). Running it twice returns to where you started. A failed `push` rolls back by itself
(step 11). The registration journal is never restored automatically: if it ever has to be, the copy
taken before each update is in `/var/lib/d2/backup/`, and that decision is the owner's.

`deploy/deploy.sh status` shows the current and previous release, the service state, the number
of restarts, the counters and the journal size.

## Where things live in the guest

```
/opt/d2/releases/<release id>/d2-web-server    one directory per build, owned by root, never changed afterwards
/opt/d2/current -> releases/<release id>       the unit starts /opt/d2/current/d2-web-server
/opt/d2/previous -> releases/<release id>      the release before; deploy/deploy.sh rollback goes back to it
/etc/systemd/system/d2.service                 the unit (deploy/guest/d2.service)
/etc/d2/env                                    the settings (deploy/guest/env; root, 0644)
/var/lib/d2/citizens.csv, citizens.bin         reference data (owner d2, 0640)
/var/lib/d2/registrations.log                  THE JOURNAL: written only by the server, never by a script
/var/lib/d2/backup/registrations.log.<time>    a copy taken before every update, the newest 10 are kept
```

The executable belongs to root and the service runs as `d2`, so the server cannot modify its own
program. The data folder is the only place it may write.

The settings in `/etc/d2/env`:

| Setting | Value | Why |
|---|---|---|
| `ADDR` | `0.0.0.0:8080` | every address of the guest; a port above 1023 needs no privilege |
| `DATA` | `/var/lib/d2` | the data folder |

**Where the two "journals" live.** The registration journal is `/var/lib/d2/registrations.log` on
the guest's root file system (ext4 on a virtio disk). QEMU runs the disk with `cache=writeback`,
which passes the guest's flush to the laptop's disk, so the server's `fsync` means the bytes are on
the laptop's SSD. The system journal (journald) holds what the server prints; the first-boot
configuration caps it at 64 MB, so logs cannot fill the 4 GB disk.

## Reading the logs

```
deploy/vm.sh ssh sudo journalctl -u d2 -n 50          # the last 50 lines
deploy/vm.sh ssh sudo journalctl -u d2 -f             # follow
deploy/vm.sh ssh systemctl status d2                  # state, pid, last lines
deploy/vm.sh ssh systemctl show d2 -p NRestarts -p ExecMainStatus   # restarts, last exit status
```

## What happens to a registration during an update

- The program and the data are separate. An update replaces a link to the program; it never writes
  into `/var/lib/d2/registrations.log`.
- On start the server replays the journal, so the new build begins with exactly the registrations
  the old one had acknowledged.
- A registration that was being processed when SIGTERM arrived is in one of two states: its line is
  fully on disk (it survives; the visitor may not have received the answer and will see `day_taken`
  when retrying, and can find the registration by JMBG and e-mail), or it is not (it never happened
  and the visitor got no confirmation). There is no state in which a confirmed registration is
  lost. With the graceful shutdown of the event loop (#30: stop accepting, finish requests in
  progress for at most 2 s, exit 0; docs/EVENT_LOOP.md, "Shutdown"), a request that is under way
  at the signal also gets its answer, unless its client holds it open past those 2 s;
  `TimeoutStopSec=10` leaves ample room.
- Requests that arrive during the restart are refused by the kernel (connection refused) for the
  measured gap. Polling visitors simply ask again later (an error doubles the wait, like an answer with nothing new).
- **Two servers must never run on the same data folder**: each would keep its own copy of the state
  in memory and both would hand out the same last place. That is why the update is "stop, then
  start" and not "start the new one next to the old one", and why zero-downtime tricks are rejected
  here.

## The options of the unit

`deploy/guest/d2.service`, one sentence per option (the file carries the same comments):

| Option | Why |
|---|---|
| `After=` / `Wants=network-online.target` | start once the guest's network is configured, so the first visitor already reaches it |
| `StartLimitIntervalSec=60`, `StartLimitBurst=5` | after 5 failed starts in a minute systemd gives up instead of spinning forever (`deploy/deploy.sh` runs `systemctl reset-failed` before every restart) |
| `User=d2`, `Group=d2` | an unprivileged system user that owns nothing but the data folder |
| `EnvironmentFile=/etc/d2/env` | the settings live in one file that the deploy script installs |
| `WorkingDirectory=/var/lib/d2` | any relative path resolves inside the data folder |
| `ExecStart=/opt/d2/current/d2-web-server` | the link to the active release; an update swaps the link and restarts |
| `Restart=on-failure` | come back after a crash or a kill, but not after a clean stop |
| `RestartSec=1` | one second between a crash and the next start |
| `RestartPreventExitStatus=2 3` | no restart for failures a restart cannot fix: 2 is a malformed start-up setting (it would fail the same way every time), 3 is reserved for "the journal needs a person" (a journal the server refuses to replay must be looked at by the owner) |
| `KillSignal=SIGTERM` | ask the server to stop first |
| `TimeoutStopSec=10` | room for a graceful shutdown before systemd sends SIGKILL |
| `LimitNOFILE=65536` | one socket per connection, so this is the ceiling on simultaneous connections |
| `StandardOutput=` / `StandardError=journal` | what the server prints goes to the system journal (`journalctl -u d2`) |
| `SyslogIdentifier=d2` | the name in front of every line in the system journal |
| `LogRateLimitIntervalSec=10s`, `LogRateLimitBurst=200` | a flood of error lines must not eat the only CPU |
| `NoNewPrivileges=yes` | no setuid program can give the process more rights than it started with |
| `CapabilityBoundingSet=` (empty) | no Linux capabilities at all; port 8080 needs none |
| `ProtectSystem=strict` | the whole file system is read-only for the service except `ReadWritePaths` |
| `ReadWritePaths=/var/lib/d2` | the only place the server may write |
| `ProtectHome=yes` | `/home`, `/root` and `/run/user` are invisible |
| `PrivateTmp=yes` | a private, empty `/tmp` |
| `PrivateDevices=yes` | no physical devices, only pseudo devices such as `/dev/null` and `/dev/urandom` |
| `ProtectKernelTunables=yes` | `/proc/sys` and `/sys` are read-only |
| `ProtectControlGroups=yes` | the control group tree is read-only |
| `RestrictAddressFamilies=AF_INET AF_INET6` | only IPv4 and IPv6 sockets; no Unix, netlink or raw sockets |
| `LockPersonality=yes` | the execution domain cannot be changed |
| `MemoryDenyWriteExecute=yes` | no memory that is writable and executable at once, so injected code cannot run |
| `SystemCallArchitectures=native` | only x86-64 system calls; the 32-bit entry points are blocked |
| `WantedBy=multi-user.target` | `systemctl enable d2` makes it start at boot |

No memory limit and no CPU limit: we want to see how the server behaves on the whole machine.
`deploy/vm.sh ssh systemd-analyze security d2` rates the sandbox.
