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
# dxgkrnl makes its device wherever the bus is, whether a card is given or not.
printf '#!/bin/sh\necho "$1" >> "$LOADED"\n[ ! -d "$GH_ROOT/sys/bus/vmbus" ] || : > "$GH_ROOT/dev/dxg"\n' > "$root/bin/modprobe"
for name in udevadm ldconfig; do printf '#!/bin/sh\n' > "$root/bin/$name"; done
chmod +x "$root/bin/"*
PATH=$root/bin:$PATH

check() { # WHAT VIRT VENDOR DEVICES EXPECTED, with the bus's devices: none if there is no bus
    rm -f "$root/dev/dxg" "$LOADED"
    rm -rf "$root/sys/bus"
    echo "$3" > "$root/sys/class/dmi/id/sys_vendor"
    case $4 in *clock*) device clock 9527e630-d0ae-497b-adce-e80ab0175caf ;; esac
    case $4 in *card*) device card 6e382d18-3336-4f4b-acc4-2b7703d4df4a ;; esac
    [ "$4" != none ] || [ "$2" = none ] || : > "$root/dev/dxg" # one left by whatever: it doesn't count
    VIRT=$2 sh "$drive/guest-mode.sh" > /dev/null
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
device() { # NAME CLASS, as the kernel writes it
    mkdir -p "$root/sys/bus/vmbus/devices/$1"
    echo "{$2}" > "$root/sys/bus/vmbus/devices/$1/class_id"
}
on="on, our Mesa, ghkms"
check "on Hyper-V" microsoft "Microsoft Corporation" "clock card" "$on"
check "on Guesthouse's own VMM" microsoft Guesthouse clock off
check "on Hyper-V without a card" microsoft "Microsoft Corporation" clock "$on"
check "on the bare machine" none "ASUS" none off
check "on Guesthouse's own VMM with GPU-PV" microsoft Guesthouse "clock card" "$on"
check "on the own VMM again" microsoft Guesthouse clock off
check "on the own VMM without the bus" microsoft Guesthouse none off
grep -qx "ConditionPathExists=/etc/environment.d/90-guesthouse.conf" "$drive/guesthouse-drive-presenter.service" || {
    echo "FAIL the presenter's unit doesn't ask whether guest mode is on"
    failed=1
}
exit "$failed"
