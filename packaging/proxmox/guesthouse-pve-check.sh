# check, for packaging/proxmox/guesthouse-pve.sh, which reads this file in when it's asked for check or setup.
# It takes ROOT, the results and the functions host, qemu and vm share with check from there. It isn't run on
# its own. guesthouse-pve.sh says what check does.
# shellcheck shell=sh disable=SC2154

# --- The host ---

check_cluster() {
    if [ -e "$(file /etc/pve/corosync.conf)" ]; then
        warning "Cluster" "This host is in a cluster." \
            "A cluster hasn't been tried. Each node needs its own package, and a VM with the GPU can't migrate."
    else
        ok "Cluster" "This host is on its own."
    fi
    ha=$(file /etc/pve/ha/resources.cfg)
    if [ -s "$ha" ] && grep -q '^vm:' "$ha"; then
        warning "High availability" "HA manages VMs here." "HA hasn't been tried with a VM that has the GPU."
    fi
}

# A fresh Proxmox VE has its enterprise repositories on. Without a subscription apt update fails at them,
# and nothing can be installed until they're off.
check_sources() {
    enterprise=$(enterprise_sources | tr '\n' ' ' | sed 's/ $//')
    if [ -z "$enterprise" ]; then
        ok "Package sources" "No enterprise repository is on."
    elif subscribed; then
        ok "Package sources" "Proxmox's enterprise repository is on, in $enterprise, with a subscription."
    else
        warning "Package sources" "Proxmox's enterprise repository is on, in $enterprise." \
            "Without a subscription apt update fails at it. host --no-subscription turns it off (Enabled: no) and adds the no-subscription one, as Proxmox's docs on package repositories say."
    fi
}

# Where Guesthouse's package gets its updates. With its own apt repository on, apt takes each release from
# there the day it's out, as it's newer, and not the one the Proxmox repository has with its pve-qemu-kvm.
check_guesthouse_source() {
    own=$(files_of "$OWN_REPO_PATTERN" | tr '\n' ' ' | sed 's/ $//')
    ours=$(sources_of "$PROXMOX_REPO_PATTERN" | head -n 1)
    package=$(installed guesthouse)
    if [ -n "$own" ]; then
        warning "Guesthouse's source" "Guesthouse's own apt repository is on, in $own." \
            "apt takes each release from there the day it's out, before ${PROXMOX_REPO#https://} has it with the pve-qemu-kvm it ran with on a card. host moves $OWN_SOURCES aside. Another file, take it out by hand."
    elif [ -n "$ours" ]; then
        ok "Guesthouse's source" "${PROXMOX_REPO#https://}, ${ours#* }, in ${ours%% *}."
    elif [ -n "$package" ]; then
        warning "Guesthouse's source" "Its package is installed, $package, and no source brings its updates." \
            "host adds ${PROXMOX_REPO#https://}, as docs/proxmox.md says."
    fi
}

check_kvm() {
    if [ -e "$(file /dev/kvm)" ]; then
        ok "Virtualization" "/dev/kvm is there."
    else
        fail "Virtualization" "There's no /dev/kvm." "Turn virtualization on in the firmware's settings."
    fi
}

# The words in modprobe's files and the kernel's line that keep a driver off a card, or give a card to
# vfio-pci for passthrough, each with where it is.
passthrough_words() {
    cmdline=$(cat "$(file /proc/cmdline)" 2>/dev/null)
    for word in $cmdline; do
        case $word in
            vfio-pci.ids=* | vfio_pci.ids=* | modprobe.blacklist=* | module_blacklist=*) printf 'kernel line: %s\n' "$word" ;;
        esac
    done
    for conf in "$(file /etc/modprobe.d)"/*.conf; do
        [ -f "$conf" ] || continue
        sed -n -e 's/^[[:space:]]*\(blacklist[[:space:]].*\)/\1/p' \
            -e 's/^[[:space:]]*\(install[[:space:]].*\)/\1/p' \
            -e 's/^[[:space:]]*\(options[[:space:]]\{1,\}vfio[-_]pci[[:space:]].*\)/\1/p' \
            -e 's/^[[:space:]]*\(softdep[[:space:]].*vfio.*\)/\1/p' "$conf" |
            while IFS= read -r line; do
                printf '%s: %s\n' "${conf#"$ROOT"}" "$line"
            done
    done
}

# Of those, what touches this card: its ID, or its own maker's driver. Another maker's driver, such as
# nouveau beside nvidia, is no matter.
blocks_for() {
    printf '%s\n' "$words" | grep -Ei -e "$1" \
        -e "(blacklist|install)[[:space:]]+($2)([[:space:]]|$)" \
        -e "softdep[[:space:]]+($2)[[:space:]].*vfio" \
        -e "blacklist=(.*,)?($2)(,|$)" | tr '\n' ';' | sed 's/;$//; s/;/; /g'
}

check_cards() {
    usable=0
    available_cards=''
    unusable=''
    words=$(passthrough_words)
    for dev in "$(file /sys/bus/pci/devices)"/*; do
        [ -r "$dev/class" ] || continue
        case $(cat "$dev/class") in
            0x03*) ;;
            *) continue ;;
        esac
        address=${dev##*/}
        vendor=$(sed 's/^0x//' "$dev/vendor")
        device=$(sed 's/^0x//' "$dev/device")
        id=$vendor:$device
        card_details || continue
        title="$maker card $id at $address"
        found="driver ${host_driver:-none}${render:+, $render}."
        blocks=$(blocks_for "$id" "$drivers")
        # A card that can't be the GPU is held back until it's known whether another one can, as a second card
        # may be meant for passthrough.
        if [ "$bound" = no ]; then
            case $host_driver in
                vfio-pci)
                    unusable="$unusable$title$sep$found It's given to vfio-pci, for passthrough.${blocks:+ Found: $blocks.}$sep"
                    unusable="${unusable}GPU-PV needs the host's own driver ($want) on the card. Take the card's ID out of vfio-pci's options and anything else found, run update-initramfs -u -k all, and reboot.
"
                    ;;
                '')
                    unusable="$unusable$title$sep$found No driver has it.${blocks:+ Found: $blocks.}$sep"
                    unusable="${unusable}GPU-PV needs the host's own driver ($want) on the card. Is it kept off, or not installed?
"
                    ;;
                *)
                    unusable="$unusable$title$sep$found${sep}GPU-PV needs $want on the card, not $host_driver.
"
                    ;;
            esac
            continue
        fi
        # The daemon opens an AMD or Intel card by its render node. NVIDIA's daemon talks to nvidia's own device.
        if [ -z "$render" ] && [ "$vendor" != 10de ]; then
            unusable="$unusable$title$sep$found It has no render node.${sep}The daemon opens the card's /dev/dri/renderD node.
"
            continue
        fi
        usable=$((usable + 1))
        available_cards="${available_cards}$address $maker $id
"
        case " $PROXMOX_RAN_CARDS " in
            *" $id "*) ok "$title" "$found It has run under Proxmox." ;;
            *) note "$title" "$found It hasn't run under Proxmox yet." \
                "Whether Guesthouse knows it is guesthouse-check's line below. A check --report in an issue helps." ;;
        esac
        [ -z "$blocks" ] || warning "$title" "These would keep $want off it at the next boot: $blocks." \
            "Take them out, then update-initramfs -u -k all."
    done
    while IFS="$sep" read -r title found fix; do
        [ -n "$title" ] || continue
        if [ "$usable" -gt 0 ]; then
            note "$title" "$found It can't be the GPU for GPU-PV. That's no matter if it's meant for something else."
        else
            fail "$title" "$found" "$fix"
        fi
    done <<EOF
$unusable
EOF
    [ "$usable" -gt 0 ] || fail "GPU" "There's no AMD, NVIDIA or Intel card with its own driver."
}

check_landlock() {
    lsm=$(cat "$(file /sys/kernel/security/lsm)" 2>/dev/null)
    case ,$lsm, in
        *,landlock,*)
            ok "Landlock" "The kernel runs it."
            return ;;
    esac
    where=$(boot_loader "$(lsm_line "$lsm")")
    current=$(sed -n 's/.*\(lsm=[^ ]*\).*/\1/p' "$(file /proc/cmdline)" 2>/dev/null)
    [ -z "$current" ] || where="$where, in place of $current"
    fail "Landlock" "It's off: the kernel runs ${lsm:-no modules it names}." \
        "Guesthouse makes the guest in its jail, which needs it. $where, and reboot the host."
}

check_memory() {
    total=$(mib_of MemTotal)
    available=$(mib_of MemAvailable)
    shm=$(df -Pk "$(file /dev/shm)" 2>/dev/null | awk 'NR == 2 { print int($2 / 1024) }')
    huge=$(sed -n 's/^HugePages_Total: *\([0-9]*\)$/\1/p' "$(file /proc/meminfo)" 2>/dev/null)
    size=$(sed -n 's/^Hugepagesize: *\([0-9]*\) kB$/\1/p' "$(file /proc/meminfo)" 2>/dev/null)
    ok "Memory" "${total:-?} MiB, ${available:-?} available now. /dev/shm holds ${shm:-?} MiB."
    if [ "${huge:-0}" -gt 0 ]; then
        warning "Huge pages" "$huge pages of ${size:-?} kB are set aside." \
            "A GPU-PV guest's RAM is a file in /dev/shm and can't use them, so they're lost to it."
    fi
}

# --- QEMU ---

check_qemu() {
    status=$(package_status pve-qemu-kvm)
    version=${status#?? }
    repo=${PROXMOX_REPO#https://}
    if [ -z "$status" ]; then
        state=$(package_state pve-qemu-kvm)
        if half_done "$state"; then
            fail "pve-qemu-kvm" "${state#* }, half installed: dpkg has it as ${state%% *}." \
                "dpkg --configure -a finishes it, and dpkg --audit says what's left. VMs may not start until then."
        else
            fail "pve-qemu-kvm" "It isn't installed." "Proxmox VE needs it. apt install pve-qemu-kvm, then $SELF qemu."
        fi
        return
    fi
    case $version in
        *+gpupv*) ;;
        *)
            fail "pve-qemu-kvm" "$version, Proxmox's own, which has no GPU-PV devices." \
                "$SELF qemu puts in the build from $repo, with a pin that keeps it. Or build one with $BUILD_SELF $version, install it and hold it, as docs/proxmox.md says."
            # As when no other source has pve-qemu-kvm, and host's pin from before, at 100, is there.
            candidate=$(apt-cache -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache= policy pve-qemu-kvm 2>/dev/null |
                sed -n 's/^ *Candidate: *//p' | head -n 1)
            case $candidate in
                *+gpupv*) warning "pve-qemu-kvm, kept" "apt upgrade puts in $candidate in its place, though qemu wasn't asked." \
                    "host's pin at -1 in /etc/apt/preferences.d/guesthouse-gpupv keeps it out, and $SELF host writes it. Or $SELF qemu takes it on purpose." ;;
            esac
            return ;;
    esac
    if ! missing=$(qemu_lacks) && [ -n "$missing" ]; then
        fail "pve-qemu-kvm" "$version, but $missing, so its devices can't be checked." \
            "Run that by hand to see why. VMs with the GPU won't start on a QEMU that doesn't."
        return
    fi
    if [ -n "$missing" ]; then
        fail "pve-qemu-kvm" "$version, but its QEMU lacks: $missing." \
            "$SELF qemu puts in a newer build from $repo, or build it again with $BUILD_SELF."
        return
    fi
    ok "pve-qemu-kvm" "$version, with the GPU-PV devices."
    qemu_kept
    case $kept in
        hold) ok "pve-qemu-kvm, kept" "A hold keeps it." ;;
        pin*) ok "pve-qemu-kvm, kept" "A pin keeps it, at priority ${kept#pin }." ;;
        repo*) note "pve-qemu-kvm, kept" "A pin keeps pve-qemu-kvm to builds with GPU-PV, and apt upgrade puts in ${kept#repo } in its place." ;;
        *) warning "pve-qemu-kvm, kept" "No hold or pin keeps it." \
            "The next update of Proxmox's QEMU puts its package back, and VMs with the GPU stop starting. $SELF qemu pins it to $repo's builds, or apt-mark hold pve-qemu-kvm for a build of your own." ;;
    esac
    base=$(base_version "$version")
    newest=${newest%% *}
    if [ -n "$newest" ] && older "$base" "$newest"; then
        case $kept in
            pin* | repo*) fix="With the pin, apt upgrade brings $repo's build of it once the suite has one." ;;
            *) fix="Its fixes don't come until it's built: $BUILD_SELF newest, then install and hold it." ;;
        esac
        warning "pve-qemu-kvm, Proxmox's newest" "Proxmox has $newest, and this build is of $base." "$fix"
    elif [ -n "$newest" ]; then
        ok "pve-qemu-kvm, Proxmox's newest" "$newest, the same as this build's."
    fi
}

# --- Guesthouse ---

# The users with a Guesthouse, one "name uid home program" on each line: those with an install of
# install.sh's in their home, and, when Guesthouse's package is installed, those in the group kvm, as
# host sets them up. A user's own install comes first for them.
guesthouse_users() {
    awk -F: '$3 >= 1000 && $3 < 65534 { print $1, $3, $6 }' "$(file /etc/passwd)" 2>/dev/null | while read -r name uid home; do
        if [ -x "$(file "$home/.local/lib/guesthouse/current/guesthouse-vm")" ]; then
            printf '%s %s %s %s\n' "$name" "$uid" "$home" "$home/.local/lib/guesthouse/current"
        elif [ -x "$(file "$PACKAGE_PROGRAM/guesthouse-vm")" ] && in_group "$name" kvm; then
            printf '%s %s %s %s\n' "$name" "$uid" "$home" "$PACKAGE_PROGRAM"
        fi
    done
}

check_guesthouse() {
    users=$(guesthouse_users)
    if [ -z "$users" ]; then
        if [ -x "$(file "$PACKAGE_PROGRAM/guesthouse-vm")" ]; then
            fail "Guesthouse" "Its package is installed, and no ordinary user is in the group kvm to use it." \
                "$SELF host --user NAME sets one up."
        else
            fail "Guesthouse" "No user here has it installed." \
                "$SELF host sets up a user and installs it. By hand: an ordinary user, with lingering on and in the groups kvm and render, as docs/headless.md says."
        fi
        return
    fi
    while read -r name uid home program; do
        one_user "$name" "$uid" "$home" "$program"
    done <<EOF
$users
EOF
}

# What a user's Guesthouse has, and what its own guesthouse-check says, run as the user.
one_user() {
    name=$1 uid=$2 home=$3 program=$4
    who=$(shown "$name")
    release=$(sed -n 's/^version=//p' "$(file "$program/RELEASE")" 2>/dev/null)
    ok "Guesthouse, $who" "${release:-an unnamed version}, in $program."
    missing=''
    in_group "$name" kvm || missing="$missing kvm"
    in_group "$name" render || missing="$missing render"
    [ -z "$missing" ] || fail "Guesthouse, $who's groups" "$who isn't in:$missing." "usermod -aG kvm,render $who, then log in again."
    [ -e "$(file "/var/lib/systemd/linger/$name")" ] ||
        fail "Guesthouse, $who's lingering" "It's off." "loginctl enable-linger $who, so the daemon has /run/user/$uid without a login."
    if [ ! -d "$(file "$program/guest")" ]; then
        fail "Guesthouse, $who's GPU files" "$program/guest isn't there." \
            "The installer leaves them out when guesthouse-check couldn't open /dev/kvm, as happens before the group kvm counts. Log in again and run install.sh once more."
    fi
    # Its lines are check, the state, the title, what was found and the fix, split by tabs, as check.rs says.
    # They come from a program in the user's home, so nothing but plain text of them reaches root's terminal.
    printed=$(setsid -w runuser -u "$name" -- env -i HOME="$home" USER="$name" LOGNAME="$name" PATH=/usr/local/bin:/usr/bin:/bin \
        XDG_RUNTIME_DIR="/run/user/$uid" timeout "$CHECK_SECONDS" "$(file "$program/guesthouse-check")" </dev/null 2>/dev/null) || {
        warning "guesthouse-check, $who" "It didn't run." "Run it as $who to see why."
        return
    }
    lines=$(printf '%s\n' "$printed" | tr -d '\000-\010\013-\037\177' | tr "$tab" "$sep")
    while IFS="$sep" read -r kind state title text fix; do
        case $kind:$state in
            check:ok) ok "guesthouse-check: $title" "$text" ;;
            check:warning) warning "guesthouse-check: $title" "$text" "$fix" ;;
            check:failed) fail "guesthouse-check: $title" "$text" "$fix" ;;
            gpu:no) fail "guesthouse-check: GPU" "It says this PC can't run GPU machines." "Its lines above say why." ;;
        esac
    done <<EOF
$lines
EOF
}

# Guesthouse makes the guest with these, and its installer brings none of them.
check_packages() {
    missing=''
    for package in swtpm 7zip genisoimage; do
        [ -n "$(installed "$package")" ] || missing="$missing $package"
    done
    if [ -n "$missing" ]; then
        fail "Packages for making a Windows guest" "Not installed:$missing." \
            "apt install$missing. Never qemu-utils, which removes Proxmox VE."
    else
        ok "Packages for making a Windows guest" "swtpm, 7zip and genisoimage."
    fi
}

# Guesthouse's installer adds two lines to swtpm's AppArmor profile when AppArmor runs and the profile is
# there, and only if swtpm was installed when it ran.
check_swtpm_rule() {
    [ -n "$(installed swtpm)" ] || return 0
    grep -qw apparmor "$(file /sys/kernel/security/lsm)" 2>/dev/null || return 0
    [ -f "$(file /etc/apparmor.d/usr.bin.swtpm)" ] || return 0
    rules=$(file /etc/apparmor.d/local/usr.bin.swtpm)
    if grep -qxF "$SWTPM_RULE" "$rules" 2>/dev/null && grep -qxF "$SWTPM_SOCKET_RULE" "$rules" 2>/dev/null; then
        ok "swtpm's AppArmor rules" "Both of Guesthouse's lines are there."
    else
        fail "swtpm's AppArmor rules" "/etc/apparmor.d/local/usr.bin.swtpm lacks Guesthouse's lines." \
            "Guesthouse's installer adds them only when swtpm is there before it runs. Run install.sh again, or reinstall Guesthouse's package."
    fi
}

# --- The VMs ---

check_vms() {
    seen_slots=''
    any=''
    for conf in "$(file /etc/pve/qemu-server)"/*.conf; do
        [ -f "$conf" ] || continue
        vmid=${conf##*/}
        vmid=${vmid%.conf}
        config=$(vm_config "$conf")
        args=$(vm_line args "$config")
        case $args in
            *gpupv-render*) any=1 && check_windows_vm ;;
        esac
        if printf '%s\n' "$args" | grep -Eq "$NATIVE_CONTEXT_ARGS"; then
            any=1
            check_native_vm
        fi
    done
    for file in "$(file /etc/guesthouse/proxmox)"/*.conf; do
        [ -f "$file" ] || continue
        id=${file##*/}
        id=${id%.conf}
        [ -f "$(file "/etc/pve/qemu-server/$id.conf")" ] ||
            warning "/etc/guesthouse/proxmox/$id.conf" "There's no VM $id." \
                "setup-vm.sh counts its slot as taken until the file goes."
    done
    [ -n "$any" ] || note "VMs" "None has the GPU's words yet." "$SETUP_VM_SELF sets one up."
}

# A failed result for the VM being checked, which then isn't ok.
problem() {
    fail "$title" "$1" "$2"
    problems=1
}

check_windows_vm() {
    title="VM $vmid"
    # Proxmox's default when there's no line.
    memory=$(vm_line memory "$config")
    memory=${memory:-512}
    balloon=$(vm_line balloon "$config")
    hook=$(vm_line hookscript "$config")
    bios=$(vm_line bios "$config")
    machine=$(vm_line machine "$config")
    ram_size=$(printf '%s\n' "$args" | sed -n 's/.*memory-backend-file,id=ram0,size=\([0-9]*\)G,.*/\1/p')
    ram_vm=$(printf '%s\n' "$args" | sed -n -e 's|.*id=ram0,[^ ]*mem-path=/dev/shm/gpupv-ram\.\([0-9]*\),.*|\1|p' \
        -e 's|.*id=ram0,[^ ]*mem-path=/run/guesthouse-pve/\([0-9]*\)/ram,.*|\1|p')
    window_vm=$(printf '%s\n' "$args" | sed -n -e 's|.*id=gpio,[^ ]*mem-path=/dev/shm/gpupv-window\.\([0-9]*\),.*|\1|p' \
        -e 's|.*id=gpio,[^ ]*mem-path=/run/guesthouse-pve/\([0-9]*\)/window,.*|\1|p')
    # The run folder is the uid's, and its slot names it: run for slot 0, run-N for the others.
    run=$(printf '%s\n' "$args" | sed -n 's|.*path=\(/run/user/[0-9]*/guesthouse/run[-0-9]*\)/vgpu\.sock,.*|\1|p')
    run_uid=$(printf '%s\n' "$run" | sed -n 's|^/run/user/\([0-9]*\)/.*|\1|p')
    case $run in
        */run) slot=0 ;;
        */run-[1-3]) slot=${run##*-} ;;
        *) slot='' ;;
    esac
    problems=0
    [ "$bios" = ovmf ] || problem "bios: ${bios:-seabios}." "Windows with GPU-PV needs bios: ovmf."
    case ,$machine, in
        ,q35* | ,pc-q35* | *,type=q35* | *,type=pc-q35*) ;;
        *) problem "machine: ${machine:-i440fx}." "It needs a q35 machine type." ;;
    esac
    [ "${balloon:-1}" = 0 ] || problem "balloon: ${balloon:-on}." "qm set $vmid --balloon 0, as the RAM file is taken whole at the start."
    if [ -z "$ram_size" ] || [ -z "$ram_vm" ] || [ -z "$window_vm" ] || [ -z "$slot" ]; then
        problem "args: lacks the RAM backend, the window's file or the sockets it needs." "$SETUP_VM_SELF $vmid MACHINE writes them."
    else
        for other in "$ram_vm" "$window_vm"; do
            [ "$other" = "$vmid" ] && continue
            problem "args: names the memory files of VM $other." \
                "It came from VM $other, as a restore or a clone does. $SETUP_VM_SELF $vmid MACHINE puts it right."
            break
        done
        [ "$((ram_size * 1024))" = "$memory" ] ||
            problem "memory: $memory, and args: gives the RAM file ${ram_size}G." "They have to agree. setup-vm.sh sets both."
    fi
    case $hook in
        '') problem "It has no hookscript, so nothing starts its daemon." "$SETUP_VM_SELF sets one." ;;
        */guesthouse.sh) check_hook_conf ;;
        # setup-vm.sh from the package names this, which runs the package's hookscript.
        */guesthouse-pve.sh)
            [ -x "$(file "$PACKAGE_SHARE/hookscript.sh")" ] ||
                problem "Its hookscript runs guesthouse-pve's, and that package isn't installed." "apt install guesthouse-pve, as docs/proxmox.md says."
            check_hook_conf ;;
        *)
            [ -z "$report" ] || hook='another hookscript'
            note "$title" "Its hookscript is $hook, not Guesthouse's, so what it reads isn't checked." ;;
    esac
    if [ -n "$slot" ]; then
        case " $seen_slots " in
            *" $run_uid:$slot:"*)
                other=$(printf '%s\n' "$seen_slots" | tr ' ' '\n' | sed -n "s/^$run_uid:$slot://p" | head -n 1)
                warning "$title" "It has slot $slot of the same user as VM $other." "Only one of them can run at a time." ;;
        esac
        seen_slots="$seen_slots $run_uid:$slot:$vmid"
    fi
    [ "$problems" = 1 ] || ok "$title" "Windows with the GPU, $ram_size GiB, slot $slot."
    # Guesthouse sets Windows' firewall up for its own NAT, where the host is 10.0.2.2. On a bridge that
    # address isn't there, so what Guesthouse let in, Remote Desktop among it, stays shut from the LAN.
    if printf '%s\n' "$config" | grep -Eq '^net[0-9]+: .*bridge='; then
        note "$title" "It's on a bridge. If its Windows was made with Guesthouse, Windows' firewall lets Remote Desktop (3389) in only from 10.0.2.2, the host on Guesthouse's own network, so it's shut from the LAN until a rule in Windows lets it in. Proxmox's console stays black after the boot. Windows+P, Duplicate, put the desktop there for one tester."
    fi
}

# What setup-vm.sh wrote for the VM, which Guesthouse's hookscript reads. The hookscript refuses to start
# the VM unless args: has these words, as check_config there has them.
check_hook_conf() {
    hook_conf=$(file "/etc/guesthouse/proxmox/$vmid.conf")
    if [ ! -r "$hook_conf" ]; then
        problem "/etc/guesthouse/proxmox/$vmid.conf isn't there, so the hookscript won't start it." \
            "$SETUP_VM_SELF $vmid MACHINE writes it."
        return
    fi
    conf_slot=$(sed -n 's/^slot=//p' "$hook_conf")
    conf_ram=$(sed -n 's/^ram=//p' "$hook_conf")
    conf_user=$(sed -n 's/^user=//p' "$hook_conf")
    conf_uid=$(guesthouse_users | awk -v u="$conf_user" '$1 == u { print $2 }')
    if [ -z "$conf_uid" ]; then
        problem "Its file names $(shown "$conf_user"), who has no Guesthouse." "Run setup-vm.sh again with --user."
        return
    fi
    case $conf_slot in
        0) conf_run=/run/user/$conf_uid/guesthouse/run ;;
        *) conf_run=/run/user/$conf_uid/guesthouse/run-$conf_slot ;;
    esac
    case $conf_ram in
        [1-9]*G) gib=${conf_ram%G} ;;
        *) gib=x ;;
    esac
    case $gib in
        *[!0-9]*)
            problem "Its file has ram=$conf_ram, and the hookscript takes a number of GiB, like 8G." "Run setup-vm.sh again."
            return ;;
    esac
    [ "$memory" = "$((gib * 1024))" ] || problem "memory: $memory, and its file has ram=$conf_ram." "Run setup-vm.sh again."
    conf_mem=$(sed -n 's/^memory_mode=//p' "$hook_conf" | tail -n 1)
    case $conf_mem in
        '' | shm) conf_ram_path=/dev/shm/gpupv-ram.$vmid conf_win_path=/dev/shm/gpupv-window.$vmid ;;
        memfd)
            conf_ram_path=/run/guesthouse-pve/$vmid/ram conf_win_path=/run/guesthouse-pve/$vmid/window
            hook_dir=''
            if [ "${hook%/guesthouse.sh}" != "$hook" ]; then
                if has pvesm && hp=$(pvesm path "$hook" 2>/dev/null) && [ "${hp#/}" != "$hp" ]; then
                    hook_dir=$(file "${hp#"$ROOT"}"); hook_dir=${hook_dir%/*}
                elif [ "${hook#local:snippets/}" != "$hook" ]; then
                    hook_dir=$(file /var/lib/vz/snippets)
                fi
            fi
            if [ ! -x "$(file "$PACKAGE_SHARE/guesthouse-pve-memfd.py")" ] &&
                { [ -z "$hook_dir" ] || [ ! -x "$hook_dir/guesthouse-pve-memfd.py" ]; }; then
                problem "memory_mode=memfd needs guesthouse-pve-memfd.py, which is missing or not executable." \
                    "Install guesthouse-pve or copy guesthouse-pve-memfd.py beside the hookscript."
            fi ;;
        *) problem "Its file has memory_mode=$conf_mem, expected shm or memfd." "Run setup-vm.sh again."; return ;;
    esac
    for word in "id=ram0,size=$conf_ram,mem-path=$conf_ram_path,share=on" \
        "id=gpio,size=64G,mem-path=$conf_win_path,share=on" \
        "path=$conf_run/global.sock," "path=$conf_run/vgpu.sock,"; do
        case " $args " in
            *"$word"*) ;;
            *)
                problem "args: doesn't agree with its file, which has slot $conf_slot and ram=$conf_ram for $(shown "$conf_user")." \
                    "The hookscript won't start it. Run setup-vm.sh again."
                return ;;
        esac
    done
}

# --- Printing ---

print_results() {
    [ -z "$report" ] || printf '```text\n'
    printf '%s' "$results" | while IFS="$sep" read -r state title found fix; do
        printf '%-8s %s: %s\n' "$state" "$title" "$found"
    done
    todo=$(printf '%s' "$results" | awk -F "$sep" -v OFS="$sep" '($1 == "failed" || $1 == "warning") && $4 != "" { print }')
    if [ -n "$todo" ]; then
        printf '\nTo put right, in this order:\n'
        n=0
        printf '%s\n' "$todo" | while IFS="$sep" read -r state title found fix; do
            n=$((n + 1))
            printf '%2d. %s (%s): %s\n' "$n" "$title" "$state" "$fix"
        done
    fi
    if [ "$failed" = 0 ]; then
        printf '\nNothing here stops a VM with the GPU, or Guesthouse making its guest.\n'
    fi
    [ -z "$report" ] || printf '```\n'
}

check() {
    while [ $# -gt 0 ]; do
        case $1 in
            --report) report=1 && shift ;;
            *) die "check has no option $1." ;;
        esac
    done
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, as /etc/pve and the users' homes are root's to read."
    # shellcheck source=packaging/proxmox/guesthouse-pve-native.sh
    . "$HERE/guesthouse-pve-native.sh" || return 2
    check_proxmox
    check_cluster
    check_sources
    check_kvm
    check_cards
    check_landlock
    check_memory
    check_qemu
    check_packages
    check_swtpm_rule
    check_guesthouse_source
    check_guesthouse
    check_vms
    print_results | private
    return "$failed"
}
