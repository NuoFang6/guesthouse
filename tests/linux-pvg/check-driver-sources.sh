#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Checks of the Linux graphics driver's sources that need no kernel.
#
# A mode change keeps the current picture through a synthetic disconnect,
# while real disable, DPMS and an abandoned reconnect still blank.
#
# Usage: check-driver-sources.sh
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
fail=0

# The lines of a function: from its opening line to the closing brace at column 0.
body() {
	awk -v start="$1" 'index($0, start) == 1 {on = 1} on {print} on && /^}/ {exit}' "$file"
}

# Exercise the driver's blank/enable callbacks on a stand-in scanout. The
# DRM events and scanout operations are the only parts that need a device.
file=$root/guest/drivers/linux-pvg/driver/pvg_hotplug.c
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
	cat "$root/tests/linux-pvg/resize-fixture.h"
	body 'bool pvg_hotplug_defer_blank('
	body 'int pvg_hotplug_enable('
	body 'static void pvg_end_replug('
	file=$root/guest/drivers/linux-pvg/driver/pvg_kms.c
	body 'static void pvg_crtc_atomic_disable('
	cat "$root/tests/linux-pvg/resize-cases.c"
} > "$tmp/resize.c"
"${CC:-cc}" -std=c11 -Wall -Werror "$tmp/resize.c" -o "$tmp/resize"
"$tmp/resize"

[ "$fail" = 0 ] && echo "ok"
exit "$fail"
