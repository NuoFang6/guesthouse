#!/bin/bash
# Tests the functions of packaging/proxmox/setup-vm.sh that read what guesthouse-vm prints, on made-up
# printed scripts, with no root and no Proxmox. The script is read in without its last line, which runs main.
#
# Usage: tests/proxmox/setup-vm.sh. SHELL_UNDER_TEST names the shell, sh if not, as Proxmox's sh is dash.
set -u

HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
REPO=$(CDPATH='' cd -- "$HERE/../.." && pwd)
SCRIPT=$REPO/packaging/proxmox/setup-vm.sh
SHELL_UNDER_TEST=${SHELL_UNDER_TEST:-sh}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

passed=0
failed=0

# The functions only.
grep -v '^main "\$@"$' "$SCRIPT" >"$T/functions.sh"

# A printed script as Guesthouse makes it for slot 1 of the user with uid 1000, but for the three values
# the tests change: the run folder, and the RAM file and the window file.
printed_script() {
    cat <<EOS
#!/bin/sh
mkdir -p $1
# The daemon.
GUESTHOUSE_RAM_FILE=$2 \\
GUESTHOUSE_WINDOW_FILE=$3 \\
GUESTHOUSE_RAM=8G \\
GUESTHOUSE_AMD_CARD=0000:c4:00.0 \\
  guesthouse-daemon
# QEMU connects to both sockets, so the daemon starts first.
/usr/bin/qemu-system-x86_64 \\
  -device vmbus-bridge,mmio-base=0x10000000000,mmio-size=0x1000000000 \\
  -device hv-timesync \\
  -chardev socket,id=gpg,path=$1/global.sock,reconnect-ms=500 \\
  -object memory-backend-file,id=gpio,size=64G,mem-path=$3,share=on \\
  -device gpupv-global,chardev=gpg,instanceid=711dad3a-73ce-468b-90a9-ede6906841b2,iomem=gpio,iomem-base=0x10000000000 \\
  -chardev socket,id=gpv,path=$1/vgpu.sock,reconnect-ms=500 \\
  -device gpupv-vgpu,chardev=gpv,instanceid=7a1e2f30-4c55-4d6e-9f10-0123456789ab \\
  -object memory-backend-file,id=ram0,size=8G,mem-path=$2,share=on \\
  -machine memory-backend=ram0 \\
  -device gpupv-render,channel=7a1e2f30-4c55-4d6e-9f10-0123456789ab,hostcaps=1,version=43
EOS
}

# Runs make_words on the printed script PRINTED in a shell of its own, as setup-vm.sh's main would have it,
# and says what it printed. $status is the shell's.
make_words_of() {
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        printed=$2 uid=1000 slot=1 vmid=101 ram='' render_address=0x6 agent_address=$3
        make_words
        printf "%s\n" "$gpu_words"
        printf "daemon_env=%s\n" "$daemon_env"
        printf "agent_word=%s\n" "$agent_word"
    ' sh "$T/functions.sh" "$1" "${2:-0x8}" >"$T/out" 2>&1 || status=$?
}

# A printed script as Guesthouse 0.16 prints it, with the agent's serial port at the end of QEMU's words.
printed_with_agent() {
    printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window | sed -e 's/\(id=ram0,.*share=on\)/\1,align=2M/' -e 's/version=43$/version=43 \\/'
    cat <<EOS
  -device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x1d \\
  -chardev socket,id=agent,path=/run/user/1000/guesthouse/run/agent.sock,server=on,wait=off \\
  -device virtserialport,bus=agent-serial.0,chardev=agent,name=com.ruxn.guesthouse.agent
EOS
}

# What a value, if it were run as a command of sed's, would do.
printf '#!/bin/sh\n: >"%s/marker"\n' "$T" >"$T/make-marker"
chmod +x "$T/make-marker"

check() {
    local name=$1
    shift
    rm -f "$T"/marker*
    printf '%s\n' "$name"
    if "$@"; then
        passed=$((passed + 1))
    else
        failed=$((failed + 1))
        sed 's/^/    | /' "$T/out" 2>/dev/null
    fi
}

expect() {
    printf '  FAILED: %s\n' "$*"
    return 1
}

test_a_script_as_guesthouse_prints_it_gives_this_vms_words() {
    make_words_of "$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window)"
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx -e '-chardev socket,id=gpg,path=/run/user/1000/guesthouse/run-1/global.sock,reconnect-ms=500' "$T/out" ||
        { expect "the run folder isn't this slot's"; return 1; }
    grep -qx -e '-object memory-backend-file,id=gpio,size=64G,mem-path=/dev/shm/gpupv-window.101,share=on' "$T/out" ||
        { expect "the window file isn't this VM's"; return 1; }
    grep -qx -e '-object memory-backend-file,id=ram0,size=8G,mem-path=/dev/shm/gpupv-ram.101,share=on' "$T/out" ||
        { expect "the RAM file isn't this VM's"; return 1; }
    grep -qx -e '-device gpupv-render,channel=7a1e2f30-4c55-4d6e-9f10-0123456789ab,hostcaps=1,version=43,bus=pcie.0,addr=0x6' "$T/out" ||
        { expect "the render device has no address"; return 1; }
    grep -qx 'daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0' "$T/out" || { expect "the daemon's environment is wrong"; return 1; }
    grep -qx -e '-device gpupv-vgpu,chardev=gpv,instanceid=7a1e2f30-4c55-4d6e-9f10-0123456789ab,owner=1000' "$T/out" ||
        { expect "the vGPU channel doesn't name its owner"; return 1; }
    grep -qx -e '-device gpupv-global,chardev=gpg,instanceid=711dad3a-73ce-468b-90a9-ede6906841b2,iomem=gpio,iomem-base=0x10000000000,owner=1000' "$T/out" ||
        { expect "the global channel doesn't name its owner"; return 1; }
}

# Only the controller, at an address Proxmox leaves free, and none of the port's socket, which root's QEMU would make.
test_the_agents_controller_is_taken_at_its_own_address() {
    make_words_of "$(printed_with_agent)"
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx 'agent_word=-device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x8' "$T/out" ||
        { expect "the agent's controller isn't at 0x8"; return 1; }
    ! grep -q 'agent.sock\|virtserialport\|0x1d' "$T/out" || { expect "it took more than the controller"; return 1; }
    [ "$(grep -c '^-' "$T/out")" -eq 10 ] || { expect "the GPU's words aren't ten"; return 1; }
    make_words_of "$(printed_with_agent)" none
    grep -qx 'agent_word=-device virtio-serial-pci,id=agent-serial' "$T/out" ||
        { expect "with none, the controller has an address"; return 1; }
}

test_a_script_without_the_agents_controller_gets_none() {
    make_words_of "$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window)"
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx 'agent_word=' "$T/out" || { expect "it made a controller Guesthouse didn't print"; return 1; }
}

# Run again, the old GPU words and controller go, and the rest of args: stays where it was.
test_args_get_the_controller_after_the_gpus_words_and_keep_the_rest() {
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        config="args: -device gpupv-render,channel=old -device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x9 -netdev user,id=ghnat -device e1000e,netdev=ghnat,bus=pcie.0,addr=0x7"
        gpu_words="-device hv-timesync"
        agent_word="-device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x8"
        make_args
        printf "%s\n" "$args"
    ' sh "$T/functions.sh" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx -e '-device hv-timesync -device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x8 -netdev user,id=ghnat -device e1000e,netdev=ghnat,bus=pcie.0,addr=0x7' "$T/out" ||
        { expect "args: isn't the new words and the old rest"; return 1; }
}

# Guesthouse makes the run folder's notes folder on the same line, as it prints it since 0.13.0.
test_a_run_folder_made_with_its_notes_folder_is_found() {
    make_words_of "$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window |
        sed 's|^mkdir -p \(.*\)$|mkdir -p \1 \1-notes|')"
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx -e '-chardev socket,id=gpv,path=/run/user/1000/guesthouse/run-1/vgpu.sock,reconnect-ms=500' "$T/out" ||
        { expect "the run folder isn't this slot's"; return 1; }
}

# Only the run folder's own notes folder beside it, and nothing more on the line.
test_a_run_folder_made_with_another_folder_is_refused() {
    for second in /run/user/1000/guesthouse/run-2 '/run/user/1000/guesthouse/run-notes /tmp/x' '-notes'; do
        make_words_of "$(printed_script /run/user/1000/guesthouse/run /dev/shm/r /dev/shm/w |
            sed "s|^mkdir -p \\(.*\\)\$|mkdir -p \\1 $second|")"
        [ "$status" -ne 0 ] || { expect "it took mkdir -p with $second"; return 1; }
        grep -q "printed a script this doesn't know" "$T/out" || { expect "it didn't say why, with $second"; return 1; }
    done
}

# Each of the three values with something in it that is no part of a path, which would end a pattern of sed's
# and begin a command of its own.
test_a_run_folder_with_more_in_it_is_refused() {
    make_words_of "$(printed_script "/run/user/1000/guesthouse/run|x|;e$T/make-marker;#/guesthouse/run" /dev/shm/r /dev/shm/w)"
    refused_and_nothing_ran
}

test_a_ram_file_with_more_in_it_is_refused() {
    make_words_of "$(printed_script /run/user/1000/guesthouse/run "/dev/shm/r|x|;e$T/make-marker;#" /dev/shm/w)"
    refused_and_nothing_ran
}

test_a_window_file_with_more_in_it_is_refused() {
    make_words_of "$(printed_script /run/user/1000/guesthouse/run /dev/shm/r "/dev/shm/w|x|;e$T/make-marker;#")"
    refused_and_nothing_ran
}

test_another_users_run_folder_is_refused() {
    make_words_of "$(printed_script /run/user/0/guesthouse/run /dev/shm/r /dev/shm/w)"
    [ "$status" -ne 0 ] || { expect "it took a run folder of another user"; return 1; }
}

refused_and_nothing_ran() {
    [ ! -e "$T/marker" ] || { expect "the value was run as a command"; return 1; }
    [ "$status" -ne 0 ] || { expect "it took the value"; return 1; }
    grep -q "printed a script this doesn't know" "$T/out" || { expect "it didn't say why"; return 1; }
}

# The user's program gets a session of its own, so root's terminal isn't its terminal, and nothing to read.
test_the_users_program_has_a_session_and_input_of_its_own() {
    mkdir -p "$T/bin"
    printf '#!/bin/sh\nshift 3\nexec "$@"\n' >"$T/bin/runuser"
    cat >"$T/bin/program" <<'EOS'
#!/bin/sh
# Its session, and whether anything is there to read.
sed 's/^[^)]*) //' /proc/self/stat | cut -d' ' -f4 | tr -d '\n'
printf ' '
[ -t 0 ] && echo terminal || cat | wc -c
EOS
    chmod +x "$T/bin/runuser" "$T/bin/program"
    status=0
    : >"$T/out"
    mine=$(sed 's/^[^)]*) //' /proc/$$/stat | cut -d' ' -f4)
    PATH="$T/bin:$PATH" "$SHELL_UNDER_TEST" -c '. "$1"; as_user someone "$2"' sh "$T/functions.sh" "$T/bin/program" \
        >"$T/out" 2>&1 <<<"input" || status=$?
    read -r session input <"$T/out"
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    [ -n "$session" ] && [ "$session" != "$mine" ] || { expect "it ran in this session, $mine"; return 1; }
    [ "$input" = 0 ] || { expect "it had input to read"; return 1; }
}

test_a_checkout_others_can_change_is_refused() {
    mkdir -p "$T/checkout"
    : >"$T/checkout/hookscript.sh"
    status=0
    "$SHELL_UNDER_TEST" -c '. "$1"; root_owned "$2"' sh "$T/functions.sh" "$T/checkout/hookscript.sh" >"$T/out" 2>&1 ||
        status=$?
    [ "$status" -ne 0 ] || { expect "a file of $(id -un)'s counted as root's"; return 1; }
    status=0
    "$SHELL_UNDER_TEST" -c '. "$1"; root_owned /usr/bin' sh "$T/functions.sh" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "/usr/bin wasn't root's"; return 1; }
}

# From the package, the snippet goes in as guesthouse-pve.sh. From a clone, its hookscript as guesthouse.sh, as
# before, so a VM a clone set up keeps its copy when another is set up from the package.
test_the_package_puts_its_snippet_in_and_a_clone_its_hookscript() {
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        HERE=$PACKAGE_SHARE
        hook_files
        printf "%s %s\n" "$hook_from" "$hook_name"
        HERE=/root/guesthouse/packaging/proxmox
        hook_files
        printf "%s %s\n" "$hook_from" "$hook_name"
    ' sh "$T/functions.sh" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    [ "$(sed -n 1p "$T/out")" = '/usr/share/guesthouse-pve/hookscript-snippet.sh guesthouse-pve.sh' ] ||
        { expect "from the package it's $(sed -n 1p "$T/out")"; return 1; }
    [ "$(sed -n 2p "$T/out")" = '/root/guesthouse/packaging/proxmox/hookscript.sh guesthouse.sh' ] ||
        { expect "from a clone it's $(sed -n 2p "$T/out")"; return 1; }
}

test_memfd_mode_uses_run_paths_and_is_preserved_across_reruns() {
    mkdir -p "$T/conf-memfd"
    printf 'user=alice\nslot=1\nram=8G\nmemory_mode=memfd\n' >"$T/conf-memfd/101.conf"
    local sample
    sample=$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window)
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101 user=alice uid=1000 slot=1 ram=8G machine=win11 render_address=0x6 agent_address=0x8
        printed=$3
        read_existing_conf
        memory_mode=${existing_memory_mode:-shm}
        make_words
        write_conf
        printf "%s\n---CONF---\n%s\n" "$gpu_words" "$conf_text"
    ' sh "$T/functions.sh" "$T/conf-memfd" "$sample" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0: $(cat "$T/out")"; return 1; }
    grep -q 'mem-path=/run/guesthouse-pve/101/ram,share=on' "$T/out" || { expect "missing memfd ram path"; return 1; }
    grep -q 'mem-path=/run/guesthouse-pve/101/window,share=on' "$T/out" || { expect "missing memfd window path"; return 1; }
    grep -qx 'memory_mode=memfd' "$T/out" || { expect "memory_mode=memfd wasn't preserved"; return 1; }

    # Explicit --shm switches back to /dev/shm paths and drops memory_mode=memfd.
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101 user=alice uid=1000 slot=1 ram=8G machine=win11 render_address=0x6 agent_address=0x8
        printed=$3
        read_existing_conf
        memory_mode=shm
        make_words
        write_conf
        printf "%s\n---CONF---\n%s\n" "$gpu_words" "$conf_text"
    ' sh "$T/functions.sh" "$T/conf-memfd" "$sample" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0: $(cat "$T/out")"; return 1; }
    grep -q 'mem-path=/dev/shm/gpupv-ram.101,share=on' "$T/out" || { expect "missing shm ram path"; return 1; }
    grep -q 'mem-path=/dev/shm/gpupv-window.101,share=on' "$T/out" || { expect "missing shm window path"; return 1; }
    ! grep -q '^memory_mode=' "$T/out" || { expect "memory_mode=memfd was not cleared on shm"; return 1; }
}

test_invalid_existing_memory_mode_is_refused() {
    mkdir -p "$T/conf-bad-mem"
    printf 'user=alice\nslot=1\nram=8G\nmemory_mode=bogus\n' >"$T/conf-bad-mem/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101
        read_existing_conf
    ' sh "$T/functions.sh" "$T/conf-bad-mem" >"$T/out" 2>&1 || status=$?
    [ "$status" -ne 0 ] || { expect "it accepted bogus memory_mode"; return 1; }
    grep -q 'memory_mode=' "$T/out" || { expect "it didn't name memory_mode="; return 1; }
}

test_reserved_pve_vars_in_daemon_env_are_refused() {
    local bad bad_printed
    for bad in 'GUESTHOUSE_PVE_ROOT=/tmp/evil' 'GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096'; do
        bad_printed=$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window |
            sed "s|GUESTHOUSE_AMD_CARD=0000:c4:00.0|$bad|")
        make_words_of "$bad_printed"
        [ "$status" -ne 0 ] || { expect "make_words accepted $bad"; return 1; }
        grep -q "reserved variable ${bad%%=*}" "$T/out" || { expect "wrong error for $bad"; return 1; }
    done
}

test_clone_memfd_installs_memfd_helper_beside_hookscript() {
    local work=$T/clone-memfd
    mkdir -p "$work/clone" "$work/bin" "$work/home/alice/.local/lib/guesthouse/current" "$work/conf" "$work/snippets"
    printf '#!/bin/sh\necho hook\n' >"$work/clone/hookscript.sh"
    printf '#!/bin/sh\necho setup\n' >"$work/clone/setup-vm.sh"
    printf '#!/usr/bin/python3 -IB\nprint("memfd-helper")\n' >"$work/clone/guesthouse-pve-memfd.py"
    chmod 0755 "$work/clone/hookscript.sh" "$work/clone/setup-vm.sh" "$work/clone/guesthouse-pve-memfd.py"
    printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window >"$work/printed"
    cat >"$work/home/alice/.local/lib/guesthouse/current/guesthouse-vm" <<EOF
#!/bin/sh
cat "$work/printed"
EOF
    chmod 0755 "$work/home/alice/.local/lib/guesthouse/current/guesthouse-vm"
    cat >"$work/bin/id" <<'EOF'
#!/bin/sh
if [ "$1" = -u ] && [ $# -eq 1 ]; then echo 0; exit 0; fi
if [ "$1" = -u ] && [ "$2" = alice ]; then echo 1000; exit 0; fi
exit 1
EOF
    cat >"$work/bin/getent" <<EOF
#!/bin/sh
[ "\$1" = passwd ] && [ "\$2" = alice ] && echo "alice:x:1000:1000::$work/home/alice:/bin/bash"
EOF
    cat >"$work/bin/qm" <<'EOF'
#!/bin/sh
case $1 in
    config) printf 'bios: ovmf\nmachine: pc-q35-11.1\nostype: win11\ncpu: host\n' ;;
    status) echo 'status: stopped' ;;
    set) exit 0 ;;
    *) exit 1 ;;
esac
EOF
    cat >"$work/bin/pvesm" <<EOF
#!/bin/sh
case \$1 in
    path) echo "$work/snippets/\${2#*:snippets/}" ;;
    status) printf 'Name Type Status\nlocal dir active\n' ;;
    *) exit 1 ;;
esac
EOF
    chmod 0755 "$work/bin/id" "$work/bin/getent" "$work/bin/qm" "$work/bin/pvesm"

    status=0
    PATH="$work/bin:$PATH" "$SHELL_UNDER_TEST" -c '
        . "$1"
        HERE=$2 CONF_DIR=$3
        root_owned() { return 0; }
        as_user() { shift; "$@"; }
        main --user alice --memfd --dry-run 101 win11
    ' sh "$T/functions.sh" "$work/clone" "$work/conf" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "dry-run exit $status"; return 1; }
    grep -qF "guesthouse-pve-memfd.py at $work/snippets/guesthouse-pve-memfd.py" "$T/out" ||
        { expect "dry-run did not mention installing guesthouse-pve-memfd.py"; return 1; }
    [ ! -e "$work/snippets/guesthouse-pve-memfd.py" ] || { expect "dry-run installed memfd helper"; return 1; }

    status=0
    PATH="$work/bin:$PATH" "$SHELL_UNDER_TEST" -c '
        . "$1"
        HERE=$2 CONF_DIR=$3
        root_owned() { return 0; }
        as_user() { shift; "$@"; }
        main --user alice --memfd 101 win11
    ' sh "$T/functions.sh" "$work/clone" "$work/conf" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "apply exit $status"; return 1; }
    [ -x "$work/snippets/guesthouse.sh" ] || { expect "guesthouse.sh was not installed"; return 1; }
    [ -x "$work/snippets/guesthouse-pve-memfd.py" ] ||
        { expect "guesthouse-pve-memfd.py was not installed beside guesthouse.sh"; return 1; }
    [ "$(stat -c %a "$work/snippets/guesthouse-pve-memfd.py")" = 755 ] ||
        { expect "guesthouse-pve-memfd.py mode was not 755"; return 1; }
    cmp -s "$work/clone/guesthouse-pve-memfd.py" "$work/snippets/guesthouse-pve-memfd.py" ||
        { expect "installed guesthouse-pve-memfd.py content differs"; return 1; }
    grep -qx 'memory_mode=memfd' "$work/conf/101.conf" || { expect "memory_mode=memfd missing from conf"; return 1; }
}

test_write_conf_includes_machine_and_omits_empty_optional_fields() {
    mkdir -p "$T/conf-fresh"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101 user=alice slot=1 ram=8G machine=win11 daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0
        read_existing_conf
        write_conf
        printf "%s\n" "$conf_text"
    ' sh "$T/functions.sh" "$T/conf-fresh" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx 'machine=win11' "$T/out" || { expect "machine=win11 is missing"; return 1; }
    [ "$(awk '/^ram=8G$/ { r = NR } /^machine=win11$/ { m = NR } END { print m - r }' "$T/out")" = 1 ] ||
        { expect "machine= isn't right after ram="; return 1; }
    ! grep -q '^daemon=' "$T/out" || { expect "empty daemon= was written"; return 1; }
    ! grep -q '^extra_daemon_env=' "$T/out" || { expect "empty extra_daemon_env= was written"; return 1; }
}

test_existing_extra_daemon_env_and_custom_daemon_are_preserved() {
    mkdir -p "$T/conf-keep"
    printf 'user=alice\nslot=1\nram=8G\ndaemon=/opt/custom/guesthouse-daemon\ndaemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0\nextra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1' \
        >"$T/conf-keep/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101 user=alice slot=1 ram=8G machine=win11 daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0
        read_existing_conf
        write_conf
        printf "%s\n" "$conf_text"
    ' sh "$T/functions.sh" "$T/conf-keep" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qF 'note: preserving custom daemon=/opt/custom/guesthouse-daemon' "$T/out" ||
        { expect "no note for preserved custom daemon="; return 1; }
    grep -qx 'machine=win11' "$T/out" || { expect "machine=win11 is missing"; return 1; }
    grep -qx 'daemon=/opt/custom/guesthouse-daemon' "$T/out" || { expect "daemon= wasn't preserved"; return 1; }
    grep -qx 'extra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1' "$T/out" ||
        { expect "extra_daemon_env= wasn't preserved verbatim"; return 1; }
}

# A host that followed the docs before extra_daemon_env= has its switches on daemon_env=, which is written anew.
test_a_switch_on_daemon_env_moves_to_extra_daemon_env() {
    mkdir -p "$T/conf-carry"
    printf 'user=alice\nslot=1\nram=8G\ndaemon_env=GUESTHOUSE_AMD_CARD=0000:01:00.0 GUESTHOUSE_AMD_GIVE_WAY=1 GUESTHOUSE_VRAM=2G GUESTHOUSE_AMD_VIDEO=1\nextra_daemon_env=GUESTHOUSE_VRAM=4G\n' \
        >"$T/conf-carry/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101 user=alice slot=1 ram=8G machine=win11
        read_existing_conf
        daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0
        carry_daemon_env
        write_conf
        printf "%s\n" "$conf_text"
    ' sh "$T/functions.sh" "$T/conf-carry" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    grep -qx 'daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0' "$T/out" ||
        { expect "the printed card didn't win over the old one"; return 1; }
    grep -qx 'extra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_GIVE_WAY=1 GUESTHOUSE_AMD_VIDEO=1' "$T/out" ||
        { expect "the user's switches didn't move to extra_daemon_env="; return 1; }
    grep -qF 'note: moving GUESTHOUSE_AMD_GIVE_WAY=1 GUESTHOUSE_AMD_VIDEO=1 from daemon_env= to extra_daemon_env=' "$T/out" ||
        { expect "it didn't say what moved"; return 1; }
}

test_a_word_on_daemon_env_that_cant_move_is_refused() {
    mkdir -p "$T/conf-carry-bad"
    local bad
    for bad in 'PATH=/tmp' 'GUESTHOUSE_X=$(id)' 'GUESTHOUSE_X="1"' 'GUESTHOUSE_RAM=16G' 'GUESTHOUSE_PVE_ROOT=/tmp'; do
        printf 'user=alice\nslot=1\nram=8G\ndaemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0 %s\n' "$bad" >"$T/conf-carry-bad/101.conf"
        status=0
        "$SHELL_UNDER_TEST" -c '
            . "$1"
            CONF_DIR=$2 vmid=101
            read_existing_conf
            daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0
            carry_daemon_env
        ' sh "$T/functions.sh" "$T/conf-carry-bad" >"$T/out" 2>&1 || status=$?
        [ "$status" -ne 0 ] || { expect "it moved $bad to extra_daemon_env="; return 1; }
        grep -qF 'on daemon_env=' "$T/out" || { expect "it didn't say why for $bad"; return 1; }
    done
}

test_corrupt_existing_extra_daemon_env_is_refused() {
    mkdir -p "$T/conf-bad"
    for bad in 'PATH=/tmp' 'GUESTHOUSE_VRAM="4G"' 'GUESTHOUSE_VRAM=4G;id' 'GUESTHOUSE_VRAM=$(id)' 'GUESTHOUSE_=1'; do
        printf 'user=alice\nslot=1\nram=8G\nextra_daemon_env=%s\n' "$bad" >"$T/conf-bad/101.conf"
        status=0
        "$SHELL_UNDER_TEST" -c '
            . "$1"
            CONF_DIR=$2 vmid=101
            read_existing_conf
        ' sh "$T/functions.sh" "$T/conf-bad" >"$T/out" 2>&1 || status=$?
        [ "$status" -ne 0 ] || { expect "it accepted bad extra_daemon_env: $bad"; return 1; }
        grep -q 'extra_daemon_env' "$T/out" || { expect "it didn't name extra_daemon_env for: $bad"; return 1; }
    done
}

test_corrupt_existing_daemon_path_is_refused() {
    mkdir -p "$T/conf-bad-daemon"
    printf 'user=alice\nslot=1\nram=8G\ndaemon=/tmp/bad daemon;id\n' >"$T/conf-bad-daemon/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101
        read_existing_conf
    ' sh "$T/functions.sh" "$T/conf-bad-daemon" >"$T/out" 2>&1 || status=$?
    [ "$status" -ne 0 ] || { expect "it accepted a bad daemon path"; return 1; }
    grep -q 'daemon=' "$T/out" || { expect "it didn't name daemon="; return 1; }
}

test_whitespace_only_extra_daemon_env_is_omitted() {
    mkdir -p "$T/conf-blank"
    printf 'user=alice\nslot=1\nram=8G\nextra_daemon_env=   \n' >"$T/conf-blank/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101 user=alice slot=1 ram=8G machine=win11 daemon_env=
        read_existing_conf
        write_conf
        printf "%s\n" "$conf_text"
    ' sh "$T/functions.sh" "$T/conf-blank" >"$T/out" 2>&1 || status=$?
    [ "$status" -eq 0 ] || { expect "exit $status, not 0"; return 1; }
    ! grep -q '^extra_daemon_env=' "$T/out" || { expect "whitespace-only extra_daemon_env= wasn't dropped"; return 1; }
}

test_reserved_vars_in_extra_daemon_env_are_refused() {
    mkdir -p "$T/conf-reserved"
    local bad
    for bad in 'GUESTHOUSE_SLOT=0' 'GUESTHOUSE_RAM=16G' 'GUESTHOUSE_RAM_FILE=/tmp/r' \
        'GUESTHOUSE_WINDOW_FILE=/tmp/w' 'GUESTHOUSE_PVE_ROOT=/tmp/p' 'GUESTHOUSE_PVE_SETUP_VM=/tmp/s'; do
        printf 'user=alice\nslot=1\nram=8G\nextra_daemon_env=%s\n' "$bad" >"$T/conf-reserved/101.conf"
        status=0
        "$SHELL_UNDER_TEST" -c '
            . "$1"
            CONF_DIR=$2 vmid=101
            read_existing_conf
        ' sh "$T/functions.sh" "$T/conf-reserved" >"$T/out" 2>&1 || status=$?
        [ "$status" -ne 0 ] || { expect "it accepted reserved extra_daemon_env: $bad"; return 1; }
        grep -q "reserved variable ${bad%%=*}" "$T/out" || { expect "wrong error for $bad"; return 1; }
    done
    local bad_printed
    bad_printed=$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window |
        sed 's/GUESTHOUSE_AMD_CARD=0000:c4:00.0/GUESTHOUSE_PVE_ROOT=\/tmp\/evil/')
    make_words_of "$bad_printed"
    [ "$status" -ne 0 ] || { expect "make_words accepted GUESTHOUSE_PVE_ROOT"; return 1; }
    grep -q 'reserved variable GUESTHOUSE_PVE_ROOT' "$T/out" || { expect "wrong error for GUESTHOUSE_PVE_ROOT"; return 1; }
    bad_printed=$(printed_script /run/user/1000/guesthouse/run /dev/shm/gpupv-ram /dev/shm/gpupv-window |
        sed 's/GUESTHOUSE_AMD_CARD=0000:c4:00.0/GUESTHOUSE_AMD_CARD="0000:c4:00.0"/')
    make_words_of "$bad_printed"
    [ "$status" -ne 0 ] || { expect "make_words accepted a word with quotes"; return 1; }
    grep -q "which this can't pass on, as it has quotes or a space" "$T/out" || { expect "wrong error for a word with quotes"; return 1; }
}

test_relative_existing_daemon_path_is_refused() {
    mkdir -p "$T/conf-rel-daemon"
    printf 'user=alice\nslot=1\nram=8G\ndaemon=bin/guesthouse-daemon\n' >"$T/conf-rel-daemon/101.conf"
    status=0
    "$SHELL_UNDER_TEST" -c '
        . "$1"
        CONF_DIR=$2 vmid=101
        read_existing_conf
    ' sh "$T/functions.sh" "$T/conf-rel-daemon" >"$T/out" 2>&1 || status=$?
    [ "$status" -ne 0 ] || { expect "it accepted relative daemon path"; return 1; }
    grep -q 'must be an absolute path' "$T/out" || { expect "wrong error for relative daemon path"; return 1; }
}

test_missing_option_values_and_dash_machine_are_refused() {
    local opt
    for opt in --user --slot --ram --storage --render-address --agent-address; do
        status=0
        "$SHELL_UNDER_TEST" -c '. "$1"; main "$2"' sh "$T/functions.sh" "$opt" >"$T/out" 2>&1 || status=$?
        [ "$status" -ne 0 ] || { expect "accepted missing value for $opt"; return 1; }
        grep -qF -- "$opt needs a value." "$T/out" || { expect "wrong error for missing value of $opt"; return 1; }
    done
    status=0
    "$SHELL_UNDER_TEST" -c '. "$1"; main --user alice 101 -bad' sh "$T/functions.sh" >"$T/out" 2>&1 || status=$?
    [ "$status" -ne 0 ] || { expect "accepted machine starting with -"; return 1; }
    grep -qF "start with -" "$T/out" || { expect "wrong error for -bad machine name"; return 1; }
}

for name in $(declare -F | awk '{ print $3 }' | grep '^test_'); do
    check "$name" "$name"
done
printf '\n%s passed, %s failed\n' "$passed" "$failed"
[ "$failed" -eq 0 ]
