#!/bin/sh
# Exercise guest selection without a TTY, Proxmox or a network.
set -eu

menu=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)/packaging/proxmox/guesthouse-pve-menu.sh
HERE=$(mktemp -d)
trap 'rm -rf -- "$HERE"' EXIT

# shellcheck disable=SC1090
. "$menu"

export GUEST_MENU_ARGS="$HERE/args"
cat >"$HERE/guesthouse-pve.sh" <<'STUB'
printf '%s\n' "$@" >"$GUEST_MENU_ARGS"
STUB

die() { printf '%s\n' "$*" >&2; exit 2; }
say() { printf '%s\n' "$*"; }
setup_ask() {
    IFS= read -r reply || die "Missing answer for $1"
    reply=${reply:-${2:-}}
}
choose_row() {
    say "$1"
    setup_ask "$2"
    choice=$reply
    printf '%s\n' "$1" | awk -v id="$choice" '$1 == id { found = 1 } END { exit !found }' ||
        die "Unavailable choice for $2: $choice"
}
pvesh() {
    [ "$*" = "get /cluster/nextid" ] || die "Unexpected pvesh call: $*"
    printf '305\n'
}
image_stores() { printf 'ssd Active disk storage\n'; }
setup_windows() { menu_command setup-windows "$@"; }
lxc_available=no
has_lxc() { [ "$lxc_available" = yes ]; }

run_menu() {
    : >"$GUEST_MENU_ARGS"
    printf '%s\n' "$@" | setup_menu >"$HERE/menu"
}
expect_args() {
    printf '%s\n' "$@" | diff -u - "$GUEST_MENU_ARGS"
}

for distro in fedora ubuntu debian arch cachyos; do
    run_menu linux server "$distro" guest 301
    expect_args linux --profile server --distro "$distro" --vmid 301 --guest --confirm
done
grep -q -xF 'fedora Fedora (automatic Mesa setup)' "$HERE/menu"
grep -q -xF 'cachyos CachyOS (needs Mesa with amdgpu-virtio)' "$HERE/menu"
grep -q -xF 'mint Linux Mint (manual Mesa setup)' "$HERE/menu"

run_menu linux desktop mint existing 302
expect_args linux --profile desktop --distro mint --vmid 302 --confirm
if grep -q '^guest ' "$HERE/menu"; then
    die "Automatic Mesa setup was offered for Linux Mint"
fi

run_menu linux desktop other new 303 ssd local:iso/installer.iso 6 8 96 vmbr0
expect_args create --vmid 303 --profile desktop --distro other --storage ssd \
    --iso local:iso/installer.iso --cores 6 --ram 8 --disk 96 --bridge vmbr0 --confirm

run_menu windows server new '' ssd media:iso/server.iso '' '' '' ''
expect_args create --vmid 305 --profile windows-server --storage ssd \
    --iso media:iso/server.iso --cores 2 --ram 4 --disk 64 --bridge none --confirm

run_menu windows server inspect '/srv/Windows Server.iso'
expect_args windows-server --iso '/srv/Windows Server.iso'
run_menu windows server gpu
expect_args setup-windows server
run_menu windows 11
expect_args setup-windows
if grep -q '^lxc ' "$HERE/menu"; then
    die "LXC was offered without dispatcher support"
fi

lxc_available=yes
run_menu lxc 405 /dev/dri/renderD129 104
expect_args lxc --ctid 405 --device /dev/dri/renderD129 --gid 104 --confirm

run_menu update
expect_args update
grep -q -xF 'update Update Guesthouse packages' "$HERE/menu"
grep -q -xF 'update-preview Preview package updates' "$HERE/menu"

run_menu update-preview
expect_args update --dry-run

printf 'Guest menu selection passed.\n'
