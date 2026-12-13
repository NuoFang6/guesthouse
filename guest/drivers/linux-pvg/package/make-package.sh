#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Makes Guesthouse's Linux driver package for the build VM's system, Ubuntu
# 26.04 or Debian 13 on arm64, or Fedora 45 on aarch64 with .rpm files in
# place of the .deb files (PVG_IMAGE of vm.sh make chose it), the folder
# the Mac app takes (GUESTHOUSE_DRIVER_DIR) and puts on a disk labelled RUXN:
#   install.sh                          installs the four below (and with --gnome or
#                                       --plasma one of the last two), says how on /dev/ttyAMA0
#   guesthouse-guest-agent.py           the Mac's guest helper, put in place of an older one
#   pvg-dkms_V_all.deb                  the kernel driver's sources, built by DKMS
#   pvg-mesa_V_arm64.deb                our Mesa in /opt/pvg-mesa
#   kosm-mesa_V_arm64.deb               Kosmodrom's Vulkan driver in /opt/kosm-mesa, every
#                                       program's (Fedora's: also for x86-64), cma=, and
#                                       the Kosmodrom window
#   guesthouse-desktop_V_all.deb        weston at boot on the pvg device
#   guesthouse-gnome_V_all.deb          the system's GNOME in place of weston
#   guesthouse-plasma_V_all.deb         KDE Plasma in place of weston
#   guesthouse-linux-driver-latest.json the manifest: every file once, with its sum
# from the commits it names: the driver (guest/drivers/linux-pvg of this repo) and
# our Mesa (ruxnlabs/mesa at the commit lib.sh pins), and Kosmodrom's (at the
# commit mac/build-kosm-host.sh pins). Each Mesa is built in
# the build VM when its stage is not given (build-mesa.sh); Kosmodrom's
# window (guest/linux/kosm-panel) is built there from the driver's commit
# (vm-panel.sh); the .deb
# files are made there too, and the DKMS package is built and installed there
# once as a check (dkms-check.sh). build-here.sh does the same on Ubuntu itself, with no VM.
#
# Usage: make-package.sh PROJECT_ROOT OUT_DIR
# Environment:
#   PVG_VERSION      the package's version (version.txt)
#   PVG_DRIVER       the commit of guest/drivers/linux-pvg (HEAD)
#   PVG_MESA_TREE    a Mesa tree of one's own, PVG_MESA_COMMIT its commit (HEAD); without it
#                    the pinned commit is fetched into target/linux-pvg/mesa-src
#   PVG_MESA_STAGE   a Mesa install from build-mesa.sh for that commit, if there is one
#                    (target/linux-pvg/mesa/stage-COMMIT is taken when it is there, or
#                    for Debian 13 target/linux-pvg/mesa-debian-13/stage-COMMIT)
#   PVG_KOSM_TREE, PVG_KOSM_COMMIT, PVG_KOSM_STAGE  the same for kosm-mesa
#                    (target/linux-pvg/kosm-src, mesa*/kosm-stage-COMMIT); on Fedora
#                    the build has the driver for x86-64 in it (vm-mesa.sh)
#   PVG_KOSM_X86     that driver built elsewhere, a libvulkan_kosmickrisp.so of the
#                    same commit: it goes into kosm-mesa and none is cross-built
#   PVG_KOSM_PANEL   Kosmodrom's window, guesthouse-kosm-panel, built elsewhere for
#                    the VM's system: it goes into kosm-mesa and the VM builds none
#   PVG_VM_UP        yes: the build VM runs already
set -eu
root=$(cd "$1" && pwd)
out=$2
here=$root/guest/drivers/linux-pvg/package
. "$here/lib.sh"
version=${PVG_VERSION:-$(cat "$here/version.txt")}
driver=$(git -C "$root" rev-parse --short=7 "${PVG_DRIVER:-HEAD}")
if [ -n "${PVG_MESA_TREE:-}" ]; then
	mesa_tree=$PVG_MESA_TREE
	mesa=$(git -C "$mesa_tree" rev-parse --short=11 "${PVG_MESA_COMMIT:-HEAD}")
else
	mesa_tree=$root/target/linux-pvg/mesa-src
	pvg_fetch_mesa "$mesa_tree"
	mesa=$(git -C "$mesa_tree" rev-parse --short=11 HEAD)
fi
if [ -n "${PVG_KOSM_TREE:-}" ]; then
	kosm_tree=$PVG_KOSM_TREE
	kosm=$(git -C "$kosm_tree" rev-parse --short=11 "${PVG_KOSM_COMMIT:-HEAD}")
else
	kosm_pin=$(pvg_kosm_pin "$root")
	[ -n "$kosm_pin" ] || { echo "make-package: mac/build-kosm-host.sh names no Mesa commit" >&2; exit 1; }
	kosm_tree=$root/target/linux-pvg/kosm-src
	pvg_fetch_mesa "$kosm_tree" "$kosm_pin"
	tree=$(sh "$root/mac/build-kosm-host.sh" --source-tree "$kosm_tree")
	kosm=$(git -C "$kosm_tree" rev-parse --short=11 "$tree")
fi
vm="sh $here/vm.sh $root"
# The build VM's system (vm.sh start notes it), which the packages are for:
# a Mesa built on one is kept apart from one built on the other, as each
# links its own system's libraries. A VM never started is started once to
# learn it.
vm_dir=${PVG_VM:-$root/target/linux-pvg/vm}
if [ ! -f "$vm_dir/system" ] && [ "${PVG_VM_UP:-}" != yes ]; then
	$vm start 900
	$vm stop
fi
system=$(cat "$vm_dir/system" 2>/dev/null || echo "ubuntu 26.04")
case $system in
"ubuntu 26.04") mesa_out=$root/target/linux-pvg/mesa ;;
*) mesa_out=$root/target/linux-pvg/mesa-$(echo "$system" | tr ' ' -) ;;
esac
# Fedora's packages are .rpm files, named with its release (1.fc45), and its
# Mesa takes lib.sh's options.
mesa_options=
case $system in
fedora\ *)
	pvg_rpm_release=1.fc${system#fedora }
	mesa_options=$PVG_FEDORA_MESA_OPTIONS
	;;
esac
stage=${PVG_MESA_STAGE:-$mesa_out/stage-$mesa}
kosm_stage=${PVG_KOSM_STAGE:-$mesa_out/kosm-stage-$kosm}
protocols=$root/target/linux-pvg/wayland-protocols-1.50.tar.xz
if [ ! -d "$stage/opt/pvg-mesa" ]; then
	pvg_fetch_protocols "$protocols"
	# Empty or options with no spaces in them.
	# shellcheck disable=SC2086
	PVG_WAYLAND_PROTOCOLS=$protocols PVG_OUT=$mesa_out \
		sh "$here/build-mesa.sh" "$root" "$mesa_tree" "$mesa" $mesa_options
fi
if [ ! -d "$kosm_stage/opt/kosm-mesa" ]; then
	pvg_fetch_protocols "$protocols"
	# shellcheck disable=SC2086
	PVG_MESA_KIND=kosm PVG_KOSM_X86_BUILD=$(pvg_kosm_x86_build) PVG_WAYLAND_PROTOCOLS=$protocols PVG_OUT=$mesa_out \
		sh "$here/build-mesa.sh" "$root" "$kosm_tree" "$kosm" $mesa_options
fi
if [ "${PVG_VM_UP:-}" != yes ]; then
	$vm start 900
	trap '$vm stop' EXIT
fi
echo "make-package: version $version for $system, driver $driver, Mesa $mesa, Kosmodrom's Mesa $kosm"

# What goes into the VM: the driver at its commit, the Mesa install, this
# folder as it is (it is packaging).
src=$(mktemp -d /tmp/pvg-src.XXXXXX)
in=$(mktemp -d /tmp/pvg-pkg.XXXXXX)
git -C "$root" archive "$driver" guest/drivers | tar -x -C "$src"
pvg_stage_inputs "$in" "$here" "$src/guest/drivers/linux-pvg" "$stage" "$mesa_tree" "$mesa" "$version" \
	"guest/drivers/linux-pvg at $driver" "$(pvg_mesa_source "$mesa_tree" "$mesa")"
pvg_stage_kosm "$in" "$here" "$kosm_stage" "$kosm_tree" "$kosm" \
	"$(pvg_mesa_source "$kosm_tree" "$kosm" "${PVG_KOSM_TREE:-}")"
rm -rf "$src"
[ -f "${PVG_KOSM_PANEL:-}" ] && pvg_stage_panel "$in" "$PVG_KOSM_PANEL"
$vm ssh 'rm -rf ~/pkg-in && mkdir ~/pkg-in'
COPYFILE_DISABLE=1 tar -C "$in" -cf - . | $vm ssh 'tar -C ~/pkg-in -xf - 2>/dev/null'
rm -rf "$in"
# Kosmodrom's window, when none was handed in: cargo builds it in the VM from
# the repo at the driver's commit, the whole of it, as cargo reads every
# member of the workspace.
if [ ! -f "${PVG_KOSM_PANEL:-}" ]; then
	$vm ssh 'rm -rf ~/panel-src && mkdir ~/panel-src'
	git -C "$root" archive "$driver" | $vm ssh 'tar -C ~/panel-src -xf -'
	$vm ssh sh -s < "$here/vm-panel.sh"
	$vm ssh 'mkdir -p ~/pkg-in/panel && cp ~/panel-out/guesthouse-kosm-panel ~/pkg-in/panel/'
fi
if [ -n "$pvg_rpm_release" ]; then
	$vm ssh sh -s < "$here/vm-rpms.sh"
	check="rpm $version pkg-out/pvg-dkms-$version-$pvg_rpm_release.noarch.rpm"
else
	$vm ssh sh -s < "$here/vm-debs.sh"
	check="deb $version pkg-out/pvg-dkms_${version}_all.deb"
fi
# A check in the build VM: the DKMS package builds and installs the module
# of this version for the VM's kernel, which is the one the guest runs
# (dkms-check.sh; a pvg-dkms the VM had before is removed first, so that
# it does not answer in this one's place). The packages are not taken out
# when it fails.
# shellcheck disable=SC2086
$vm ssh sh -s $check < "$here/dkms-check.sh"

rm -rf "$out"
mkdir -p "$out"
$vm ssh 'tar -C ~/pkg-out -cf - .' | tar -C "$out" -xf -
# The system the packages were made on is the one install.sh takes.
sed -e "s|@VERSION@|$version|" -e "s|@SYSTEM@|$system|" "$here/install.sh" > "$out/install.sh"
chmod 755 "$out/install.sh"
pvg_copy_helper "$root" "$out"
pvg_write_manifest "$out" "$version"
ls -l "$out"
cat "$out/$pvg_manifest_name"
