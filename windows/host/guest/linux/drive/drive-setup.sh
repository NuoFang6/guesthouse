#!/bin/sh
# Sets up a Linux system that starts from the host's own drive (Windows host, "Start from a drive")
# to draw with the host's card by GPU-PV, or takes that back out. Run as root, inside that system
# booted as a guest, once: the machine boots from a small FAT disk of the host's labelled GHSETUP,
# with a copy of the system's boot loader whose kernel command line runs this (through
# guesthouse/setup-boot.sh, then powers off), this script, the files below and `action` (install or
# remove). The system's EFI partition isn't part of that boot, and nothing here writes it.
#
# install, on Arch, Fedora, Ubuntu or Debian: dxgkrnl and ghkms built with DKMS for every installed
# kernel; Guesthouse's Mesa in /opt/ghkms-mesa; the host's GPU files in /usr/lib/wsl; guest-mode.sh
# and its unit, which turn all of it on only under Hyper-V, so the bare machine is untouched; the
# presenter; Hyper-V's drivers in the initramfs where it's made for this machine alone. Each change
# goes in /var/lib/guesthouse/manifest as it's made (drive-manifest.sh), with a copy of each file it
# changes; drive-setup.list says the same in words, for the person before it's done.
# remove: drive-remove.sh, which undoes exactly the manifest.
#
# On the bare machine it does nothing and restarts. What it did goes to the setup's disk
# (drive-setup.log, result, manifest) for the host.
#
# Usage: drive-setup.sh [install|remove] [FILES]   (FILES: the files disk, default this folder)
set -u
here=$(cd "$(dirname "$0")" && pwd)
action=${1:-$(cat "$here/action" 2> /dev/null || echo install)}
files=${2:-$here}
log=$files/drive-setup.log
: > "$log" 2> /dev/null || log=/run/guesthouse-drive-setup.log

say() {
    printf 'guesthouse: setup: %s\n' "$*"
    printf '%s %s\n' "$(date +%T)" "$*" >> "$log"
    [ -w /dev/ttyS0 ] && printf 'guesthouse: setup: %s\n' "$*" > /dev/ttyS0
    return 0
}
finish() {
    echo "$1" > "$files/result" 2> /dev/null
    [ -f /var/lib/guesthouse/manifest ] && cp /var/lib/guesthouse/manifest "$files/manifest" 2> /dev/null
    sync
    say "ended: $1"
    [ "$1" = ok ] && exit 0
    exit 1
}
step() {
    say "$*"
    "$@" >> "$log" 2>&1
}

if [ "$(systemd-detect-virt --vm 2> /dev/null)" != microsoft ]; then
    say "not running under Hyper-V: nothing set up; restarting into the system as it was"
    systemctl reboot
    exit 0
fi
[ "$(id -u)" = 0 ] || finish "failed: not run as root"

if [ "$action" = remove ]; then
    remover=/usr/local/lib/guesthouse/drive-remove.sh
    [ -f "$remover" ] || remover=$here/drive-remove.sh
    # The system keeps its own list; the host's copy of it is for a system that lost it.
    if [ ! -f /var/lib/guesthouse/manifest ] && [ -f "$files/manifest-kept" ]; then
        mkdir -p /var/lib/guesthouse && cp "$files/manifest-kept" /var/lib/guesthouse/manifest
        say "the system's list of changes was gone: the host's copy is used"
    fi
    say "removing Guesthouse's changes"
    sh "$remover" >> "$log" 2>&1 && finish ok
    finish "failed: some changes couldn't be undone (see drive-setup.log)"
fi

# shellcheck source=drive-manifest.sh
. "$here/drive-manifest.sh"
[ -f "$GH_MANIFEST" ] && say "set up before: the new setup adds to that list"

# ---- Which system, and the network the packages come over.
. /etc/os-release
family=
for id in $ID ${ID_LIKE:-}; do
    case $id in arch | fedora | ubuntu | debian)
        family=$id
        break
        ;;
    esac
done
[ -n "$family" ] || finish "failed: $ID isn't a system Guesthouse's setup knows (Arch, Fedora, Ubuntu, Debian)"
say "$PRETTY_NAME, family $family, kernel $(uname -r)"
# systemd.run's boot reaches kernel-command-line.target, which starts no network of its own.
for unit in systemd-networkd.service systemd-resolved.service NetworkManager.service; do
    systemctl start "$unit" 2> /dev/null
done
waited=0
while [ "$waited" -lt 90 ] && ! ip -4 route show default | grep -q .; do
    sleep 3
    waited=$((waited + 3))
done
ip -4 route show default | grep -q . || finish "failed: no network, which the packages and dxgkrnl's source need"

packages_now() {
    case $family in
    arch) pacman -Qq ;;
    fedora) rpm -qa --qf '%{NAME}\n' ;;
    *) dpkg-query -W -f '${db:Status-Abbrev} ${Package}\n' | awk '$1 == "ii" { print $2 }' ;;
    esac | sort -u
}
packages_now > /run/guesthouse-packages-before

# ---- Packages: the compiler, the kernels' headers, DKMS, git. The running kernel's headers are
# needed; another installed kernel's are put in if its distribution still has them.
kernel=$(uname -r)
kernels=$kernel
for folder in /lib/modules/*; do
    k=${folder##*/}
    [ -d "$folder" ] && [ "$k" != "$kernel" ] && { [ -e "/lib/modules/$k/vmlinuz" ] || [ -e "/boot/vmlinuz-$k" ]; } && kernels="$kernels $k"
done
case $family in
arch)
    headers=
    for k in $kernels; do
        base=$(cat "/lib/modules/$k/pkgbase" 2> /dev/null) && headers="$headers $base-headers"
    done
    step pacman -S --needed --noconfirm --asdeps base-devel git dkms ${headers:-linux-headers} ;;
fedora)
    step dnf install -y gcc make git dkms elfutils-libelf-devel "kernel-devel-$kernel" ;;
*)
    export DEBIAN_FRONTEND=noninteractive
    step apt-get update -q
    step apt-get install -y -q --no-install-recommends build-essential git dkms "linux-headers-$kernel" ;;
esac || finish "failed: the build's packages couldn't be installed"
for k in $kernels; do
    [ "$k" = "$kernel" ] && continue
    case $family in
    fedora) step dnf install -y "kernel-devel-$k" ;;
    ubuntu | debian) step apt-get install -y -q --no-install-recommends "linux-headers-$k" ;;
    esac || say "kernel $k's headers aren't to be had"
done

# ---- dxgkrnl (the same commits as dxgkrnl/build.sh) and ghkms, under DKMS.
major=${kernel%%.*}
minor=${kernel#*.}
minor=${minor%%.*}
if [ "$major" -gt 6 ] || { [ "$major" -eq 6 ] && [ "$minor" -ge 18 ]; }; then
    commit=4ee82e228f384c4335f6b2048af72d6956f74c21
elif [ "$major" -eq 6 ] && [ "$minor" -ge 6 ]; then
    commit=a07f9ea8a99139913acbcc1c160b132cb2a49c81
else
    finish "failed: kernel $kernel is older than any dxgkrnl this builds"
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git init -q "$work/wsl"
git -C "$work/wsl" remote add origin https://github.com/microsoft/WSL2-Linux-Kernel.git
git -C "$work/wsl" sparse-checkout set --no-cone /drivers/hv/dxgkrnl/ /include/uapi/misc/d3dkmthk.h
step git -C "$work/wsl" fetch -q --depth 1 --filter=blob:none origin "$commit" &&
    git -C "$work/wsl" checkout -q FETCH_HEAD &&
    [ "$(git -C "$work/wsl" rev-parse HEAD)" = "$commit" ] || finish "failed: dxgkrnl's source couldn't be fetched"

dxg_version=1.$(echo "$commit" | cut -c1-12)
dxg=/usr/src/dxgkrnl-$dxg_version
gh_tree "$dxg"
mkdir -p "$dxg/include/uapi/misc"
cp "$work/wsl/drivers/hv/dxgkrnl/"*.c "$work/wsl/drivers/hv/dxgkrnl/"*.h "$dxg/"
cp "$work/wsl/include/uapi/misc/d3dkmthk.h" "$dxg/include/uapi/misc/"
cp "$files/dxgkrnl/Kbuild" "$files/dxgkrnl/guesthouse-compat.h" "$dxg/"
if [ "$commit" = a07f9ea8a99139913acbcc1c160b132cb2a49c81 ] && [ "$minor" -ge 8 ]; then
    sed -i 's/eventfd_signal(\([^,]*\), 1)/eventfd_signal(\1)/' "$dxg"/*.c
fi
ghkms_version=1.$(cat "$files/ghkms/"*.c "$files/ghkms/"*.h | cksum | cut -d' ' -f1)
ghkms=/usr/src/ghkms-$ghkms_version
gh_tree "$ghkms"
cp "$files/ghkms/Kbuild" "$files/ghkms/"*.c "$files/ghkms/"*.h "$ghkms/"
for module in "dxgkrnl $dxg_version $dxg" "ghkms $ghkms_version $ghkms"; do
    set -- $module
    printf 'PACKAGE_NAME="%s"\nPACKAGE_VERSION="%s"\nBUILT_MODULE_NAME[0]="%s"\nDEST_MODULE_LOCATION[0]="/updates"\nAUTOINSTALL="yes"\n' \
        "$1" "$2" "$1" > "$3/dkms.conf"
    step dkms add "$1/$2" && gh_dkms "$1/$2" || finish "failed: DKMS didn't take $1"
    for k in $kernels; do
        [ -d "/lib/modules/$k/build" ] || {
            say "kernel $k has no headers: $1 isn't built for it"
            continue
        }
        step dkms install "$1/$2" -k "$k" || finish "failed: $1 didn't build for kernel $k (see drive-setup.log)"
    done
done

# ---- Guesthouse's Mesa: the host's build for this release, or built here.
mesa_built=$files/desktop/$ID-${VERSION_ID:-rolling}/ghkms-mesa.tar.gz
gh_tree /opt/ghkms-mesa
if [ -f "$mesa_built" ]; then
    say "Guesthouse's Mesa from the host's build for $ID ${VERSION_ID:-}"
    tar -xzf "$mesa_built" -C /opt || finish "failed: Mesa's files didn't unpack"
else
    say "building Guesthouse's Mesa here (this takes a while)"
    # Its build dependencies come from the source packages, which build.sh turns on.
    for list in /etc/apt/sources.list.d/ubuntu.sources /etc/apt/sources.list.d/debian.sources /etc/apt/sources.list; do
        [ -f "$list" ] && gh_file "$list"
    done
    out=$work/mesa-out
    step bash "$files/desktop/source/build.sh" "$files/desktop/source/mesa-patches" "$out" &&
        tar -xzf "$out"/*/ghkms-mesa.tar.gz -C /opt || finish "failed: Mesa didn't build (see drive-setup.log)"
    rm -rf /opt/src/ghkms-mesa /opt/src/libdrm
    rmdir /opt/src 2> /dev/null
fi

# ---- The host's GPU files, as WSL has them.
[ -d "$files/wsl/lib" ] || finish "failed: the files disk has no wsl/lib"
gh_tree /usr/lib/wsl
cp -r "$files/wsl/." /usr/lib/wsl/ || finish "failed: the GPU files didn't copy"
chmod -R u+rwX,go+rX,go-w /usr/lib/wsl

# ---- Guest mode, the presenter, the display's names.
put() { # SOURCE PATH MODE
    gh_file "$2" && install -m "$3" "$1" "$2" || finish "failed: $2 couldn't be written"
}
put "$here/guest-mode.sh" /usr/local/lib/guesthouse/guest-mode.sh 0755
put "$here/guesthouse-guest-mode.service" /etc/systemd/system/guesthouse-guest-mode.service 0644
put "$files/desktop/guesthouse-presenter" /usr/lib/guesthouse/guesthouse-presenter 0755
put "$here/guesthouse-drive-presenter.service" /etc/systemd/system/guesthouse-drive-presenter.service 0644
gh_file /etc/udev/rules.d/70-guesthouse-ghkms.rules
cat > /etc/udev/rules.d/70-guesthouse-ghkms.rules << 'EOF'
# Guesthouse: ghkms is the desktop's display as a Hyper-V guest; Hyper-V's own stays for the console.
# Neither is there on the bare machine.
SUBSYSTEM=="drm", KERNEL=="card*", KERNELS=="ghkms", SYMLINK+="dri/ghkms"
SUBSYSTEM=="drm", KERNEL=="card*", DRIVERS=="hyperv_drm", TAG+="mutter-device-ignore"
EOF
gh_file /etc/profile.d/guesthouse-guest.sh
cat > /etc/profile.d/guesthouse-guest.sh << 'EOF'
# Guesthouse: a desktop started from a console gets guest mode's display settings, which are there
# only under Hyper-V (guest-mode.sh).
if [ -r /etc/environment.d/90-guesthouse.conf ]; then
    set -a
    . /etc/environment.d/90-guesthouse.conf
    set +a
fi
EOF
systemctl daemon-reload
gh_unit guesthouse-guest-mode.service || finish "failed: guest mode's unit couldn't be enabled"
gh_unit guesthouse-drive-presenter.service || finish "failed: the presenter's unit couldn't be enabled"
gh_line "$GH_KNOWS_OWN_VMM"

# ---- Hyper-V's drivers in an initramfs made for this machine alone (Debian's and Ubuntu's take
# most drivers as they are).
hv="hv_vmbus hv_storvsc hv_netvsc hv_utils"
case $family in
arch)
    gh_file /etc/mkinitcpio.conf.d/guesthouse.conf
    echo "MODULES+=($hv)" > /etc/mkinitcpio.conf.d/guesthouse.conf
    gh_rebuild initramfs
    step mkinitcpio -P || finish "failed: the initramfs didn't rebuild (see drive-setup.log)"
    # Where /boot is the EFI partition, this boot has the setup's disk there instead.
    [ -f /boot/drive-setup.sh ] && say "the initramfs was made on the setup's disk, which stands in for the EFI partition in this boot; the EFI partition's own is made with Hyper-V's drivers at the next kernel update" ;;
fedora)
    gh_file /etc/dracut.conf.d/guesthouse.conf
    echo "add_drivers+=\" $hv \"" > /etc/dracut.conf.d/guesthouse.conf
    gh_rebuild initramfs
    step dracut --regenerate-all --force || finish "failed: the initramfs didn't rebuild (see drive-setup.log)" ;;
esac

# ---- The packages it put in, and its own undo.
packages_now | comm -13 /run/guesthouse-packages-before - | while read -r name; do gh_package "$name"; done
put "$here/drive-manifest.sh" /usr/local/lib/guesthouse/drive-manifest.sh 0644
put "$here/drive-remove.sh" /usr/local/lib/guesthouse/drive-remove.sh 0755
gh_rebuild ldconfig
ldconfig
say "set up; the manifest is $GH_MANIFEST ($(grep -vc '^#' "$GH_MANIFEST") lines)"
finish ok
