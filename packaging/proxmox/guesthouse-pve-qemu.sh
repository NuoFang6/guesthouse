# qemu, for packaging/proxmox/guesthouse-pve.sh, which reads this file in after guesthouse-pve-host.sh when
# it's asked for qemu. It takes the key, the repository's file, the plan and the log from there. It isn't
# run on its own. guesthouse-pve.sh says what qemu does.
# shellcheck shell=sh disable=SC2154

# The pin docs/proxmox.md has for pve-qemu-kvm, in the file host writes its own to. The repository's builds
# come first, at 1001, so apt takes the suite's, older or not, and each new one with apt upgrade. Proxmox's
# own never comes, at -1, even when it's newer or the repository is no longer among apt's sources, as a VM
# with the GPU doesn't start on it.
QEMU_PIN_TEXT='Package: pve-qemu-kvm
Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm
Pin-Priority: 1001

Package: pve-qemu-kvm
Pin: release o=Proxmox
Pin-Priority: -1'

APT_HOOK_CONF=/etc/apt/apt.conf.d/90guesthouse-pve
APT_HOOK_SCRIPT=$PACKAGE_SHARE/guesthouse-pve-apt-hook.sh
APT_HOOK_TEXT='DPkg::Pre-Install-Pkgs { "/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh || { test ! -e /usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh && cat >/dev/null; }"; };
DPkg::Tools::Options::/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh::Version "2";'

# What stops qemu before it changes anything: what stops host, but /dev/kvm, which the QEMU doesn't need.
qemu_guards() {
    check_proxmox
    [ ! -e "$(file /etc/pve/corosync.conf)" ] ||
        die "this host is in a cluster, and qemu hasn't been tried there. Each node needs the same pve-qemu-kvm, and a VM with the GPU can't migrate."
    ha=$(file /etc/pve/ha/resources.cfg)
    if [ -s "$ha" ] && grep -q '^vm:' "$ha"; then
        die "HA manages VMs here, and HA hasn't been tried with a VM that has the GPU."
    fi
    enterprise=$(enterprise_sources | tr '\n' ' ' | sed 's/ $//')
    if [ -n "$enterprise" ] && ! subscribed; then
        case " $enterprise " in
            *.list\ *) die "Proxmox's enterprise repository is on, in $enterprise, and without a subscription apt update fails at it. A .list file is changed by hand: put a # before its line, and add pve-no-subscription, as Proxmox's docs on package repositories say. Then run this again." ;;
        esac
        die "Proxmox's enterprise repository is on, in $enterprise, and without a subscription apt update fails at it. host --no-subscription turns it off and adds pve-no-subscription, as Proxmox's docs on package repositories say. Then run this again."
    fi
    # A package that dpkg left half done would come into apt's run, and its error would look like this one's.
    # pve-qemu-kvm itself is said first. dpkg --audit ends with 0 either way, so what it prints counts.
    state=$(package_state pve-qemu-kvm)
    if half_done "$state"; then
        die "pve-qemu-kvm ${state#* } is half installed: dpkg has it as ${state%% *}. dpkg --configure -a finishes it, and dpkg --audit says what's left. Then run this again."
    fi
    audit=$(dpkg --audit 2>/dev/null)
    [ -z "$audit" ] ||
        die "dpkg has packages here that aren't fully installed: $(printf '%s\n' "$audit" | sed -n 's/^ \([^ ]\{1,\}\).*/\1/p' | tr '\n' ' ' | sed 's/ $//'). dpkg --configure -a finishes them, and dpkg --audit says what's left. Then run this again."
}

# What the suite's index says of pve-qemu-kvm, read before anything changes: its newest version, without,
# or missing when the suite isn't there at all, as stable isn't before its first set. As for host, it only
# decides whether to go on and what the plan says, so it isn't checked: apt checks what it installs.
qemu_suite_state() {
    index=$(curl -fsSL --proto '=https' --max-time 30 "$PROXMOX_REPO/dists/$1/main/binary-amd64/Packages" 2>/dev/null)
    case $? in
        0) ;;
        22) echo missing && return ;;
        *) echo unreachable && return ;;
    esac
    best=''
    for found in $(printf '%s\n' "$index" | awk '/^Package: / { p = $2 } /^Version: / && p == "pve-qemu-kvm" { print $2 }'); do
        [ -n "$best" ] && ! older "$best" "$found" || best=$found
    done
    echo "${best:-without}"
}

# When a suite gets a pve-qemu-kvm, for the user who finds none there.
qemu_suite_hint() {
    case $1 in
        stable) printf '%s' " It gets one once a build has run on a card with a Guesthouse release, as one set. --suite testing takes each build the night it's made, before that run." ;;
        *) printf '%s' " It gets one the night after Proxmox's next pve-qemu-kvm, or a change to the patches. Try again later." ;;
    esac
}

# The key, as host checks it, for a source that names it.
plan_qemu_key() {
    if ! key_alone "$(file "$PKG_KEYRING")"; then
        gpg_first=''
        has gpg || gpg_first=' It installs gpg first, to check the key.'
        step key "Put Guesthouse's signing key, $PKG_KEY_FINGERPRINT, in $PKG_KEYRING, from $PKG_KEY_URL.$gpg_first" "rm $PKG_KEYRING"
    fi
}

# Where apt takes the repository from: host's file, with the suite it has unless --suite names another, or
# another file that names the repository, as it is. Without either, the file is added, as host adds it. It
# returns 1 when no source can bring it, which is left to be put right by hand.
plan_qemu_sources() {
    sources=$(file "$GPUPV_SOURCES")
    named=$(sources_of "$PROXMOX_REPO_PATTERN" | cut -d ' ' -f 2- | tr ' ' '\n' | grep . | sort -u | tr '\n' ' ' | sed 's/ $//')
    case $named in
        *' '*)
            host_by_hand "The sources name $repo with more than one suite, $named, in $(files_of "$PROXMOX_REPO_PATTERN" | tr '\n' ' ' | sed 's/ $//'). apt takes the newest pve-qemu-kvm of all of them. Keep one suite, then run qemu again."
            return 1 ;;
    esac
    others=$(files_of "$PROXMOX_REPO_PATTERN" | grep -vxF "$GPUPV_SOURCES" | tr '\n' ' ' | sed 's/ $//')
    if [ -n "$others" ]; then
        suite=$(sources_of "$PROXMOX_REPO_PATTERN" | grep -vF "$GPUPV_SOURCES " | head -n 1 | cut -d ' ' -f 2)
        ignored=''
        [ -z "$suite_given" ] || ignored=' --suite changes nothing there.'
        host_note "$others names $repo already. It's left as it is, and apt takes pve-qemu-kvm from what it names, $suite.$ignored"
        return 0
    fi
    if [ ! -f "$sources" ]; then
        plan_qemu_key
        step qemu_sources "Add $repo, $suite, in $GPUPV_SOURCES, as host adds it." "rm $GPUPV_SOURCES, then apt-get update"
        return 0
    fi
    suite_before=other
    for name in $SUITES; do
        [ "$(cat "$sources")" != "$(sources_text "$name")" ] || suite_before=$name
    done
    case $suite_before in
        other)
            if ! files_of "$PROXMOX_REPO_PATTERN" | grep -qxF "$GPUPV_SOURCES"; then
                host_by_hand "$GPUPV_SOURCES is there, but has $repo off or doesn't name it. Turn it on there, or remove the file so qemu adds it."
                return 1
            fi
            suite=$(sources_of "$PROXMOX_REPO_PATTERN" | grep -F "$GPUPV_SOURCES " | head -n 1 | cut -d ' ' -f 2)
            host_note "$GPUPV_SOURCES is there and differs from docs/proxmox.md's. It's left as it is, and apt takes pve-qemu-kvm from what it names, $suite." ;;
        "$suite") plan_qemu_key ;;
        *)
            plan_qemu_key
            if [ -z "$suite_given" ]; then
                suite=$suite_before
            else
                suite_changed=1
                step suite "Change $GPUPV_SOURCES from $suite_before to $suite. Guesthouse's package follows it too, and what's installed of it stays until $suite has a newer one." \
                    "put back Suites: $suite_before in $GPUPV_SOURCES, then apt-get update"
            fi ;;
    esac
}

# The pin, in place of what's in its file, which is kept beside it with .save at the end, as apt passes
# over that.
plan_qemu_pin() {
    pin=$(file "$PIN")
    [ "$(cat "$pin" 2>/dev/null)" != "$QEMU_PIN_TEXT" ] || return 0
    what="pve-qemu-kvm from $repo at 1001, above every other, and Proxmox's own at -1. apt takes the suite's build from then on, older or not, and each new one with apt upgrade, and never Proxmox's."
    if [ ! -e "$pin" ]; then
        pin_kept=''
        step qemu_pin "Write $PIN: $what" "rm $PIN, or while the source stays, host's pin at -1 in its place, as docs/proxmox.md says"
        return
    fi
    pin_kept=$PIN.guesthouse-pve.save
    [ ! -e "$(file "$pin_kept")" ] || pin_kept=$PIN.guesthouse-pve.$(date +%Y%m%d%H%M%S).save
    if [ "$(cat "$pin")" = "$PIN_TEXT" ]; then
        old="host's pin there, which keeps the repository's out at -1,"
    elif [ "$(cat "$pin")" = "$OLD_PIN_TEXT" ]; then
        old="host's pin from before there, at 100,"
    else
        old="the pin there"
    fi
    step qemu_pin "Write $PIN anew: $what $old is kept as $pin_kept." "mv $pin_kept $PIN"
}

plan_apt_hook() {
    [ -z "$no_apt_hook" ] || return 0
    [ ! -e "$(file "$APT_HOOK_CONF")" ] || return 0
    if [ ! -x "$(file "$APT_HOOK_SCRIPT")" ]; then
        host_note "$APT_HOOK_SCRIPT isn't installed, so the APT pre-install guard in $APT_HOOK_CONF isn't enabled."
        return 0
    fi
    step apt_hook "Write $APT_HOOK_CONF: guard pve-qemu-kvm updates against stock Proxmox builds without GPU-PV." \
        "rm $APT_HOOK_CONF"
}

# Whether apt has a version of pve-qemu-kvm from a repository, and not only as it's installed.
from_a_repository() {
    apt-cache -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache= policy pve-qemu-kvm 2>/dev/null |
        awk -v v="$1" '/Version table:/ { t = 1; next }
            t { sub(/^ *(\*\*\* )?/, "") }
            t && NF == 2 && $2 ~ /^-?[0-9]+$/ { here = $1 == v; next }
            t && here && $2 != "/var/lib/dpkg/status" { found = 1 }
            END { exit !found }'
}

# The VMs with the GPU, of either kind, that run now.
qemu_vms_running() {
    for conf in "$(file /etc/pve/qemu-server)"/*.conf; do
        [ -f "$conf" ] || continue
        id=${conf##*/}
        id=${id%.conf}
        vm_line args "$(vm_config "$conf")" | grep -Eq 'gpupv-render|amd-mode' || continue
        [ "$(qm status "$id" 2>/dev/null)" != "status: running" ] || printf ' %s' "$id"
    done
}

# Protect both the current and pending args, even on a stopped VM. Ignore snapshots.
qemu_native_vms() {
    directory=$(file /etc/pve/qemu-server)
    [ -d "$directory" ] && [ -r "$directory" ] && [ -x "$directory" ] || return 1
    for conf in "$directory"/*.conf; do
        [ -f "$conf" ] || continue
        id=${conf##*/}
        id=${id%.conf}
        case $id in *[!0-9]*) continue ;; esac
        awk -v id="$id" -v native="$NATIVE_CONTEXT_ARGS" '
            /^\[/ { snapshot = tolower($0) !~ /^\[(pve:)?pending\][[:space:]]*$/ }
            !snapshot && /^args:/ && $0 ~ native {
                printf " %s", id
                exit
            }
        ' "$conf" || return 1
    done
}

refuse_native_replacement() {
    [ -z "$lacks" ] || say "pve-qemu-kvm $version lacks: $lacks."
    die "VM$natives requires AMD native context. $repo's GPU-PV build lacks it. Use a held pve-qemu-kvm with both GPU-PV and AMD support ($BUILD_SELF --private-virgl REF). Check existing apt pins before upgrading. Nothing was changed."
}

do_qemu_sources() {
    run install -d -m 755 "$(file "${GPUPV_SOURCES%/*}")" || return 1
    sources_text "$suite" >"$(file "$GPUPV_SOURCES")" && log "sources: $GPUPV_SOURCES, $suite"
}

do_qemu_pin() {
    target=$(file "$PIN")
    run install -d -m 755 "${target%/*}" || return 1
    if [ -n "$pin_kept" ]; then
        run cp -p "$target" "$(file "$pin_kept")" || return 1
    fi
    if ! { printf '%s\n' "$QEMU_PIN_TEXT" >"$target.new" && chmod 644 "$target.new" && mv -f "$target.new" "$target"; }; then
        rm -f "$target.new"
        return 1
    fi
    log "pin: $PIN has pve-qemu-kvm from the repository at 1001, and Proxmox's at -1"
}

do_unhold() {
    run apt-mark unhold pve-qemu-kvm
}

do_apt_hook() {
    target=$(file "$APT_HOOK_CONF")
    run install -d -m 755 "${target%/*}" || return 1
    if ! { printf '%s\n' "$APT_HOOK_TEXT" >"$target.new" && chmod 644 "$target.new" && mv -f "$target.new" "$target"; }; then
        rm -f "$target.new"
        return 1
    fi
    log "apt_hook: $APT_HOOK_CONF guards pve-qemu-kvm updates"
}

# What puts a step that ran back, when a later one fails. The key stays, as it's only a key.
back_qemu_sources() {
    run rm -f "$(file "$GPUPV_SOURCES")"
}

back_suite() {
    say "  Suites: $suite_before in $GPUPV_SOURCES again."
    sources_text "$suite_before" >"$(file "$GPUPV_SOURCES")" && log "suite: $GPUPV_SOURCES has $suite_before again"
}

back_qemu_pin() {
    if [ -n "$pin_kept" ]; then
        run mv -f "$(file "$pin_kept")" "$(file "$PIN")"
    else
        run rm -f "$(file "$PIN")"
    fi
}

back_unhold() {
    run apt-mark hold pve-qemu-kvm
}

back_apt_hook() {
    run rm -f "$(file "$APT_HOOK_CONF")"
}

qemu_dry_run() {
    apt-get -s install --no-remove --allow-downgrades pve-qemu-kvm 2>&1
}

# --no-remove refuses rather than removes. The dry run shows first whether it would have to, and what apt
# takes, which is a build with GPU-PV, or nothing is installed.
do_qemu_package() {
    run apt-get update || return 1
    simulated=$(qemu_dry_run) || {
        log_dry_run
        if printf '%s\n' "$simulated" | grep -q '^The following packages will be REMOVED:'; then
            printf '%s\n' "$simulated" | sed -n '/^The following packages will be REMOVED:/,$p'
            say "  apt would have to remove those for it, and --no-remove refuses that, so it isn't installed."
        else
            printf '%s\n' "$simulated" | tail -n 5
            say "  apt can't install pve-qemu-kvm here, as it says above, so it isn't installed."
        fi
        return 1
    }
    log_dry_run
    new=$(printf '%s\n' "$simulated" | sed -n 's/^Inst pve-qemu-kvm \(\[[^]]*\] \)\{0,1\}(\([^ ]*\) .*/\2/p' | head -n 1)
    if [ -z "$new" ] && [ -z "$lacks" ]; then
        say "  apt has nothing other than $version for it here, and that has what it needs, so nothing is installed."
        return 0
    elif [ -z "$new" ]; then
        say "  apt has nothing other than $version for it here, which lacks: $lacks. So nothing is installed."
        return 1
    fi
    case $new in
        *+gpupv*) ;;
        *)
            say "  apt would take pve-qemu-kvm $new, which has no GPU-PV devices, so it isn't installed. Does the pin in $PIN count?"
            return 1 ;;
    esac
    others=$(printf '%s\n' "$simulated" | sed -n 's/^Inst \([^ ]*\) .*/\1/p' | grep -vx pve-qemu-kvm | tr '\n' ' ' | sed 's/ $//')
    lower=''
    [ -z "$version" ] || ! older "$new" "$version" || lower=', a lower version'
    words="changes pve-qemu-kvm from ${version:-none} to $new$lower"
    [ -z "$others" ] || words="$words, and installs or changes $others for it"
    say "  apt's dry run $words, and removes nothing."
    log "qemu_package: apt's dry run $words"
    run env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove --allow-downgrades pve-qemu-kvm
}

# The plan, then: a stop at a dry run, and a question unless --yes. 0 to go ahead.
qemu_go_ahead() {
    print_plan
    if [ -n "$dry_run" ]; then
        say ""
        say "That was a dry run, so nothing was changed."
        return 1
    fi
    [ -z "$yes" ] || return 0
    printf 'Go ahead? Type yes: '
    answer=''
    IFS= read -r answer </dev/tty || answer=''
    case $answer in
        y | Y | yes | Yes | YES) return 0 ;;
    esac
    say "Stopped. Nothing was changed."
    return 1
}

# Whether --suite names another suite than host's file has, which qemu changes, as host does.
suite_change_asked() {
    [ -n "$suite_given" ] && ! files_of "$PROXMOX_REPO_PATTERN" | grep -qvxF "$GPUPV_SOURCES" || return 1
    for name in $SUITES; do
        [ "$name" = "$suite" ] || [ "$(cat "$(file "$GPUPV_SOURCES")" 2>/dev/null)" != "$(sources_text "$name")" ] || return 0
    done
    return 1
}

# The plan's steps in order, each logged with how to undo it, as host's. It stops at the first that fails,
# and puts back what the steps before it changed, last first, so a refusal of apt's leaves no pin, suite or
# lifted hold behind that apt upgrade would act on.
qemu_carry_out() {
    log "qemu from $suite: start"
    ran=''
    # Each step's programs get no input, so none of them reads the plan.
    while IFS="$sep" read -r step_name step_what step_undo; do
        [ -n "$step_name" ] || continue
        say ""
        say "$step_what"
        if "do_$step_name" </dev/null; then
            log "$step_name: done. To undo: $step_undo"
            ran="$step_name $ran"
        else
            log "$step_name: failed, stopping"
            say ""
            qemu_put_back
            return 1
        fi
    done <<PLAN
$plan
PLAN
    log "qemu from $suite: done"
}

qemu_put_back() {
    # dpkg may have put the new package in before apt's run failed, as when another package's script fails,
    # or this one's does. Then the pin and the rest belong to it, and stay.
    # The first letter is what was asked for, which the hold's step changes, so it doesn't count.
    state_now=$(package_state pve-qemu-kvm)
    if [ "${state_now#?}" != "${state_before#?}" ]; then
        say "pve-qemu-kvm is ${state_now#* } now, where it was ${state_before#* }, as dpkg has put it in before apt's run failed. So what ran before stays, the pin among it, and keeps it."
        if half_done "$state_now"; then
            say "dpkg has it as ${state_now%% *}, half done. dpkg --configure -a finishes it, and dpkg --audit says what's left. Then run qemu again, or check."
        else
            say "apt's error above is of what came after it. dpkg --audit says what's left. Then run qemu again, or check."
        fi
        log "qemu: pve-qemu-kvm is ${state_now#* } (${state_now%% *}) after a failed run, so nothing was put back"
        say "$HOST_LOG says what was done."
        return
    fi
    if [ -z "$ran" ]; then
        say "That failed, so I've stopped, and nothing was changed before it. $HOST_LOG says what it was."
        return
    fi
    say "That failed, so I've stopped, and what this run changed before it goes back, last first."
    update='' kept_key=''
    for step_name in $ran; do
        case $step_name in
            key) kept_key=1 && continue ;;
            qemu_sources | suite) update=1 ;;
        esac
        command -v "back_$step_name" >/dev/null 2>&1 || continue
        if "back_$step_name" </dev/null; then
            log "$step_name: put back"
        else
            log "$step_name: putting it back failed"
            say "  Putting that back failed. Its undo: $(printf '%s' "$plan" | awk -F "$sep" -v n="$step_name" '$1 == n { print $3 }')."
        fi
    done
    [ -z "$update" ] || run apt-get update </dev/null || say "  apt-get update failed. Run it again once the sources work."
    [ -z "$kept_key" ] || say "The key stays in $PKG_KEYRING."
    say "$HOST_LOG says what was done and put back."
}

qemu_command() {
    dry_run='' yes='' suite=stable suite_given='' suite_changed='' no_apt_hook=''
    while [ $# -gt 0 ]; do
        case $1 in
            --suite)
                [ $# -gt 1 ] || die "--suite takes stable or testing."
                case " $SUITES " in
                    *" $2 "*) suite=$2 && suite_given=1 ;;
                    *) die "--suite takes stable or testing, not $2." ;;
                esac
                shift 2 ;;
            --no-apt-hook) no_apt_hook=1 && shift ;;
            --dry-run) dry_run=1 && shift ;;
            --yes) yes=1 && shift ;;
            *) die "qemu has no option $1." ;;
        esac
    done
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox host."
    qemu_guards
    repo=${PROXMOX_REPO#https://}
    status=$(package_status pve-qemu-kvm)
    version=${status#?? }
    state_before=$(package_state pve-qemu-kvm)
    [ -n "$status" ] ||
        die "pve-qemu-kvm isn't installed, and Proxmox VE has it from the start. Put one back with apt install pve-qemu-kvm, then run this again."
    lacks=$(qemu_lacks) || die "$lacks, so what it lacks isn't known, and nothing is changed. Run that by hand to see why."
    has_all="pve-qemu-kvm $version has the GPU-PV devices and what setup-vm.sh gives them"
    natives=$(qemu_native_vms) || die "Cannot read the local VM configurations. Nothing was changed."
    hold_hint="For $repo's builds in its place: apt-mark unhold pve-qemu-kvm, then qemu again."
    if [ -n "$natives" ]; then
        # A pin can replace even a working local build at the next apt upgrade.
        [ "${status%% *}" = hi ] && [ -z "$lacks" ] || refuse_native_replacement
        native_renderer_kind "$version" >/dev/null || refuse_native_replacement
        hold_hint="Keep the hold for AMD native context on VM$natives."
    fi
    held_stays=''
    if [ -z "$lacks" ]; then
        # What keeps it is what apt says, not what a file says.
        qemu_kept
        case $kept in
            hold)
                if suite_change_asked; then
                    held_stays=1
                else
                    say "$has_all, and a hold keeps it, so it stays as it is. $hold_hint"
                    say "Nothing to do."
                    return 0
                fi ;;
            pin*)
                if ! suite_change_asked; then
                    say "$has_all, and a pin keeps it, at ${kept#pin }."
                    say "Nothing to do."
                    return 0
                fi ;;
            repo*)
                if ! suite_change_asked; then
                    say "$has_all. A pin keeps pve-qemu-kvm to builds with GPU-PV, and apt upgrade puts in ${kept#repo } in its place."
                    say "Nothing to do."
                    return 0
                fi ;;
        esac
    fi
    plan_qemu_sources || {
        print_plan
        say "So nothing is done now."
        return 1
    }
    if [ -n "$held_stays" ]; then
        host_note "$has_all, and a hold keeps it, so it stays as it is, and only the suite changes. $hold_hint"
    elif [ -n "$lacks" ]; then
        host_note "pve-qemu-kvm $version lacks: $lacks."
    elif [ -z "$suite_changed" ]; then
        host_note "pve-qemu-kvm $version has the GPU-PV devices, and no hold or pin keeps it from Proxmox's next one."
    fi
    newest=$(qemu_suite_state "$suite")
    case $newest in
        unreachable) die "$repo couldn't be reached, to see what $suite has. Is the host online?" ;;
        missing) die "$repo has no $suite yet, and apt update would fail at it.$(qemu_suite_hint "$suite")" ;;
        without) [ -n "$held_stays" ] || die "$repo's $suite has no pve-qemu-kvm yet.$(qemu_suite_hint "$suite")" ;;
    esac
    if [ -n "$held_stays" ]; then
        step refresh "apt-get update, so apt reads $suite. It installs nothing." "the step above, then apt-get update"
        qemu_go_ahead || return 2
        qemu_carry_out || return 1
        say ""
        say "Done. $GPUPV_SOURCES has $suite, and pve-qemu-kvm $version stays, held. $HOST_LOG has each step and how to undo it."
        return 0
    fi
    plan_qemu_pin
    plan_apt_hook
    [ "${status%% *}" != hi ] ||
        step unhold "Take the hold off pve-qemu-kvm, as apt can't change a held package, and the hold would keep each new build out. The pin keeps it from then on." \
            "apt-mark hold pve-qemu-kvm"
    running=$(qemu_vms_running)
    keep=" VMs that run keep the QEMU they started with until they're next started."
    [ -z "$running" ] || keep="$keep VM$running runs with the GPU now."
    if from_a_repository "$version"; then
        undo="with the steps above undone, apt-get update, then apt-get install --allow-downgrades pve-qemu-kvm=$version"
    else
        undo="apt-get install --allow-downgrades ./FILE, the package of $version, which no repository here has"
    fi
    down=''
    [ -z "$version" ] || ! older "$newest" "$version" || down=" That's lower than $version, and apt goes down to it."
    step qemu_package "apt-get update, then apt-get install --no-remove --allow-downgrades pve-qemu-kvm, from $suite, once a dry run of it removes nothing. $suite's newest is $newest.$down$keep" "$undo"
    qemu_go_ahead || return 2
    # VM settings may have changed while the plan was on screen.
    natives=$(qemu_native_vms) || die "Cannot read the local VM configurations. Nothing was changed."
    [ -z "$natives" ] || refuse_native_replacement
    qemu_carry_out || return 1
    status=$(package_status pve-qemu-kvm)
    version=${status#?? }
    say ""
    if ! lacks=$(qemu_lacks); then
        say "pve-qemu-kvm $version is installed, but $lacks. Run that by hand to see why. A VM with the GPU won't start on a QEMU that doesn't."
        log "qemu: $version, but $lacks"
        return 1
    fi
    if [ -n "$lacks" ]; then
        say "pve-qemu-kvm $version is installed, and its QEMU still lacks: $lacks."
        say "A VM that setup-vm.sh sets up won't start with it. Wait for a newer build in $suite, or build one with $BUILD_SELF, as docs/proxmox.md says."
        log "qemu: $version still lacks: $lacks"
        return 1
    fi
    patches=$(dpkg-query -W -f='${Guesthouse-Patches}' pve-qemu-kvm 2>/dev/null)
    say "Done. pve-qemu-kvm $version has the GPU-PV devices and what setup-vm.sh gives them${patches:+, from the patches $patches}. $HOST_LOG has each step and how to undo it."
    log "qemu: $version${patches:+, Guesthouse-Patches $patches}"
    [ -z "$running" ] ||
        say "VM$running still runs on the QEMU it started with. A stop and start takes the new one, or qm reboot. A restart inside the guest doesn't."
    return 0
}
