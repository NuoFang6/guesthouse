#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Builds kosmfb.efi and wraps it in a PCI option ROM, kosmfb.rom, for Kosmodrom's device.
#
#   sh mac/kosmfb/build.sh [--out FOLDER] [--helpers FOLDER]
#
#   --out FOLDER      where kosmfb.efi and kosmfb.rom go (default mac/build/kosmfb)
#   --helpers FOLDER  also copy the ROM to FOLDER/Resources/firmware and FOLDER/Resources/qemu,
#                     where mac/nightly.sh --helpers takes it into the app
#
# Needs clang (Xcode's), lld-link (Homebrew's lld; LLD_LINK names another) and python3.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
out=$here/../build/kosmfb
helpers=
while [ $# -gt 0 ]; do
    case $1 in
        --out) out=${2:?--out wants a folder}; shift 2 ;;
        --helpers) helpers=${2:?--helpers wants a folder}; shift 2 ;;
        *) echo "build.sh: unknown argument $1" >&2; exit 2 ;;
    esac
done
lld_link=${LLD_LINK:-$(command -v lld-link || echo /opt/homebrew/bin/lld-link)}
[ -x "$lld_link" ] || { echo "build.sh: lld-link is not installed (brew install lld, or set LLD_LINK)" >&2; exit 1; }

mkdir -p "$out"
out=$(cd "$out" && pwd)

# The Windows target gives a PE/COFF object, which is what UEFI loads. Floating point and SIMD
# registers are left alone, as the firmware does not save them for drivers.
cflags="-target aarch64-unknown-windows -std=c11 -ffreestanding -fshort-wchar
	-fno-stack-protector -fno-builtin -fno-strict-aliasing
	-mgeneral-regs-only -O2 -Wall -Wextra -Werror"

objects=
for file in driver device gop name lib; do
	# shellcheck disable=SC2086
	clang $cflags -c "$here/$file.c" -o "$out/$file.o"
	objects="$objects $out/$file.o"
done
# shellcheck disable=SC2086
"$lld_link" /nologo /machine:arm64 /subsystem:efi_boot_service_driver \
	/entry:KosmfbEntry /nodefaultlib /out:"$out/kosmfb.efi" $objects
python3 "$here/mkrom.py" "$out/kosmfb.efi" "$out/kosmfb.rom" 1af4:10f1
echo "built $out/kosmfb.efi and $out/kosmfb.rom"

if [ -n "$helpers" ]; then
    mkdir -p "$helpers/Resources/firmware" "$helpers/Resources/qemu"
    cp "$out/kosmfb.rom" "$helpers/Resources/firmware/kosmfb.rom"
    cp "$out/kosmfb.rom" "$helpers/Resources/qemu/kosmfb.rom"
    echo "put kosmfb.rom in $helpers/Resources/firmware and $helpers/Resources/qemu"
fi
