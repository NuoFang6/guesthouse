#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
#
# Builds Guesthouse Tools' setup on Linux, unsigned, from this tree, and puts it beside the guest's files as
# guesthouse-tools-setup.exe, where the app takes it for the install disc (linux/app-core's install.rs).
# packaging/build-release.sh runs it for every build without GUESTHOUSE_TOOLS; a build of the repo runs
# it by hand, once and after a change to what the guest gets:
#   guest/windows-tools/unsigned.sh guest/windows [DRIVER_DIR]
#
# Usage: unsigned.sh GUEST_DIR [DRIVER_DIR]
#   GUEST_DIR   the guest's files: guest/windows in the repo, the stage's guest/ in a release. What it lacks of
#               guesthouse-guest.exe and nvapi64.dll is built into it first; guesthouse-guest-app.exe goes
#               in the setup when it is there.
#   DRIVER_DIR  holds the display driver's build, GuesthouseDisplay.dll and .inf and maybe a catalog
#               (guest/drivers/windows-display/BUILDING.md), which needs Windows to build. Without it the
#               setup installs the rest, and Windows stays on its basic display.
# Or: unsigned.sh shaders OUT_DIR, which compiles GPUI's Direct3D 11 shaders into OUT_DIR, for a build
# of a GPUI program for Windows off Windows. It fails without vkd3d-compiler (package vkd3d), and with
# one before 1.19, which can't compile them. GUESTHOUSE_GPUI_SHADERS names a folder already holding them.
#
# The setup is windows/setup with its `tools` feature, which draws its pages with GPUI. Without
# vkd3d-compiler its shaders are GPUI's placeholders: the install disc runs it with --silent, which
# shows no page, and so does any run with --silent; its pages show nothing. It signs nothing, holds no
# key and uploads nothing.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
target=x86_64-pc-windows-gnu
built=${CARGO_TARGET_DIR:-$repo/target}
setup=guesthouse-tools-setup.exe
die() {
	echo "unsigned.sh: $*" >&2
	exit 1
}

# GPUI takes its Direct3D 11 shaders compiled: fxc.exe does that only on Windows, so vkd3d's compiler
# makes the same objects from GPUI's own HLSL, for the same profile and entry points as GPUI's build
# script names.
shaders() {
	command -v vkd3d-compiler >/dev/null || return 1
	hlsl=$(cd "$repo" && cargo metadata --locked --format-version 1 --filter-platform "$target" |
		python3 -c 'import json, sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"] == "gpui_renderer_d3d11"))')
	hlsl="$(dirname "$hlsl")/src/shaders.hlsl"
	[ -f "$hlsl" ] || die "GPUI's shaders aren't at $hlsl."
	mkdir -p "$1"
	for module in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
		vkd3d-compiler -x hlsl -b dxbc-tpf -p vs_4_1 -e "${module}_vertex" -o "$1/${module}_vs.cso" "$hlsl" ||
			die "GPUI's shader ${module}_vertex didn't compile."
		vkd3d-compiler -x hlsl -b dxbc-tpf -p ps_4_1 -e "${module}_fragment" -o "$1/${module}_ps.cso" "$hlsl" ||
			die "GPUI's shader ${module}_fragment didn't compile."
	done
}

if [ "${1:-}" = shaders ]; then
	shaders "${2:?usage: unsigned.sh shaders OUT_DIR}" || die "there is no vkd3d-compiler (package vkd3d)."
	exit 0
fi
guest=${1:?usage: unsigned.sh GUEST_DIR [DRIVER_DIR]}
driver=${2:-}
[ -d "$guest" ] || die "$guest is not a folder."
guest=$(cd "$guest" && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml" | head -n 1)
[ -n "$version" ] || die "$repo/Cargo.toml names no version."

# A Windows program of this workspace, built and stripped into a file.
windows_program() { # package, file name, where
	(cd "$repo" && cargo build --release --locked --target "$target" -p "$1") || die "$1 didn't build for Windows."
	x86_64-w64-mingw32-strip -o "$3" "$built/$target/release/$2"
}

[ -s "$guest/guesthouse-guest.exe" ] ||
	windows_program guesthouse-guest guesthouse-guest.exe "$guest/guesthouse-guest.exe"
[ -s "$guest/nvapi64.dll" ] ||
	"$repo/guest/nvapi-shim/nvapi-shim.sh" "$guest/nvapi64.dll" || die "The NVAPI wrapper didn't build."

work=$(mktemp -d "${TMPDIR:-/tmp}/guesthouse-tools.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/build"
windows_program guesthouse-screen-helper guesthouse-screen-helper.exe "$work/build/guesthouse-screen-helper.exe"
for name in guesthouse-guest.exe guesthouse-guest-app.exe nvapi64.dll; do
	[ ! -f "$guest/$name" ] || cp "$guest/$name" "$work/build/"
done
if [ -n "$driver" ]; then
	for name in GuesthouseDisplay.dll GuesthouseDisplay.inf GuesthouseDisplay.cat; do
		[ ! -f "$driver/$name" ] || cp "$driver/$name" "$work/build/"
	done
fi

# The setup program, and the packer for this machine, which is the same crate built for it. Its shaders
# are the ones a release compiled before this (GUESTHOUSE_GPUI_SHADERS), or made here.
compiled=${GUESTHOUSE_GPUI_SHADERS:-}
if [ -n "$compiled" ] || { compiled=$work/shaders && shaders "$compiled"; }; then
	(cd "$repo" && GPUI_SHADERS_DIR="$compiled" cargo build --release --locked --target "$target" \
		-p guesthouse-installer-windows --features tools) || die "Guesthouse Tools' setup didn't build."
else
	echo "unsigned.sh: no vkd3d-compiler (package vkd3d): the setup's pages show nothing, and --silent needs none" >&2
	(cd "$repo" && CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true cargo build --release --locked --target "$target" \
		-p guesthouse-installer-windows --features tools) || die "Guesthouse Tools' setup didn't build."
fi
x86_64-w64-mingw32-strip -o "$work/setup.exe" "$built/$target/release/guesthouse-setup.exe"
(cd "$repo" && cargo build --release --locked -p guesthouse-installer-windows) || die "The packer didn't build."

"$here/payload.sh" "$work/build" "$work/payload"
"$built/release/guesthouse-setup" --pack --exe "$work/setup.exe" --payload "$work/payload" --version "$version" \
	--out "$work/$setup" || die "Guesthouse Tools' setup didn't pack."
"$built/release/guesthouse-setup" --check "$work/$setup" >/dev/null || die "The packed setup doesn't read back."
mv "$work/$setup" "$guest/$setup"
echo "unsigned.sh: $guest/$setup, unsigned, $version" >&2
