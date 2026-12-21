#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: systemctl start guesthouse-kosm.service on the first disk boot.
set -eu

stage=/var/lib/guesthouse-kosm
units=/etc/systemd/system
cd "$stage"
grep -qsxE 'ID=(kali|"kali")' /etc/os-release || exit 0
[ "$(dpkg --print-architecture)" = arm64 ] || exit 0
grep -qsx PCI_ID=1AF4:10F1 /sys/bus/pci/devices/*/uevent || exit 0
release=$(uname -r)
case "$release" in
	*+kali-arm64) ;;
	*) echo "Unsupported Guesthouse graphics kernel: $release"; exit 0 ;;
esac

# Keep the service enabled on failure. The display manager only waits for
# this attempt to finish and can still use the EFI framebuffer.
trap 'echo "Guesthouse graphics setup incomplete, will retry next boot" >&2' EXIT
set -- guesthouse-kosm-kmod.deb guesthouse-kosm-mesa.deb
sums=$(sha256sum "$@")
printf '%s\n' "$sums" | cmp - SHA256SUMS

# Accept only a transaction containing the two bundled packages. A missing
# dependency on a minimal system must leave its existing packages alone.
export LC_ALL=C DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
plan=$(apt-get --simulate --no-download --no-install-recommends --no-remove install "./$1" "./$2")
echo "$plan" | awk '
	/^(Inst|Conf|Remv) / && $2 !~ /^guesthouse-kosm-(kmod|mesa)(:arm64)?$/ {
		print "Unexpected package change: " $0
		exit 1
	}'

# A helper built on another distribution can require newer symbol versions
# even when the package names match. Check before changing the boot display.
check_icd() (
	check=$(mktemp -d)
	trap 'rm -rf "$check"' EXIT
	dpkg-deb -x ./guesthouse-kosm-mesa.deb "$check"
	lib=$check/opt/kosm-mesa/lib
	result=$(LD_LIBRARY_PATH="$lib" ldd -r "$lib/libvulkan_kosmickrisp.so" 2>&1) ||
		{ echo "$result" >&2; exit 1; }
	case "$result" in
		*"not found"*|*"undefined symbol"*) echo "$result" >&2; exit 1 ;;
	esac
)
check_icd
# With --no-download APT can lose the local archive paths during installation.
# Use dpkg for the two verified archives. It never fetches other packages.
dpkg --install "$1" "$2"

display_ready() {
	for dev in /sys/bus/pci/drivers/pvg/*; do
		grep -qsx up "$dev/kosm" || continue
		for card in "$dev"/drm/card*/dev; do
			[ ! -f "$card" ] || return 0
		done
	done
	return 1
}
udevadm control --reload
if [ "$release" != 7.1.5+kali-arm64 ] && ! modinfo -k "$release" pvg >/dev/null 2>&1; then
	# A network install can already have a newer kernel. Hand over to
	# the packaged service and leave the running EFI display intact.
	systemctl is-enabled --quiet guesthouse-kosm-dkms.service
	echo "Guesthouse graphics pending DKMS build for $release and reboot"
else
	modprobe pvg
	udevadm settle --timeout=10
	display_ready || { echo "Kosmodrom has no active display" >&2; exit 1; }
	echo "Guesthouse graphics ready on $release"
fi
rm -f "$units/multi-user.target.wants/guesthouse-kosm.service" "$units/guesthouse-kosm.service"
rm -f "$@" SHA256SUMS install.sh
cd /
rmdir "$stage"
trap - EXIT
