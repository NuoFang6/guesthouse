#!/bin/bash
# run.sh sources these tests after update-tests.sh, and each starts from its made-up host. They're of
# guesthouse-pve update when it applies: without --dry-run, or with --suite, --migrate-sources or --unhold-qemu.

make_update_apply_host() {
    make_update_host
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    mv "$T/bin/dpkg" "$T/bin/dpkg.base"
    cat >"$T/bin/dpkg" <<EOF
#!/bin/sh
if [ "\$1" = --print-architecture ]; then cat "$S/arch" 2>/dev/null || echo amd64; exit 0; fi
exec "$T/bin/dpkg.base" "\$@"
EOF
    cat >"$T/bin/apt-get" <<EOF
#!/bin/sh
case " \$* " in
    *" -s "* | *" --simulate "*)
        echo "apt-get \$*" >>"$T/dry-runs"
        for word; do
            case \$word in [a-z]*=[0-9]*) [ ! -f "$S/apt-plan-exact" ] || { cat "$S/apt-plan-exact"; exit 0; } ;; esac
        done
        if [ -e "$S/post-migration" ] && [ -f "$S/apt-plan-after" ]; then
            cat "$S/apt-plan-after"
            exit \$(cat "$S/apt-sim-after-status" 2>/dev/null || echo 0)
        fi
        cat "$S/apt-plan"
        exit \$(cat "$S/apt-sim-status") ;;
esac
case "\$1" in
    update)
        echo "apt-get \$*" >>"$T/calls"
        [ ! -e "$S/update-fails" ] || exit 100
        exit 0 ;;
    install)
        echo "DEBIAN_FRONTEND=\${DEBIAN_FRONTEND:-} apt-get \$*" >>"$T/calls"
        [ ! -e "$S/install-fails" ] || exit 100
        plan="$S/apt-plan"
        [ ! -e "$S/post-migration" ] || [ ! -f "$S/apt-plan-after" ] || plan="$S/apt-plan-after"
        while IFS= read -r line; do
            case \$line in
                Inst\ *)
                    pkg=\$(printf '%s\n' "\$line" | awk '{ print \$2 }')
                    ver=\$(printf '%s\n' "\$line" | sed -n 's/.*(\([^ )]*\).*/\1/p')
                    [ -n "\$ver" ] || continue
                    grep -v "^\$pkg " "$S/packages" >"$S/packages.new" || true
                    echo "\$pkg ii \$ver" >>"$S/packages.new"
                    mv "$S/packages.new" "$S/packages"
                    if [ "\$pkg" = pve-qemu-kvm ]; then
                        [ ! -f "$S/new-qemu-devices" ] || cp "$S/new-qemu-devices" "$S/devices"
                        [ ! -e "$S/new-qemu-no-owner" ] || sed -i '/owner=/d' "$S/props-gpupv-global"
                    fi ;;
            esac
        done <"\$plan"
        exit 0 ;;
    *) echo "unexpected apt-get \$*" >>"$T/calls"; exit 1 ;;
esac
EOF
    cat >"$T/bin/apt-mark" <<EOF
#!/bin/sh
case \$1 in
    showhold) awk '\$2 == "hi" { print \$1 }' "$S/packages" ;;
    unhold)
        echo "apt-mark \$*" >>"$T/calls"
        sed -i "s/^\$2 hi /\$2 ii /" "$S/packages"
        touch "$S/post-migration" ;;
    hold)
        echo "apt-mark \$*" >>"$T/calls"
        sed -i "s/^\$2 ii /\$2 hi /" "$S/packages" ;;
    *) echo "apt-mark \$*" >>"$T/calls"; exit 1 ;;
esac
EOF
    chmod +x "$T/bin/dpkg" "$T/bin/apt-get" "$T/bin/apt-mark"
}

run_update_apply() {
    : >"$T/dry-runs"
    : >"$T/calls"
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" "$SHELL_UNDER_TEST" "$SCRIPT" update "$@" \
        >"$T/said" 2>&1 </dev/null || status=$?
}

run_update_tty() {
    local answers=$1
    shift
    : >"$T/dry-runs"
    : >"$T/calls"
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" python3 -c '
import fcntl, os, pty, select, subprocess, sys, termios
answers = sys.argv[1].split()
master, slave = pty.openpty()
def setup():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
proc = subprocess.Popen(sys.argv[2:], stdin=slave, stdout=slave, stderr=slave,
                        preexec_fn=setup, close_fds=True)
os.close(slave)
sent, out = 0, bytearray()
while True:
    r, _, _ = select.select([master], [], [], 0.2)
    if r:
        try:
            chunk = os.read(master, 4096)
        except OSError:
            break
        if not chunk:
            break
        out.extend(chunk)
        while out.count(b"Type yes:") > sent:
            os.write(master, (answers.pop(0) if answers else "").encode() + b"\n")
            sent += 1
    elif proc.poll() is not None:
        break
os.close(master)
sys.stdout.buffer.write(out)
sys.exit(proc.wait())
' "$answers" "$SHELL_UNDER_TEST" "$SCRIPT" update "$@" >"$T/said" 2>&1 || status=$?
}

test_update_dry_run_refresh_updates_only_proxmox_source() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    run_update_apply --dry-run --refresh
    exit_was 0
    called "apt-get update -o Dir::Etc::SourceList=$R/etc/apt/sources.list.d/guesthouse-gpupv.sources -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0"
    not_called "apt-get install"
    [ ! -s "$R/var/log/guesthouse-pve.log" ] || fail "dry-run --refresh wrote to the log"
    said "Read-only update plan from the local APT index."
}

test_update_apply_guards_refuse_cluster_ha_arch_pve8_and_dirty_dpkg() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"

    touch "$R/etc/pve/corosync.conf"
    run_update_apply --yes
    exit_was 1
    said "cluster"
    [ ! -s "$T/calls" ] || fail "ran commands on a cluster host"
    rm "$R/etc/pve/corosync.conf"

    mkdir -p "$R/etc/pve/ha"
    printf 'vm: 101\n\tstate started\n' >"$R/etc/pve/ha/resources.cfg"
    run_update_apply --yes
    exit_was 1
    said "HA manages VMs"
    [ ! -s "$T/calls" ] || fail "ran commands on an HA host"
    rm "$R/etc/pve/ha/resources.cfg"

    echo arm64 >"$S/arch"
    run_update_apply --yes
    exit_was 1
    said "amd64"
    rm "$S/arch"

    printf '#!/bin/sh\necho "pve-manager/8.4.14/abc (running kernel: 6.8.12-pve)"\n' >"$T/bin/pveversion"
    run_update_apply --yes
    exit_was 1
    said "Proxmox VE 9"
    printf '#!/bin/sh\necho "pve-manager/9.2.32/60a22e26 (running kernel: 7.0.14-30-pve)"\n' >"$T/bin/pveversion"

    printf 'The following packages are only half configured:\n guesthouse\n' >"$S/audit"
    run_update_apply --yes
    exit_was 1
    said "dpkg --audit"
    rm "$S/audit"

    sed -i 's/^guesthouse ii /guesthouse iF /' "$S/packages"
    run_update_apply --yes
    exit_was 1
    said "half installed"
    [ ! -s "$T/calls" ] || fail "ran commands with half-installed guesthouse"
}

test_update_apply_already_up_to_date_and_stale_daemon() {
    make_update_apply_host
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    mkdir -p "$R/sys/fs/cgroup/system.slice/guesthouse-daemon-101.service" "$R/proc/4242" "$R/proc/4243" "$R/run/qemu-server"
    echo 4242 >"$R/sys/fs/cgroup/system.slice/guesthouse-daemon-101.service/cgroup.procs"
    ln -s "/usr/libexec/guesthouse/guesthouse-daemon (deleted)" "$R/proc/4242/exe"
    echo 4243 >"$R/run/qemu-server/101.pid"
    ln -s "/usr/bin/qemu-system-x86_64 (deleted)" "$R/proc/4243/exe"
    run_update_apply --yes
    exit_was 0
    said "Already up to date. Nothing to do."
    said "VM 101 (running): running guesthouse-daemon is from an older replaced binary."
    said "VM 101 (running): running QEMU is from an older replaced binary."
    said "qm shutdown 101"
    not_called "apt-get install"
    [ ! -s "$R/var/log/guesthouse-pve.log" ] || fail "up-to-date run wrote to log"
}

test_update_apply_upgrades_packages_logs_undo_and_prints_vm_checklist() {
    make_update_apply_host
    make_windows_vm 104 0 4
    sed -i -e 's/guesthouse\.sh/guesthouse-pve.sh/' -e 's@/run/user/1000/@/run/user/1001/@g' \
        -e 's/owner=1000/owner=1001/g' "$R/etc/pve/qemu-server/104.conf"
    sed -i 's/^user=alice$/user=bob/' "$R/etc/guesthouse/proxmox/104.conf"
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Inst guesthouse-pve [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse-pve (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --yes
    exit_was 0
    grep -q -- '--no-install-recommends' "$T/dry-runs" || fail "simulation lacked --no-install-recommends"
    called "apt-get update -o Dir::Etc::SourceList=$R/etc/apt/sources.list.d/guesthouse-gpupv.sources -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0"
    grep -qx "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends guesthouse=0.20.0-1 guesthouse-pve=0.20.0-1" "$T/calls" ||
        fail "the install wasn't of exactly the simulated versions: $(grep 'apt-get install' "$T/calls")"
    grep -q -- ' install guesthouse=0.20.0-1 guesthouse-pve=0.20.0-1$' "$T/dry-runs" || fail "the exact versions weren't simulated first"
    said "exactly these versions: guesthouse 0.19.2-1 -> 0.20.0-1, guesthouse-pve 0.19.2-1 -> 0.20.0-1."
    not_said "Install these versions? Type yes:"
    not_called "--allow-downgrades"
    not_called "pve-qemu-kvm"
    not_called "qm shutdown"
    not_called "qm start"
    said "VM 102 uses a home installation"
    said "APT does not update it"
    said "/usr/share/guesthouse-pve/setup-vm.sh --user alice 102 MACHINE"
    said "--unhold-qemu"
    said "qm shutdown 101"
    said "qm start 101"
    said "/usr/share/guesthouse-pve/setup-vm.sh --user bob 104 MACHINE"
    said "qm start 104"
    grep -q 'update: start' "$R/var/log/guesthouse-pve.log" || fail "missing start in log"
    grep -q 'update: upgrade: done. To undo:' "$R/var/log/guesthouse-pve.log" || fail "missing undo in log"
    grep -q 'update: done' "$R/var/log/guesthouse-pve.log" || fail "missing done in log"
}

test_update_apply_interactive_tty_confirm_and_decline() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_tty no
    exit_was 2
    said "Go ahead? Type yes:"
    said "Stopped. Nothing was changed."
    not_called "apt-get install"
    [ ! -s "$R/var/log/guesthouse-pve.log" ] || fail "declined run logged changes"

    run_update_tty yes
    exit_was 0
    said "Go ahead? Type yes:"
    not_said "Install these versions? Type yes:"
    grep -qx "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends guesthouse=0.20.0-1" "$T/calls" ||
        fail "the install wasn't of exactly the simulated version: $(grep 'apt-get install' "$T/calls")"
    grep -q 'update: done' "$R/var/log/guesthouse-pve.log" || fail "confirmed run didn't log completion"
}

test_update_apply_refuses_removals_stock_qemu_and_native_virgl_loss() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 1 to remove and 0 not upgraded.
Remv qemu-server [9.0-1]
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --yes
    exit_was 1
    said "remove or purge packages (qemu-server)"
    not_called "apt-get install"

    sed -i 's/^pve-qemu-kvm hi /pve-qemu-kvm ii /' "$S/packages"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.4-1 download.proxmox.com:trixie [amd64])
EOF
    run_update_apply --yes
    exit_was 1
    said "without +gpupv"
    not_called "apt-get install"

    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' >"$R/etc/pve/qemu-server/144.conf"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --yes
    exit_was 1
    said "without +virgl130 or +virgl1"
    not_called "apt-get install"
}

test_update_apply_migrates_legacy_guesthouse_sources_only_when_pure() {
    make_update_apply_host
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/guesthouse/apt\nSuites: stable\nComponents: main\n' \
        >"$R/etc/apt/sources.list.d/guesthouse.sources"

    # While the desktop repository is enabled, apt could take guesthouse from it, so update refuses.
    run_update_apply --yes
    exit_was 1
    said "Refusing update: Guesthouse's desktop repository, pkg.ruxn.com/guesthouse/apt, is enabled in /etc/apt/sources.list.d/guesthouse.sources"
    said "a release not yet tested with pve-qemu-kvm"
    said "Run 'guesthouse-pve update --migrate-sources' to move /etc/apt/sources.list.d/guesthouse.sources aside first."
    [ ! -s "$T/calls" ] || fail "ran commands with the desktop repository enabled: $(cat "$T/calls")"
    [ ! -s "$R/var/log/guesthouse-pve.log" ] || fail "refused run wrote to the log"
    [ -f "$R/etc/apt/sources.list.d/guesthouse.sources" ] || fail "moved guesthouse.sources without --migrate-sources"
    run_update_apply --suite stable --dry-run
    exit_was 1
    said "Refusing update: Guesthouse's desktop repository"

    # Another file that names it too is left for the owner, also with --migrate-sources.
    printf 'deb https://pkg.ruxn.com/guesthouse/apt stable main\n' >"$R/etc/apt/sources.list.d/desktop.list"
    run_update_apply --migrate-sources --yes
    exit_was 1
    said "turn pkg.ruxn.com/guesthouse/apt off in /etc/apt/sources.list.d/desktop.list by hand, then run 'guesthouse-pve update --migrate-sources'"
    [ ! -s "$T/calls" ] || fail "ran commands with desktop.list enabled: $(cat "$T/calls")"
    [ -f "$R/etc/apt/sources.list.d/guesthouse.sources" ] || fail "moved guesthouse.sources while desktop.list stays"
    rm "$R/etc/apt/sources.list.d/desktop.list"

    run_update_apply --migrate-sources --dry-run
    exit_was 2
    said "Move /etc/apt/sources.list.d/guesthouse.sources aside"
    said "That was a dry run"
    [ -f "$R/etc/apt/sources.list.d/guesthouse.sources" ] || fail "dry-run moved guesthouse.sources"

    run_update_apply --migrate-sources --yes
    exit_was 0
    [ ! -e "$R/etc/apt/sources.list.d/guesthouse.sources" ] || fail "didn't move guesthouse.sources"
    [ -f "$R/etc/apt/sources.list.d/guesthouse.sources.guesthouse-pve.save" ] || fail "missing .save backup"
    grep -q 'update: migrate_sources: done. To undo:' "$R/var/log/guesthouse-pve.log" || fail "missing migrate_sources log"

    printf 'Types: deb\nURIs: https://pkg.ruxn.com/guesthouse/apt\nSuites: stable\nComponents: main\n\nTypes: deb\nURIs: https://deb.debian.org/debian\nSuites: trixie\nComponents: main\n' \
        >"$R/etc/apt/sources.list.d/guesthouse.sources"
    run_update_apply --migrate-sources --yes
    exit_was 1
    said "turn pkg.ruxn.com/guesthouse/apt off in /etc/apt/sources.list.d/guesthouse.sources by hand, then run update again"
    not_called "apt-get install"
    [ -f "$R/etc/apt/sources.list.d/guesthouse.sources" ] || fail "moved mixed guesthouse.sources"
}

test_update_apply_unhold_qemu_and_native_context_protection() {
    make_update_apply_host
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' >"$R/etc/pve/qemu-server/144.conf"

    run_update_apply --yes
    exit_was 0
    said "stays held to protect AMD native context on VM 144"
    not_said "--unhold-qemu"

    run_update_apply --unhold-qemu --yes
    exit_was 1
    said "Refusing --unhold-qemu: VM 144 require AMD native context"
    not_called "apt-mark unhold"

    rm "$R/etc/pve/qemu-server/144.conf"
    printf 'Package: pve-qemu-kvm\nPin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\nPin-Priority: -1\n' \
        >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    cat >"$S/apt-plan-after" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
Conf pve-qemu-kvm (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --unhold-qemu --yes
    exit_was 0
    called "apt-mark unhold pve-qemu-kvm"
    said "pve-qemu-kvm is left out of that, as it stays held until the step above."
    said "APT's plan now, after the changes above: pve-qemu-kvm 11.1.3-4+virgl1+gpupv4 -> 11.1.3-5+gpupv1."
    called "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends pve-qemu-kvm=11.1.3-5+gpupv1"
    grep -q 'Pin-Priority: 1001' "$R/etc/apt/preferences.d/guesthouse-gpupv" || fail "didn't write 1001 pin"
    [ -f "$R/etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save" ] || fail "didn't save old pin"
    said "Post-check passed:"

    # Rollback when post-unhold simulation selects stock QEMU without +gpupv.
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv4/' "$S/packages"
    rm -f "$S/post-migration" "$R/etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save"
    printf 'Package: pve-qemu-kvm\nPin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\nPin-Priority: -1\n' \
        >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    cat >"$S/apt-plan-after" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.4-1 download.proxmox.com:trixie [amd64])
EOF
    run_update_apply --unhold-qemu --yes
    exit_was 1
    said "without +gpupv"
    called "apt-mark hold pve-qemu-kvm"
    grep -q 'Pin-Priority: -1' "$R/etc/apt/preferences.d/guesthouse-gpupv" || fail "didn't restore old pin on rollback"
    not_called "apt-get install"
}

test_update_apply_post_check_fails_when_qemu_lacks_owner() {
    make_update_apply_host
    sed -i 's/^pve-qemu-kvm hi /pve-qemu-kvm ii /' "$S/packages"
    echo 0.19.2-1 >"$S/candidate"
    touch "$S/new-qemu-no-owner"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
Conf pve-qemu-kvm (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --yes
    exit_was 1
    said "post-update QEMU check failed"
    said "owner= on gpupv-global"
}

test_update_apply_suite_switch_checks_index_and_updates_sources() {
    make_update_apply_host
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: stable\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"

    rm -f "$S/repo-testing"
    run_update_apply --suite testing --yes
    exit_was 1
    said "has no testing suite yet"
    grep -qx 'Suites: stable' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "changed suite on 404"

    printf 'Package: guesthouse\nVersion: 0.20.0-1\n\nPackage: guesthouse-pve\nVersion: 0.20.0-1\n' >"$S/repo-testing"
    run_update_apply --suite testing --yes
    exit_was 0
    grep -qx 'Suites: testing' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "didn't switch to testing"
    grep -q 'update: suite: done. To undo:' "$R/var/log/guesthouse-pve.log" || fail "missing suite undo in log"
}

test_update_apply_alternate_and_duplicate_proxmox_sources() {
    make_update_apply_host
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    mv "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" "$R/etc/apt/sources.list.d/custom-proxmox.sources"

    run_update_apply --yes
    exit_was 0
    called "apt-get update -o Dir::Etc::SourceList=$R/etc/apt/sources.list.d/custom-proxmox.sources -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0"
    said "Refreshing pkg.ruxn.com/proxmox index from /etc/apt/sources.list.d/custom-proxmox.sources."

    cp "$R/etc/apt/sources.list.d/custom-proxmox.sources" "$R/etc/apt/sources.list.d/second-proxmox.sources"
    run_update_apply --yes
    exit_was 1
    said "Multiple APT files name pkg.ruxn.com/proxmox"
}

test_update_apply_allows_native_unhold_with_virgl130_candidate() {
    make_update_apply_host
    echo 0.19.2-1 >"$S/candidate"
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' >"$R/etc/pve/qemu-server/144.conf"
    qemu_policy 11.1.3-4+virgl1+gpupv4 100 11.1.3-5+gpupv2+virgl130 500 own 11.1.3-5+gpupv2+virgl130 >"$S/policy"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv2+virgl130 local:testing [amd64])
Conf pve-qemu-kvm (11.1.3-5+gpupv2+virgl130 local:testing [amd64])
EOF
    cp "$S/apt-plan" "$S/apt-plan-after"
    printf 'Package: pve-qemu-kvm\nPin: origin local\nPin-Priority: 600\n\nPackage: pve-qemu-kvm\nPin: release o=Proxmox\nPin-Priority: -1\n' \
        >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    run_update_apply --unhold-qemu --yes
    exit_was 0
    called "apt-mark unhold pve-qemu-kvm"
    called "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends pve-qemu-kvm=11.1.3-5+gpupv2+virgl130"
    # Native context host must NOT have its pin overwritten with pkg.ruxn.com/proxmox 1001 pin.
    grep -q 'Pin-Priority: 600' "$R/etc/apt/preferences.d/guesthouse-gpupv" || fail "overwrote native context host pin"
    said "Post-check passed:"
}

test_update_apply_native_local_candidate_and_missing_proxmox_pin_refused() {
    make_update_apply_host
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv5/' "$S/packages"
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' >"$R/etc/pve/qemu-server/144.conf"
    # Local held build whose policy reports itself as Candidate from /var/lib/dpkg/status only.
    cat >"$S/policy" <<'EOF'
pve-qemu-kvm:
  Installed: 11.1.3-4+virgl1+gpupv5
  Candidate: 11.1.3-4+virgl1+gpupv5
  Version table:
 *** 11.1.3-4+virgl1+gpupv5 100
        100 /var/lib/dpkg/status
     11.1.3-5+gpupv1 500
        500 https://example.invalid trixie/main amd64 Packages
EOF

    run_update_apply --yes
    exit_was 0
    said "stays held to protect AMD native context on VM 144"
    not_said "--unhold-qemu"
    not_called "apt-mark unhold"

    run_update_apply --unhold-qemu --yes
    exit_was 1
    said "Refusing --unhold-qemu: VM 144 require AMD native context"
    not_called "apt-mark unhold"

    # Even with a newer +virgl130 repo candidate, missing o=Proxmox Pin-Priority: -1 must refuse.
    qemu_policy 11.1.3-4+virgl1+gpupv5 100 11.1.3-5+gpupv2+virgl130 500 own 11.1.3-5+gpupv2+virgl130 >"$S/policy"
    printf 'Package: pve-qemu-kvm\nPin: origin local\nPin-Priority: 600\n' >"$R/etc/apt/preferences.d/guesthouse-gpupv"

    run_update_apply --yes
    exit_was 0
    said "stays held to protect AMD native context on VM 144"
    not_said "--unhold-qemu"

    run_update_apply --unhold-qemu --yes
    exit_was 1
    said "Refusing --unhold-qemu: VM 144 require AMD native context"
    said "o=Proxmox"
    not_called "apt-mark unhold"
}

test_update_apply_downgrade_passes_allow_downgrades_only_when_needed() {
    make_update_apply_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-5+gpupv1/' "$S/packages"
    qemu_policy 11.1.3-5+gpupv1 100 11.1.3-4+gpupv2 1001 own 11.1.3-4+gpupv2 >"$S/policy"
    echo 0.19.2-1 >"$S/candidate"
    printf 'Package: guesthouse\nVersion: 0.19.2-1\n\nPackage: pve-qemu-kvm\nVersion: 11.1.3-4+gpupv2\n' >"$S/repo-stable"

    # Direct downgrade plan clearly labels downgraded package and passes --allow-downgrades.
    cat >"$S/apt-plan" <<'EOF'
0 upgraded, 0 newly installed, 1 downgraded, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-5+gpupv1] (11.1.3-4+gpupv2 pkg.ruxn.com:stable [amd64])
Conf pve-qemu-kvm (11.1.3-4+gpupv2 pkg.ruxn.com:stable [amd64])
EOF
    run_update_apply --yes
    exit_was 0
    said "--allow-downgrades, includes downgrade), exactly these versions: pve-qemu-kvm 11.1.3-5+gpupv1 -> 11.1.3-4+gpupv2 (downgrade)."
    called "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends --allow-downgrades pve-qemu-kvm=11.1.3-4+gpupv2"
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-5+gpupv1/' "$S/packages"
    : >"$R/var/log/guesthouse-pve.log"

    run_update_apply --dry-run --suite stable
    exit_was 2
    said "(downgrade)"
    said "and ask again before installing exactly those versions."

    # Switching to stable whose post-migration simulation downgrades pve-qemu-kvm passes --allow-downgrades.
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    cat >"$S/apt-plan-after" <<'EOF'
0 upgraded, 0 newly installed, 1 downgraded, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-5+gpupv1] (11.1.3-4+gpupv2 pkg.ruxn.com:stable [amd64])
Conf pve-qemu-kvm (11.1.3-4+gpupv2 pkg.ruxn.com:stable [amd64])
EOF
    # Trigger post-migration plan on suite switch by making apt-get update touch post-migration.
    sed -i "s|update)|update)\n        touch \"$S/post-migration\"|" "$T/bin/apt-get"
    run_update_apply --suite stable --yes
    exit_was 0
    said "APT's plan now, after the changes above: pve-qemu-kvm 11.1.3-5+gpupv1 -> 11.1.3-4+gpupv2 (downgrade)."
    called "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends --allow-downgrades pve-qemu-kvm=11.1.3-4+gpupv2"
}

test_update_apply_migrate_sources_refuses_without_proxmox_repo() {
    make_update_apply_host
    rm -f "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/guesthouse/apt\nSuites: stable\nComponents: main\n' \
        >"$R/etc/apt/sources.list.d/guesthouse.sources"
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"

    run_update_apply --migrate-sources --yes
    exit_was 1
    said "Refusing update: Guesthouse's desktop repository"
    said "Run 'guesthouse-pve host' first to configure pkg.ruxn.com/proxmox."
    [ ! -s "$T/calls" ] || fail "ran commands without pkg.ruxn.com/proxmox: $(cat "$T/calls")"
    [ -f "$R/etc/apt/sources.list.d/guesthouse.sources" ] || fail "moved guesthouse.sources without pkg.ruxn.com/proxmox"
    [ ! -e "$R/etc/apt/sources.list.d/guesthouse.sources.guesthouse-pve.save" ] || fail "created backup without proxmox repo"
}

test_update_apply_refuses_qemu_utils_and_hardens_checklist() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 1 newly installed, 0 to remove and 0 not upgraded.
Inst qemu-utils (1:10.0.0+ds-1 debian:trixie [amd64])
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --yes
    exit_was 1
    said "qemu-utils"
    not_called "apt-get install"

    # Checklist: omit setup-vm.sh refresh hints for native-context and custom-hook-without-conf VMs;
    # keep independent home-daemon reminder even when QEMU and guesthouse-pve also update.
    sed -i 's/^pve-qemu-kvm hi /pve-qemu-kvm ii /' "$S/packages"
    qemu_policy 11.1.3-4+virgl1+gpupv4 100 11.1.3-5+gpupv2+virgl130 1001 own 11.1.3-5+gpupv2+virgl130 >"$S/policy"
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' >"$R/etc/pve/qemu-server/144.conf"
    make_windows_vm 105 3 4
    sed -i 's/guesthouse\.sh/site-hook.sh/' "$R/etc/pve/qemu-server/105.conf"
    rm -f "$R/etc/guesthouse/proxmox/105.conf"
    cat >"$S/apt-plan" <<'EOF'
3 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Inst guesthouse-pve [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv2+virgl130 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse-pve (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf pve-qemu-kvm (11.1.3-5+gpupv2+virgl130 pkg.ruxn.com:testing [amd64])
EOF
    run_update_apply --yes
    exit_was 0
    ! grep -Eq 'setup-vm\.sh.* 144 ' "$T/said" || fail "printed setup-vm.sh hint for native-context VM 144"
    ! grep -Eq 'setup-vm\.sh.* 105 ' "$T/said" || fail "printed setup-vm.sh hint for custom-hook VM 105"
    said "VM 102 (running): uses a home installation; APT did not update"
}

# After the sources change, APT's new plan is shown with its versions and asked for again, and a no puts back
# what the run changed.
test_update_apply_asks_again_after_the_sources_change() {
    make_update_apply_host
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: stable\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    printf 'Package: guesthouse\nVersion: 0.20.0-1\n\nPackage: guesthouse-pve\nVersion: 0.20.0-1\n' >"$S/repo-testing"
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    cat >"$S/apt-plan-after" <<'EOF'
2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Inst guesthouse-pve [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse-pve (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    # apt-get update reads the new suite, so the next simulation answers from apt-plan-after.
    sed -i "s|update)|update)\n        touch \"$S/post-migration\"|" "$T/bin/apt-get"

    run_update_tty "yes no" --suite testing
    exit_was 2
    said "From the index as it is now, before those changes, APT changes none of them."
    said "APT's plan now, after the changes above: guesthouse 0.19.2-1 -> 0.20.0-1, guesthouse-pve 0.19.2-1 -> 0.20.0-1."
    said "Install these versions? Type yes:"
    said "Stopped. Nothing was installed, and what this run changed was put back."
    not_called "apt-get install"
    grep -qx 'Suites: stable' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite stayed switched after a no"
    grep -q 'update: suite: rolled back' "$R/var/log/guesthouse-pve.log" || fail "the log lacks the suite put back"

    rm -f "$S/post-migration"
    run_update_tty "yes yes" --suite testing
    exit_was 0
    said "Install these versions? Type yes:"
    grep -qx "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --only-upgrade --no-install-recommends guesthouse=0.20.0-1 guesthouse-pve=0.20.0-1" "$T/calls" ||
        fail "the install wasn't of exactly the versions asked for: $(grep 'apt-get install' "$T/calls")"
    grep -qx 'Suites: testing' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "didn't switch to testing"
}

# The index can move on while the question is on screen. Then apt can't install exactly what was shown, and
# nothing is installed: no apt-get install runs, and a suite switched for it goes back.
test_update_apply_refuses_when_the_index_moves_before_the_install() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    echo "E: Version '0.20.0-1' for 'guesthouse' was not found" >"$S/apt-plan-exact"
    run_update_apply --yes
    exit_was 1
    said "Refusing update: APT would no longer install exactly the versions shown above"
    not_called "apt-get install"
    grep -q "update: APT's plan changed before the install, stopping" "$R/var/log/guesthouse-pve.log" || fail "the log lacks the stop"

    printf 'Package: guesthouse\nVersion: 0.20.0-1\n\nPackage: guesthouse-pve\nVersion: 0.20.0-1\n' >"$S/repo-stable"
    run_update_apply --suite stable --yes
    exit_was 1
    said "Refusing update: APT would no longer install exactly the versions shown above"
    not_called "apt-get install"
    grep -qx 'Suites: testing' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite stayed switched after the refusal"
}

# A failed install names dpkg's own recovery, as qemu does, and a suite switched for it goes back.
test_update_apply_names_dpkg_recovery_when_the_install_fails() {
    make_update_apply_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    touch "$S/install-fails"
    run_update_apply --yes
    exit_was 1
    called "apt-get install -y --no-remove --only-upgrade --no-install-recommends guesthouse=0.20.0-1"
    said "apt-get install failed (exit 100), and apt says why above."
    said "dpkg --configure -a finishes what dpkg left half done, and dpkg --audit says what's left."
    said "Then run guesthouse-pve update again, or check. /var/log/guesthouse-pve.log says what was done."
    grep -q 'update: upgrade: failed (exit 100)' "$R/var/log/guesthouse-pve.log" || fail "the log lacks the failure"

    printf 'Package: guesthouse\nVersion: 0.20.0-1\n\nPackage: guesthouse-pve\nVersion: 0.20.0-1\n' >"$S/repo-stable"
    run_update_apply --suite stable --yes
    exit_was 1
    said "dpkg --configure -a finishes what dpkg left half done"
    said "Rolled back suite."
    grep -qx 'Suites: testing' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite stayed switched after the failure"
}

# A no to the plan after the hold is lifted puts the hold and the pin back, and says so when that fails.
test_update_apply_puts_the_hold_back_after_a_no_and_says_when_it_cannot() {
    make_update_apply_host
    printf '%s\n' "$HOST_PIN" >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    echo 0.19.2-1 >"$S/candidate"
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    cat >"$S/apt-plan-after" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
Conf pve-qemu-kvm (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
EOF
    run_update_tty "yes no" --unhold-qemu
    exit_was 2
    said "APT's plan now, after the changes above: pve-qemu-kvm 11.1.3-4+virgl1+gpupv4 -> 11.1.3-5+gpupv1."
    said "Stopped. Nothing was installed, and what this run changed was put back."
    called "apt-mark hold pve-qemu-kvm"
    not_called "apt-get install"
    grep -q '^pve-qemu-kvm hi ' "$S/packages" || fail "the hold wasn't put back"
    ! grep -q 'Pin-Priority: 1001' "$R/etc/apt/preferences.d/guesthouse-gpupv" || fail "the pin wasn't put back"

    rm -f "$S/post-migration"
    cat >"$T/bin/apt-mark" <<EOF
#!/bin/sh
case \$1 in
    showhold) awk '\$2 == "hi" { print \$1 }' "$S/packages" ;;
    unhold) sed -i "s/^\$2 hi /\$2 ii /" "$S/packages"; touch "$S/post-migration" ;;
    *) echo "apt-mark \$*" >>"$T/calls"; exit 1 ;;
esac
EOF
    run_update_tty "yes no" --unhold-qemu
    exit_was 2
    said "Rollback of unhold_qemu failed"
    said "Stopped. Nothing was installed. Putting back what this run changed failed in part, as said above."
    not_said "what this run changed was put back"
}
