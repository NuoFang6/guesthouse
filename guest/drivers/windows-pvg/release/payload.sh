#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Lays out what the graphics driver's setup program installs in a Windows guest (the payload of
# windows/setup built with its `guest` feature), from files that are ALREADY SIGNED. It signs
# nothing, holds no key and uploads nothing: it copies the files into the shape setup.ps1 expects
# and stops. The setup program is then packed around the folder:
#   guesthouse-setup --pack --exe BARE_EXE --payload OUT_DIR --version VERSION --out SETUP_EXE
#
# Usage: payload.sh SIGNED_DIR OUT_DIR
#   SIGNED_DIR  holds the driver's files as the release build signed them (ruxnwddm-full.inf, its
#               catalog and every file the INF names), GuesthouseResize.exe (built from
#               GuesthouseResize.csproj), ruxnmft.dll, ruxnmft32.dll and optionally
#               guesthouse-kosm-panel.exe, uninstall.exe, and kosmbus/ (kosmbus.cat plus
#               the five signed Kosm-Bus INF/SYS pairs).
#               With ruxn-driver.cer, the PUBLIC certificate, the package is a test-signed one and
#               setup.ps1 trusts it and turns test signing on; without it the catalog must be
#               Microsoft's.
#   OUT_DIR     is made new:
#                 setup.ps1                 from beside this script
#                 GuesthouseResize.exe
#                 uninstall.exe             when SIGNED_DIR has one
#                 driver\                   the INF, the catalog, the INF's files, the certificate
#                 kosmbus\                  optional Kosm-Bus catalog, INFs, and signed .sys files
#                 Kosmodrom\guesthouse-kosm-panel.exe
#                 media\ruxnmft*.dll        ARM64X and x86
#                 LICENSE ...               the licences beside the driver's source
# It prints the version (the first three numbers of the INF's DriverVer) on its last line.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
signed=${1:?usage: payload.sh SIGNED_DIR OUT_DIR}
out=${2:?usage: payload.sh SIGNED_DIR OUT_DIR}
die() {
	echo "payload.sh: $*" >&2
	exit 1
}

# A package never carries a private key, whoever made it.
for file in "$signed"/*; do
	case $(basename "$file" | tr '[:upper:]' '[:lower:]') in
	*.pfx | *.p12 | *.pvk | *.key | *.snk) die "$file looks like a private key. A package carries the public certificate only." ;;
	esac
done

for media in ruxnmft.dll ruxnmft32.dll; do
	[ -s "$signed/$media" ] || die "$signed/$media is missing (ruxnmft/build.sh)."
done
inf=$signed/ruxnwddm-full.inf
[ -f "$inf" ] || die "$inf is not there."
[ -f "$signed/ruxnwddm-full.cat" ] || die "$signed/ruxnwddm-full.cat is not there: the catalog is made and signed before this."
[ -f "$signed/GuesthouseResize.exe" ] || die "$signed/GuesthouseResize.exe is not there (dotnet build -c Release GuesthouseResize.csproj)."

# The files the INF copies: the names on the left of [SourceDisksFiles].
names=$(awk '
	/^\[/ { on = (tolower($0) ~ /^\[sourcedisksfiles\]/) ; next }
	on && /=/ { sub(/[ \t]*=.*/, ""); gsub(/[ \t\r]/, ""); if ($0 != "" && $0 !~ /^;/) print }
' "$inf")
[ -n "$names" ] || die "$inf names no files in [SourceDisksFiles]."

# DriverVer = 11/26/2026,0.3.39.0 -> 0.3.39
version=$(sed -n 's/^DriverVer *= *[0-9/]*, *\([0-9]*\.[0-9]*\.[0-9]*\)\..*/\1/p' "$inf" | head -n 1)
case $version in
[0-9]*.[0-9]*.[0-9]*) ;;
*) die "the INF's DriverVer gives no version of three numbers: '$version'." ;;
esac

[ ! -e "$out" ] || die "$out is there already; name a new folder."
mkdir -p "$out/driver"
cp "$here/setup.ps1" "$out/setup.ps1"
cp "$signed/GuesthouseResize.exe" "$out/GuesthouseResize.exe"
cp "$inf" "$signed/ruxnwddm-full.cat" "$out/driver/"
for name in $names; do
	[ -f "$signed/$name" ] || die "the INF names $name, and $signed/$name is not there."
	cp "$signed/$name" "$out/driver/$name"
done
if [ -f "$signed/ruxn-driver.cer" ]; then
	cp "$signed/ruxn-driver.cer" "$out/driver/ruxn-driver.cer"
fi
if [ -d "$signed/kosmbus" ]; then
	for file in "$signed/kosmbus"/*; do
		[ -e "$file" ] || continue
		case $(basename "$file" | tr '[:upper:]' '[:lower:]') in
		*.pfx | *.p12 | *.pvk | *.key | *.snk) die "$file looks like a private key. A package carries the public certificate only." ;;
		esac
	done
	mkdir -p "$out/kosmbus"
	[ -s "$signed/kosmbus/kosmbus.cat" ] || die "$signed/kosmbus/kosmbus.cat is missing or empty."
	cp "$signed/kosmbus/kosmbus.cat" "$out/kosmbus/kosmbus.cat"
	for drv in kosmbus kosminput kosmstream kosmnet kosmaudio; do
		for ext in inf sys; do
			src_file=$signed/kosmbus/$drv.$ext
			[ -s "$src_file" ] || die "$src_file is missing or empty."
			cp "$src_file" "$out/kosmbus/$drv.$ext"
		done
	done
fi
# The uninstaller made at the build (guesthouse-setup --pack --uninstaller), so that it is signed:
# the setup puts it over the one it writes at the install, which no signature covers.
if [ -f "$signed/uninstall.exe" ]; then
	cp "$signed/uninstall.exe" "$out/uninstall.exe"
fi
mkdir -p "$out/media"
cp "$here/media.ps1" "$out/"
cp "$signed/ruxnmft.dll" "$signed/ruxnmft32.dll" "$out/media/"
if [ -f "$signed/guesthouse-kosm-panel.exe" ]; then
	mkdir -p "$out/Kosmodrom"
	cp "$signed/guesthouse-kosm-panel.exe" "$out/Kosmodrom/guesthouse-kosm-panel.exe"
fi
for licence in LICENSE LICENSE-LGPL-2.1 LICENSE-LLVM; do
	if [ -f "$here/../$licence" ]; then cp "$here/../$licence" "$out/$licence"; fi
done

echo "payload.sh: $(find "$out" -type f | wc -l | tr -d ' ') files for $version in $out" >&2
echo "$version"
