#!/bin/bash
# Tests for packaging/proxmox/guesthouse-pve-status.py and packaging/proxmox/guesthouse-pve-apt-hook.sh.
# Sourced by tests/proxmox/run.sh on the same made-up hosts. Not run on its own.
# shellcheck disable=SC2154

STATUS_SCRIPT=$REPO/packaging/proxmox/guesthouse-pve-status.py
HOOK_SCRIPT=$REPO/packaging/proxmox/guesthouse-pve-apt-hook.sh
STATUS_NOW=1797638400  # 2026-12-19T00:00:00Z

make_status_host() {
    local share=$R/usr/share/guesthouse-pve snippets=$R/var/lib/vz/snippets
    local package=$R/usr/libexec/guesthouse home=$R/home/alice/.local/lib/guesthouse/current
    mkdir -p "$share" "$snippets" "$package" "$R/etc/apt/sources.list.d" "$R/etc/apt/apt.conf.d" \
        "$R/var/lib/apt/lists" "$R/var/log" "$R/run/qemu-server" "$R/sys/fs/cgroup/system.slice"
    install -m 0755 "$REPO/packaging/proxmox/hookscript.sh" "$share/hookscript.sh"
    install -m 0755 "$REPO/packaging/proxmox/hookscript-snippet.sh" "$share/hookscript-snippet.sh"
    install -m 0755 "$HOOK_SCRIPT" "$share/guesthouse-pve-apt-hook.sh"
    install -m 0755 "$share/hookscript-snippet.sh" "$snippets/guesthouse-pve.sh"
    install -m 0755 "$share/hookscript.sh" "$snippets/guesthouse.sh"

    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\n' \
        >"$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    printf '%s\n' "$QEMU_PIN" >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    printf '%s\n' "$APT_HOOK_CONF_TEXT" >"$R/etc/apt/apt.conf.d/90guesthouse-pve"
    cat >"$R/var/lib/apt/lists/pkg.ruxn.com_proxmox_dists_testing_InRelease" <<'EOF'
-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA256

Origin: ruxn labs
Suite: testing
Valid-Until: Fri, 25 Dec 2026 00:00:00 UTC
-----BEGIN PGP SIGNATURE-----
fake
-----END PGP SIGNATURE-----
EOF

    printf 'bob:x:1001:1001::/home/bob:/bin/bash\n' >>"$R/etc/passwd"
    for daemon in "$package/guesthouse-daemon" "$home/guesthouse-daemon"; do
        printf '#!/bin/sh\nexit 0\n' >"$daemon"
        chmod +x "$daemon"
    done
    sed -i -e 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+gpupv5/' "$S/packages"
    printf 'guesthouse ii 0.22.0-1\nguesthouse-pve ii 0.22.0-1\n' >>"$S/packages"
    cat >"$S/policy" <<'EOF'
pve-qemu-kvm:
  Installed: 11.1.3-4+gpupv5
  Candidate: 11.1.3-4+gpupv5
  Version table:
 *** 11.1.3-4+gpupv5 1001
        500 https://pkg.ruxn.com/proxmox testing/main amd64 Packages
        100 /var/lib/dpkg/status
     11.1.3-4 -1
        500 http://download.proxmox.com/debian/pve trixie/pve-no-subscription amd64 Packages
EOF
    echo 0.22.0-1 >"$S/gh-candidate"
    : >"$S/running"
    : >"$S/paused"

    sed -i -e 's/guesthouse\.sh/guesthouse-pve.sh/' -e 's@/run/user/1000/@/run/user/1001/@g' \
        -e 's/owner=1000/owner=1001/g' "$R/etc/pve/qemu-server/101.conf"
    sed -i 's/^user=alice$/user=bob/' "$R/etc/guesthouse/proxmox/101.conf"

    cat >"$T/bin/apt-cache" <<EOF
#!/bin/sh
for pkg; do :; done
case \$pkg in
    pve-qemu-kvm) cat "$S/policy" ;;
    guesthouse | guesthouse-pve)
        cand=\$(cat "$S/gh-candidate")
        inst=\$(awk -v p="\$pkg" '\$1 == p { print \$3 }' "$S/packages")
        printf '%s:\n  Installed: %s\n  Candidate: %s\n  Version table:\n     %s 500\n        500 https://pkg.ruxn.com/proxmox testing/main amd64 Packages\n' \
            "\$pkg" "\${inst:-(none)}" "\$cand" "\$cand" ;;
    *) printf '%s:\n  Installed: (none)\n  Candidate: (none)\n' "\$pkg" ;;
esac
EOF
    cat >"$T/bin/qm" <<EOF
#!/bin/sh
[ "\$1" = status ] || { echo "qm \$*" >>"$T/calls"; exit 1; }
if grep -qx "\$2" "$S/running"; then
    echo 'status: running'
elif grep -qx "\$2" "$S/paused"; then
    echo 'status: paused'
else
    echo 'status: stopped'
fi
EOF
    cat >"$T/bin/pvesm" <<EOF
#!/bin/sh
case "\$1:\$2" in
    path:local:snippets/*) echo "/var/lib/vz/snippets/\${2#*/}" ;;
    *) exit 1 ;;
esac
EOF
    local cmd
    for cmd in apt-get systemctl systemd-run apt; do
        printf '#!/bin/sh\necho "%s $*" >>"%s"\nexit 1\n' "$cmd" "$T/calls" >"$T/bin/$cmd"
    done
    chmod +x "$T/bin/"*
    STATUS_SOURCES='/etc/apt/sources.list.d/guesthouse-gpupv.sources testing'
}

run_status() {
    tar --sort=name -cf "$T/before.tar" -C "$T" root state || fail "snapshot before status failed"
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_NOW="${STATUS_NOW_OVERRIDE:-$STATUS_NOW}" \
        python3 -IB "$STATUS_SCRIPT" "$STATUS_SOURCES" "$@" >"$T/said" 2>&1 </dev/null || status=$?
    tar --sort=name -cf "$T/after.tar" -C "$T" root state || fail "snapshot after status failed"
    cmp -s "$T/before.tar" "$T/after.tar" || fail "status modified host or state files"
    [ ! -s "$T/calls" ] || fail "status ran a mutating command: $(cat "$T/calls")"
}

test_status_healthy_host_summary_urgent_only_and_json() {
    make_status_host
    run_status
    exit_was 0
    said "guesthouse:"
    said "0.22.0-1"
    said "11.1.3-4+gpupv5"
    said "pin=qemu (1001/-1)"
    said "apt-hook=active"
    said "landlock active"
    said "VM 101 (gpu-pv, stopped): hook=package, daemon=package"
    not_said "Urgent:"
    not_said "secret-vm-name"

    run_status --urgent-only
    exit_was 0
    [ ! -s "$T/said" ] || fail "--urgent-only was not empty on healthy host: $(cat "$T/said")"

    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "JSON schema check failed"
import json, sys
d = json.load(open(sys.argv[1]))
expected = {"packages", "protection", "kernel", "repository", "pmxcfs_available", "vms", "orphaned_configs", "urgent_issues", "warnings"}
assert set(d.keys()) == expected, f"keys: {set(d.keys())}"
assert d["pmxcfs_available"] is True
assert d["packages"]["pve-qemu-kvm"]["has_gpupv"] is True
assert d["packages"]["pve-qemu-kvm"]["behind_stock"] is False
assert d["protection"]["pin_mode"] == "qemu"
assert d["protection"]["apt_hook"] == "active"
assert d["protection"]["qemu_protected"] is True
assert d["kernel"]["landlock"] is True
assert d["repository"]["suites"] == ["testing"]
assert d["repository"]["signature_status"] == "valid"
assert len(d["vms"]) == 1 and d["vms"][0]["vmid"] == "101"
assert d["vms"][0]["hook"] == "package" and d["vms"][0]["daemon"] == "package"
assert d["urgent_issues"] == [] and d["warnings"] == []
PY
}

test_status_rejects_unknown_and_conflicting_options() {
    make_status_host
    run_status --unknown-flag
    exit_was 2
    said "unknown option --unknown-flag"

    run_status --urgent-only --json
    exit_was 2
    said "cannot be combined"
}

test_status_stock_proxmox_qemu_lag_is_reported() {
    make_status_host
    cat >"$S/policy" <<'EOF'
pve-qemu-kvm:
  Installed: 11.1.3-4+gpupv5
  Candidate: 11.1.3-4+gpupv5
  Version table:
 *** 11.1.3-4+gpupv5 1001
        500 https://pkg.ruxn.com/proxmox testing/main amd64 Packages
        100 /var/lib/dpkg/status
     11.1.4-1 -1
        500 http://download.proxmox.com/debian/pve trixie/pve-no-subscription amd64 Packages
EOF
    run_status
    exit_was 0
    said "behind Proxmox stock 11.1.4-1"
    said "pve-qemu-kvm base 11.1.3-4 is behind Proxmox repository 11.1.4-1."

    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "stock lag JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
q = d["packages"]["pve-qemu-kvm"]
assert q["base_version"] == "11.1.3-4"
assert q["stock_proxmox_version"] == "11.1.4-1"
assert q["behind_stock"] is True
assert d["urgent_issues"] == []
assert any("11.1.4-1" in w for w in d["warnings"])
PY
}

test_status_urgent_when_qemu_lacks_gpupv_or_is_unprotected() {
    make_status_host
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4/' "$S/packages"
    run_status --urgent-only
    exit_was 1
    said "URGENT:"
    said "lacks +gpupv"
    said "101"

    # Installed +gpupv5 but neither held nor pinned above stock Proxmox 500.
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+gpupv5/' "$S/packages"
    printf '%s\n' "$HOST_PIN" >"$R/etc/apt/preferences.d/guesthouse-gpupv"
    cat >"$S/policy" <<'EOF'
pve-qemu-kvm:
  Installed: 11.1.3-4+gpupv5
  Candidate: 11.1.3-4+gpupv5
  Version table:
 *** 11.1.3-4+gpupv5 100
        100 /var/lib/dpkg/status
     11.1.3-4 500
        500 http://download.proxmox.com/debian/pve trixie/pve-no-subscription amd64 Packages
EOF
    run_status --urgent-only
    exit_was 1
    said "neither pinned nor held"

    run_status --json
    exit_was 1
    python3 - "$T/said" <<'PY' || fail "unprotected JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["protection"]["pin_mode"] == "host-only"
assert d["protection"]["qemu_protected"] is False
assert len(d["urgent_issues"]) == 1
PY
}

test_status_urgent_when_landlock_inactive_with_gpupv_vm() {
    make_status_host
    echo 'lockdown,capability,yama,apparmor' >"$R/sys/kernel/security/lsm"
    run_status --urgent-only
    exit_was 1
    said "URGENT: Landlock LSM is inactive while GPU-PV VMs (101) are configured."

    # Without GPU-PV VMs, inactive Landlock is only a warning.
    rm -f "$R/etc/pve/qemu-server/101.conf" "$R/etc/guesthouse/proxmox/101.conf"
    run_status --urgent-only
    exit_was 0
    [ ! -s "$T/said" ] || fail "unexpected urgent output without GPU-PV VMs: $(cat "$T/said")"
    run_status
    exit_was 0
    said "Landlock LSM is inactive; GPU-PV VMs require Landlock."
}

test_status_repository_signature_expiry_warning_and_urgent() {
    make_status_host
    # 2 days remaining -> warning only, exit 0.
    sed -i 's/^Valid-Until:.*/Valid-Until: Mon, 21 Dec 2026 00:00:00 UTC/' \
        "$R/var/lib/apt/lists/pkg.ruxn.com_proxmox_dists_testing_InRelease"
    run_status --urgent-only
    exit_was 0
    [ ! -s "$T/said" ] || fail "2-day expiry should be warning, not urgent: $(cat "$T/said")"
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "expiring_soon JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["repository"]["signature_status"] == "expiring_soon"
assert any("expires in" in w for w in d["warnings"])
PY

    # Expired 1 day ago -> urgent, exit 1.
    sed -i 's/^Valid-Until:.*/Valid-Until: Fri, 18 Dec 2026 00:00:00 UTC/' \
        "$R/var/lib/apt/lists/pkg.ruxn.com_proxmox_dists_testing_InRelease"
    run_status --urgent-only
    exit_was 1
    said "URGENT: Repository signature expired"
}

test_status_detects_stale_running_daemon_and_qemu_processes() {
    make_status_host
    echo 101 >"$S/running"
    mkdir -p "$R/sys/fs/cgroup/system.slice/guesthouse-daemon-101.service" "$R/proc/4101" "$R/proc/4201"
    echo 4101 >"$R/sys/fs/cgroup/system.slice/guesthouse-daemon-101.service/cgroup.procs"
    echo 4201 >"$R/run/qemu-server/101.pid"
    ln -s "/usr/libexec/guesthouse/guesthouse-daemon (deleted)" "$R/proc/4101/exe"
    ln -s "/usr/bin/qemu-system-x86_64 (deleted)" "$R/proc/4201/exe"

    run_status
    exit_was 0
    said "stale daemon, stale QEMU"
    said "qm shutdown 101"
    said "qm start 101"

    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "stale process JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
vm = d["vms"][0]
assert vm["state"] == "running"
assert vm["stale_daemon"] is True
assert vm["stale_qemu"] is True
PY

    # Live (non-deleted) executables are clean.
    ln -sfn "/usr/libexec/guesthouse/guesthouse-daemon" "$R/proc/4101/exe"
    ln -sfn "/usr/bin/qemu-system-x86_64" "$R/proc/4201/exe"
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "fresh process JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
vm = d["vms"][0]
assert vm["stale_daemon"] is False and vm["stale_qemu"] is False
PY
}

test_status_reports_mixed_vms_hooks_daemons_and_orphaned_configs() {
    make_status_host
    make_windows_vm 102 2 6
    make_windows_vm 103 3 6
    sed -i 's/guesthouse\.sh/site-hook.sh/' "$R/etc/pve/qemu-server/103.conf"
    printf '#!/bin/sh\nexit 0\n' >"$R/var/lib/vz/snippets/site-hook.sh"
    chmod +x "$R/var/lib/vz/snippets/site-hook.sh"
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' \
        >"$R/etc/pve/qemu-server/144.conf"
    printf 'user=alice\nslot=3\nram=4G\n' >"$R/etc/guesthouse/proxmox/199.conf"

    run_status
    exit_was 0
    said "VM 101 (gpu-pv, stopped): hook=package, daemon=package"
    said "VM 102 (gpu-pv, stopped): hook=copy, daemon=home"
    said "VM 103 (gpu-pv, stopped): hook=custom, daemon=unknown"
    said "VM 144 (native-context, stopped): hook=none"
    said "Orphaned configs:  199"
    said "remove unused files under /etc/guesthouse/proxmox/"
    said "remove it to free its slot."

    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "mixed VMs JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
by_id = {v["vmid"]: v for v in d["vms"]}
assert by_id["101"]["hook"] == "package" and by_id["101"]["daemon"] == "package"
assert by_id["102"]["hook"] == "copy" and by_id["102"]["daemon"] == "home"
assert by_id["103"]["hook"] == "custom" and by_id["103"]["daemon"] == "unknown"
assert by_id["144"]["native_context"] is True and by_id["144"]["gpu_pv"] is False
assert by_id["144"]["daemon"] is None
assert d["orphaned_configs"] == [{"vmid": "199", "path": "/etc/guesthouse/proxmox/199.conf"}]
PY
}

test_status_protection_pin_modes_and_apt_hook_states() {
    make_status_host
    # Commented-out hook config counts as inactive.
    printf '// DPkg::Pre-Install-Pkgs { "/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh"; };\n' \
        >"$R/etc/apt/apt.conf.d/90guesthouse-pve"
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "commented hook should be inactive"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["protection"]["apt_hook"] == "inactive"
assert any("guesthouse-pve guard enable" in w for w in d["warnings"])
PY

    # Active hook config pointing to missing script is broken.
    printf '%s\n' "$APT_HOOK_CONF_TEXT" >"$R/etc/apt/apt.conf.d/90guesthouse-pve"
    rm -f "$R/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh"
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "missing hook script should be broken"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["protection"]["apt_hook"] == "broken"
assert any("missing hook script" in w and "90guesthouse-pve" in w and "reinstall guesthouse-pve" in w for w in d["warnings"])
PY
}

test_status_pmxcfs_unavailable_is_urgent_without_false_orphans() {
    make_status_host
    printf 'user=alice\nslot=2\nram=4G\n' >"$R/etc/guesthouse/proxmox/199.conf"
    rm -f "$R/etc/pve/.version"

    run_status --urgent-only
    exit_was 1
    said "URGENT: /etc/pve is unavailable (pve-cluster not running); VM status cannot be verified."

    run_status
    exit_was 1
    said "GPU VMs:           unavailable (pve-cluster not running)"
    not_said "Orphaned configs:"

    run_status --json
    exit_was 1
    python3 - "$T/said" <<'PY' || fail "pmxcfs unavailable JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["pmxcfs_available"] is False
assert d["vms"] == []
assert d["orphaned_configs"] == []
assert "/etc/pve is unavailable (pve-cluster not running); VM status cannot be verified." in d["urgent_issues"]
assert not any("Orphaned VM config" in w for w in d["warnings"])
PY
}

test_status_warns_on_unheld_virgl_qemu_with_non_virgl_candidate() {
    make_status_host
    printf 'vga: virtio-gl\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' \
        >"$R/etc/pve/qemu-server/144.conf"
    sed -i 's/^pve-qemu-kvm .*/pve-qemu-kvm ii 11.1.3-4+virgl1+gpupv5/' "$S/packages"
    cat >"$S/policy" <<'EOF'
pve-qemu-kvm:
  Installed: 11.1.3-4+virgl1+gpupv5
  Candidate: 11.1.4-1+gpupv1
  Version table:
     11.1.4-1+gpupv1 1001
        500 https://pkg.ruxn.com/proxmox testing/main amd64 Packages
 *** 11.1.3-4+virgl1+gpupv5 100
        100 /var/lib/dpkg/status
     11.1.3-4 -1
        500 http://download.proxmox.com/debian/pve trixie/pve-no-subscription amd64 Packages
EOF
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "unheld virgl candidate warning check failed"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["packages"]["pve-qemu-kvm"]["has_virgl"] is True
assert d["packages"]["pve-qemu-kvm"]["held"] is False
assert any("replace AMD native context support" in w and "144" in w for w in d["warnings"]), d["warnings"]
PY

    # Holding the +virgl build suppresses the replacement warning.
    sed -i 's/^pve-qemu-kvm ii /pve-qemu-kvm hi /' "$S/packages"
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "held virgl build should not emit replacement warning"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["packages"]["pve-qemu-kvm"]["held"] is True
assert not any("replace AMD native context support" in w for w in d["warnings"]), d["warnings"]
PY
}

test_status_ignores_leftover_testing_inrelease_when_configured_for_stable() {
    make_status_host
    STATUS_SOURCES='/etc/apt/sources.list.d/guesthouse-gpupv.sources stable'
    sed -i 's/^Suites: testing$/Suites: stable/' "$R/etc/apt/sources.list.d/guesthouse-gpupv.sources"
    # Leftover testing InRelease is expired, while stable InRelease is not yet cached.
    sed -i 's/^Valid-Until:.*/Valid-Until: Fri, 18 Dec 2026 00:00:00 UTC/' \
        "$R/var/lib/apt/lists/pkg.ruxn.com_proxmox_dists_testing_InRelease"

    run_status --urgent-only
    exit_was 0
    [ ! -s "$T/said" ] || fail "leftover testing InRelease triggered urgent alert for stable suite: $(cat "$T/said")"

    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "leftover testing InRelease JSON check failed"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["repository"]["suites"] == ["stable"]
assert d["repository"]["inrelease"] == []
assert d["repository"]["signature_status"] == "unknown"
assert d["urgent_issues"] == []
assert d["warnings"] == []
PY
}

test_status_ignores_non_daemon_deleted_process_in_daemon_cgroup() {
    make_status_host
    echo 101 >"$S/running"
    mkdir -p "$R/sys/fs/cgroup/system.slice/guesthouse-daemon-101.service" "$R/proc/4100" "$R/proc/4101" "$R/proc/4201"
    printf '4100\n4101\n' >"$R/sys/fs/cgroup/system.slice/guesthouse-daemon-101.service/cgroup.procs"
    echo 4201 >"$R/run/qemu-server/101.pid"
    ln -s "/usr/bin/python3.13 (deleted)" "$R/proc/4100/exe"
    ln -s "/usr/libexec/guesthouse/guesthouse-daemon" "$R/proc/4101/exe"
    ln -s "/usr/bin/qemu-system-x86_64" "$R/proc/4201/exe"

    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "deleted non-daemon process should not flag stale daemon"
import json, sys
d = json.load(open(sys.argv[1]))
vm = d["vms"][0]
assert vm["stale_daemon"] is False
assert vm["stale_qemu"] is False
assert d["warnings"] == []
PY

    # Deleted guesthouse-daemon binary itself is still flagged.
    ln -sfn "/usr/libexec/guesthouse/guesthouse-daemon (deleted)" "$R/proc/4101/exe"
    run_status --json
    exit_was 0
    python3 - "$T/said" <<'PY' || fail "deleted guesthouse-daemon should be flagged"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["vms"][0]["stale_daemon"] is True
PY
}

test_status_home_only_hook_copies_skip_package_daemon_fallback() {
    make_status_host
    # Verify all three v0.7.6..v0.16.2 / #823 home-only hook hashes classify as copy without package fallback.
    GUESTHOUSE_PVE_ROOT="$R" python3 -I - "$STATUS_SCRIPT" <<'PY' || fail "home-only hook copy classification failed"
import importlib.util, os, sys
spec = importlib.util.spec_from_file_location("gh_status", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

expected_hashes = {
    "3ff42d3d2ab6a1e676e1cba526535c334fe264bc0cfbf55a3c3623435c15391c",
    "1873b50ed05df4125565636a3372b24be570e2fb52c7cd913fbfac228a32c218",
    "392be7f01654568eb1cf086240ff0e9c21f0f56da5839d11932434c660338926",
}
assert expected_hashes.issubset(mod.KNOWN_HOME_ONLY_COPIES), mod.KNOWN_HOME_ONLY_COPIES
# User bob has no ~/.local/lib/guesthouse/current/guesthouse-daemon, only /usr/libexec/guesthouse/guesthouse-daemon.
assert mod.classify_daemon("101", "copy", allow_package_fallback=True) == "package"
assert mod.classify_daemon("101", "copy", allow_package_fallback=False) == "unknown"
# Mock sha256 to simulate a snippet matching one of the historical home-only copies.
orig_sha = mod.hashlib.sha256
class FakeHash:
    def hexdigest(self):
        return next(iter(expected_hashes))
mod.hashlib.sha256 = lambda _data: FakeHash()
try:
    kind, allow_pkg = mod.classify_hook("local:snippets/site-old.sh")
    # Missing file returns custom; create a non-matching dummy file to hit hash match.
    snippet = mod.host("/var/lib/vz/snippets/site-old.sh")
    snippet.write_text("#!/bin/sh\n# historical hook\n")
    kind, allow_pkg = mod.classify_hook("local:snippets/site-old.sh")
    assert kind == "copy" and allow_pkg is False, (kind, allow_pkg)
finally:
    mod.hashlib.sha256 = orig_sha
PY
}

# --- APT Pre-Install Hook tests ---

make_fake_deb() {
    local out=$1 version=$2 patches=${3:-} virgl=${4:-}
    if command -v dpkg-deb >/dev/null 2>&1; then
        local stage=$T/deb-stage-${version//[^A-Za-z0-9]/_}
        rm -rf "$stage"
        mkdir -p "$stage/DEBIAN"
        {
            printf 'Package: pve-qemu-kvm\nVersion: %s\nArchitecture: amd64\nMaintainer: test <test@example.invalid>\nDescription: test\n' "$version"
            [ -z "$patches" ] || printf 'Guesthouse-Patches: %s\n' "$patches"
            [ -z "$virgl" ] || printf 'Guesthouse-Virgl: %s\n' "$virgl"
        } >"$stage/DEBIAN/control"
        dpkg-deb --build "$stage" "$out" >/dev/null 2>&1 || fail "dpkg-deb --build failed"
    else
        {
            printf 'Version: %s\n' "$version"
            [ -z "$patches" ] || printf 'Guesthouse-Patches: %s\n' "$patches"
            [ -z "$virgl" ] || printf 'Guesthouse-Virgl: %s\n' "$virgl"
        } >"$out"
        if [ ! -x "$T/bin/dpkg-deb" ]; then
            cat >"$T/bin/dpkg-deb" <<'EOF'
#!/bin/sh
# Minimal stand-in for dpkg-deb -f [--] FILE FIELD when dpkg-deb is absent on non-Debian hosts.
[ "$1" = -f ] || exit 2
shift
[ "$1" != -- ] || shift
file=$1 field=$2
[ -r "$file" ] || exit 2
sed -n "s/^${field}: *//p" "$file" | head -n 1
EOF
            chmod +x "$T/bin/dpkg-deb"
        fi
    fi
}

apt_v2_input() {
    printf 'VERSION 2\nAPT::Architecture=amd64\nDir=/\n\n%s\n' "$1"
}

run_hook_stdin() {
    local payload=$1
    shift
    status=0
    if [ -n "$payload" ]; then
        printf '%s\n' "$payload" | env "$@" PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" \
            "$SHELL_UNDER_TEST" "$HOOK_SCRIPT" >"$T/said" 2>&1 || status=$?
    else
        printf '' | env "$@" PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" \
            "$SHELL_UNDER_TEST" "$HOOK_SCRIPT" >"$T/said" 2>&1 || status=$?
    fi
}

run_hook_cli() {
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" \
        "$SHELL_UNDER_TEST" "$HOOK_SCRIPT" "$@" >"$T/said" 2>&1 </dev/null || status=$?
}

test_apt_hook_blocks_stock_qemu_for_gpupv_vm_and_allows_gpupv_or_patches() {
    make_status_host
    make_fake_deb "$T/stock.deb" "11.1.4-1"
    make_fake_deb "$T/gpupv.deb" "11.1.4-1+gpupv1" "abcdef0123456789"
    make_fake_deb "$T/patched-custom.deb" "11.1.4-1~local" "abcdef0123456789"

    # Stock QEMU blocked when GPU-PV VM 101 exists.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb
pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 **CONFIGURE**")"
    exit_was 1
    said "W: (guesthouse-pve) Refusing pve-qemu-kvm 11.1.4-1"
    said "Affected GPU-PV VM(s): 101"
    said "GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1"
    said "guesthouse-pve guard disable"

    # Multi-arch package name also blocked.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm:amd64 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb")"
    exit_was 1
    said "Refusing pve-qemu-kvm 11.1.4-1"

    # GPU-PV build allowed silently.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1+gpupv1 $T/gpupv.deb
pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1+gpupv1 **CONFIGURE**")"
    exit_was 0
    [ ! -s "$T/said" ] || fail "valid GPU-PV package printed unexpected output: $(cat "$T/said")"

    # Custom build with Guesthouse-Patches field (no +gpupv in Version) allowed.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1~local $T/patched-custom.deb")"
    exit_was 0

    # CONFIGURE / REMOVE / unrelated packages are ignored.
    run_hook_stdin "$(apt_v2_input "curl 8.0 < 8.1 /var/cache/apt/archives/curl_8.1_amd64.deb
pve-qemu-kvm 11.1.3-4+gpupv5 = 11.1.3-4+gpupv5 **CONFIGURE**
pve-qemu-kvm 11.1.3-4+gpupv5 > - **REMOVE**")"
    exit_was 0
}

# A host with GPU VMs set up but still on Proxmox's QEMU, or with none, isn't stopped from taking Proxmox's.
test_apt_hook_allows_stock_qemu_when_the_installed_one_is_not_guesthouses() {
    make_status_host
    make_fake_deb "$T/stock.deb" "11.1.4-1"
    printf 'args: -device virtio-gpu-gl -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' \
        >"$R/etc/pve/qemu-server/144.conf"

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4 < 11.1.4-1 $T/stock.deb")"
    exit_was 0
    said "Allowing pve-qemu-kvm 11.1.4-1, as the installed 11.1.3-4 isn't Guesthouse's build either."
    said "guesthouse-pve qemu"
    not_said "Refusing"

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm - < 11.1.4-1 $T/stock.deb")"
    exit_was 0
    said "Allowing pve-qemu-kvm 11.1.4-1, as no pve-qemu-kvm is installed."
    not_said "Refusing"

    # Ours to stock is still refused, and so is a build of ours with another suffix, known by its field.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb")"
    exit_was 1
    said "Refusing pve-qemu-kvm 11.1.4-1"
    echo abcdef0123456789 >"$S/patches-pve-qemu-kvm"
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4~local < 11.1.4-1 $T/stock.deb")"
    exit_was 1
    said "Refusing pve-qemu-kvm 11.1.4-1"
    not_said "Allowing"
}

test_apt_hook_protects_native_context_vms_against_virgl_loss() {
    make_status_host
    rm -f "$R/etc/pve/qemu-server/101.conf" "$R/etc/guesthouse/proxmox/101.conf"
    printf 'vga: virtio-gl\n[PENDING]\nargs: -fw_cfg name=opt/guesthouse/amd-mode,string=native\n' \
        >"$R/etc/pve/qemu-server/144.conf"
    printf 'vga: virtio-gl\n[old-snap]\nargs: -global virtio-vga-gl.drm_native_context=on\n' \
        >"$R/etc/pve/qemu-server/145.conf"

    make_fake_deb "$T/gpupv-only.deb" "11.1.4-1+gpupv2" "abcdef01"
    make_fake_deb "$T/virgl1.deb" "11.1.4-1+virgl1+gpupv5" "abcdef01"
    make_fake_deb "$T/virgl130.deb" "11.1.4-1+gpupv5+virgl130~test1" "abcdef01"
    make_fake_deb "$T/virgl-header.deb" "11.1.4-1+gpupv5~local" "abcdef01" "commit123456"

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+virgl1+gpupv5 < 11.1.4-1+gpupv2 $T/gpupv-only.deb")"
    exit_was 1
    said "no +virgl1 or +virgl130"
    said "Affected native-context VM(s): 144"
    said "apt-mark hold pve-qemu-kvm"
    not_said "145"

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+virgl1+gpupv5 < 11.1.4-1+virgl1+gpupv5 $T/virgl1.deb")"
    exit_was 0

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+virgl1+gpupv5 < 11.1.4-1+gpupv5+virgl130~test1 $T/virgl130.deb")"
    exit_was 0

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+virgl1+gpupv5 < 11.1.4-1+gpupv5~local $T/virgl-header.deb")"
    exit_was 0
}

test_apt_hook_allows_with_bypass_env_or_when_no_gpu_vms_exist() {
    make_status_host
    make_fake_deb "$T/stock.deb" "11.1.4-1"

    # Explicit env bypass allows with warning.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb")" \
        GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1
    exit_was 0
    said "GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1 is set"

    # Unreadable .deb falls back to $newver.
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 /nonexistent/file.deb")"
    exit_was 1
    said "Refusing pve-qemu-kvm 11.1.4-1"

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1+gpupv1 /nonexistent/file.deb")"
    exit_was 0

    # When pmxcfs is down (/etc/pve/.version missing), /etc/guesthouse/proxmox/*.conf still protects.
    rm -rf "$R/etc/pve/.version" "$R/etc/pve/qemu-server"
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb")"
    exit_was 1
    said "Affected GPU-PV VM(s): 101"
    said "/etc/pve/qemu-server is missing"

    # No GPU-PV or native-context VMs -> warn only and allow.
    rm -f "$R/etc/guesthouse/proxmox/101.conf"
    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb")"
    exit_was 0
    said "allowing install"
}

test_apt_hook_ignores_orphaned_conf_when_pmxcfs_is_available() {
    make_status_host
    make_fake_deb "$T/stock.deb" "11.1.4-1"
    rm -f "$R/etc/pve/qemu-server/101.conf" "$R/etc/guesthouse/proxmox/101.conf"
    printf 'user=alice\nslot=2\nram=4G\n' >"$R/etc/guesthouse/proxmox/199.conf"

    run_hook_stdin "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 $T/stock.deb")"
    exit_was 0
    said "ignoring orphaned /etc/guesthouse/proxmox config(s) for missing VM(s): 199"
    said "remove unused files under /etc/guesthouse/proxmox/"
    said "allowing install"
    not_said "Refusing pve-qemu-kvm"
}

test_apt_hook_fails_safe_on_bad_input_or_missing_dpkg_deb() {
    make_status_host
    # Empty stdin -> warn + exit 0.
    run_hook_stdin ""
    exit_was 0
    said "empty APT hook input"

    # Unsupported version header -> warn + exit 0.
    run_hook_stdin "VERSION 1
/var/cache/apt/archives/pve-qemu-kvm_11.1.4-1_amd64.deb
"
    exit_was 0
    said "unsupported APT hook protocol"

    # Missing blank separator -> warn + exit 0.
    run_hook_stdin "VERSION 2
APT::Architecture=amd64"
    exit_was 0
    said "incomplete APT hook input"

    # Missing dpkg-deb -> warn + exit 0 (never breaks APT).
    local no_dpkg_bin=$T/no-dpkg-bin shell_bin
    shell_bin=$(command -v "$SHELL_UNDER_TEST")
    mkdir -p "$no_dpkg_bin"
    for tool in awk sed grep sort tr cat printf rm; do
        local p
        p=$(command -v "$tool" 2>/dev/null) || continue
        ln -sf "$p" "$no_dpkg_bin/$tool"
    done
    status=0
    printf '%s\n' "$(apt_v2_input "pve-qemu-kvm 11.1.3-4+gpupv5 < 11.1.4-1 /no/file.deb")" |
        PATH="$no_dpkg_bin" GUESTHOUSE_PVE_ROOT="$R" "$shell_bin" "$HOOK_SCRIPT" >"$T/said" 2>&1 || status=$?
    exit_was 0
    said "dpkg-deb is not available"

    # Removing guesthouse-pve while hook conf is active prints helpful warning, does not block.
    run_hook_stdin "$(apt_v2_input "guesthouse-pve 0.22.0-1 > - **REMOVE**")"
    exit_was 0
    said "guesthouse-pve is being removed while /etc/apt/apt.conf.d/90guesthouse-pve is active"
}

test_apt_hook_cli_enable_disable_status_dry_run_and_logging() {
    make_status_host
    rm -f "$R/etc/apt/apt.conf.d/90guesthouse-pve"

    run_hook_cli --status
    exit_was 1
    said "disabled"

    run_hook_cli --enable --dry-run
    exit_was 2
    said "Write /etc/apt/apt.conf.d/90guesthouse-pve"
    said "To undo: rm /etc/apt/apt.conf.d/90guesthouse-pve."
    said "That was a dry run, so nothing was changed."
    [ ! -e "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "dry-run wrote 90guesthouse-pve"

    run_hook_cli --enable --yes
    exit_was 0
    [ "$(cat "$R/etc/apt/apt.conf.d/90guesthouse-pve")" = "$APT_HOOK_CONF_TEXT" ] || fail "unexpected 90guesthouse-pve contents"
    grep -q 'guard enable: wrote /etc/apt/apt.conf.d/90guesthouse-pve' "$R/var/log/guesthouse-pve.log" || fail "enable not logged"

    run_hook_cli --status
    exit_was 0
    said "enabled"

    # Idempotent second --enable.
    run_hook_cli --enable --yes
    exit_was 0
    said "Nothing to do."

    run_hook_cli --disable --dry-run
    exit_was 2
    said "Remove /etc/apt/apt.conf.d/90guesthouse-pve"
    [ -f "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "dry-run removed 90guesthouse-pve"

    run_hook_cli --disable --yes
    exit_was 0
    [ ! -e "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "--disable did not remove 90guesthouse-pve"
    grep -q 'guard disable: removed /etc/apt/apt.conf.d/90guesthouse-pve' "$R/var/log/guesthouse-pve.log" || fail "disable not logged"

    run_hook_cli --status
    exit_was 1

    # Refuses --enable if hook script is not installed.
    rm -f "$R/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh"
    run_hook_cli --enable --yes
    exit_was 1
    said "is missing or not executable"
    [ ! -e "$R/etc/apt/apt.conf.d/90guesthouse-pve" ] || fail "wrote 90guesthouse-pve despite missing hook script"

    # Rejects unknown option.
    run_hook_cli --bogus
    exit_was 2
    said "unknown option --bogus"
}

test_dispatcher_routes_status_and_guard() {
    make_status_host
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_NOW="$STATUS_NOW" \
        "$SHELL_UNDER_TEST" "$SCRIPT" status --urgent-only >"$T/said" 2>&1 </dev/null || status=$?
    exit_was 0
    [ ! -s "$T/said" ] || fail "dispatcher status --urgent-only printed output on healthy host: $(cat "$T/said")"

    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" \
        "$SHELL_UNDER_TEST" "$SCRIPT" guard status >"$T/said" 2>&1 </dev/null || status=$?
    exit_was 0
    said "APT pre-install guard is enabled"

    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$R" \
        "$SHELL_UNDER_TEST" "$SCRIPT" guard >"$T/said" 2>&1 </dev/null || status=$?
    exit_was 2
    said "guard takes enable, disable or status."
}
