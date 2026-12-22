#!/usr/bin/env bash
# Deploy a build of the server into the reference virtual machine (deploy/vm.sh), switch to it,
# restart, verify, and roll back by itself if verification fails. See docs/DEPLOYMENT.md.
#
#   deploy/deploy.sh [push] [path to executable]   default path: .bin/server
#   deploy/deploy.sh rollback                      switch back to the previous release
#   deploy/deploy.sh status                        current release, service state, counters
#
# It never builds: the executable comes from ./scripts/dev.sh build.
#
# THE JOURNAL. /var/lib/d2/registrations.log holds every acknowledged registration and is written
# only by the server. This script reads it (size, SHA-256), copies it into the backup folder, and
# never writes, moves or deletes it. The only files it uploads into the data folder are
# citizens.csv and citizens.bin, named literally below.
#
# Every command that changes something is printed first. With D2_DRY_RUN=1 nothing is executed and
# nothing is contacted: the script prints all 12 steps with the commands it would run.
set -euo pipefail

# --- Settings ------------------------------------------------------------------------------------
# The same state directory and guest address as deploy/vm.sh.
VM_DIR="${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}"
GUEST_IP="${D2_GUEST_IP:-10.77.0.2}"
PORT=8080          # must match ADDR in deploy/guest/env
METRICS_PORT=9101  # must match METRICS_ADDR in deploy/guest/env
KEEP_RELEASES=5
KEEP_BACKUPS=10
DRY_RUN="${D2_DRY_RUN:-0}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$SCRIPT_DIR")"
GUEST_FILES="$SCRIPT_DIR/guest"  # d2.service and env
LOCAL_DATA="$ROOT/data"          # citizens.csv, citizens.bin
SSH_CONFIG="$VM_DIR/ssh_config"
SSH=(ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm)
SCP=(scp -q -F "$SSH_CONFIG" -o BatchMode=yes)

# Paths in the guest (docs/DEPLOYMENT.md, "Where things live in the guest").
OPT=/opt/d2
RELEASES="$OPT/releases"
DATA=/var/lib/d2
JOURNAL="$DATA/registrations.log"
BACKUP_DIR="$DATA/backup"
STATE_URL="http://$GUEST_IP:$PORT/api/state"
METRICS_URL="http://$GUEST_IP:$METRICS_PORT/metrics"

# --- Helpers -------------------------------------------------------------------------------------

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*"; }
dry() { [[ "$DRY_RUN" == 1 ]]; }
step() { printf '\n[%s/12] %s\n' "$1" "$2"; }

# Print a local command, then run it unless this is a dry run.
run() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    dry && return 0
    "$@"
}

# Run a shell command in the guest as the admin user ops (sudo needs no password there).
remote() {
    printf '+ guest: %s\n' "$1"
    dry && return 0
    "${SSH[@]}" "$1"
}

# The same, for a command whose output is the result: the command is printed on standard error so
# that $(remote_out ...) captures only the guest's answer. In a dry run the answer is empty.
remote_out() {
    printf '+ guest: %s\n' "$1" >&2
    dry && return 0
    "${SSH[@]}" "$1"
}

# A precondition, as in deploy/vm.sh: stops a real run, is only reported in a dry run.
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

guest_answers() { [[ -f "$SSH_CONFIG" ]] && "${SSH[@]}" true 2>/dev/null; }

# Replace a symbolic link in /opt/d2 atomically: create it under a temporary name, then rename it
# over the old one. rename(2) swaps the directory entry in one step, so there is no moment without
# a link. mv -T treats the destination as a file, not as a directory to move into.
set_link() {
    local name="$1" target="$2"
    remote "sudo ln -sfn $target $OPT/$name.new && sudo mv -T $OPT/$name.new $OPT/$name"
}

# --- Reading the state ---------------------------------------------------------------------------

# Fills CUR_VERSION and CUR_REGS from the metrics endpoint (empty if the build has none) and
# CUR_COUNT from the public state (the number of entries in "list"; empty if it does not answer).
CUR_VERSION="" CUR_REGS="" CUR_COUNT=""
capture_counters() {
    local metrics
    CUR_VERSION="" CUR_REGS="" CUR_COUNT=""
    note "+ curl -s --max-time 2 $METRICS_URL   (d2_state_version, d2_registrations_active)"
    note "+ curl -s --max-time 2 $STATE_URL | python3: number of entries in \"list\""
    dry && return 0
    # A registrations metric may be split by labels (one line per race); the lines are added up.
    metrics="$(curl -s --fail --max-time 2 "$METRICS_URL" 2>/dev/null | awk '
        $1 == "d2_state_version" { v = $2 }
        $1 == "d2_registrations_active" || index($1, "d2_registrations_active{") == 1 { r += $2; seen = 1 }
        END { if (v != "") print v, (seen ? r : "") }' || true)"
    if [[ -n "$metrics" ]]; then
        read -r CUR_VERSION CUR_REGS <<<"$metrics"
    fi
    CUR_COUNT="$(curl -s --fail --max-time 2 "$STATE_URL" 2>/dev/null |
        python3 -c 'import json, sys; print(len(json.load(sys.stdin)["list"]))' 2>/dev/null || true)"
}

describe_counters() {
    local text="registrations in the state: ${CUR_COUNT:-unknown}"
    [[ -n "$CUR_VERSION" ]] && text+=", d2_state_version $CUR_VERSION"
    [[ -n "$CUR_REGS" ]] && text+=", d2_registrations_active $CUR_REGS"
    note "$text"
}

# Prints "<size> <SHA-256 of the first <size> bytes>" of the journal, or "0 -" if there is none.
# The hash covers exactly the bytes counted, even if the server appends a line in between.
journal_fingerprint() {
    remote_out "if sudo test -f $JOURNAL; then s=\$(sudo stat -c %s $JOURNAL); echo \$s \$(sudo head -c \$s $JOURNAL | sha256sum | cut -c1-64); else echo 0 -; fi"
}

# --- Restart and verification --------------------------------------------------------------------

# Polls the public state while the service restarts and reports how long it did not answer.
# Every 20 ms one request with a 200 ms timeout. It stops when 10 requests in a row succeeded after
# at least one failure, or after 10 seconds. The gap is the time from the first failed request to
# the first request of the final run of successes.
PROBE_PY='
import sys, time, urllib.request
url = sys.argv[1]
start = time.monotonic()
first_fail = None
streak = 0
streak_start = None
while time.monotonic() - start < 10:
    t = time.monotonic()
    try:
        with urllib.request.urlopen(url, timeout=0.2) as r:
            r.read()
            ok = r.status == 200
    except Exception:
        ok = False
    if ok:
        if streak == 0:
            streak_start = t
        streak += 1
        if first_fail is not None and streak >= 10:
            break
    else:
        streak = 0
        if first_fail is None:
            first_fail = t
    time.sleep(0.02)
if first_fail is None:
    print("no failed request seen: the restart was shorter than the polling interval, or did not happen")
elif streak >= 10:
    print("unavailable for about %d ms" % round((streak_start - first_fail) * 1000))
else:
    print("still unavailable after 10 s")
'

restart_measured() {
    local out pid
    if dry; then
        note "+ laptop, in the background: python3 polls $STATE_URL every 20 ms (200 ms timeout)"
        note "  until 10 requests in a row succeed after a failure, or 10 s"
        remote "sudo systemctl reset-failed d2 2>/dev/null; sudo systemctl restart d2"
        note "+ wait for the poller; it prints \"unavailable for about N ms\""
        return 0
    fi
    out="$(mktemp)"
    python3 -c "$PROBE_PY" "$STATE_URL" >"$out" &
    pid=$!
    # reset-failed clears systemd's start limit: after five quick crashes of a bad build the unit
    # refuses every start, even a manual one, until the counter is reset.
    remote "sudo systemctl reset-failed d2 2>/dev/null; sudo systemctl restart d2" ||
        warn "systemctl restart failed; the checks below decide"
    wait "$pid" || true
    cat "$out"
    rm -f "$out"
}

# Step 10. Compares with BEFORE_* and returns non-zero if the new release does not serve.
BEFORE_VERSION="" BEFORE_REGS="" BEFORE_COUNT="" BEFORE_SIZE=0 BEFORE_SHA="-"
verify() {
    local failed=0 active code sha
    active="$(remote_out "systemctl is-active d2 || true")"
    note "+ curl -s -o /dev/null -w '%{http_code}' $STATE_URL"
    if dry; then
        capture_counters
        note "+ compare: service active, HTTP 200, counters after >= counters before"
        remote_out "sudo head -c <size before> $JOURNAL | sha256sum" >/dev/null
        note "+ compare: the journal's old bytes still have the old SHA-256"
        return 0
    fi
    code="$(curl -s -o /dev/null --max-time 2 -w '%{http_code}' "$STATE_URL" || true)"
    [[ "$active" == active ]] || { note "service: ${active:-unknown} (expected active)"; failed=1; }
    [[ "$code" == 200 ]] || { note "GET /api/state: ${code:-no answer} (expected 200)"; failed=1; }
    capture_counters
    describe_counters
    if [[ -n "$BEFORE_VERSION" && -n "$CUR_VERSION" ]] && ((CUR_VERSION < BEFORE_VERSION)); then
        note "d2_state_version went back: $BEFORE_VERSION -> $CUR_VERSION"
        failed=1
    fi
    if [[ -n "$BEFORE_REGS" && -n "$CUR_REGS" ]] && ((CUR_REGS < BEFORE_REGS)); then
        note "d2_registrations_active went down: $BEFORE_REGS -> $CUR_REGS"
        failed=1
    fi
    if [[ -n "$BEFORE_COUNT" ]]; then
        if [[ -z "$CUR_COUNT" ]] || ((CUR_COUNT < BEFORE_COUNT)); then
            note "registrations in the state: $BEFORE_COUNT before, ${CUR_COUNT:-unknown} after"
            failed=1
        else
            note "registrations before: $BEFORE_COUNT, after: $CUR_COUNT"
        fi
    fi
    if ((BEFORE_SIZE > 0)); then
        sha="$(remote_out "sudo head -c $BEFORE_SIZE $JOURNAL | sha256sum | cut -c1-64" || true)"
        if [[ "$sha" == "$BEFORE_SHA" ]]; then
            note "journal: the first $BEFORE_SIZE bytes are unchanged"
        else
            # Not a failure on its own: a later durability change may rewrite the journal at start.
            # The counters above decide whether registrations were lost.
            warn "the first $BEFORE_SIZE bytes of the journal changed (backup: $BACKUP_DIR)"
        fi
    fi
    return "$failed"
}

# --- Subcommands ---------------------------------------------------------------------------------

cmd_help() {
    cat <<EOF
Usage:
  deploy/deploy.sh [push] [path to executable]   deploy a build (default path: .bin/server)
  deploy/deploy.sh rollback                      switch back to the previous release
  deploy/deploy.sh status                        current release, service state, counters
  deploy/deploy.sh help                          this text

Talks to the virtual machine of deploy/vm.sh (state directory: $VM_DIR).
D2_DRY_RUN=1 prints every step and command and contacts nothing.
EOF
}

cmd_push() {
    local exe="${1:-$ROOT/.bin/server}" description static=0 sha now release
    local name src local_sha guest_sha changed=0 old_current old_previous fp

    step 1 "check the executable and the data on the laptop"
    need "no such file: $exe (build it with ./scripts/dev.sh build)" test -f "$exe"
    if [[ -f "$exe" ]]; then
        description="$(file -b "$exe")"
        note "file: $description"
        if [[ "$description" != *"ELF 64-bit"* || "$description" != *"x86-64"* ]]; then
            die "$exe is not an x86-64 ELF executable"
        fi
        # "static-pie linked" also counts: such a program needs no shared libraries either.
        [[ "$description" == *static* ]] && static=1
        sha="$(sha256sum "$exe" | cut -c1-64)"
    else
        sha="000000000000<sha256 of the executable>"
    fi
    if ((static)); then note "statically linked"; else note "dynamically linked: ldd checks it in the guest"; fi
    now="$(date -u +%Y%m%d-%H%M%S)"
    release="$now-${sha:0:12}"
    note "sha256 $sha"
    note "release $release"
    need "no $LOCAL_DATA/citizens.csv" test -f "$LOCAL_DATA/citizens.csv"
    [[ -f "$LOCAL_DATA/citizens.bin" ]] ||
        warn "no $LOCAL_DATA/citizens.bin: only the hand-made list in citizens.csv will be known"

    step 2 "check that the guest answers"
    note "+ ssh -F $SSH_CONFIG d2-vm true"
    dry || guest_answers ||
        die "the guest does not answer over SSH; start it: deploy/vm.sh start && deploy/vm.sh wait"

    step 3 "record the state before the update"
    if dry || [[ "$(remote_out "systemctl is-active d2 || true")" == active ]]; then
        capture_counters
        BEFORE_VERSION="$CUR_VERSION" BEFORE_REGS="$CUR_REGS" BEFORE_COUNT="$CUR_COUNT"
        dry || describe_counters
    else
        note "the service is not running; nothing to compare with"
    fi
    fp="$(journal_fingerprint)"
    if [[ -n "$fp" ]]; then read -r BEFORE_SIZE BEFORE_SHA <<<"$fp"; fi
    dry || note "journal: $BEFORE_SIZE bytes, sha256 $BEFORE_SHA"

    step 4 "back up the journal (the newest $KEEP_BACKUPS backups are kept)"
    # A copy taken while the server may append: at worst the last line of the copy is incomplete.
    remote "if sudo test -f $JOURNAL; then sudo cp --preserve $JOURNAL $BACKUP_DIR/registrations.log.$now; else echo 'no journal yet'; fi"
    # The backup names end in a sortable UTC time, so sorting by name sorts by age.
    remote "sudo find $BACKUP_DIR -maxdepth 1 -type f -name 'registrations.log.*' | sort | head -n -$KEEP_BACKUPS | xargs -r sudo rm -f --"

    step 5 "upload the executable to $RELEASES/$release"
    run "${SCP[@]}" "$exe" "d2-vm:/tmp/d2-web-server.$release"
    remote "sudo install -D -o root -g root -m 0755 /tmp/d2-web-server.$release $RELEASES/$release/d2-web-server && rm -f /tmp/d2-web-server.$release"
    if ((static == 0)); then
        local libs
        libs="$(remote_out "ldd $RELEASES/$release/d2-web-server" || true)"
        [[ -n "$libs" ]] && printf '%s\n' "$libs" | sed 's/^/    /'
        if [[ "$libs" == *"not found"* ]]; then
            die "the guest lacks a library the executable needs (see 'not found' above); nothing was switched"
        fi
    fi

    step 6 "upload the reference data if it differs"
    # Exactly these two names, nothing else: the journal in the same folder is never touched.
    for name in citizens.csv citizens.bin; do
        src="$LOCAL_DATA/$name"
        if [[ ! -f "$src" ]]; then
            note "$name: not on the laptop, skipped"
            continue
        fi
        local_sha="$(sha256sum "$src" | cut -c1-64)"
        guest_sha="$(remote_out "sudo sha256sum $DATA/$name 2>/dev/null | cut -c1-64" || true)"
        if [[ "$local_sha" == "$guest_sha" ]]; then
            note "$name: unchanged"
            continue
        fi
        run "${SCP[@]}" "$src" "d2-vm:/tmp/d2-$name"
        # Written under a temporary name in the same folder, then renamed: the rename is atomic, and
        # a running server keeps reading the old file through the descriptor it already holds.
        remote "sudo install -o d2 -g d2 -m 0640 /tmp/d2-$name $DATA/.$name.new && sudo mv -T $DATA/.$name.new $DATA/$name && rm -f /tmp/d2-$name"
    done

    step 7 "install the unit and the settings if they differ"
    for name in d2.service env; do
        local target=/etc/systemd/system/d2.service
        [[ "$name" == env ]] && target=/etc/d2/env
        local_sha="$(sha256sum "$GUEST_FILES/$name" | cut -c1-64)"
        guest_sha="$(remote_out "sha256sum $target 2>/dev/null | cut -c1-64" || true)"
        if [[ "$local_sha" == "$guest_sha" ]]; then
            note "$target: unchanged"
            continue
        fi
        run "${SCP[@]}" "$GUEST_FILES/$name" "d2-vm:/tmp/d2-$name"
        remote "sudo install -o root -g root -m 0644 /tmp/d2-$name $target && rm -f /tmp/d2-$name"
        changed=1
    done
    if ((changed)) || dry; then remote "sudo systemctl daemon-reload"; fi
    remote "sudo systemctl enable d2"

    step 8 "switch $OPT/current to releases/$release"
    old_current="$(remote_out "readlink $OPT/current || true")"
    old_previous="$(remote_out "readlink $OPT/previous || true")"
    dry && old_current="releases/<current release>" && old_previous="releases/<previous release>"
    if [[ -n "$old_current" && "$old_current" != "releases/$release" ]]; then
        set_link previous "$old_current"
    fi
    set_link current "releases/$release"

    step 9 "restart and measure how long the site does not answer"
    restart_measured

    step 10 "verify"
    if verify; then
        if dry; then
            step 11 "roll back (shown for the dry run; runs only if step 10 fails)"
            roll_back_after_failure "$old_current" "$old_previous" "$now"
        else
            note "verified: release $release is serving"
        fi
    else
        step 11 "verification failed: roll back to ${old_current:-nothing}"
        roll_back_after_failure "$old_current" "$old_previous" "$now"
        exit 1
    fi

    step 12 "clean up: keep the newest $KEEP_RELEASES releases"
    # The current and the previous release are never deleted, even when they are older.
    # shellcheck disable=SC2016  # the $ belong to the guest's shell
    remote 'cur=$(readlink /opt/d2/current); prev=$(readlink /opt/d2/previous); ls -1 /opt/d2/releases | sort | head -n -'"$KEEP_RELEASES"' | while read -r r; do case "releases/$r" in "$cur"|"$prev") continue ;; esac; sudo rm -rf -- "/opt/d2/releases/$r"; done'
    dry || note "verified"
}

# Step 11: point current (and previous) back to what they were before this push, restart, verify
# again, show the service's last log lines. The journal is not restored: that is the owner's call.
roll_back_after_failure() {
    local old_current="$1" old_previous="$2" now="$3"
    if [[ -z "$old_current" ]]; then
        remote "sudo journalctl -u d2 -n 30 --no-pager"
        die "there is no previous release to go back to (this was the first deployment)"
    fi
    set_link current "$old_current"
    [[ -n "$old_previous" ]] && set_link previous "$old_previous"
    restart_measured
    if verify; then
        dry || note "rolled back: $old_current is serving again"
    else
        warn "the previous release does not verify either"
    fi
    remote "sudo journalctl -u d2 -n 30 --no-pager"
    note "The journal was not restored. The copy taken before this update is"
    note "$BACKUP_DIR/registrations.log.$now (if there was a journal); restoring it is your decision."
}

cmd_rollback() {
    local current previous fp
    step 2 "check that the guest answers"
    note "+ ssh -F $SSH_CONFIG d2-vm true"
    dry || guest_answers ||
        die "the guest does not answer over SSH; start it: deploy/vm.sh start && deploy/vm.sh wait"

    step 3 "record the state before the switch"
    capture_counters
    BEFORE_VERSION="$CUR_VERSION" BEFORE_REGS="$CUR_REGS" BEFORE_COUNT="$CUR_COUNT"
    dry || describe_counters
    fp="$(journal_fingerprint)"
    if [[ -n "$fp" ]]; then read -r BEFORE_SIZE BEFORE_SHA <<<"$fp"; fi

    current="$(remote_out "readlink $OPT/current || true")"
    previous="$(remote_out "readlink $OPT/previous || true")"
    dry && current="releases/<current release>" && previous="releases/<previous release>"
    [[ -n "$previous" ]] || die "there is no previous release ($OPT/previous does not exist)"

    step 8 "switch $OPT/current to $previous"
    # Swapping both links makes a second rollback return to the release we leave now.
    set_link current "$previous"
    [[ -n "$current" ]] && set_link previous "$current"

    step 9 "restart and measure how long the site does not answer"
    restart_measured

    step 10 "verify"
    if ! verify; then
        remote "sudo journalctl -u d2 -n 30 --no-pager"
        die "$previous does not verify; deploy/deploy.sh rollback again returns to $current"
    fi
    dry || note "verified: $previous is serving"
}

cmd_status() {
    local fp
    note "+ ssh -F $SSH_CONFIG d2-vm true"
    dry || guest_answers || die "the guest does not answer over SSH"
    # shellcheck disable=SC2016  # the $ belong to the guest's shell
    remote 'echo "current:  $(readlink /opt/d2/current)"; echo "previous: $(readlink /opt/d2/previous)"; echo "service:  $(systemctl is-active d2)"; systemctl show d2 -p MainPID -p NRestarts -p ExecMainStartTimestamp'
    capture_counters
    dry || describe_counters
    fp="$(journal_fingerprint)"
    [[ -n "$fp" ]] && note "journal: ${fp% *} bytes, sha256 ${fp#* }"
    return 0
}

# --- Dispatch ------------------------------------------------------------------------------------

case "${1:-push}" in
    help | -h | --help) cmd_help ;;
    push) shift || true; cmd_push "$@" ;;
    rollback) cmd_rollback ;;
    status) cmd_status ;;
    -*) die "unknown option: $1 (see deploy/deploy.sh help)" ;;
    *) cmd_push "$@" ;;  # deploy/deploy.sh <path>: push that executable
esac
