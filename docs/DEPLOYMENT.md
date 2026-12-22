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
| Guest | Debian 13 "genericcloud" amd64, pinned build `20261217-2695` | systemd and glibc, as on a typical cheap cloud server; has cloud-init and virtio drivers; the current `.bin/server` needs at most `GLIBC_2.34` and Debian 13 ships a newer glibc |
| Image format | the raw disk from `debian-13-genericcloud-amd64.tar.xz` (218 MB download, 3.0 GB sparse) | needs no `qemu-img`; a raw file is the simplest thing to explain |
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

   Expected: curl's progress, then `debian-13-genericcloud-amd64.tar.xz: OK`, then the extraction of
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
