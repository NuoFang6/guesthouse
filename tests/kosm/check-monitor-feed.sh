#!/bin/sh
# SPDX-License-Identifier: MIT
# Checks that the monitor reads what the drivers' writer writes: compiles guest/drivers/windows-pvg/kosm_monitor_feed.h's
# writer into a small program, lets it write a record, and has the panel's reader parse that file.
# Usage: sh tests/kosm/check-monitor-feed.sh   (on Linux or macOS, with cc and cargo)
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mesa=${1:-}
if [ -n "$mesa" ]; then
	cmp "$root/guest/drivers/windows-pvg/kosm_monitor_overlay.h" "$mesa/src/kosmickrisp/vulkan/kosm_monitor_overlay.h"
	cmp "$root/guest/drivers/windows-pvg/kosm_monitor_feed.h" "$mesa/src/kosmickrisp/vulkan/kosm_monitor_feed.h" ||
		{ echo "FAIL: Mesa's copy of kosm_monitor_feed.h differs" >&2; exit 1; }
fi
${CC:-cc} -std=c11 -Wall -Wextra -Werror -I "$root/guest/drivers/windows-pvg" -o "$work/writer" "$root/tests/kosm/monitor-feed.c"
${CC:-cc} -std=c11 -Wall -Wextra -Werror -I "$root/guest/drivers/windows-pvg" -o "$work/overlay" "$root/tests/kosm/monitor-overlay.c"
XDG_RUNTIME_DIR="$work" "$work/overlay"
pid=$(XDG_RUNTIME_DIR="$work" "$work/writer")
file=$work/kosmodrom/feed-$pid-1
[ "$(wc -c < "$file" | tr -d ' ')" = 10496 ] || { echo "FAIL: the record is not 10496 bytes" >&2; exit 1; }
[ "$(stat -c %a "$file" 2>/dev/null || stat -f %Lp "$file")" = 600 ] || { echo "FAIL: the record is not 0600" >&2; exit 1; }
if KOSM_MONITOR=0 XDG_RUNTIME_DIR="$work/off" "$work/writer" > /dev/null; then
	echo "FAIL: KOSM_MONITOR=0 still wrote a record" >&2; exit 1
fi
cd "$root"
KOSM_FEED_FILE=$file KOSM_FEED_PID=$pid cargo test --locked -q -p guesthouse-kosm-panel \
	monitor::feed::tests::the_drivers_writer_is_read -- --ignored --exact
echo "monitor feed: ok"
