#!/bin/sh
# Usage: sh stage.sh DEST LINUX_LTS_VERSION (e.g. 7.3.8-r0), then cd DEST && abuild -r
# SPDX-License-Identifier: GPL-2.0-or-later
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
dest=${1:?expected destination for the Alpine package sources}
kernel=${2:?expected linux-lts package version, e.g. 7.3.8-r0}
version=$(cat "$root/package/version.txt")
case "$version$kernel" in
	*[!0-9.r-]*) echo "Invalid driver or kernel version" >&2; exit 1 ;;
esac
echo "$kernel" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+-r[0-9]+$' || {
	echo "Expected linux-lts version such as 7.3.8-r0" >&2
	exit 1
}

mkdir -p "$dest"
dest=$(cd "$dest" && pwd)
# Take only sources, following the cursor header shared with the Windows driver.
# Keep version.txt in its usual place for the driver's debugfs build ID.
(
	cd "$root"
	# Keep macOS extended attributes out of the Alpine source archive.
	COPYFILE_DISABLE=1 tar --format=ustar -chzf "$dest/kosm.tar.gz" \
		driver/Makefile driver/*.c driver/*.h uapi/*.h LICENSE \
		package/version.txt
)
sed -e "s/@VERSION@/$version/g" -e "s/@KVER@/${kernel%-r*}/g" \
	-e "s/@KREL@/${kernel##*-r}/g" "$here/APKBUILD.in" > "$dest/APKBUILD"
(
	cd "$dest"
	echo 'sha512sums="'
	if command -v sha512sum >/dev/null; then
		sha512sum kosm.tar.gz
	else
		shasum -a 512 kosm.tar.gz
	fi
	echo '"'
) >> "$dest/APKBUILD"
