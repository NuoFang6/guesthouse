#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# At boot, activates the paravirtual host-swap virtio-blk device when present,
# disables zram0 so swapped pages go directly to the host's compressed memory
# pool instead of double-compressing in guest RAM, and sets vm.page-cluster=2
# (4 x 4 KiB = 16 KiB, matching Apple Silicon host pages).
set -eu

dev=/dev/disk/by-id/virtio-guesthouse-swap
if [ ! -b "$dev" ] && [ -n "$(find /sys/block -maxdepth 1 -name 'vd*' 2>/dev/null)" ]; then
	udevadm settle --timeout=5 2>/dev/null || true
fi
if [ ! -b "$dev" ]; then
	exit 0
fi

real=$(readlink -f "$dev" 2>/dev/null || printf '%s' "$dev")
if ! grep -q "^${real}[[:space:]]" /proc/swaps 2>/dev/null; then
	mkswap -f "$dev"
	swapon --discard=pages --priority=100 "$dev"
fi
# Mask dev-zram0.swap for this boot only (/run) so later services pulling
# swap.target (e.g. user@.service on login) do not re-activate zram0.
if command -v systemctl >/dev/null 2>&1; then
	systemctl mask --runtime --now dev-zram0.swap 2>/dev/null || true
fi
swapoff /dev/zram0 2>/dev/null || true
sysctl -w vm.page-cluster=2
