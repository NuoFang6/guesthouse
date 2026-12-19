#!/bin/bash
# The tests of packaging/proxmox/guesthouse-pve.sh vm refresh and vm cleanup. run.sh reads this file in
# and runs them with its own, on the same made-up hosts. It isn't run on its own.
# shellcheck disable=SC2154

run_vm_refresh() {
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" GUESTHOUSE_PVE_SETUP_VM="$T/bin/setup-vm.sh" \
        setsid -w "$SHELL_UNDER_TEST" "$SCRIPT" vm refresh "$@" >"$T/said" 2>&1 </dev/null || status=$?
}

run_vm_cleanup() {
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" GUESTHOUSE_PVE_SETUP_VM="$T/bin/setup-vm.sh" \
        setsid -w "$SHELL_UNDER_TEST" "$SCRIPT" vm cleanup "$@" >"$T/said" 2>&1 </dev/null || status=$?
}

# Stand-ins for qm status, systemctl is-active, and setup-vm.sh.
make_refresh_stand_ins() {
    b=$T/bin
    mkdir -p "$R/var/log"
    : >"$S/vm-states"
    : >"$S/active-daemons"
    : >"$T/setup-dry-runs"
    echo guesthouse-pve.sh >"$S/setup-hook-name"
    cat >"$b/qm" <<EOF
#!/bin/sh
[ "\$1" = status ] || exit 2
state=\$(awk -v id="\$2" '\$1 == id { print \$2; found = 1 } END { if (!found) print "stopped" }' "$S/vm-states")
echo "status: \$state"
EOF
    cat >"$b/systemctl" <<EOF
#!/bin/sh
if [ "\$1" = is-active ]; then
    quiet=''
    for arg; do
        [ "\$arg" = --quiet ] && quiet=1
        unit=\$arg
    done
    state=\$(awk -v u="\$unit" '\$1 == u { print (\$2 != "" ? \$2 : "active"); found = 1 } END { if (!found) print "inactive" }' "$S/active-daemons")
    [ -n "\$quiet" ] || printf '%s\n' "\$state"
    [ "\$state" = active ] && exit 0
    exit 3
fi
echo "systemctl \$*" >>"$T/calls"
EOF
    cat >"$b/setup-vm.sh" <<EOF
#!/bin/sh
is_dry='' storage=local
args=\$*
while [ \$# -gt 0 ]; do
    case \$1 in
        --dry-run) is_dry=1; shift ;;
        --storage) storage=\$2; shift 2 ;;
        --user | --slot | --ram | --render-address | --agent-address) shift 2 ;;
        *) break ;;
    esac
done
vmid=\$1
machine=\$2
hook_name=\$(cat "$S/setup-hook-name")
if [ -n "\$is_dry" ]; then
    echo "setup-vm.sh \$args" >>"$T/setup-dry-runs"
    if [ -f "$S/setup-dry-fail-\$vmid" ]; then
        cat "$S/setup-dry-fail-\$vmid" >&2
        exit 1
    fi
    if [ -e "$S/flip-running-\$vmid" ]; then
        printf '%s running\n' "\$vmid" >>"$S/vm-states"
    fi
    [ ! -f "$S/setup-says-\$vmid" ] || cat "$S/setup-says-\$vmid"
    printf 'qm set %s --memory 8192 --balloon 0 --hookscript %s:snippets/%s --args ...\n' "\$vmid" "\$storage" "\$hook_name"
    exit 0
fi
echo "setup-vm.sh \$args" >>"$T/calls"
if [ -f "$S/setup-apply-fail-\$vmid" ]; then
    cat "$S/setup-apply-fail-\$vmid" >&2
    exit 1
fi
sed -i "s|^hookscript: .*|hookscript: \$storage:snippets/\$hook_name|" "$R/etc/pve/qemu-server/\$vmid.conf"
EOF
    chmod +x "$b/qm" "$b/systemctl" "$b/setup-vm.sh"
}

test_vm_refresh_usage_rejects_bad_arguments() {
    make_refresh_stand_ins
    run_vm_refresh
    exit_was 2
    said "vm refresh takes a VM ID or --all."

    run_vm_refresh 101 --all
    exit_was 2
    said "give either a VM ID or --all, not both."

    run_vm_refresh abc
    exit_was 2
    said "abc isn't a VM ID."

    run_vm_refresh 101 --bogus
    exit_was 2
    said "vm refresh has no option --bogus."

    run_vm_refresh 999
    exit_was 2
    said "there's no /etc/guesthouse/proxmox/999.conf for VM 999."

    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" \
        "$SHELL_UNDER_TEST" "$SCRIPT" vm bogus >"$T/said" 2>&1 </dev/null || status=$?
    exit_was 2
    said "vm takes new, refresh or cleanup."

    run_vm_cleanup --bogus
    exit_was 2
    said "vm cleanup has no option --bogus."
}

test_vm_refresh_single_stopped_vm_dry_run_confirm_and_apply() {
    make_refresh_stand_ins
    cat >"$R/etc/guesthouse/proxmox/101.conf" <<'EOF'
# Written by Guesthouse's packaging/proxmox/setup-vm.sh for VM 101, from the machine win11.
user=alice
slot=1
ram=8G
machine=win11
daemon=/opt/gh/guesthouse-daemon
daemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0
extra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1
EOF

    run_vm_refresh 101 --dry-run
    exit_was 2
    said "Refresh VM 101 (win11): setup-vm.sh --user alice --slot 1 --ram 8G --storage local --render-address 0x6 101 win11."
    said "Upgrades copied guesthouse.sh to the package wrapper guesthouse-pve.sh."
    said "Preserves extra_daemon_env=GUESTHOUSE_VRAM=4G GUESTHOUSE_AMD_VIDEO=1."
    said "Preserves custom daemon=/opt/gh/guesthouse-daemon."
    said "To undo:"
    said "That was a dry run, so nothing was changed."
    [ ! -s "$T/calls" ] || fail "dry-run applied changes: $(cat "$T/calls")"
    [ ! -e "$R/var/log/guesthouse-pve.log" ] || fail "dry-run wrote to the log"

    run_vm_refresh 101
    exit_was 2
    said "Stopped. Nothing was changed."
    [ ! -s "$T/calls" ] || fail "declined run applied changes: $(cat "$T/calls")"

    run_vm_refresh 101 --yes
    exit_was 0
    called "setup-vm.sh --user alice --slot 1 --ram 8G --storage local --render-address 0x6 101 win11"
    grep -q '^hookscript: local:snippets/guesthouse-pve.sh$' "$R/etc/pve/qemu-server/101.conf" ||
        fail "hookscript wasn't updated"
    grep -q 'vm refresh 101: done\.' "$R/var/log/guesthouse-pve.log" || fail "log missing completion entry"
    grep -q 'vm refresh 101: previous conf:' "$R/var/log/guesthouse-pve.log" || fail "log missing previous conf"
}

# setup-vm.sh moves a switch of the user's from daemon_env= to extra_daemon_env=, and the plan says which.
test_vm_refresh_shows_the_words_moved_to_extra_daemon_env() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win11\ndaemon_env=GUESTHOUSE_AMD_CARD=0000:c4:00.0 GUESTHOUSE_AMD_GIVE_WAY=1\n' \
        >"$R/etc/guesthouse/proxmox/101.conf"
    echo "note: moving GUESTHOUSE_AMD_GIVE_WAY=1 from daemon_env= to extra_daemon_env=, as guesthouse-vm command doesn't print it." \
        >"$S/setup-says-101"
    run_vm_refresh 101 --dry-run
    exit_was 2
    said "Moves GUESTHOUSE_AMD_GIVE_WAY=1 from daemon_env= to extra_daemon_env=."
}

test_vm_refresh_falls_back_to_comment_for_older_conf() {
    make_refresh_stand_ins
    cat >"$R/etc/guesthouse/proxmox/101.conf" <<'EOF'
# Written by Guesthouse's packaging/proxmox/setup-vm.sh for VM 101, from the machine win11-legacy.
# The hookscript reads it.
user=alice
slot=1
ram=8G
daemon_env=
EOF
    run_vm_refresh 101 --yes
    exit_was 0
    said "Records machine=win11-legacy in /etc/guesthouse/proxmox/101.conf."
    called "setup-vm.sh --user alice --slot 1 --ram 8G --storage local --render-address 0x6 101 win11-legacy"
}

test_vm_refresh_skips_vm_with_unknown_machine() {
    make_refresh_stand_ins
    # make_windows_vm creates 101.conf with no machine= and no header comment.
    run_vm_refresh 101 --yes
    exit_was 1
    said "Left to do by hand:"
    said "machine name isn't in /etc/guesthouse/proxmox/101.conf."
    said "setup-vm.sh --user alice --slot 1 --ram 8G 101 MACHINE once"
    [ ! -s "$T/calls" ] || fail "it ran setup-vm.sh without a machine name: $(cat "$T/calls")"
}

test_vm_refresh_preserves_custom_storage_and_pci_addresses() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=2\nram=8G\nmachine=win11\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    sed -i \
        -e 's|^hookscript: .*|hookscript: ceph-snip:snippets/guesthouse-pve.sh|' \
        -e 's|bus=pcie.0,addr=0x6|bus=pcie.0,addr=0x9 -device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x12|' \
        "$R/etc/pve/qemu-server/101.conf"
    printf 'hookscript: old-store:snippets/guesthouse.sh\nargs: -device gpupv-render,channel=x,bus=pcie.0,addr=0x3\n' \
        >>"$R/etc/pve/qemu-server/101.conf"
    run_vm_refresh 101 --yes
    exit_was 0
    called "setup-vm.sh --user alice --slot 2 --ram 8G --storage ceph-snip --render-address 0x9 --agent-address 0x12 101 win11"

    : >"$T/calls"
    sed -i \
        -e 's|,bus=pcie.0,addr=0x9||' \
        -e 's|,bus=pcie.0,addr=0x12||' \
        "$R/etc/pve/qemu-server/101.conf"
    run_vm_refresh 101 --yes
    exit_was 0
    called "setup-vm.sh --user alice --slot 2 --ram 8G --storage ceph-snip --render-address none --agent-address none 101 win11"
}

test_vm_refresh_never_modifies_running_or_paused_vm() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win11\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"

    printf '101 running\n' >"$S/vm-states"
    run_vm_refresh 101 --yes
    exit_was 0
    said "VM 101 is running, so it won't be changed."
    said "qm shutdown 101"
    said "vm refresh 101"
    said "qm start 101"
    [ ! -s "$T/calls" ] || fail "modified a running VM: $(cat "$T/calls")"
    [ ! -s "$T/setup-dry-runs" ] || fail "ran dry-run on a running VM"

    printf '101 paused\n' >"$S/vm-states"
    run_vm_refresh 101 --yes
    exit_was 0
    said "VM 101 is paused, so it won't be changed."
    said "qm shutdown 101"
    [ ! -s "$T/calls" ] || fail "modified a paused VM: $(cat "$T/calls")"
}

test_vm_refresh_all_refreshes_stopped_and_skips_running_and_orphaned() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win101\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    make_windows_vm 102 2 4
    printf 'user=alice\nslot=2\nram=4G\nmachine=win102\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/102.conf"
    printf 'user=alice\nslot=3\nram=6G\nmachine=win999\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/999.conf"
    printf '101 running\n' >"$S/vm-states"

    run_vm_refresh --all --dry-run
    exit_was 2
    said "VM 101 is running"
    said "Skipping VM 999: /etc/pve/qemu-server/999.conf isn't there"
    said "vm cleanup"
    said "Refresh VM 102 (win102)"
    not_said "Refresh VM 101"
    [ ! -s "$T/calls" ] || fail "dry-run applied changes"

    run_vm_refresh --all --yes
    exit_was 0
    called "setup-vm.sh --user alice --slot 2 --ram 4G --storage local --render-address 0x6 102 win102"
    not_called "101 win101"
    not_called "999 win999"
}

test_vm_refresh_stops_if_vm_starts_before_apply() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win11\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    touch "$S/flip-running-101"
    run_vm_refresh 101 --yes
    exit_was 1
    said "VM 101 is no longer stopped"
    [ ! -s "$T/calls" ] || fail "ran setup-vm.sh after VM started: $(cat "$T/calls")"
}

test_vm_refresh_reports_setup_vm_dry_run_failure() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win11\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    echo "setup-vm: guesthouse-vm command win11 failed." >"$S/setup-dry-fail-101"
    run_vm_refresh 101 --yes
    exit_was 1
    said "Left to do by hand:"
    said "setup-vm.sh --dry-run failed: setup-vm: guesthouse-vm command win11 failed."
    [ ! -s "$T/calls" ] || fail "ran apply after dry-run failure"
}

test_vm_refresh_single_orphaned_vm_mentions_cleanup() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=2\nram=8G\nmachine=win999\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/999.conf"
    run_vm_refresh 999 --yes
    exit_was 1
    said "/etc/pve/qemu-server/999.conf isn't there."
    said "vm cleanup"
    [ ! -s "$T/calls" ] || fail "ran setup-vm.sh for orphaned VM"
}

test_vm_refresh_all_with_no_configs_does_nothing() {
    make_refresh_stand_ins
    rm -f "$R/etc/guesthouse/proxmox"/*.conf
    run_vm_refresh --all --dry-run
    exit_was 0
    said "Nothing to do: no VM configs in /etc/guesthouse/proxmox."
}

test_vm_refresh_all_running_exits_zero_with_guidance() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win101\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    printf '101 running\n' >"$S/vm-states"
    run_vm_refresh --all --dry-run
    exit_was 0
    said "VM 101 is running, so it won't be changed."
    said "qm shutdown 101"
    said "Nothing to refresh now: stop running VMs first, as shown above."
    [ ! -s "$T/calls" ] || fail "modified a running VM"
}

test_vm_cleanup_nothing_to_do_when_all_vms_exist() {
    make_refresh_stand_ins
    run_vm_cleanup --dry-run
    exit_was 0
    said "Nothing to do: no orphaned VM configs in /etc/guesthouse/proxmox."
    run_vm_cleanup --yes
    exit_was 0
    said "Nothing to do: no orphaned VM configs in /etc/guesthouse/proxmox."
}

test_vm_cleanup_removes_orphaned_confs_and_logs() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=2\nram=6G\nmachine=win-old\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/102.conf"
    printf 'user=alice\nslot=3\nram=4G\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/103.conf"

    run_vm_cleanup --dry-run
    exit_was 2
    said "Remove orphaned /etc/guesthouse/proxmox/102.conf (frees slot 2 of alice)"
    said "Remove orphaned /etc/guesthouse/proxmox/103.conf (frees slot 3 of alice)"
    said "restore /etc/guesthouse/proxmox/102.conf from backup"
    said "That was a dry run, so nothing was changed."
    [ -f "$R/etc/guesthouse/proxmox/102.conf" ] && [ -f "$R/etc/guesthouse/proxmox/103.conf" ] ||
        fail "dry-run removed orphaned files"

    run_vm_cleanup
    exit_was 2
    said "Stopped. Nothing was changed."
    [ -f "$R/etc/guesthouse/proxmox/102.conf" ] || fail "declined cleanup removed 102.conf"

    run_vm_cleanup --yes
    exit_was 0
    [ ! -e "$R/etc/guesthouse/proxmox/102.conf" ] || fail "102.conf was not removed"
    [ ! -e "$R/etc/guesthouse/proxmox/103.conf" ] || fail "103.conf was not removed"
    [ -f "$R/etc/guesthouse/proxmox/101.conf" ] || fail "non-orphaned 101.conf was removed"
    grep -q 'vm cleanup 102: done (freed slot 2)' "$R/var/log/guesthouse-pve.log" || fail "log missing 102 cleanup"
    grep -q 'vm cleanup 103: done (freed slot 3)' "$R/var/log/guesthouse-pve.log" || fail "log missing 103 cleanup"
}

test_vm_cleanup_skips_orphaned_conf_with_active_daemon() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=2\nram=6G\nmachine=win102\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/102.conf"
    printf 'user=alice\nslot=3\nram=4G\nmachine=win103\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/103.conf"
    printf 'guesthouse-daemon-102\n' >"$S/active-daemons"

    run_vm_cleanup --yes
    exit_was 1
    said "Warning: skipping /etc/guesthouse/proxmox/102.conf (slot 2): guesthouse-daemon-102 is active."
    [ -f "$R/etc/guesthouse/proxmox/102.conf" ] || fail "removed 102.conf while its daemon was active"
    [ ! -e "$R/etc/guesthouse/proxmox/103.conf" ] || fail "did not remove inactive orphan 103.conf"

    run_vm_cleanup --yes
    exit_was 1
    said "guesthouse-daemon-102 is active."
    [ -f "$R/etc/guesthouse/proxmox/102.conf" ] || fail "removed 102.conf on second run"
}

test_vm_cleanup_refuses_when_pmxcfs_not_running() {
    make_refresh_stand_ins
    rm -f "$R/etc/pve/.version" "$R/etc/pve/qemu-server/101.conf"
    run_vm_cleanup --yes
    exit_was 2
    said "pve-cluster isn't running"
    [ -f "$R/etc/guesthouse/proxmox/101.conf" ] || fail "removed 101.conf when pmxcfs was down"
}

# After a node is renamed, pmxcfs runs and /etc/pve/qemu-server is empty, and every file here would seem orphaned.
test_vm_cleanup_removes_nothing_when_proxmox_lists_no_vms() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=2\nram=6G\nmachine=win102\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/102.conf"
    rm -f "$R/etc/pve/qemu-server/101.conf"

    run_vm_cleanup --dry-run
    exit_was 1
    said "Proxmox lists no VMs in /etc/pve/qemu-server, and /etc/guesthouse/proxmox has files for VMs 101 102, so none is removed."
    said "/etc/pve/nodes"
    not_said "The plan, as root:"

    run_vm_cleanup --yes
    exit_was 1
    said "Nothing was changed."
    [ -f "$R/etc/guesthouse/proxmox/101.conf" ] && [ -f "$R/etc/guesthouse/proxmox/102.conf" ] ||
        fail "it removed files while Proxmox listed no VMs"
    [ ! -e "$R/var/log/guesthouse-pve.log" ] || fail "it logged a cleanup"
}

test_vm_refresh_never_overwrites_custom_hookscript() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win101\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    sed -i 's|^hookscript: .*|hookscript: local:snippets/vm150-gesperrt.sh|' "$R/etc/pve/qemu-server/101.conf"
    make_windows_vm 102 2 4
    printf 'user=alice\nslot=2\nram=4G\nmachine=win102\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/102.conf"

    run_vm_refresh --all --yes
    exit_was 1
    said "Left to do by hand:"
    said "VM 101 uses custom hookscript local:snippets/vm150-gesperrt.sh, so vm refresh won't overwrite it."
    not_called "101 win101"
    grep -qx 'hookscript: local:snippets/vm150-gesperrt.sh' "$R/etc/pve/qemu-server/101.conf" ||
        fail "custom hookscript on VM 101 was modified"
    called "setup-vm.sh --user alice --slot 2 --ram 4G --storage local --render-address 0x6 102 win102"

    : >"$T/calls"
    run_vm_refresh 101 --yes
    exit_was 1
    said "Left to do by hand:"
    said "VM 101 uses custom hookscript local:snippets/vm150-gesperrt.sh"
    [ ! -s "$T/calls" ] || fail "single-target refresh modified custom hookscript VM: $(cat "$T/calls")"
}

# VM 101 was removed and its file stayed, and Proxmox gave 101 to a new VM of someone else's.
test_vm_refresh_leaves_a_reused_vm_id_alone() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=1\nram=8G\nmachine=win101\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    printf 'bios: ovmf\nmachine: pc-q35-11.1\nmemory: 4096\nostype: l26\n' >"$R/etc/pve/qemu-server/101.conf"
    cp "$R/etc/pve/qemu-server/101.conf" "$T/unrelated.conf"

    run_vm_refresh 101 --yes
    exit_was 1
    said "Left to do by hand:"
    said "VM 101 has neither Guesthouse's hookscript nor the GPU's words in args:"
    said "If not, remove /etc/guesthouse/proxmox/101.conf."
    [ ! -s "$T/setup-dry-runs" ] || fail "it ran setup-vm.sh --dry-run on the other VM"
    [ ! -s "$T/calls" ] || fail "it changed the other VM: $(cat "$T/calls")"
    cmp -s "$T/unrelated.conf" "$R/etc/pve/qemu-server/101.conf" || fail "the other VM's config changed"

    run_vm_refresh --all --yes
    exit_was 1
    said "VM 101 has neither Guesthouse's hookscript nor the GPU's words in args:"
    [ ! -s "$T/calls" ] || fail "--all changed the other VM: $(cat "$T/calls")"

    # Without the hookscript but with the GPU's words, it's still Guesthouse's VM.
    make_windows_vm 101 1 8
    printf 'user=alice\nslot=1\nram=8G\nmachine=win101\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/101.conf"
    sed -i '/^hookscript: /d' "$R/etc/pve/qemu-server/101.conf"
    run_vm_refresh 101 --yes
    exit_was 0
    called "setup-vm.sh --user alice --slot 1 --ram 8G --storage local --render-address 0x6 101 win101"
}

test_vm_cleanup_skips_activating_daemons_and_sanitizes_control_chars() {
    make_refresh_stand_ins
    printf 'user=alice\nslot=2\nram=6G\nmachine=win102\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/102.conf"
    printf 'user=alice\nslot=3\nram=4G\nmachine=win104\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/104.conf"
    printf 'user=alice\nslot=0\nram=4G\nmachine=win105\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/105.conf"
    printf 'user=bad\037user\nslot=1\nram=8G\037bad\nmachine=win\037sep\ndaemon_env=\n' >"$R/etc/guesthouse/proxmox/103.conf"
    printf 'guesthouse-daemon-102 activating\nguesthouse-daemon-104 deactivating\nguesthouse-daemon-105 reloading\n' \
        >"$S/active-daemons"

    run_vm_cleanup --dry-run
    exit_was 2
    said "Left to do by hand:"
    said "Warning: skipping /etc/guesthouse/proxmox/102.conf (slot 2): guesthouse-daemon-102 is activating."
    said "Warning: skipping /etc/guesthouse/proxmox/104.conf (slot 3): guesthouse-daemon-104 is deactivating."
    said "Warning: skipping /etc/guesthouse/proxmox/105.conf (slot 0): guesthouse-daemon-105 is reloading."
    said "Remove orphaned /etc/guesthouse/proxmox/103.conf (frees slot 1):"
    said "re-run"
    not_said "bad"
    not_said "win"

    run_vm_cleanup --yes
    exit_was 1
    [ -f "$R/etc/guesthouse/proxmox/102.conf" ] || fail "removed 102.conf while daemon was activating"
    [ -f "$R/etc/guesthouse/proxmox/104.conf" ] || fail "removed 104.conf while daemon was deactivating"
    [ -f "$R/etc/guesthouse/proxmox/105.conf" ] || fail "removed 105.conf while daemon was reloading"
    [ ! -e "$R/etc/guesthouse/proxmox/103.conf" ] || fail "did not remove inactive orphan 103.conf"
}
