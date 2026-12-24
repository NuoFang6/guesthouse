#!/bin/sh
# Run by Debian's installer once it has installed (preseed.cfg's late_command): trixie-backports'
# kernel, which GPU-PV's module builds on, then install.sh as on the other releases.
# Usage: late.sh FILES_DISK TARGET
set -eu
# in-target writes what it runs into the installer's syslog, not here: on a failure, its end.
trap 'status=$?; [ $status -eq 0 ] || { echo "guesthouse: late.sh failed ($status); the installer'"'"'s log ends:"; tail -n 60 /var/log/syslog; }' EXIT
files=$1
target=$2
release=$(. "$target/etc/os-release" && echo "$VERSION_CODENAME")
# The installer's disc as a source, if the answer file's setting left one (seen: apt-get update fails).
sed -i 's/^deb cdrom:/# deb cdrom:/' "$target/etc/apt/sources.list" 2>/dev/null || true
echo "deb http://deb.debian.org/debian $release-backports main" > "$target/etc/apt/sources.list.d/backports.list"
in-target env DEBIAN_FRONTEND=noninteractive apt-get update -q
# The headers bring a newer libelf1t64 with them. gdb, which Plasma needs, takes a library that has to be of the
# very same version, and apt doesn't look for that in backports by itself (seen).
in-target env DEBIAN_FRONTEND=noninteractive apt-get install -y -q -t "$release-backports" \
    linux-image-amd64 linux-headers-amd64 libdebuginfod1t64
# Root's password from the answer file is nobody's: locked, as on Ubuntu.
in-target passwd --lock root
sh "$files/guesthouse/install.sh" "$files" "$target"
