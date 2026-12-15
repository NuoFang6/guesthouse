#!/bin/sh
# Offline CLI checks. No guest, package manager or setup payload needed.
set -eu
helper=$(dirname -- "$0")/../../packaging/proxmox/guesthouse-pve-guest.sh
preview=$(sh "$helper" --profile desktop --distro fedora)
echo "$preview" | grep -q 'Dry run'
echo "$preview" | grep -q 'dnf5'
echo "$preview" | grep -q 'Keep the existing desktop'
for distro in ubuntu debian; do
    preview=$(sh "$helper" --profile server --distro "$distro" --dry-run)
    echo "$preview" | grep -q deb-src
    echo "$preview" | grep -q 'No desktop'
done
for distro in arch cachyos; do
    sh "$helper" --profile server --distro "$distro" | grep -q 'No Arch rebuild'
done
if sh "$helper" --profile server --distro opensuse >/dev/null 2>&1 ||
    sh "$helper" --profile windows-server --distro fedora >/dev/null 2>&1 ||
    sh "$helper" --profile server --distro fedora --dry-run --preflight >/dev/null 2>&1 ||
    sh "$helper" --profile server --distro fedora --dry-run --apply >/dev/null 2>&1; then
    echo 'Unexpectedly accepted an unsupported distro or conflicting modes.' >&2
    exit 1
fi
