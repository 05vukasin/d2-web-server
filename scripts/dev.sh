#!/usr/bin/env bash
# The one way to build and test this project.
#
# Several people (and several coding agents, each in its own git worktree) work on this
# repository on the same laptop. Compiling is the only memory-hungry step, so:
#   - every worktree shares ONE cargo target directory, and
#   - a lock makes sure only ONE build or browser runs at any moment.
# Never call `cargo` directly; use the commands below.
#
#   ./scripts/dev.sh build            compile (release) and copy the binary to ./.bin/server
#   ./scripts/dev.sh test [args]      unit tests (release profile), e.g. `test jmbg`
#   ./scripts/dev.sh e2e              build, then run the end-to-end API test
#   ./scripts/dev.sh check            build + test + e2e: run this before opening a pull request
#   ./scripts/dev.sh run              build, then run the server (ADDR and DATA are respected)
#   ./scripts/dev.sh shot URL OUT.png [WIDTH,HEIGHT]   screenshot with headless Chromium
#   ./scripts/dev.sh size             sizes that matter: binary, page, page gzipped
#   ./.bin/server --page              print the front end as served (joined by build.rs) and exit
#   .bin/loadgen is the load generator (docs/LOADGEN.md)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SHARED="${MARATHON_SHARED:-$HOME/.cache/d2-web-server}"
export CARGO_TARGET_DIR="$SHARED/target"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
mkdir -p "$SHARED" "$ROOT/.bin"
cd "$ROOT"

# Runs a command while holding the machine-wide lock. Waiting is normal: someone else is building.
locked() { flock "$SHARED/heavy.lock" "$@"; }

build() {
  locked bash -c '
    set -euo pipefail
    nice cargo build --release --quiet
    # The shared target directory is overwritten by whoever builds next, so keep our own copy.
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
  size)
    build
    printf 'binary            %8d bytes\n' "$(stat -c %s .bin/server)"
    printf 'page              %8d bytes\n' "$(.bin/server --page | wc -c)"
    printf 'page, gzip -9     %8d bytes\n' "$(.bin/server --page | gzip -9c | wc -c)"
    ;;
  *) sed -n '2,18p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
