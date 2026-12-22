#!/usr/bin/env bash
# The online load test (docs/PUBLIC-TEST.md, part 2): simulated visitors from k6, on the laptop or
# in Grafana Cloud k6, against the public address of deploy/tunnel.sh. OWNER only.
#
#   deploy/online-test/run.sh local <URL> [profile]   k6 on the laptop: the rehearsal, costs nothing
#   deploy/online-test/run.sh cloud <URL> <profile>   k6 in Grafana Cloud (K6_CLOUD_TOKEN, K6_CLOUD_STACK_ID)
#   deploy/online-test/run.sh stop                    stop the local k6 container
#   deploy/online-test/run.sh counters <label>        save the guest kernel's counters (before, after)
#   deploy/online-test/run.sh compare <label> <label> what changed between two saved readings
#   deploy/online-test/run.sh ceiling <upload Mbit/s> what the measured uplink can carry
#
# Why the guards: a load test against somebody else's address is an attack, a typing mistake is
# enough to make one, and a home uplink is shared with the household. So the script accepts only
# the address of our own tunnel, only the smoke profile on Cloudflare's shared trycloudflare.com,
# derives the top arrival rate from the measured uplink (half of it, at most 100 a second), prints
# what the run will cost, asks for "yes", and puts the run under a time limit.
#
# k6 runs from its container image, so nothing is installed. D2_DRY_RUN=1 prints every check and
# the exact command and runs nothing; D2_YES=1 skips the typed "yes".
set -euo pipefail
# A refused address inside $(...) must stop the whole script, not only the subshell.
shopt -s inherit_errexit

VM_DIR="${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}"  # the same as in deploy/vm.sh
DRY_RUN="${D2_DRY_RUN:-0}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# A fixed release, not "latest": k6 v2.4.0 of 2026-11-12 (https://github.com/grafana/k6/releases,
# read 2026-12-22). The owner checks the tag with `docker manifest inspect` before the first pull.
IMAGE="grafana/k6:2.4.0"
CONTAINER="d2-k6"
ORIGIN="http://10.77.0.2:8080"         # the guest, for a rehearsal that leaves the laptop not at all
URL_FILE="$VM_DIR/tunnel.url"          # written by deploy/tunnel.sh while a quick tunnel runs
SSH_CONFIG="$VM_DIR/ssh_config"        # written by deploy/vm.sh create
COUNTERS_DIR="$VM_DIR/online-test"     # saved kernel readings, outside the repository
GUEST_IF="${D2_GUEST_IF:-eth0}"
# The gzip page at full state with its head, the largest answer: 20,000 + 197 B, the ceilings of
# docs/budgets.tsv. Every page load sends about this much up the home uplink.
PAGE_BYTES=20200

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '%s\n' "$*"; }
dry() { [[ "$DRY_RUN" == 1 ]]; }
show() { printf '+'; printf ' %q' "$@"; printf '\n'; }

# --- The address ---------------------------------------------------------------------------------

# host_of <URL>: the host name in lower case, by parameter expansion only: strip the scheme, then
# everything from the first "/". A user part or a port is refused: our tunnel has neither.
host_of() {
    local rest="${1#*://}"
    rest="${rest%%/*}"
    [[ "$rest" == *[@:]* ]] && die "no user name or port in the address, please: '$rest'"
    printf '%s\n' "${rest,,}"
}

# check_target <URL> <profile> <local|cloud>: prints the normalised base URL, or stops.
check_target() {
    local url="$1" profile="$2" where="$3" host own running
    if [[ "${url%/}" == "$ORIGIN" ]]; then
        [[ "$where" == local ]] || die "$ORIGIN is the laptop's own guest; the cloud cannot reach it"
        printf '%s\n' "$ORIGIN"
        return 0
    fi
    [[ "${url,,}" == https://* ]] || die "the public address starts with https:// (got '$url')"
    host="$(host_of "$url")"
    own="${D2_PUBLIC_HOST:-}"
    own="${own,,}"
    if [[ "$host" =~ ^[a-z0-9-]+\.trycloudflare\.com$ ]]; then
        # Cloudflare's shared domain, not ours: only the smoke profile (docs/PUBLIC-TEST.md).
        [[ "$profile" == smoke ]] || die "$host is a quick tunnel on Cloudflare's shared domain: only the smoke profile is allowed there"
        # And only the address of the tunnel that runs on this laptop now.
        running="$(tr -d '[:space:]' 2>/dev/null <"$URL_FILE" || true)"
        if [[ "${running,,}" != "https://$host" ]]; then
            dry || die "$host is not the address of the running quick tunnel (${running:-none}, deploy/tunnel.sh status)"
            note "check: $host is the running quick tunnel: no (${running:-none}) (dry run, would stop here)" >&2
        fi
    elif [[ -z "$own" || "$host" != "$own" ]]; then
        die "$host is neither a trycloudflare.com quick tunnel nor D2_PUBLIC_HOST (${own:-unset}); nothing else may be tested"
    fi
    printf 'https://%s\n' "$host"
}

# --- What a profile costs ------------------------------------------------------------------------

# peak_for <upload Mbit/s>: arrivals per second that use half of the uplink with page loads, at most
# 100 (the script's maxVUs); prints nothing when the value is not a number.
peak_for() {
    [[ "$1" =~ ^[0-9]+(\.[0-9]+)?$ ]] || return 0
    awk -v up="$1" -v b="$PAGE_BYTES" 'BEGIN { p = int(0.5 * up * 1e6 / 8 / b); if (p > 100) p = 100; print p }'
}

# cost <profile> <peak>: the line the owner reads before saying yes.
cost() {
    local p="$2"
    case "$1" in
        smoke) note "smoke: 10 visitors for 2 min; about 50 requests; 0.4 virtual-user hours; under 1 MB up the uplink" ;;
        visitors) note "visitors: up to 100 visitors with the tab open for 4.5 min; about 750 requests, at most about 3 a second; 7.5 virtual-user hours; about 4 MB up the uplink" ;;
        # 95 * peak page loads: 30 s steps to a quarter, a half and all of the peak, each held 30 s.
        arrivals) note "arrivals: page loads in steps of $(((p + 3) / 4)), $(((p + 1) / 2)) and $p a second, 3 min 10 s; about $((95 * p)) requests; at most 5.3 virtual-user hours; about $((95 * p * PAGE_BYTES / 1000000)) MB up the uplink, at most $(awk -v p="$p" -v b="$PAGE_BYTES" 'BEGIN { printf "%.1f", p * b * 8 / 1e6 }') Mbit/s" ;;
    esac
}

minutes_for() { case "$1" in smoke) note 2 ;; visitors) note 5 ;; *) note 4 ;; esac; }

# --- The guest's settings ------------------------------------------------------------------------

# What the server in the guest does with this traffic: whom it believes and whether it limits.
guest_settings() {
    local env
    note "check: the server's settings in the guest (/etc/d2/env)"
    if dry || [[ ! -f "$SSH_CONFIG" ]]; then note "  (not asked)"; return 0; fi
    env="$(ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm cat /etc/d2/env 2>/dev/null || true)"
    if grep -qx 'TRUSTED_PROXY=10.77.0.1' <<<"$env"; then
        note "  TRUSTED_PROXY=10.77.0.1: each load generator address is one client"
    else
        note "  TRUSTED_PROXY is not set: the whole test is ONE client to the server (docs/PUBLIC-TEST.md)"
    fi
    if grep -qx 'LIMITS=off' <<<"$env"; then
        note "  LIMITS=off: no rate limits; anyone with the address may also send unlimited writes. Put them back after this run"
    else
        note "  rate limits on: each client gets 240 answers at once, then 20 a second; beyond that our 429"
    fi
}

# --- Running k6 ----------------------------------------------------------------------------------

# k6 <local|cloud> <URL> <profile>
k6() {
    local where="$1" url="$2" profile="$3" base peak up answer minutes status=0 cmd
    case "$profile" in smoke | visitors | arrivals) ;; *) die "unknown profile '$profile' (smoke, visitors, arrivals)" ;; esac
    base="$(check_target "$url" "$profile" "$where")"
    peak=20
    if [[ "$base" != "$ORIGIN" && "$profile" != smoke ]]; then
        # The household's uplink is the narrowest link: the owner measures it first.
        up="${D2_UPLINK_MBIT:-}"
        peak="$(peak_for "$up")"
        [[ -n "$peak" ]] || die "set D2_UPLINK_MBIT to the measured upload speed in Mbit/s, e.g. D2_UPLINK_MBIT=9.5 (docs/PUBLIC-TEST.md)"
        [[ "$profile" != arrivals ]] || ((peak >= 4)) || die "an uplink of $up Mbit/s carries too few page loads for this profile; use smoke"
    fi
    minutes="$(minutes_for "$profile")"
    # The run's length is fixed by the profile; this limit only catches a k6 that hangs.
    minutes=$((minutes + 3))

    cmd=(timeout --foreground --signal=INT --kill-after=30s "${minutes}m"
        docker run --rm -i --name "$CONTAINER" -v "$HERE:/test:ro")
    if [[ "$where" == local ]]; then
        # The host's network: the guard rules drop anything routed to the guest from a container.
        cmd+=(--network host "$IMAGE" run)
    else
        # Names only: docker takes the values from this environment, so the token is never printed.
        cmd+=(-e K6_CLOUD_TOKEN -e K6_CLOUD_STACK_ID "$IMAGE" cloud run)
    fi
    cmd+=(-e "BASE_URL=$base" -e "PROFILE=$profile" -e "PEAK_RATE=$peak" /test/visitors.js)

    note "target: $base ($where)"
    cost "$profile" "$peak"
    [[ "$base" != "$ORIGIN" ]] || note "(the guest runs on this laptop: none of these bytes cross the home uplink)"
    guest_settings
    if [[ "$where" == cloud ]]; then
        note "check: K6_CLOUD_TOKEN and K6_CLOUD_STACK_ID are set"
        if [[ -n "${K6_CLOUD_TOKEN:-}" && -n "${K6_CLOUD_STACK_ID:-}" ]]; then note "  ok"
        elif dry; then note "  no (dry run, would stop here)"
        else die "export K6_CLOUD_TOKEN and K6_CLOUD_STACK_ID first (docs/PUBLIC-TEST.md)"; fi
    fi
    note "Stop: Ctrl-C here; deploy/online-test/run.sh stop; deploy/tunnel.sh stop (cuts the path whatever the service does)."
    show "${cmd[@]}"
    if dry; then note "(dry run: nothing was started)"; return 0; fi
    if [[ "${D2_YES:-0}" != 1 ]]; then
        printf 'Type yes to start: '
        read -r answer </dev/tty || answer=""
        [[ "$answer" == yes ]] || die "not confirmed; nothing was started"
    fi
    "${cmd[@]}" || status=$?
    # timeout's SIGKILL ends the docker client, not the container: make sure it is gone.
    docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
    note "k6 ended with status $status (124: the time limit; 99: a threshold failed, the test aborted itself)"
}

cmd_stop() {
    show docker stop --time 10 "$CONTAINER"
    dry && return 0
    docker stop --time 10 "$CONTAINER" || note "no local k6 container runs; a cloud run is stopped in Grafana Cloud, or by deploy/tunnel.sh stop"
}

# --- The guest kernel's counters -----------------------------------------------------------------

# What one reading saves: the time, the TCP counters, the interface bytes and the CPU line.
# shellcheck disable=SC2016  # expanded by the shell in the guest, on purpose
READ_CMD='printf "time %s\n" "$(date +%s.%N)"; cat /proc/net/snmp /proc/net/netstat /proc/net/dev; grep "^cpu " /proc/stat'

cmd_counters() {
    local label="${1:-}" file
    [[ "$label" =~ ^[a-z0-9_-]+$ ]] || die "a label of letters, digits, - and _, e.g. before"
    file="$COUNTERS_DIR/$label.txt"
    show mkdir -p "$COUNTERS_DIR"
    note "+ ssh -F $SSH_CONFIG d2-vm '$READ_CMD' > $file"
    dry && return 0
    [[ -f "$SSH_CONFIG" ]] || die "no $SSH_CONFIG; start the machine first (deploy/vm.sh)"
    mkdir -p "$COUNTERS_DIR"
    ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm "$READ_CMD" >"$file"
    note "saved $file"
}

# flatten <file>: one "name value" line per counter. /proc/net/snmp and /proc/net/netstat hold a
# line of names and then a line of values with the same prefix ("Tcp:"); /proc/net/dev one line
# per interface; /proc/stat's cpu line the time in ticks by kind.
flatten() {
    awk -v ifname="$GUEST_IF" '
        $1 == "time" { print "time", $2; next }
        $1 == "cpu" {
            # user nice system idle iowait irq softirq steal: busy is what ran, steal what the host took.
            print "cpu.total", $2 + $3 + $4 + $5 + $6 + $7 + $8 + $9
            print "cpu.busy", $2 + $3 + $4 + $7 + $8
            print "cpu.steal", $9
            next
        }
        /^[A-Za-z]+:/ {
            if (!($1 in names)) { names[$1] = $0; next }
            n = split(names[$1], k); p = substr($1, 1, length($1) - 1)
            for (i = 2; i <= n && i <= NF; i++) print p "." k[i], $i
            delete names[$1]; next
        }
        $0 ~ "^ *" ifname ":" {
            line = $0; sub("^ *" ifname ": *", "", line); split(line, f)
            print "if.rx_bytes", f[1]; print "if.tx_bytes", f[9]; next
        }' "$1"
}

cmd_compare() {
    local a="$COUNTERS_DIR/${1:-}.txt" b="$COUNTERS_DIR/${2:-}.txt"
    [[ -n "${1:-}" && -n "${2:-}" ]] || die "usage: compare <label before> <label after>"
    if dry; then note "+ compare $a $b"; return 0; fi
    [[ -f "$a" && -f "$b" ]] || die "need both $a and $b (deploy/online-test/run.sh counters <label>)"
    compare_files "$a" "$b"
}

compare_files() {
    awk '
        NR == FNR { before[$1] = $2; next }
        { after[$1] = $2 }
        function d(k) { return (k in before && k in after) ? after[k] - before[k] : "na" }
        END {
            s = d("time")
            # Minus 1: the SSH connection of the second reading was accepted in between too.
            r = d("Tcp.PassiveOpens"); if (r != "na") r -= 1
            printf "seconds between the readings      %.1f\n", s
            printf "connections accepted (= requests)  %s", r
            if (r != "na" && s > 0) printf "  (%.1f a second on average)", r / s
            printf "\n"
            printf "accept queue full (ListenOverflows %s, ListenDrops %s): above 0 means the guest could not keep up\n", d("TcpExt.ListenOverflows"), d("TcpExt.ListenDrops")
            printf "SYN queue full (TCPReqQFullDrop)   %s\n", d("TcpExt.TCPReqQFullDrop")
            printf "segments retransmitted (RetransSegs) %s; resets sent (OutRsts) %s; established connections reset (EstabResets) %s\n", d("Tcp.RetransSegs"), d("Tcp.OutRsts"), d("Tcp.EstabResets")
            tx = d("if.tx_bytes"); rx = d("if.rx_bytes")
            if (tx != "na" && s > 0) printf "guest sent %d B (%.2f Mbit/s on average), received %d B\n", tx, tx * 8 / s / 1e6, rx
            t = d("cpu.total")
            if (t != "na" && t > 0) printf "guest CPU busy %.1f %% on average (steal %.1f %%)\n", 100 * d("cpu.busy") / t, 100 * d("cpu.steal") / t
        }' <(flatten "$1") <(flatten "$2")
}

# --- What the uplink can carry -------------------------------------------------------------------

cmd_ceiling() {
    local up="${1:-}" peak
    peak="$(peak_for "$up")"
    [[ -n "$peak" ]] || die "usage: ceiling <measured upload in Mbit/s>, e.g. ceiling 9.5"
    awk -v up="$up" -v b="$PAGE_BYTES" -v peak="$peak" 'BEGIN {
        full = up * 1e6 / 8 / b
        printf "uplink %.1f Mbit/s carries at most %.0f page loads a second (%d B each, before the tunnel'"'"'s own framing)\n", up, full, b
        printf "the arrivals profile tops out at %d a second (half of the uplink, at most 100)\n", peak
        # docs/PROFILING.md: 29.5 to 31.5 us of one core per request, on the laptop, outside the VM.
        printf "the server at that rate: about %.2f %% of one core by the local measurement (31.5 us a request; the VM adds to it, #90)\n", peak * 31.5e-6 * 100
        printf "so the uplink, Cloudflare or the tunnel give out long before the server: expect the limit there\n"
    }'
}

cmd_help() {
    cat <<EOF
Usage: deploy/online-test/run.sh <subcommand>     runbook: docs/PUBLIC-TEST.md, part 2

  local <URL> [profile]     OWNER  k6 on the laptop ($IMAGE); URL is $ORIGIN or the public address
  cloud <URL> <profile>     OWNER  k6 in Grafana Cloud; needs K6_CLOUD_TOKEN and K6_CLOUD_STACK_ID
  stop                             stop the local k6 container
  counters <label>          OWNER  save the guest kernel's counters to $COUNTERS_DIR/<label>.txt
  compare <before> <after>         requests, queue overflows, bytes and CPU between two readings
  ceiling <Mbit/s>                 what the measured upload speed can carry

Profiles: smoke (the only one on trycloudflare.com), visitors, arrivals (own domain only).
The public address must be the running quick tunnel or D2_PUBLIC_HOST (your own name).
visitors and arrivals need D2_UPLINK_MBIT, the measured upload speed.
D2_DRY_RUN=1 prints the checks and the command and runs nothing. D2_YES=1 skips the "yes".
EOF
}

subcommand="${1:-help}"
shift || true
case "$subcommand" in
    help | -h | --help) cmd_help ;;
    local) [[ $# -ge 1 ]] || die "usage: local <URL> [profile]"; k6 local "$1" "${2:-smoke}" ;;
    cloud) [[ $# -ge 2 ]] || die "usage: cloud <URL> <profile>"; k6 cloud "$1" "$2" ;;
    stop) cmd_stop ;;
    counters) cmd_counters "${1:-}" ;;
    compare) cmd_compare "${1:-}" "${2:-}" ;;
    ceiling) cmd_ceiling "${1:-}" ;;
    *) die "unknown subcommand: $subcommand (see deploy/online-test/run.sh help)" ;;
esac
