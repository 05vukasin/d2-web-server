#!/usr/bin/env bash
# Capture the traffic between the laptop and the reference virtual machine on the tap device
# d2tap0, so it can be read in Wireshark. The exercises that use it are in docs/CAPTURE.md.
#
# Capturing needs no root: dumpcap (which both wireshark and tshark use to capture) has the
# capabilities cap_net_raw and cap_net_admin and may be run by members of the group wireshark.
#
# Captures go to $VM_DIR/captures/, outside the repository, and are never committed: a capture of
# a registration contains the form fields in clear text.
#
# Every command is printed before it runs. With D2_DRY_RUN=1 nothing is executed: the script only
# prints what it would do.
set -euo pipefail

# --- Settings. Each one can be overridden from the environment with the D2_ prefix. ------------
VM_DIR="${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}"  # the same as in deploy/vm.sh
TAP="${D2_TAP:-d2tap0}"
GUEST_IP="${D2_GUEST_IP:-10.77.0.2}"
PORT="${D2_PORT:-8080}"
DRY_RUN="${D2_DRY_RUN:-0}"

CAPTURE_DIR="$VM_DIR/captures"
# Only the web server's port: this leaves out SSH (22) and the monitoring scrapes (9100, 9101).
DEFAULT_FILTER="tcp port $PORT"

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

# The tap device exists only after `deploy/vm.sh net-up`. In a dry run a missing device is only
# reported, so that the commands can be shown on a machine where nothing has been set up.
need_tap() {
    if ip link show "$TAP" >/dev/null 2>&1; then return 0; fi
    if dry; then
        note "(dry run, would stop here: $TAP does not exist; run deploy/vm.sh net-up)"
        return 0
    fi
    die "$TAP does not exist; run deploy/vm.sh net-up (and deploy/vm.sh start)"
}

# A new file name in the capture directory: UTC time, so names sort in the order of capture.
capture_name() { printf '%s/%s%s.pcapng' "$CAPTURE_DIR" "$(date -u +%Y%m%d-%H%M%S)" "$1"; }

# --- Subcommands ---------------------------------------------------------------------------------

cmd_help() {
    cat <<USAGE
usage: deploy/capture.sh <subcommand>

  live [filter]              open Wireshark capturing on $TAP
  save [seconds] [filter]    capture with tshark for N seconds (default 30) into a new file
  summary <file>             TCP conversations and totals of a saved capture
  one <path> [curl option...]
                             capture exactly one request to http://$GUEST_IP:$PORT<path>
                             and print its packets, e.g.
                             deploy/capture.sh one /api/state -H 'If-None-Match: "<tag>"'

The default capture filter is "$DEFAULT_FILTER". Captures go to $CAPTURE_DIR.
D2_DRY_RUN=1 prints the commands and runs none of them. See docs/CAPTURE.md.
USAGE
}

cmd_live() {
    local filter="${1:-$DEFAULT_FILTER}"
    need_tap
    # -k starts capturing at once; -f is a capture filter (BPF syntax), not a display filter.
    run wireshark -k -i "$TAP" -f "$filter"
}

cmd_save() {
    local seconds="${1:-30}" filter="${2:-$DEFAULT_FILTER}" file
    [[ "$seconds" =~ ^[0-9]+$ ]] || die "seconds must be a whole number, not: $seconds"
    need_tap
    run mkdir -p "$CAPTURE_DIR"
    file="$(capture_name "")"
    run tshark -i "$TAP" -f "$filter" -a "duration:$seconds" -w "$file"
    if dry; then note "would save: $file"; else note "saved: $file"; fi
}

cmd_summary() {
    local file="${1:-}"
    [[ -n "$file" ]] || die "usage: deploy/capture.sh summary <file>"
    dry || [[ -f "$file" ]] || die "no such file: $file"
    # One line per TCP connection (packets and bytes in each direction), then the totals.
    run tshark -r "$file" -q -z conv,tcp
    run tshark -r "$file" -q -z io,stat,0
}

# Print one line per packet: number, time since the first packet, sender (address and port), TCP
# flags, the size of the whole frame on the wire, and the size of the TCP payload (the HTTP bytes).
# Then the totals.
packet_list() {
    local file="$1"
    printf '+ tshark -r %q -T fields -e frame.number -e frame.time_relative -e ip.src -e tcp.srcport -e tcp.flags.str -e frame.len -e tcp.len\n' "$file"
    dry && return 0
    printf '%-4s %-10s %-21s %-12s %6s %8s\n' no time from flags frame payload
    tshark -r "$file" -T fields -e frame.number -e frame.time_relative -e ip.src -e tcp.srcport \
        -e tcp.flags.str -e frame.len -e tcp.len |
        awk -F '\t' '
            { printf "%-4s %-10.6f %-21s %-12s %6s %8s\n", $1, $2, $3 ":" $4, $5, $6, $7
              packets++; wire += $6; payload += $7 }
            END { printf "total: %d packets, %d bytes on the wire, %d bytes of TCP payload\n",
                         packets, wire, payload }'
}

cmd_one() {
    local path="${1:-}" file url pid count
    [[ "$path" == /* ]] || die "usage: deploy/capture.sh one <path starting with /> [curl option...]"
    shift
    url="http://$GUEST_IP:$PORT$path"
    need_tap
    run mkdir -p "$CAPTURE_DIR"
    file="$(capture_name -one)"

    # tshark runs in the background for at most 3 seconds; -q keeps its packet counter quiet.
    printf '+ tshark -q -i %q -f %q -a duration:3 -w %q &\n' "$TAP" "$DEFAULT_FILTER" "$file"
    if ! dry; then
        tshark -q -i "$TAP" -f "$DEFAULT_FILTER" -a duration:3 -w "$file" &
        pid=$!
    fi
    # tshark needs a moment before it captures: wait until it has created the file, then a little
    # more, so the SYN of the request is not missed.
    run sleep 0.5
    if ! dry; then
        for _ in 1 2 3 4 5 6 7 8 9 10; do [[ -s "$file" ]] && break; sleep 0.1; done
    fi
    run curl -s -o /dev/null "$@" "$url"
    # Not timing alone: tshark ends by itself after 3 seconds, and `wait` makes sure it has
    # written every packet before the file is read.
    printf '+ wait\n'
    dry || wait "$pid" || true

    packet_list "$file"
    if ! dry; then
        count="$(tshark -r "$file" 2>/dev/null | wc -l)"
        if [[ "$count" == 0 ]]; then
            note "the capture is empty: is the machine running (deploy/vm.sh status) and is the"
            note "server listening on $GUEST_IP:$PORT? Is $TAP the right interface?"
        fi
    fi
    if dry; then note "would save: $file"; else note "saved: $file"; fi
}

# --- Dispatch ------------------------------------------------------------------------------------

subcommand="${1:-help}"
shift || true
case "$subcommand" in
    help | -h | --help) cmd_help ;;
    live) cmd_live "$@" ;;
    save) cmd_save "$@" ;;
    summary) cmd_summary "$@" ;;
    one) cmd_one "$@" ;;
    *) die "unknown subcommand: $subcommand (see deploy/capture.sh help)" ;;
esac
