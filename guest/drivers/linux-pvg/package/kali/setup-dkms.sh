#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Usage: systemctl start guesthouse-kosm-dkms.service
# The package upgrade path also uses --offline while dpkg holds its lock.
set -eu
version='@VERSION@'
name=guesthouse-kosm
lock_timeout=180
offline=0
if [ "${1:-}" = --offline ]; then
	offline=1
fi
grep -qsxE 'ID=(kali|"kali")' /etc/os-release || exit 0
[ "$(dpkg --print-architecture)" = arm64 ] || exit 0
grep -qsx PCI_ID=1AF4:10F1 /sys/bus/pci/devices/*/uevent || exit 0
[ -f "/usr/src/$name-$version/dkms.conf" ] || exit 1

export LC_ALL=C DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1

find_latest() {
	for image in /boot/vmlinuz-*+kali-arm64; do
		[ -f "$image" ] || continue
		release=${image#/boot/vmlinuz-}
		[ "$release" = '@ABI@' ] || echo "$release"
	done | sort -V | tail -1
}

wait_for_dpkg() {
	if command -v python3 >/dev/null; then
		python3 -c '
import errno, fcntl, os, sys, time
deadline = time.monotonic() + int(sys.argv[1])
for path in sys.argv[2:]:
    if not os.path.exists(path):
        continue
    fd = os.open(path, os.O_RDWR)
    try:
        while True:
            try:
                fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except OSError as err:
                if err.errno not in (errno.EACCES, errno.EAGAIN):
                    raise
                if time.monotonic() >= deadline:
                    sys.exit("Timed out waiting for " + path)
                time.sleep(1)
    finally:
        os.close(fd)
' "$lock_timeout" /var/lib/dpkg/lock-frontend /var/lib/dpkg/lock
	elif command -v fuser >/dev/null; then
		tries=0
		while fuser /var/lib/dpkg/lock-frontend /var/lib/dpkg/lock >/dev/null 2>&1; do
			tries=$((tries + 1))
			if [ "$tries" -ge "$lock_timeout" ]; then
				echo "Timed out waiting for dpkg lock" >&2
				return 1
			fi
			sleep 1
		done
	fi
}

# Only fetch build dependencies for an installed kernel. On a fresh ISO,
# installing the rolling headers metapackage would also upgrade the kernel.
latest=$(find_latest)
[ -n "$latest" ] || exit 0

if [ "$offline" -eq 0 ]; then
	wait_for_dpkg
	latest=$(find_latest)
	[ -n "$latest" ] || exit 0
fi

if [ -L "/var/lib/dkms/$name/$version/source" ] && modinfo -k "$latest" -n pvg >/dev/null 2>&1; then
	exit 0
fi

if [ "$offline" -eq 0 ] && { ! command -v dkms >/dev/null || [ ! -d "/lib/modules/$latest/build" ]; }; then
	apt-get -o Acquire::Retries=1 -o Acquire::http::Timeout=15 update
	set -- dkms "linux-headers-$latest"
	# Once the metapackage matches, let normal APT upgrades pull headers
	# in the same transaction as the kernel, before the next reboot.
	if apt-cache depends linux-headers-arm64 | awk '$1 == "Depends:" { print $2 }' | grep -qxF "linux-headers-$latest"; then
		set -- "$@" linux-headers-arm64
	fi
	apt-get -o "DPkg::Lock::Timeout=$lock_timeout" -o Acquire::http::Timeout=20 \
		--no-install-recommends --no-remove -y install "$@"
fi
if [ ! -L "/var/lib/dkms/$name/$version/source" ]; then
	dkms add -m "$name" -v "$version"
fi

# Also cover kernels installed before DKMS registration and package upgrades.
for build in /lib/modules/*+kali-arm64/build; do
	[ -d "$build" ] || continue
	release=${build%/build}
	release=${release##*/}
	[ "$release" != '@ABI@' ] || continue
	[ -e "/boot/vmlinuz-$release" ] || continue
	if modinfo -k "$release" -n pvg >/dev/null 2>&1; then
		continue
	fi
	dkms install -m "$name" -v "$version" -k "$release"
done

if [ "$offline" -eq 1 ] && [ ! -d "/lib/modules/$latest/build" ]; then
	exit 0
fi
modinfo -k "$latest" -n pvg
echo "Guesthouse graphics ready for $latest on next boot"
