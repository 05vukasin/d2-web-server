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
#   ./scripts/dev.sh e2e              build, then run the end-to-end tests (test/e2e.py, test/conns.py)
#   ./scripts/dev.sh check            build + test + e2e + size + footprint check: run this before a pull request
#   ./scripts/dev.sh run              build, then run the server (ADDR and DATA are respected)
#   ./scripts/dev.sh build-small      optional smallest server, nightly + rebuilt std, to ./.bin/server-small
#   ./scripts/dev.sh build-static     statically linked server (musl), one file for any x86-64 Linux, to ./.bin/server-static
#   ./scripts/dev.sh test-static [args]   the unit tests, built for musl
#   ./scripts/dev.sh e2e-static       build both, then the end-to-end tests against ./.bin/server-static
#   ./scripts/dev.sh footprint-static    build, report and check ./.bin/server-static (scripts/footprint-static.budget)
#   ./scripts/dev.sh counters-static [--check FILE] [--no-alloc]   the counters of ./.bin/server-static
#   ./scripts/dev.sh shot URL OUT.png [WIDTH,HEIGHT]   screenshot with headless Chromium
#   ./scripts/dev.sh front cost|shots|diff   client cost in headless Chromium (docs/CLIENT_COST.md)
#   ./scripts/dev.sh size             page bytes on the wire, empty and full; fails over budget (docs/FRONTEND.md)
#   ./scripts/dev.sh footprint        build, then break down the executable and resident memory
#   ./scripts/dev.sh footprint symbols   code and data per part of the program (docs/FOOTPRINT.md)
#   ./scripts/dev.sh footprint matrix    build eight release profiles, print bytes and seconds of each
#   ./scripts/dev.sh footprint small     the rows of the smallest build, one setting at a time (nightly)
#   ./scripts/dev.sh footprint conn [N]  memory per open connection, kernel and server (N = 10000)
#   ./scripts/dev.sh footprint check     fail if a number is over its limit in scripts/footprint.budget
#   ./scripts/dev.sh counters [--check FILE] [--no-alloc]   bytes, packets, system calls, memory (docs/COUNTERS.md)
#   ./scripts/dev.sh bench list|preflight|run|suite|compare|report   pinned, checked, repeated benchmark (docs/BENCHMARKING.md)
#   ./scripts/dev.sh profile [--record] [--reps N] [--smoke]   CPU per request, server and floor (docs/PROFILING.md)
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

# The smallest build (docs/FOOTPRINT.md, "The smallest build"). It is optional: check, CI and the
# deployment use the stable build above. The nightly compiler rebuilds the standard library
# together with our code, which is the only way to leave out the parts of it this server never
# uses. Its own target directory, so a nightly-built file can never end up where the stable build
# looks for its own; the profile is changed on the command line, never in Cargo.toml.
export SMALL_TARGET_DIR="$SHARED/target-small-$(printf %s "$ROOT" | sha256sum | cut -c1-12)"

# Exits with status 2 and one line saying what to install, instead of a cargo error.
need_nightly() {
  if ! command -v rustup >/dev/null || ! rustup run nightly rustc --version >/dev/null 2>&1; then
    echo "the smallest build needs the nightly toolchain: rustup toolchain install nightly --component rust-src" >&2
    exit 2
  fi
  if [ ! -d "$(rustup run nightly rustc --print sysroot)/lib/rustlib/src/rust/library/std" ]; then
    echo "the smallest build needs the standard library source: rustup component add rust-src --toolchain nightly" >&2
    exit 2
  fi
}

# small_cargo PANIC STD_CRATES STD_FEATURES OPT TABLES
# One nightly build of the server. STD_CRATES "-" uses the precompiled standard library, otherwise
# it is the -Z build-std list; STD_FEATURES "-" means none (it replaces the default
# "panic-unwind"). TABLES "no" leaves out the unwind tables (.eh_frame), which only unwinding,
# debuggers and profilers read. Every other profile key comes from [profile.release] in Cargo.toml.
# --target is required: with it, the standard library is rebuilt for the program only, and
# RUSTFLAGS do not reach build.rs, which keeps running on the precompiled one. Prints the path of
# the executable.
small_cargo() {
  local panic=$1 crates=$2 features=$3 opt=$4 tables=$5 host flags=
  [ "$tables" = no ] && flags="-Cforce-unwind-tables=no"
  host=$(rustup run nightly rustc -vV | sed -n 's/^host: //p')
  [ "$opt" = 3 ] || opt="\"$opt\""
  local args=(+nightly build --release --quiet --bin d2-web-server --target "$host"
              --config "profile.release.panic=\"$panic\"" --config "profile.release.opt-level=$opt")
  if [ "$panic" = immediate-abort ]; then args+=(-Z panic-immediate-abort); fi
  if [ "$crates" != - ]; then
    [ "$features" = - ] && features=
    args+=(-Z "build-std=$crates" -Z "build-std-features=$features")
  fi
  CARGO_TARGET_DIR="$SMALL_TARGET_DIR" RUSTFLAGS="$flags" nice cargo "${args[@]}" >&2
  echo "$SMALL_TARGET_DIR/$host/release/d2-web-server"
}
export -f small_cargo

# The static build (docs/FOOTPRINT.md, "Static build"). The executable on this laptop is linked
# against its C library (glibc) and starts only where a new enough glibc is installed. Built for
# the target x86_64-unknown-linux-musl, the C library (musl) is copied into the executable: one
# file with no loader and no shared library, for any x86-64 Linux. No linker flags and no
# .cargo/config.toml: this target links statically by default, with the crt files and libc.a
# that come with the target itself (rustlib/x86_64-unknown-linux-musl/lib/self-contained), so no
# musl C compiler is needed. Its own target directory, like the smallest build; check, CI and the
# budgets stay on the default build.
STATIC_TARGET=x86_64-unknown-linux-musl
export STATIC_TARGET_DIR="$SHARED/target-static-$(printf %s "$ROOT" | sha256sum | cut -c1-12)"

# Exits with status 2 and the two lines below, instead of a cargo error. Asks rustc, not rustup,
# whether the target's standard library is there.
need_static() {
  if [ ! -d "$(rustc --print target-libdir --target "$STATIC_TARGET" 2>/dev/null)" ]; then
    echo "The static build needs the Rust target $STATIC_TARGET, which is not installed." >&2
    echo "Install it once with:  rustup target add $STATIC_TARGET" >&2
    exit 2
  fi
}

# Only the server is built for musl: the load generator and the tests stay on the default build.
build_static() {
  need_static
  locked bash -c '
    set -euo pipefail
    CARGO_TARGET_DIR="$STATIC_TARGET_DIR" nice cargo build --release --quiet --bin d2-web-server --target '"$STATIC_TARGET"'
    cp "$STATIC_TARGET_DIR/'"$STATIC_TARGET"'/release/d2-web-server" "'"$ROOT"'/.bin/server-static"
  '
}

case "${1:-}" in
  build) build ;;
  test)  shift; locked nice cargo test --release --quiet "$@" ;;
  e2e)   build; python3 test/e2e.py "$ROOT/.bin/server"; python3 test/conns.py "$ROOT/.bin/server" ;;
  check) build; locked nice cargo test --release --quiet; python3 test/e2e.py "$ROOT/.bin/server"; python3 test/conns.py "$ROOT/.bin/server"; python3 test/size.py "$ROOT/.bin/server"
         locked python3 scripts/footprint.py check "$ROOT/.bin/server" ;;
  run)   build; exec "$ROOT/.bin/server" ;;
  # Row N8 of `footprint small`, the settings that pay (docs/FOOTPRINT.md). Never touches .bin/server.
  build-small)
    need_nightly
    locked bash -c '
      set -euo pipefail
      exe=$(small_cargo immediate-abort std,panic_abort - z no)
      cp "$exe" "'"$ROOT"'/.bin/server-small"
      echo "'"$ROOT"'/.bin/server-small $(stat -c %s "$exe") B"
    '
    ;;
  build-static) build_static ;;
  # The unit tests of src/sys.rs call every hand-written C function; built for musl they check
  # that each declaration also matches musl, not only glibc.
  test-static)
    shift; need_static
    locked env CARGO_TARGET_DIR="$STATIC_TARGET_DIR" nice cargo test --release --quiet --target "$STATIC_TARGET" "$@" ;;
  # The same checks as `e2e`, against the static executable. `build` comes first because
  # test/e2e.py runs the load generator it finds next to the server, ./.bin/loadgen.
  e2e-static)
    need_static; build; build_static
    python3 test/e2e.py "$ROOT/.bin/server-static"; python3 test/conns.py "$ROOT/.bin/server-static" ;;
  footprint-static)
    build_static
    locked python3 scripts/footprint.py check "$ROOT/.bin/server-static" scripts/footprint-static.budget ;;
  # As `counters`, with the allocation rows taken from `test-static`. Not under the lock as a whole
  # for the same reason as `counters`.
  counters-static)
    shift; need_static; build; build_static
    COUNTERS_TEST=test-static python3 scripts/counters.py "$ROOT/.bin/server-static" "$ROOT/.bin/loadgen" "$@" ;;
  shot)
    url="${2:?URL}"; out="${3:?output.png}"; size="${4:-390,844}"
    locked timeout 90 chromium --headless=new --disable-gpu --hide-scrollbars \
      --virtual-time-budget=3000 --window-size="$size" --screenshot="$out" "$url" >/dev/null 2>&1
    echo "$out"
    ;;
  front) shift; build; python3 test/front.py "$ROOT/.bin/server" "$@" ;;
  size)  build; python3 test/size.py "$ROOT/.bin/server" ;;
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
      # Eight builds, one after another under one lock. Every row sets all five profile keys,
      # so the result does not depend on what Cargo.toml says. Row A is Cargo's default release
      # profile: its strip default is "debuginfo", not "none" (which keeps the standard library's
      # debug information and gives a file six times larger). Nothing is copied to .bin/server;
      # run `./scripts/dev.sh build` afterwards to get the real binary back.
      matrix)
        locked bash -c '
          set -euo pipefail
          #    name opt strip     cgu lto   panic
          rows="A    3   debuginfo 16 false unwind
                B    3   symbols 16  false unwind
                C    3   symbols 1   false unwind
                D    3   symbols 1   thin  unwind
                E    3   symbols 1   fat   unwind
                F    s   symbols 1   fat   unwind
                G    z   symbols 1   fat   unwind
                H    3   symbols 1   fat   abort"
          printf "%-4s %-3s %-9s %-3s %-5s %-6s %10s %8s\n" row opt strip cgu lto panic bytes seconds
          while read -r name opt strip cgu lto panic; do
            start=$SECONDS
            nice cargo build --release --quiet \
              --config "profile.release.opt-level=$( [ "$opt" = 3 ] && echo 3 || echo "\"$opt\"" )" \
              --config "profile.release.strip=\"$strip\"" \
              --config "profile.release.codegen-units=$cgu" \
              --config "profile.release.lto=$( [ "$lto" = false ] && echo false || echo "\"$lto\"" )" \
              --config "profile.release.panic=\"$panic\""
            bytes=$(stat -c %s "$CARGO_TARGET_DIR/release/d2-web-server")
            printf "%-4s %-3s %-9s %-3s %-5s %-6s %10d %8d\n" \
              "$name" "$opt" "$strip" "$cgu" "$lto" "$panic" "$bytes" $((SECONDS - start))
          done <<< "$rows"
        '
        ;;
      # The rows of "The smallest build", one setting added per row, one build after another under
      # one lock. Row N0 is the nightly compiler with the precompiled standard library and the
      # profile of Cargo.toml, so N0 against .bin/server is only the compiler version. Each later
      # row rebuilds the standard library (a few minutes). Nothing is copied to .bin.
      small)
        need_nightly
        locked bash -c '
          set -euo pipefail
          #    name panic           std               features          opt tables
          rows="N0   unwind          -                 -                 3   yes
                N1   unwind          std               panic-unwind      3   yes
                N2   abort           std,panic_abort   -                 3   yes
                N3   immediate-abort std,panic_abort   -                 3   yes
                N4   immediate-abort std,panic_abort   optimize_for_size 3   yes
                N5   immediate-abort std,panic_abort   optimize_for_size s   yes
                N6   immediate-abort std,panic_abort   optimize_for_size z   yes
                N7   immediate-abort std,panic_abort   -                 z   yes
                N8   immediate-abort std,panic_abort   -                 z   no"
          printf "%-3s %-15s %-15s %-17s %-3s %-6s %10s %8s\n" row panic std features opt tables bytes seconds
          while read -r name panic crates features opt tables; do
            start=$SECONDS
            exe=$(small_cargo "$panic" "$crates" "$features" "$opt" "$tables")
            printf "%-3s %-15s %-15s %-17s %-3s %-6s %10d %8d\n" "$name" "$panic" "$crates" \
              "$features" "$opt" "$tables" "$(stat -c %s "$exe")" $((SECONDS - start))
          done <<< "$rows"
        '
        ;;
      # Holds tens of megabytes of kernel memory for a few seconds, so it runs under the lock too.
      conn) build; locked python3 scripts/footprint.py conn .bin/server "${3:-10000}" ;;
      # The limits are in scripts/footprint.budget, or in the file $FOOTPRINT_BUDGET names.
      check) build; locked python3 scripts/footprint.py check .bin/server ;;
      *) echo "usage: ./scripts/dev.sh footprint [report|symbols|matrix|small|conn [N]|check]"; exit 1 ;;
    esac
    ;;
  # Not under the lock as a whole: counters.py runs `dev.sh test` for the allocation rows, which
  # takes the lock itself and would otherwise wait for ever on its own parent.
  counters) shift; build; python3 scripts/counters.py "$ROOT/.bin/server" "$ROOT/.bin/loadgen" "$@" ;;
  # The benchmark holds the lock for its whole session, so no build starts in the middle of a
  # measurement. `build` takes and releases the lock itself first: nesting them would wait for ever.
  bench) shift; case "${1:-}" in list|report|selftest) python3 scripts/bench.py "$@" ;;
                                *) build; locked python3 scripts/bench.py "$@" ;; esac ;;
  # Load on one core under the lock (docs/PROFILING.md). --record also builds .bin/server.prof:
  # unstripped, with frame pointers, in its own profile folder, so the release build stays as it is.
  profile)
    shift; build
    cp "$CARGO_TARGET_DIR/release/floor" "$ROOT/.bin/floor"
    prof=()
    if [ "${1:-}" = --record ]; then
      shift
      locked env RUSTFLAGS="-C force-frame-pointers=yes" nice cargo build --quiet --bin d2-web-server \
        --profile profiling --config 'profile.profiling.inherits="release"' \
        --config 'profile.profiling.strip="none"' --config 'profile.profiling.debug="line-tables-only"'
      cp "$CARGO_TARGET_DIR/profiling/d2-web-server" "$ROOT/.bin/server.prof"
      prof=(--prof "$ROOT/.bin/server.prof")
    fi
    locked python3 scripts/profile.py "$ROOT/.bin/server" "$ROOT/.bin/floor" "$ROOT/.bin/loadgen" "${prof[@]}" "$@" ;;
  *) sed -n '2,35p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
