#!/usr/bin/env bash
# Puts load on the server in the virtual machine, straight from the laptop, so that the machine's
# one CPU can be watched in btop while it works (deploy/btop.sh laptop, in another terminal).
#
#   deploy/load.sh [SECONDS] [REQUEST]      as fast as 64 connections can go (default 20 s, state-304)
#   deploy/load.sh SECONDS REQUEST RATE     a fixed number of requests per second
#
# REQUEST is one of the load generator's requests (docs/LOADGEN.md): state-304 (what an open tab
# asks), page (a first visit), mix. D2_DRY_RUN=1 prints the command and starts nothing.
#
# This is a demonstration, not a benchmark: it says how many requests were answered, but the load
# generator shares the laptop with the virtual machine. Numbers to quote come from
# ./scripts/dev.sh bench (docs/BENCHMARKING.md).
#
# Never through the public tunnel: a trycloudflare.com address is Cloudflare's shared domain, where
# only a gentle smoke test is allowed (docs/PUBLIC-TEST.md, "What the rules allow"), and the load
# would stop at Cloudflare, the home uplink and the server's own rate limits long before it reached
# the virtual machine.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GUEST="${D2_GUEST_IP:-10.77.0.2}"
PORT="${D2_PORT:-8080}"
SECONDS_TO_RUN="${1:-20}"
REQUEST="${2:-state-304}"
RATE="${3:-}"
LOADGEN="$ROOT/.bin/loadgen"
# The virtual machine's threads are pinned to CPUs 12 to 15 (deploy/vm.sh): the generator stays off them.
GEN_CPUS="${D2_GEN_CPUS:-0-11}"

die() { echo "load: $*" >&2; exit 1; }
count() { cat /proc/sys/net/netfilter/nf_conntrack_count 2>/dev/null || echo 0; }

[[ "$SECONDS_TO_RUN" =~ ^[0-9]+$ ]] && ((SECONDS_TO_RUN >= 1 && SECONDS_TO_RUN <= 300)) \
    || die "SECONDS must be a whole number from 1 to 300"
[[ -z "$RATE" || "$RATE" =~ ^[0-9]+$ ]] || die "RATE must be a whole number of requests per second"
[[ -x "$LOADGEN" ]] || die "no $LOADGEN: run ./scripts/dev.sh build first"

# 1. Nothing public may be open: this test needs the server's rate limits off.
if "$ROOT/deploy/tunnel.sh" status 2>/dev/null | grep -q '^running'; then
    die "a tunnel is open (deploy/tunnel.sh stop): never load-test while the site is public"
fi

# 2. The site answers, and its limits are off (with them on, one address gets 20 answers a second
#    and then 429, which is what they are for).
code="$(curl -s -o /dev/null --max-time 3 -w '%{http_code}' "http://$GUEST:$PORT/" || true)"
[[ "$code" == 200 ]] || die "http://$GUEST:$PORT/ answered '$code' (deploy/vm.sh status, deploy/deploy.sh status)"
if ! "$ROOT/deploy/vm.sh" ssh 'grep -q "^LIMITS=off" /etc/d2/env' 2>/dev/null; then
    die "the server's limits are on: add the line LIMITS=off to deploy/guest/env, run deploy/deploy.sh, and remove it again before any public test"
fi

# 3. Connection tracking. If the laptop tracks connections to the guest, every request leaves a
#    table entry for up to 120 s, and a full table makes the whole laptop drop new connections.
#    Find out by counting: 200 requests, then see whether the table grew by about that many.
before="$(count)"
for _ in $(seq 200); do curl -s -o /dev/null --max-time 2 "http://$GUEST:$PORT/s/0" || true; done
grew=$(( $(count) - before ))
max="$(cat /proc/sys/net/netfilter/nf_conntrack_max 2>/dev/null || echo 0)"
room=$(( max - $(count) ))
cap=""
if (( grew > 100 )); then
    # Tracked: allow at most 40 % of the free entries for the whole run.
    cap=$(( room * 4 / 10 ))
    echo "load: connections to the guest are tracked (the table grew by $grew for 200 requests)."
    echo "      This run is limited to $cap requests in all, 40 % of the $room free entries."
    echo "      To lift the limit, load the current guard rules once: deploy/vm.sh net-up (sudo)."
else
    echo "load: connections to the guest are not tracked; no limit on the number of requests."
fi

# 4. The command.
args=(run "$GUEST:$PORT" --scenario "$REQUEST" --warmup 1)
if [[ -n "$RATE" ]]; then
    args+=(--rate "$RATE" --duration "$SECONDS_TO_RUN")
    wanted=$(( RATE * (SECONDS_TO_RUN + 1) ))
    if [[ -n "$cap" ]] && (( wanted > cap )); then
        die "$RATE a second for $SECONDS_TO_RUN s is $wanted requests, more than the $cap allowed while connections are tracked"
    fi
elif [[ -n "$cap" ]]; then
    # As fast as possible, but a fixed number of requests instead of a duration.
    args=(run "$GUEST:$PORT" --scenario "$REQUEST" --conns 64 --requests "$cap")
    echo "load: as fast as possible until $cap requests are answered (not for $SECONDS_TO_RUN s)."
else
    args+=(--conns 64 --duration "$SECONDS_TO_RUN")
fi

echo "+ taskset --cpu-list $GEN_CPUS $LOADGEN ${args[*]}"
[[ "${D2_DRY_RUN:-0}" == 1 ]] && { echo "(dry run: nothing was started)"; exit 0; }

# What the guest's own kernel counted, read before and after: connections it accepted, and
# connections it had to turn away because the server was not taking them fast enough.
guest_counters() {
    "$ROOT/deploy/vm.sh" ssh 'nstat -az TcpPassiveOpens TcpExtListenOverflows TcpExtListenDrops' 2>/dev/null \
        | awk '/^Tcp/ {printf "%s ", $2}'
}
field() { tr ' ' '\n' <<<"$out" | grep "^$1=" | cut -d= -f2 || true; }

echo "load: watch the virtual machine now (deploy/btop.sh guest)"
read -r opens0 over0 drops0 <<<"$(guest_counters)"
out="$(taskset --cpu-list "$GEN_CPUS" "$LOADGEN" "${args[@]}" 2>&1 | tail -1)"
read -r opens1 over1 drops1 <<<"$(guest_counters)"

# The generator checks every answer (docs/LOADGEN.md, "Failures"): the status it expects for that
# request, a complete head, the announced length. "ok" counts the answers that passed all of it.
sent="$(field requests)"; ok="$(field ok)"
failed=0
for key in err_connect err_timeout err_reset err_ports err_malformed err_length err_status err_other; do
    n="$(field "$key")"; failed=$(( failed + ${n:-0} ))
    [[ "${n:-0}" != 0 ]] && printf '  %-22s %s\n' "$key" "$n"
done
printf '  %-22s %s\n' "requests sent" "$sent" "answered correctly" "$ok" "failed" "$failed" \
    "requests per second" "$(field rps)" "typical answer (us)" "$(field p50_us)" "slowest 1 % (us)" "$(field p99_us)"
if [[ -n "${opens0:-}" && -n "${opens1:-}" ]]; then
    printf '  %-22s %s\n' "guest: accepted" "$(( opens1 - opens0 )) connections (its kernel's count: one per request, the warm-up second included)" \
        "guest: turned away" "$(( over1 - over0 + drops1 - drops0 )) (listen queue overflows and drops)"
fi
if [[ "$sent" == "$ok" && "$failed" == 0 ]]; then
    echo "load: every request was answered correctly."
else
    echo "load: NOT every request was answered correctly (see the err_ lines above)."
fi
echo "load: connection table now $(count) of $max"
