#!/bin/sh
# Guest mode of a system that also starts from its own drive (windows/host/guest/linux/drive/guest-mode.sh):
# when it points the desktop at ghkms and when it takes that away again. Everything happens under a folder of
# its own (GH_ROOT), and the system's commands are stand-ins. Run with sh (dash) and bash.
set -eu
drive=$(cd "$(dirname "$0")/../../windows/host/guest/linux/drive" && pwd)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export GH_ROOT="$root" LOADED="$root/loaded"
failed=0
mkdir -p "$root/bin" "$root/dev" "$root/sys/class/dmi/id" "$root/etc/ld.so.conf.d" "$root/opt/ghkms-mesa/lib"
printf '#!/bin/sh\necho "$VIRT"\n' > "$root/bin/systemd-detect-virt"
printf '#!/bin/sh\necho "$1" >> "$LOADED"\n[ "$GPU_PV" = no ] || : > "$GH_ROOT/dev/dxg"\n' > "$root/bin/modprobe"
for name in udevadm ldconfig; do printf '#!/bin/sh\n' > "$root/bin/$name"; done
chmod +x "$root/bin/"*
PATH=$root/bin:$PATH

check() { # WHAT VIRT VENDOR GPU_PV EXPECTED
    rm -f "$root/dev/dxg" "$LOADED"
    echo "$3" > "$root/sys/class/dmi/id/sys_vendor"
    VIRT=$2 GPU_PV=$4 sh "$drive/guest-mode.sh" > /dev/null
    # The presenter's unit asks for this file.
    if [ -e "$root/etc/environment.d/90-guesthouse.conf" ]; then got=on; else got=off; fi
    if [ -e "$root/etc/ld.so.conf.d/00-ghkms-mesa.conf" ]; then got="$got, our Mesa"; fi
    if grep -qsx ghkms "$LOADED"; then got="$got, ghkms"; fi
    if [ "$got" = "$5" ]; then
        echo "ok $1"
    else
        echo "FAIL $1: expected $5, got $got"
        failed=1
    fi
}
on="on, our Mesa, ghkms"
check "on Hyper-V" microsoft "Microsoft Corporation" yes "$on"
check "on Guesthouse's own VMM" microsoft Guesthouse no off
check "on Hyper-V without a card" microsoft "Microsoft Corporation" no "$on"
check "on the bare machine" none "ASUS" no off
check "on Guesthouse's own VMM with GPU-PV" microsoft Guesthouse yes "$on"
check "on the own VMM again" microsoft Guesthouse no off
grep -qx "ConditionPathExists=/etc/environment.d/90-guesthouse.conf" "$drive/guesthouse-drive-presenter.service" || {
    echo "FAIL the presenter's unit doesn't ask whether guest mode is on"
    failed=1
}
exit "$failed"
