#!/usr/bin/env bash
# The one way to build and test this project.
#
# Several people (and several coding agents, each in its own git worktree) work on this
# repository on the same laptop. Compiling is the only memory-hungry step, so a machine-wide
# lock makes sure only ONE build or browser runs at any moment. Every worktree has its own
# target directory outside the repository: with a shared one, cargo can decide that a
# worktree is up to date and leave another worktree's executable in place.
# Never call `cargo` directly; use the commands below.
#
#   ./scripts/dev.sh build            compile (release) and copy the binary to ./.bin/server
#   ./scripts/dev.sh test [args]      unit tests (release profile), e.g. `test jmbg`
#   ./scripts/dev.sh e2e              build, then run the end-to-end API test
#   ./scripts/dev.sh check            build + test + e2e: run this before opening a pull request
#   ./scripts/dev.sh run              build, then run the server (ADDR and DATA are respected)
#   ./scripts/dev.sh shot URL OUT.png [WIDTH,HEIGHT]   screenshot with headless Chromium
#   ./scripts/dev.sh front cost|shots|diff   client cost in headless Chromium (docs/CLIENT_COST.md)
#   ./scripts/dev.sh size             sizes that matter: binary, page, page gzipped
#   ./scripts/dev.sh footprint        build, then break down the executable and resident memory
#   ./scripts/dev.sh footprint symbols   code and data per part of the program (docs/FOOTPRINT.md)
#   ./scripts/dev.sh footprint conn [N]  memory per open connection, kernel and server (N = 10000)
#   ./.bin/server --page              print the front end as served (joined by build.rs) and exit
#   .bin/loadgen is the load generator (docs/LOADGEN.md)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SHARED="${MARATHON_SHARED:-$HOME/.cache/d2-web-server}"
export CARGO_TARGET_DIR="$SHARED/target-$(printf %s "$ROOT" | sha256sum | cut -c1-12)"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
mkdir -p "$SHARED" "$ROOT/.bin"
cd "$ROOT"

# Runs a command while holding the machine-wide lock. Waiting is normal: someone else is building.
locked() { flock "$SHARED/heavy.lock" "$@"; }

build() {
  locked bash -c '
    set -euo pipefail
    nice cargo build --release --quiet
    # Tests and scripts run the copies in ./.bin, never anything inside the target directory.
    cp "$CARGO_TARGET_DIR/release/d2-web-server" "'"$ROOT"'/.bin/server"
    cp "$CARGO_TARGET_DIR/release/loadgen" "'"$ROOT"'/.bin/loadgen"
  '
}

case "${1:-}" in
  build) build ;;
  test)  shift; locked nice cargo test --release --quiet "$@" ;;
  e2e)   build; python3 test/e2e.py "$ROOT/.bin/server" ;;
  check) build; locked nice cargo test --release --quiet; python3 test/e2e.py "$ROOT/.bin/server" ;;
  run)   build; exec "$ROOT/.bin/server" ;;
  shot)
    url="${2:?URL}"; out="${3:?output.png}"; size="${4:-390,844}"
    locked timeout 90 chromium --headless=new --disable-gpu --hide-scrollbars \
      --virtual-time-budget=3000 --window-size="$size" --screenshot="$out" "$url" >/dev/null 2>&1
    echo "$out"
    ;;
  front) shift; build; python3 test/front.py "$ROOT/.bin/server" "$@" ;;
  size)
    build
    printf 'binary            %8d bytes\n' "$(stat -c %s .bin/server)"
    printf 'page              %8d bytes\n' "$(.bin/server --page | wc -c)"
    printf 'page, gzip -9     %8d bytes\n' "$(.bin/server --page | gzip -9c | wc -c)"
    ;;
  footprint)
    case "${2:-report}" in
      report) build; locked python3 scripts/footprint.py report .bin/server ;;
      # An unstripped copy, built under the same lock; .bin/server is left as it is.
      symbols)
        locked bash -c '
          set -euo pipefail
          nice cargo build --release --quiet --config "profile.release.strip=\"none\""
          python3 scripts/footprint.py symbols "$CARGO_TARGET_DIR/release/d2-web-server"
        '
        ;;
      # Holds tens of megabytes of kernel memory for a few seconds, so it runs under the lock too.
      conn) build; locked python3 scripts/footprint.py conn .bin/server "${3:-10000}" ;;
      *) echo "usage: ./scripts/dev.sh footprint [report|symbols|conn [N]]"; exit 1 ;;
    esac
    ;;
  *) sed -n '2,23p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
