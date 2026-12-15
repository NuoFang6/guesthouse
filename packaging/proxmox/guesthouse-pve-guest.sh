#!/bin/sh
# Run inside the Linux guest. Ship guest/linux/setup/guest/ beside this file
# as setup/ from the same release, in a directory controlled by root.
set -eu

fail() {
    printf 'guesthouse-pve-guest: %s\n' "$*" >&2
    exit 1
}

usage() {
    echo 'Usage: sh guesthouse-pve-guest.sh --profile desktop|server --distro fedora|ubuntu|debian|arch|cachyos [--dry-run|--apply]'
}

profile='' distro='' mode=''
while [ "$#" -gt 0 ]; do
    case $1 in
        --profile)
            [ -z "$profile" ] && [ -n "${2:-}" ] || fail 'Specify --profile once with a value.'
            profile=$2
            shift ;;
        --distro)
            [ -z "$distro" ] && [ -n "${2:-}" ] || fail 'Specify --distro once with a value.'
            distro=$2
            shift ;;
        --dry-run|--apply|--preflight)
            [ -z "$mode" ] || fail 'Specify only one setup mode.'
            mode=$1 ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
case $profile in desktop|server) ;; *) usage >&2; exit 2 ;; esac

# The upstream AMD package lists assume a graphical install. Supply the EGL
# vendor, GL driver and tools on minimal guests too, without a display manager.
case $distro in
    fedora)
        family=fedora
        hook=nvfwd-mesa.actions
        packages='mesa-dri-drivers mesa-libEGL libglvnd-egl libglvnd-glx policycoreutils-python-utils'
        ;;
    debian|ubuntu)
        family=debian
        hook=apt-nvfwd-mesa.conf
        packages='libegl1 libegl-mesa0 libgl1 libgl1-mesa-dri mesa-utils build-essential'
        ;;
    arch|cachyos)
        family=arch
        hook=91-nvfwd-mesa.hook
        packages='mesa libglvnd'
        ;;
    '') usage >&2; exit 2 ;;
    *) fail 'No automatic native context setup for this distribution. Configure and verify guest Mesa manually.' ;;
esac

echo "AMD native context in the $distro guest ($profile). Take a guest backup first."
echo 'Requires a writable x86_64 systemd guest, Bash, flock, kmod, virtio_gpu, native fw_cfg and working package repositories.'
echo "Run Guesthouse setup/setup-own.sh with the AMD manifest and additional packages: $packages."
echo 'Install Mesa tools, replace /usr/lib/nvfwd, configure the power button, boot check and Mesa update hook.'
if [ "$family" = arch ]; then
    echo 'Requires distro Mesa with amdgpu-virtio already enabled. No Arch rebuild is available.'
else
    echo 'Rebuild and install 64-bit Mesa from matching distro sources if needed. Allow 8 GiB free under /var/cache/nvfwd plus dependencies. No 32-bit Mesa.'
    if [ "$family" = debian ]; then
        echo 'Guesthouse can enable deb-src in configured APT sources and install build dependencies.'
    else
        echo 'Requires dnf5 with the source RPM and matching build dependencies available.'
    fi
fi
echo 'Check surfaceless OpenGL (radeonsi) and Vulkan (RADV). No automatic reboot or Venus fallback on Proxmox.'
if [ "$profile" = server ]; then
    echo 'Keep SSH or serial access. No desktop, ROCm, HIP or /dev/kfd is installed.'
else
    echo 'Keep the existing desktop. Log out and back in after a successful setup.'
fi
if [ -z "$mode" ] || [ "$mode" = --dry-run ]; then
    echo 'Dry run. No guest checks or changes. Run with --apply as root in the guest.'
    exit 0
fi

export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
unset NVFWD_ROOT BASH_ENV
[ "$(id -u)" = 0 ] || fail 'Run as root inside the guest.'
[ ! -d /etc/pve ] && [ ! -e /usr/bin/pveversion ] || fail 'Refusing to run on Proxmox VE.'
[ "$(uname -m)" = x86_64 ] && [ -d /run/systemd/system ] && [ ! -e /run/ostree-booted ] ||
    fail 'Requires a mutable x86_64 guest running systemd.'
[ -x /bin/bash ] && [ -r /etc/os-release ] || fail 'The guest needs Bash and /etc/os-release.'
command -v flock >/dev/null && command -v modprobe >/dev/null || fail 'Install util-linux and kmod in the guest.'
[ -w /usr ] && [ -w /etc ] || fail 'Setup needs writable /usr and /etc in the guest.'
[ ! -e /usr/lib/nvfwd ] || [ -f /etc/systemd/system/nvfwd-amd.service ] ||
    fail 'Refusing to replace an unknown or non-AMD /usr/lib/nvfwd installation.'

setup=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)/setup
for file in setup-own.sh common.sh distro.sh own-desktop.sh amd/setup-amd.sh amd/amd-common.sh \
    amd/amd-up.sh amd/mesa-build.sh amd/mesa-service.sh amd/mesa-hook.sh \
    "files/amd-packages-$family.txt" "files/hooks/$hook" files/logind-nvfwd.conf files/powerdevilrc \
    units/nvfwd-amd.service units/nvfwd-mesa-build.service; do
    [ -s "$setup/$file" ] || fail "Missing setup/$file. Supply guest/linux/setup/guest/ as setup/."
done
/bin/bash -ec '
    . "$1/distro.sh"
    [ "$(os_value /etc/os-release ID)" = "$2" ] &&
        [ "$(distro_family /etc/os-release)" = "$3" ] &&
        command -v "$(package_manager "$3")" >/dev/null
' guest "$setup" "$distro" "$family" || fail "Expected $distro with its native package manager."
if [ "$family" = fedora ]; then
    command -v dnf5 >/dev/null || fail 'Fedora setup needs dnf5 for the Mesa update hook.'
fi

# A virtio render node alone also exists on non-native boots.
virtio=no
for node in /sys/class/drm/renderD[0-9]*; do
    [ -c "/dev/dri/${node##*/}" ] || continue
    driver=$(readlink "$node/device/driver" 2>/dev/null || true)
    case $driver in */virtio_gpu) virtio=yes ;; esac
done
[ "$virtio" = yes ] || fail 'No virtio_gpu render node. Check the guest kernel and VM display.'
fw=/sys/firmware/qemu_fw_cfg/by_name/opt/guesthouse
[ -r "$fw/amd-mode/raw" ] || modprobe qemu_fw_cfg || fail 'Cannot load qemu_fw_cfg.'
[ -r "$fw/amd-mode/raw" ] && [ "$(tr -d '\000' <"$fw/amd-mode/raw")" = native ] ||
    fail 'Boot the guest with opt/guesthouse/amd-mode set to native.'
[ ! -e "$fw/gpu-maker/raw" ] || [ "$(tr -d '\000' <"$fw/gpu-maker/raw")" = amd ] ||
    fail 'Only AMD native context is supported.'

# Type=oneshot stays "activating" throughout the build. A fresh guest
# has no unit yet.
check_build_idle() {
    [ -e /etc/systemd/system/nvfwd-mesa-build.service ] || return 0
    case $(systemctl show -p ActiveState --value nvfwd-mesa-build.service) in
        inactive|failed) ;;
        *) fail 'Cannot confirm that the Mesa build service is idle.' ;;
    esac
}

exec 9>/run/guesthouse-pve-guest.lock
flock -n 9 || fail 'Guest setup is already running.'
# Internal staging step for the QEMU Guest Agent. The service takes the
# same lock and repeats these checks before making any package changes.
if [ "$mode" = --preflight ]; then
    check_build_idle
    exit 0
fi
image=$(mktemp -d /run/guesthouse-pve-guest.XXXXXXXX)
guard=
cleanup() {
    rm -rf "$image"
    if [ -n "$guard" ]; then
        rm -f "$guard"
        systemctl daemon-reload
    fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
printf 'gpu=amd\n' >"$image/manifest"
cp -R "$setup" "$image/setup"
chmod 755 "$image"/setup/amd/amd-up.sh "$image"/setup/amd/mesa-*.sh
# shellcheck disable=SC2086 # one hard-coded package per word
printf '%s\n' $packages >>"$image/setup/files/amd-packages-$family.txt"

# APT runs the Mesa hook even for build dependencies. Block a second
# build before checking whether one is in progress.
dropins=/run/systemd/system/nvfwd-mesa-build.service.d
mkdir -p "$dropins"
guard=$(mktemp "$dropins/guesthouse-pve-XXXXXXXX.conf")
printf '[Unit]\nConditionPathExists=!%s\n' "$guard" >"$guard"
systemctl daemon-reload
check_build_idle
/bin/bash "$image/setup/setup-own.sh" ||
    fail 'Setup failed. Check /var/log/nvfwd/mesa-build.log and guest packages. Proxmox will not switch to Venus.'
echo 'Guesthouse verified radeonsi and RADV. Check access to /dev/dri/renderD* as the intended guest user.'
