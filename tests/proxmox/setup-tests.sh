#!/bin/bash
# The tests of packaging/proxmox/setup.sh, the one line. run.sh reads this file in and runs them with its own,
# on the same made-up hosts, with stand-ins of their own for curl, apt-get and dpkg's architecture. setup.sh
# is fed to the shell on its input, as curl | sh does. Its apt-get install puts a guesthouse-pve that runs
# guesthouse-pve.sh in the host's /usr/sbin, so the check it runs after is the real one, on the made-up host. It isn't run on its own.
# shellcheck disable=SC2154

SETUP=$REPO/packaging/proxmox/setup.sh
HOST_SCRIPT=$REPO/packaging/proxmox/guesthouse-pve-host.sh
KEY_FINGERPRINT=80BE19F31995110352B875E22425E7C41C3ACA45
SOURCES_FILE=/etc/apt/sources.list.d/guesthouse-gpupv.sources
PIN_FILE=/etc/apt/preferences.d/guesthouse-gpupv
KEYRING_FILE=/etc/apt/keyrings/ruxn-pkg.gpg

# The suites have guesthouse-pve beside the rest, and the stand-ins answer for setup.sh.
make_setup_stand_ins() {
    b=$T/bin
    mkdir -p "$R/var/log"
    printf 'Package: pve-qemu-kvm\nVersion: 11.1.3-4+gpupv2\n\nPackage: guesthouse\nVersion: 0.20.0-1\n\nPackage: guesthouse-pve\nVersion: 0.20.0-1\n' >"$S/repo-stable"
    cp "$S/repo-stable" "$S/repo-testing"
    # curl -o FILE fetches the key, unless key-unreachable is there. Without -o it reads a suite's index, as
    # host's stand-in does.
    cat >"$b/curl" <<EOF
#!/bin/sh
out='' args=\$*
for word; do url=\$word; done
while [ \$# -gt 0 ]; do [ "\$1" = -o ] && out=\$2; shift; done
if [ -z "\$out" ]; then
    echo "curl \$url" >>"$T/reads"
    [ ! -e "$S/offline" ] || exit 6
    suite=\${url#*/dists/}
    cat "$S/repo-\${suite%%/*}" 2>/dev/null || exit 22
    exit 0
fi
echo "curl \$args" >>"$T/calls"
[ ! -e "$S/key-unreachable" ] || exit 7
printf 'made-up key %s\\n' "\$(cat "$S/key")" >"\$out"
EOF
    # update fails when update-fails is there, and install when install-fails is. guesthouse-pve installs
    # as its package would: guesthouse-pve in /usr/sbin, which runs the script of this checkout.
    cat >"$b/apt-get" <<EOF
#!/bin/sh
echo "apt-get \$*" >>"$T/calls"
case \$1 in
    update) [ ! -e "$S/update-fails" ] || exit 100 ;;
    install)
        [ ! -e "$S/install-fails" ] || exit 100
        for p; do
            [ "\$p" = guesthouse-pve ] || continue
            echo "guesthouse-pve ii 0.20.0-1" >>"$S/packages"
            mkdir -p "$R/usr/sbin"
            printf '#!/bin/sh\nexec sh "%s" "\$@"\n' "$SCRIPT" >"$R/usr/sbin/guesthouse-pve"
            chmod +x "$R/usr/sbin/guesthouse-pve"
        done ;;
esac
EOF
    mv "$b/dpkg" "$b/dpkg-host"
    cat >"$b/dpkg" <<EOF
#!/bin/sh
if [ "\$1" = --print-architecture ]; then cat "$S/arch" 2>/dev/null || echo amd64; exit 0; fi
exec "$b/dpkg-host" "\$@"
EOF
    chmod +x "$b"/*
}

# setup.sh on the shell's input, as curl | sh runs it, with its options after sh -s --.
run_setup() {
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" "$SHELL_UNDER_TEST" -s -- "$@" <"$SETUP" >"$T/said" 2>&1 || status=$?
}

# What setup.sh may change on the host, as names, sizes and times.
apt_files() {
    (cd "$R" && find etc/apt usr/sbin var/log -exec stat -c '%n %s %Y' {} + 2>/dev/null | sort)
}

# Stops with 1, says why, and changed nothing: no file, and nothing run that changes the host.
stopped_and_changed_nothing() {
    exit_was 1
    said "$1"
    [ "$(apt_files)" = "$before" ] || fail "the host's files changed: $(apt_files)"
    ! grep -q '^apt-get' "$T/calls" || fail "it ran apt-get: $(grep '^apt-get' "$T/calls")"
}

test_setup_puts_guesthouse_pve_on_a_fresh_host_and_nothing_else() {
    make_fresh_host
    make_setup_stand_ins
    run_setup
    exit_was 0
    called "curl -fsSL --proto =https --max-time 60 -o"
    said "The key from https://pkg.ruxn.com/ruxn-pkg.gpg is $KEY_FINGERPRINT, and is in $KEYRING_FILE now."
    [ -f "$R$KEYRING_FILE" ] || fail "no key in $KEYRING_FILE"
    [ "$(cat "$R$SOURCES_FILE")" = "$(printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: stable\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg')" ] ||
        fail "the sources are $(cat "$R$SOURCES_FILE")"
    [ "$(cat "$R$PIN_FILE")" = "$(printf 'Package: pve-qemu-kvm\nPin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\nPin-Priority: -1')" ] ||
        fail "the pin is $(cat "$R$PIN_FILE")"
    called "apt-get update -o Dir::Etc::SourceList=$R$SOURCES_FILE -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0"
    # The one package, and nothing else: no pve-qemu-kvm and no Guesthouse, which host and qemu ask for.
    [ "$(grep -c '^apt-get install' "$T/calls")" = 1 ] || fail "apt-get install ran $(grep -c '^apt-get install' "$T/calls") times"
    grep -qx 'apt-get install -y --no-remove --no-install-recommends guesthouse-pve' "$T/calls" ||
        fail "apt-get install wasn't for guesthouse-pve alone: $(grep '^apt-get install' "$T/calls")"
    ! grep -q 'pve-qemu-kvm\|install.* guesthouse$' "$T/calls" || fail "it asked for more: $(cat "$T/calls")"
    grep -qx 'curl https://pkg.ruxn.com/proxmox/dists/stable/main/binary-amd64/Packages' "$T/reads" || fail "it didn't read stable's index"
    said "guesthouse-pve 0.20.0-1 is installed. Its check, which changes nothing:"
    # check ran, on this host: a fresh one, with no user and no Landlock.
    said "failed   Landlock: It's off"
    said "  guesthouse-pve host      a user for Guesthouse"
    said "guesthouse-pve help lists the card and driver options for this release."
    grep -q 'setup.sh: key: /etc/apt/keyrings/ruxn-pkg.gpg' "$R/var/log/guesthouse-pve.log" || fail "the log lacks the key"
    grep -q 'setup.sh: package: guesthouse-pve 0.20.0-1' "$R/var/log/guesthouse-pve.log" || fail "the log lacks the package"
    # host after it finds the key, the source and the pin it would have written, and adds none of them.
    : >"$T/calls"
    run_host --dry-run
    exit_was 2
    not_said "signing key"
    not_said "Add pkg.ruxn.com/proxmox"
    not_said "keeps that out"
    said "apt-get update, then apt-get install --no-remove --no-install-recommends guesthouse, from stable"
}

test_setup_takes_testing_when_asked_and_a_second_run_changes_no_file() {
    make_fresh_host
    make_setup_stand_ins
    run_setup --suite testing
    exit_was 0
    grep -qx 'Suites: testing' "$R$SOURCES_FILE" || fail "the sources are $(cat "$R$SOURCES_FILE")"
    grep -qx 'curl https://pkg.ruxn.com/proxmox/dists/testing/main/binary-amd64/Packages' "$T/reads" || fail "it didn't read testing's index"
    : >"$T/calls"
    before=$(cd "$R" && find etc/apt -exec stat -c '%n %s %Y' {} + | sort)
    run_setup
    exit_was 0
    said "$KEYRING_FILE has the key $KEY_FINGERPRINT already."
    said "$PIN_FILE is there already, and stays as it is."
    not_called "curl -fsSL"
    [ "$(cd "$R" && find etc/apt -exec stat -c '%n %s %Y' {} + | sort)" = "$before" ] || fail "a second run changed the apt files"
    grep -qx 'Suites: testing' "$R$SOURCES_FILE" || fail "a second run changed the suite"
    run_setup --suite stable
    exit_was 0
    said "$SOURCES_FILE has testing, which stays. guesthouse-pve host --suite stable changes it."
}

test_setup_keeps_a_pin_and_a_source_of_their_own() {
    make_fresh_host
    make_setup_stand_ins
    mkdir -p "$R/etc/apt/sources.list.d"
    printf 'Package: pve-qemu-kvm\nPin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\nPin-Priority: 1001\n' >"$R$PIN_FILE"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: testing\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\nArchitectures: amd64\n' >"$R$SOURCES_FILE"
    pin=$(cat "$R$PIN_FILE")
    sources=$(cat "$R$SOURCES_FILE")
    run_setup
    exit_was 0
    said "$SOURCES_FILE is there, with words of its own. It stays"
    [ "$(cat "$R$PIN_FILE")" = "$pin" ] || fail "the pin changed"
    [ "$(cat "$R$SOURCES_FILE")" = "$sources" ] || fail "the sources changed"
    [ ! -s "$T/reads" ] || fail "it read an index it can't know is the one apt reads: $(cat "$T/reads")"
}

test_setup_refuses_a_key_with_another_fingerprint() {
    make_fresh_host
    make_setup_stand_ins
    before=$(apt_files)
    echo 0123456789ABCDEF0123456789ABCDEF01234567 >"$S/key"
    run_setup
    stopped_and_changed_nothing "the key from https://pkg.ruxn.com/ruxn-pkg.gpg isn't $KEY_FINGERPRINT alone, but 0123456789ABCDEF0123456789ABCDEF01234567. Nothing was changed."
    # The right key with another beside it isn't it alone either.
    printf '%s\nmade-up key 0123456789ABCDEF0123456789ABCDEF01234567\n' "$KEY_FINGERPRINT" >"$S/key"
    run_setup
    stopped_and_changed_nothing "isn't $KEY_FINGERPRINT alone, but $KEY_FINGERPRINT 0123456789ABCDEF0123456789ABCDEF01234567."
    rm -f "$S/key"
    touch "$S/key-unreachable"
    run_setup
    stopped_and_changed_nothing "the key couldn't be fetched from https://pkg.ruxn.com/ruxn-pkg.gpg. Nothing was changed."
}

test_setup_stops_off_proxmox_ve_9_on_amd64() {
    make_fresh_host
    make_setup_stand_ins
    before=$(apt_files)
    echo arm64 >"$S/arch"
    run_setup
    stopped_and_changed_nothing "this host is arm64, and Guesthouse's packages are for amd64."
    rm "$S/arch"
    printf '#!/bin/sh\necho "pve-manager/8.4.14/b502d23c55afcba1 (running kernel: 6.8.12-17-pve)"\n' >"$T/bin/pveversion"
    run_setup
    stopped_and_changed_nothing "this is Proxmox VE 8.4.14, and Guesthouse has run on Proxmox VE 9 alone."
    rm "$T/bin/pveversion"
    run_setup
    stopped_and_changed_nothing "there's no pveversion, so this isn't a Proxmox VE host."
}

# Without the made-up host, setup.sh would change this PC's /etc, so the stand-in for id is the only way in.
test_setup_runs_as_root_alone() {
    make_setup_stand_ins
    printf '#!/bin/sh\necho 1000\n' >"$T/bin/id"
    chmod +x "$T/bin/id"
    status=0
    PATH="$T/bin:$PATH" "$SHELL_UNDER_TEST" -s <"$SETUP" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "this runs as root, on the Proxmox VE host."
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_setup_changes_nothing_for_a_suite_without_guesthouse_pve() {
    make_fresh_host
    make_setup_stand_ins
    before=$(apt_files)
    sed -i '/guesthouse-pve/d' "$S/repo-stable"
    run_setup
    stopped_and_changed_nothing "pkg.ruxn.com/proxmox's stable has no guesthouse-pve yet."
    said "testing has each release the day it's out. --suite testing takes that one: curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh -s -- --suite testing"
    rm "$S/repo-stable"
    run_setup
    stopped_and_changed_nothing "pkg.ruxn.com/proxmox has no stable yet. It gets one once a release has run on a card"
    said "--suite testing takes that one: curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh -s -- --suite testing"
    said "Nothing was changed."
    rm "$S/repo-testing"
    run_setup --suite testing
    stopped_and_changed_nothing "pkg.ruxn.com/proxmox has no testing yet. Try again later. --suite stable takes that one"
    touch "$S/offline"
    run_setup --suite testing
    stopped_and_changed_nothing "pkg.ruxn.com/proxmox couldn't be reached, to see what testing has."
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
}

test_setup_stops_when_apt_fails_and_says_what_stays() {
    make_fresh_host
    make_setup_stand_ins
    touch "$S/update-fails"
    run_setup
    exit_was 1
    said "apt-get update failed for $SOURCES_FILE. The key, the source and the pin stay"
    not_called "apt-get install"
    rm "$S/update-fails"
    touch "$S/install-fails"
    run_setup
    exit_was 1
    said "apt couldn't install guesthouse-pve"
    not_said "Its check, which changes nothing"
}

# A download cut short anywhere runs nothing: at the end of each line, and anywhere in the last one.
test_setup_cut_short_anywhere_runs_nothing() {
    make_fresh_host
    make_setup_stand_ins
    before=$(apt_files)
    lines=$(wc -l <"$SETUP")
    last=$(tail -n 1 "$SETUP")
    n=1
    while [ "$n" -lt "$lines" ]; do
        head -n "$n" "$SETUP" >"$T/part"
        PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" "$SHELL_UNDER_TEST" -s <"$T/part" >"$T/said" 2>&1
        n=$((n + 1))
    done
    i=0
    while [ "$i" -lt "${#last}" ]; do
        { head -n $((lines - 1)) "$SETUP"; printf '%s' "${last:0:i}"; } >"$T/part"
        PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" "$SHELL_UNDER_TEST" -s <"$T/part" >"$T/said" 2>&1
        i=$((i + 1))
    done
    [ "$(apt_files)" = "$before" ] || fail "a part of setup.sh changed the host: $(apt_files)"
    [ ! -s "$T/calls" ] || fail "a part of setup.sh ran: $(head -n 3 "$T/calls")"
    [ ! -s "$T/reads" ] || fail "a part of setup.sh read: $(head -n 3 "$T/reads")"
}

# setup.sh can't read host's files, as it comes alone, so what it shares with host is written twice, and has
# to stay the same: the key, the source, the pin and how a key's fingerprint is read.
test_setup_writes_what_host_writes() {
    for name in PROXMOX_REPO PROXMOX_REPO_PATTERN GPUPV_SOURCES; do
        line=$(grep -m 1 "^$name=" "$SCRIPT")
        grep -qxF -- "$line" "$SETUP" || fail "setup.sh hasn't guesthouse-pve.sh's $line"
    done
    for name in PKG_KEY_URL PKG_KEY_FINGERPRINT PKG_KEYRING PIN HOST_LOG; do
        line=$(grep -m 1 "^$name=" "$HOST_SCRIPT")
        grep -qxF -- "$line" "$SETUP" || fail "setup.sh hasn't host's $line"
    done
    for function in fingerprints key_alone sources_text; do
        [ "$(sed -n "/^$function() {/,/^}/p" "$SETUP")" = "$(sed -n "/^$function() {/,/^}/p" "$HOST_SCRIPT")" ] ||
            fail "setup.sh's $function isn't host's"
    done
    for function in sources_of files_of enterprise_sources subscribed; do
        [ "$(sed -n "/^$function() {/,/^}/p" "$SETUP")" = "$(sed -n "/^$function() {/,/^}/p" "$SCRIPT")" ] ||
            fail "setup.sh's $function isn't guesthouse-pve.sh's"
    done
    sed '$d' "$SETUP" >"$T/setup-functions.sh"
    for text in PIN_TEXT OLD_PIN_TEXT; do
        [ "$("$SHELL_UNDER_TEST" -c '. "$1"; eval "printf %s \"\$$2\""' sh "$T/setup-functions.sh" "$text")" = \
            "$("$SHELL_UNDER_TEST" -c '. "$1"; eval "printf %s \"\$$2\""' sh "$HOST_SCRIPT" "$text")" ] || fail "setup.sh's $text isn't host's"
    done
}

# A VM that setup-vm.sh from the package set up runs the package's hookscript, which check looks for.
test_check_wants_the_package_for_its_snippet() {
    sed -i 's|^hookscript: local:snippets/guesthouse.sh$|hookscript: local:snippets/guesthouse-pve.sh|' "$R/etc/pve/qemu-server/101.conf"
    run_check
    exit_was 1
    said "failed   VM 101: Its hookscript runs guesthouse-pve's, and that package isn't installed."
    mkdir -p "$R/usr/share/guesthouse-pve"
    printf '#!/bin/sh\n' >"$R/usr/share/guesthouse-pve/hookscript.sh"
    chmod +x "$R/usr/share/guesthouse-pve/hookscript.sh"
    run_check
    exit_was 0
    said "ok       VM 101: Windows with the GPU, 8 GiB, slot 1."
}

# host's pin from before, at 100, let the repository's pve-qemu-kvm in where no other source had one. setup.sh
# puts host's at -1 in its place, and leaves any other pin as it is.
test_setup_puts_hosts_pin_from_before_anew() {
    make_fresh_host
    make_setup_stand_ins
    mkdir -p "$R/etc/apt/preferences.d"
    printf 'Package: pve-qemu-kvm\nPin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\nPin-Priority: 100\n' >"$R$PIN_FILE"
    run_setup
    exit_was 0
    said "$PIN_FILE keeps the repository's pve-qemu-kvm out, at -1, so apt keeps Proxmox's."
    grep -qx 'Pin-Priority: -1' "$R$PIN_FILE" || fail "the pin is $(cat "$R$PIN_FILE")"
    [ ! -e "$R$PIN_FILE.new" ] || fail "the pin's new file is left"
}

# Another file that names the repository, with another suite or its own Signed-By, stops it before anything
# changes, as two would give apt two suites, or stop it.
test_setup_stops_at_another_file_that_names_the_repository() {
    make_fresh_host
    make_setup_stand_ins
    mkdir -p "$R/etc/apt/sources.list.d"
    echo 'deb [signed-by=/usr/share/keyrings/ruxn.gpg] https://pkg.ruxn.com/proxmox testing main' >"$R/etc/apt/sources.list.d/ruxn-proxmox.list"
    before=$(apt_files)
    run_setup
    stopped_and_changed_nothing "/etc/apt/sources.list.d/ruxn-proxmox.list names pkg.ruxn.com/proxmox already, so this adds no file of its own beside it."
    [ ! -e "$R$SOURCES_FILE" ] || fail "it added $SOURCES_FILE beside it"
    [ ! -s "$T/calls" ] || fail "it ran: $(cat "$T/calls")"
    # One that's off is no matter.
    rm "$R/etc/apt/sources.list.d/ruxn-proxmox.list"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: stable\nComponents: main\nSigned-By: /usr/share/keyrings/ruxn.gpg\nEnabled: no\n' \
        >"$R/etc/apt/sources.list.d/ruxn.sources"
    run_setup
    exit_was 0
}

# With --suite testing and a file that names stable, which has no guesthouse-pve, the file is what to change.
test_setup_names_the_file_when_its_suite_has_no_package() {
    make_fresh_host
    make_setup_stand_ins
    mkdir -p "$R/etc/apt/sources.list.d"
    printf 'Types: deb\nURIs: https://pkg.ruxn.com/proxmox\nSuites: stable\nComponents: main\nSigned-By: /etc/apt/keyrings/ruxn-pkg.gpg\n' >"$R$SOURCES_FILE"
    sed -i '/guesthouse-pve/d' "$S/repo-stable"
    before=$(apt_files)
    run_setup --suite testing
    stopped_and_changed_nothing "$SOURCES_FILE names stable, and guesthouse-pve host --suite testing changes it."
    not_said "--suite testing takes"
}

# A keyring with Guesthouse's key and another is fetched anew, as one with another key alone is.
test_setup_puts_a_keyring_with_more_keys_anew() {
    make_fresh_host
    make_setup_stand_ins
    mkdir -p "$R/etc/apt/keyrings"
    printf 'made-up key %s\nmade-up key 0123456789ABCDEF0123456789ABCDEF01234567\n' "$KEY_FINGERPRINT" >"$R$KEYRING_FILE"
    run_setup
    exit_was 0
    called "curl -fsSL --proto =https --max-time 60 -o"
    [ "$(grep -c 'made-up key' "$R$KEYRING_FILE")" = 1 ] || fail "the keyring still has $(grep -c 'made-up key' "$R$KEYRING_FILE") keys"
}

# Proxmox's enterprise repository without a subscription, and nothing else with Proxmox VE's updates, is said.
test_setup_says_when_the_enterprise_repository_alone_brings_proxmox() {
    make_fresh_host
    make_setup_stand_ins
    mkdir -p "$R/etc/apt/sources.list.d"
    printf 'Types: deb\nURIs: https://enterprise.proxmox.com/debian/pve\nSuites: trixie\nComponents: pve-enterprise\n' >"$R/etc/apt/sources.list.d/pve-enterprise.sources"
    run_setup
    exit_was 0
    said "Proxmox's enterprise repository is on, in /etc/apt/sources.list.d/pve-enterprise.sources, with no subscription, and no other source brings Proxmox VE's updates. The pin keeps the repository's pve-qemu-kvm out all the same."
    printf 'Types: deb\nURIs: http://download.proxmox.com/debian/pve\nSuites: trixie\nComponents: pve-no-subscription\n' >"$R/etc/apt/sources.list.d/pve-no-subscription.sources"
    run_setup
    exit_was 0
    not_said "no other source brings Proxmox VE's updates"
}

run_setup_tty() {
    local answer=$1
    shift
    status=0
    PATH="$T/bin:$PATH" GUESTHOUSE_PVE_ROOT="$T/root" SETUP_SCRIPT="$SETUP" SHELL_UNDER_TEST="$SHELL_UNDER_TEST" \
        python3 -c '
import fcntl, os, pty, select, subprocess, sys, termios
ans = sys.argv[1].encode()
setup_path = os.environ["SETUP_SCRIPT"]
shell = os.environ["SHELL_UNDER_TEST"]
args = sys.argv[2:]
master, slave = pty.openpty()
r_fd, w_fd = os.pipe()
script_bytes = open(setup_path, "rb").read()
def setup():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
proc = subprocess.Popen([shell, "-s", "--", *args], stdin=r_fd, stdout=slave, stderr=slave,
                        preexec_fn=setup, close_fds=True)
os.close(slave)
os.close(r_fd)
os.write(w_fd, script_bytes)
os.close(w_fd)
if ans:
    os.write(master, ans + b"\n")
out = bytearray()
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
    elif proc.poll() is not None:
        break
os.close(master)
sys.stdout.buffer.write(out)
sys.exit(proc.wait())
' "$answer" "$@" >"$T/said" 2>&1 || status=$?
}

test_setup_update_rejects_invalid_option_combinations() {
    make_fresh_host
    make_setup_stand_ins
    before=$(apt_files)
    run_setup --update --check-only
    stopped_and_changed_nothing "--update and --check-only cannot be used together."
    run_setup --dry-run
    stopped_and_changed_nothing "--dry-run is used with --update."
}

test_setup_update_noninteractive_and_dry_run_preview() {
    make_fresh_host
    local SCRIPT="$T/installed-update"
    make_setup_stand_ins
    cat >"$SCRIPT" <<EOF
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) echo "       guesthouse-pve update [--suite stable|testing] [--refresh] [--migrate-sources] [--unhold-qemu] [--yes] [--dry-run]" ;;
    update) echo "ran update: \$*"; exit 0 ;;
    *) exit 99 ;;
esac
EOF
    chmod +x "$SCRIPT"

    # Fresh host --update --dry-run must change ZERO host files and never run apt-get or curl.
    before=$(apt_files)
    : >"$T/calls"
    : >"$T/actions"
    run_setup --update --dry-run
    exit_was 2
    [ "$(apt_files)" = "$before" ] || fail "fresh --update --dry-run changed host files: $(apt_files)"
    [ ! -s "$T/calls" ] || fail "fresh --update --dry-run ran mutating commands: $(cat "$T/calls")"
    said "$KEYRING_FILE"
    said "$PIN_FILE"
    said "$SOURCES_FILE"
    said "guesthouse-pve"

    # Without a terminal, --update is the same preview: no file changes and no apt-get, on a fresh host too.
    before=$(apt_files)
    : >"$T/calls"
    : >"$T/actions"
    run_setup --update --suite testing
    exit_was 2
    [ "$(apt_files)" = "$before" ] || fail "--update without a terminal changed host files: $(apt_files)"
    ! grep -q '^apt-get' "$T/calls" || fail "--update without a terminal ran apt-get: $(grep '^apt-get' "$T/calls")"
    [ ! -s "$T/actions" ] || fail "--update without a terminal ran guesthouse-pve: $(cat "$T/actions")"
    [ ! -e "$R$SOURCES_FILE" ] || fail "--update without a terminal wrote $SOURCES_FILE"
    said "There is no terminal to ask at, and guesthouse-pve isn't installed yet. At a terminal, setup.sh --update would:"
    said "Nothing was changed."

    # The one line without --update installs it, on testing.
    run_setup --suite testing
    exit_was 0
    grep -qx 'Suites: testing' "$R$SOURCES_FILE" || fail "didn't write testing suite"

    # Installed, without a terminal: the installed package's own preview, and still no change.
    before=$(apt_files)
    : >"$T/calls"
    : >"$T/actions"
    run_setup --update
    exit_was 0
    [ "$(apt_files)" = "$before" ] || fail "installed --update without a terminal changed host files: $(apt_files)"
    [ ! -s "$T/calls" ] || fail "installed --update without a terminal ran mutating commands: $(cat "$T/calls")"
    [ "$(cat "$T/actions")" = $'help\nupdate --dry-run' ] || fail "noninteractive --update got: $(cat "$T/actions")"
    said "There is no terminal to ask at, so nothing was changed: no file, and no apt-get."
    said "run apt-get update for $SOURCES_FILE alone and upgrade guesthouse-pve 0.20.0-1 from it"
    said "ran update: update --dry-run"

    # Installed host --update --dry-run at a terminal must also change ZERO files.
    before=$(apt_files)
    : >"$T/calls"
    : >"$T/actions"
    run_setup_tty "" --update --dry-run
    exit_was 0
    [ "$(apt_files)" = "$before" ] || fail "installed --update --dry-run changed host files: $(apt_files)"
    [ ! -s "$T/calls" ] || fail "installed --update --dry-run ran mutating commands: $(cat "$T/calls")"
    [ "$(cat "$T/actions")" = $'help\nupdate --dry-run' ] || fail "tty --update --dry-run got: $(cat "$T/actions")"
    said "This is a dry run, so nothing was changed"
}

test_setup_update_forwards_requested_suite_when_sources_has_stable() {
    make_fresh_host
    local SCRIPT="$T/installed-update"
    make_setup_stand_ins
    cat >"$SCRIPT" <<EOF
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) echo "       guesthouse-pve update [--suite stable|testing] [--refresh] [--migrate-sources] [--unhold-qemu] [--yes] [--dry-run]" ;;
    update) echo "ran update: \$*"; exit 0 ;;
    *) exit 99 ;;
esac
EOF
    chmod +x "$SCRIPT"
    # Existing host configured on stable with guesthouse-pve already installed; stable now 404s.
    run_setup --suite stable
    exit_was 0
    rm -f "$S/repo-stable"

    : >"$T/calls"
    : >"$T/actions"
    run_setup_tty "" --update --suite testing
    exit_was 0
    [ "$(cat "$T/actions")" = $'help\nupdate --suite testing' ] || fail "tty --update --suite testing got: $(cat "$T/actions")"
    said "ran update: update --suite testing"
    grep -qx 'Suites: stable' "$R$SOURCES_FILE" || fail "setup.sh overwrote stable before guesthouse-pve update"
    ! grep -q '^apt-get' "$T/calls" || fail "setup.sh ran apt-get against 404 stable: $(cat "$T/calls")"

    before=$(apt_files)
    : >"$T/calls"
    : >"$T/actions"
    run_setup --update --suite testing
    exit_was 0
    [ "$(cat "$T/actions")" = $'help\nupdate --suite testing --dry-run' ] || fail "noninteractive --update --suite testing got: $(cat "$T/actions")"
    [ "$(apt_files)" = "$before" ] || fail "--update --suite testing without a terminal changed host files: $(apt_files)"
    [ ! -s "$T/calls" ] || fail "--update --suite testing without a terminal ran mutating commands: $(cat "$T/calls")"
    grep -qx 'Suites: stable' "$R$SOURCES_FILE" || fail "--update --suite testing without a terminal changed the suite"
    said "leave guesthouse-pve 0.20.0-1 as it is, as $SOURCES_FILE has stable"
    said "run guesthouse-pve update --suite testing, which shows its plan and asks"

    before=$(apt_files)
    : >"$T/calls"
    : >"$T/actions"
    run_setup --update --dry-run --suite testing
    exit_was 0
    [ "$(apt_files)" = "$before" ] || fail "--update --dry-run --suite testing changed files"
    [ ! -s "$T/calls" ] || fail "--update --dry-run --suite testing ran mutating commands: $(cat "$T/calls")"
    [ "$(cat "$T/actions")" = $'help\nupdate --suite testing --dry-run' ] || fail "dry-run --suite testing got: $(cat "$T/actions")"
}

test_setup_update_at_terminal_detects_apply_vs_legacy_packages() {
    make_fresh_host
    local SCRIPT="$T/installed-update"
    make_setup_stand_ins

    # Wave 3 package supporting apply mode.
    cat >"$SCRIPT" <<EOF
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) echo "       guesthouse-pve update [--suite stable|testing] [--refresh] [--migrate-sources] [--unhold-qemu] [--yes] [--dry-run]" ;;
    update) IFS= read -r reply; echo "apply got: \$reply"; exit 0 ;;
    *) exit 99 ;;
esac
EOF
    chmod +x "$SCRIPT"
    : >"$T/actions"
    run_setup_tty yes --update --suite testing
    exit_was 0
    [ "$(cat "$T/actions")" = $'help\nupdate' ] || fail "apply package got: $(cat "$T/actions")"
    said "apply got: yes"

    # Older package supporting only update --dry-run.
    cat >"$SCRIPT" <<EOF
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) echo "       guesthouse-pve update --dry-run" ;;
    update) echo "preview only: \$*"; exit 0 ;;
    *) exit 99 ;;
esac
EOF
    : >"$T/actions"
    run_setup_tty "" --update --suite testing
    exit_was 0
    [ "$(cat "$T/actions")" = $'help\nupdate --dry-run' ] || fail "preview-only package got: $(cat "$T/actions")"
    said "only supports update preview"
    said "preview only: update --dry-run"
    said "apt-get upgrade manually"

    # Very old package with no update command in help.
    cat >"$SCRIPT" <<EOF
#!/bin/sh
echo "\$*" >>"$T/actions"
case \$1 in
    help) echo "       guesthouse-pve check [--report]" ;;
    check) echo "fallback check"; exit 1 ;;
    *) exit 99 ;;
esac
EOF
    : >"$T/actions"
    run_setup_tty "" --update --suite testing
    exit_was 0
    [ "$(cat "$T/actions")" = $'help\ncheck' ] || fail "legacy package got: $(cat "$T/actions")"
    said "has no update command"
    said "fallback check"
}
