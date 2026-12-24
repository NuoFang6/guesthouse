#!/bin/sh
# SPDX-License-Identifier: GPL-2.0
#
# Builds ruxnwddm.sys, the WDDM display miniport, and wddmtool.exe for
# Windows on arm64 with clang and lld-link: marks
# the driver's sections not paged, and signs what it builds when SIGN_CERT
# and SIGN_KEY name a certificate (PEM) and its key; otherwise the outputs
# are left unsigned under their usual names. With STICK=1 it also gathers
# what goes on the lab's USB stick, with the files STICK_EXTRA names.
# The lab builds through win/lab/build.sh, which sets all of these.
#
# Usage: build.sh ROOT [--miniport]
#   ROOT     a build folder, with
#            the WDK and SDK unpacked under .tools/wdk
#   --miniport  build only the kernel driver and its wddmtool diagnostic
# The output goes to ROOT/build/ruxnwddm/, the stick's files to
# ROOT/build/ruxnwddm/stick/.
set -eu

case "$#:${2:-}" in
	1:|2:--miniport) ;;
	*) echo "usage: build.sh ROOT [--miniport]" >&2; exit 2 ;;
esac
root=$1
src=$(cd "$(dirname "$0")" && pwd)
out=$root/build/ruxnwddm
lld_link=${LLD_LINK:-/opt/homebrew/bin/lld-link}

wdk=$root/.tools/wdk/microsoft.windows.wdk.arm64/c
sdk=$root/.tools/wdk/microsoft.windows.sdk.cpp/c
sdk_lib=$root/.tools/wdk/microsoft.windows.sdk.cpp.arm64/c/um/arm64
version=10.0.28000.0

mkdir -p "$out"

# Microsoft's C dialect for arm64. Their headers trip a few
# warnings our own code does not, and only those are silenced.
base="--target=aarch64-pc-windows-msvc -fms-extensions -fms-compatibility
	-fms-compatibility-version=19.40 -ffreestanding -nostdinc
	-fno-stack-protector
	-isystem $(clang -print-resource-dir)/include
	-D_ARM64_ -DARM64 -D_WIN64
	-DNTDDI_VERSION=0x0A000010 -D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00
	-O2 -Wall -Wextra -Werror
	-Wno-unknown-pragmas -Wno-ignored-attributes -Wno-ignored-pragma-intrinsic
	-Wno-microsoft-anon-tag -Wno-pragma-pack"

# The driver: the kernel's headers, and the display headers, which are
# split between the WDK's shared folder (d3dkmddi.h) and the SDK's
# (d3dukmdt.h, d3dkmdt.h).
kernel="$base -D_KERNEL_MODE -mgeneral-regs-only
	-isystem $wdk/Include/$version/km/crt
	-isystem $wdk/Include/$version/km
	-isystem $wdk/Include/$version/shared
	-isystem $sdk/Include/$version/shared"

# wddmtool: the user-mode headers, the few C headers windows.h wants taken
# from the WDK's kernel CRT folder, as for pvgtest.
user="$base -DUNICODE -D_UNICODE -DWIN32_LEAN_AND_MEAN -fno-builtin
	-isystem $sdk/Include/$version/um
	-isystem $sdk/Include/$version/shared
	-isystem $wdk/Include/$version/km/crt"

sign() {
	rm -f "$2"
	if [ -n "${SIGN_CERT:-}" ] && [ -n "${SIGN_KEY:-}" ]; then
		osslsigncode sign -certs "$SIGN_CERT" -key "$SIGN_KEY" -h sha256 -in "$1" -out "$2" > /dev/null
	else
		cp "$1" "$2"
	fi
}

objects=
for file in driver driver_full adapter caps allocation standard_primary paging render flip scanout vidpn present interrupt escape vdec pages record blt_present alloc_list klog \
		pvg_client pvg_surface pvg_cursor pvg_kosm pvg_kosm_ctx pvg_kosm_wait pvg_kosm_pages pvg_kosm_surface pvg_kosm_display; do
	# shellcheck disable=SC2086
	clang $kernel -c "$src/$file.c" -o "$out/$file.o"
	objects="$objects $out/$file.o"
	# With ANALYZE=1, clang's static analyzer looks at each file too.
	if [ "${ANALYZE:-0}" = 1 ]; then
		# shellcheck disable=SC2086
		clang $kernel --analyze -Xanalyzer -analyzer-output=text "$src/$file.c" -o /dev/null
	fi
done

# /tsaware:no matters: without it the kernel refuses the image (error 487).
# GsDriverEntry, in Microsoft's buffer overrun library, sets the security
# cookie the display library's code checks and then calls DriverEntry.
km=$wdk/Lib/$version/km/ARM64
# shellcheck disable=SC2086
"$lld_link" /nologo /machine:arm64 /driver /subsystem:native,10.00 \
	/osversion:10.0 /version:10.0 /nodefaultlib /release /tsaware:no \
	/entry:GsDriverEntry /map:"$out/ruxnwddm.map" /out:"$out/ruxnwddm-unsigned.sys" $objects \
	"$km/displib.lib" "$km/ntoskrnl.lib" "$km/hal.lib" "$km/bufferoverflowfastfailk.lib" \
	"$km/libcntpr.lib" "$km/cng.lib"

python3 "$src/nonpaged.py" "$out/ruxnwddm-unsigned.sys"
sign "$out/ruxnwddm-unsigned.sys" "$out/ruxnwddm.sys"

# shellcheck disable=SC2086
clang $user -c "$src/wddmtool.c" -o "$out/wddmtool.o"
"$lld_link" /nologo /machine:arm64 /subsystem:console /nodefaultlib /release \
	/entry:wddmtool_entry /out:"$out/wddmtool-unsigned.exe" "$out/wddmtool.o" \
	"$sdk_lib/kernel32.Lib" "$sdk_lib/Gdi32.Lib"
sign "$out/wddmtool-unsigned.exe" "$out/wddmtool.exe"

if [ "${2:-}" = --miniport ]; then
	exit 0
fi

# ruxnumd.dll, the user-mode driver of the full driver: the Direct3D DDI
# headers live in the WDK's um folder. No C runtime, as for wddmtool.
# When RUXN_ARM64X=1 (default), build a hybrid ARM64X DLL (native ARM64 +
# ARM64EC) so both native ARM64 and emulated x64 processes load it.
# When RUXN_WOW64=1 (default), also build 32-bit x86 ruxnumd32.dll for WoW64.
arm64x=${RUXN_ARM64X:-1}
wow64=${RUXN_WOW64:-1}
mingw_bin=$root/.tools/llvm-mingw/bin
mingw_lib=$root/.tools/llvm-mingw/aarch64-w64-mingw32/lib
mingw_x86_lib=$root/.tools/llvm-mingw/i686-w64-mingw32/lib
umd_cc=$mingw_bin/clang
umd_link=$mingw_bin/lld-link
clang_rt_i386=$("$umd_cc" -print-resource-dir)/lib/windows/libclang_rt.builtins-i386.a
# The monitor feed's header (umd_monitor.c), shared with the Linux driver.
feed_include=$(cd "$src/.." && pwd)
umd_common="-fms-extensions -fms-compatibility
	-fms-compatibility-version=19.40 -ffreestanding -nostdinc
	-fno-stack-protector
	-isystem $($umd_cc -print-resource-dir)/include
	-DNTDDI_VERSION=0x0A000010 -D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00
	-O2 -Wall -Wextra -Werror
	-Wno-unknown-pragmas -Wno-ignored-attributes -Wno-ignored-pragma-intrinsic
	-Wno-microsoft-anon-tag -Wno-pragma-pack
	-DUNICODE -D_UNICODE -DWIN32_LEAN_AND_MEAN -fno-builtin
	-isystem $sdk/Include/$version/um
	-isystem $sdk/Include/$version/shared
	-isystem $wdk/Include/$version/km/crt
	-isystem $wdk/Include/$version/um
	-isystem $wdk/Include/$version/shared
	-I$feed_include"
umd_arm64="$umd_common --target=aarch64-pc-windows-msvc -D_ARM64_ -DARM64 -D_WIN64"
umd_arm64ec="$umd_common --target=arm64ec-pc-windows-msvc -D_ARM64EC_ -D_AMD64_ -D_WIN64"
umd_x86="$umd_common --target=i686-pc-windows-msvc -D_X86_ -D_M_IX86=600"

lab_log=
umd_capture=
if [ "${RUXN_LAB_LOG:-0}" = 1 ] && [ -f "$src/umd_capture.c" ]; then
	lab_log=-DRUXN_LAB_LOG
	umd_capture=umd_capture
fi
mkdir -p "$out/umd-arm64" "$out/umd-arm64ec" "$out/umd-x86"
# The package's version (DriverVer of ruxnwddm-full.inf), for the DLL's
# version resource below and the D3D12 log's first line.
umd_version=$(sed -n 's/^DriverVer *= *[^,]*,\([0-9.]*\).*/\1/p' "$src/ruxnwddm-full.inf")
umd_objects=
umd_ec_objects=
umd_x86_objects=
# DirectComposition exposes its interfaces through C++ in the SDK.
compose_flags="-fno-exceptions -fno-rtti -std=c++17"
"$umd_cc" $umd_arm64 $compose_flags -c "$src/umd_compose.cpp" -o "$out/umd-arm64/umd_compose.o"
umd_objects="$out/umd-arm64/umd_compose.o"
if [ "$arm64x" = 1 ]; then
	"$umd_cc" $umd_arm64ec $compose_flags -c "$src/umd_compose.cpp" -o "$out/umd-arm64ec/umd_compose.o"
	umd_ec_objects="$out/umd-arm64ec/umd_compose.o"
fi
if [ "$wow64" = 1 ]; then
	"$umd_cc" $umd_x86 $compose_flags -c "$src/umd_compose.cpp" -o "$out/umd-x86/umd_compose.o"
	umd_x86_objects="$out/umd-x86/umd_compose.o"
fi
# shellcheck disable=SC2086
for file in umd_adapter umd_device umd_format umd_resource umd_present umd_framecap umd_async umd_surfsync umd_stubs umd_log umd_util umd_monitor \
		$umd_capture umd_inner umd_resource_inner umd_view umd_state umd_shader umd_draw umd_compute umd_blt umd_dxbc umd_md5 \
		umd_residency umd_video umd_video_stubs umd_decoder \
		umd12_inner umd12_adapter umd12_device umd12_resource umd12_state umd12_cmdlist umd12_cmdqueue umd12_present \
		umd12_stubs umd12_diag umd12_tiled umd12_remap umd12_ddi0082 umd12_cmdpool umd12_query umd12_pipelib umd12_psolog umd12_heaplog umd12_stats umd12_standin umd12_probe umd12_trace umd12_trace_views umd12_trace_rec umd12_trace_pso umd12_trace_read umd12_present_convert umd12_async; do
	# shellcheck disable=SC2086
	"$umd_cc" $umd_arm64 $lab_log "-DRUXNUMD_VERSION=\"$umd_version\"" -c "$src/$file.c" -o "$out/umd-arm64/$file.o"
	umd_objects="$umd_objects $out/umd-arm64/$file.o"
	if [ "$arm64x" = 1 ]; then
		# shellcheck disable=SC2086
		"$umd_cc" $umd_arm64ec $lab_log "-DRUXNUMD_VERSION=\"$umd_version\"" -c "$src/$file.c" -o "$out/umd-arm64ec/$file.o"
		umd_ec_objects="$umd_ec_objects $out/umd-arm64ec/$file.o"
	fi
	if [ "$wow64" = 1 ]; then
		# shellcheck disable=SC2086
		"$umd_cc" $umd_x86 $lab_log "-DRUXNUMD_VERSION=\"$umd_version\"" -c "$src/$file.c" -o "$out/umd-x86/$file.o"
		umd_x86_objects="$umd_x86_objects $out/umd-x86/$file.o"
	fi
	if [ "${ANALYZE:-0}" = 1 ]; then
		# shellcheck disable=SC2086
		"$umd_cc" $umd_arm64 $lab_log --analyze -Xanalyzer -analyzer-output=text "$src/$file.c" -o /dev/null
	fi
done
# A version resource with the package's own version (DriverVer of
# ruxnwddm-full.inf), so programs that ask the DLL (Edge's GPU page, dxdiag)
# see the driver's version rather than 0.0.0.0.
rc=${LLVM_RC:-$mingw_bin/llvm-rc}
umd_commas=$(echo "$umd_version" | tr . ,)
cat > "$out/ruxnumd.rc" <<EOF_RC
1 VERSIONINFO
FILEVERSION $umd_commas
PRODUCTVERSION $umd_commas
FILEOS 0x40004
FILETYPE 0x3
FILESUBTYPE 0x4
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "RUXN LLC"
      VALUE "FileDescription", "ruxn PV Graphics user-mode driver"
      VALUE "FileVersion", "$umd_version"
      VALUE "ProductName", "ruxn PV Graphics"
      VALUE "ProductVersion", "$umd_version"
      VALUE "OriginalFilename", "ruxnumd.dll"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
EOF_RC
# llvm-rc reads a leading slash as an option, so it runs in the output folder.
(cd "$out" && "$rc" /FO ruxnumd.res ruxnumd.rc)
# Direct3D's headers define their numeric limits as plain const variables,
# which C (unlike C++) gives external linkage, so every file holds a copy of
# the same constants; /force:multiple keeps one.
if [ "$arm64x" = 1 ]; then
	# shellcheck disable=SC2086
	"$umd_link" /nologo /machine:arm64x /dll /subsystem:windows /nodefaultlib /release /force:multiple \
		/entry:DllMain /export:OpenAdapter10_2 /export:OpenAdapter12 /out:"$out/ruxnumd-unsigned.dll" \
		$umd_objects $umd_ec_objects "$out/ruxnumd.res" \
		"$mingw_lib/libkernel32.a" "$mingw_lib/libadvapi32.a" "$mingw_lib/libdxguid.a" "$mingw_lib/libmingwex.a" \
		"$mingw_lib/libuser32.a" "$mingw_lib/libgdi32.a" "$mingw_lib/libdwmapi.a"
else
	# shellcheck disable=SC2086
	"$umd_link" /nologo /machine:arm64 /dll /subsystem:windows /nodefaultlib /release /force:multiple \
		/entry:DllMain /export:OpenAdapter10_2 /export:OpenAdapter12 /out:"$out/ruxnumd-unsigned.dll" \
		$umd_objects "$out/ruxnumd.res" \
		"$sdk_lib/kernel32.Lib" "$sdk_lib/AdvAPI32.Lib" "$sdk_lib/dxguid.lib" "$sdk_lib/User32.Lib" "$sdk_lib/Gdi32.Lib" "$sdk_lib/dwmapi.lib"
fi
sign "$out/ruxnumd-unsigned.dll" "$out/ruxnumd.dll"

if [ "$wow64" = 1 ]; then
	# shellcheck disable=SC2086
	"$umd_link" /nologo /machine:x86 /safeseh:no /dll /subsystem:windows /nodefaultlib /release /force:multiple \
		/entry:DllMain /export:OpenAdapter10_2=_OpenAdapter10_2@4 /export:OpenAdapter12=_OpenAdapter12@4 /out:"$out/ruxnumd32-unsigned.dll" \
		$umd_x86_objects "$out/ruxnumd.res" \
		"$mingw_x86_lib/libkernel32.a" "$mingw_x86_lib/libadvapi32.a" "$mingw_x86_lib/libdxguid.a" "$mingw_x86_lib/libmingwex.a" "$clang_rt_i386" \
		"$mingw_x86_lib/libuser32.a" "$mingw_x86_lib/libgdi32.a" "$mingw_x86_lib/libdwmapi.a"
	sign "$out/ruxnumd32-unsigned.dll" "$out/ruxnumd32.dll"
	"$mingw_bin/llvm-readobj" --file-headers --coff-exports "$out/ruxnumd32.dll" > "$out/ruxnumd32-inspect.txt"
	grep -q "IMAGE_FILE_MACHINE_I386" "$out/ruxnumd32-inspect.txt" || {
		echo "error: ruxnumd32.dll is not i386" >&2
		exit 1
	}
	grep -q "Name: OpenAdapter10_2$" "$out/ruxnumd32-inspect.txt" || {
		echo "error: ruxnumd32.dll missing OpenAdapter10_2 export" >&2
		exit 1
	}
	grep -q "Name: OpenAdapter12$" "$out/ruxnumd32-inspect.txt" || {
		echo "error: ruxnumd32.dll missing OpenAdapter12 export" >&2
		exit 1
	}
fi

# umdtest: makes a Direct3D 11 device on our adapter, with the user-mode
# driver's log on.
# shellcheck disable=SC2086
clang $user -c "$src/umdtest.c" -o "$out/umdtest.o"
"$lld_link" /nologo /machine:arm64 /subsystem:console /nodefaultlib /release \
	/entry:umdtest_entry /out:"$out/umdtest-unsigned.exe" "$out/umdtest.o" \
	"$sdk_lib/kernel32.Lib" "$sdk_lib/Shell32.Lib" "$sdk_lib/dxgi.lib" "$sdk_lib/d3d11.lib"
sign "$out/umdtest-unsigned.exe" "$out/umdtest.exe"

# What a create that fails leaves behind, in the driver's own code over
# stand-in devices: each test ends with 0 when all is let go.
for test in create_failure_test create_failure12_test; do
	# shellcheck disable=SC2086
	"$umd_cc" $umd_arm64 -c "$src/tests/$test.c" -o "$out/$test.o"
	"$umd_link" /nologo /machine:arm64 /subsystem:console /nodefaultlib /release \
		/entry:test_entry /out:"$out/$test.exe" "$out/$test.o" "$mingw_lib/libkernel32.a"
done

"$mingw_bin/aarch64-w64-mingw32-clang++" -std=c++17 -O2 -Wall -Wextra -Werror -municode -static \
	"$src/d3d11vdec.cpp" -o "$out/d3d11vdec.exe" -ld3d11 -ldxgi -ldxguid -lole32 -luuid

"$mingw_bin/aarch64-w64-mingw32-clang++" -std=c++17 -O2 -Wall -Wextra -Werror -municode -static \
	"$src/dxva-reader.cpp" -o "$out/dxva-reader.exe" -ld3d11 -ldxgi -ldxguid -lmfplat -lmfreadwrite -lmfuuid -lole32 -luuid

# dispcfg: the display topology (display settings only), with llvm-mingw's
# C runtime, as the dxmt-win programs are built.
"$root/.tools/llvm-mingw/bin/aarch64-w64-mingw32-clang" -O2 -Wall -Wextra -Werror -mconsole \
	"$src/dispcfg.c" -o "$out/dispcfg.exe" -luser32

if [ "${STICK:-0}" = 1 ]; then
	mkdir -p "$out/stick"
	wow64_stick=
	if [ "$wow64" = 1 ]; then
		wow64_stick="$out/ruxnumd32.dll"
	fi
	# shellcheck disable=SC2086
	cp "$out/d3d11vdec.exe" "$out/dxva-reader.exe" "$out/dispcfg.exe" "$out/umdtest.exe" "$out/ruxnwddm.sys" "$out/ruxnumd.dll" $wow64_stick "$out/wddmtool.exe" "$src/wddm.ps1" \
		"$src/wddm-install.cmd" "$src/wddm-check.cmd" "$src/wddm-solo.cmd" "$src/wddm-full.cmd" "$src/wddm-dxdiag.cmd" "$src/wddm-umd.cmd" "$src/wddm-collect.cmd" "$src/wddm-dwm.cmd" "$src/wddm-trace.cmd" "$src/wddm-dwmrun.cmd" "$src/ruxnwddm-full.inf" \
		${STICK_EXTRA:-} "$out/stick/"
	echo "built $out/ruxnwddm.sys and wddmtool.exe; for the stick: $out/stick/"
else
	echo "built $out/ruxnwddm.sys and wddmtool.exe"
fi
