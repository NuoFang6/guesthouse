#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Usage: guesthouse-steam-quiet [on|off|status], as the desktop's account. The
# KWin script guesthouse-steam-quiet (on by default) minimizes Steam's windows
# 20 s after a game window opens and restores them when the last one closes:
# Steam's web helper, under FEX, draws its window at the screen's rate even
# behind the game, and a minimized one draws nothing. off keeps Steam as it is;
# on gives the script back. The setting is the account's own (~/.config/kwinrc);
# KWin takes it at once.
set -u
id=guesthouse-steam-quiet
write=$(command -v kwriteconfig6 || command -v kwriteconfig5 || true)
read=$(command -v kreadconfig6 || command -v kreadconfig5 || true)
need_plasma() {
	[ -n "$write" ] && [ -n "$read" ] && return 0
	echo "guesthouse-steam-quiet: kwriteconfig/kreadconfig not found (Plasma not installed)" >&2
	exit 1
}
reload() {
	gdbus call --session -d org.kde.KWin -o /KWin -m org.kde.KWin.reconfigure >/dev/null 2>&1 ||
		echo "guesthouse-steam-quiet: KWin did not answer; it takes the setting at the next sign-in"
}
case ${1:-status} in
on | off)
	need_plasma
	[ "$1" = on ] && v=true || v=false
	"$write" --file kwinrc --group Plugins --key "${id}Enabled" "$v" && reload
	echo "guesthouse-steam-quiet: $1" ;;
status)
	need_plasma
	v=$("$read" --file kwinrc --group Plugins --key "${id}Enabled" --default true)
	[ "$v" = false ] && echo "guesthouse-steam-quiet: off" || echo "guesthouse-steam-quiet: on" ;;
*) echo "usage: guesthouse-steam-quiet [on|off|status]" >&2; exit 2 ;;
esac
