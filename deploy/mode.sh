#!/usr/bin/env bash
# Switches the server in the virtual machine between the three ways it is run, by rewriting its
# settings file (/etc/d2/env) and restarting the service: about a quarter of a second without
# answers, no data is touched. A demonstration needs two of them one after the other:
#
#   deploy/mode.sh public    for the tunnel: rate limits ON, and the visitor's address is taken
#                            from CF-Connecting-IP when the connection comes from the laptop
#   deploy/mode.sh load      for deploy/load.sh: rate limits OFF, so one laptop may ask as fast
#                            as it can. Refused while a tunnel is open.
#   deploy/mode.sh default   as deploy/guest/env in the repository: limits on, no tunnel trusted
#   deploy/mode.sh status    which mode is set, and what the server said when it started
#
# The repository's deploy/guest/env is never changed: the next deploy/deploy.sh puts the
# default back. D2_DRY_RUN=1 prints what would be written and changes nothing.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VM="$ROOT/deploy/vm.sh"
BASE="$ROOT/deploy/guest/env"
LAPTOP="${D2_LAPTOP_IP:-10.77.0.1}"   # the laptop's address on the guest's network (deploy/vm.sh)

die() { echo "mode: $*" >&2; exit 1; }

status() {
    "$VM" ssh 'if grep -q "^LIMITS=off" /etc/d2/env; then echo "mode: load (rate limits off)";
               elif grep -q "^TRUSTED_PROXY=" /etc/d2/env; then echo "mode: public (limits on, the tunnel is trusted)";
               else echo "mode: default (limits on, no tunnel trusted)"; fi;
               echo "service: $(systemctl is-active d2)";
               sudo journalctl -u d2 -n 8 --no-pager -o cat | grep -iE "client address|rate limits|event loops|listening" | sed "s/^/  /"'
}

mode="${1:-status}"
case "$mode" in
    status) status; exit 0 ;;
    public) extra="TRUSTED_PROXY=$LAPTOP" ;;
    load)   extra="LIMITS=off" ;;
    default) extra="" ;;
    *) die "unknown mode '$mode' (public, load, default or status)" ;;
esac

# Limits off and a public address must never meet.
if [[ "$mode" == load ]] && "$ROOT/deploy/tunnel.sh" status 2>/dev/null | grep -q '^running'; then
    die "a tunnel is open (deploy/tunnel.sh stop first): the limits stay on while the site is public"
fi

# The committed settings without their own LIMITS and TRUSTED_PROXY lines, plus this mode's line.
settings="$(grep -vE '^(LIMITS|TRUSTED_PROXY)=' "$BASE")"
[[ -n "$extra" ]] && settings+=$'\n'"# set by deploy/mode.sh $mode"$'\n'"$extra"

if [[ "${D2_DRY_RUN:-0}" == 1 ]]; then
    echo "+ write /etc/d2/env in the guest:"; sed 's/^/    /' <<<"$settings"
    echo "+ guest: sudo systemctl restart d2"
    exit 0
fi

printf '%s\n' "$settings" | "$VM" ssh 'cat > /tmp/d2-env.new && sudo install -o root -g root -m 0644 /tmp/d2-env.new /etc/d2/env && rm -f /tmp/d2-env.new && sudo systemctl restart d2' \
    || die "could not write the settings (is the virtual machine running? deploy/vm.sh status)"

# The service is back when the page answers.
for _ in $(seq 50); do
    [[ "$(curl -s -o /dev/null --max-time 1 -w '%{http_code}' "http://${D2_GUEST_IP:-10.77.0.2}:8080/" || true)" == 200 ]] && break
    sleep 0.1
done
status
