#!/usr/bin/env bash
# Create, start, stop and destroy the reference virtual machine: a KVM guest with one vCPU and
# 1 GB of memory, connected to the laptop by the tap device d2tap0. See docs/DEPLOYMENT.md.
#
# Every command that changes something goes through run() (or run_shell() for a pipeline), which
# prints it first. With D2_DRY_RUN=1 nothing is executed and nothing is written: the script only
# prints what it would do.
set -euo pipefail

# --- Settings. Each one can be overridden from the environment with the D2_ prefix. ------------
# The prefix keeps generic names like TAP or PREFIX in the caller's environment from leaking in.
VM_DIR="${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}"  # outside the repository
TAP="${D2_TAP:-d2tap0}"
HOST_IP="${D2_HOST_IP:-10.77.0.1}"
GUEST_IP="${D2_GUEST_IP:-10.77.0.2}"
PREFIX="${D2_PREFIX:-24}"
MAC="${D2_MAC:-52:54:00:d2:00:02}"
MEM_MB="${D2_MEM_MB:-1024}"
DISK_SIZE="${D2_DISK_SIZE:-4G}"
VCPU_CPU="${D2_VCPU_CPU:-14}"  # the guest's one vCPU thread; its sibling 15 stays free
IO_CPUS="${D2_IO_CPUS:-12,13}" # QEMU's other threads (I/O, vhost, main loop)
IMAGE_BUILD="${D2_IMAGE_BUILD:-20261217-2695}"
# In a dated build folder every file carries the build in its name (only "latest/" has plain names).
IMAGE_FILE="debian-13-genericcloud-amd64-$IMAGE_BUILD.tar.xz"
IMAGE_DIR_URL="https://cloud.debian.org/images/cloud/trixie/$IMAGE_BUILD"
IMAGE_URL="${D2_IMAGE_URL:-$IMAGE_DIR_URL/$IMAGE_FILE}"
DRY_RUN="${D2_DRY_RUN:-0}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DATA_DIR="$SCRIPT_DIR/vm"  # user-data.tmpl, network-config, guard.nft
BASE_DIR="$VM_DIR/base"    # the downloaded image; destroy keeps it
SSH_CONFIG="$VM_DIR/ssh_config"
PID_FILE="$VM_DIR/qemu.pid"
MONITOR="$VM_DIR/monitor.sock"

# --- Helpers -------------------------------------------------------------------------------------

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '%s\n' "$*"; }
dry() { [[ "$DRY_RUN" == 1 ]]; }

# Print a command, then run it unless this is a dry run.
run() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    dry && return 0
    "$@"
}

# Same for a pipeline, given as one string that the caller has already quoted.
run_shell() {
    printf '+ %s\n' "$1"
    dry && return 0
    bash -o pipefail -c "$1"
}

# A precondition. In a real run it stops the script; in a dry run it is only reported, so that
# every subcommand can show its commands on a machine where nothing has been set up.
need() {
    local message="$1"
    shift
    if "$@"; then return 0; fi
    if dry; then
        note "(dry run, would stop here: $message)"
        return 0
    fi
    die "$message"
}

# Write a generated text file (content on standard input), printing what is written.
write_file() {
    local path="$1" content
    content="$(cat)"
    note "+ write $path:"
    printf '%s\n' "$content" | sed 's/^/    /'
    dry && return 0
    printf '%s\n' "$content" >"$path"
}

tap_exists() { ip link show "$TAP" >/dev/null 2>&1; }

# The pid of the running QEMU, or nothing. The process name check protects against a stale pid
# file whose number has since been given to an unrelated process.
qemu_pid() {
    local pid comm
    [[ -f "$PID_FILE" ]] || return 0
    pid="$(tr -dc '0-9' <"$PID_FILE")"
    [[ -n "$pid" && -r "/proc/$pid/comm" ]] || return 0
    comm="$(<"/proc/$pid/comm")"
    [[ "$comm" == qemu* ]] && printf '%s\n' "$pid"
    return 0
}

# Create the state directory. On btrfs, chattr +C switches copy-on-write off for files created in
# it afterwards: a disk image then does not fragment, and a guest fsync costs what it would cost
# on an ordinary file system. Elsewhere chattr fails harmlessly.
ensure_vm_dir() {
    if [[ -d "$VM_DIR" && -n "$(ls -A "$VM_DIR")" ]]; then return 0; fi
    run mkdir -p "$VM_DIR"
    run chattr +C "$VM_DIR" 2>/dev/null || note "(chattr +C is not supported here; continuing)"
}

KEY_DONE=0
ensure_key() {
    [[ -f "$VM_DIR/id_ed25519" || "$KEY_DONE" == 1 ]] && return 0
    run ssh-keygen -q -t ed25519 -N '' -C d2-vm -f "$VM_DIR/id_ed25519"
    KEY_DONE=1
}

# --- Subcommands ---------------------------------------------------------------------------------

cmd_help() {
    cat <<EOF
Usage: deploy/vm.sh <subcommand>   (state directory: $VM_DIR)

  help                     this text
  net-up          OWNER    sudo: create $TAP, give it $HOST_IP/$PREFIX, load the guard rules
  net-down        OWNER    sudo: delete the guard table and the tap device
  fetch           OWNER    download the pinned Debian image (218 MB) and verify its SHA-512
  seed                     build seed.img (cloud-init data) from deploy/vm/; safe for anyone
  create          OWNER    fresh disk from the base image, SSH key, ssh_config, seed
  start [--no-offload]  OWNER  boot the machine in the background
  wait                     block until SSH answers and cloud-init reports "done" (up to 180 s)
  status                   running or not, pid, CPU pinning, whether the tap exists
  ssh [command]            run a command in the guest, or open a shell
  console                  show the serial console log (boot messages, cloud-init)
  stop                     ACPI power button, wait up to 30 s
  kill                     SIGKILL to QEMU: a guest crash, for durability tests
  destroy                  delete disk, seed, keys and known_hosts; keeps the downloaded image

OWNER: changes the laptop (root, a download, or a running virtual machine); the owner runs it.
D2_DRY_RUN=1 prints the commands of any subcommand and changes nothing.
D2_YES=1 answers "yes" to the question destroy asks.
EOF
}

cmd_net_up() {
    # guard.nft names the interface literally, so another tap name would leave it unprotected.
    [[ "$TAP" == d2tap0 ]] || die "deploy/vm/guard.nft is written for d2tap0; do not change D2_TAP"
    if tap_exists; then
        note "$TAP already exists; leaving it as it is"
    else
        run sudo ip tuntap add dev "$TAP" mode tap user "$USER"
        run sudo ip addr add "$HOST_IP/$PREFIX" dev "$TAP"
        run sudo ip link set dev "$TAP" up
    fi
    # The file deletes its own table first, so loading it again replaces the rules.
    run sudo nft -f "$DATA_DIR/guard.nft"
}

cmd_net_down() {
    [[ -n "$(qemu_pid)" ]] && note "warning: the machine is running; it loses its network"
    run sudo nft delete table inet d2guard || note "(no d2guard table)"
    if tap_exists || dry; then
        run sudo ip link delete "$TAP"
    else
        note "$TAP does not exist"
    fi
}

cmd_fetch() {
    local tarball="$BASE_DIR/$IMAGE_FILE" sums="$BASE_DIR/SHA512SUMS"
    ensure_vm_dir
    run mkdir -p "$BASE_DIR"
    run curl --fail --location --output "$sums" "$IMAGE_DIR_URL/SHA512SUMS"
    # --continue-at - resumes an interrupted download instead of starting again.
    run curl --fail --location --continue-at - --output "$tarball" "$IMAGE_URL"
    run_shell "cd $(printf '%q' "$BASE_DIR") && grep ' $IMAGE_FILE\$' SHA512SUMS | sha512sum --check -"
    # disk.raw is a sparse 3 GB file holding about 1 GB of data; --sparse keeps the holes.
    run tar --extract --xz --sparse --file "$tarball" --directory "$BASE_DIR" disk.raw
}

cmd_seed() {
    local work key template
    ensure_vm_dir
    ensure_key
    if dry; then
        note "+ write user-data: deploy/vm/user-data.tmpl with __SSH_PUBLIC_KEY__ replaced by id_ed25519.pub"
        note "+ write meta-data: instance-id: d2-vm-<unix time>, local-hostname: d2-vm"
        note "+ copy deploy/vm/network-config"
        work="<temporary directory>"
    else
        work="$(mktemp -d)"
        # shellcheck disable=SC2064  # expand $work now: it is local to this function
        trap "rm -rf '$work'" EXIT
        key="$(<"$VM_DIR/id_ed25519.pub")"
        template="$(<"$DATA_DIR/user-data.tmpl")"
        printf '%s\n' "${template//__SSH_PUBLIC_KEY__/$key}" >"$work/user-data"
        if grep -q __SSH_PUBLIC_KEY__ "$work/user-data"; then die "placeholder left in user-data"; fi
        # A new instance id on every seed makes cloud-init treat a fresh disk as a new machine.
        printf 'instance-id: d2-vm-%s\nlocal-hostname: d2-vm\n' "$(date +%s)" >"$work/meta-data"
        cp "$DATA_DIR/network-config" "$work/network-config"
    fi
    # cloud-init's NoCloud source looks for a file system labelled CIDATA. A small FAT image built
    # with mtools needs no root and no ISO tools.
    run rm -f "$VM_DIR/seed.img"
    run truncate --size 2M "$VM_DIR/seed.img"
    run mkfs.vfat -n CIDATA "$VM_DIR/seed.img"
    run mcopy -oi "$VM_DIR/seed.img" "$work/user-data" "$work/meta-data" "$work/network-config" ::
}

cmd_create() {
    [[ -e "$VM_DIR/disk.raw" ]] && die "$VM_DIR/disk.raw exists; run deploy/vm.sh destroy first"
    need "no base image; run deploy/vm.sh fetch first" test -f "$BASE_DIR/disk.raw"
    ensure_vm_dir
    # --sparse=always copies only the blocks that hold data.
    run cp --sparse=always "$BASE_DIR/disk.raw" "$VM_DIR/disk.raw"
    # Grow the file; the guest grows its root partition into the new space on first boot.
    run truncate --size "$DISK_SIZE" "$VM_DIR/disk.raw"
    ensure_key
    # With this file no script needs a user-at-host string: ssh -F ssh_config d2-vm.
    write_file "$SSH_CONFIG" <<EOF
Host d2-vm
  HostName $GUEST_IP
  User ops
  IdentityFile $VM_DIR/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile $VM_DIR/known_hosts
  StrictHostKeyChecking accept-new
  ConnectTimeout 5
  LogLevel ERROR
EOF
    cmd_seed
}

cmd_start() {
    local offload="" pid task
    case "${1:-}" in
        "") ;;
        --no-offload)
            # Without offloads the guest hands real MSS-sized segments to the link, as on a real
            # wire. With them (the default, for load tests) a capture shows "segments" of up to
            # 64 KB that are only cut into packets later.
            offload=",csum=off,gso=off,guest_csum=off,guest_tso4=off,guest_tso6=off,host_tso4=off,host_tso6=off"
            ;;
        *) die "unknown option: $1" ;;
    esac
    [[ -n "$(qemu_pid)" ]] && die "already running (pid $(qemu_pid))"
    need "$TAP does not exist; run deploy/vm.sh net-up first" tap_exists
    need "no disk; run deploy/vm.sh create first" test -f "$VM_DIR/disk.raw"
    need "no seed.img; run deploy/vm.sh create first" test -f "$VM_DIR/seed.img"
    # Leftovers of a crashed run (kill) would confuse the checks above or QEMU itself.
    run rm -f "$PID_FILE" "$MONITOR"

    local qemu=(
        # Start every QEMU thread on the I/O CPUs; the vCPU thread is moved to its own CPU below.
        taskset --cpu-list "$IO_CPUS"
        qemu-system-x86_64
        -name d2-vm
        # A modern PC (q35) run by the kernel's KVM, not emulated instruction by instruction.
        -machine "q35,accel=kvm"
        # Show the guest the laptop's real CPU model and its instruction set extensions.
        -cpu host
        # One virtual CPU, like a cheap cloud server.
        -smp 1
        # 1 GB of guest memory (the guest sees about 960 MB after the kernel's own reservations).
        -m "$MEM_MB"
        # No default devices (floppy, CD, network card, ...) and no window. The plain VGA card is
        # put back on purpose: without any video device this image never reaches the kernel (GRUB
        # prints "Booting" and the machine resets, about twice a second, measured on QEMU 11.1
        # with SeaBIOS; the same kernel started directly boots fine). Nothing draws on it.
        -nodefaults -display none -device VGA
        # The guest's serial console goes to a file: boot messages and cloud-init output.
        -serial "file:$VM_DIR/console.log"
        # A control socket; stop sends "system_powerdown" through it.
        -monitor "unix:$MONITOR,server,nowait"
        # Go to the background once the guest is set up, and record the pid.
        -pidfile "$PID_FILE" -daemonize
        # The guest clock starts at the laptop's UTC time.
        -rtc "base=utc,clock=host"
        # Entropy from the laptop, so the guest does not wait for randomness at boot (SSH keys).
        -device virtio-rng-pci
        # The root disk. cache=writeback is QEMU's default and passes the guest's flushes on: an
        # fsync in the guest becomes an fdatasync on disk.raw. Never use cache=unsafe, which drops
        # flushes and would make every durability number meaningless.
        -drive "if=none,id=root,file=$VM_DIR/disk.raw,format=raw,cache=writeback,discard=unmap"
        -device "virtio-blk-pci,drive=root,bootindex=1"
        # The cloud-init seed, read-only.
        -drive "if=none,id=seed,file=$VM_DIR/seed.img,format=raw,readonly=on"
        -device "virtio-blk-pci,drive=seed"
        # The network: the existing tap device, packets moved by the kernel (vhost-net).
        -netdev "tap,id=net0,ifname=$TAP,script=no,downscript=no,vhost=on"
        -device "virtio-net-pci,netdev=net0,mac=$MAC$offload"
    )
    run "${qemu[@]}"

    # Pin the vCPU thread, which KVM names "CPU 0/KVM", to its own logical CPU.
    if dry; then
        note "+ taskset --pid --cpu-list $VCPU_CPU <thread of QEMU named 'CPU 0/KVM'>"
        return 0
    fi
    pid="$(qemu_pid)"
    [[ -n "$pid" ]] || die "QEMU did not start; see $VM_DIR/console.log"
    for task in /proc/"$pid"/task/*; do
        if [[ "$(<"$task/comm")" == "CPU 0/KVM" ]]; then
            run taskset --pid --cpu-list "$VCPU_CPU" "${task##*/}"
            return 0
        fi
    done
    note "warning: no thread named 'CPU 0/KVM' found; the vCPU is not pinned"
}

cmd_wait() {
    local ssh_cmd=(ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm) i
    local started=$SECONDS
    if dry; then
        note "+ every second, up to 180 s: $(printf '%q ' "${ssh_cmd[@]}")true"
        run "${ssh_cmd[@]}" cloud-init status --wait
        return 0
    fi
    for ((i = 0; i < 180; i++)); do
        if "${ssh_cmd[@]}" true 2>/dev/null; then break; fi
        sleep 1
    done
    ((i < 180)) || die "no SSH answer after 180 s; see deploy/vm.sh console"
    note "SSH answers after $((SECONDS - started)) s; waiting for cloud-init"
    run "${ssh_cmd[@]}" cloud-init status --wait
    note "ready after $((SECONDS - started)) s"
}

cmd_status() {
    local pid task
    pid="$(qemu_pid)"
    if [[ -n "$pid" ]]; then
        note "running, pid $pid"
        for task in /proc/"$pid"/task/*; do
            if [[ "$(<"$task/comm")" == "CPU 0/KVM" ]]; then
                note "vCPU thread ${task##*/}: $(taskset --pid --cpu-list "${task##*/}")"
            fi
        done
        note "QEMU main thread: $(taskset --pid --cpu-list "$pid")"
    else
        note "not running"
    fi
    if tap_exists; then
        note "tap: $(ip -brief addr show "$TAP")"
    else
        note "tap: $TAP does not exist (run deploy/vm.sh net-up)"
    fi
}

cmd_ssh() {
    need "no ssh_config; run deploy/vm.sh create first" test -f "$SSH_CONFIG"
    if dry; then
        run ssh -F "$SSH_CONFIG" d2-vm "$@"
        return 0
    fi
    exec ssh -F "$SSH_CONFIG" d2-vm "$@"
}

cmd_console() {
    [[ -f "$VM_DIR/console.log" ]] || die "no console log yet; the machine has not been started"
    cat "$VM_DIR/console.log"
}

cmd_stop() {
    local pid i
    pid="$(qemu_pid)"
    if [[ -z "$pid" ]] && ! dry; then
        note "not running"
        return 0
    fi
    # The ACPI power button: the guest shuts down cleanly, as when a cloud server is stopped.
    run_shell "printf 'system_powerdown\n' | socat - UNIX-CONNECT:$(printf '%q' "$MONITOR")"
    if dry; then
        note "+ wait up to 30 s for the QEMU process to end"
        return 0
    fi
    for ((i = 0; i < 30; i++)); do
        [[ -d "/proc/$pid" ]] || { note "stopped after $i s"; return 0; }
        sleep 1
    done
    die "still running after 30 s; deploy/vm.sh kill cuts it off"
}

# SIGKILL to QEMU is a crash of the guest: everything only in the guest's memory (its page cache,
# unflushed writes) is lost; what the guest had already flushed is in disk.raw on the laptop's
# disk. It is not a power cut of the laptop, whose own cache is not affected.
cmd_kill() {
    local pid
    pid="$(qemu_pid)"
    if [[ -z "$pid" ]] && ! dry; then
        note "not running"
        return 0
    fi
    run kill -KILL "${pid:-<pid>}"
    run rm -f "$PID_FILE" "$MONITOR"
}

cmd_destroy() {
    local answer f files=()
    if ! dry && [[ "${D2_YES:-0}" != 1 ]]; then
        printf 'This deletes the disk, the seed and the SSH keys in %s. Type yes: ' "$VM_DIR"
        read -r answer
        [[ "$answer" == yes ]] || die "not confirmed"
    fi
    [[ -n "$(qemu_pid)" ]] && cmd_stop
    for f in disk.raw seed.img id_ed25519 id_ed25519.pub known_hosts ssh_config console.log qemu.pid monitor.sock; do
        files+=("$VM_DIR/$f")
    done
    run rm -f "${files[@]}"
    note "the downloaded image in $BASE_DIR is kept"
}

# --- Dispatch ------------------------------------------------------------------------------------

subcommand="${1:-help}"
shift || true
case "$subcommand" in
    help | -h | --help) cmd_help ;;
    net-up) cmd_net_up ;;
    net-down) cmd_net_down ;;
    fetch) cmd_fetch ;;
    seed) cmd_seed ;;
    create) cmd_create ;;
    start) cmd_start "$@" ;;
    wait) cmd_wait ;;
    status) cmd_status ;;
    ssh) cmd_ssh "$@" ;;
    console) cmd_console ;;
    stop) cmd_stop ;;
    kill) cmd_kill ;;
    destroy) cmd_destroy ;;
    *) die "unknown subcommand: $subcommand (see deploy/vm.sh help)" ;;
esac
