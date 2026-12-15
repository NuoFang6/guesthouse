# The terminal assistant, read by guesthouse-pve.sh after guesthouse-pve-host.sh.
# It keeps the VM identity across runs. The individual commands own their changes and confirmations.
# shellcheck shell=sh disable=SC2154

setup_ask() {
    label=$1 default=${2:-}
    if [ -n "$dialog" ]; then
        reply=$(whiptail --title "Guesthouse on Proxmox" --inputbox "$label" 10 76 "$default" 3>&1 1>/dev/tty 2>&3 </dev/tty) || exit 2
    else
        printf '%s%s: ' "$label" "${default:+ [$default]}" >/dev/tty
        IFS= read -r reply </dev/tty || die "the terminal closed."
    fi
    reply=${reply:-$default}
    # These values also go into line-oriented files and the subcommands' plans and logs.
    case $reply in *[[:cntrl:]]*) die "a value contains a control character." ;; esac
}

setup_yes() {
    if [ -n "$dialog" ]; then
        whiptail --defaultno --title "Guesthouse on Proxmox" --yesno "$1" 12 76 </dev/tty >/dev/tty 2>&1
    else
        printf '%s [yes/no, default no]: ' "$1" >/dev/tty
        IFS= read -r reply </dev/tty && [ "$reply" = yes ]
    fi
}

number_between() {
    case $1 in '' | 0* | *[!0-9]* | ??????????*) return 1 ;; esac
    [ "$1" -ge "$2" ] && [ "$1" -le "$3" ]
}

setup_choices() {
    printf '%s' "$available_cards" | while read -r address vendor pci_id; do
        model=''
        if has lspci; then
            model=$(lspci -s "$address" 2>/dev/null | sed -n '1{s/^[^ ]* [^:]*: //;p;}' | tr -d '[:cntrl:]')
        fi
        label="$vendor $pci_id"
        [ "$vendor" != Intel ] || label="$label (experimental)"
        printf '%s %s%s\n' "$address" "$label" "${model:+ - $model}"
    done
}

image_stores() {
    pvesm status --content images | awk '
        $1 ~ /^[A-Za-z][A-Za-z0-9_.-]*$/ && $3 == "active" && $6 ~ /^[0-9]+$/ &&
        $7 ~ /^[0-9]+([.][0-9]+)?%$/ && $7 + 0 < 85 && $6 > 0 {
            printf "%s (%s, %.1f GiB available)\n", $1, $2, $6 / 1048576
        }'
}

# Choose by the first word of a row (a PCI address or a storage ID). A saved choice must still exist.
choose_row() {
    rows=$1
    [ -n "$rows" ] || die "$2: none available."
    say "$2:"
    say "$rows"
    choice=${3:-}
    if [ -z "$choice" ]; then
        first=$(printf '%s\n' "$rows" | awk 'NR == 1 {print $1}')
        case $rows in
            *'
'*)
                if [ -n "$dialog" ]; then
                    title=$2
                    set --
                    while IFS=' ' read -r tag description; do
                        set -- "$@" "$tag" "$description"
                    done <<ROWS
$rows
ROWS
                    choice=$(whiptail --title "Guesthouse on Proxmox" --menu "$title" 16 76 8 "$@" 3>&1 1>/dev/tty 2>&3 </dev/tty) || exit 2
                else
                    setup_ask "$2 (type the identifier)" "$first"; choice=$reply
                fi ;;
            *) choice=$first ;;
        esac
    fi
    case $choice in '' | *[!A-Za-z0-9_:.-]*) die "choose one of the identifiers shown above." ;; esac
    chosen=$(printf '%s\n' "$rows" | awk -v id="$choice" '$1 == id {print}')
    [ -n "$chosen" ] || die "choose one of the identifiers shown above."
}

# The plan is private, atomic and data only. It never saves approval to change a repository or reboot.
save_setup() {
    install -d -m 700 "$state" || die "cannot make the setup folder."
    tmp=$(mktemp "$state/plan.XXXXXX") || die "cannot create the plan."
    set -- "$stage" "$vmid" "$name" "$user" "$card" "$card_id" "$iso" "$driver" "$storage" \
        "$cores" "$ram" "$disk" "$port" "$lsm_before"
    [ "$edition" != server ] || set -- "$@" "$server_index"
    printf '%s\n' "$@" >"$tmp" && mv -T -- "$tmp" "$state/plan" || die "cannot save the plan."
}

read_setup() {
    {
        IFS= read -r stage && IFS= read -r vmid && IFS= read -r name && IFS= read -r user &&
        IFS= read -r card && IFS= read -r card_id && IFS= read -r iso && IFS= read -r driver &&
        IFS= read -r storage && IFS= read -r cores && IFS= read -r ram && IFS= read -r disk &&
        IFS= read -r port && IFS= read -r lsm_before &&
        { [ "$edition" != server ] || { IFS= read -r server_index && number_between "$server_index" 1 999999999; }; } &&
        ! IFS= read -r _
    } <"$state/plan" || die "the saved setup plan is incomplete."
    case $stage in host | vm | complete) ;; *) die "unknown stage in the saved plan." ;; esac
}

setup_identity() {
    number_between "$vmid" 100 999999999 || die "the VM ID must be between 100 and 999999999."
    printf '%s\n' "$name" | grep -Eqx '[A-Za-z0-9][A-Za-z0-9-]{0,39}' || die "use letters, digits and hyphens for the VM name."
    printf '%s\n' "$user" | grep -Eqx '[a-z_][a-z0-9_-]{0,31}' && [ "$user" != root ] || die "Guesthouse needs an ordinary user."
    number_between "$port" 1 65535 || die "no RDP port is available."
    [ ! -e "$(file "/etc/pve/lxc/$vmid.conf")" ] || die "container $vmid owns that ID."
    conf=$(file "/etc/pve/qemu-server/$vmid.conf")
    pve_name=$(pve_machine_name "$name")
    for other in "$(file /etc/pve/qemu-server)"/*.conf; do
        [ -f "$other" ] && [ "$other" != "$conf" ] || continue
        other_cfg=$(vm_config "$other")
        case $other_cfg in
            *"Made by guesthouse-pve from the machine $name of $user."*) die "another VM already uses this Windows machine." ;;
            *"hostfwd=tcp:127.0.0.1:$port-"*) die "another VM now uses RDP port $port." ;;
        esac
    done
    if [ -f "$conf" ]; then
        [ "$stage" = vm ] || [ "$stage" = complete ] || die "VM $vmid already exists."
        cfg=$(vm_config "$conf")
        [ "$(vm_line name "$cfg")" = "$pve_name" ] &&
            printf '%s\n' "$cfg" | grep -qF "Made by guesthouse-pve from the machine $name of $user." ||
            die "VM $vmid doesn't match the saved plan."
    elif [ "$stage" = complete ]; then
        die "the saved plan was completed but VM $vmid is missing. Check its history before setting up another VM."
    fi
}

# Resolve a relocated store as its owner, just as vm new does. Only that user reads the pointer.
setup_store() {
    home=$(user_home "$user")
    store=${home:-/home/$user}/.local/share/guesthouse
    [ -n "$home" ] || return 0
    pointer=$(file "$home/.config/guesthouse/store")
    [ -f "$pointer" ] || return 0
    location=$(runuser -u "$user" -- sed -n '1{s/^[[:space:]]*//;s/[[:space:]]*$//;p;q;}' "$pointer" </dev/null) ||
        die "cannot read $user's Guesthouse store location."
    case $location in
        '') ;;
        *[[:cntrl:]]*) die "invalid control character in the store path." ;;
        \~/*) store=$home/${location#??} ;;
        /*) store=$location ;;
        *) die "the Guesthouse store needs an absolute path." ;;
    esac
}

setup_access() {
    cfg=$(vm_config "$conf")
    actual=$(vm_line args "$cfg" | sed -n 's/.*hostfwd=tcp:127\.0\.0\.1:\([0-9]*\)-:3389\([, ].*\|$\)/\1/p')
    number_between "$actual" 1 65535 || die "VM $vmid has no loopback RDP forward. Check qm config $vmid."
    say "VM $vmid ($pve_name). Remote Desktop on this host: 127.0.0.1:$actual."
    say "From another computer: ssh -L $actual:127.0.0.1:$actual root@THIS-HOST, then connect to 127.0.0.1:$actual."
    setup_store
    machine_id=$(guesthouse_machine_id) || die "cannot resolve the Guesthouse machine."
    say "Account gpupv. Password file: $store/machines/$machine_id/windows-password"
}

setup_media() {
    case $iso in /*) ;; *) die "give the ISO's absolute path on this host." ;; esac
    [ -f "$(file "$iso")" ] || die "there is no ISO at $iso."
    case $driver in
        '') [ "$maker" = NVIDIA ] && [ -f "$(file "$store/setup/setup.json")" ] || die "a Windows driver installer is needed." ;;
        /*) [ -f "$(file "$driver")" ] || die "there is no installer at $driver." ;;
        https://?*) [ "$maker" = AMD ] || die "only AMD's installer can be supplied as a link." ;;
        *) die "give the installer's absolute path${amd_link:-}." ;;
    esac
}

setup_collect() {
    vmid=$(pvesh get /cluster/nextid) || die "cannot get the next free VM ID."
    setup_ask "Proxmox VM ID" "$vmid"; vmid=$reply
    setup_ask "Windows VM name" "windows-$vmid"; name=$reply
    setup_ask "Ordinary user to run Guesthouse" guesthouse; user=$reply
    # Keep the chosen port too, as the VM's own forward is occupied on the next run.
    port=3389
    while grep -qsF "hostfwd=tcp:127.0.0.1:$port-" "$(file /etc/pve/qemu-server)"/*.conf; do port=$((port + 1)); done
    setup_identity
    setup_store
    setup_ask "$windows_title ISO (absolute path on this host)"; iso=$reply
    if [ "$edition" = server ]; then
        case $iso in /*) ;; *) die "give the ISO's absolute path on this host." ;; esac
        [ -f "$(file "$iso")" ] || die "there is no ISO at $iso."
        rc=0
        server_media || rc=$?
        if [ "$rc" = 3 ]; then
            say "7-Zip is not installed yet; skipping ISO edition listing for now. Host setup installs 7zip, or install it now with: apt install 7zip."
        elif [ "$rc" != 0 ]; then
            die "cannot list this Server ISO."
        fi
        setup_ask "Image index for Server 2025 Standard or Datacenter with Desktop Experience"
        server_index=$reply
        number_between "$server_index" 1 999999999 || die "select the numeric image index."
    fi
    amd_link=''
    [ "$maker" != AMD ] || amd_link=' or an HTTPS link you paste'
    hint="absolute path$amd_link"
    if [ "$maker" = NVIDIA ] && [ -f "$(file "$store/setup/setup.json")" ]; then
        hint="absolute path or leave empty to use the existing NVIDIA setup"
    fi
    setup_ask "$maker Windows driver installer ($hint)"; driver=$reply
    setup_media
    setup_ask "CPU cores (2 to $cpus)" "$default_cores"; cores=$reply
    setup_ask "RAM in GiB (4 to $spare, leaving 2 GiB available)" "$default_ram"; ram=$reply
    setup_ask "Disk size in GiB" 64; disk=$reply
}

download_installer() (
    cached=$state/amd-driver.exe
    [ -s "$cached" ] && return 0
    partial=$state/download.part
    trap 'rm -f -- "$partial"' EXIT
    # The folder is private to root. A killed download is overwritten, never mistaken for a full one.
    # Ignore curlrc and globbing, including for pasted signed links.
    curl -q --fail --location --globoff --proto '=https' --proto-redir '=https' --output "$partial" -- "$driver" &&
        [ -s "$partial" ] && mv -T -- "$partial" "$cached"
)

# Older releases may have neither the LXC command nor its helper.
has_lxc() {
    [ -f "$HERE/guesthouse-pve-lxc.py" ] &&
        sh "$HERE/guesthouse-pve.sh" help | grep -Eq '^[[:space:]]*[^[:space:]]+ lxc --ctid '
}

setup() {
    [ "$#" = 0 ] || { [ "$#" = 1 ] && [ "$1" = --menu ]; } || die "usage: setup [--menu]"
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "run setup as root on the Proxmox host."
    ( : </dev/tty ) 2>/dev/null || die "setup needs a terminal. Use check for a read-only report."
    dialog=''
    if [ -n "${TERM:-}" ] && [ "$TERM" != dumb ] && has whiptail; then dialog=1; fi
    client_dir=/var/lib/guesthouse-pve/setup
    server_dir=/var/lib/guesthouse-pve/setup-server
    if [ "$#" = 0 ] && pending_setup "$server_dir"; then
        setup_windows server
    elif [ "$#" = 0 ] && [ -f "$(file "$client_dir/plan")" ]; then
        setup_windows
    elif [ "$#" = 0 ] && [ -f "$(file "$server_dir/plan")" ]; then
        setup_windows server
    else
        . "$HERE/guesthouse-pve-menu.sh" && setup_menu
    fi
}

pending_setup() {
    [ -f "$(file "$1/plan")" ] && [ "$(sed -n '1p' "$(file "$1/plan")")" != complete ]
}

server_media() {
    python3 -IB "$HERE/guesthouse-pve-windows-server.py" --iso "$(file "$iso")" "$@"
}

setup_windows() {
    exec 9>"$(file /run/guesthouse-pve-setup.lock)" || die "cannot open the setup lock."
    flock -n 9 || die "another setup is running on this host."

    # check's exit 1 can mean precisely the missing packages and Landlock that host and qemu supply.
    check || [ "$?" = 1 ] || return 1
    case $pve in 9.*) ;; *) die "setup needs Proxmox VE 9." ;; esac
    [ "$(dpkg --print-architecture)" = amd64 ] || die "setup needs amd64."
    [ ! -e "$(file /etc/pve/corosync.conf)" ] || die "setup runs on a single Proxmox host."
    [ -e "$(file /dev/kvm)" ] || die "turn virtualization on first."

    edition=client windows_title="Windows 11" state_dir=$client_dir server_index=''
    if [ "$#" = 1 ]; then
        pending_setup "$client_dir" && die "finish the pending Windows 11 plan first."
        edition=server windows_title="Windows Server 2025" state_dir=$server_dir
        say "Experimental GPU-PV. Server drivers and the unattended installation are unverified."
    elif pending_setup "$server_dir"; then
        die "finish the pending Windows Server plan first."
    fi
    state=$(file "$state_dir")
    stage=new card='' storage='' lsm_before='' server_media_deferred=''
    if [ -f "$state/plan" ]; then
        read_setup
        setup_identity
        if [ "$stage" = complete ]; then setup_access; return; fi
        say "Continuing the saved plan for VM $vmid ($name)."
    fi

    choose_row "$(setup_choices)" "GPU for Windows" "$card"
    card=$choice
    maker=$(printf '%s\n' "$chosen" | cut -d ' ' -f 2)
    id=$(printf '%s\n' "$chosen" | cut -d ' ' -f 3)
    [ "$stage" = new ] || [ "$card_id" = "$id" ] || die "the GPU at $card has changed since setup began."
    card_id=$id
    if [ "$stage" != vm ] || [ ! -f "$conf" ]; then
        choose_row "$(image_stores)" "Active VM disk storage below 85% usage" "$storage"
        storage=$choice
    fi
    cpus=$(getconf _NPROCESSORS_ONLN)
    available=$(mib_of MemAvailable)
    [ -n "$available" ] || die "cannot read MemAvailable."
    spare=$(( (available - RESERVE_MIB) / 1024 ))
    if [ "$stage" = new ]; then
        [ "$spare" -ge 4 ] && [ "$cpus" -ge 2 ] || die "Windows requires at least 2 cores and 4 GiB beyond the host's reserve."
        default_cores=$cpus; [ "$cpus" -le 4 ] || default_cores=4
        default_ram=$spare; [ "$spare" -le 8 ] || default_ram=8
        setup_collect
    fi
    number_between "$cores" 2 "$cpus" && number_between "$disk" 40 16384 && number_between "$ram" 4 999999 ||
        die "check the CPU, RAM and disk sizes."
    setup_store
    machine_id=$(guesthouse_machine_id) || die "cannot resolve the Guesthouse machine."
    machine=$(file "$store/machines/$machine_id")
    if [ "$stage" != vm ]; then
        [ ! -e "$machine" ] || die "Guesthouse already has a machine called $name for $user."
    fi
    # A running install or VM may already hold its RAM and may have discarded its copied media.
    if [ ! -e "$machine/machine.json" ]; then
        [ "$ram" -le "$spare" ] || die "the host can only spare $spare GiB now."
        setup_media
        if [ "$edition" = server ]; then
            rc=0
            server_media --windows-server-index "$server_index" || rc=$?
            if [ "$rc" = 3 ]; then
                if [ "$stage" = new ] || [ "$stage" = host ]; then
                    server_media_deferred=1
                    say "7-Zip is not installed yet; image index $server_index will be validated after host setup installs 7zip."
                else
                    die "7-Zip (7z or 7zz) is required to validate the Server 2025 image. Install the 7zip package (apt install 7zip)."
                fi
            elif [ "$rc" != 0 ]; then
                die "choose a supported Server 2025 image."
            fi
        fi
    fi

    if [ "$edition" = server ]; then
        say "Experimental Windows Server 2025 Desktop Experience, image index $server_index."
    fi
    say "Windows VM $vmid ($pve_name) for $user: $cores cores, $ram GiB RAM, $disk GiB on $storage."
    say "GPU: $chosen. ISO: $iso. Remote Desktop: 127.0.0.1:$port."
    case $driver in
        https://*) say "AMD installer: download the HTTPS link you supplied on this host." ;;
        '') say "Use the existing NVIDIA driver setup for $user." ;;
        *) say "Driver installer: $driver." ;;
    esac
    say "host sets up the user, packages and Landlock. qemu checks or installs GPU-PV QEMU."
    say "vm new installs Windows, imports the disk and starts VM $vmid. Each command shows its changes and asks first."
    setup_yes "Continue with this plan?" || { say "Stopped."; return 2; }
    if [ "$stage" = new ]; then
        stage=host
        lsm_before=$(cat "$(file /sys/kernel/security/lsm)") || die "cannot read the running security modules."
        save_setup
    fi
    say "After a pause or reboot, run the same public setup line again. Its saved plan is $state/plan."
    # Run the existing public commands in fresh shells; their globals and the assistant lock stay separate.
    if [ "$stage" = host ]; then
        set -- host --user "$user"
        if [ -n "$(enterprise_sources)" ] && ! subscribed; then
            setup_yes "No active Proxmox subscription. Switch the enabled enterprise sources to no-subscription?" || return 2
            set -- "$@" --no-subscription
        fi
        sh "$HERE/guesthouse-pve.sh" "$@" 9>&- || return $?
        sh "$HERE/guesthouse-pve.sh" qemu 9>&- || return $?
    fi
    if [ -n "$server_media_deferred" ] && [ ! -e "$machine/machine.json" ]; then
        rc=0
        server_media --windows-server-index "$server_index" || rc=$?
        if [ "$rc" = 3 ]; then
            die "7-Zip (7z or 7zz) is required to validate the Server 2025 image. Install the 7zip package (apt install 7zip)."
        elif [ "$rc" != 0 ]; then
            die "choose a supported Server 2025 image."
        fi
    fi
    current=$(cat "$(file /sys/kernel/security/lsm)") || die "cannot read the running security modules."
    case ,$current, in
        *,landlock,*) ;;
        *)
            [ "$stage" = host ] || die "Landlock is no longer active. Run guesthouse-pve host and check the kernel line."
            say "Landlock takes effect after a host reboot. Proxmox shuts down running guests during the reboot."
            qm list
            pct list
            setup_yes "Reboot this Proxmox host now?" || { say "Paused until the host reboots."; return 2; }
            systemctl reboot 9>&-
            return $? ;;
    esac
    # Check every module that was running before the host's kernel line was updated.
    set -f
    for module in $(printf '%s' "$lsm_before" | tr ',' ' '); do
        case ,$current, in *,"$module",*) ;; *) die "$module was active when setup started and is now missing. Check the kernel line." ;; esac
    done
    set +f

    installer=$driver
    downloaded=''
    while [ "${driver#https://}" != "$driver" ]; do
        if [ -e "$machine/machine.json" ] || download_installer; then
            installer=$state_dir/amd-driver.exe
            downloaded=1
            break
        fi
        say "The download failed. Give a replacement installer or leave the answer empty to pause."
        setup_ask "AMD installer (local absolute path or a pasted HTTPS link)"
        [ -n "$reply" ] || return 1
        driver=$reply
        setup_media
        save_setup
        installer=$driver
    done
    setup_identity
    stage=vm
    save_setup
    set -- vm new "$name" --vmid "$vmid" --user "$user" --iso "$iso" --card "$card"
    [ -z "$server_index" ] || set -- "$@" --windows-server-index "$server_index"
    [ -z "$installer" ] || set -- "$@" --driver "$installer"
    sh "$HERE/guesthouse-pve.sh" "$@" --cores "$cores" --ram "$ram" --disk "$disk" --storage "$storage" \
        --network nat --rdp-port "$port" 9>&- || return $?
    stage=complete
    driver=$installer
    save_setup
    [ -z "$downloaded" ] || rm -f -- "$state/amd-driver.exe"
}
