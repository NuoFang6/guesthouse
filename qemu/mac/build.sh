#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Builds the QEMU the Mac host runs. It fetches QEMU at one commit from QEMU's own git, checks the
# commit and its tree against the hashes below, puts the patches in patches/ on it in order, and
# builds only what the Mac host needs: qemu-system-aarch64 on Hypervisor.framework, with CoreAudio
# for a machine's sound, and the arm64 firmware. It writes them into a helpers folder laid out as mac/nightly.sh --helpers takes it:
#
#   qemu-system-aarch64   with pvg-fwd and kosm-bus-pci; goes to Contents/Helpers
#   guesthouse-fsd        sandboxed Linux folder service (omit with QEMU_VIRTIOFS=disabled)
#   Frameworks/           the libraries it links that macOS doesn't have, found through its rpaths
#                         both in the app (../Frameworks) and in this folder (Frameworks)
#   Resources/qemu/       the firmware (edk2-aarch64-code.fd and edk2-aarch64-vars.fd), where a
#                         QEMU in the app finds it; licences/, with QEMU's, the firmware's and the
#                         libraries'; and SOURCE.txt, which says what was built from where
#
# mac/build-pvg-host.sh and mac/rmhost/build.sh put their programs in the same folder.
#
#   sh qemu/mac/build.sh [--helpers FOLDER] [--work FOLDER] [--configure-only]
#
# The helpers go to target/mac-helpers and the work to target/qemu-mac unless told otherwise. It
# needs the Xcode command line tools, Python 3, ninja and pkg-config, and glib and pixman where
# pkg-config finds them; on a GitHub-hosted Mac, `brew install glib pixman libusb ninja pkgconf`. libslirp,
# for the machines' network, is pkg-config's if there is one, and otherwise QEMU's own subproject,
# which QEMU's build fetches at the commit QEMU pins. QEMU_SLIRP=disabled builds without a network.
# The work folder takes about 700 MB. Set QEMU_LIBUSB=enabled|disabled|auto (default: auto when
# pkg-config finds libusb-1.0) for host USB passthrough, and --enable-tpm is always on for vTPM.
# Set KOSM_BUS_HOST_LIB=/path/to/libkosm_bus_host.a to reuse a prebuilt Kosm-Bus host archive
# instead of running cargo, or QEMU_KOSM_BUS=disabled to build without kosm-bus-pci.
set -eu

# QEMU v11.2.0 (2026-12-16), which all 24 Mac host patches apply cleanly on.
QEMU_URL=https://gitlab.com/qemu-project/qemu.git
QEMU_COMMIT=88504569ca0b866453260fbc01f7990bbbf40b47
QEMU_TREE=29199f00b05fbcda4a907e71076e42b8f9202a23

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out=$repo/target/mac-helpers
work=$repo/target/qemu-mac
configure_only=no
while [ $# -gt 0 ]; do
    case $1 in
        --helpers) out=${2:?--helpers wants a folder}; shift 2 ;;
        --work) work=${2:?--work wants a folder}; shift 2 ;;
        --configure-only) configure_only=yes; shift ;;
        -h | --help) sed -n '3,/^set -eu$/ { /^#/p; }' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "build.sh: unknown argument $1" >&2; exit 2 ;;
    esac
done
virtiofs=${QEMU_VIRTIOFS:-enabled}
case "$virtiofs" in
    enabled|disabled) ;;
    *) echo "build.sh: unknown QEMU_VIRTIOFS=$virtiofs (want enabled|disabled)" >&2; exit 2 ;;
esac
kosm_bus=${QEMU_KOSM_BUS:-enabled}
case "$kosm_bus" in
    enabled|disabled) ;;
    *) echo "build.sh: unknown QEMU_KOSM_BUS=$kosm_bus (want enabled|disabled)" >&2; exit 2 ;;
esac
[ "$(uname -s)" = Darwin ] || { echo "build.sh: QEMU for the Mac host builds on a Mac" >&2; exit 1; }
for tool in git python3 ninja pkg-config xcrun; do
    command -v "$tool" >/dev/null || { echo "build.sh: $tool is missing" >&2; exit 1; }
done
for library in glib-2.0 pixman-1; do
    pkg-config --exists "$library" || { echo "build.sh: pkg-config finds no $library" >&2; exit 1; }
done
mkdir -p "$work"
work=$(cd "$work" && pwd)
src=$work/qemu
build=$work/build

# A patch's subject, with the lines it was wrapped onto put back together.
subject() {
    awk '/^Subject: / { s = substr($0, 10); on = 1; next } on && /^ / { s = s $0; next } on { print s; exit }' "$1"
}

# --- Fetch and check ---------------------------------------------------------------------------
# Only the one commit is fetched. A commit's hash covers its tree and every file in it, so the two
# checks below do what a checksum on a tarball would.
if [ ! -d "$src/.git" ]; then
    git init -q "$src"
fi
if [ "$(git -C "$src" rev-parse -q --verify "$QEMU_COMMIT^{commit}" 2>/dev/null)" != "$QEMU_COMMIT" ]; then
    echo "fetching QEMU $QEMU_COMMIT from $QEMU_URL"
    git -C "$src" fetch -q --depth 1 "$QEMU_URL" "$QEMU_COMMIT"
fi
# A tree left by an earlier run goes back to the commit as fetched. It is this script's own folder.
git -C "$src" checkout -q -f --detach "$QEMU_COMMIT"
git -C "$src" clean -q -fdx
[ "$(git -C "$src" rev-parse HEAD)" = "$QEMU_COMMIT" ] || { echo "build.sh: not the commit asked for" >&2; exit 1; }
[ "$(git -C "$src" rev-parse 'HEAD^{tree}')" = "$QEMU_TREE" ] || { echo "build.sh: QEMU's tree is not the one expected" >&2; exit 1; }
echo "QEMU $(cat "$src/VERSION") at $QEMU_COMMIT, checked"

# --- Patch -------------------------------------------------------------------------------------
for patch in "$here"/patches/*.patch; do
    echo "applying $(basename "$patch"): $(subject "$patch")"
    git -C "$src" apply --whitespace=nowarn "$patch"
done
if [ "$virtiofs" = enabled ]; then
    echo "adding experimental guesthouse-fs-pci"
    cp "$here/virtiofs/guesthouse-fs.c" "$here/virtiofs/guesthouse-fs-io.h" \
       "$here/virtiofs/guesthouse-fs-watch.c" "$here/virtiofs/guesthouse-fs-watch.h" \
       "$here/virtiofs/wire.h" "$src/hw/virtio/"
    # Register with the PCI source set on this QEMU pin.
    python3 - "$src/hw/virtio/meson.build" <<'PY'
from pathlib import Path
import sys

meson = Path(sys.argv[1])
source = meson.read_text()
anchor = "system_virtio_ss.add_all(when: 'CONFIG_VIRTIO_PCI', if_true: virtio_pci_ss)"
if source.count(anchor) != 1:
    sys.exit(f"build.sh: expected exactly one {anchor} in {meson}")
add_line = "virtio_pci_ss.add(files('guesthouse-fs.c', 'guesthouse-fs-watch.c'), dependency('appleframeworks', modules: 'CoreServices'))\n"
meson.write_text(source.replace(anchor, add_line + anchor))
PY
fi

# --- Kosm-Bus host engine ----------------------------------------------------------------------
kosm_bus_cflags=""
kosm_bus_ldflags=""
if [ "$kosm_bus" = enabled ]; then
    kosm_bus_host_inc=$repo/mac/kosm-bus-host/include
    kosm_bus_proto_inc=$repo/shared/kosm-bus-proto/include
    [ -f "$kosm_bus_host_inc/kosm_bus_host.h" ] \
        || { echo "build.sh: missing $kosm_bus_host_inc/kosm_bus_host.h" >&2; exit 1; }
    [ -f "$kosm_bus_proto_inc/kosm_bus_proto.h" ] \
        || { echo "build.sh: missing $kosm_bus_proto_inc/kosm_bus_proto.h" >&2; exit 1; }
    if [ -n "${KOSM_BUS_HOST_LIB:-}" ]; then
        [ -f "$KOSM_BUS_HOST_LIB" ] \
            || { echo "build.sh: KOSM_BUS_HOST_LIB not found: $KOSM_BUS_HOST_LIB" >&2; exit 1; }
        kosm_bus_lib="$(cd "$(dirname "$KOSM_BUS_HOST_LIB")" && pwd)/$(basename "$KOSM_BUS_HOST_LIB")"
        echo "using prebuilt libkosm_bus_host.a: $kosm_bus_lib"
    else
        case ":$PATH:" in
            *":$HOME/.cargo/bin:"*) ;;
            *) [ -d "$HOME/.cargo/bin" ] && PATH="$HOME/.cargo/bin:$PATH" ;;
        esac
        command -v cargo >/dev/null \
            || { echo "build.sh: cargo is missing (install Rust or set KOSM_BUS_HOST_LIB)" >&2; exit 1; }
        echo "building libkosm_bus_host.a"
        (
            cd "$repo"
            MACOSX_DEPLOYMENT_TARGET=27.0 cargo build --locked --release \
                -p guesthouse-kosm-bus-host --lib
        )
        cargo_target_dir=${CARGO_TARGET_DIR:-$repo/target}
        case "$cargo_target_dir" in
            /*) ;;
            *) cargo_target_dir=$PWD/$cargo_target_dir ;;
        esac
        if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
            kosm_bus_lib=$cargo_target_dir/$CARGO_BUILD_TARGET/release/libkosm_bus_host.a
        else
            kosm_bus_lib=$cargo_target_dir/release/libkosm_bus_host.a
        fi
        [ -f "$kosm_bus_lib" ] \
            || { echo "build.sh: expected $kosm_bus_lib after cargo build" >&2; exit 1; }
    fi
    kosm_bus_cflags=" -I$kosm_bus_host_inc -I$kosm_bus_proto_inc"
    kosm_bus_ldflags=" $kosm_bus_lib -Wl,-framework,CoreServices -Wl,-framework,CoreFoundation -Wl,-framework,AudioToolbox -Wl,-framework,CoreAudio"
fi

# --- Configure ---------------------------------------------------------------------------------
# Nothing that isn't asked for: no default features, so a library that happens to be on the
# building Mac doesn't end up linked into the copy that ships. What is asked for is what the app's
# machines use: Hypervisor.framework, the network, the
# device tree built in, the human monitor, asked for too for the one command the app's input
# needs of it and QMP does not have: mouse_set, which says whether the tablet or the mouse gets the
# buttons. It is QEMU's own code, reached only through the QMP sockets the app already has; no
# monitor is opened for it. And CoreAudio, which a machine's sound card plays through: it is
# macOS's own framework. The viewer supplies microphone PCM through the guesthouse-usb-mic
# device's chardev when the user enables sharing. pvg-fwd is a plain PCI device and needs nothing. The folders of this
# build are mapped to short names, so the program doesn't carry the building Mac's paths.
if [ "${QEMU_SLIRP:-enabled}" = disabled ]; then slirp=--disable-slirp; else slirp=--enable-slirp; fi
case "${QEMU_LIBUSB:-auto}" in
    enabled)
        pkg-config --exists libusb-1.0 || { echo "build.sh: QEMU_LIBUSB=enabled requires libusb-1.0" >&2; exit 1; }
        libusb=--enable-libusb
        ;;
    disabled) libusb=--disable-libusb ;;
    auto)
        if pkg-config --exists libusb-1.0; then libusb=--enable-libusb; else libusb=--disable-libusb; fi
        ;;
    *) echo "build.sh: unknown QEMU_LIBUSB=$QEMU_LIBUSB (want auto|enabled|disabled)" >&2; exit 2 ;;
esac
mkdir -p "$build"
(
    cd "$build"
    "$src/configure" --target-list=aarch64-softmmu --without-default-features \
        --enable-hvf --enable-fdt=internal "$slirp" \
        --enable-virtfs \
        --enable-vmnet \
        --enable-tpm \
        "$libusb" \
        --enable-hmp \
        --enable-coreaudio --audio-drv-list=coreaudio \
        --disable-docs --disable-werror --disable-rust --disable-guest-agent --disable-tools \
        "--extra-cflags=-mmacosx-version-min=27.0 -ffile-prefix-map=$src=qemu -ffile-prefix-map=$build=build${kosm_bus_cflags}" \
        "--extra-ldflags=-mmacosx-version-min=27.0${kosm_bus_ldflags}"
) >"$work/configure.log" 2>&1 || { tail -n 40 "$work/configure.log" >&2; exit 1; }
echo "configured, in $build:"
grep -E '^ +(HVF support|slirp support|virtfs support|vmnet support|tpm support|libusb support|fdt support|CoreAudio support|Audio drivers) +:' "$work/configure.log" || true
[ "$configure_only" = no ] || exit 0

# --- Build -------------------------------------------------------------------------------------
ninja -C "$build" qemu-system-aarch64 pc-bios/edk2-aarch64-code.fd pc-bios/edk2-aarch64-vars.fd \
    >"$work/build.log" 2>&1 || { tail -n 40 "$work/build.log" >&2; exit 1; }
"$build/qemu-system-aarch64" -device help | grep -q '"pvg-fwd"' \
    || { echo "build.sh: the build has no pvg-fwd device" >&2; exit 1; }
if [ "$kosm_bus" = enabled ]; then
    "$build/qemu-system-aarch64" -device help | grep -q '"kosm-bus-pci"' \
        || { echo "build.sh: the build has no kosm-bus-pci device" >&2; exit 1; }
fi
"$build/qemu-system-aarch64" -device help | grep -q '"guesthouse-usb-mic"' \
    || { echo "build.sh: the build has no guesthouse-usb-mic device" >&2; exit 1; }
"$build/qemu-system-aarch64" -device help | grep -q '"guesthouse-usb-camera"' \
    || { echo "build.sh: the build has no guesthouse-usb-camera device" >&2; exit 1; }
"$build/qemu-system-aarch64" -device help | grep -q '"virtio-9p-pci"' \
    || { echo "build.sh: the build has no virtio-9p-pci device" >&2; exit 1; }
if [ "$virtiofs" = enabled ]; then
    "$build/qemu-system-aarch64" -device help | grep -q '"guesthouse-fs-pci"' \
        || { echo "build.sh: the build has no guesthouse-fs-pci device" >&2; exit 1; }
    xcrun clang -std=gnu11 -O2 -Wall -Wextra -Werror -I "$src/include" -mmacosx-version-min=27.0 \
        "$here/virtiofs/guesthouse-fsd.c" -o "$build/guesthouse-fsd"
    codesign --force --options runtime --sign - "$build/guesthouse-fsd"
fi
"$build/qemu-system-aarch64" -device help | grep -q '"tpm-tis-device"' \
    || { echo "build.sh: the build has no tpm-tis-device" >&2; exit 1; }
if [ "$libusb" = --enable-libusb ]; then
    "$build/qemu-system-aarch64" -device help | grep -q '"usb-host"' \
        || { echo "build.sh: the build has no usb-host device" >&2; exit 1; }
fi
"$build/qemu-system-aarch64" -audiodev help | grep -qx coreaudio \
    || { echo "build.sh: the build has no CoreAudio" >&2; exit 1; }

# --- The program and its libraries ------------------------------------------------------------
helpers=$out
frameworks=$helpers/Frameworks
mkdir -p "$frameworks"
cp "$build/qemu-system-aarch64" "$helpers/"
if [ "$virtiofs" = enabled ]; then
    cp "$build/guesthouse-fsd" "$helpers/"
    # Existing guests can install the same mount service as new Linux guests.
    mkdir -p "$helpers/Resources/virtiofs"
    cp "$repo/mac/host/src/install/guesthouse-share.sh" \
        "$repo/mac/host/src/install/guesthouse-share.service" "$helpers/Resources/virtiofs/"
else
    # nightly.sh packages every program in this folder, including those from previous builds.
    rm -f "$helpers/guesthouse-fsd" "$helpers/Resources/virtiofs/guesthouse-share.sh" \
        "$helpers/Resources/virtiofs/guesthouse-share.service"
fi

# Every library outside macOS that QEMU needs, and those they need, goes into Frameworks/, and each
# reference to one is pointed at that copy: QEMU's by @rpath, which it finds in ../Frameworks
# inside the app and in Frameworks beside it here, and the libraries' among themselves by
# @loader_path. A Mach-O file that is changed has to be signed again to run: ad hoc here, and
# mac/nightly.sh signs everything properly after.
is_system() { case $1 in /usr/lib/* | /System/*) return 0 ;; *) return 1 ;; esac; }
# Where a reference made from FILE (first argument) points on this Mac.
resolve() {
    case $2 in
        @loader_path/*) printf '%s\n' "$(dirname "$1")/${2#@loader_path/}" ;;
        @rpath/*)
            name=${2#@rpath/}
            for dir in "$(dirname "$1")" $(otool -l "$1" | awk '/LC_RPATH/ { r = 1 } r && /path / { print $2; r = 0 }'); do
                case $dir in @loader_path*) dir=$(dirname "$1")${dir#@loader_path} ;; esac
                if [ -f "$dir/$name" ]; then printf '%s\n' "$dir/$name"; return; fi
            done
            echo "build.sh: $2, needed by $1, was not found" >&2
            exit 1
            ;;
        *) printf '%s\n' "$2" ;;
    esac
}
# Copies what FILE needs into Frameworks/ and points FILE at the copies. ORIGIN is where FILE came
# from, for references relative to it; PREFIX is how FILE reaches Frameworks/.
bundle() {
    file=$1 origin=$2 prefix=$3
    otool -L "$file" | tail -n +2 | awk '{ print $1 }' | while IFS= read -r ref; do
        is_system "$ref" && continue
        real=$(resolve "$origin" "$ref")
        name=$(basename "$real")
        # A library's first line is its own name.
        [ "$name" = "$(basename "$file")" ] && continue
        if [ ! -f "$frameworks/$name" ]; then
            cp "$real" "$frameworks/$name"
            printf '%s\t%s\n' "$name" "$real" >>"$work/copied.txt"
            chmod u+w "$frameworks/$name"
            install_name_tool -id "@rpath/$name" "$frameworks/$name" 2>/dev/null
            # In a subshell of its own, as sh has no local variables.
            (bundle "$frameworks/$name" "$real" "@loader_path")
        fi
        install_name_tool -change "$ref" "$prefix/$name" "$file" 2>/dev/null
    done
}
: >"$work/copied.txt"
bundle "$helpers/qemu-system-aarch64" "$build/qemu-system-aarch64" "@rpath"
# The build's own rpaths name folders on the building Mac. They go, and the two that point at the
# copies come in.
otool -l "$helpers/qemu-system-aarch64" | awk '/LC_RPATH/ { r = 1 } r && /path / { print $2; r = 0 }' \
    | while IFS= read -r rpath; do
        install_name_tool -delete_rpath "$rpath" "$helpers/qemu-system-aarch64" 2>/dev/null
    done
install_name_tool -add_rpath @loader_path/../Frameworks -add_rpath @loader_path/Frameworks \
    "$helpers/qemu-system-aarch64" 2>/dev/null
for file in "$frameworks"/*; do
    [ -f "$file" ] && codesign --force -s - "$file" 2>/dev/null
done
# QEMU keeps the one entitlement Hypervisor.framework asks for, as QEMU's own build signs it, and
# as mac/Nightly/entitlements/qemu-system-aarch64.entitlements gives it in the app.
codesign --force -s - --entitlements "$src/accel/hvf/entitlements.plist" "$helpers/qemu-system-aarch64" 2>/dev/null
left=$(otool -L "$helpers/qemu-system-aarch64" "$frameworks"/* 2>/dev/null | awk '/^\t/ { print $1 }' \
    | grep -v -e '^/usr/lib/' -e '^/System/' -e '^@loader_path/' -e '^@rpath/' || true)
[ -z "$left" ] || { echo "build.sh: still pointing outside the folder: $left" >&2; exit 1; }
"$helpers/qemu-system-aarch64" -device help | grep -q '"pvg-fwd"' \
    || { echo "build.sh: the copy in the helpers folder doesn't run" >&2; exit 1; }
if [ "$kosm_bus" = enabled ]; then
    "$helpers/qemu-system-aarch64" -device help | grep -q '"kosm-bus-pci"' \
        || { echo "build.sh: the copy in the helpers folder has no kosm-bus-pci device" >&2; exit 1; }
fi

# --- Resources/qemu ----------------------------------------------------------------------------
# The firmware, and what a binary copy owes its users: the licences and where the source is.
data=$out/Resources/qemu
mkdir -p "$data"
cp "$build/pc-bios/edk2-aarch64-code.fd" "$build/pc-bios/edk2-aarch64-vars.fd" "$data/"
mkdir -p "$data/licences"
cp "$src/COPYING" "$src/COPYING.LIB" "$src/pc-bios/edk2-licenses.txt" "$data/licences/"
# Each library's licence, from the package it was installed with: Homebrew keeps COPYING and the
# like at the top of each package's folder, two above the library.
while IFS="$(printf '\t')" read -r name real; do
    package=$(dirname "$(dirname "$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$real")")")
    for notice in "$package"/COPYING* "$package"/LICENSE* "$package"/LICENCE* "$package"/LGPL* "$package"/GPL*; do
        [ -f "$notice" ] || continue
        mkdir -p "$data/licences/$name"
        cp "$notice" "$data/licences/$name/"
    done
done <"$work/copied.txt"
{
    echo "qemu-system-aarch64 is QEMU $(cat "$src/VERSION"), built from $QEMU_URL"
    echo "at commit $QEMU_COMMIT, with these patches on it in this order:"
    for patch in "$here"/patches/*.patch; do
        echo "  $(basename "$patch"): $(subject "$patch")"
    done
    echo "The patches and the script that built it are in qemu/mac/ of Guesthouse's source."
    if [ "$virtiofs" = enabled ]; then
        echo "The experimental guesthouse-fs-pci device and guesthouse-fsd come from qemu/mac/virtiofs/."
    fi
    if [ "$kosm_bus" = enabled ]; then
        echo "The kosm-bus-pci device links statically against libkosm_bus_host.a from mac/kosm-bus-host/."
    fi
    echo "edk2-aarch64-code.fd and edk2-aarch64-vars.fd are QEMU's edk2 firmware from that tree,"
    echo "under the licences in licences/edk2-licenses.txt."
    echo "QEMU was built with glib $(pkg-config --modversion glib-2.0) and, for the network,"
    if pkg-config --exists slirp; then
        echo "libslirp $(pkg-config --modversion slirp), both linked as libraries that come with it (below)."
    elif [ "$slirp" = --enable-slirp ]; then
        echo "libslirp, QEMU's subproject at the commit QEMU's subprojects/slirp.wrap names, linked in."
    else
        echo "no network library."
    fi
    echo "These came with it in Frameworks/, unchanged but for the names they load each other by. Each is"
    echo "named with the Homebrew package it was copied from and that package's version, and the licence"
    echo "files that package had are in licences/NAME/. Their source is each project's own."
    while IFS="$(printf '\t')" read -r name real; do
        package=$(dirname "$(dirname "$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$real")")")
        what="$(basename "$(dirname "$package")") $(basename "$package")"
        if [ -d "$data/licences/$name" ]; then
            echo "  $name: $what, licence files $(ls "$data/licences/$name" | tr '\n' ' ')"
        else
            echo "  $name: $what, with no licence file beside it"
        fi
    done <"$work/copied.txt"
    if grep -q '^libintl' "$work/copied.txt"; then
        echo "libintl is gettext's, under the GNU LGPL 2.1 or later, as the header libintl.h says; that"
        echo "licence is licences/COPYING.LIB. The COPYING in licences/libintl.8.dylib is the GPL 3 of the"
        echo "gettext package's other programs, which are not here."
    fi
} >"$data/SOURCE.txt"
echo "done: $helpers"
