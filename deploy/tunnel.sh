#!/usr/bin/env bash
# Put the server in the reference virtual machine on the public Internet for a short test, through
# a Cloudflare tunnel that runs on the laptop. The runbook is docs/PUBLIC-TEST.md.
#
#   deploy/tunnel.sh quick [minutes]   no account: a random https://<words>.trycloudflare.com
#   deploy/tunnel.sh named [minutes]   own domain: the tunnel described in <state dir>/cloudflared/config.yml
#   deploy/tunnel.sh stop              the kill switch
#   deploy/tunnel.sh status            is a tunnel running, its address, its counters
#
# What it can expose: exactly one address, http://10.77.0.2:8080, the server in the guest. Nothing
# else of the laptop or of the guest (SSH, any other port) is forwarded.
#
# How it is limited: the tunnel runs in the foreground of the terminal that started it, under
# `timeout`, so it ends by itself after the given minutes (at most 120). Three ways to end it
# earlier, from mildest to strongest: Ctrl-C in that terminal; `deploy/tunnel.sh stop`;
# `deploy/vm.sh stop` (the origin disappears, so the public address only returns errors).
#
# The tunnel only opens outgoing connections from the laptop to Cloudflare. Nothing on the laptop
# starts listening for the Internet, and no router port is opened.
#
# Every command is printed before it runs. With D2_DRY_RUN=1 the checks are reported, the commands
# are printed, and nothing is started. D2_YES=1 skips the typed "yes" (for the owner's own scripts).
set -euo pipefail

# --- Settings ------------------------------------------------------------------------------------
VM_DIR="${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}"  # the same as in deploy/vm.sh
DRY_RUN="${D2_DRY_RUN:-0}"

# The one thing the tunnel may reach. Written out literally and deliberately not taken from the
# environment: a typo in a variable must never point a public address at something else.
ORIGIN="http://10.77.0.2:8080"
# cloudflared's own counters, as plain text at /metrics, on the laptop's loopback only.
# The same address as an extended regular expression (dots escaped), for checking config.yml.
ORIGIN_RE='http://10\.77\.0\.2:8080'
METRICS_LISTEN="127.0.0.1:20241"

CF_DIR="$VM_DIR/cloudflared"           # the named tunnel's config.yml and credentials file
NAMED_CONFIG="$CF_DIR/config.yml"
PID_FILE="$VM_DIR/tunnel.pid"          # the pid of `timeout`, whose child is cloudflared
URL_FILE="$VM_DIR/tunnel.url"          # the public address of a running quick tunnel
LOG_FILE="$VM_DIR/tunnel.log"          # everything cloudflared printed, appended run after run
QEMU_PID_FILE="$VM_DIR/qemu.pid"       # written by deploy/vm.sh start
SSH_CONFIG="$VM_DIR/ssh_config"        # written by deploy/vm.sh create
MAX_MINUTES=120

# --- Helpers -------------------------------------------------------------------------------------

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*"; }
dry() { [[ "$DRY_RUN" == 1 ]]; }

# Print a command, then run it unless this is a dry run.
run() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    dry && return 0
    "$@"
}

# A precondition, as in deploy/vm.sh: it stops a real run, and in a dry run it is only reported, so
# that every check can be shown on a laptop where nothing is installed or running.
need() {
    local message="$1"
    shift
    note "check: $message"
    if "$@"; then note "  ok"; return 0; fi
    if dry; then
        note "  (dry run, would stop here)"
        return 0
    fi
    die "$message: no"
}

# The pid of the running QEMU, as in deploy/vm.sh: the process name protects against a stale file.
qemu_running() {
    local pid
    [[ -f "$QEMU_PID_FILE" ]] || return 1
    pid="$(tr -dc '0-9' <"$QEMU_PID_FILE")"
    [[ -n "$pid" && -r "/proc/$pid/comm" && "$(<"/proc/$pid/comm")" == qemu* ]]
}

# The HTTP status of one GET to the origin, or 000 if it does not answer within 2 s.
status_of() { curl -s -o /dev/null --max-time 2 -w '%{http_code}' "$ORIGIN$1" || true; }
origin_answers_200() { [[ "$(status_of /)" == 200 ]]; }
metrics_path_is_404() { [[ "$(status_of /metrics)" == 404 ]]; }

# The pid of a tunnel started by this script, or nothing. The process name check protects
# against a stale pid file whose number now belongs to an unrelated process.
tunnel_pid() {
    local pid
    [[ -f "$PID_FILE" ]] || return 0
    pid="$(tr -dc '0-9' <"$PID_FILE")"
    [[ -n "$pid" && -r "/proc/$pid/comm" && "$(<"/proc/$pid/comm")" == timeout ]] && printf '%s\n' "$pid"
    return 0
}
no_tunnel_running() { [[ -z "$(tunnel_pid)" ]]; }

# Earlier versions of cloudflared refused to open a quick tunnel while a configuration file sat in
# one of the directories it searches by default. That is why the named tunnel's file lives in the
# state directory instead. These are the directories cloudflared reports searching.
DEFAULT_CONFIG_DIRS=("$HOME/.cloudflared" "$HOME/.cloudflare-warp" "$HOME/cloudflare-warp" /etc/cloudflared /usr/local/etc/cloudflared)
no_default_config() {
    local d
    for d in "${DEFAULT_CONFIG_DIRS[@]}"; do
        if [[ -e "$d/config.yml" || -e "$d/config.yaml" ]]; then
            note "  found $d/config.y*ml; move it away for the quick tunnel"
            return 1
        fi
    done
    return 0
}

# The named tunnel's file may send traffic to ORIGIN and nowhere else: every `service:` line is
# either ORIGIN or the catch-all http_status:404, and no placeholder of the example is left.
named_config_is_safe() {
    local bad
    [[ -f "$NAMED_CONFIG" ]] || { note "  $NAMED_CONFIG does not exist (docs/PUBLIC-TEST.md, variant B)"; return 1; }
    if grep -q '<' "$NAMED_CONFIG"; then
        note "  $NAMED_CONFIG still contains a <placeholder>"
        return 1
    fi
    bad="$(grep -E '^[[:space:]]*(-[[:space:]]*)?service:' "$NAMED_CONFIG" |
        grep -v -E "service:[[:space:]]*($ORIGIN_RE|http_status:404)[[:space:]]*(#.*)?\$" || true)"
    if [[ -n "$bad" ]]; then
        note "  a service other than $ORIGIN or http_status:404:"
        printf '    %s\n' "$bad"
        return 1
    fi
    grep -q -E "service:[[:space:]]*${ORIGIN_RE}[[:space:]]*(#.*)?\$" "$NAMED_CONFIG" || { note "  no rule for $ORIGIN"; return 1; }
    return 0
}

# The guest kernel's count of accepted TCP connections (PassiveOpens in /proc/net/snmp). The server
# answers one request per connection, so the difference of two readings is the number of requests
# that reached it, plus the SSH connections in between (the reading itself is one of them).
passive_opens() {
    [[ -f "$SSH_CONFIG" ]] || return 0
    ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm cat /proc/net/snmp 2>/dev/null | awk '
        $1 == "Tcp:" && !seen { for (i = 2; i <= NF; i++) if ($i == "PassiveOpens") col = i; seen = 1; next }
        $1 == "Tcp:" && seen && col { print $col; exit }' || true
}

# A warning, not a stop: the server believes CF-Connecting-IP only from the address named in
# TRUSTED_PROXY. Until the rate limits exist nothing counts by that address, so the test works
# either way, but every public visitor then looks like 10.77.0.1 to the server.
check_trusted_proxy() {
    note "check: the server in the guest trusts the tunnel (TRUSTED_PROXY=10.77.0.1 in /etc/d2/env)"
    if dry; then note "  (dry run, not asked)"; return 0; fi
    if [[ -f "$SSH_CONFIG" ]] &&
        ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm grep -qx TRUSTED_PROXY=10.77.0.1 /etc/d2/env 2>/dev/null; then
        note "  ok"
    else
        warn "not set: every public visitor looks like 10.77.0.1 to the server (docs/PUBLIC-TEST.md)"
    fi
}

parse_minutes() {
    local value="$1"
    # Digits only, no leading zero: "08" would otherwise be read as a broken octal number.
    if [[ ! "$value" =~ ^[1-9][0-9]*$ ]] || ((value > MAX_MINUTES)); then
        die "minutes must be a whole number from 1 to $MAX_MINUTES, not '$value'"
    fi
    printf '%s\n' "$value"
}

# --- Starting a tunnel ---------------------------------------------------------------------------

# start <quick|named> <minutes>
start() {
    local mode="$1" minutes="$2" answer before after started status=0 cf
    cf=(cloudflared tunnel --no-autoupdate --metrics "$METRICS_LISTEN")
    if [[ "$mode" == quick ]]; then
        cf+=(--url "$ORIGIN")
    else
        cf+=(--config "$NAMED_CONFIG" run)
    fi
    # --foreground: cloudflared stays in this terminal's process group, so Ctrl-C reaches it.
    # --signal=INT: at the time limit cloudflared is asked to stop as by Ctrl-C; it stops taking
    # requests and waits up to its grace period (30 s by default) for those in progress.
    # --kill-after=40s: if it is still running 40 s after that, it is killed. The limit holds.
    local cmd=(timeout --foreground --signal=INT --kill-after=40s "${minutes}m" "${cf[@]}")

    note "Checks before exposing anything:"
    need "cloudflared is installed" command -v cloudflared
    need "the virtual machine runs (deploy/vm.sh start)" qemu_running
    need "$ORIGIN/ answers 200" origin_answers_200
    need "$ORIGIN/metrics answers 404 (nothing but the site is behind the public port)" metrics_path_is_404
    need "no tunnel of this script is running (deploy/tunnel.sh stop)" no_tunnel_running
    if [[ "$mode" == quick ]]; then
        need "no config.yml or config.yaml in cloudflared's default directories" no_default_config
    else
        need "$NAMED_CONFIG sends traffic only to $ORIGIN" named_config_is_safe
        need "cloudflared accepts its ingress rules" cloudflared tunnel --config "$NAMED_CONFIG" ingress validate
    fi
    check_trusted_proxy

    note ""
    note "The site at 10.77.0.2:8080 will be reachable by anyone on the Internet who has the address,"
    note "for at most $minutes minutes. Only synthetic data may be in it."
    note "Stop it earlier with Ctrl-C here, or deploy/tunnel.sh stop in another terminal."
    if dry; then
        note "(dry run: would ask for \"yes\" here)"
    elif [[ "${D2_YES:-0}" != 1 ]]; then
        printf 'Type yes to continue: '
        read -r answer </dev/tty || answer=""
        [[ "$answer" == yes ]] || die "not confirmed; nothing was started"
    fi

    note ""
    note "+ mkdir -p $VM_DIR; output appended to $LOG_FILE; pid of timeout written to $PID_FILE"
    printf '+'
    printf ' %q' "${cmd[@]}"
    printf '\n'
    if dry; then
        note "(dry run: nothing was started)"
        return 0
    fi

    mkdir -p "$VM_DIR"
    rm -f "$URL_FILE"
    before="$(passive_opens)"
    started=$SECONDS
    # A handler (not "ignore") for Ctrl-C: this script waits for the tunnel to finish its own
    # shutdown and then prints the summary below. Children get the default action back on exec,
    # so cloudflared still receives the Ctrl-C.
    trap 'note "(Ctrl-C: cloudflared is shutting down)"' INT
    # `bash -c ... exec`: the small shell writes its own pid and then becomes `timeout`, so the pid
    # file holds the pid of timeout, the parent of cloudflared. The reader ignores Ctrl-C so that
    # cloudflared's last lines still reach the screen and the log; it shows every line, appends it
    # to the log, and prints the quick tunnel's public address once more on its own line.
    bash -c 'printf "%s\n" "$$" >"$1"; shift; exec "$@"' tunnel "$PID_FILE" "${cmd[@]}" 2>&1 |
        (
            trap '' INT
            exec awk -v logfile="$LOG_FILE" -v urlfile="$URL_FILE" '
                { print; fflush(); print >> logfile; fflush(logfile) }
                !found && match($0, /https:\/\/[a-z0-9-]+\.trycloudflare\.com/) {
                    found = substr($0, RSTART, RLENGTH)
                    print ""; print "PUBLIC ADDRESS: " found; print ""; fflush()
                    print found > urlfile; close(urlfile)
                }'
        ) || status=$?
    trap - INT
    rm -f "$PID_FILE" "$URL_FILE"

    after="$(passive_opens)"
    note ""
    note "tunnel closed after $((SECONDS - started)) s (exit status $status; 124 means the time limit ended it)"
    if [[ -n "$before" && -n "$after" ]]; then
        # Minus 1: the SSH connection that took the second reading was accepted in between too.
        note "connections the guest accepted meanwhile: $((after - before - 1)) (one per request, plus any SSH sessions you opened)"
    else
        note "connections the guest accepted meanwhile: unknown (the guest did not answer over SSH)"
    fi
}

# --- Subcommands ---------------------------------------------------------------------------------

cmd_help() {
    cat <<EOF
Usage: deploy/tunnel.sh <subcommand>   (state directory: $VM_DIR)

  quick [minutes]   OWNER  public https://<words>.trycloudflare.com for $ORIGIN; default 20, at most $MAX_MINUTES
  named [minutes]   OWNER  the tunnel of $NAMED_CONFIG (own domain); default 30, at most $MAX_MINUTES
  stop                     the kill switch: SIGINT to the tunnel, SIGKILL after 5 s
  status                   running or not, public address, cloudflared's request counters

OWNER: makes the laptop's guest reachable from the Internet; only the owner runs it.
D2_DRY_RUN=1 runs the checks, prints the exact command and starts nothing.
D2_YES=1 skips the typed "yes" (for the owner's own scripts only).
Runbook: docs/PUBLIC-TEST.md
EOF
}

cmd_stop() {
    local pid children i
    pid="$(tunnel_pid)"
    if dry; then
        note "+ kill -INT <pid in $PID_FILE> <its child, cloudflared>"
        note "+ wait up to 5 s, then kill -KILL both"
        return 0
    fi
    if [[ -z "$pid" ]]; then
        note "no tunnel of this script is running"
        # A cloudflared started by hand is not ours to stop, but the owner should know about it.
        if pgrep -x cloudflared >/dev/null; then
            warn "another cloudflared runs (pids: $(pgrep -x cloudflared | tr '\n' ' ')); stop it with: pkill -INT -x cloudflared"
        fi
        return 0
    fi
    children="$(pgrep -P "$pid" | tr '\n' ' ' || true)"
    # shellcheck disable=SC2086  # $children is a list of numbers, split on purpose
    run kill -INT "$pid" $children
    for ((i = 0; i < 5; i++)); do
        sleep 1
        [[ -d "/proc/$pid" ]] || { note "stopped after $((i + 1)) s"; return 0; }
    done
    # shellcheck disable=SC2086
    run kill -KILL "$pid" $children 2>/dev/null || true
    rm -f "$PID_FILE" "$URL_FILE"
    note "killed after 5 s"
}

cmd_status() {
    local pid
    pid="$(tunnel_pid)"
    if [[ -z "$pid" ]]; then
        note "no tunnel of this script is running"
        pgrep -x cloudflared >/dev/null && warn "but a cloudflared runs: pgrep -a cloudflared"
        return 0
    fi
    note "running: timeout pid $pid, cloudflared pid $(pgrep -P "$pid" | tr '\n' ' ')"
    note "started: $(date -r "$PID_FILE" '+%H:%M:%S')"
    [[ -f "$URL_FILE" ]] && note "public address: $(<"$URL_FILE")"
    note "+ curl -s http://$METRICS_LISTEN/metrics | grep ^cloudflared_tunnel_"
    curl -s --max-time 2 "http://$METRICS_LISTEN/metrics" | grep -E '^cloudflared_tunnel_(total_requests|request_errors|concurrent_requests_per_tunnel|ha_connections)' || note "(no counters yet)"
}

# --- Dispatch ------------------------------------------------------------------------------------

subcommand="${1:-help}"
shift || true
case "$subcommand" in
    help | -h | --help) cmd_help ;;
    # The assignment, not an argument: a refused value must stop the script (set -e).
    quick) minutes="$(parse_minutes "${1:-20}")"; start quick "$minutes" ;;
    named) minutes="$(parse_minutes "${1:-30}")"; start named "$minutes" ;;
    stop) cmd_stop ;;
    status) cmd_status ;;
    *) die "unknown subcommand: $subcommand (see deploy/tunnel.sh help)" ;;
esac
