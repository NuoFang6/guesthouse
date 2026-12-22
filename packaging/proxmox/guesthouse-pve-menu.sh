# Guest selection. Windows 11 and Server keep separate plans.
# shellcheck shell=sh disable=SC2154

menu_command() {
    sh "$HERE/guesthouse-pve.sh" "$@"
}

menu_create() {
    say "This creates a stopped VM. Install the OS manually from the Proxmox console."
    say "Upload the installer ISO to an ISO-enabled Proxmox storage before continuing."
    next=$(pvesh get /cluster/nextid) || die "cannot get the next free VM ID."
    setup_ask "Proxmox VM ID" "$next"
    set -- create --vmid "$reply" "$@"
    choose_row "$(image_stores)" "Active VM disk storage below 85% usage"
    set -- "$@" --storage "$choice"
    setup_ask "ISO volume on Proxmox, e.g. local:iso/installer.iso"
    set -- "$@" --iso "$reply"
    setup_ask "Cores" 2
    set -- "$@" --cores "$reply"
    setup_ask "Memory (GiB)" 4
    set -- "$@" --ram "$reply"
    setup_ask "Disk (GiB)" 64
    set -- "$@" --disk "$reply"
    setup_ask "Network bridge (none leaves the VM without a network adapter)" none
    menu_command "$@" --bridge "$reply" --confirm
}

menu_linux() {
    choose_row 'desktop Workstation / Desktop
server Server (headless)' "Linux profile"
    set -- --profile "$choice"
    choose_row 'fedora Fedora (automatic Mesa setup)
ubuntu Ubuntu (automatic Mesa setup)
debian Debian (automatic Mesa setup)
arch Arch Linux (needs Mesa with amdgpu-virtio)
cachyos CachyOS (needs Mesa with amdgpu-virtio)
mint Linux Mint (manual Mesa setup)
opensuse openSUSE (manual Mesa setup)
rocky Rocky Linux (manual Mesa setup)
almalinux AlmaLinux (manual Mesa setup)
other Other Linux (manual Mesa setup)' "Linux distribution"
    linux_actions='new Create a stopped VM for manual ISO installation
existing Configure AMD native context on a stopped Linux VM'
    case $choice in
        fedora|ubuntu|debian|arch|cachyos)
            linux_actions="$linux_actions
guest Set up Mesa in a running VM via QEMU Guest Agent" ;;
    esac
    set -- "$@" --distro "$choice"
    choose_row "$linux_actions" "Linux VM"
    case $choice in
        new) menu_create "$@" ;;
        guest)
            setup_ask "Running Linux VM ID"
            menu_command linux "$@" --vmid "$reply" --guest --confirm ;;
        existing)
            setup_ask "Existing Linux VM ID"
            menu_command linux "$@" --vmid "$reply" --confirm ;;
    esac
}

setup_menu() {
    guests='windows Windows
linux Linux'
    if has_lxc; then
        guests="$guests
lxc Share a render device with an existing LXC container"
    fi
    choose_row "$guests
host Prepare the host for Guesthouse
check Check host and Windows GPU-PV prerequisites
update Update Guesthouse packages
update-preview Preview package updates" "Guesthouse on Proxmox"
    case $choice in
        windows)
            choose_row '11 Windows 11 (GPU-PV)
server Windows Server' "Windows edition"
            if [ "$choice" = 11 ]; then setup_windows; return; fi
            choose_row 'inspect List Server editions from a local ISO
new Create a stopped VM with a Server ISO
gpu Experimental GPU-PV for Server 2025 Desktop Experience' "Windows Server"
            if [ "$choice" = gpu ]; then setup_windows server; return; fi
            if [ "$choice" = new ]; then menu_create --profile windows-server; return; fi
            setup_ask "Windows Server ISO (absolute path on this host)"
            menu_command windows-server --iso "$reply" ;;
        linux) menu_linux ;;
        lxc)
            setup_ask "Stopped, unprivileged container ID"
            set -- lxc --ctid "$reply"
            setup_ask "Host render device, e.g. /dev/dri/renderD128"
            set -- "$@" --device "$reply"
            setup_ask "Numeric GID of the render group inside the container"
            menu_command "$@" --gid "$reply" --confirm ;;
        host)
            set -- host
            if [ -n "$(enterprise_sources)" ] && ! subscribed; then
                setup_yes "Switch the enabled enterprise sources to no-subscription?" || return 2
                set -- "$@" --no-subscription
            fi
            menu_command "$@" ;;
        check) menu_command check ;;
        update) menu_command update ;;
        update-preview) menu_command update --dry-run ;;
    esac
}
