#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu

root=$1
src=$(cd "$(dirname "$0")" && pwd)
out=$root/build/ruxnmft
mingw=$root/.tools/llvm-mingw/bin
mkdir -p "$out"

cflags="-O2 -Wall -Wextra -Werror -I$src"
libs="-lmfplat -lmfuuid -lole32 -ladvapi32 -luuid"

# One COM class in the shared 64-bit registry view. Like ruxnumd, link
# native and ARM64EC code into one image. No CRT startup or DLL entry point.
for arch in aarch64 arm64ec; do
    for unit in ruxnmft ruxnmft_vdec; do
        "$mingw/$arch-w64-mingw32-clang" $cflags -c "$src/$unit.c" -o "$out/$arch-$unit.o"
    done
done
"$mingw/lld-link" /nologo /machine:arm64x /dll /subsystem:windows /nodefaultlib /release /noentry \
    /def:"$src/ruxnmft.def" /defarm64native:"$src/ruxnmft.def" /out:"$out/ruxnmft.dll" \
    "$out/aarch64-ruxnmft.o" "$out/aarch64-ruxnmft_vdec.o" \
    "$out/arm64ec-ruxnmft.o" "$out/arm64ec-ruxnmft_vdec.o" \
    /libpath:"$mingw/../aarch64-w64-mingw32/lib" libkernel32.a libmfplat.a libmfuuid.a \
    libole32.a libadvapi32.a libuuid.a libucrtbase.a libmingwex.a
"$mingw/i686-w64-mingw32-clang" $cflags -shared -Wl,--kill-at "$src/ruxnmft.c" "$src/ruxnmft_vdec.c" "$src/ruxnmft.def" \
    -o "$out/ruxnmft32.dll" $libs
"$mingw/aarch64-w64-mingw32-clang++" -static -O2 -Wall -Wextra -Werror -mconsole "$src/vtprobe.cpp" "$src/synthetic.cpp" "$src/fallback.cpp" "$src/seek.cpp" \
    -o "$out/vtprobe.exe" -ld3d11 -ldxguid -ldwmapi -lgdi32 -luser32 -lwinmm -lcfgmgr32 -lmfreadwrite -lmf -lmfplat -lmfuuid -lole32 -luuid

# A .def alone exports the class only in the EC view. Check both views and x86.
for dll in ruxnmft.dll ruxnmft32.dll; do
    exports=$("$mingw/llvm-readobj" --coff-exports "$out/$dll")
    views=1
    if [ "$dll" = ruxnmft.dll ]; then views=2; fi
    for symbol in DllGetClassObject DllCanUnloadNow DllRegisterServer DllUnregisterServer; do
        if [ "$(printf '%s\n' "$exports" | grep -c "Name: $symbol$")" -ne "$views" ]; then
            echo "$dll: missing $symbol" >&2
            exit 1
        fi
    done
done
echo "built $out/ruxnmft*.dll and vtprobe.exe"
