#!/bin/sh
# SPDX-License-Identifier: MIT
# Build Windows ARM64X KosmicKrisp Vulkan ICD (ruxnvk.dll) and Vulkan tests.
set -eu

[ $# -ge 1 ] || { echo "usage: sh $0 ROOT" >&2; exit 2; }
src=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$1" && pwd)
arm64x=${RUXN_ARM64X:-1}
wow64=${RUXN_WOW64:-1}

llvm="$root/.tools/llvm-mingw/bin"
venv=${VENV:-$root/.venv/bin}
if [ ! -x "$venv/meson" ] && [ -x "$root/.venv-py313/bin/meson" ]; then
	venv="$root/.venv-py313/bin"
fi
brew_prefix=${HOMEBREW_PREFIX:-$(brew --prefix 2>/dev/null || echo /opt/homebrew)}
mesa="$root/.tools/src/mesa"
spv_cache="$root/.tools/kk-spirv"
native_bin="$root/.tools/native-mesa-bin"

export PATH="$brew_prefix/opt/bison/bin:$venv:$native_bin:$brew_prefix/bin:/usr/bin:/bin"

if [ ! -d "$mesa/src/kosmickrisp/vulkan" ]; then
	echo "error: missing Mesa tree at $mesa" >&2
	exit 1
fi
if [ ! -f "$spv_cache/libkk.spv" ] || [ ! -x "$native_bin/kk_clc" ]; then
	echo "error: run vk-win/mesa-tools-build.sh $root first" >&2
	exit 1
fi

out="$root/build/vk-win"
mkdir -p "$out/gen" "$out/obj" "$out/stick"
if [ "$arm64x" = 1 ]; then
	mkdir -p "$out/arm64x"
fi

cat > "$out/gen/cross-aarch64.txt" <<EOF
[binaries]
c = '$llvm/aarch64-w64-mingw32-clang'
cpp = '$llvm/aarch64-w64-mingw32-clang++'
ar = '$llvm/aarch64-w64-mingw32-ar'
strip = '$llvm/aarch64-w64-mingw32-strip'
windres = '$llvm/aarch64-w64-mingw32-windres'
pkg-config = '/usr/bin/false'

[host_machine]
system = 'windows'
cpu_family = 'aarch64'
cpu = 'aarch64'
endian = 'little'

[properties]
needs_exe_wrapper = true
EOF

cat > "$out/gen/cross-arm64ec.txt" <<EOF
[binaries]
c = '$llvm/arm64ec-w64-mingw32-clang'
cpp = '$llvm/arm64ec-w64-mingw32-clang++'
ar = '$llvm/arm64ec-w64-mingw32-ar'
strip = '$llvm/arm64ec-w64-mingw32-strip'
windres = '$llvm/arm64ec-w64-mingw32-windres'
pkg-config = '/usr/bin/false'

[host_machine]
system = 'windows'
cpu_family = 'aarch64'
cpu = 'arm64ec'
endian = 'little'

[properties]
needs_exe_wrapper = true
EOF

cat > "$out/gen/cross-i686.txt" <<EOF
[binaries]
c = '$llvm/i686-w64-mingw32-clang'
cpp = '$llvm/i686-w64-mingw32-clang++'
ar = '$llvm/i686-w64-mingw32-ar'
strip = '$llvm/i686-w64-mingw32-strip'
windres = '$llvm/i686-w64-mingw32-windres'
pkg-config = '/usr/bin/false'

[host_machine]
system = 'windows'
cpu_family = 'x86'
cpu = 'i686'
endian = 'little'

[properties]
needs_exe_wrapper = true
EOF

cat > "$out/gen/native-mac.txt" <<EOF
[binaries]
c = 'cc'
cpp = 'c++'
ar = 'ar'
pkg-config = '$brew_prefix/bin/pkgconf'
bison = '$brew_prefix/opt/bison/bin/bison'
mesa_clc = '$native_bin/mesa_clc'
vtn_bindgen2 = '$native_bin/vtn_bindgen2'
kk_clc = '$native_bin/kk_clc'
EOF

spv_rel=$("$venv/python3" -c 'import os, sys; print(os.path.relpath(sys.argv[1], sys.argv[2]))' "$spv_cache" "$mesa")

setup_arch() {
	arch=$1
	cross=$2
	bdir="$out/$arch"
	extra_c="-DVK_USE_PLATFORM_WIN32_KHR"
	if [ "$arch" = arm64ec ]; then
		extra_c="$extra_c -fms-extensions"
	fi
	set --
	if [ "$arch" = x86 ]; then
		set -- -Dc_link_args="-static -s -Wl,--kill-at" -Dcpp_link_args="-static -s -Wl,--kill-at"
	fi
	if [ ! -f "$bdir/build.ninja" ]; then
		"$venv/meson" setup "$bdir" "$mesa" \
			--cross-file "$cross" \
			--native-file "$out/gen/native-mac.txt" \
			--buildtype=release \
			-Dwrap_mode=nodownload \
			-Dplatforms=windows \
			-Dvulkan-drivers=kosmickrisp \
			-Dgallium-drivers= \
			-Dkosmickrisp-bridge=kosm \
			-Dkosmickrisp-spirv="$spv_rel" \
			-Dprecomp-compiler=system \
			-Dmesa-clc=system \
			-Dllvm=disabled \
			-Dshader-cache=disabled \
			-Dzlib=disabled \
			-Dzstd=disabled \
			-Dexpat=disabled \
			-Degl=disabled \
			-Dopengl=false \
			-Dglx=disabled \
			-Dshared-glapi=disabled \
			-Dc_args="$extra_c" \
			-Dcpp_args="$extra_c" \
			"$@"
	fi
	ninja -C "$bdir" src/kosmickrisp/vulkan/vulkan_kosmickrisp.dll
}

setup_arch arm64 "$out/gen/cross-aarch64.txt"

if [ "$arm64x" = 1 ]; then
	setup_arch arm64ec "$out/gen/cross-arm64ec.txt"
	"$venv/python3" - "$llvm/aarch64-w64-mingw32-clang++" "$out" <<'PY_LINK'
import os, shlex, subprocess, sys

cxx, out = sys.argv[1], sys.argv[2]

def collect(bdir, target_suffix):
    ninja = os.path.join(bdir, "build.ninja")
    link_args = []
    found = False
    with open(ninja, "r", encoding="utf-8") as f:
        lines = f.read().splitlines()
    for i, line in enumerate(lines):
        if line.startswith("build ") and target_suffix in line and ": cpp_LINKER" in line:
            for j in range(i + 1, min(i + 15, len(lines))):
                if lines[j].startswith(" LINK_ARGS = "):
                    link_args = shlex.split(lines[j][len(" LINK_ARGS = "):])
                    found = True
                    break
                if lines[j].startswith("build "):
                    break
            if found:
                break
    if not found:
        raise RuntimeError(f"Missing LINK_ARGS for {target_suffix} in {ninja}")

    whole_archives = []
    archives = []
    sys_libs = []
    def_file = None
    in_whole = False
    for tok in link_args:
        if tok == "-Wl,--whole-archive":
            in_whole = True
        elif tok == "-Wl,--no-whole-archive":
            in_whole = False
        elif not tok.startswith("-") and tok.endswith(".def"):
            def_file = os.path.join(bdir, tok)
        elif not tok.startswith("-") and tok.endswith(".a"):
            p = os.path.join(bdir, tok)
            if in_whole:
                whole_archives.append(p)
            else:
                archives.append(p)
        elif tok.startswith("-l") and tok != "-lm":
            if tok not in sys_libs:
                sys_libs.append(tok)
    return whole_archives, archives, sys_libs, def_file

a64_w, a64_a, sys_libs, def_file = collect(os.path.join(out, "arm64"), "vulkan_kosmickrisp.dll")
ec_w, ec_a, _, _ = collect(os.path.join(out, "arm64ec"), "vulkan_kosmickrisp.dll")

vk_out = os.path.join(out, "arm64x", "ruxnvk.dll")
vk_imp = os.path.join(out, "arm64x", "libruxnvk.dll.a")
cmd = [
    cxx, "-shared", "-static", "-s", "-Wl,-m,arm64xpe", "-Wl,--file-alignment=4096",
    "-Wl,--nxcompat", "-Wl,--dynamicbase",
    "-o", vk_out,
    f"-Wl,--out-implib,{vk_imp}",
    def_file,
    "-Wl,--start-group",
    "-Wl,--whole-archive", *a64_w, *ec_w, "-Wl,--no-whole-archive",
    *a64_a, *ec_a,
    *sys_libs,
    "-Wl,--end-group",
]
print("Linking ARM64X ruxnvk.dll...")
subprocess.check_call(cmd)
PY_LINK
	vk_dll="$out/arm64x/ruxnvk.dll"
	"$llvm/llvm-readobj" --file-headers --coff-exports "$vk_dll" > "$out/gen/ruxnvk-inspect.txt"
	grep -q "IMAGE_FILE_MACHINE_ARM64X" "$out/gen/ruxnvk-inspect.txt" || {
		echo "error: ruxnvk.dll is not ARM64X" >&2
		exit 1
	}
	grep -q "vk_icdGetInstanceProcAddr" "$out/gen/ruxnvk-inspect.txt" || {
		echo "error: ruxnvk.dll missing vk_icdGetInstanceProcAddr export" >&2
		exit 1
	}
else
	vk_dll="$out/arm64/src/kosmickrisp/vulkan/vulkan_kosmickrisp.dll"
fi

if [ "$wow64" = 1 ]; then
	setup_arch x86 "$out/gen/cross-i686.txt"
	vk32_dll="$out/x86/src/kosmickrisp/vulkan/vulkan_kosmickrisp.dll"
	"$llvm/llvm-readobj" --file-headers --coff-exports --coff-imports "$vk32_dll" | tr -d '\r' > "$out/gen/ruxnvk32-inspect.txt"
	grep -q "IMAGE_FILE_MACHINE_I386" "$out/gen/ruxnvk32-inspect.txt" || {
		echo "error: ruxnvk32.dll is not i386" >&2
		exit 1
	}
	grep -q "Name: vk_icdGetInstanceProcAddr$" "$out/gen/ruxnvk32-inspect.txt" || {
		echo "error: ruxnvk32.dll missing undecorated vk_icdGetInstanceProcAddr export" >&2
		exit 1
	}
	if grep -qiE 'Name: (libc\+\+|libunwind|libwinpthread)' "$out/gen/ruxnvk32-inspect.txt"; then
		echo "error: ruxnvk32.dll imports non-system runtime DLL" >&2
		exit 1
	fi
fi

for name in vert frag; do
	spirv-as --target-env vulkan1.0 "$src/tri.$name.spvasm" -o "$out/gen/tri.$name.spv"
	spirv-val --target-env vulkan1.0 "$out/gen/tri.$name.spv"
	"$venv/python3" - "$out/gen/tri.$name.spv" "$out/gen/tri_${name}_spv.inc" <<'PY_SPV'
import struct, sys
data = open(sys.argv[1], "rb").read()
assert len(data) % 4 == 0
words = struct.unpack(f"<{len(data)//4}I", data)
with open(sys.argv[2], "w", encoding="utf-8") as f:
    for i in range(0, len(words), 8):
        f.write("    " + ", ".join(f"0x{w:08x}u" for w in words[i:i+8]) + ",\n")
PY_SPV
done

cflags="-O2 -Wall -Wextra -Werror -mconsole -I$mesa/include -I$out/gen"
# shellcheck disable=SC2086
"$llvm/aarch64-w64-mingw32-clang" $cflags "$src/vkprobe.c" -o "$out/obj/vkprobe-arm64.exe" -lgdi32 -luser32
# shellcheck disable=SC2086
"$llvm/x86_64-w64-mingw32-clang" $cflags "$src/vkprobe.c" -o "$out/obj/vkprobe-x64.exe" -lgdi32 -luser32
# shellcheck disable=SC2086
"$llvm/aarch64-w64-mingw32-clang" $cflags "$src/vktri.c" -o "$out/obj/vktri-arm64.exe" -lgdi32 -luser32
# shellcheck disable=SC2086
"$llvm/x86_64-w64-mingw32-clang" $cflags "$src/vktri.c" -o "$out/obj/vktri-x64.exe" -lgdi32 -luser32
if [ "$wow64" = 1 ]; then
	# shellcheck disable=SC2086
	"$llvm/i686-w64-mingw32-clang" $cflags "$src/vkprobe.c" -o "$out/obj/vkprobe-x86.exe" -lgdi32 -luser32
	# shellcheck disable=SC2086
	"$llvm/i686-w64-mingw32-clang" $cflags "$src/vktri.c" -o "$out/obj/vktri-x86.exe" -lgdi32 -luser32
fi

cp "$vk_dll" "$out/stick/ruxnvk.dll"
cp "$src/ruxnvk_icd.json" "$out/stick/ruxnvk_icd.json"
cp "$out/obj/vkprobe-arm64.exe" "$out/obj/vkprobe-x64.exe" "$out/obj/vktri-arm64.exe" "$out/obj/vktri-x64.exe" "$out/stick/"
if [ "$wow64" = 1 ]; then
	cp "$vk32_dll" "$out/stick/ruxnvk32.dll"
	cp "$src/ruxnvk32_icd.json" "$out/stick/ruxnvk32_icd.json"
	cp "$out/obj/vkprobe-x86.exe" "$out/obj/vktri-x86.exe" "$out/stick/"
fi
echo "built; for the stick: $out/stick/"
ls -lh "$out/stick/"
