#!/bin/sh
# Guesthouse, on a system that also starts as a guest from its own drive: at every boot, before the
# display manager, turns GPU-PV's guest half on when it runs under Hyper-V, and off when it doesn't,
# so the system on the bare machine is as it was. On: dxgkrnl and ghkms loaded, Guesthouse's Mesa
# and the host's GPU libraries first in the loader's cache, Dozen as a Vulkan driver, and every
# compositor pointed at ghkms. Off: each of those files is taken away again. Put in by
# drive-setup.sh as /usr/local/lib/guesthouse/guest-mode.sh, run by guesthouse-guest-mode.service.
# GH_ROOT puts every path under a folder, for the tests (tests/windows/guest-mode.sh).
root=${GH_ROOT:-}
mesa=$root/etc/ld.so.conf.d/00-ghkms-mesa.conf
wsl=$root/etc/ld.so.conf.d/ld.wsl.conf
env=$root/etc/environment.d/90-guesthouse.conf
vulkan=$root/etc/vulkan/icd.d/guesthouse-dzn.json
say() {
    printf 'guesthouse: guest mode: %s\n' "$*"
    [ -w /dev/ttyS0 ] && printf 'guesthouse: guest mode: %s\n' "$*" > /dev/ttyS0
}

# Guesthouse's own VMM passes for Hyper-V too, and its name in the firmware's tables tells the two apart.
# Without GPU-PV there, nobody would show what is drawn on ghkms: the desktop stays on the firmware's display.
# /dev/dxg doesn't tell, as dxgkrnl makes it wherever Hyper-V's bus is. The bus lists the cards that are given.
has_gpu_pv() {
    [ "$(systemd-detect-virt --vm)" = microsoft ] || return 1
    grep -qsx Guesthouse "$root/sys/class/dmi/id/sys_vendor" || return 0
    # The bus may be a module that isn't loaded yet.
    modprobe hv_vmbus 2> /dev/null
    udevadm settle -t 10
    cat "$root/sys/bus/vmbus/devices/"*/class_id 2> /dev/null | grep -qi 6e382d18-3336-4f4b-acc4-2b7703d4df4a
}

if has_gpu_pv && [ -d "$root/opt/ghkms-mesa" ]; then
    # Debian's and Ubuntu's Mesa is in lib/x86_64-linux-gnu, Fedora's lib64, Arch's lib.
    # The first, in that order, that holds Mesa: ls sorts, and lib alone holds only the folder there.
    for libdir in lib/x86_64-linux-gnu lib64 lib; do
        [ -e "$root/opt/ghkms-mesa/$libdir/libgbm.so.1" ] && break
    done
    echo "/opt/ghkms-mesa/$libdir" > "$mesa"
    echo /usr/lib/wsl/lib > "$wsl"
    mkdir -p "$root/etc/environment.d" "$root/etc/vulkan/icd.d"
    # KWin, wlroots (Sway) and aquamarine (Hyprland) each take the display from their own variable;
    # mutter skips Hyper-V's own display by the udev tag in 70-guesthouse-ghkms.rules. KWin's
    # buffer age and direct scanout give trails on ghkms (seen on the owner's Arch).
    cat > "$env" << 'EOF'
KWIN_DRM_DEVICES=/dev/dri/ghkms
WLR_DRM_DEVICES=/dev/dri/ghkms
AQ_DRM_DEVICES=/dev/dri/ghkms
NODEVICE_SELECT=1
KWIN_USE_BUFFER_AGE=0
KWIN_DRM_NO_DIRECT_SCANOUT=1
EOF
    dzn=$root/opt/ghkms-mesa/share/vulkan/icd.d/dzn_icd.x86_64.json
    [ -f "$dzn" ] && cp "$dzn" "$vulkan"
    modprobe dxgkrnl || say "dxgkrnl didn't load"
    modprobe ghkms || say "ghkms didn't load"
    udevadm settle -t 10 || true
    [ -e "$root/dev/dxg" ] && say "dxg: present" || say "dxg: missing (no card given?)"
    [ -e "$root/dev/dri/ghkms" ] && say "ghkms: $(readlink -f "$root/dev/dri/ghkms")" || say "ghkms: no device"
else
    rm -f "$mesa" "$wsl" "$env" "$vulkan"
fi
ldconfig
