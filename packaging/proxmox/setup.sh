#!/bin/sh
# The one line for Guesthouse on Proxmox VE, as root on the host:
#
#   curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh
#
# It adds Guesthouse's signed repository, pkg.ruxn.com/proxmox, with its key checked against the fingerprint
# below, installs guesthouse-pve, then opens its setup at the terminal if that release offers it. With an
# older release, without a terminal, or with --check-only, it runs check and prints the manual steps. docs/proxmox.md has the same by hand.
#
# The repository has a pve-qemu-kvm with GPU-PV too, which sorts above Proxmox's own. The pin guesthouse-pve
# host writes keeps it out at -1, also where no other source has pve-qemu-kvm, so apt upgrade leaves Proxmox's
# until guesthouse-pve qemu asks for it, and Guesthouse itself comes with host. The source and the pin are
# host's own, in the files host and qemu look for, so neither adds them again. A source or a pin that's there
# already stays as it is, and so does the suite it names, but host's pin from before, at 100, which is put
# anew. Another file that names the repository stops it before anything changes.
#
# The suite is stable, or testing with --suite: curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh -s -- --suite testing
# With --update at a terminal it refreshes pkg.ruxn.com/proxmox, upgrades guesthouse-pve and runs guesthouse-pve
# update, which asks first. Without a terminal, or with --dry-run, it changes nothing and shows the preview.
# It reads the suite's index first, and changes nothing when the suite has no guesthouse-pve. apt-get update
# reads only the repository's file, so another source that fails, as Proxmox's enterprise repository does
# without a subscription, doesn't stop it.
#
# Nothing runs until the last line, so a download that gets cut off does nothing. An interactive run returns the result of setup.
# A check-only bootstrap ends with 0 once guesthouse-pve is installed. What it changed goes in /var/log/guesthouse-pve.log,
# with host's. GUESTHOUSE_PVE_ROOT puts a folder in front of each file it reads or writes, for the tests, and
# the programs it runs come from PATH.

# These, and the functions from fingerprints to subscribed below, are host's, in packaging/proxmox/guesthouse-pve.sh
# and guesthouse-pve-host.sh, as this comes alone. The tests check they're the same.
PROXMOX_REPO=https://pkg.ruxn.com/proxmox
PROXMOX_REPO_PATTERN='pkg[.]ruxn[.]com/proxmox/?([[:space:]]|$)'
GPUPV_SOURCES=/etc/apt/sources.list.d/guesthouse-gpupv.sources
PKG_KEY_URL=https://pkg.ruxn.com/ruxn-pkg.gpg
PKG_KEY_FINGERPRINT=80BE19F31995110352B875E22425E7C41C3ACA45
PKG_KEYRING=/etc/apt/keyrings/ruxn-pkg.gpg
PIN=/etc/apt/preferences.d/guesthouse-gpupv
PIN_TEXT='Package: pve-qemu-kvm
Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm
Pin-Priority: -1'
OLD_PIN_TEXT='Package: pve-qemu-kvm
Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm
Pin-Priority: 100'
HOST_LOG=/var/log/guesthouse-pve.log
DOCS=https://github.com/ruxnlabs/guesthouse/blob/main/docs/proxmox.md
ONE_LINE='curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh'

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'guesthouse-pve setup: %s\n' "$*" >&2
    exit 1
}

file() {
    printf '%s%s' "$ROOT" "$1"
}

log() {
    printf '%s %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "setup.sh: $*" >>"$(file "$HOST_LOG")"
}

# The fingerprints of the primary keys in a keyring file, one on each line. gpg gets a home of its own,
# so it leaves none in root's.
fingerprints() {
    gpg_home=$(mktemp -d) || return 1
    gpg --homedir "$gpg_home" --batch --no-default-keyring --with-colons --show-keys "$1" 2>/dev/null |
        awk -F: '$1 == "pub" { primary = 1; next } $1 == "fpr" && primary { print $10; primary = 0 }'
    rm -rf "$gpg_home"
}

# Whether a keyring file has Guesthouse's key and no other. One with more is put anew, as a fetched one is.
key_alone() {
    [ -f "$1" ] && [ "$(fingerprints "$1" | tr '\n' ' ' | sed 's/ $//')" = "$PKG_KEY_FINGERPRINT" ]
}

# The text of the repository's file for a suite, as docs/proxmox.md has it.
sources_text() {
    printf 'Types: deb\nURIs: %s\nSuites: %s\nComponents: main\nSigned-By: %s\n' "$PROXMOX_REPO" "$1" "$PKG_KEYRING"
}

# The enabled sources whose URIs match the pattern, one "file suite..." for each. A .list file has a deb line
# for each, and a .sources file stanzas split by blank lines, where Enabled: no turns one off.
sources_of() {
    for list in "$(file /etc/apt/sources.list)" "$(file /etc/apt/sources.list.d)"/*.list; do
        [ -f "$list" ] || continue
        awk -v name="${list#"$ROOT"}" -v pattern="$1" '
            /^[[:space:]]*deb[[:space:]]/ && $0 ~ pattern {
                sub(/^[[:space:]]*deb[[:space:]]+(\[[^]]*\][[:space:]]+)?/, "")
                print name, $2
            }
        ' "$list"
    done
    for sources in "$(file /etc/apt/sources.list.d)"/*.sources; do
        [ -f "$sources" ] || continue
        awk -v name="${sources#"$ROOT"}" -v pattern="$1" '
            function stanza() {
                if (uris ~ pattern && tolower(enabled) != "no")
                    print name, suites
                uris = ""
                suites = ""
                enabled = ""
            }
            /^[[:space:]]*$/ { stanza(); next }
            /^#/ { next }
            tolower($1) == "uris:" { uris = $0 }
            tolower($1) == "suites:" { suites = $0; sub(/^[^:]*:[[:space:]]*/, "", suites) }
            tolower($1) == "enabled:" { enabled = $2 }
            END { stanza() }
        ' "$sources"
    done
}

# The files of those, each once.
files_of() {
    sources_of "$1" | awk '!seen[$1]++ { print $1 }'
}

# The enabled sources that name Proxmox's enterprise repository, one file on each line.
enterprise_sources() {
    files_of 'enterprise[.]proxmox[.]com'
}

# Whether the host has an active subscription, with which the enterprise repositories work.
subscribed() {
    pvesubscription get 2>/dev/null | grep -qix 'status: *active'
}

# Root, Proxmox VE 9, amd64, and the programs it runs.
setup_guards() {
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox VE host."
    command -v pveversion >/dev/null 2>&1 || die "there's no pveversion, so this isn't a Proxmox VE host."
    pve=$(pveversion 2>/dev/null | sed -n 's|^pve-manager/\([^/ ]*\).*|\1|p')
    case $pve in
        9.*) ;;
        '') die "pveversion said no version, and Guesthouse has run on Proxmox VE 9 alone." ;;
        *) die "this is Proxmox VE $pve, and Guesthouse has run on Proxmox VE 9 alone." ;;
    esac
    arch=$(dpkg --print-architecture 2>/dev/null) || arch=''
    [ "$arch" = amd64 ] || die "this host is ${arch:-of no architecture dpkg names}, and Guesthouse's packages are for amd64."
    command -v gpg >/dev/null 2>&1 || die "there's no gpg here, to check the key's fingerprint with. apt install gpg, then run this again."
    command -v curl >/dev/null 2>&1 || die "there's no curl here. apt install curl, then run this again."
}

# Another file that names the repository stops it before anything changes: a second suite would take the
# newest of both, and the same with another Signed-By stops apt altogether. host leaves such a file as it is.
setup_others() {
    others=$(files_of "$PROXMOX_REPO_PATTERN" | grep -vxF "$GPUPV_SOURCES" | tr '\n' ' ' | sed 's/ $//')
    [ -z "$others" ] ||
        die "$others names ${PROXMOX_REPO#https://} already, so this adds no file of its own beside it. apt install guesthouse-pve takes it from there, or take that file out and run this again. Nothing was changed."
}

# The suite the source has, when it's there already: the one host would write, or none for words of its own.
setup_suite() {
    sources=$(file "$GPUPV_SOURCES")
    suite_file=''
    [ -f "$sources" ] || return 0
    found=''
    for name in stable testing; do
        [ "$(cat "$sources")" != "$(sources_text "$name")" ] || found=$name
    done
    if [ -z "$found" ]; then
        say "- $GPUPV_SOURCES is there, with words of its own. It stays, and apt takes guesthouse-pve from what it names."
        suite=''
    elif [ "$found" != "$suite" ] && [ -n "$suite_given" ]; then
        if [ -n "$update_mode" ]; then
            say "- $GPUPV_SOURCES has $found; passing --suite $suite to guesthouse-pve update."
        else
            say "- $GPUPV_SOURCES has $found, which stays. guesthouse-pve host --suite $suite changes it."
        fi
        suite=$found suite_file=1
    else
        suite=$found suite_file=1
    fi
}

# Whether the suite has guesthouse-pve, read before anything changes. apt checks what it installs, so this
# only decides whether to go on.
setup_index() {
    [ -n "$suite" ] || return 0
    repo=${PROXMOX_REPO#https://}
    other=testing
    [ "$suite" = stable ] || other=stable
    if [ -n "$suite_file" ]; then
        how="$GPUPV_SOURCES names $suite, and guesthouse-pve host --suite $other changes it."
    else
        how="--suite $other takes that one: $ONE_LINE -s -- --suite $other"
    fi
    case $suite in
        stable) why="It gets one once a release has run on a card with its pve-qemu-kvm, and testing has each release the day it's out." ;;
        *) why="Try again later." ;;
    esac
    index=$(curl -fsSL --proto '=https' --max-time 30 "$PROXMOX_REPO/dists/$suite/main/binary-amd64/Packages" 2>/dev/null)
    case $? in
        0) ;;
        22) die "$repo has no $suite yet. $why $how
Nothing was changed." ;;
        *) die "$repo couldn't be reached, to see what $suite has. Is the host online? Nothing was changed." ;;
    esac
    printf '%s\n' "$index" | grep -qx 'Package: guesthouse-pve' && return 0
    die "$repo's $suite has no guesthouse-pve yet. $why $how
Nothing was changed."
}

# Proxmox's enterprise repository without a subscription, and no other source with Proxmox VE's updates, as
# on a fresh host. Nothing here stops at it, as its own update reads only its file, but it says so.
setup_enterprise() {
    enterprise=$(enterprise_sources | tr '\n' ' ' | sed 's/ $//')
    [ -n "$enterprise" ] && ! subscribed && [ -z "$(files_of 'download[.]proxmox[.]com/debian/pve')" ] || return 0
    say "- Proxmox's enterprise repository is on, in $enterprise, with no subscription, and no other source brings Proxmox VE's updates. The pin keeps the repository's pve-qemu-kvm out all the same. guesthouse-pve host --no-subscription turns it off and adds pve-no-subscription."
}

# The key, once its fingerprint is the one above alone. A keyring with it alone stays, and one with more, or
# another, is put anew.
setup_key() {
    keyring=$(file "$PKG_KEYRING")
    if key_alone "$keyring"; then
        say "- $PKG_KEYRING has the key $PKG_KEY_FINGERPRINT already."
        return
    fi
    new=$(mktemp) || die "mktemp failed."
    curl -fsSL --proto '=https' --max-time 60 -o "$new" "$PKG_KEY_URL" || {
        rm -f "$new"
        die "the key couldn't be fetched from $PKG_KEY_URL. Nothing was changed."
    }
    got=$(fingerprints "$new" | tr '\n' ' ' | sed 's/ $//')
    if [ "$got" != "$PKG_KEY_FINGERPRINT" ]; then
        rm -f "$new"
        die "the key from $PKG_KEY_URL isn't $PKG_KEY_FINGERPRINT alone, but ${got:-no key gpg can read}. Nothing was changed."
    fi
    { install -d -m 755 "${keyring%/*}" && chmod 644 "$new" && mv -f "$new" "$keyring"; } || {
        rm -f "$new"
        die "$PKG_KEYRING couldn't be written."
    }
    say "- The key from $PKG_KEY_URL is $PKG_KEY_FINGERPRINT, and is in $PKG_KEYRING now."
    log "key: $PKG_KEYRING"
}

# A file's text, written beside it first, so it's never half there.
put_text() {
    { install -d -m 755 "${1%/*}" && printf '%s\n' "$2" >"$1.new" && chmod 644 "$1.new" && mv -f "$1.new" "$1"; } || {
        rm -f "$1.new"
        return 1
    }
}

# The pin first, so the source never names the repository without it. host's from before, at 100, goes, as
# apt took the repository's pve-qemu-kvm over it where no other source had one.
setup_sources() {
    pin=$(file "$PIN")
    if [ -e "$pin" ] && [ "$(cat "$pin")" != "$OLD_PIN_TEXT" ]; then
        say "- $PIN is there already, and stays as it is. It says where apt takes pve-qemu-kvm from."
    else
        put_text "$pin" "$PIN_TEXT" || die "$PIN couldn't be written."
        say "- $PIN keeps the repository's pve-qemu-kvm out, at -1, so apt keeps Proxmox's."
        log "pin: $PIN keeps the repository's pve-qemu-kvm out, at -1"
    fi
    [ ! -f "$sources" ] || return 0
    put_text "$sources" "$(sources_text "$suite")" || die "$GPUPV_SOURCES couldn't be written."
    say "- $GPUPV_SOURCES has ${PROXMOX_REPO#https://}, $suite."
    log "sources: $GPUPV_SOURCES, $suite"
}

# apt-get update of the repository's file alone, then guesthouse-pve. --no-remove refuses rather than removes.
setup_package() {
    say "- apt-get update, of $GPUPV_SOURCES alone:"
    apt-get update -o "Dir::Etc::SourceList=$sources" -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 </dev/null ||
        die "apt-get update failed for $GPUPV_SOURCES. The key, the source and the pin stay, and apt remove guesthouse-pve, then rm $GPUPV_SOURCES $PIN, takes them out."
    say "- apt-get install --no-remove --no-install-recommends guesthouse-pve:"
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --no-install-recommends guesthouse-pve </dev/null ||
        die "apt couldn't install guesthouse-pve, and says why above. The key, the source and the pin stay."
    version=$(dpkg-query -W -f='${db:Status-Abbrev}${Version}\n' guesthouse-pve 2>/dev/null | sed -n 's/^[a-z]i *//p' | head -n 1)
    [ -n "$version" ] || die "apt ended, but guesthouse-pve isn't installed."
    log "package: guesthouse-pve $version"
}

# Whether there's a terminal to ask at. The script itself is on the input, as curl | sh runs it, so a
# question is read from /dev/tty.
at_terminal() {
    [ -t 1 ] && ( : </dev/tty ) 2>/dev/null
}

# The version of guesthouse-pve that dpkg has installed, or nothing.
installed_version() {
    dpkg-query -W -f='${db:Status-Abbrev}${Version}\n' guesthouse-pve 2>/dev/null | sed -n 's/^[a-z]i *//p' | head -n 1
}

# What the installed guesthouse-pve's update does, from its help's synopsis: apply, preview (update --dry-run
# alone, as releases before apply have it) or none.
update_kind() {
    usage=$("$command" help </dev/null) || usage=''
    if printf '%s\n' "$usage" | grep -Eq '^[[:space:]]*(packaging/proxmox/guesthouse-pve[.]sh|guesthouse-pve) update($|[[:space:]]+\[)'; then
        echo apply
    elif printf '%s\n' "$usage" | grep -Eq '^[[:space:]]*(packaging/proxmox/guesthouse-pve[.]sh|guesthouse-pve) update[[:space:]]'; then
        echo preview
    else
        echo none
    fi
}

# Whether --suite asks for another suite than the file has, with guesthouse-pve installed. Then setup.sh
# leaves the package as it is, and guesthouse-pve update --suite switches the file after it asks.
suite_switch_asked() {
    [ -n "$suite_given" ] && [ "$requested_suite" != "$suite" ] && [ -x "$command" ]
}

# --update without a terminal, or with --dry-run, changes nothing: no file is written and apt-get doesn't
# run. It says what a run at a terminal would do, then shows the installed guesthouse-pve's own preview,
# which only reads, or its check when it has no update.
setup_update_preview() {
    why='There is no terminal to ask at'
    [ -z "$dry_run" ] || why='This is a dry run'
    say ""
    if [ ! -x "$command" ]; then
        say "$why, and guesthouse-pve isn't installed yet. At a terminal, setup.sh --update would:"
        say "  - ensure the signing key in $PKG_KEYRING"
        say "  - ensure the QEMU pin in $PIN"
        say "  - ensure the repository source in $GPUPV_SOURCES (${suite:-custom})"
        say "  - run apt-get update for $GPUPV_SOURCES and install guesthouse-pve"
        say "  - run guesthouse-pve update, which shows its plan and asks before it changes anything"
        say "Nothing was changed."
        return 2
    fi
    version=$(installed_version)
    kind=$(update_kind)
    say "$why, so nothing was changed: no file, and no apt-get. At a terminal, setup.sh --update would:"
    say "  - ensure the signing key in $PKG_KEYRING and the QEMU pin in $PIN"
    if suite_switch_asked; then
        say "  - leave guesthouse-pve ${version:-} as it is, as $GPUPV_SOURCES has ${suite:-words of its own}"
        if [ "$kind" = apply ]; then
            say "  - run guesthouse-pve update --suite $requested_suite, which shows its plan and asks before it switches the file or installs anything"
        else
            say "  - show this guesthouse-pve's update preview or check, as it can't switch the suite"
        fi
    else
        say "  - run apt-get update for $GPUPV_SOURCES alone and upgrade guesthouse-pve ${version:-} from it"
        say "  - run guesthouse-pve update, which shows its plan and asks before it changes anything"
    fi
    say ""
    case $kind in
        apply)
            say "guesthouse-pve ${version:-}'s update preview, which changes nothing:"
            if suite_switch_asked; then
                "$command" update --suite "$requested_suite" --dry-run </dev/null
            else
                "$command" update --dry-run </dev/null
            fi
            return $? ;;
        preview)
            say "guesthouse-pve ${version:-}'s update preview, which changes nothing:"
            "$command" update --dry-run </dev/null
            return $? ;;
    esac
    say "guesthouse-pve ${version:-} has no update command. Its check, which changes nothing:"
    "$command" check </dev/null
    return 0
}

# --update at a terminal: guesthouse-pve update, which shows its plan and asks, when the installed release
# has it, or else its preview or check.
setup_run_update() {
    case $(update_kind) in
        apply)
            if [ -n "$suite_given" ] && [ "$requested_suite" != "$suite" ]; then
                "$command" update --suite "$requested_suite" </dev/tty
            else
                "$command" update </dev/tty
            fi
            return $? ;;
        preview)
            say "guesthouse-pve ${version:-installed} only supports update preview. Showing the update plan:"
            say ""
            "$command" update --dry-run </dev/null
            rc=$?
            say ""
            say "This release of guesthouse-pve does not apply updates automatically. Review the plan above and run apt-get upgrade manually if safe."
            return "$rc" ;;
    esac
    say "guesthouse-pve ${version:-installed} has no update command. Running check instead:"
    say ""
    "$command" check </dev/null
    return 0
}

setup_main() {
    ROOT=${GUESTHOUSE_PVE_ROOT:-}
    suite=stable suite_given='' check_only='' update_mode='' dry_run=''
    while [ $# -gt 0 ]; do
        case $1 in
            --suite)
                case ${2:-} in
                    stable | testing) suite=$2 && suite_given=1 ;;
                    *) die "--suite takes stable or testing." ;;
                esac
                shift 2 ;;
            --check-only) check_only=1 && shift ;;
            --update) update_mode=1 && shift ;;
            --dry-run) dry_run=1 && shift ;;
            -h | --help)
                say "Usage, as root on a Proxmox VE 9 host: $ONE_LINE"
                say "Options after sh -s --: --suite stable|testing, --check-only, --update, --dry-run."
                say "It adds pkg.ruxn.com/proxmox, installs guesthouse-pve from there and opens its setup at the terminal if available. --update, at a terminal, upgrades guesthouse-pve and runs guesthouse-pve update, which asks first. Without a terminal, or with --dry-run, it changes nothing and shows the preview. --check-only stops after check. $DOCS"
                return 0 ;;
            *) die "there's no option $1. There's --suite stable|testing, --check-only, --update and --dry-run." ;;
        esac
    done
    [ -z "$update_mode" ] || [ -z "$check_only" ] || die "--update and --check-only cannot be used together."
    [ -z "$dry_run" ] || [ -n "$update_mode" ] || die "--dry-run is used with --update."
    requested_suite=$suite
    setup_guards
    say "Guesthouse for Proxmox VE $pve, from ${PROXMOX_REPO#https://}."
    setup_others
    setup_suite
    command=$(file /usr/sbin/guesthouse-pve)
    if [ -n "$update_mode" ] && { [ -n "$dry_run" ] || ! at_terminal; }; then
        setup_update_preview
        return $?
    fi
    skip_package=''
    if [ -n "$update_mode" ] && suite_switch_asked; then
        saved_suite=$suite saved_suite_file=$suite_file
        suite=$requested_suite suite_file=''
        setup_index
        suite=$saved_suite suite_file=$saved_suite_file
        skip_package=1
    else
        setup_index
    fi
    setup_enterprise
    setup_key
    setup_sources
    if [ -z "$skip_package" ]; then
        setup_package
    else
        version=$(installed_version)
    fi
    [ -x "$command" ] || die "guesthouse-pve ${version:-} is installed, but /usr/sbin/guesthouse-pve isn't there."
    say ""
    if [ -n "$update_mode" ]; then
        setup_run_update
        return $?
    fi
    # help exists in the first package too. Match a whole command synopsis, never prose
    # mentioning setup-vm.sh, or a release number inferred from the repository.
    if [ -z "$check_only" ] && [ -t 1 ] && ( : </dev/tty ) 2>/dev/null; then
        usage=$("$command" help </dev/null) || usage=''
        if printf '%s\n' "$usage" | grep -Eq '^[[:space:]]*(packaging/proxmox/guesthouse-pve[.]sh|guesthouse-pve) setup$'; then
            "$command" setup </dev/tty
            return $?
        fi
        say "guesthouse-pve $version has no interactive setup. The manual steps follow."
    fi
    say "guesthouse-pve $version is installed. Its check, which changes nothing:"
    say ""
    "$command" check </dev/null
    say ""
    say "Next, as root. Each shows its plan and how to undo it, and asks first:"
    say "  guesthouse-pve host      a user for Guesthouse, Guesthouse's package, Landlock on the kernel's line"
    say "  guesthouse-pve qemu      the pve-qemu-kvm with the GPU-PV devices, in place of Proxmox's"
    say "  reboot, when host says so, for Landlock"
    say "  guesthouse-pve vm new    create the Windows VM. guesthouse-pve help lists the card and driver options for this release."
    say "guesthouse-pve check says what's left at any time. $DOCS says more."
}

# In braces, so that a download cut off anywhere in this line, even right after the name, is a syntax error.
{ setup_main "$@"; }
