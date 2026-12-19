#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only OR MIT
#
# Cross-builds the Windows 11 ARM64 KMDF Kosm-Bus v1.0 driver suite
# (kosmbus.sys, kosminput.sys, kosmstream.sys, kosmnet.sys, kosmaudio.sys)
# with clang / clang-cl and lld-link against the Windows Driver Kit (WDK),
# or runs a host C11 syntax-check + ABI struct layout verification suite.
#
# Usage:
#   build.sh --syntax-check
#       Syntax-check all 5 driver sources against test/wdk_stub/ using
#       /usr/bin/clang -std=c11 -Wall -Wextra -Werror and run test/abi_test.c.
#
#   build.sh ROOT
#   WDK_ROOT=/path/to/wdk build.sh [OUT_DIR]
#       Cross-build ARM64 .sys drivers into ROOT/build/windows-kosm-bus/
#       (or OUT_DIR). Set SIGN_CERT and SIGN_KEY (PEM) to Authenticode-sign.
set -eu

src=$(cd "$(dirname "$0")" && pwd)

run_syntax_check() {
	cc=${HOST_CC:-/usr/bin/clang}
	cflags="-std=c11 -Wall -Wextra -Werror -fshort-wchar"
	inc="-I$src/include -I$src/test/wdk_stub"

	for f in kosmbus_core kosm_input_hid kosm_stream_win kosm_net_ndis kosm_audio_wave; do
		echo "syntax-check: src/$f.c"
		# shellcheck disable=SC2086
		"$cc" $cflags $inc -fsyntax-only "$src/src/$f.c"
	done

	tmp_abi=$(mktemp "${TMPDIR:-/tmp}/kosmbus-abi-test.XXXXXX")
	trap 'rm -f "$tmp_abi"' EXIT INT TERM
	echo "abi-test: test/abi_test.c"
	# shellcheck disable=SC2086
	"$cc" -std=c11 -Wall -Wextra -Werror -I"$src/include" \
		"$src/test/abi_test.c" -o "$tmp_abi"
	"$tmp_abi"
	rm -f "$tmp_abi"
	trap - EXIT INT TERM
	echo "syntax-check: ALL 5 drivers and C11 ABI test PASSED"
}

if [ "${1:-}" = "--syntax-check" ]; then
	run_syntax_check
	exit 0
fi

# WDK ARM64 cross-build mode (matching guest/drivers/windows-pvg/ruxnwddm/build.sh)
if [ -n "${WDK_ROOT:-}" ]; then
	wdk="$WDK_ROOT"
	sdk="${SDK_ROOT:-$WDK_ROOT}"
	out="${1:-$src/out}"
	sdk_lib="${SDK_LIB:-$sdk/Lib/${WDK_VER:-10.0.28000.0}/um/arm64}"
elif [ "$#" -eq 1 ]; then
	root=$1
	wdk="$root/.tools/wdk/microsoft.windows.wdk.arm64/c"
	sdk="$root/.tools/wdk/microsoft.windows.sdk.cpp/c"
	sdk_lib="$root/.tools/wdk/microsoft.windows.sdk.cpp.arm64/c/um/arm64"
	out="$root/build/windows-kosm-bus"
else
	echo "usage: build.sh --syntax-check | build.sh ROOT | WDK_ROOT=... build.sh [OUT_DIR]" >&2
	exit 2
fi

version=${WDK_VER:-10.0.28000.0}
kmdf_ver=${KMDF_VER:-1.33}
netcx_ver=${NETCX_VER:-2.3}
lld_link=${LLD_LINK:-/opt/homebrew/bin/lld-link}
nonpaged_py="$src/../windows-pvg/ruxnwddm/nonpaged.py"

if [ ! -d "$wdk/Include/$version/km" ]; then
	echo "error: WDK km headers not found under $wdk/Include/$version/km" >&2
	echo "hint: pass --syntax-check for host verification without the WDK" >&2
	exit 1
fi

mkdir -p "$out"

km_lib="$wdk/Lib/$version/km/ARM64"
kmdf_inc="$wdk/Include/wdf/kmdf/$kmdf_ver"
kmdf_lib="$wdk/Lib/wdf/kmdf/arm64/$kmdf_ver"
netcx_inc="$wdk/Include/netcx/kmdf/adapter/$netcx_ver"
netcx_lib="$wdk/Lib/netcx/kmdf/arm64/$netcx_ver"

# Same ARM64 Windows kernel flags as ruxnwddm/build.sh (optional clang-cl mode)
if [ "${USE_CLANG_CL:-0}" = 1 ]; then
	cc=${CLANG_CL:-clang-cl}
	kflags="--target=aarch64-pc-windows-msvc /kernel /O2 /W4 /WX /GS- /Zc:wchar_t
		/D_ARM64_ /DARM64 /D_WIN64 /D_KERNEL_MODE
		/DNTDDI_VERSION=0x0A000010 /D_WIN32_WINNT=0x0A00 /DWINVER=0x0A00
		/I$src/include
		/imsvc$wdk/Include/$version/km/crt
		/imsvc$wdk/Include/$version/km
		/imsvc$wdk/Include/$version/shared
		/imsvc$sdk/Include/$version/shared
		/imsvc$kmdf_inc
		/imsvc$netcx_inc"
else
	cc=${CLANG:-clang}
	kflags="--target=aarch64-pc-windows-msvc -fms-extensions -fms-compatibility
		-fms-compatibility-version=19.40 -ffreestanding -nostdinc
		-fno-stack-protector -mgeneral-regs-only
		-isystem $($cc -print-resource-dir)/include
		-D_ARM64_ -DARM64 -D_WIN64 -D_KERNEL_MODE
		-DNTDDI_VERSION=0x0A000010 -D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00
		-O2 -Wall -Wextra -Werror
		-Wno-unknown-pragmas -Wno-ignored-attributes -Wno-ignored-pragma-intrinsic
		-Wno-microsoft-anon-tag -Wno-pragma-pack
		-I$src/include
		-isystem $wdk/Include/$version/km/crt
		-isystem $wdk/Include/$version/km
		-isystem $wdk/Include/$version/shared
		-isystem $sdk/Include/$version/shared
		-isystem $kmdf_inc
		-isystem $netcx_inc"
fi

sign() {
	rm -f "$2"
	if [ -n "${SIGN_CERT:-}" ] && [ -n "${SIGN_KEY:-}" ]; then
		osslsigncode sign -certs "$SIGN_CERT" -key "$SIGN_KEY" -h sha256 \
			-in "$1" -out "$2" > /dev/null
	else
		cp "$1" "$2"
	fi
}

compile_one() {
	src_name=$1
	obj_path=$2
	if [ "${USE_CLANG_CL:-0}" = 1 ]; then
		# shellcheck disable=SC2086
		"$cc" $kflags /c "$src/src/$src_name.c" "/Fo$obj_path"
	else
		# shellcheck disable=SC2086
		"$cc" $kflags -c "$src/src/$src_name.c" -o "$obj_path"
	fi
}

link_sys() {
	drv_name=$1
	entry=$2
	obj=$3
	shift 3

	# shellcheck disable=SC2086
	"$lld_link" /nologo /machine:arm64 /driver:wdm /subsystem:native,10.00 \
		/osversion:10.0 /version:10.0 /nodefaultlib /release /tsaware:no \
		"/entry:$entry" "/map:$out/$drv_name.map" \
		"/out:$out/$drv_name-unsigned.sys" "$obj" "$@" \
		"$km_lib/ntoskrnl.lib" "$km_lib/hal.lib" \
		"$km_lib/bufferoverflowfastfailk.lib" "$km_lib/libcntpr.lib"

	if [ -f "$nonpaged_py" ]; then
		python3 "$nonpaged_py" "$out/$drv_name-unsigned.sys"
	fi
	sign "$out/$drv_name-unsigned.sys" "$out/$drv_name.sys"
}

kmdf_libs="$kmdf_lib/WdfDriverEntry.lib $kmdf_lib/WdfLdr.lib"

compile_one kosmbus_core "$out/kosmbus_core.o"
# shellcheck disable=SC2086
link_sys kosmbus FxDriverEntry "$out/kosmbus_core.o" $kmdf_libs

compile_one kosm_input_hid "$out/kosm_input_hid.o"
# shellcheck disable=SC2086
link_sys kosminput FxDriverEntry "$out/kosm_input_hid.o" $kmdf_libs "$km_lib/vhfkm.lib"

compile_one kosm_stream_win "$out/kosm_stream_win.o"
# shellcheck disable=SC2086
link_sys kosmstream FxDriverEntry "$out/kosm_stream_win.o" $kmdf_libs "$km_lib/wdmsec.lib"

compile_one kosm_net_ndis "$out/kosm_net_ndis.o"
# shellcheck disable=SC2086
link_sys kosmnet FxDriverEntry "$out/kosm_net_ndis.o" $kmdf_libs \
	"$netcx_lib/NetAdapterCx.lib" "$km_lib/ndis.lib"

compile_one kosm_audio_wave "$out/kosm_audio_wave.o"
link_sys kosmaudio GsDriverEntry "$out/kosm_audio_wave.o" \
	"$km_lib/portcls.lib" "$km_lib/ks.lib"

cp "$src/inf/"*.inf "$out/"
echo "built Windows 11 ARM64 Kosm-Bus driver suite in $out"
