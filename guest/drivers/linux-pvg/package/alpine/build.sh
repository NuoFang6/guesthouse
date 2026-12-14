#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Usage: sh guest/drivers/linux-pvg/package/alpine/build.sh OUT
# Run as root inside a fresh, disposable Alpine 3.25 aarch64 build container.
# The APKs, their public key and index go to OUT/3.25/aarch64.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../../../.." && pwd)
. "$here/../lib.sh"
out=${1:?expected output folder}/3.25/aarch64
case "$(cat /etc/alpine-release)-$(apk --print-arch)-$(id -u)" in
	3.25.*-aarch64-0) ;;
	*) echo "Requires a fresh Alpine 3.25 aarch64 container" >&2; exit 1 ;;
esac
mkdir -p "${out%/*}"
mkdir "$out"
apk add --update-cache alpine-sdk curl linux-lts-dev tar
kernel=$(apk list --installed linux-lts-dev | sed -n 's/^linux-lts-dev-\([^ ]*\) .*/\1/p')
pin=$(pvg_kosm_pin "$root")
test -n "$pin"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
pvg_fetch_mesa "$work/mesa" "$pin"
pvg_fetch_protocols "$work/wayland-protocols-1.50.tar.xz"

# Keep the private key in the build container. Each app carries just the
# public key that verifies its own APKs.
adduser -D builder
addgroup builder abuild
home=/home/builder
sh "$here/kmod/stage.sh" "$home/aports/kmod" "$kernel"
sh "$here/mesa/stage.sh" "$work/mesa" "$work/wayland-protocols-1.50.tar.xz" "$home/aports/mesa"
chown -R builder:builder "$home/aports"
su - builder -c 'abuild-keygen -an'
cp "$home"/.config/abuild/*.rsa.pub /etc/apk/keys/
# abuild resolves dependencies against its local repository even for
# the first package in a clean container.
repo=$home/.local/share/abuild/aports/aarch64
su - builder -c "mkdir -p '$repo' && cd '$repo' && apk index -o APKINDEX.tar.gz && abuild-sign -q APKINDEX.tar.gz"
su - builder -c 'cd aports/kmod && abuild -r'
su - builder -c 'cd aports/mesa && abuild -r'
cp "$home"/.config/abuild/*.rsa.pub "$out/"
set -- "$repo"/guesthouse-kosm-lts-[0-9]*.apk "$repo"/guesthouse-kosm-mesa-[0-9]*.apk \
	"$repo"/guesthouse-kosm-mesa-openrc-[0-9]*.apk
test "$#" -eq 3
apk verify --keys-dir "$out" "$@"
cp "$@" "$repo/APKINDEX.tar.gz" "$out/"
(cd "$out" && sha256sum ./*.apk ./*.rsa.pub APKINDEX.tar.gz > SHA256SUMS)
