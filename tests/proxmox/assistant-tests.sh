#!/bin/bash
# Real controlling terminals, with script on stdin for the bootstrap and answers on the terminal.
# run.sh supplies a separate model host to each test. No host commands or network outside the fixtures.
# shellcheck disable=SC2154

terminal_run() {
    status=0
    TERM=dumb PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" ASSISTANT="$T/scripts/guesthouse-pve.sh" BOOTSTRAP="$SETUP" \
        SHELL_UNDER_TEST="$SHELL_UNDER_TEST" script -qec "$1" /dev/null <"$T/answers" >"$T/said" 2>&1 || status=$?
}

test_setup_bootstrap_selects_the_installed_command_at_a_terminal() {
    make_fresh_host
    # The package in the suite predates the assistant. Its help mentions setup only in prose.
    local SCRIPT="$T/installed"
    make_setup_stand_ins
    cat >"$SCRIPT" <<EOF_STUB
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) printf '    guesthouse-pve host\nSee guesthouse-pve setup for details.\n';;
    check) echo "older check"; exit 1 ;;
    *) exit 99 ;;
esac
EOF_STUB
    : >"$T/answers"
    terminal_run 'cat "$BOOTSTRAP" | "$SHELL_UNDER_TEST" -s -- --suite testing'
    exit_was 0
    [ "$(cat "$T/actions")" = $'help\ncheck' ] || fail "old package got $(cat "$T/actions")"
    said "older check"

    cat >"$SCRIPT" <<EOF_STUB
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) echo "       guesthouse-pve setup" ;;
    setup) IFS= read -r answer; echo "terminal answer: \$answer"; exit 2 ;;
    check) echo "installed check" ;;
esac
EOF_STUB
    printf 'cancel\n' >"$T/answers"
    : >"$T/actions"
    terminal_run 'cat "$BOOTSTRAP" | "$SHELL_UNDER_TEST" -s -- --suite testing'
    exit_was 2
    [ "$(cat "$T/actions")" = $'help\nsetup' ] || fail "new package got $(cat "$T/actions")"
    said "terminal answer: cancel"
    : >"$T/actions"
    terminal_run 'cat "$BOOTSTRAP" | "$SHELL_UNDER_TEST" -s -- --check-only'
    exit_was 0
    [ "$(cat "$T/actions")" = check ] || fail "--check-only got $(cat "$T/actions")"
    : >"$T/actions"
    run_setup
    exit_was 0
    [ "$(cat "$T/actions")" = check ] || fail "noninteractive bootstrap got $(cat "$T/actions")"
}

# The dialog and dispatch are the real ones. Records at the subcommand boundary model its side effects and
# say exactly which words it received, including spaces in paths. The subcommands have their own tests.
make_assistant() {
    mkdir -p "$R/run" "$T/scripts" "$R/media" "$R/etc/pve/lxc"
    cp "$REPO/packaging/proxmox/guesthouse-pve"{,-host,-check,-setup,-native}.sh "$T/scripts/"
    cat >>"$T/scripts/guesthouse-pve-host.sh" <<EOF_STUB
host() { echo "host \$*" >>"$T/parts"; }
EOF_STUB
    cp "$REPO/packaging/proxmox/guesthouse-pve-menu.sh" "$T/scripts/"
    cat >"$T/scripts/guesthouse-pve-qemu.sh" <<EOF_STUB
qemu_command() { echo "qemu \$*" >>"$T/parts"; }
EOF_STUB
    cat >"$T/scripts/guesthouse-pve-vm.sh" <<EOF_STUB
vm() {
    echo "vm \$*" >>"$T/parts"
    printf '%s\n' "\$@" >"$T/vm-args"
    shift
    name=\$1; shift
    while [ "\$#" -gt 1 ]; do
        case \$1 in --vmid) vmid=\$2;; --user) user=\$2;; --rdp-port) port=\$2;; esac
        shift 2
    done
    printf 'name: %s\n#Made by guesthouse-pve from the machine %s of %s.\nargs: -netdev user,hostfwd=tcp:127.0.0.1:%s-:3389\n' \
        "\$name" "\$name" "\$user" "\$port" >"$R/etc/pve/qemu-server/\$vmid.conf"
    [ ! -f "$T/vm-fails" ] || return 1
    echo "VM \$vmid. Remote Desktop 127.0.0.1:\$port"
}
EOF_STUB
    cat >"$T/bin/pvesm" <<'STUB'
#!/bin/sh
[ "$*" = "status --content images" ] || exit 1
printf 'Name Type Status Total Used Available %%\narchive dir inactive 400000000 0 400000000 0.00%%\n'
printf 'full lvmthin active 400000000 380000000 20000000 95.00%%\nssd zfspool active 400000000 40000000 360000000 10.00%%\n'
STUB
    printf '#!/bin/sh\necho 305\n' >"$T/bin/pvesh"
    printf '#!/bin/sh\nif [ "$1" = --print-architecture ]; then echo amd64; fi\n' >"$T/bin/dpkg"
    printf '#!/bin/sh\necho 8\n' >"$T/bin/getconf"
    printf '#!/bin/sh\necho "systemctl $*" >>"%s/parts"\n' "$T" >"$T/bin/systemctl"
    printf '#!/bin/sh\nexit 0\n' >"$T/bin/pct"
    printf '#!/bin/sh\necho "$2 VGA compatible controller: Example test display"\n' >"$T/bin/lspci"
    chmod +x "$T/bin"/*
    touch "$R/media/Windows 11.iso" "$R/media/driver.exe"
    : >"$T/parts"
}

assistant_answers() {
    # VM ID, name, Unix user, ISO, driver, cores, RAM, disk, then the choice whether to proceed.
    printf '%s\n' '' '' '' '/media/Windows 11.iso' "$1" '' '' '' "${2:-yes}"
}

run_assistant() {
    cp "$T/answers" "$T/windows-answers"
    if [ ! -f "$R/var/lib/guesthouse-pve/setup/plan" ]; then
        { printf '%s\n' windows 11; cat "$T/windows-answers"; } >"$T/answers"
    fi
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    mv "$T/windows-answers" "$T/answers"
}

test_assistant_cancel_and_foreign_vmid() {
    make_assistant
    assistant_answers /media/driver.exe no >"$T/answers"
    run_assistant
    exit_was 2
    [ ! -e "$R/var/lib/guesthouse-pve/setup/plan" ] && [ ! -s "$T/parts" ] || fail "cancelling made a plan or ran a part"
    touch "$R/etc/pve/lxc/305.conf"
    run_assistant
    exit_was 2
    said "container 305 owns that ID"
    [ ! -s "$T/parts" ] || fail "it ran a part despite an occupied VMID"
}

test_assistant_selects_nvidia_and_resumes_a_partial_vm() {
    make_assistant
    make_card 0000:01:00.0 0x10de 0x1234 nvidia
    make_card 0000:02:00.0 0x8086 0x5678 xe
    { echo '0000:01:00.0'; assistant_answers /media/driver.exe; } >"$T/answers"
    touch "$T/vm-fails"
    run_assistant
    exit_was 1
    said "0000:02:00.0 Intel 8086:5678 (experimental) - Example test display"
    grep -A1 -x -- --iso "$T/vm-args" | grep -qxF '/media/Windows 11.iso' || fail "split ISO path"
    grep -A1 -x -- --card "$T/vm-args" | grep -qx '0000:01:00.0' || fail "wrong GPU"
    grep -A1 -x -- --driver "$T/vm-args" | grep -qx '/media/driver.exe' || fail "missing driver"
    grep -A1 -x -- --storage "$T/vm-args" | grep -qx ssd || fail "wrong storage"
    rm "$T/vm-fails"
    printf 'yes\n' >"$T/answers"
    run_assistant
    exit_was 0
    [ "$(grep -c '^vm new windows-305 --vmid 305 ' "$T/parts")" = 2 ] || fail "resume changed VM identity"
    : >"$T/answers"
    run_assistant
    exit_was 0
    said "VM 305 (windows-305). Remote Desktop on this host: 127.0.0.1:3389."
    [ "$(wc -l <"$T/parts")" = 4 ] || fail "a finished run invoked another part: $(cat "$T/parts")"
}

test_assistant_pauses_for_landlock_and_limits_an_amd_download() {
    make_assistant
    echo 'lockdown,capability,apparmor' >"$R/sys/kernel/security/lsm"
    link='https://example.invalid/driver.exe?q=a&b=[2-3]'
    { assistant_answers "$link"; echo no; } >"$T/answers"
    run_assistant
    exit_was 2
    said "Paused until the host reboots"
    ! grep -Eq '^vm |systemctl reboot' "$T/parts" || fail "implicit reboot or VM creation"
    printf '%s\n' yes yes >"$T/answers"
    run_assistant
    exit_was 0
    grep -qx 'systemctl reboot' "$T/parts" || fail "explicit reboot wasn't passed on"
    echo 'lockdown,capability,landlock' >"$R/sys/kernel/security/lsm"
    printf 'yes\n' >"$T/answers"
    run_assistant
    exit_was 2
    said "apparmor was active"
    echo 'lockdown,capability,landlock,apparmor' >"$R/sys/kernel/security/lsm"
    cat >"$T/bin/curl" <<EOF_STUB
#!/bin/sh
printf '%s\n' "\$@" >"$T/curl-args"
while [ "\$1" != --output ]; do shift; done
printf 'driver bytes' >"\$2"
EOF_STUB
    run_assistant
    exit_was 0
    [ "$(tail -n2 "$T/curl-args")" = "$(printf '%s\n' -- "$link")" ] || fail "wrong URL or arguments"
    grep -qxF -- --globoff "$T/curl-args" && grep -qxF -- --proto-redir "$T/curl-args" || fail "unrestricted curl"
    grep -A1 -x -- --driver "$T/vm-args" | grep -qxF '/var/lib/guesthouse-pve/setup/amd-driver.exe' || fail "didn't pass the local file"
}

test_assistant_requires_consent_for_enterprise_sources() {
    make_assistant
    mkdir -p "$R/etc/apt/sources.list.d"
    printf 'Types: deb\nURIs: https://enterprise.proxmox.com/debian/pve\nSuites: trixie\nComponents: pve-enterprise\n' >"$R/etc/apt/sources.list.d/pve.sources"
    printf '#!/bin/sh\necho "status: inactive"\n' >"$T/bin/pvesubscription"
    chmod +x "$T/bin/pvesubscription"
    { assistant_answers /media/driver.exe; echo no; } >"$T/answers"
    run_assistant
    exit_was 2
    [ ! -s "$T/parts" ] || fail "a declined repository switch invoked host"
    printf 'yes\nyes\n' >"$T/answers"
    run_assistant
    exit_was 0
    grep -qxF 'host --user guesthouse --no-subscription' "$T/parts" || fail "host wasn't given the confirmed switch"
}

test_assistant_checks_driver_sources_and_resource_values() {
    make_assistant
    make_card 0000:01:00.0 0x8086 0x1234 i915
    { echo '0000:01:00.0'; assistant_answers https://example.invalid/driver.exe; } >"$T/answers"
    run_assistant
    exit_was 2
    said "only AMD's installer can be supplied as a link"
    # The size is terminal input to a privileged shell, never an arithmetic expression.
    { echo '0000:01:00.0'; printf '%s\n' '' '' '' '/media/Windows 11.iso' /media/driver.exe '1+3' '' '' yes; } >"$T/answers"
    run_assistant
    exit_was 2
    said "check the CPU, RAM and disk sizes"
    [ ! -s "$T/parts" ] || fail "bad input ran a part"
}

test_assistant_accepts_a_replacement_after_a_failed_download() {
    make_assistant
    cat >"$T/bin/curl" <<'STUB'
#!/bin/sh
while [ "$1" != --output ]; do shift; done
printf 'incomplete' >"$2"
exit 22
STUB
    { assistant_answers https://example.invalid/expired; echo /media/driver.exe; } >"$T/answers"
    run_assistant
    exit_was 0
    said "The download failed"
    grep -A1 -x -- --driver "$T/vm-args" | grep -qx '/media/driver.exe' || fail "didn't use the replacement"
    [ -f "$R/media/driver.exe" ] && [ ! -e "$R/var/lib/guesthouse-pve/setup/download.part" ] || fail "wrong download cleanup"
}

# Exercise the published entry point twice using the real packaged dispatch and every subcommand.
public_line_vm() {
    local maker=$1 pci=$2 installer="/srv/iso/$1.exe" name=${3:-windows-305} machine_id=${4:-windows-305}
    local pve_name=${5:-$name}
    make_setup_stand_ins
    make_vm_stand_ins
    if [ "$machine_id" = win11-test-2 ]; then
        mkdir -p "$machines/.duplicating/win11-test"
    fi
    case $maker in
        nvidia) make_card "$pci" 0x10de 0x2208 nvidia ;;
        intel) make_card "$pci" 0x8086 0xe20b xe ;;
    esac
    touch "$R$installer"
    mkdir -p "$R/run"
    printf '#!/bin/sh\necho 305\n' >"$T/bin/pvesh"
    chmod +x "$T/bin/pvesh"
    mv "$T/bin/pvesm" "$T/bin/pvesm-vm"
    cat >"$T/bin/pvesm" <<EOF_STUB
#!/bin/sh
if [ "\$*" = "status --content images" ]; then
    echo "Name Type Status Total Used Available %"
    echo "local-lvm lvmthin active 200000000 100000000 100000000 50.00%"
else
    exec "$T/bin/pvesm-vm" "\$@"
fi
EOF_STUB
    chmod +x "$T/bin/pvesm"
    local -x GUESTHOUSE_PVE_SETUP_VM="$T/bin/setup-vm.sh"
    {
        printf '%s\n' windows 11
        if [ "$maker" != amd ]; then printf '%s\n' "$pci"; fi
        printf '%s\n' '' "$name" alice /srv/iso/win.iso "$installer" '' '' '' yes yes yes yes
    } >"$T/answers"
    terminal_run 'cat "$BOOTSTRAP" | "$SHELL_UNDER_TEST" -s -- --suite testing'
    exit_was 0
    [ "$status" = 0 ] || return
    called "guesthouse-vm new $name --iso /srv/iso/win.iso --kind windows --amd-card $pci"
    case $maker in
        amd) called " --amd-driver $installer" ;;
        intel) called " --intel-driver $installer" ;;
        nvidia) called "guesthouse-vm setup --driver $installer --card $pci" ;;
    esac
    called "qm create 305 --name $pve_name"
    called "import-from=/home/alice/.local/share/guesthouse/machines/$machine_id/disk.qcow2"
    called "setup-vm.sh --user alice 305 $machine_id"
    called "qm start 305"
    said "Remote Desktop: 127.0.0.1:3389"
    : >"$T/answers"
    terminal_run 'cat "$BOOTSTRAP" | "$SHELL_UNDER_TEST" -s -- --suite testing'
    exit_was 0
    said "VM 305 ($pve_name). Remote Desktop on this host:"
    said "/machines/$machine_id/windows-password"
    [ "$(grep -c '^guesthouse-vm new' "$T/calls")" = 1 ] || fail "two Guesthouse machines"
    [ "$(grep -c '^qm create' "$T/calls")" = 1 ] || fail "two imports"
}

test_assistant_from_the_public_line_through_vm_new() {
    public_line_vm amd 0000:c4:00.0
}

test_assistant_from_the_public_line_with_nvidia_on_a_mixed_host() {
    public_line_vm nvidia 0000:07:00.0
}

test_assistant_from_the_public_line_with_intel_on_a_mixed_host() {
    public_line_vm intel 0000:04:00.0
}

test_assistant_uses_the_machine_id_for_a_mixed_case_name() {
    public_line_vm amd 0000:c4:00.0 Win11--Test win11-test
}

test_assistant_uses_the_suffixed_id_and_a_valid_proxmox_name() {
    public_line_vm amd 0000:c4:00.0 Win11-Test- win11-test-2 win11-test
}

test_assistant_routes_other_guests_without_a_windows_plan() {
    make_assistant
    cat >"$T/bin/python3" <<'STUB'
#!/bin/sh
echo "$*"
exit 2
STUB
    chmod +x "$T/bin/python3"
    printf '%s\n' linux server debian existing 302 >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    exit_was 2
    said "guesthouse-pve-linux.py --profile server --distro debian --vmid 302 --confirm"
    printf '%s\n' linux desktop ubuntu new 306 local:iso/ubuntu.iso 2 4 64 none >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    exit_was 2
    said "guesthouse-pve-create.py --vmid 306 --profile desktop --distro ubuntu --storage ssd --iso local:iso/ubuntu.iso"
    printf '%s\n' windows server inspect /media/server.iso >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    exit_was 2
    said "guesthouse-pve-windows-server.py --iso /media/server.iso"
    [ ! -e "$R/var/lib/guesthouse-pve/setup/plan" ] && [ ! -s "$T/parts" ] || fail "created a Windows plan or ran host setup"
    mkdir -p "$R/var/lib/guesthouse-pve/setup"
    echo saved >"$R/var/lib/guesthouse-pve/setup/plan"
    printf '%s\n' lxc 405 /dev/dri/renderD128 104 >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup --menu'
    exit_was 2
    not_said "lxc Share a render device"
    said "choose one of the identifiers shown above"
    not_said "guesthouse-pve-lxc.py"
    if [ -f "$REPO/packaging/proxmox/guesthouse-pve-lxc.py" ]; then
        cp "$REPO/packaging/proxmox/guesthouse-pve-lxc.py" "$T/scripts/"
        terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup --menu'
        exit_was 2
        said "lxc Share a render device"
        said "guesthouse-pve-lxc.py --ctid 405 --device /dev/dri/renderD128 --gid 104 --confirm"
    fi
    [ "$(cat "$R/var/lib/guesthouse-pve/setup/plan")" = saved ] || fail "changed the saved plan"
}

test_assistant_resumes_the_server_image_after_landlock() {
    make_assistant
    echo 'lockdown,apparmor' >"$R/sys/kernel/security/lsm"
    touch "$R/media/server.iso"
    cat >"$T/bin/python3" <<'STUB'
#!/bin/sh
case "$*" in
    *guesthouse-pve-windows-server.py*"--windows-server-index 4") echo "validated image 4" ;;
    *guesthouse-pve-windows-server.py*"server.iso") echo "Index 4" ;;
    *) exit 98 ;;
esac
STUB
    chmod +x "$T/bin/python3"
    printf '%s\n' windows server gpu '' '' '' /media/server.iso 4 /media/driver.exe '' '' '' yes no >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    exit_was 2
    said "validated image 4"
    said "Paused until the host reboots"
    [ ! -e "$R/var/lib/guesthouse-pve/setup/plan" ] || fail "overwrote the client plan"
    echo 'landlock,lockdown,apparmor' >"$R/sys/kernel/security/lsm"
    printf 'yes\n' >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    exit_was 0
    grep -A1 -x -- --windows-server-index "$T/vm-args" | grep -qx 4 || fail "lost the Server index"
}

test_assistant_defers_server_media_check_until_host_installs_7zip() {
    make_assistant
    touch "$R/media/server.iso"
    cat >>"$T/scripts/guesthouse-pve-host.sh" <<EOF_STUB
host() { echo "host \$*" >>"$T/parts"; touch "$T/has-7zip"; }
EOF_STUB
    cat >"$T/bin/python3" <<EOF_STUB
#!/bin/sh
if [ ! -f "$T/has-7zip" ]; then
    echo "Error: 7-Zip (7z or 7zz) is required." >&2
    exit 3
fi
case "\$*" in
    *guesthouse-pve-windows-server.py*"--windows-server-index 4") echo "validated after host" ;;
    *) exit 98 ;;
esac
EOF_STUB
    chmod +x "$T/bin/python3"
    printf '%s\n' windows server gpu '' '' '' /media/server.iso 4 /media/driver.exe '' '' '' yes >"$T/answers"
    terminal_run '"$SHELL_UNDER_TEST" "$ASSISTANT" setup'
    exit_was 0
    said "skipping ISO edition listing for now"
    said "validated after host"
    grep -A1 -x -- --windows-server-index "$T/vm-args" | grep -qx 4 || fail "lost the Server index after deferred check"
}

test_vm_prepare_forwards_only_a_validated_server_index() {
    make_vm_stand_ins
    local -a args
    mapfile -t args < <(vm_args)
    run_vm "${args[@]}" --iso /srv/iso/other.iso --windows-server-index 4 --prepare --yes
    exit_was 2
    said "give only one --iso"
    not_called "guesthouse-vm new"
    run_vm "${args[@]}" --windows-server-index 4 --prepare --yes
    exit_was 2
    said "lacks Windows Server support"
    not_called "guesthouse-vm new"
    sed -i '2i if [ "$1" = help ]; then echo --windows-server-index; exit 0; fi' \
        "$R/home/alice/.local/lib/guesthouse/0.10.0/guesthouse-vm"
    cat >"$T/bin/python3" <<'STUB'
#!/bin/sh
case "$*" in
    *guesthouse-pve-windows-server.py*"--windows-server-index 4") exit 0 ;;
    *guesthouse-pve-windows-server.py*) exit 1 ;;
    *) exec /usr/bin/python3 "$@" ;;
esac
STUB
    chmod +x "$T/bin/python3"
    run_vm "${args[@]}" --windows-server-index 2 --prepare --yes
    exit_was 2
    not_called "guesthouse-vm new"
    run_vm "${args[@]}" --windows-server-index 4 --prepare --yes
    exit_was 0
    called "guesthouse-vm new win --iso /srv/iso/win.iso --kind windows --amd-card 0000:c4:00.0 --windows-server-index 4"
}
