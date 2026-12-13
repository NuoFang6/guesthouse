#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Builds our Mesa in the build VM, for Ubuntu 26.04's glibc, from the tree
# in ~/mesa-src (build-mesa.sh puts it there): Zink, EGL, GBM, GLES 2 and GL
# with GLX, the Wayland and X11 platforms, through glvnd with the vendor
# name pvg, prefix /opt/pvg-mesa, installed into ~/mesa-stage by DESTDIR. It
# has no Vulkan driver of its own: Zink draws through the one the Vulkan
# loader gives it, which is Kosmodrom's (below, and mesa-pkg/route.c).
#
# mesa_clc and vtn_bindgen2 come first from a build of their own with LLVM
# (Ubuntu's LLVM 21), and the build that is packaged takes them as
# -Dmesa-clc=system with LLVM off, so nothing it installs links LLVM.
#
# The libraries get the run path /opt/pvg-mesa/lib, so that what glvnd,
# libgbm and the Vulkan loader open by its full path finds libgallium
# beside it with no ld.so.conf.d file. Our libgbm.so.1 is not packaged:
# every process uses Ubuntu's, which opens our backend (make-package.sh).
#
# With PVG_MESA_KIND=kosm it builds Kosmodrom's Vulkan driver instead, the
# same way from ~/kosm-src into ~/kosm-stage: KosmicKrisp alone with the
# bridge kosm, prefix /opt/kosm-mesa, with a mesa_clc of that tree's own and
# logs named kosm-*.log. On Fedora that build is followed by the same driver
# for x86-64, for the programs FEX runs: a cross build of the same tree with
# clang and lld against a sysroot of Fedora's x86-64 packages (vm-packages.sh
# makes it in PVG_X86_ROOT, /opt/pvg-x86-root), which takes mesa_clc and
# kk_clc from the native build, into ~/build-kosm-mesa-x86. Its library goes
# into the stage as opt/kosm-mesa/x86_64/lib64/libvulkan_kosmickrisp.so.
# PVG_KOSM_X86_BUILD=no leaves it out (a library handed in, lib.sh's
# PVG_KOSM_X86), yes asks for it elsewhere too; a failed cross build fails.
set -eu
kind=${PVG_MESA_KIND:-pvg}
case $kind in
pvg)
	src=$HOME/mesa-src clc=$HOME/build-clc build=$HOME/build-mesa stage=$HOME/mesa-stage
	prefix=/opt/pvg-mesa log=$HOME/ bin=$HOME/clc-bin
	set -- -Dgallium-drivers=zink -Dvulkan-drivers= \
		-Dplatforms=x11,wayland -Degl=enabled -Dgbm=enabled -Dopengl=true -Dgles1=disabled \
		-Dgles2=enabled -Dglx=dri -Dglvnd=enabled -Dglvnd-vendor-name=pvg "$@"
	;;
kosm)
	src=$HOME/kosm-src clc=$HOME/build-kosm-clc build=$HOME/build-kosm-mesa stage=$HOME/kosm-stage
	prefix=/opt/kosm-mesa log=$HOME/kosm- bin=$HOME/kosm-clc-bin
	set -- -Dgallium-drivers= -Dvulkan-drivers=kosmickrisp -Dkosmickrisp-bridge=kosm \
		-Dplatforms=x11,wayland -Degl=disabled -Dgbm=disabled -Dopengl=false -Dgles1=disabled \
		-Dgles2=disabled -Dglx=disabled -Dglvnd=disabled "$@"
	;;
*) echo "vm-mesa: PVG_MESA_KIND is pvg or kosm"; exit 1 ;;
esac
start=$(date +%s)
mkdir -p "$src/subprojects/packagecache"
cp "$HOME"/dl/*.tar.* "$src/subprojects/packagecache/" 2>/dev/null || true

if [ ! -f "$clc/build.ninja" ]; then
	meson setup "$clc" "$src" --prefix="$HOME/clc" --libdir=lib \
		-Dbuildtype=release -Dgallium-drivers= -Dvulkan-drivers= -Dplatforms= \
		-Dglx=disabled -Degl=disabled -Dgbm=disabled -Dopengl=false -Dgles1=disabled \
		-Dgles2=disabled -Dvideo-codecs= -Dvalgrind=disabled -Dlibunwind=disabled \
		-Dlmsensors=disabled -Dmesa-clc=enabled -Dinstall-mesa-clc=true \
		-Dllvm=enabled -Dshared-llvm=enabled > "${log}clc-setup.log" 2>&1 ||
		{ tail -40 "${log}clc-setup.log"; echo "vm-mesa: FAILED: meson setup of mesa_clc"; exit 1; }
fi
ninja -C "$clc" -j4 src/compiler/clc/mesa_clc src/compiler/spirv/vtn_bindgen2 > "${log}clc-ninja.log" 2>&1 ||
	{ grep -E "error|FAILED" "${log}clc-ninja.log" | head -30; echo "vm-mesa: FAILED: mesa_clc"; exit 1; }
mkdir -p "$bin"
ln -sf "$clc/src/compiler/clc/mesa_clc" "$bin/mesa_clc"
ln -sf "$clc/src/compiler/spirv/vtn_bindgen2" "$bin/vtn_bindgen2"
export PATH=$bin:$PATH
echo "vm-mesa: mesa_clc after $(($(date +%s) - start)) s"

if [ ! -f "$build/build.ninja" ]; then
	meson setup "$build" "$src" --prefix=$prefix --libdir=lib \
		-Dbuildtype=release -Dllvm=disabled -Dmesa-clc=system -Dvideo-codecs= \
		-Dvalgrind=disabled -Dlibunwind=disabled -Dlmsensors=disabled \
		-Dc_link_args=-Wl,-rpath,$prefix/lib -Dcpp_link_args=-Wl,-rpath,$prefix/lib \
		"$@" > "${log}mesa-setup.log" 2>&1 ||
		{ tail -40 "${log}mesa-setup.log"; echo "vm-mesa: FAILED: meson setup"; exit 1; }
	sed -n '/^Message\|^  /p' "${log}mesa-setup.log" | tail -40
fi
ninja -C "$build" -j4 > "${log}mesa-ninja.log" 2>&1 ||
	{ grep -E "error|FAILED" "${log}mesa-ninja.log" | head -40; echo "vm-mesa: FAILED: ninja"; exit 1; }
tail -2 "${log}mesa-ninja.log"
rm -rf "$stage"
DESTDIR=$stage ninja -C "$build" install > "${log}mesa-install.log" 2>&1 ||
	{ tail -20 "${log}mesa-install.log"; echo "vm-mesa: FAILED: install"; exit 1; }
# The libraries' names have no spaces.
# shellcheck disable=SC2044
for lib in $(find "$stage" -name "*.so*" -type f); do
	readelf -d "$lib" | grep -q "libLLVM" && echo "vm-mesa: $lib links LLVM"
	readelf -d "$lib" | grep -q "RUNPATH.*$prefix/lib" || echo "vm-mesa: $lib has no run path"
done

x86=${PVG_KOSM_X86_BUILD:-}
if [ "$kind" = kosm ] && [ -z "$x86" ]; then
	x86=no
	[ "$(. /etc/os-release && echo "${ID:-}")" = fedora ] && x86=yes
	[ $x86 = yes ] || echo "vm-mesa: no x86-64 build of Kosmodrom's driver on this system (it is made on Fedora): kosm-mesa has none, and the programs FEX runs find no GPU"
fi
if [ "$kind" = kosm ] && [ "$x86" = yes ]; then
	# The library alone, without SPIRV-Tools (an x86-64 rootfs of another
	# distribution has it under another name, or not at all) and without a
	# run path: it is opened by its full path and needs nothing beside it.
	xroot=${PVG_X86_ROOT:-/opt/pvg-x86-root}
	xbuild=$HOME/build-kosm-mesa-x86 xlib=src/kosmickrisp/vulkan/libvulkan_kosmickrisp.so
	[ -f "$xroot/usr/lib64/libc.so" ] ||
		{ echo "vm-mesa: FAILED: no x86-64 sysroot in $xroot (vm-packages.sh makes it)"; exit 1; }
	[ -x "$build/src/kosmickrisp/clc/kk_clc" ] || { echo "vm-mesa: FAILED: no kk_clc in $build"; exit 1; }
	ln -sf "$build/src/kosmickrisp/clc/kk_clc" "$bin/kk_clc"
	mkdir -p "$HOME/kosm-x86"
	printf '#!/bin/sh\nPKG_CONFIG_SYSROOT_DIR=%s PKG_CONFIG_LIBDIR=%s exec pkgconf "$@"\n' \
		"$xroot" "$xroot/usr/lib64/pkgconfig:$xroot/usr/share/pkgconfig" > "$HOME/kosm-x86/pkg-config"
	chmod 755 "$HOME/kosm-x86/pkg-config"
	cat > "$HOME/kosm-x86/cross.ini" << EOF
[binaries]
c = ['clang', '--target=x86_64-redhat-linux', '--sysroot=$xroot']
cpp = ['clang++', '--target=x86_64-redhat-linux', '--sysroot=$xroot']
c_ld = 'lld'
cpp_ld = 'lld'
ar = 'llvm-ar'
nm = 'llvm-nm'
strip = 'llvm-strip'
pkg-config = '$HOME/kosm-x86/pkg-config'
exe_wrapper = ['qemu-x86_64-static', '-L', '$xroot']
[host_machine]
system = 'linux'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
	if [ ! -f "$xbuild/build.ninja" ]; then
		meson setup "$xbuild" "$src" --cross-file "$HOME/kosm-x86/cross.ini" --prefix=$prefix/x86_64 \
			--libdir=lib64 -Dbuildtype=release -Dllvm=disabled -Dmesa-clc=system -Dprecomp-compiler=system \
			-Dspirv-tools=disabled -Dvideo-codecs= -Dvalgrind=disabled -Dlibunwind=disabled \
			-Dlmsensors=disabled "$@" > "${log}x86-setup.log" 2>&1 ||
			{ tail -40 "${log}x86-setup.log"; echo "vm-mesa: FAILED: meson setup for x86-64"; exit 1; }
	fi
	ninja -C "$xbuild" -j4 "$xlib" > "${log}x86-ninja.log" 2>&1 ||
		{ grep -E "error|FAILED" "${log}x86-ninja.log" | head -40; echo "vm-mesa: FAILED: ninja for x86-64"; exit 1; }
	readelf -h "$xbuild/$xlib" | grep -q "Machine:.*X86-64" ||
		{ echo "vm-mesa: FAILED: $xlib is not for x86-64"; exit 1; }
	mkdir -p "$stage$prefix/x86_64/lib64"
	cp "$xbuild/$xlib" "$stage$prefix/x86_64/lib64/"
	echo "vm-mesa: x86-64 driver after $(($(date +%s) - start)) s, for glibc $(readelf -V "$xbuild/$xlib" |
		grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1) and newer, needs" \
		"$(readelf -d "$xbuild/$xlib" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | paste -sd ' ' -)"
fi
find "$stage" -name "*.so*" -type f | sed "s|^$stage||; s/^/vm-mesa: /"
echo "vm-mesa: ok after $(($(date +%s) - start)) s"
