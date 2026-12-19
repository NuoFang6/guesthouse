#!/bin/bash
# Tests the hookscript's check of Proxmox's QEMU, packaging/proxmox/hookscript.sh's check_qemu, against a
# stand-in QEMU and dpkg-query, with no root and no Proxmox, and the snippet that runs the package's hookscript. The script is read in without the part at its end
# that runs a phase, and the tests set QEMU and PATH after that.
#
# Usage: tests/proxmox/hookscript.sh [TEST...]. SHELL_UNDER_TEST names the shell, sh if not, as Proxmox's sh is dash.
set -u

HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
REPO=$(CDPATH='' cd -- "$HERE/../.." && pwd)
SCRIPT=$REPO/packaging/proxmox/hookscript.sh
SHELL_UNDER_TEST=${SHELL_UNDER_TEST:-sh}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

passed=0
failed=0

# The functions only.
sed '/^case \$phase in$/,$d' "$SCRIPT" >"$T/functions.sh"
grep -q '^check_qemu()' "$T/functions.sh" || {
    echo "hookscript.sh has no check_qemu, or its phases moved." >&2
    exit 1
}

# args: as setup-vm.sh writes it for VM 101 in slot 1 of the user with uid 1000, and a word of the user's own.
ARGS='-device vmbus-bridge,mmio-base=0x10000000000,mmio-size=0x1000000000 -device hv-timesync -chardev socket,id=gpg,path=/run/user/1000/guesthouse/run-1/global.sock,reconnect-ms=500 -object memory-backend-file,id=gpio,size=64G,mem-path=/dev/shm/gpupv-window.101,share=on -device gpupv-global,chardev=gpg,instanceid=711dad3a-73ce-468b-90a9-ede6906841b2,iomem=gpio,iomem-base=0x10000000000,owner=1000 -chardev socket,id=gpv,path=/run/user/1000/guesthouse/run-1/vgpu.sock,reconnect-ms=500 -device gpupv-vgpu,chardev=gpv,instanceid=7a1e2f30-4c55-4d6e-9f10-0123456789ab,owner=1000 -object memory-backend-file,id=ram0,size=8G,mem-path=/dev/shm/gpupv-ram.101,share=on -machine memory-backend=ram0 -device gpupv-render,channel=7a1e2f30-4c55-4d6e-9f10-0123456789ab,hostcaps=1,vendor-id=0x1002,device-id=0x15bf,bus=pcie.0,addr=0x6 -device e1000e,netdev=n0,mac=52:54:00:12:34:56,bus=pcie.0,addr=0x7'

# A QEMU with the devices of today's build, which answers -device help from $Q/devices and -device NAME,help
# from $Q/NAME. Each test changes what it's about.
make_qemu() {
    Q=$T/qemu
    rm -rf "$Q"
    mkdir -p "$Q/bin"
    printf '%s\n' 'Network devices:' 'name "e1000e", bus PCI, desc "Intel 82574L GbE Controller"' '' 'Uncategorized devices:' \
        'name "gpupv-global", bus vmbus' 'name "gpupv-render", bus PCI, desc "GPU-PV virtual render device"' \
        'name "gpupv-vgpu", bus vmbus' 'name "hv-balloon", bus vmbus' 'name "hv-timesync", bus vmbus' \
        'name "vmbus-bridge", bus System' >"$Q/devices"
    printf '%s\n' 'vmbus-bridge options:' '  irq=<uint8>            -  (default: 7)' \
        '  mmio-base=<uint64>     -  (default: 0)' '  mmio-size=<uint64>     -  (default: 0)' >"$Q/vmbus-bridge"
    for name in gpupv-global gpupv-vgpu; do
        printf '%s\n' "$name options:" '  chardev=<str>          - ID of a chardev to use as a backend' \
            '  instanceid=<str>       - UUID (aka GUID) or "auto" for random value (default) (default: auto)' \
            '  iomem-base=<uint64>    -  (default: 0)' '  iomem=<link<memory-backend>>' \
            '  owner=<uint32>         -  (default: 4294967295)' >"$Q/$name"
    done
    printf '%s\n' 'gpupv-render options:' '  acpi-index=<uint32>    -  (default: 0)' \
        '  addr=<str>             - Slot and optional function number, example: 06.0 or 06 (default: -1)' \
        '  channel=<str>          - UUID (aka GUID) or "auto" for random value (default)' \
        '  device-id=<uint16>     -  (default: 142)' '  hostcaps=<uint32>      -  (default: 0)' \
        '  vendor-id=<uint16>     -  (default: 5140)' >"$Q/gpupv-render"
    # As QEMU does, it ends with 0 for a device it doesn't know.
    cat >"$Q/bin/kvm" <<EOF
#!/bin/sh
[ "\$1" = -device ] || exit 1
case \$2 in
    help) cat "$Q/devices" ;;
    *,help)
        name=\${2%,help}
        if [ -f "$Q/\$name" ]; then cat "$Q/\$name"; else echo "kvm: -device \$name,help: Device '\$name' not found" >&2; fi
        ;;
esac
exit 0
EOF
    printf '#!/bin/sh\nprintf %%s "$(cat "%s/version")"\n' "$Q" >"$Q/bin/dpkg-query"
    echo 11.1.3-4+gpupv2 >"$Q/version"
    chmod +x "$Q/bin/kvm" "$Q/bin/dpkg-query"
}

fail() {
    printf '  FAILED: %s\n' "$*"
    test_failed=yes
}

said() {
    grep -qF -- "$1" "$T/out" || fail "it didn't say: $1"
}

said_nothing() {
    [ ! -s "$T/out" ] || fail "it said something"
}

exit_was() {
    [ "$status" -eq "$1" ] || fail "exit $status, not $1"
}

# Runs check_qemu for VM 101 in pre-start with args: ARGS, or the given one, in a shell of its own.
check_with() {
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        vmid=101 phase=pre-start QEMU=$2/bin/kvm PATH=$2/bin:$PATH args=$3
        check_qemu
    ' sh "$T/functions.sh" "$Q" "${1:-$ARGS}" >"$T/out" 2>&1 || status=$?
}

# --- The tests ---

test_todays_build_starts() {
    check_with
    exit_was 0
    said_nothing
}

test_proxmoxs_own_qemu_is_refused() {
    grep -v -e gpupv -e hv-timesync "$Q/devices" >"$Q/devices.new" && mv "$Q/devices.new" "$Q/devices"
    printf '%s\n' 'vmbus-bridge options:' '  irq=<uint8>            -  (default: 7)' >"$Q/vmbus-bridge"
    echo 11.1.3-4 >"$Q/version"
    check_with
    exit_was 1
    said "guesthouse hookscript, VM 101, pre-start: pve-qemu-kvm 11.1.3-4 has no gpupv-global device, so it's Proxmox's own QEMU, or another without GPU-PV. Install the build with the GPU-PV devices from Guesthouse's repository"
}

test_a_build_without_owner_is_older_than_guesthouse() {
    for name in gpupv-global gpupv-vgpu; do
        grep -v owner "$Q/$name" >"$Q/$name.new" && mv "$Q/$name.new" "$Q/$name"
    done
    echo 11.1.3-4+gpupv1 >"$Q/version"
    check_with
    exit_was 1
    said "pre-start: pve-qemu-kvm 11.1.3-4+gpupv1 doesn't know owner= on gpupv-global, owner= on gpupv-vgpu, which setup-vm.sh put in args:. The build is older than the Guesthouse that set the VM up."
    said "apt update, then apt full-upgrade"
}

test_a_build_without_a_device_other_than_the_channel_is_older() {
    grep -v gpupv-render "$Q/devices" >"$Q/devices.new" && mv "$Q/devices.new" "$Q/devices"
    check_with
    exit_was 1
    said "pve-qemu-kvm 11.1.3-4+gpupv2 doesn't know the gpupv-render device, which setup-vm.sh put in args:."
}

test_bus_and_a_device_that_isnt_the_gpus_are_no_matter() {
    grep -v e1000e "$Q/devices" >"$Q/devices.new" && mv "$Q/devices.new" "$Q/devices"
    check_with
    exit_was 0
    said_nothing
}

test_a_qemu_that_isnt_there_is_only_a_warning() {
    rm "$Q/bin/kvm"
    check_with
    exit_was 0
    said "/bin/kvm -device help listed no devices, so the GPU devices weren't checked."
}

test_an_empty_device_list_is_only_a_warning() {
    : >"$Q/devices"
    check_with
    exit_was 0
    said "listed no devices, so the GPU devices weren't checked."
}

test_an_empty_property_list_is_only_a_warning() {
    : >"$Q/gpupv-global"
    check_with
    exit_was 0
    said "-device gpupv-global,help listed no properties, so those of gpupv-global weren't checked."
}

test_without_dpkg_query_it_still_says_what_is_missing() {
    rm "$Q/bin/dpkg-query"
    grep -v -e gpupv -e hv-timesync "$Q/devices" >"$Q/devices.new" && mv "$Q/devices.new" "$Q/devices"
    check_with
    exit_was 1
    said "pve-qemu-kvm of no known version has no gpupv-global device"
}

test_pre_start_checks_qemu_before_the_daemon_starts() {
    sed -n '/^start_daemon()/,/^}/p' "$T/functions.sh" >"$T/start_daemon"
    [ "$(grep -n -e '^    check_qemu$' -e 'systemd-run' "$T/start_daemon" | head -n 1 | cut -d: -f2)" = '    check_qemu' ] ||
        fail "start_daemon doesn't run check_qemu before systemd-run"
    : >"$T/out"
}

# The snippet setup-vm.sh from the package puts in the storage, with the package's hookscript at a path of the
# test's: it runs that one with Proxmox's words, and without it stops the start alone, and says why.
SNIPPET=$REPO/packaging/proxmox/hookscript-snippet.sh

snippet_with() {
    status=0
    "$SHELL_UNDER_TEST" "$T/snippet" "$@" >"$T/out" 2>&1 || status=$?
}

make_snippet() {
    mkdir -p "$T/package"
    sed "s|^hook=/usr/share/guesthouse-pve/hookscript.sh$|hook=$T/package/hookscript.sh|" "$SNIPPET" >"$T/snippet"
    grep -qxF "hook=$T/package/hookscript.sh" "$T/snippet" || fail "the snippet names no hookscript of the package's"
    printf '#!/bin/sh\necho "the package'"'"'s hookscript: $*"\nexit 3\n' >"$T/package/hookscript.sh"
    chmod +x "$T/package/hookscript.sh"
}

test_the_snippet_runs_the_packages_hookscript() {
    make_snippet
    for phase in pre-start post-start pre-stop post-stop; do
        snippet_with 101 "$phase"
        exit_was 3
        said "the package's hookscript: 101 $phase"
    done
}

test_the_snippet_without_the_package_stops_only_the_start() {
    make_snippet
    rm "$T/package/hookscript.sh"
    snippet_with 101 pre-start
    exit_was 1
    said "guesthouse hookscript, VM 101, pre-start: there's no $T/package/hookscript.sh, so the package guesthouse-pve isn't installed here"
    for phase in post-start pre-stop; do
        snippet_with 101 "$phase"
        exit_was 0
        said_nothing
    done
}

# A VM that ran while the package went: post-stop stops its daemon's unit and takes its memory files away.
test_the_snippet_without_the_package_cleans_up_after_a_stop() {
    make_snippet
    rm "$T/package/hookscript.sh"
    mkdir -p "$T/bin"
    printf '#!/bin/sh\necho "systemctl $*" >>"%s/systemctl"\n' "$T" >"$T/bin/systemctl"
    chmod +x "$T/bin/systemctl"
    vmid=9$$
    : >"/dev/shm/gpupv-ram.$vmid" && : >"/dev/shm/gpupv-window.$vmid" || { fail "/dev/shm can't be written here"; return; }
    status=0
    PATH="$T/bin:$PATH" "$SHELL_UNDER_TEST" "$T/snippet" "$vmid" post-stop >"$T/out" 2>&1 || status=$?
    exit_was 0
    said "Its daemon's unit, guesthouse-daemon-$vmid, is stopped, and its memory files in /dev/shm are gone."
    grep -qx "systemctl stop guesthouse-daemon-$vmid" "$T/systemctl" || fail "it didn't stop the unit"
    [ ! -e "/dev/shm/gpupv-ram.$vmid" ] && [ ! -e "/dev/shm/gpupv-window.$vmid" ] || fail "the memory files are left"
    rm -f "/dev/shm/gpupv-ram.$vmid" "/dev/shm/gpupv-window.$vmid"
    snippet_with "../$vmid" post-stop
    exit_was 0
    said_nothing
}

# Where the snippet looks is where the package puts the hookscript, and where setup-vm.sh knows it's from.
test_the_snippet_the_package_and_setup_vm_agree_on_the_folder() {
    : >"$T/out"
    grep -qx 'hook=/usr/share/guesthouse-pve/hookscript.sh' "$SNIPPET" || fail "the snippet doesn't run /usr/share/guesthouse-pve/hookscript.sh"
    grep -qx 'PACKAGE_SHARE=/usr/share/guesthouse-pve' "$REPO/packaging/proxmox/setup-vm.sh" || fail "setup-vm.sh's PACKAGE_SHARE isn't it"
    grep -qx 'PACKAGE_SHARE=/usr/share/guesthouse-pve' "$REPO/packaging/proxmox/guesthouse-pve.sh" || fail "guesthouse-pve.sh's PACKAGE_SHARE isn't it"
    grep -qx 'SHARE=/usr/share/guesthouse-pve' "$REPO/packaging/packages/build-guesthouse-pve.sh" || fail "the package's SHARE isn't it"
}

make_user_stand_ins() {
    mkdir -p "$Q/bin"
    cat >"$Q/bin/id" <<'EOF'
#!/bin/sh
case $1 in
    -u) [ "$2" = alice ] && echo 1000 || exit 1 ;;
    -g) [ "$2" = alice ] && echo 1000 || exit 1 ;;
esac
EOF
    cat >"$Q/bin/getent" <<'EOF'
#!/bin/sh
[ "$1" = passwd ] && [ "$2" = alice ] && echo "alice:x:1000:1000::/home/alice:/bin/bash"
EOF
    chmod +x "$Q/bin/id" "$Q/bin/getent"
}

test_load_resolves_symlinked_hookscript_for_memfd_helper() {
    make_user_stand_ins
    mkdir -p "$Q/real" "$Q/link"
    cp "$T/functions.sh" "$Q/real/hookscript.sh"
    printf '#!/bin/sh\nexit 0\n' >"$Q/real/guesthouse-pve-memfd.py"
    chmod +x "$Q/real/guesthouse-pve-memfd.py"
    ln -s "$Q/real/hookscript.sh" "$Q/link/guesthouse.sh"
    printf 'user=alice\nslot=1\nram=8G\nmemory_mode=memfd\n' >"$Q/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        vmid=101 phase=pre-start conf=$2/101.conf PATH=$2/bin:$PATH
        load
        printf "memfd_helper=%s\n" "$memfd_helper"
    ' "$Q/link/guesthouse.sh" "$Q/link/guesthouse.sh" "$Q" >"$T/out" 2>&1 || status=$?
    exit_was 0
    said "memfd_helper=$Q/real/guesthouse-pve-memfd.py"
}

test_hookscript_rejects_unknown_memory_mode() {
    printf 'user=root\nslot=1\nram=8G\nmemory_mode=bogus\n' >"$Q/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        vmid=101 phase=pre-start conf=$2
        load
    ' sh "$T/functions.sh" "$Q/101.conf" >"$T/out" 2>&1 || status=$?
    exit_was 1
    said "memory_mode is shm or memfd, not bogus."
}

test_memfd_mode_omits_file_envs_and_uses_helper() {
    mkdir -p "$Q/bin" "$Q/run"
    printf '#!/bin/sh\nexit 0\n' >"$Q/daemon"
    printf '#!/bin/sh\nexit 0\n' >"$Q/memfd-helper"
    chmod +x "$Q/daemon" "$Q/memfd-helper"
    cat >"$Q/bin/systemd-run" <<'EOF'
#!/bin/sh
printf '%s\n' "$@" >"$Q_DIR/systemd-run-args"
exit 1
EOF
    cat >"$Q/bin/mountpoint" <<'EOF'
#!/bin/sh
exit 0
EOF
    cat >"$Q/bin/runuser" <<'EOF'
#!/bin/sh
exit 0
EOF
    chmod +x "$Q/bin/systemd-run" "$Q/bin/mountpoint" "$Q/bin/runuser"
    status=0
    Q_DIR=$Q "$SHELL_UNDER_TEST" -c '
        . "$1"
        PATH=$2/bin:$PATH
        vmid=101 phase=pre-start user=alice uid=1000 gid=1000 home=/home/alice
        base=/run/user/1000/guesthouse run=$2/run slot=1 ram=8G gib=8 unit=guesthouse-daemon-101
        daemon=$2/daemon memory_mode=memfd memfd_helper=$2/memfd-helper
        link_dir=$2/links ram_file=$2/links/ram window_file=$2/links/window
        daemon_env="GUESTHOUSE_AMD_CARD=0000:c4:00.0"
        check_config() { :; }
        check_qemu() { :; }
        check_slot() { :; }
        clean_up() { :; }
        check_room() { :; }
        start_daemon
    ' sh "$T/functions.sh" "$Q" >"$T/out" 2>&1 || status=$?
    exit_was 1
    [ -s "$Q/systemd-run-args" ] || fail "systemd-run wasn't called"
    ! grep -q '^--uid=' "$Q/systemd-run-args" || fail "memfd root-holder mode must not pass --uid to systemd-run"
    ! grep -q '^--gid=' "$Q/systemd-run-args" || fail "memfd root-holder mode must not pass --gid to systemd-run"
    ! grep -qx '/bin/sh' "$Q/systemd-run-args" || fail "memfd root-holder mode should invoke helper directly without /bin/sh"
    local joined
    joined=$(tr '\n' ' ' <"$Q/systemd-run-args")
    case " $joined " in
        *" -- $Q/memfd-helper --user alice --link-dir $Q/links --log-file $Q/run/daemon.out 1 8 $Q/daemon /run/user/1000/guesthouse "*) ;;
        *) fail "systemd-run did not invoke root-holder memfd helper as expected: $joined" ;;
    esac
    ! grep -q 'GUESTHOUSE_RAM_FILE=' "$Q/systemd-run-args" || fail "memfd mode passed GUESTHOUSE_RAM_FILE"
    ! grep -q 'GUESTHOUSE_WINDOW_FILE=' "$Q/systemd-run-args" || fail "memfd mode passed GUESTHOUSE_WINDOW_FILE"
    local card_line slot_line
    card_line=$(grep -nx -- '--setenv=GUESTHOUSE_AMD_CARD=0000:c4:00.0' "$Q/systemd-run-args" | cut -d: -f1)
    slot_line=$(grep -nx -- '--setenv=GUESTHOUSE_SLOT=1' "$Q/systemd-run-args" | cut -d: -f1)
    [ -n "$card_line" ] && [ -n "$slot_line" ] && [ "$card_line" -lt "$slot_line" ] ||
        fail "daemon_env did not precede hookscript's own GUESTHOUSE_SLOT in memfd mode"
}

test_memfd_clean_up_removes_links_and_dir() {
    mkdir -p "$Q/bin" "$Q/links/101" "$Q/run"
    ln -s /proc/self/fd/13 "$Q/links/101/ram"
    ln -s /proc/self/fd/12 "$Q/links/101/window"
    printf '#!/bin/sh\nexit 0\n' >"$Q/bin/systemctl"
    printf '#!/bin/sh\nexit 0\n' >"$Q/bin/runuser"
    chmod +x "$Q/bin/systemctl" "$Q/bin/runuser"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        PATH=$2/bin:$PATH
        vmid=101 phase=post-stop user=alice unit=guesthouse-daemon-101 run=$2/run
        memory_mode=memfd link_dir=$2/links/101
        ram_file=$2/links/101/ram window_file=$2/links/101/window
        clean_up
    ' sh "$T/functions.sh" "$Q" >"$T/out" 2>&1 || status=$?
    exit_was 0
    [ ! -e "$Q/links/101/ram" ] && [ ! -e "$Q/links/101/window" ] && [ ! -e "$Q/links/101" ] ||
        fail "clean_up left memfd link directory behind"
}

test_load_accepts_machine_and_valid_extra_daemon_env() {
    make_user_stand_ins
    printf 'user=alice\nslot=2\nram=8G\nmachine=win11\ndaemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0\nextra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1' \
        >"$Q/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        vmid=101 phase=pre-start conf=$2/101.conf PATH=$2/bin:$PATH
        load
        printf "user=%s slot=%s ram=%s daemon_env=%s extra_daemon_env=%s\n" \
            "$user" "$slot" "$ram" "$daemon_env" "$extra_daemon_env"
    ' sh "$T/functions.sh" "$Q" >"$T/out" 2>&1 || status=$?
    exit_was 0
    said "user=alice slot=2 ram=8G daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0 extra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1"
}

test_load_refuses_invalid_extra_daemon_env() {
    make_user_stand_ins
    for bad in 'PATH=/tmp' 'GUESTHOUSE_VRAM="4G"' 'GUESTHOUSE_VRAM=4G;id' 'GUESTHOUSE_A=$(id)' 'GUESTHOUSE_=1'; do
        printf 'user=alice\nslot=1\nram=8G\nextra_daemon_env=%s\n' "$bad" >"$Q/101.conf"
        status=0
        "$SHELL_UNDER_TEST" -c '
            . "$1"
            vmid=101 phase=pre-start conf=$2/101.conf PATH=$2/bin:$PATH
            load
        ' sh "$T/functions.sh" "$Q" >"$T/out" 2>&1 || status=$?
        exit_was 1
        said "extra_daemon_env has"
    done
}

test_start_daemon_passes_extra_daemon_env_after_daemon_env() {
    make_user_stand_ins
    mkdir -p "$Q/run" "$Q/base"
    printf '#!/bin/sh\nexit 0\n' >"$Q/fake-daemon"
    printf '#!/bin/sh\nexit 0\n' >"$Q/bin/mountpoint"
    printf '#!/bin/sh\nshift 3\nexec "$@"\n' >"$Q/bin/runuser"
    cat >"$Q/bin/systemd-run" <<EOF
#!/bin/sh
printf '%s\n' "\$@" >"$Q/systemd-run-args"
exit 1
EOF
    chmod +x "$Q/fake-daemon" "$Q/bin/mountpoint" "$Q/bin/runuser" "$Q/bin/systemd-run"
    printf 'user=alice\nslot=1\nram=8G\nmachine=win11\ndaemon_env=GUESTHOUSE_VRAM=8G GUESTHOUSE_AMD_CARD=0000:c4:00.0\nextra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1\n' \
        >"$Q/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        vmid=101 phase=pre-start conf=$2/101.conf PATH=$2/bin:$PATH
        load
        daemon=$2/fake-daemon
        base=$2/base
        run=$2/run
        check_config() { :; }
        check_qemu() { :; }
        check_slot() { :; }
        clean_up() { :; }
        check_room() { :; }
        start_daemon
    ' sh "$T/functions.sh" "$Q" >"$T/out" 2>&1 || status=$?
    exit_was 1
    [ -s "$Q/systemd-run-args" ] || fail "systemd-run wasn't called"
    vram_default=$(grep -nx -- '--setenv=GUESTHOUSE_VRAM=8G' "$Q/systemd-run-args" | cut -d: -f1)
    vram_override=$(grep -nx -- '--setenv=GUESTHOUSE_VRAM=4G' "$Q/systemd-run-args" | cut -d: -f1)
    card_default=$(grep -nx -- '--setenv=GUESTHOUSE_AMD_CARD=0000:c4:00.0' "$Q/systemd-run-args" | cut -d: -f1)
    video_extra=$(grep -nx -- '--setenv=GUESTHOUSE_AMD_VIDEO=1' "$Q/systemd-run-args" | cut -d: -f1)
    slot_own=$(grep -nx -- '--setenv=GUESTHOUSE_SLOT=1' "$Q/systemd-run-args" | cut -d: -f1)
    [ -n "$vram_default" ] && [ -n "$vram_override" ] && [ "$vram_default" -lt "$vram_override" ] ||
        fail "extra_daemon_env GUESTHOUSE_VRAM=4G did not follow daemon_env GUESTHOUSE_VRAM=8G"
    [ -n "$card_default" ] && [ -n "$video_extra" ] && [ "$card_default" -lt "$video_extra" ] ||
        fail "extra_daemon_env GUESTHOUSE_AMD_VIDEO=1 did not follow daemon_env"
    [ -n "$video_extra" ] && [ -n "$slot_own" ] && [ "$video_extra" -lt "$slot_own" ] ||
        fail "daemon_env/extra_daemon_env did not precede hookscript's own GUESTHOUSE_SLOT"
}

test_load_refuses_reserved_vars_in_daemon_env_and_extra_daemon_env() {
    make_user_stand_ins
    local key bad
    for key in extra_daemon_env daemon_env; do
        for bad in 'GUESTHOUSE_SLOT=0' 'GUESTHOUSE_RAM=16G' 'GUESTHOUSE_RAM_FILE=/tmp/x' \
            'GUESTHOUSE_WINDOW_FILE=/tmp/y' 'GUESTHOUSE_PVE_ROOT=/tmp/r' 'GUESTHOUSE_PVE_SETUP_VM=/tmp/s' \
            'GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096'; do
            printf 'user=alice\nslot=1\nram=8G\n%s=%s\n' "$key" "$bad" >"$Q/101.conf"
            status=0
            "$SHELL_UNDER_TEST" -c '
                . "$1"
                vmid=101 phase=pre-start conf=$2/101.conf PATH=$2/bin:$PATH
                load
            ' sh "$T/functions.sh" "$Q" >"$T/out" 2>&1 || status=$?
            exit_was 1
            said "$key cannot set reserved variable ${bad%%=*}."
        done
    done
}

# --- Running them ---

tests=("$@")
if [ ${#tests[@]} -eq 0 ]; then
    mapfile -t tests < <(declare -F | awk '{ print $3 }' | grep '^test_')
fi
for test in "${tests[@]}"; do
    make_qemu
    test_failed=''
    printf '%s\n' "$test"
    "$test"
    if [ -n "$test_failed" ]; then
        failed=$((failed + 1))
        sed 's/^/    | /' "$T/out"
    else
        passed=$((passed + 1))
    fi
done
printf '\n%s passed, %s failed\n' "$passed" "$failed"
[ "$failed" -eq 0 ]
