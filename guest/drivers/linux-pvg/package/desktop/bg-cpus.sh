#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Usage: guesthouse-bg-cpus [status|on|off|run [--] CMD [ARG...]]
# Controls the background housekeeping CPU quarantine (guesthouse-bg.slice).
set -eu

conf=${GUESTHOUSE_BG_CPUS_CONF:-/etc/guesthouse/bg-cpus.conf}
ENABLED=1
RESERVE_CPUS=auto
eff_reserve=0

read_conf() {
	ENABLED=1
	RESERVE_CPUS=auto
	[ -r "$conf" ] || return 0
	while IFS= read -r line || [ -n "$line" ]; do
		line=${line%%#*}
		case $line in
		*=*)
			k=$(printf '%s' "${line%%=*}" | tr -d ' \t\r')
			v=$(printf '%s' "${line#*=}" | tr -d ' \t\r"'\''')
			case $k in
			ENABLED) ENABLED=$v ;;
			RESERVE_CPUS) RESERVE_CPUS=$v ;;
			esac
			;;
		esac
	done < "$conf"
	reserve_lc=$(printf '%s' "$RESERVE_CPUS" | tr 'A-Z' 'a-z')
	case $reserve_lc in
	auto) RESERVE_CPUS=auto ;;
	''|*[!0-9]*) RESERVE_CPUS=auto ;;
	*)
		if [ "$RESERVE_CPUS" -lt 1 ]; then
			RESERVE_CPUS=auto
		fi
		;;
	esac
}

is_enabled() {
	lc=$(printf '%s' "$ENABLED" | tr 'A-Z' 'a-z')
	case $lc in
	0|off|false|no) return 1 ;;
	*) return 0 ;;
	esac
}

read_online() {
	if [ "${GUESTHOUSE_BG_CPUS_ONLINE+x}" = x ]; then
		online=$GUESTHOUSE_BG_CPUS_ONLINE
	else
		online=$(cat /sys/devices/system/cpu/online 2>/dev/null || true)
	fi
	online=$(printf '%s' "$online" | tr -d ' \t\r\n')
}

compute_bg_cpus() {
	total=0
	bg_cpus=
	eff_reserve=0
	[ -n "$online" ] || return 0
	set -f
	all_cpus=
	old_ifs=$IFS
	IFS=','
	for part in $online; do
		IFS=$old_ifs
		case $part in
		*-*)
			lo=${part%-*}
			hi=${part#*-}
			;;
		*)
			lo=$part
			hi=$part
			;;
		esac
		case $lo in ''|*[!0-9]*) IFS=','; continue ;; esac
		case $hi in ''|*[!0-9]*) IFS=','; continue ;; esac
		if [ "$lo" -le "$hi" ]; then
			c=$lo
			while [ "$c" -le "$hi" ]; do
				all_cpus="${all_cpus:+$all_cpus }$c"
				total=$((total + 1))
				c=$((c + 1))
			done
		fi
		IFS=','
	done
	IFS=$old_ifs
	if [ "$RESERVE_CPUS" = "auto" ]; then
		if [ "$total" -le 2 ]; then
			eff_reserve=$total
		elif [ "$total" -le 4 ]; then
			eff_reserve=$((total - 1))
		else
			eff_reserve=4
		fi
	else
		eff_reserve=$RESERVE_CPUS
	fi
	idx=0
	kept=
	for c in $all_cpus; do
		if [ "$idx" -ge "$eff_reserve" ]; then
			kept="${kept:+$kept }$c"
		fi
		idx=$((idx + 1))
	done
	rs=
	re=
	for c in $kept; do
		if [ -z "$rs" ]; then
			rs=$c
			re=$c
		elif [ "$c" -eq $((re + 1)) ]; then
			re=$c
		else
			if [ "$rs" -eq "$re" ]; then
				seg=$rs
			else
				seg="$rs-$re"
			fi
			bg_cpus="${bg_cpus:+$bg_cpus,}$seg"
			rs=$c
			re=$c
		fi
	done
	if [ -n "$rs" ]; then
		if [ "$rs" -eq "$re" ]; then
			seg=$rs
		else
			seg="$rs-$re"
		fi
		bg_cpus="${bg_cpus:+$bg_cpus,}$seg"
	fi
	set +f
}

write_conf() {
	new_enabled=$1
	dir=$(dirname "$conf")
	mkdir -p "$dir" 2>/dev/null || {
		echo "guesthouse-bg-cpus: cannot create $dir (run as root)" >&2
		exit 1
	}
	tmp="$conf.tmp.$$"
	if ! cat > "$tmp" <<EOF
# Guesthouse: background service CPU quarantine (guesthouse-bg.slice).
# Toggle with: guesthouse-bg-cpus on|off|status
ENABLED=$new_enabled
RESERVE_CPUS=$RESERVE_CPUS
EOF
	then
		rm -f "$tmp" 2>/dev/null || true
		echo "guesthouse-bg-cpus: cannot write $conf (run as root)" >&2
		exit 1
	fi
	mv -f "$tmp" "$conf" || {
		rm -f "$tmp" 2>/dev/null || true
		echo "guesthouse-bg-cpus: cannot update $conf (run as root)" >&2
		exit 1
	}
}

has_user_bus() {
	[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] && return 0
	[ -n "${XDG_RUNTIME_DIR:-}" ] && [ -S "$XDG_RUNTIME_DIR/bus" ] && return 0
	return 1
}

cmd=${1:-status}
case $cmd in
status)
	read_conf
	read_online
	compute_bg_cpus
	if is_enabled; then
		echo "enabled=yes"
		shown_bg=${bg_cpus:-unrestricted}
	else
		echo "enabled=no"
		shown_bg=unrestricted
	fi
	echo "online=${online:-unknown} ($total vCPUs)"
	if [ "$RESERVE_CPUS" = "auto" ]; then
		echo "reserve=auto (effective $eff_reserve)"
	else
		echo "reserve=$RESERVE_CPUS"
	fi
	echo "bg_cpus=$shown_bg"
	if command -v systemctl >/dev/null 2>&1; then
		sys_live=$(systemctl show -p AllowedCPUs --value guesthouse-bg.slice 2>/dev/null || true)
		echo "system_allowed_cpus=${sys_live:-unrestricted}"
		if has_user_bus; then
			usr_live=$(systemctl --user show -p AllowedCPUs --value guesthouse-bg.slice 2>/dev/null || true)
			echo "user_allowed_cpus=${usr_live:-unrestricted}"
		fi
	fi
	;;
on)
	read_conf
	read_online
	compute_bg_cpus
	write_conf 1
	if command -v systemctl >/dev/null 2>&1; then
		systemctl daemon-reload || true
		systemctl set-property --runtime guesthouse-bg.slice "AllowedCPUs=$bg_cpus" || true
		if has_user_bus; then
			systemctl --user daemon-reload >/dev/null 2>&1 || true
			systemctl --user set-property --runtime guesthouse-bg.slice "AllowedCPUs=$bg_cpus" >/dev/null 2>&1 || true
		fi
	fi
	echo "guesthouse-bg-cpus: on (${bg_cpus:-unrestricted})"
	;;
off)
	read_conf
	write_conf 0
	if command -v systemctl >/dev/null 2>&1; then
		systemctl daemon-reload || true
		systemctl set-property --runtime guesthouse-bg.slice AllowedCPUs= || true
		if has_user_bus; then
			systemctl --user daemon-reload >/dev/null 2>&1 || true
			systemctl --user set-property --runtime guesthouse-bg.slice AllowedCPUs= >/dev/null 2>&1 || true
		fi
	fi
	echo "guesthouse-bg-cpus: off (unrestricted)"
	;;
run)
	shift
	[ "${1:-}" = "--" ] && shift
	if [ $# -eq 0 ]; then
		echo "usage: guesthouse-bg-cpus run [--] CMD [ARG...]" >&2
		exit 2
	fi
	exec systemd-run --user --scope --slice=guesthouse-bg.slice -- "$@"
	;;
*)
	echo "usage: guesthouse-bg-cpus [status|on|off|run [--] CMD [ARG...]]" >&2
	exit 2
	;;
esac
