#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Usage: sh stage.sh MESA_REPO wayland-protocols-1.50.tar.xz OUT
# OUT is the directory to copy to an Alpine aarch64 builder for abuild.
set -eu
[ "$#" = 3 ] || { sed -n '3,4p' "$0" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
package=$(cd "$here/../.." && pwd)
root=$(cd "$package/../../../.." && pwd)
. "$package/lib.sh"
pin=$(pvg_kosm_pin "$root")
sh "$root/mac/build-kosm-host.sh" --source-tree "$1" >/dev/null
[ "$(pvg_sha256 "$2")" = "$PVG_PROTOCOLS_SHA256" ] || {
	echo "stage.sh: wrong wayland-protocols archive" >&2
	exit 1
}
mkdir -p "$3"
out=$(cd "$3" && pwd)
git -C "$1" archive --prefix=mesa/ -o "$out/mesa-$pin.tar.gz" "$pin" \
	VERSION meson.build meson.options bin build-support include licenses docs/license.rst src subprojects
cp "$2" "$out/wayland-protocols-1.50.tar.xz"
set -- kosm.sh 10-guesthouse-kosm.conf 20-guesthouse-kosm.conf xfwm4.xml \
	guesthouse-xfce.initd guesthouse-udev.initd push-descriptor-template.patch
for file do
	cp "$here/$file" "$out/"
done
sed -e "s/^pkgver=.*/pkgver=$(cat "$package/version.txt")/" \
	-e "s/^_commit=.*/_commit=$pin/" "$here/APKBUILD.in" > "$out/APKBUILD"
(
	cd "$out"
	echo 'sha512sums="'
	set -- "mesa-$pin.tar.gz" wayland-protocols-1.50.tar.xz "$@"
	if command -v sha512sum >/dev/null; then
		sha512sum "$@"
	else
		shasum -a 512 "$@"
	fi
	echo '"'
) >> "$out/APKBUILD"
