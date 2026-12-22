#!/usr/bin/env bash
# Watch the reference virtual machine live with btop, from outside the program: nothing is added
# to the server. Two places to watch from (docs/PUBLIC-TEST.md, "Watching it"):
#
#   deploy/btop.sh laptop [filter]   btop on the laptop, process list filtered to QEMU (default)
#                                    or to what you name, e.g. cloudflared
#   deploy/btop.sh guest             btop inside the guest, over SSH
#
# The guest has no Internet access by design (docs/DEPLOYMENT.md), so it cannot install anything
# itself. Like the server's executable (deploy/deploy.sh), btop is fetched on the laptop and
# pushed over SSH:
#
#   deploy/btop.sh fetch      download Debian 13's btop package (522.6 kB) and check its SHA-256
#   deploy/btop.sh install    copy it into the guest and install it with dpkg (1,609 kB installed)
#   deploy/btop.sh remove     uninstall it from the guest
#
# Every command is printed before it runs. With D2_DRY_RUN=1 nothing is executed.
set -euo pipefail

VM_DIR="${D2_VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/d2-vm}"  # the same as in deploy/vm.sh
DRY_RUN="${D2_DRY_RUN:-0}"

# Pinned: the package Debian 13 "trixie" ships for amd64, and its SHA-256 as published on
# https://packages.debian.org/trixie/amd64/btop/download (read on 2026-12-22). Its dependencies
# (libc6 >= 2.38, libgcc-s1, libstdc++6 >= 13.1) are already in the guest image.
BTOP_DEB="btop_1.3.2-0.1_amd64.deb"
BTOP_URL="${D2_BTOP_URL:-https://deb.debian.org/debian/pool/main/b/btop/$BTOP_DEB}"
BTOP_SHA256="8a36a753580e57877cc6abd674e394ff395030dec7075871974e97cb9f18b626"
DEB_PATH="$VM_DIR/base/$BTOP_DEB"  # next to the guest image; deploy/vm.sh destroy keeps it
SSH_CONFIG="$VM_DIR/ssh_config"

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '%s\n' "$*"; }
dry() { [[ "$DRY_RUN" == 1 ]]; }

run() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    dry && return 0
    "$@"
}

need_ssh_config() {
    [[ -f "$SSH_CONFIG" ]] || dry || die "no $SSH_CONFIG; create and start the machine first (deploy/vm.sh)"
}

cmd_help() {
    cat <<EOF
Usage: deploy/btop.sh <subcommand>   (state directory: $VM_DIR)

  laptop [filter]          btop on the laptop, process filter "qemu" unless another is given
  guest                    btop in the guest over SSH (needs install first)
  fetch           OWNER    download $BTOP_DEB (522.6 kB) and verify its SHA-256
  install         OWNER    copy it into the guest and dpkg -i it (1,609 kB installed)
  remove          OWNER    dpkg --remove btop in the guest

D2_DRY_RUN=1 prints the commands and runs none of them. See docs/PUBLIC-TEST.md.
EOF
}

cmd_fetch() {
    run mkdir -p "$VM_DIR/base"
    run curl --fail --location --output "$DEB_PATH" "$BTOP_URL"
    # sha256sum --check reads "<hash>  <file>" lines; a mismatch stops the script (set -e).
    note "+ sha256sum --check: $BTOP_SHA256  $DEB_PATH"
    dry && return 0
    printf '%s  %s\n' "$BTOP_SHA256" "$DEB_PATH" | sha256sum --check - ||
        { rm -f "$DEB_PATH"; die "wrong SHA-256; the file was deleted"; }
}

cmd_install() {
    need_ssh_config
    if ! dry; then
        [[ -f "$DEB_PATH" ]] || die "no $DEB_PATH; run deploy/btop.sh fetch first"
        # Checked again: the file could have been replaced since it was fetched.
        printf '%s  %s\n' "$BTOP_SHA256" "$DEB_PATH" | sha256sum --check --quiet - ||
            die "$DEB_PATH has the wrong SHA-256; delete it and fetch again"
    fi
    run scp -q -F "$SSH_CONFIG" -o BatchMode=yes "$DEB_PATH" "d2-vm:/tmp/$BTOP_DEB"
    # dpkg installs from the file; no network is needed or used.
    run ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm \
        "sudo dpkg --install /tmp/$BTOP_DEB && rm -f /tmp/$BTOP_DEB && btop --version"
}

cmd_remove() {
    need_ssh_config
    run ssh -F "$SSH_CONFIG" -o BatchMode=yes d2-vm "sudo dpkg --remove btop"
}

cmd_laptop() {
    local filter="${1:-qemu}"
    command -v btop >/dev/null || dry || die "btop is not installed on the laptop"
    note "In btop: 3 shows or hides the network box, b / n pick the network device (choose d2tap0),"
    note "Enter shows the selected process in detail, c switches CPU % between one core and all, q quits."
    # btop 1.4 on the laptop has -f (an initial process filter).
    run btop -f "$filter"
}

cmd_guest() {
    need_ssh_config
    note "In btop: f then d2-web-server then Enter filters the process list; Down selects the server,"
    note "Enter shows its CPU, memory and threads; q quits. (Debian's btop 1.3.2 has no -f option.)"
    # -t: btop needs a terminal, and ssh with a command gives none unless asked.
    # --utf-force: btop 1.3.2 refuses to start when it sees no UTF-8 locale, and the guest may have
    # none set for an SSH session; the laptop's terminal draws UTF-8 either way.
    run ssh -t -F "$SSH_CONFIG" d2-vm btop --utf-force
}

subcommand="${1:-help}"
shift || true
case "$subcommand" in
    help | -h | --help) cmd_help ;;
    fetch) cmd_fetch ;;
    install) cmd_install ;;
    remove) cmd_remove ;;
    laptop) cmd_laptop "$@" ;;
    guest) cmd_guest ;;
    *) die "unknown subcommand: $subcommand (see deploy/btop.sh help)" ;;
esac
