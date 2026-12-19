#!/bin/bash
# The tests of packaging/proxmox/guesthouse-pve.sh qemu, and of what check says of the QEMU it puts in.
# run.sh reads this file in and runs them with its own, on the same made-up hosts. It isn't run on its own.
# shellcheck disable=SC2154

run_qemu() {
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" "$SHELL_UNDER_TEST" "$SCRIPT" qemu "$@" >"$T/said" 2>&1 </dev/null || status=$?
}

HOST_PIN='Package: pve-qemu-kvm
Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm
Pin-Priority: -1'
QEMU_PIN='Package: pve-qemu-kvm
Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm
Pin-Priority: 1001

Package: pve-qemu-kvm
Pin: release o=Proxmox
Pin-Priority: -1'
APT_HOOK_CONF_TEXT='DPkg::Pre-Install-Pkgs { "/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh || { test ! -e /usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh && cat >/dev/null; }"; };
DPkg::Tools::Options::/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh::Version "2";'

# A host as host leaves it, with Proxmox's own QEMU, 11.1.3-4: pkg.ruxn.com/proxmox's testing in host's
# file, host's pin and the key. apt's dry run of pve-qemu-kvm takes testing's +gpupv2, which has what
# setup-vm.sh writes, and installing it puts in its QEMU and the policy with the 1001 pin.
make_qemu_host() {
    b=$T/bin
    mkdir -p "$R/etc/apt/sources.list.d" "$R/etc/apt/keyrings" "$R/usr/share/guesthouse-pve" "$R/var/log" "$S/new"
    install -m 0755 "$REPO/packaging/proxmox/guesthouse-pve-apt-hook.sh" "$R/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh"
    printf 'made-up key %s\n' "$(cat "$S/key")" >"$R/etc/apt/keyrings/ruxn-pkg.gpg"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    printf '%s\n' "$HOST_PIN" >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4/' "$S/packages"
    printf 'name "virtio-net-pci", bus PCI\n' >"$S/devices"
    rm -f "$S"/props-*
    printf 'name "vmbus-bridge"\nname "hv-timesync"\nname "gpupv-global"\nname "gpupv-vgpu"\nname "gpupv-render"\n' >"$S/new/devices"
    qemu_properties "$S/new"
    echo d1590ce062ca6e8c >"$S/new/patches"
    qemu_policy 11.1.3-4 500 11.1.3-4+gpupv2 -1 >"$S/policy"
    qemu_policy 11.1.3-4+gpupv2 1001 11.1.3-4 -1 >"$S/new/policy"
    printf 'Inst pve-qemu-kvm [11.1.3-4] (11.1.3-4+gpupv2 ruxn labs:testing [amd64])\nConf pve-qemu-kvm (11.1.3-4+gpupv2 ruxn labs:testing [amd64])\n' >"$S/qemu-sim"
    echo 0 >"$S/qemu-sim-status"
    : >"$S/running"
    mv "$b/apt-get" "$b/apt-get.host"
    # Anything for pve-qemu-kvm: a dry run says qemu-sim, and an install puts in what Inst names, with the QEMU
    # and policy in new. Anything else goes to host's apt-get.
    cat >"$b/apt-get" <<EOF
#!/bin/sh
case " \$* " in
    *" pve-qemu-kvm "*) ;;
    *" update "*) if [ -e "$S/update-fails" ]; then echo "apt-get \$*" >>"$T/calls"; echo "E: The repository has no Release file."; exit 100; fi
        exec "$b/apt-get.host" "\$@" ;;
    *) exec "$b/apt-get.host" "\$@" ;;
esac
if [ "\$1" = -s ]; then
    echo "apt-get \$*" >>"$T/dry-runs"
    cat "$S/qemu-sim"
    exit \$(cat "$S/qemu-sim-status")
fi
echo "apt-get \$*" >>"$T/calls"
# install-fails says before (nothing changes), after (dpkg put it in, then apt failed) or after-half (its
# script failed, so dpkg has it half configured).
fails=\$(cat "$S/install-fails" 2>/dev/null)
if [ "\$fails" = before ]; then echo "E: Could not get lock /var/lib/dpkg/lock-frontend."; exit 100; fi
new=\$(sed -n 's/^Inst pve-qemu-kvm .*(\([^ ]*\) .*/\1/p' "$S/qemu-sim")
grep -v '^pve-qemu-kvm ' "$S/packages" >"$S/packages.new"
echo "pve-qemu-kvm ii \$new" >>"$S/packages.new"
mv "$S/packages.new" "$S/packages"
cp "$S/new/devices" "$S/devices"
cp "$S/new/policy" "$S/policy"
cp "$S/new/patches" "$S/patches-pve-qemu-kvm"
for f in "$S/new"/props-*; do cp "\$f" "$S/\${f##*/}"; done
case \$fails in
    after) echo "E: Sub-process /usr/bin/dpkg returned an error code (1)"; exit 100 ;;
    after-half) sed -i 's/^pve-qemu-kvm ii /pve-qemu-kvm iF /' "$S/packages"; echo "E: Sub-process /usr/bin/dpkg returned an error code (1)"; exit 100 ;;
esac
EOF
    cat >"$b/apt-mark" <<EOF
#!/bin/sh
echo "apt-mark \$*" >>"$T/calls"
[ "\$1" != unhold ] || sed -i 's/^pve-qemu-kvm hi /pve-qemu-kvm ii /' "$S/packages"
[ "\$1" != hold ] || sed -i 's/^pve-qemu-kvm ii /pve-qemu-kvm hi /' "$S/packages"
EOF
    cat >"$b/qm" <<EOF
#!/bin/sh
[ "\$1" = status ] || exit 2
grep -qx "\$2" "$S/running" && echo "status: running" || echo "status: stopped"
EOF
    chmod +x "$b"/*
}

# apt-cache policy's words for pve-qemu-kvm: the installed version and its priority, and another with its own.
# The installed one is in a repository too, unless the fifth word is own. apt's candidate is the installed one,
# unless the sixth word names another.
qemu_policy() {
    from='        500 https://example.invalid trixie/main amd64 Packages'
    [ "${5:-}" != own ] || from='        100 /var/lib/dpkg/status'
    cat <<EOF
pve-qemu-kvm:
  Installed: $1
  Candidate: ${6:-$1}
  Version table:
 *** $1 $2
$from
        100 /var/lib/dpkg/status
     $3 $4
        500 https://example.invalid trixie/main amd64 Packages
EOF
}

# The order of the steps, as the log has them.
logged_in_order() {
    order=$(sed -n 's/^[0-9-]* [0-9:]* \([a-z_]*\): done\..*/\1/p' "$R/var/log/guesthouse-pve.log" | tr '\n' ' ')
    [ "$order" = "$1" ] || fail "the steps ran as: $order"
}

test_qemu_on_a_host_that_has_run_does_nothing() {
    run_qemu --yes
    exit_was 0
    said "pve-qemu-kvm 11.1.3-4+gpupv1 has the GPU-PV devices and what setup-vm.sh gives them, and a hold keeps it, so it stays as it is."
    said "apt-mark unhold pve-qemu-kvm, then qemu again"
    said "Nothing to do."
    [ ! -e "$T/reads" ] || fail "it read an index"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_qemu_plans_the_repository_s_build_in_a_dry_run_and_changes_nothing() {
    make_qemu_host
    before=$(cd "$T" && find root state -exec stat -c '%n %s %Y %a' {} + | sort | sha256sum)
    run_qemu --dry-run
    exit_was 2
    said "- pve-qemu-kvm 11.1.3-4 lacks: vmbus-bridge, hv-timesync, gpupv-global, gpupv-vgpu, gpupv-render."
    said " 1. Write /etc/apt/preferences.d/guesthouse-gpupv anew: pve-qemu-kvm from pkg.ruxn.com/proxmox at 1001"
    said "host's pin there, which keeps the repository's out at -1, is kept as /etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save."
    said "To undo: mv /etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save /etc/apt/preferences.d/guesthouse-gpupv."
    said " 2. Write /etc/apt/apt.conf.d/90guesthouse-pve: guard pve-qemu-kvm updates against stock Proxmox builds without GPU-PV."
    said "To undo: rm /etc/apt/apt.conf.d/90guesthouse-pve."
    said " 3. apt-get update, then apt-get install --no-remove --allow-downgrades pve-qemu-kvm, from testing, once a dry run of it removes nothing. testing's newest is 11.1.3-4+gpupv2."
    said "To undo: with the steps above undone, apt-get update, then apt-get install --allow-downgrades pve-qemu-kvm=11.1.3-4."
    not_said " 4."
    said "That was a dry run, so nothing was changed."
    after=$(cd "$T" && find root state -exec stat -c '%n %s %Y %a' {} + | sort | sha256sum)
    [ "$before" = "$after" ] || fail "the host's files changed"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    grep -qx 'curl https://pkg.ruxn.com/proxmox/dists/testing/main/binary-amd64/Packages' "$T/reads" || fail "it didn't read testing's index"
}

test_qemu_puts_the_build_in_and_a_second_run_does_nothing() {
    make_qemu_host
    printf 'args: -global virtio-vga-gl.drm_native_context=off\n[old]\nargs: -global virtio-vga-gl.drm_native_context=on\n' >"$R/etc/pve/qemu-server/144.conf"
    run_qemu --yes
    exit_was 0
    called "apt-get update"
    grep -qxF "apt-get -s install --no-remove --allow-downgrades pve-qemu-kvm" "$T/dry-runs" || fail "no dry run of apt"
    called "apt-get install -y --no-remove --allow-downgrades pve-qemu-kvm"
    not_called "apt-mark"
    said "apt's dry run changes pve-qemu-kvm from 11.1.3-4 to 11.1.3-4+gpupv2, and removes nothing."
    said "Done. pve-qemu-kvm 11.1.3-4+gpupv2 has the GPU-PV devices and what setup-vm.sh gives them, from the patches d1590ce062ca6e8c."
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$QEMU_PIN" ] || fail "the pin is $(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save")" = "$HOST_PIN" ] || fail "host's pin isn't kept"
    [ "$(cat "$R/etc/apt/apt.conf.d/90guesthouse-pve")" = "$APT_HOOK_CONF_TEXT" ] || fail "the apt hook is $(cat "$R/etc/apt/apt.conf.d/90guesthouse-pve" 2>/dev/null)"
    grep -q 'Suites: testing' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite changed"
    grep -q 'Guesthouse-Patches d1590ce062ca6e8c' "$R/var/log/guesthouse-pve.log" || fail "the log lacks the patches"
    logged_in_order "qemu_pin apt_hook qemu_package "
    : >"$T/calls"
    rm -f "$T/reads"
    run_qemu --yes
    exit_was 0
    said "pve-qemu-kvm 11.1.3-4+gpupv2 has the GPU-PV devices and what setup-vm.sh gives them, and a pin keeps it, at 1001."
    said "Nothing to do."
    [ ! -s "$T/calls" ] || fail "the second run ran: $(cat "$T/calls")"
    [ ! -e "$T/reads" ] || fail "the second run read the index"
    run_check
    said "ok       pve-qemu-kvm: 11.1.3-4+gpupv2, with the GPU-PV devices."
    said "ok       pve-qemu-kvm, kept: A pin keeps it, at priority 1001."
}

test_qemu_adds_the_key_and_the_source_where_host_hasnt() {
    make_qemu_host
    rm "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" "$R/etc/apt/preferences.d/guesthouse-gpupv" "$R/etc/apt/keyrings/ruxn-pkg.gpg"
    run_qemu --suite testing --yes
    exit_was 0
    said "Put Guesthouse's signing key, 80BE19F31995110352B875E22425E7C41C3ACA45"
    said "Add pkg.ruxn.com/proxmox, testing, in /etc/apt/sources.list.d/guesthouse-gpupv.sources, as host adds it."
    said "Write /etc/apt/preferences.d/guesthouse-gpupv: pve-qemu-kvm from pkg.ruxn.com/proxmox at 1001"
    said "To undo: rm /etc/apt/preferences.d/guesthouse-gpupv, or while the source stays, host's pin at -1 in its place"
    logged_in_order "key qemu_sources qemu_pin apt_hook qemu_package "
    [ "$(cat "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources")" = "$(printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg')" ] ||
        fail "the sources are $(cat "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources")"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$QEMU_PIN" ] || fail "the pin is $(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")"
    [ ! -e "$R/etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save" ] || fail "it kept a pin that wasn't there"
}

test_qemu_stops_on_stable_before_its_first_set() {
    make_qemu_host
    rm "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" "$S/repo-stable"
    run_qemu --yes
    exit_was 2
    said "pkg.ruxn.com/proxmox has no stable yet, and apt update would fail at it. It gets one once a build has run on a card with a Guesthouse release, as one set. --suite testing takes each build the night it's made"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin changed"
}

test_qemu_stops_when_the_suite_has_no_pve_qemu_kvm() {
    make_qemu_host
    printf 'Package: guesthouse\nVersion: 0.11.0-1\n' >"$S/repo-testing"
    run_qemu --yes
    exit_was 2
    said "pkg.ruxn.com/proxmox's testing has no pve-qemu-kvm yet. It gets one the night after Proxmox's next pve-qemu-kvm"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_qemu_stops_when_the_repository_cant_be_reached() {
    make_qemu_host
    touch "$S/offline"
    run_qemu --dry-run
    exit_was 2
    said "pkg.ruxn.com/proxmox couldn't be reached, to see what testing has. Is the host online?"
}

test_qemu_takes_the_hold_off_a_build_of_one_s_own_that_lacks_owner() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+gpupv1/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S" without-owner
    qemu_policy 11.1.3-4+gpupv1 100 11.1.3-4 500 own >"$S/policy"
    sed -i 's/\[11.1.3-4\]/[11.1.3-4+gpupv1]/' "$S/qemu-sim"
    run_qemu --yes
    exit_was 0
    said "- pve-qemu-kvm 11.1.3-4+gpupv1 lacks: owner= on gpupv-global, owner= on gpupv-vgpu."
    said "Take the hold off pve-qemu-kvm, as apt can't change a held package"
    said "To undo: apt-mark hold pve-qemu-kvm."
    said "To undo: apt-get install --allow-downgrades ./FILE, the package of 11.1.3-4+gpupv1, which no repository here has."
    called "apt-mark unhold pve-qemu-kvm"
    logged_in_order "qemu_pin apt_hook unhold qemu_package "
    grep -q '^pve-qemu-kvm ii 11.1.3-4+gpupv2$' "$S/packages" || fail "the package is $(grep pve-qemu-kvm "$S/packages")"
}

test_qemu_says_when_apt_goes_down_to_the_suite_s_build() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+virgl1+gpupv1/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S" without-owner
    sed -i 's/\[11.1.3-4\]/[11.1.3-4+virgl1+gpupv1]/' "$S/qemu-sim"
    run_qemu --yes
    exit_was 0
    said "testing's newest is 11.1.3-4+gpupv2. That's lower than 11.1.3-4+virgl1+gpupv1, and apt goes down to it."
    said "apt's dry run changes pve-qemu-kvm from 11.1.3-4+virgl1+gpupv1 to 11.1.3-4+gpupv2, a lower version, and removes nothing."
}

test_qemu_pins_a_build_with_everything_that_nothing_keeps() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+gpupv2/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S"
    qemu_policy 11.1.3-4+gpupv2 100 11.1.4-1 500 >"$S/policy"
    : >"$S/qemu-sim"
    run_qemu --yes
    exit_was 0
    said "- pve-qemu-kvm 11.1.3-4+gpupv2 has the GPU-PV devices, and no hold or pin keeps it from Proxmox's next one."
    said "apt has nothing other than 11.1.3-4+gpupv2 for it here, and that has what it needs, so nothing is installed."
    not_called "apt-get install"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$QEMU_PIN" ] || fail "the pin is $(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")"
}

test_qemu_changes_the_suite_only_when_told() {
    make_qemu_host
    run_qemu --dry-run
    said "from testing"
    not_said "Change /etc/apt/sources.list.d/guesthouse-gpupv.sources"
    run_qemu --suite stable --yes
    exit_was 0
    said "Change /etc/apt/sources.list.d/guesthouse-gpupv.sources from testing to stable. Guesthouse's package follows it too"
    said "To undo: put back Suites: testing in /etc/apt/sources.list.d/guesthouse-gpupv.sources, then apt-get update."
    grep -q 'Suites: stable' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite is still testing"
    grep -qx 'curl https://pkg.ruxn.com/proxmox/dists/stable/main/binary-amd64/Packages' "$T/reads" || fail "it didn't read stable's index"
    # With everything in and pinned, --suite still changes the suite and asks apt again.
    : >"$T/calls"
    run_qemu --suite testing --dry-run
    exit_was 2
    said "Change /etc/apt/sources.list.d/guesthouse-gpupv.sources from stable to testing."
    not_said "Write /etc/apt/preferences.d"
    said "apt-get update, then apt-get install --no-remove --allow-downgrades pve-qemu-kvm, from testing"
}

# As apt answers with --no-remove: no Remv, the packages it would remove, an error, and 100.
apt_would_remove() {
    cat >"$S/qemu-sim" <<'EOF'
The following packages will be REMOVED:
  proxmox-ve pve-manager qemu-server
The following packages will be DOWNGRADED:
  pve-qemu-kvm
0 upgraded, 0 newly installed, 1 downgraded, 3 to remove and 0 not upgraded.
E: Packages need to be removed but remove is disabled.
EOF
    echo 100 >"$S/qemu-sim-status"
}

test_qemu_puts_everything_back_when_apt_would_remove_something() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+gpupv1/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S" without-owner
    qemu_policy 11.1.3-4+gpupv1 100 11.1.3-4 500 own >"$S/policy"
    cp "$R/etc/apt/preferences.d/guesthouse-gpupv" "$T/pin-before"
    apt_would_remove
    run_qemu --suite stable --yes
    exit_was 1
    said "  proxmox-ve pve-manager qemu-server"
    said "apt would have to remove those for it, and --no-remove refuses that, so it isn't installed."
    said "That failed, so I've stopped, and what this run changed before it goes back, last first."
    said "  Suites: testing in /etc/apt/sources.list.d/guesthouse-gpupv.sources again."
    not_called "apt-get install"
    called "apt-mark unhold pve-qemu-kvm"
    called "apt-mark hold pve-qemu-kvm"
    grep -q '^pve-qemu-kvm hi 11.1.3-4+gpupv1$' "$S/packages" || fail "the hold isn't back: $(grep pve-qemu-kvm "$S/packages")"
    cmp -s "$R/etc/apt/preferences.d/guesthouse-gpupv" "$T/pin-before" || fail "the pin is $(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")"
    [ ! -e "$R/etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save" ] || fail "the .save is left"
    grep -q 'Suites: testing' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite stays changed"
    [ "$(grep -c 'apt-get update' "$T/calls")" = 2 ] || fail "apt-get update ran $(grep -c 'apt-get update' "$T/calls") times"
    grep -q 'qemu_pin: put back' "$R/var/log/guesthouse-pve.log" || fail "the log doesn't say the pin went back"
    grep -q 'apt dry run: E: Packages need to be removed' "$R/var/log/guesthouse-pve.log" || fail "the log lacks the dry run"
}

test_qemu_puts_back_what_it_added_when_apt_get_update_fails() {
    make_qemu_host
    rm "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" "$R/etc/apt/preferences.d/guesthouse-gpupv" "$R/etc/apt/keyrings/ruxn-pkg.gpg"
    touch "$S/update-fails"
    run_qemu --suite testing --yes
    exit_was 1
    said "The key stays in /etc/apt/keyrings/ruxn-pkg.gpg."
    [ ! -e "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" ] || fail "the source it added is left"
    [ ! -e "$R/etc/apt/preferences.d/guesthouse-gpupv" ] || fail "the pin it added is left"
    [ -f "$R/etc/apt/keyrings/ruxn-pkg.gpg" ] || fail "the key went"
    said "apt-get update failed. Run it again once the sources work."
}

test_qemu_installs_nothing_that_lacks_gpu_pv() {
    make_qemu_host
    printf 'Inst pve-qemu-kvm [11.1.3-4] (11.1.4-1 Proxmox:trixie [amd64])\n' >"$S/qemu-sim"
    run_qemu --yes
    exit_was 1
    said "apt would take pve-qemu-kvm 11.1.4-1, which has no GPU-PV devices, so it isn't installed."
    not_called "apt-get install"
}

test_qemu_says_so_when_the_build_it_got_still_lacks_something() {
    make_qemu_host
    qemu_properties "$S/new" without-owner
    run_qemu --yes
    exit_was 1
    said "pve-qemu-kvm 11.1.3-4+gpupv2 is installed, and its QEMU still lacks: owner= on gpupv-global, owner= on gpupv-vgpu."
    said "A VM that setup-vm.sh sets up won't start with it. Wait for a newer build in testing"
    not_said "Done."
}

test_qemu_names_the_vms_with_the_gpu_that_run() {
    make_qemu_host
    make_windows_vm 102 2 8
    echo 'args: -device virtio-net-pci' >"$R/etc/pve/qemu-server/103.conf"
    printf '101\n103\n' >"$S/running"
    run_qemu --yes
    exit_was 0
    said "VMs that run keep the QEMU they started with until they're next started. VM 101 runs with the GPU now."
    said "VM 101 still runs on the QEMU it started with. A stop and start takes the new one, or qm reboot."
}

test_qemu_refuses_the_repository_for_native_context() {
    make_qemu_host
    printf 'args: -fw_cfg name=opt/guesthouse/amd-mode,string=native\nvga: virtio-gl\n' >"$R/etc/pve/qemu-server/144.conf"
    run_qemu --dry-run
    exit_was 2
    said "VM 144 requires AMD native context"
    not_said "Write /etc/apt/preferences.d"
    run_qemu --yes
    exit_was 2
    said "--private-virgl"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin changed"
}

test_qemu_rechecks_native_context_after_planning() {
    make_qemu_host
    mv "$T/bin/curl" "$T/bin/curl.base"
    cat >"$T/bin/curl" <<EOF
#!/bin/sh
printf 'args: -global virtio-vga-gl.drm_native_context=on\n' >"$R/etc/pve/qemu-server/144.conf"
exec "$T/bin/curl.base" "\$@"
EOF
    chmod +x "$T/bin/curl"
    run_qemu --yes
    exit_was 2
    said "VM 144 requires AMD native context"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin changed"
}

test_qemu_keeps_the_hold_for_pending_native_context_even_without_owner() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv1/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S" without-owner
    printf 'vga: virtio-gl\n[PENDING]\nargs: -global virtio-vga-gl.drm_native_context=on\n' >"$R/etc/pve/qemu-server/144.conf"
    run_qemu --yes --suite stable
    exit_was 2
    said "VM 144 requires AMD native context"
    said "owner= on gpupv-global"
    not_said "Take the hold off"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    grep -q '^Suites: testing$' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite changed"
}

test_qemu_needs_a_hold_to_keep_the_private_build_for_native_context() {
    make_qemu_host
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S"
    printf 'args: -device virtio-vga-gl,drm_native_context=true,blob=on\n' >"$R/etc/pve/qemu-server/144.conf"
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+gpupv4+virgl130~test1/' "$S/packages"
    run_qemu --yes
    exit_was 2
    said "VM 144 requires AMD native context"
    sed -i 's/^pve-qemu-kvm ii /pve-qemu-kvm hi /' "$S/packages"
    run_qemu --yes
    exit_was 0
    said "Keep the hold for AMD native context on VM 144."
    not_said "apt-mark unhold"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_check_native_context_verifies_qemu_loads_private_virgl_with_amd() {
    local directory=$R/usr/lib/x86_64-linux-gnu/pve-qemu-kvm
    mkdir -p "$directory"
    sed -i '/^libvirglrenderer1 /d; s/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+gpupv4+virgl130~test1/' "$S/packages"
    printf 'vga: virtio-gl\nargs: -global virtio-vga-gl.drm_native_context=on\n' >"$R/etc/pve/qemu-server/144.conf"
    cat >"$T/bin/ldd" <<EOF
#!/bin/sh
[ "\$1" = "$R/usr/bin/qemu-system-x86_64" ] || exit 1
printf '\tlibvirglrenderer.so.1 => %s (0x1234)\n' "\$(cat "$S/loaded-virgl")"
EOF
    chmod +x "$T/bin/ldd"

    printf '%s\n' "$R/usr/lib/x86_64-linux-gnu/libvirglrenderer.so.1" >"$S/loaded-virgl"
    printf 'amdgpu_ccmd_bo_va_op\n' >"$directory/libvirglrenderer.so.1"
    run_check
    exit_was 1
    said "failed   VM 144: QEMU does not resolve its private virglrenderer."

    printf '%s\n' "$directory/libvirglrenderer.so.1" >"$S/loaded-virgl"
    printf 'virtio-gpu\n' >"$directory/libvirglrenderer.so.1"
    run_check
    exit_was 1
    said "failed   VM 144: A Linux guest on AMD's native context, with virglrenderer 1.3.0, built without AMD's part."

    printf 'amdgpu_ccmd_bo_va_op\n' >"$directory/libvirglrenderer.so.1"
    run_check
    exit_was 0
    said "ok       VM 144: A Linux guest on AMD's native context, with QEMU's private virglrenderer 1.3.0 and AMD's part."
}

test_qemu_leaves_a_repository_file_that_is_off_by_hand() {
    make_qemu_host
    printf 'Enabled: no\n' >>"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    run_qemu --yes
    exit_was 1
    said "/etc/apt/sources.list.d/guesthouse-gpupv.sources is there, but has pkg.ruxn.com/proxmox off or doesn't name it."
    said "So nothing is done now."
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_qemu_takes_the_repository_from_another_file() {
    make_qemu_host
    rm "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    printf 'deb [signed-by=/etc/apt/keyrings/ruxn-pkg.gpg] https://pkg.ruxn.com/proxmox testing main\n' >"$R/etc/apt/sources.list.d/mine.list"
    run_qemu --suite stable --yes
    exit_was 0
    said "/etc/apt/sources.list.d/mine.list names pkg.ruxn.com/proxmox already. It's left as it is, and apt takes pve-qemu-kvm from what it names, testing. --suite changes nothing there."
    [ ! -e "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" ] || fail "it added the source twice"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$QEMU_PIN" ] || fail "no pin"
}

test_qemu_stops_with_the_enterprise_repository_and_no_subscription() {
    make_qemu_host
    printf 'Types: deb\nURIs: https://enterprise.proxmox.com/debian/pve\nSuites: trixie\nComponents: pve-enterprise\n' >"$R/etc/apt/sources.list.d/pve-enterprise.sources"
    run_qemu --dry-run
    exit_was 2
    said "host --no-subscription turns it off and adds pve-no-subscription"
}

test_qemu_refuses_a_suite_it_does_not_know() {
    run_qemu --suite unstable
    exit_was 2
    said "--suite takes stable or testing, not unstable."
}

test_check_names_a_build_without_owner_and_points_to_qemu() {
    qemu_properties "$S" without-owner
    run_check
    exit_was 1
    said "failed   pve-qemu-kvm: 11.1.3-4+gpupv1, but its QEMU lacks: owner= on gpupv-global, owner= on gpupv-vgpu."
    said "packaging/proxmox/guesthouse-pve.sh qemu puts in a newer build from pkg.ruxn.com/proxmox"
}

test_check_points_proxmox_s_own_qemu_to_qemu() {
    make_qemu_host
    run_check
    exit_was 1
    said "failed   pve-qemu-kvm: 11.1.3-4, Proxmox's own, which has no GPU-PV devices."
    said "packaging/proxmox/guesthouse-pve.sh qemu puts in the build from pkg.ruxn.com/proxmox, with a pin that keeps it."
}

test_check_with_the_pin_says_the_suite_brings_proxmox_s_newest() {
    unhold
    qemu_policy 11.1.3-4+gpupv1 1001 11.1.4-1 -1 >"$S/policy"
    run_check
    exit_was 0
    said "ok       pve-qemu-kvm, kept: A pin keeps it, at priority 1001."
    said "warning  pve-qemu-kvm, Proxmox's newest: Proxmox has 11.1.4-1, and this build is of 11.1.3-4."
    said "With the pin, apt upgrade brings pkg.ruxn.com/proxmox's build of it once the suite has one."
}

test_qemu_with_suite_only_changes_the_suite_of_a_held_build_with_everything() {
    make_qemu_host
    printf 'args: -global virtio-vga-gl.drm_native_context=on\n' >"$R/etc/pve/qemu-server/144.conf"
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv3/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S"
    qemu_policy 11.1.3-4+virgl1+gpupv3 100 11.1.3-4 500 own >"$S/policy"
    run_qemu --suite stable --yes
    exit_was 0
    said "and a hold keeps it, so it stays as it is, and only the suite changes."
    not_said "apt-mark unhold"
    said "Change /etc/apt/sources.list.d/guesthouse-gpupv.sources from testing to stable."
    said "apt-get update, so apt reads stable. It installs nothing."
    not_said "Write /etc/apt/preferences.d"
    not_called "apt-mark"
    not_called "apt-get install"
    called "apt-get update"
    grep -q 'Suites: stable' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" || fail "the suite didn't change"
    grep -q '^pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv3$' "$S/packages" || fail "the build changed"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin changed"
}

test_qemu_stops_where_there_is_no_pve_qemu_kvm() {
    make_qemu_host
    sed -i '/^pve-qemu-kvm /d' "$S/packages"
    run_qemu --yes
    exit_was 2
    said "pve-qemu-kvm isn't installed, and Proxmox VE has it from the start. Put one back with apt install pve-qemu-kvm, then run this again."
    not_said "apt-get remove"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_qemu_and_check_stop_at_a_half_installed_pve_qemu_kvm() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm iF 11.1.3-4+gpupv4/' "$S/packages"
    run_qemu --yes
    exit_was 2
    said "pve-qemu-kvm 11.1.3-4+gpupv4 is half installed: dpkg has it as iF. dpkg --configure -a finishes it"
    not_said "apt-get remove"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    run_check
    said "failed   pve-qemu-kvm: 11.1.3-4+gpupv4, half installed: dpkg has it as iF."
    not_said "It isn't installed."
}

test_qemu_stops_when_dpkg_has_a_package_half_done() {
    make_qemu_host
    printf 'The following packages are only half configured, probably due to problems\nconfiguring them the first time.\n kaputt               x\n\n' >"$S/audit"
    run_qemu --yes
    exit_was 2
    said "dpkg has packages here that aren't fully installed: kaputt. dpkg --configure -a finishes them"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_qemu_and_check_stop_when_qemu_does_not_start() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+virgl1+gpupv3/' "$S/packages"
    touch "$S/qemu-broken"
    run_qemu --yes
    exit_was 2
    said "/usr/bin/qemu-system-x86_64 -device help ended with 127 and listed no devices, so what it lacks isn't known, and nothing is changed."
    not_said "Take the hold off"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    grep -q '^pve-qemu-kvm hi ' "$S/packages" || fail "the hold went"
    run_check
    said "failed   pve-qemu-kvm: 11.1.3-4+virgl1+gpupv3, but /usr/bin/qemu-system-x86_64 -device help ended with 127 and listed no devices, so its devices can't be checked."
}

test_qemu_puts_back_when_apt_fails_before_dpkg_changes_anything() {
    make_qemu_host
    echo before >"$S/install-fails"
    run_qemu --yes
    exit_was 1
    said "That failed, so I've stopped, and what this run changed before it goes back, last first."
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin is $(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")"
    grep -q '^pve-qemu-kvm ii 11.1.3-4$' "$S/packages" || fail "the package is $(grep pve-qemu-kvm "$S/packages")"
}

test_qemu_keeps_the_pin_when_dpkg_put_the_build_in_before_apt_failed() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm hi 11.1.3-4+gpupv1/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S" without-owner
    qemu_policy 11.1.3-4+gpupv1 100 11.1.3-4 500 own >"$S/policy"
    sed -i 's/\[11.1.3-4\]/[11.1.3-4+gpupv1]/' "$S/qemu-sim"
    echo after >"$S/install-fails"
    run_qemu --yes
    exit_was 1
    said "pve-qemu-kvm is 11.1.3-4+gpupv2 now, where it was 11.1.3-4+gpupv1, as dpkg has put it in before apt's run failed. So what ran before stays, the pin among it, and keeps it."
    said "apt's error above is of what came after it."
    not_said "goes back"
    not_called "apt-mark hold"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$QEMU_PIN" ] || fail "the pin went back"
}

test_qemu_keeps_the_pin_when_the_build_s_own_script_failed() {
    make_qemu_host
    echo after-half >"$S/install-fails"
    run_qemu --yes
    exit_was 1
    said "pve-qemu-kvm is 11.1.3-4+gpupv2 now, where it was 11.1.3-4"
    said "dpkg has it as iF, half done. dpkg --configure -a finishes it"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$QEMU_PIN" ] || fail "the pin went back"
}

test_qemu_puts_back_when_apt_has_nothing_for_a_qemu_that_lacks_something() {
    make_qemu_host
    : >"$S/qemu-sim"
    run_qemu --yes
    exit_was 1
    said "apt has nothing other than 11.1.3-4 for it here, which lacks: vmbus-bridge"
    said "That failed, so I've stopped, and what this run changed before it goes back, last first."
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin stayed"
    not_said "Wait for a newer build"
}

test_qemu_keeps_a_repository_file_of_other_words_that_is_on() {
    make_qemu_host
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\nArchitectures: amd64\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    cp "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" "$T/sources-before"
    run_qemu --yes
    exit_was 0
    said "/etc/apt/sources.list.d/guesthouse-gpupv.sources is there and differs from docs/proxmox.md's. It's left as it is, and apt takes pve-qemu-kvm from what it names, testing."
    cmp -s "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources" "$T/sources-before" || fail "the file changed"
}

test_qemu_keeps_an_old_save_and_names_the_new_one() {
    make_qemu_host
    echo old >"$R/etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save"
    run_qemu --dry-run
    exit_was 2
    grep -Eq 'is kept as /etc/apt/preferences.d/guesthouse-gpupv\.guesthouse-pve\.[0-9]{14}\.save\.' "$T/said" || fail "it didn't name a .save with the time"
    grep -Eq 'To undo: mv /etc/apt/preferences.d/guesthouse-gpupv\.guesthouse-pve\.[0-9]{14}\.save /etc/apt/preferences.d/guesthouse-gpupv\.' "$T/said" || fail "the undo doesn't name it"
}

test_qemu_leaves_an_enterprise_list_file_by_hand() {
    make_qemu_host
    echo 'deb https://enterprise.proxmox.com/debian/pve trixie pve-enterprise' >"$R/etc/apt/sources.list.d/pve-enterprise.list"
    run_qemu --dry-run
    exit_was 2
    said "A .list file is changed by hand: put a # before its line"
    not_said "host --no-subscription"
}

test_qemu_leaves_two_suites_of_the_repository_by_hand() {
    make_qemu_host
    printf 'deb [signed-by=/etc/apt/keyrings/ruxn-pkg.gpg] https://pkg.ruxn.com/proxmox stable main\n' >"$R/etc/apt/sources.list.d/mine.list"
    run_qemu --yes
    exit_was 1
    said "The sources name pkg.ruxn.com/proxmox with more than one suite, stable testing, in /etc/apt/sources.list.d/mine.list /etc/apt/sources.list.d/guesthouse-gpupv.sources."
    said "So nothing is done now."
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    [ "$(cat "$R/etc/apt/preferences.d/guesthouse-gpupv")" = "$HOST_PIN" ] || fail "the pin changed"
}

test_qemu_and_check_say_when_the_pin_puts_another_build_in_place_of_one_s_own() {
    make_qemu_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+virgl1+gpupv3/' "$S/packages"
    cp "$S/new/devices" "$S/devices"
    qemu_properties "$S"
    printf '%s\n' "$QEMU_PIN" >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    cat >"$S/policy" <<'EOF'
pve-qemu-kvm:
  Installed: 11.1.3-4+virgl1+gpupv3
  Candidate: 11.1.3-4+gpupv2
  Version table:
 *** 11.1.3-4+virgl1+gpupv3 100
        100 /var/lib/dpkg/status
     11.1.3-4+gpupv2 1001
        500 https://pkg.ruxn.com/proxmox testing/main amd64 Packages
     11.1.3-4 -1
        500 http://download.proxmox.com/debian/pve trixie/pve-no-subscription amd64 Packages
EOF
    run_qemu --yes
    exit_was 0
    said "A pin keeps pve-qemu-kvm to builds with GPU-PV, and apt upgrade puts in 11.1.3-4+gpupv2 in its place."
    not_said "a pin keeps it, at"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    run_check
    said "note     pve-qemu-kvm, kept: A pin keeps pve-qemu-kvm to builds with GPU-PV, and apt upgrade puts in 11.1.3-4+gpupv2 in its place."
    not_said "at priority 100"

    printf 'args: -global driver=virtio-vga-gl,property=drm_native_context,value=on\n' >"$R/etc/pve/qemu-server/144.conf"
    run_qemu --yes
    exit_was 2
    said "Check existing apt pins before upgrading."
    not_said "Nothing to do."
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

# What qemu checks QEMU for is what setup-vm.sh always writes, read from the words it checks.
test_qemu_checks_the_properties_setup_vm_writes() {
    : >"$T/said"
    want=$(sed -n '/^check_gpu_words() {/,/^}/p' "$REPO/packaging/proxmox/setup-vm.sh" |
        sed -n 's/.*-e "-device \([a-z-]*\),\([^"]*\)".*/\1 \2/p' |
        while read -r name words; do
            printf '%s\n' "$words" | sed 's/([^)]*)?//g' | tr ',' '\n' | sed -n "s/^\([a-z-]*\)=.*/$name.\1/p"
        done | sort | tr '\n' ' ')
    have=$(sed -n "/^QEMU_PROPERTIES='/,/'\$/p" "$SCRIPT" | sed -e "s/^QEMU_PROPERTIES='//" -e "s/'\$//" | tr ' ' '\n' | grep . | sort | tr '\n' ' ')
    [ -n "$want" ] || fail "it found no words in setup-vm.sh"
    [ "$want" = "$have" ] || fail "setup-vm.sh writes $want and qemu checks $have"
}

# host's pin from before, at 100, is host's too, and qemu keeps it beside its own as it keeps that one.
test_qemu_knows_hosts_pin_from_before() {
    make_qemu_host
    printf 'Package: pve-qemu-kvm\nPin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\nPin-Priority: 100\n' >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    run_qemu --dry-run
    exit_was 2
    said "host's pin from before there, at 100, is kept as /etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save."
}

# Where no other source has pve-qemu-kvm and no pin keeps the repository's out, apt upgrade takes it, and
# check says so.
test_check_says_when_apt_upgrade_would_take_the_repositorys_qemu() {
    make_qemu_host
    qemu_policy 11.1.3-4 100 11.1.3-4+gpupv2 100 own 11.1.3-4+gpupv2 >"$S/policy"
    run_check
    said "warning  pve-qemu-kvm, kept: apt upgrade puts in 11.1.3-4+gpupv2 in its place, though qemu wasn't asked."
    qemu_policy 11.1.3-4 500 11.1.3-4+gpupv2 -1 >"$S/policy"
    run_check
    not_said "though qemu wasn't asked"
}

test_qemu_no_apt_hook_skips_the_apt_guard() {
    make_qemu_host
    run_qemu --no-apt-hook --dry-run
    exit_was 2
    not_said "/etc/apt/apt.conf.d/90guesthouse-pve"
    run_qemu --no-apt-hook --yes
    exit_was 0
    [ ! -e "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "it wrote 90guesthouse-pve despite --no-apt-hook"
    logged_in_order "qemu_pin qemu_package "
}

test_qemu_keeps_an_existing_apt_hook_file() {
    make_qemu_host
    mkdir -p "$R/etc/apt/apt.conf.d"
    echo '// site custom hook' >"$R/etc/apt/apt.conf.d/90guesthouse-pve"
    run_qemu --yes
    exit_was 0
    not_said "Write /etc/apt/apt.conf.d/90guesthouse-pve"
    [ "$(cat "$R/etc/apt/apt.conf.d/90guesthouse-pve")" = '// site custom hook' ] || fail "it overwrote existing 90guesthouse-pve"
    logged_in_order "qemu_pin qemu_package "
}

test_qemu_rolls_back_apt_hook_on_install_failure() {
    make_qemu_host
    echo before >"$S/install-fails"
    run_qemu --yes
    exit_was 1
    [ ! -e "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "90guesthouse-pve was left behind after rollback"
    grep -q 'apt_hook: put back' "$R/var/log/guesthouse-pve.log" || fail "the log does not record apt_hook rollback"
}

test_qemu_skips_apt_hook_when_hook_script_is_not_installed() {
    make_qemu_host
    rm -f "$R/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh"
    run_qemu --yes
    exit_was 0
    said "/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh isn't installed"
    [ ! -e "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "it wrote 90guesthouse-pve without the hook script present"
    logged_in_order "qemu_pin qemu_package "
}
