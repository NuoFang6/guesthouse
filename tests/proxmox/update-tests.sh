#!/bin/bash
# run.sh sources these tests and gives each a made-up Proxmox host.

make_update_host() {
    local share=$R/usr/share/guesthouse-pve snippets=$R/var/lib/vz/snippets
    local package=$R/usr/libexec/guesthouse home=$R/home/alice/.local/lib/guesthouse/current
    mkdir -p "$share" "$snippets" "$package" "$R/etc/apt/sources.list.d" "$R/var/lib/apt/lists" "$R/var/log"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    printf '%s\n' "$QEMU_PIN" >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    touch "$R/var/lib/apt/lists/pkg.ruxn.com_proxmox_dists_testing_InRelease"
    install -m 0755 "$REPO/packaging/proxmox/hookscript.sh" "$share/hookscript.sh"
    install -m 0755 "$REPO/packaging/proxmox/hookscript-snippet.sh" "$share/hookscript-snippet.sh"
    install -m 0755 "$share/hookscript-snippet.sh" "$snippets/guesthouse-pve.sh"
    install -m 0755 "$share/hookscript.sh" "$snippets/guesthouse.sh"
    printf 'bob:x:1001:1001::/home/bob:/bin/bash\n' >>"$R/etc/passwd"
    printf 'version=0.19.2\n' >"$package/RELEASE"
    for daemon in "$package/guesthouse-daemon" "$home/guesthouse-daemon"; do
        printf '#!/bin/sh\necho "guesthouse-daemon $*" >>"%s"\n' "$T/calls" >"$daemon"
        chmod +x "$daemon"
    done
    sed -i -e 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv4/' \
        -e 's/^libvirglrenderer1 .*/libvirglrenderer1 hi 1.3.0-1+amd1/' "$S/packages"
    printf 'guesthouse ii 0.19.2-1\nguesthouse-pve ii 0.19.2-1\n' >>"$S/packages"
    qemu_policy 11.1.3-4+virgl1+gpupv4 100 11.1.3-5+gpupv1 1001 own 11.1.3-5+gpupv1 >"$S/policy"
    printf '101\n102\n' >"$S/running"
    printf 'dir: local\n\tpath /var/lib/vz\n\tcontent snippets\n' >"$R/etc/pve/storage.cfg"
    : >"$S/apt-plan"
    echo 0 >"$S/apt-sim-status"

    sed -i -e 's/guesthouse\.sh/guesthouse-pve.sh/' -e 's@/run/user/1000/@/run/user/1001/@g' \
        -e 's/owner=1000/owner=1001/g' "$R/etc/pve/qemu-server/101.conf"
    sed -i 's/^user=alice$/user=bob/' "$R/etc/guesthouse/proxmox/101.conf"
    make_windows_vm 102 2 6
    make_windows_vm 103 3 6
    sed -i 's/guesthouse\.sh/site-hook.sh/' "$R/etc/pve/qemu-server/103.conf"
    printf '#!/bin/sh\necho "site hook $*" >>"%s"\n# private-hook-marker\n' "$T/calls" >"$snippets/site-hook.sh"
    chmod +x "$snippets/site-hook.sh"
    sed -i 's/^daemon_env=.*/daemon_env=GUESTHOUSE_TOKEN=private-daemon-marker/' \
        "$R/etc/guesthouse/proxmox/103.conf"
    sed -i '/^args:/ s/$/ -smbios type=1,serial=private-qemu-marker/' "$R/etc/pve/qemu-server/103.conf"

    mv "$T/bin/dpkg-query" "$T/bin/dpkg-query.base"
    cat >"$T/bin/dpkg-query" <<EOF
#!/bin/sh
if [ "\$1" = -S ]; then
    [ "\$2" = /usr/libexec/guesthouse/guesthouse-daemon ] || exit 1
    printf 'guesthouse: %s\n' "\$2"
else
    exec "$T/bin/dpkg-query.base" "\$@"
fi
EOF
    cat >"$T/bin/apt-cache" <<EOF
#!/bin/sh
for pkg; do :; done
case \$pkg in
    pve-qemu-kvm) cat "$S/policy" ;;
    guesthouse | guesthouse-pve)
        candidate=\$(cat "$S/candidate")
        printf '%s:\n  Installed: 0.19.2-1\n  Candidate: %s\n  Version table:\n     %s 500\n' "\$pkg" "\$candidate" "\$candidate"
        printf '%s\n' '        500 https://private-apt-marker@example.invalid/proxmox testing/main amd64 Packages' ;;
    libvirglrenderer1)
        printf '%s\n' 'libvirglrenderer1:' '  Installed: 1.3.0-1+amd1' '  Candidate: 1.3.0-1+amd1' ;;
    *) printf '%s:\n  Installed: (none)\n  Candidate: (none)\n' "\$pkg" ;;
esac
EOF
    cat >"$T/bin/apt-get" <<EOF
#!/bin/sh
case " \$* " in
    *" -s "* | *" --simulate "*) ;;
    *) echo "apt-get \$*" >>"$T/calls"; exit 1 ;;
esac
case " \$* " in
    *" install "*) ;;
    *) echo "unexpected apt-get \$*" >>"$T/calls"; exit 1 ;;
esac
echo "apt-get \$*" >>"$T/dry-runs"
cat "$S/apt-plan"
exit \$(cat "$S/apt-sim-status")
EOF
    cat >"$T/bin/apt-mark" <<EOF
#!/bin/sh
case \$1 in
    showhold) awk '\$2 == "hi" { print \$1 }' "$S/packages" ;;
    *) echo "apt-mark \$*" >>"$T/calls"; exit 1 ;;
esac
EOF
    cat >"$T/bin/qm" <<EOF
#!/bin/sh
case \$1 in
    config) sed '/^\[/,\$d' "$R/etc/pve/qemu-server/\$2.conf" ;;
    status) grep -qx "\$2" "$S/running" && echo 'status: running' || echo 'status: stopped' ;;
    *) echo "qm \$*" >>"$T/calls"; exit 1 ;;
esac
EOF
    cat >"$T/bin/pvesm" <<EOF
#!/bin/sh
case "\$1:\$2" in
    path:local:snippets/*) echo "/var/lib/vz/snippets/\${2#*/}" ;;
    path:*) exit 1 ;;
    *) echo "pvesm \$*" >>"$T/calls"; exit 1 ;;
esac
EOF
    local command
    for command in systemctl systemd-run reboot shutdown wget apt; do
        printf '#!/bin/sh\necho "%s $*" >>"%s"\nexit 1\n' "$command" "$T/calls" >"$T/bin/$command"
    done
    chmod +x "$T/bin/"*
}

run_update() {
    tar --sort=name -cf "$T/before.tar" -C "$T" root state || fail "couldn't snapshot the made-up host"
    : >"$T/dry-runs"
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" "$SHELL_UNDER_TEST" "$SCRIPT" update "$@" \
        >"$T/said" 2>&1 </dev/null || status=$?
    tar --sort=name -cf "$T/after.tar" -C "$T" root state || fail "couldn't snapshot the made-up host after update"
    cmp -s "$T/before.tar" "$T/after.tar" || fail "the made-up host's files or package state changed"
    [ ! -s "$T/calls" ] || fail "it called a mutating command: $(cat "$T/calls")"
    [ ! -s "$T/reads" ] || fail "it contacted a repository instead of using the local APT index"
    ! grep -Eq 'private-(apt|hook|daemon|qemu)-marker' "$T/said" || fail "it exposed private fixture data"
    not_said 'secret-vm-name'
}

update_said() {
    grep -Eiq -- "$1" "$T/said" || fail "the update report didn't show $2"
}

update_section() {
    awk -v heading="$1" '
        $0 ~ heading { in_section = 1; print; next }
        /^[^[:space:]]/ { in_section = 0 }
        in_section { print }
    ' "$T/said"
}

update_package_said() {
    local package=$1
    update_section "^$package([[:space:]:]|$)" |
        grep -Ei -- "$2" >/dev/null || fail "the $package report didn't show $3"
}

update_vm_said() {
    local vmid=$1
    update_section "^VM[[:space:]]+$vmid([[:space:]:]|$)" |
        grep -Ei -- "$2" >/dev/null || fail "VM $vmid's report didn't show $3"
}

update_vm_did_not_say() {
    local vmid=$1
    ! update_section "^VM[[:space:]]+$vmid([[:space:]:]|$)" |
        grep -Ei -- "$2" >/dev/null || fail "VM $vmid's report incorrectly showed $3"
}

test_update_reports_the_apt_plan_and_mixed_vm_installations() {
    make_update_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
Reading package lists...
The following NEW packages will be installed:
  libguesthouse-test1
The following packages will be upgraded:
  guesthouse guesthouse-pve
2 upgraded, 1 newly installed, 0 to remove and 1 not upgraded.
Inst libguesthouse-test1 (1.2-1 pkg.ruxn.com:testing [amd64])
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Inst guesthouse-pve [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf libguesthouse-test1 (1.2-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse-pve (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    run_update --dry-run
    exit_was 0
    [ -s "$T/dry-runs" ] || fail "it didn't simulate the APT plan"
    update_package_said pve-qemu-kvm 'hold|held' 'the QEMU hold'
    update_package_said pve-qemu-kvm '11\.1\.3-4\+virgl1\+gpupv4' 'the installed local build'
    update_package_said pve-qemu-kvm 'candidate.*11\.1\.3-5\+gpupv1' 'the newer candidate'
    # An explicit install request could override the hold.
    ! grep -Eq ' pve-qemu-kvm([[:space:]:=]|$)| --ignore-hold([[:space:]]|$)' "$T/dry-runs" ||
        fail "the APT simulation didn't respect the QEMU hold"
    for package in guesthouse guesthouse-pve; do
        update_package_said "$package" '0\.19\.2-1' 'the installed version'
        update_package_said "$package" 'candidate.*0\.20\.0-1' 'the candidate version'
    done
    update_said 'libguesthouse-test1.*1\.2-1' 'the dependency and its version from the actual APT plan'
    update_vm_said 101 '/usr/libexec/guesthouse|daemon.*(deb|package)' 'the package daemon'
    update_vm_said 101 'hook.*(package|wrapper)|/usr/share/guesthouse-pve/hookscript\.sh' 'the package hook'
    update_vm_said 101 '(updat|upgrad|replac).*daemon.*0\.20\.0-1' 'the planned daemon replacement'
    update_vm_said 101 '(updat|upgrad|replac).*hook.*0\.20\.0-1' 'the planned hook replacement'
    update_vm_said 101 '(replacement|change|update|upgrade).*(stop.*start|restart)' \
        'that a running VM needs a controlled stop and start to pick up the changes'
    update_vm_said 102 '\.local/lib/guesthouse|daemon.*(home|user)' 'the home daemon'
    update_vm_said 102 '(leaves|keeps).*home daemon|home daemon.*(unchanged|unaffected|stays)' \
        'that this update leaves the home daemon in place'
    update_vm_said 102 '(leaves|keeps).*(copy|copied).*hook|(copy|copied).*hook.*(unchanged|unaffected|stays)' \
        'that this update leaves the independent hook copy in place'
    update_vm_said 102 'no (vm )?restart (needed|required)|restart.*unnecessary' 'that this plan requires no restart'
    update_vm_said 103 'hook.*(unknown|unclear|custom|unrecognized|unrecognised|unverified)' 'uncertain hook provenance'
    update_vm_said 103 'daemon.*(unknown|unclear|cannot|can.t|unverified)' 'why the foreign hook does not prove a daemon source'
    update_vm_did_not_say 103 'next daemon:.*(debian package|home installation)' 'a known daemon source for a custom hook'
    update_vm_said 103 '(restart|stop.*start).*(unknown|unclear|uncertain)' 'that the restart impact is uncertain'
    for vmid in 101 102 103; do
        update_vm_said "$vmid" 'qemu.*(hold|held)|(hold|held).*qemu' 'that the plan keeps the held QEMU'
        update_vm_did_not_say "$vmid" '(replac|updat|upgrad).*qemu.*11\.1\.3-5\+gpupv1' 'a replacement for the held QEMU'
    done
}

test_update_follows_the_home_daemon_link_to_the_package() {
    make_update_host
    ln -srf "$R/usr/libexec/guesthouse/guesthouse-daemon" "$R/home/alice/.local/lib/guesthouse/current/guesthouse-daemon"
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Conf guesthouse (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    run_update --dry-run
    exit_was 0
    update_vm_said 102 'updates the configured package daemon to guesthouse 0\.20\.0-1' 'the updated target of the home daemon link'
    update_vm_said 102 'controlled Proxmox stop/start' 'the scheduled restart of a running VM to load the updated daemon'
}

test_update_succeeds_when_packages_are_current() {
    make_update_host
    echo 0.19.2-1 >"$S/candidate"
    policy 11.1.3-4
    echo '0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.' >"$S/apt-plan"
    run_update --dry-run
    exit_was 0
    update_said '0 upgraded|up.to.date|nothing.*(change|upgrade|install)|no.*(changes|upgrades)' 'that no changes are due'
    update_vm_said 101 'no (vm )?restart (needed|required)|restart.*unnecessary' 'that this plan requires no restart'
}

test_update_reports_an_incomplete_apt_simulation() {
    make_update_host
    echo 0.20.0-1 >"$S/candidate"
    cat >"$S/apt-plan" <<'EOF'
2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
EOF
    # A partial plan is unusable even if APT exits successfully.
    for apt_status in 100 0; do
        echo "$apt_status" >"$S/apt-sim-status"
        run_update --dry-run
        [ "$status" -ne 0 ] || fail "it accepted an incomplete plan when APT exited $apt_status"
        [ -s "$T/dry-runs" ] || fail "it didn't simulate the APT plan"
        update_said '(apt|plan|simulat).*(fail|incomplete|could not|cannot|can.t|unavailable)' \
            'that the simulated plan failed or was incomplete'
        update_vm_said 101 '(effect|restart|new start).*(unknown|unclear|uncertain|incomplete)' \
            'that the VM impact is unknown'
        update_vm_did_not_say 101 '(updat|upgrad|replac).*daemon.*0\.20\.0-1' \
            'a confirmed daemon replacement from the partial plan'
    done
}

test_update_requires_dry_run_and_rejects_apply_options() {
    make_update_host
    echo 0.20.0-1 >"$S/candidate"
    run_update
    [ "$status" -ne 0 ] || fail "it accepted update without --dry-run"
    said --dry-run
    [ ! -s "$T/dry-runs" ] || fail "it ran APT without --dry-run"
    run_update --dry-run --yes
    [ "$status" -ne 0 ] || fail "it accepted --yes"
    update_said 'unsupported|not supported|only.*option|unknown option|unexpected option|--yes' \
        'that applying updates is unsupported'
    [ ! -s "$T/dry-runs" ] || fail "it ran APT with an unsupported option"
}

test_update_distinguishes_private_virgl_from_the_system_library() {
    make_update_host
    echo 0.20.0-1 >"$S/candidate"
    sed -i 's/^libvirglrenderer1 hi /libvirglrenderer1 ii /;
        s/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+gpupv4+virgl130~test1/' "$S/packages"
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' >"$R/etc/pve/qemu-server/144.conf"
    cat >"$S/apt-plan" <<'EOF'
2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst guesthouse [0.19.2-1] (0.20.0-1 pkg.ruxn.com:testing [amd64])
Inst libvirglrenderer1 [1.3.0-1+amd1] (1.3.0-2+amd1 local:testing [amd64])
EOF
    run_update --dry-run
    exit_was 0
    update_vm_said 144 'private virglrenderer.*updated with the QEMU package' 'how the library bundled in QEMU is updated'
    update_vm_said 144 'no restart required' 'that a system library upgrade does not affect the private renderer'

    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv4/' "$S/packages"
    run_update --dry-run
    exit_was 0
    update_vm_said 144 'replaces virglrenderer with 1\.3\.0-2\+amd1' 'the planned system library upgrade'
    update_vm_did_not_say 144 'private virglrenderer' 'a bundled renderer for the legacy build'
}

test_update_warns_when_replacement_lacks_native_context_marker() {
    make_update_host
    echo 0.19.2-1 >"$S/candidate"
    sed -i 's/^pve-qemu-kvm hi /pve-qemu-kvm ii /' "$S/packages"
    printf 'vga: virtio-gl\n[PENDING]\nargs: -global driver=virtio-vga-gl,property=drm_native_context,value=yes\n' \
        >"$R/etc/pve/qemu-server/144.conf"
    printf 'vga: virtio-gl\n[snapshot]\nargs: -global virtio-vga-gl.drm_native_context=on\n' \
        >"$R/etc/pve/qemu-server/145.conf"
    cat >"$S/apt-plan" <<'EOF'
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst pve-qemu-kvm [11.1.3-4+virgl1+gpupv4] (11.1.3-5+gpupv1 pkg.ruxn.com:testing [amd64])
EOF
    run_update --dry-run
    exit_was 0
    update_vm_said 144 'replacement QEMU lacks a known AMD native context build marker' 'the incompatible QEMU replacement'
    not_said 'VM 145:'
}
