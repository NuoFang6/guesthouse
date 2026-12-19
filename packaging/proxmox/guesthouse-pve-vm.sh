# vm, for packaging/proxmox/guesthouse-pve.sh, which reads this file in after guesthouse-pve-host.sh when
# it's asked for vm. It takes the plan, the log and the user's names from there. It isn't run on its own.
# guesthouse-pve.sh says what vm new does.
# shellcheck shell=sh disable=SC2154

# Where a user's Guesthouse keeps its machines, and where files it can't read are copied for it.
DEFAULT_STORE=.local/share/guesthouse
WORK_FOLDER=guesthouse-pve
# setup-vm.sh, beside this script. The tests name one of their own.
SETUP_VM=${GUESTHOUSE_PVE_SETUP_VM:-$HERE/setup-vm.sh}
# How long vm new waits for the machine's QEMU to end after guesthouse-vm stop, in seconds.
STOP_WAIT=${GUESTHOUSE_PVE_STOP_WAIT:-60}
# The storage setup-vm.sh puts the hookscript in, as a snippet.
SNIPPETS_STORAGE=local
# The guest's RAM if --ram doesn't say, when the host can spare it.
RAM_GIB=8

# The words of a user's command, run as the user with their own environment, and nothing to read.
as_user() {
    as_user_with_input "$@" </dev/null
}

as_user_with_input() {
    setsid -w runuser -u "$user" -- env -i HOME="$home" USER="$user" LOGNAME="$user" PATH=/usr/local/bin:/usr/bin:/bin \
        XDG_RUNTIME_DIR="/run/user/$uid" GUESTHOUSE_PROGRAM="$program" "$@"
}

# Whether anyone can read a file, every folder above it included, for a user that isn't made yet.
others_can_read() {
    path=$1
    case $(stat -c %A -- "$(file "$path")" 2>/dev/null) in
        ???????r??) ;;
        *) return 1 ;;
    esac
    while path=$(dirname -- "$path") && [ "$path" != / ]; do
        case $(stat -c %A -- "$(file "$path")" 2>/dev/null) in
            ?????????x | ?????????t) ;;
            *) return 1 ;;
        esac
    done
}

can_read() {
    if [ -n "$uid" ]; then
        runuser -u "$user" -- test -r "$(file "$1")"
    else
        others_can_read "$1"
    fi
}

# A value of the machine's machine.json, a string, a number or true or false, read as text. There's no
# command that says them.
machine_value() {
    sed -n "s/.*\"$1\": *\"\{0,1\}\([^\",]*\)\"\{0,1\}.*/\1/p" "$(file "$machine_dir/machine.json")" 2>/dev/null | head -n 1
}

# Inspect exactly the PCI function the machine will use; another usable GPU cannot stand in for it.
vm_card() {
    case $card in *[!0-9a-f:.]*) die "--card needs a PCI address like 0000:01:00.0." ;; esac
    printf '%s\n' "$card" | grep -Eqx '[0-9a-f]{4}:[0-9a-f]{2}:[01][0-9a-f]\.[0-7]' ||
        die "--card needs a PCI address like 0000:01:00.0."
    dev=$(file "/sys/bus/pci/devices/$card")
    case $(cat "$dev/class" 2>/dev/null) in
        0x03*) ;;
        *) die "there's no PCI display device at $card." ;;
    esac
    vendor=$(sed 's/^0x//' "$dev/vendor")
    card_details || die "the card at $card is from vendor $vendor. Windows GPU-PV needs AMD, NVIDIA or Intel."
    [ "$bound" = yes ] || die "the $maker card at $card has driver ${host_driver:-none}. GPU-PV needs $want."
    [ "$maker" = NVIDIA ] || [ -n "$render" ] || die "the $maker card at $card has no render node."
    host_note "Windows will use the $maker card at $card (host driver $host_driver)."
    [ "$maker" != Intel ] || host_note "Windows GPU-PV on Intel is experimental."
    [ "$driver_option" != --amd-driver ] || [ "$maker" = AMD ] || die "--amd-driver needs an AMD card. For $maker use --driver."
}

# The selected NVIDIA card lives in the user's shared setup. An older setup has a card but no PCI address.
# Read it as its owner; only first-time setup may choose a new default. A driver without a card can be
# left by an interrupted setup, after extraction but before Guesthouse records the choice.
nvidia_default() {
    setup_file=$(file "$store/setup/setup.json")
    [ -e "$setup_file" ] || { printf 'unset'; return; }
    as_user python3 -I -c '
import json, os, re, sys
with open(sys.argv[1]) as source:
    setup = json.load(source)
if not isinstance(setup, dict):
    sys.exit("The existing NVIDIA setup is not a JSON object.")
if "card" not in setup:
    print("unset")
else:
    folder = setup["driver_folder"]
    if not os.path.isabs(folder) or not os.path.isfile(sys.argv[2] + folder + "/nv_dispi.inf"):
        sys.exit("The Windows driver files in the existing NVIDIA setup are missing.")
    pci = setup["card"].get("pci", "")
    if pci and not re.fullmatch(r"[0-9a-f]{4}:[0-9a-f]{2}:[01][0-9a-f]\.[0-7]", pci):
        sys.exit("The existing NVIDIA setup has an invalid PCI address.")
    print(pci or "legacy")
' "$setup_file" "$ROOT"
}

machine_card() {
    saved_card=$(machine_value amd_gpu)
    recorded_maker=$(machine_value gpu_maker)
    case $recorded_maker in
        intel) expected=Intel ;;
        nvidia) expected=NVIDIA ;;
        amd) expected=AMD ;;
        '') if [ -n "$saved_card" ]; then expected=AMD; else expected=NVIDIA; fi ;;
        *) die "the machine $name has unknown gpu_maker $recorded_maker." ;;
    esac
    if [ -z "$saved_card" ] && [ "$expected" = NVIDIA ]; then
        saved_card=$(nvidia_default) || die "check $user's existing NVIDIA setup before continuing."
        case $saved_card in
            unset) die "the machine uses the NVIDIA setup card, but $user has no NVIDIA setup card." ;;
            legacy)
                saved_card=''
                for dev in "$(file /sys/bus/pci/devices)"/*; do
                    [ "$(cat "$dev/vendor" 2>/dev/null)" = 0x10de ] || continue
                    case $(cat "$dev/class" 2>/dev/null) in 0x03*) ;; *) continue ;; esac
                    [ -z "$saved_card" ] || die "the existing NVIDIA setup has no PCI address and this host has several NVIDIA cards."
                    saved_card=${dev##*/}
                done ;;
        esac
    fi
    [ -z "$card" ] || [ "$saved_card" = "$card" ] || die "the machine $name already uses ${saved_card:-an unknown card}, not $card."
    card=$saved_card
    vm_card
    [ "$maker" = "$expected" ] || die "the machine $name needs $expected, but the card at $card is $maker."
}

# What the recipe's step does, run as the guest's administrator once Windows is installed and up. Guesthouse
# installs Windows on NVMe, and the Proxmox VM has the disk on SATA. Windows keeps its SATA driver from
# loading at boot with a StartOverride key, and puts it back at each boot from a disk that isn't SATA, as
# guest/windows/nvme-ready.ps1 says of the other way. So the key goes just before the machine shuts down.
SATA_RECIPE=proxmox-sata
SATA_RECIPE_TEXT='name = "Proxmox SATA"
description = "Windows that boots from SATA too, for a Proxmox VM made of this machine."
guest = "windows"

[steps]
script = '"'''"'
$ErrorActionPreference = "Stop"
$service = "HKLM:\SYSTEM\CurrentControlSet\Services\storahci"
Set-ItemProperty -LiteralPath $service -Name Start -Value 0 -Type DWord
Remove-Item -LiteralPath "$service\StartOverride" -Recurse -Force -ErrorAction SilentlyContinue
if (Test-Path -LiteralPath "$service\StartOverride") { throw "its StartOverride key is still there" }
$key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey("SYSTEM\CurrentControlSet\Services\storahci", $true)
$key.Flush()
$key.Close()
"storahci starts at boot"
'"'''"

vm_notes() {
    printf 'Made by guesthouse-pve from the machine %s of %s. It needs Guesthouse on this host, as its hookscript starts the GPU daemon and its args have the GPU words.\nOn a host without Guesthouse it starts only once args and hookscript are taken out of its config.\n' "$name" "$user"
}

# What stops vm before it changes anything: as host's, but apt isn't needed here.
vm_guards() {
    check_proxmox
    [ ! -e "$(file /etc/pve/corosync.conf)" ] ||
        die "this host is in a cluster, and vm hasn't been tried there. A VM with the GPU can't migrate."
    ha=$(file /etc/pve/ha/resources.cfg)
    if [ -s "$ha" ] && grep -q '^vm:' "$ha"; then
        die "HA manages VMs here, and HA hasn't been tried with a VM that has the GPU."
    fi
    [ -e "$(file /dev/kvm)" ] || die "there's no /dev/kvm. Turn virtualization on in the firmware's settings."
}

# The VMs other than this one that have the GPU's words and run now, by ID.
gpu_vms_running() {
    for conf in "$(file /etc/pve/qemu-server)"/*.conf; do
        [ -f "$conf" ] || continue
        id=${conf##*/}
        id=${id%.conf}
        [ "$id" != "$vmid" ] || continue
        vm_line args "$(vm_config "$conf")" | grep -q 'gpupv-render' || continue
        [ "$(qm status "$id" 2>/dev/null)" != "status: running" ] || printf ' %s' "$id"
    done
}

# The first port from 3389 on that no VM forwards from 127.0.0.1.
free_rdp_port() {
    port=3389
    while cat "$(file /etc/pve/qemu-server)"/*.conf 2>/dev/null | grep -q "hostfwd=tcp:127.0.0.1:$port-"; do
        port=$((port + 1))
    done
    printf '%s' "$port"
}

pool_used() {
    pvesm status --storage "$storage" 2>/dev/null | awk 'NR == 2 { sub(/%$/, "", $7); print int($7) }'
}

# The content line of the snippets' storage in storage.cfg, such as iso,vztmpl,backup, and none if the
# storage isn't there.
storage_content() {
    awk -v s="$SNIPPETS_STORAGE" '
        /^[a-z]+: / { inside = ($2 == s); if (inside) found = 1; next }
        inside && $1 == "content" { content = $2 }
        END { if (found) print (content == "" ? "-" : content); else print "none" }
    ' "$(file /etc/pve/storage.cfg)" 2>/dev/null
}

net_words() {
    forwards="hostfwd=tcp:127.0.0.1:$rdp_port-:3389"
    [ -z "$agent_port" ] || forwards="$forwards,hostfwd=tcp:127.0.0.1:$agent_port-:8765"
    printf -- '-netdev user,id=ghnat,%s -device e1000e,netdev=ghnat,mac=%s,bus=pcie.0,addr=0x7' "$forwards" "$mac"
}

do_snippets() {
    run pvesm set "$SNIPPETS_STORAGE" --content "$content,snippets"
}

do_copy_iso() {
    copy_in "$iso" iso
}

do_copy_driver() {
    copy_in "$driver" driver
}

# Root opens only the input named in the plan. The owner creates and fills a fresh file with its own
# descriptor; interruption during the copy leaves no published partial input. The staging folder is
# private to this machine, so retrying one cannot replace another machine's install disc.
copy_in() {
    case $2 in iso) suffix=.iso ;; driver) suffix=.exe ;; esac
    copied=$(as_user_with_input python3 -I -c '
import os, shutil, signal, sys, tempfile

def interrupted(signum, frame):
    raise SystemExit(128 + signum)

for signum in (signal.SIGHUP, signal.SIGTERM):
    signal.signal(signum, interrupted)

folder, suffix = sys.argv[1:]
os.makedirs(folder, mode=0o700, exist_ok=True)
fd, path = tempfile.mkstemp(suffix=suffix, prefix="copy-", dir=folder)
try:
    with os.fdopen(fd, "wb") as output:
        shutil.copyfileobj(sys.stdin.buffer, output, 1024 * 1024)
    if suffix == ".iso":
        # The marker identifies an ISO staged by this command when --finish runs later.
        os.link(path, path + ".staged")
except BaseException:
    os.unlink(path)
    if os.path.exists(path + ".staged"):
        os.unlink(path + ".staged")
    raise
print(os.path.basename(path))
' "$(file "$stage")" "$suffix" <"$(file "$1")") || return 1
    case $copied in '' | *[!a-zA-Z0-9._-]*) return 1 ;; esac
    case $2 in
        iso) iso=$stage/$copied iso_copy=$stage/$copied ;;
        driver) driver=$stage/$copied driver_copy=$stage/$copied ;;
    esac
    log "copied $1 to $stage/$copied as $user"
}

# First setup chooses a default shared by this user's machines. Hold the home directory read-only
# while checking again and running setup, so two simultaneous vm new commands cannot both choose it.
do_nvidia_setup() (
    exec 9<"$(file "$home")" || return 1
    flock -n 9 || { say "Another NVIDIA setup for $user is in progress. Run vm new again after it ends."; return 1; }
    existing=$(nvidia_default) && [ "$existing" = unset ] || {
        say "The NVIDIA setup changed since the plan. Run vm new again to use it."
        return 1
    }
    run as_user "$(file "$program/guesthouse-vm")" setup --driver "$driver" --card "$card" 9<&-
)

do_recipe() {
    folder=$(file "$home/.config/guesthouse/recipes")
    run runuser -u "$user" -- mkdir -p "$folder" || return 1
    printf '%s\n' "$SATA_RECIPE_TEXT" | runuser -u "$user" -- tee "$folder/$SATA_RECIPE.toml" >/dev/null &&
        log "recipe: $folder/$SATA_RECIPE.toml"
}

do_machine() {
    current_id=$(guesthouse_machine_id) || return 1
    if [ "$current_id" != "$machine_id" ] || [ -e "$(file "$machine_dir/machine.json")" ]; then
        say "The Guesthouse library changed since the plan. Run vm new again."
        return 1
    fi
    set -- new "$name" --iso "$iso" --kind windows --amd-card "$card"
    [ -z "$server_index" ] || set -- "$@" --windows-server-index "$server_index"
    [ -z "$new_driver_option" ] || set -- "$@" "$new_driver_option" "$driver"
    run as_user "$(file "$program/guesthouse-vm")" "$@" --cores "$cores" --ram "$ram" --disk "$disk" \
        --remote-desktop on --set-up-for "$SATA_RECIPE" --yes || return 1
    # Verify the ID after creation too, before installing or importing a possibly different disk.
    created_id=$(guesthouse_machine_id created) && [ "$created_id" = "$machine_id" ] || {
        iso_copy=''  # The new machine may still need its staged ISO.
        say "The created machine does not match the planned ID $machine_id. Check the library before continuing."
        return 1
    }
    if [ -n "$driver_copy" ]; then
        drop_copy "$driver_copy" || return 1
        driver_copy=''
    fi
}

drop_copy() {
    as_user rm -f -- "$(file "$1")"
}

drop_iso_copy() {
    [ "${1%/*}" = "$stage" ] || return 0
    case ${1##*/} in
        copy-*.iso)
            path=$(file "$1")
            if as_user test "$path" -ef "$path.staged"; then
                as_user rm -f -- "$path" "$path.staged"
            fi ;;
    esac
}

# Keep the ISO while Guesthouse still refers to it, including after a failed Windows installation.
clean_copies() {
    [ -z "$driver_copy" ] || drop_copy "$driver_copy"
    if [ -n "$iso_copy" ] && [ "$(machine_value iso)" != "$iso_copy" ]; then
        drop_iso_copy "$iso_copy"
    fi
}

do_install() {
    log "run as $user: guesthouse-vm install $machine_id"
    say "  # as $user: guesthouse-vm install $machine_id"
    # The machine names the ISO it was made with, the copy if one was made, until the install is done.
    machine_iso=$(machine_value iso)
    as_user "$(file "$program/guesthouse-vm")" install "$machine_id" || return 1
    drop_iso_copy "$machine_iso"
}

# The recipe's step has to have run in this start of Windows, which then shuts down without another boot.
do_stop_machine() {
    # Guesthouse writes {"state": "done"} there, as JSON over three lines.
    outcome=$(cat "$(file "$machine_dir/recipe-result.json")" 2>/dev/null)
    case $(printf '%s' "$outcome" | tr -d ' \t\r\n') in
        *'"state":"done"'*) ;;
        *)
            say "  The recipe's step that lets Windows boot from SATA hasn't said it's done: ${outcome:-nothing yet}."
            say "  With the machine running, guesthouse-vm recipe $machine_id as $user runs it again. Then run this again."
            return 1 ;;
    esac
    say "  # as $user: guesthouse-vm stop $machine_id"
    log "run as $user: guesthouse-vm stop $machine_id"
    as_user "$(file "$program/guesthouse-vm")" stop "$machine_id" || true
    # guesthouse-vm says the machine is off a few seconds before its QEMU has ended.
    waited=0
    while pgrep -u "$uid" -f "$disk_path" >/dev/null 2>&1; do
        if [ "$waited" -ge "$STOP_WAIT" ]; then
            say "  A QEMU of $user's still has $disk_path open after ${STOP_WAIT}s, so it isn't imported."
            return 1
        fi
        sleep 1
        waited=$((waited + 1))
    done
}

do_create() {
    # A machine made in this run wasn't there for the plan.
    machine_mac=$(machine_value mac)
    printf '%s\n' "$machine_mac" | grep -Eqx '([0-9a-f]{2}:){5}[0-9a-f]{2}' && mac=$machine_mac
    if pgrep -u "$uid" -f "$disk_path" >/dev/null 2>&1; then
        say "  A QEMU of $user's has $disk_path open, so it isn't imported. guesthouse-vm stop $machine_id, as $user."
        return 1
    fi
    set -- create "$vmid" --name "$pve_name" --ostype win11 --machine q35 --bios ovmf --cpu host,flags=-nested-virt \
        --cores "$cores" --sockets 1 --memory "$((ram * 1024))" --balloon 0 --vga std,memory=8 --tablet 1 --localtime 0 \
        --efidisk0 "$storage:1,efitype=4m,pre-enrolled-keys=1" --tpmstate0 "$storage:1,version=v2.0" \
        --sata0 "$storage:0,import-from=$disk_path,discard=on,ssd=1" --boot order=sata0 --onboot 0 \
        --description "$(vm_notes)"
    case $network in
        nat) set -- "$@" --args "$(net_words)" ;;
        bridge) set -- "$@" --net0 "e1000e=$mac,bridge=$bridge" ;;
    esac
    run qm "$@"
}

do_setup_vm() {
    run sh "$SETUP_VM" --user "$user" "$vmid" "$machine_id"
}

do_start() {
    run qm start "$vmid" && return 0
    # A start that ends before QEMU does leaves the daemon and its memory files, as nothing runs post-stop.
    say "  If the hookscript started the daemon, systemctl stop guesthouse-daemon-$vmid stops it, or the next qm start $vmid does."
    return 1
}

# After the plan: stops at a dry run, and asks unless --yes. 0 to go ahead.
vm_go_ahead() {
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

# The plan's steps in order, each logged with how to undo it, as host's. It stops at the first that fails.
vm_carry_out() {
    log "vm new $name for $user: start"
    # Each step's programs get no input, so none of them reads the plan.
    while IFS="$sep" read -r step_name step_what step_undo; do
        [ -n "$step_name" ] || continue
        say ""
        say "$step_what"
        if "do_$step_name" </dev/null; then
            log "$step_name: done. To undo: $step_undo"
        else
            log "$step_name: failed, stopping"
            say ""
            say "That failed, so I've stopped. What was done before it stays, and $HOST_LOG says what it was."
            return 1
        fi
    done <<PLAN
$plan
PLAN
    log "vm new $name for $user: done"
}

# How to get in, said at the end.
say_access() {
    say "VM $vmid, $pve_name, is the Windows of $user's machine $name, with the GPU."
    say "Proxmox's console goes black once Windows is up, as it draws on Guesthouse's display."
    case $network in
        nat)
            say "Remote Desktop: 127.0.0.1:$rdp_port on this host. From another PC, ssh -L $rdp_port:127.0.0.1:$rdp_port root@THIS-HOST first, then 127.0.0.1:$rdp_port there."
            [ -z "$agent_port" ] || say "Guesthouse's agent in Windows: 127.0.0.1:$agent_port on this host, with the token in $machine_dir." ;;
        bridge)
            say "It's on $bridge with an address of its own. Windows lets Remote Desktop in only from 10.0.2.2, Guesthouse's own network, so it's shut from the LAN until a rule in Windows lets it in." ;;
    esac
    say "Account gpupv. Its password is in $machine_dir/windows-password."
    say "Whether the GPU works, Windows' Device Manager says: the $maker card under Display adapters, with no mark."
    say "The machine $name stays in Guesthouse, off. Don't start it while VM $vmid runs, as it's the same Windows."
}

vm_new() {
    name='' vmid='' user=guesthouse iso='' driver='' card='' cores=4 ram='' disk=64 storage=local-lvm network=nat
    iso_count=0 server_index='' server_args='' windows_title="Windows 11"
    driver_option='' new_driver_option='' driver_copy='' iso_copy='' maker=''
    rdp_port='' agent_port='' bridge=vmbr0 part='' dry_run='' yes='' pool_ok=''
    case ${1:-} in
        '' | -*) die "vm new takes the machine's name first." ;;
    esac
    name=$1
    shift
    while [ $# -gt 0 ]; do
        case $1 in
            --vmid | --user | --windows-server-index | --iso | --driver | --amd-driver | --card | --cores | --ram | --disk | --storage | --network | --rdp-port | --agent-port | --bridge)
                [ $# -gt 1 ] || die "$1 takes a value."
                case $1 in
                    --vmid) vmid=$2 ;;
                    --user) user=$2 ;;
                    --iso) iso=$2 iso_count=$((iso_count + 1)) ;;
                    --windows-server-index)
                        [ -z "$server_index" ] || die "give --windows-server-index only once."
                        case $2 in '' | 0* | *[!0-9]* | ??????????*) die "choose a positive Server image index." ;; esac
                        server_index=$2 server_args=" --windows-server-index $2"
                        windows_title="experimental Windows Server 2025 Desktop Experience (index $2)" ;;
                    --driver | --amd-driver)
                        [ -z "$driver_option" ] || die "give the Windows driver once, with --driver or --amd-driver."
                        driver_option=$1 driver=$2 ;;
                    --card) card=$2 ;;
                    --cores) cores=$2 ;;
                    --ram) ram=$2 ;;
                    --disk) disk=$2 ;;
                    --storage) storage=$2 ;;
                    --network) network=$2 ;;
                    --rdp-port) rdp_port=$2 ;;
                    --agent-port) agent_port=$2 ;;
                    --bridge) bridge=$2 ;;
                esac
                shift 2 ;;
            --prepare) part=prepare && shift ;;
            --finish) part=finish && shift ;;
            --pool-full-ok) pool_ok=1 && shift ;;
            --dry-run) dry_run=1 && shift ;;
            --yes) yes=1 && shift ;;
            *) die "vm new has no option $1." ;;
        esac
    done
    if [ -n "$server_index" ] && [ "$iso_count" -gt 1 ]; then
        die "give only one --iso for the selected Server image."
    fi
    case $name$iso$driver in *[[:cntrl:]]*) die "paths in the plan must fit on one line without control characters." ;; esac
    printf '%s\n' "$name" | grep -Eqx '[A-Za-z0-9][A-Za-z0-9_.-]{0,39}' || die "$name isn't a name for a machine: letters, digits and _ . -"
    printf '%s\n' "$user" | grep -Eqx '[a-z_][a-z0-9_-]{0,31}' && [ "$user" != root ] || die "$user isn't an ordinary user's name."
    [ -n "$vmid" ] || die "vm new takes --vmid, the new VM's ID."
    for number in "vmid $vmid" "cores $cores" "ram ${ram:-1}" "disk $disk" "rdp-port ${rdp_port:-1}" "agent-port ${agent_port:-1}"; do
        case ${number#* } in
            '' | *[!0-9]*) die "--${number% *} takes a number, not ${number#* }." ;;
        esac
    done
    [ "$vmid" -ge 100 ] || die "--vmid takes the VM's ID, 100 or more."
    case $network in
        nat | bridge) ;;
        *) die "--network is nat or bridge, not $network." ;;
    esac
    printf '%s\n' "$storage$bridge" | grep -Eqx '[A-Za-z0-9_.-]+' || die "--storage and --bridge take a name."
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox host."
    vm_guards
    uid=$(user_uid "$user")
    home=$(user_home "$user")
    if [ -z "$uid" ]; then
        [ -n "$dry_run" ] || die "there's no user $user. $SELF host --user $user makes one."
        home=/home/$user
        host_note "There's no user $user yet. host --user $user makes it, before this."
    fi
    program=$home/.local/lib/guesthouse/current
    [ -x "$(file "$program/guesthouse-vm")" ] || program=$PACKAGE_PROGRAM
    if [ -n "$uid" ] && [ ! -x "$(file "$program/guesthouse-vm")" ]; then
        [ -n "$dry_run" ] || die "$user has no Guesthouse. $SELF host --user $user puts it in."
        host_note "$user has no Guesthouse yet. host --user $user puts it in, before this."
    fi
    store=$home/$DEFAULT_STORE
    pointer=$(file "$home/.config/guesthouse/store")
    if [ -n "$uid" ] && [ -f "$pointer" ]; then
        location=$(as_user sed -n '1{s/^[[:space:]]*//;s/[[:space:]]*$//;p;q;}' "$pointer") ||
            die "cannot read $user's Guesthouse store location."
        case $location in
            '') ;;
            \~/*) store=$home/${location#??} ;;
            /*) store=$location ;;
            *) die "the Guesthouse store needs an absolute location." ;;
        esac
    fi
    case $store in *[[:cntrl:]]*) die "the Guesthouse store path contains control characters." ;; esac
    machine_id=$(guesthouse_machine_id) || die "cannot resolve the Guesthouse machine."
    machine_dir=$store/machines/$machine_id
    pve_name=$(pve_machine_name "$name")
    stage=$home/$WORK_FOLDER/$name-$vmid
    made='' installed=''
    if [ -f "$(file "$machine_dir/machine.json")" ]; then
        made=1
        machine_card
        [ "$(machine_value installing)" = true ] || installed=1
        if [ -z "$installed" ] && [ -n "$server_index" ]; then
            as_user python3 -IB -c '
import json, sys
with open(sys.argv[1]) as f:
    server = json.load(f).get("windows_server") or {}
sys.exit(0 if server.get("index") == int(sys.argv[2]) else 1)
' "$(file "$machine_dir/machine.json")" "$server_index" || die "the pending Windows image differs from the selected Server index."
        fi
        # The machine's own cores and RAM, so the VM gets what Guesthouse installed with.
        cores=$(machine_value cores)
        ram=$(machine_value ram_gib)
        case $cores$ram in
            '' | *[!0-9]*) die "the machine's machine.json has cores ${cores:-?} and ram_gib ${ram:-?}, which this can't read." ;;
        esac
    fi
    spare=$(($(mib_of MemAvailable) - RESERVE_MIB))
    if [ -z "$ram" ]; then
        # As much as the host can spare now, beside its reserve, and no more than RAM_GIB.
        ram=$((spare / 1024))
        [ "$ram" -le "$RAM_GIB" ] || ram=$RAM_GIB
        [ "$ram" -ge 4 ] || die "this host has $((spare / 1024)) GiB of RAM to spare now, beside 2 GiB for itself, and Windows needs 4 at least. Name the RAM with --ram, and make room for it before the VM starts."
    fi
    disk_path=$(machine_value disk)
    disk_path=${disk_path:-$machine_dir/disk.qcow2}
    printf '%s\n' "$disk_path" | grep -Eqx '(/[A-Za-z0-9_.+-]+)+' || die "the machine's disk, $disk_path, has a path this can't pass on."
    mac=$(machine_value mac)
    printf '%s\n' "$mac" | grep -Eqx '([0-9a-f]{2}:){5}[0-9a-f]{2}' || mac=$(printf '52:54:00:9e:%02x:%02x' $((vmid / 256 % 256)) $((vmid % 256)))
    [ -n "$rdp_port" ] || rdp_port=$(free_rdp_port)

    conf=$(file "/etc/pve/qemu-server/$vmid.conf")
    vm_made='' vm_set_up='' vm_running=''
    if [ -f "$conf" ]; then
        grep -qF "guesthouse-pve from the machine $name of $user." "$conf" ||
            die "VM $vmid is there already, and wasn't made from the machine $name. Name another with --vmid."
        vm_made=1
        case $(vm_line hookscript "$(vm_config "$conf")") in
            "$SNIPPETS_STORAGE:snippets/guesthouse.sh" | "$SNIPPETS_STORAGE:snippets/guesthouse-pve.sh") vm_set_up=1 ;;
        esac
        [ "$(qm status "$vmid" 2>/dev/null)" != "status: running" ] || vm_running=1
    fi

    if [ -n "$server_index" ] && [ -z "$installed" ]; then
        host_note "Experimental Windows Server 2025 GPU-PV. Driver and guest tools are unverified."
        if [ -x "$(file "$program/guesthouse-vm")" ]; then
            as_user "$(file "$program/guesthouse-vm")" help | grep -F -- '--windows-server-index' >/dev/null ||
                die "the selected Guesthouse installation lacks Windows Server support. Check the user installation too."
        fi
    fi
    if [ "$part" != finish ] && [ -z "$made" ]; then
        [ -n "$card" ] || die "making the machine takes --card, the display card's PCI address."
        vm_card
        case $maker in
            AMD) new_driver_option=--amd-driver ;;
            Intel) new_driver_option=--intel-driver ;;
            NVIDIA)
                default_card=$(nvidia_default) || die "check $user's existing NVIDIA setup before continuing."
                if [ "$default_card" != unset ]; then
                    host_note "Using $user's existing NVIDIA driver and keeping its default card. This machine uses $card."
                    driver=''
                fi ;;
        esac
        [ -n "$iso" ] && [ -f "$(file "$iso")" ] || die "making the machine takes --iso PATH to a Windows ISO."
        if [ -n "$server_index" ]; then
            rc=0
            python3 -IB "$HERE/guesthouse-pve-windows-server.py" --iso "$(file "$iso")" --windows-server-index "$server_index" || rc=$?
            if [ "$rc" = 3 ]; then
                die "7-Zip (7z or 7zz) is required to validate the Server 2025 ISO. Install the 7zip package (apt install 7zip)."
            elif [ "$rc" != 0 ]; then
                die "the ISO does not have the requested Server 2025 Desktop Experience image."
            fi
        fi
        if [ "$maker" != NVIDIA ] || [ "$default_card" = unset ]; then
            [ -n "$driver" ] && [ -f "$(file "$driver")" ] || die "making the machine takes --driver PATH to $maker's Windows installer."
        fi
        if ! can_read "$iso"; then
            step copy_iso "Copy $iso to a fresh .iso in $stage as $user for the Windows installation." "as $user: remove the copy named in $HOST_LOG"
        fi
        if [ -n "$driver" ] && ! can_read "$driver"; then
            step copy_driver "Copy $driver to a fresh .exe in $stage as $user to unpack it." "as $user: remove the copy named in $HOST_LOG"
        fi
        if [ "$maker" = NVIDIA ] && [ "$default_card" = unset ]; then
            step nvidia_setup "As $user: guesthouse-vm setup --driver $driver --card $card. This unpacks NVIDIA's Windows driver and records the default card for $user." \
                "as $user: remove this first NVIDIA setup from $store/setup after its last NVIDIA machine is removed"
        fi
        recipe=$(file "$home/.config/guesthouse/recipes/$SATA_RECIPE.toml")
        [ -f "$recipe" ] && [ "$(cat "$recipe")" = "$SATA_RECIPE_TEXT" ] ||
            step recipe "Write $home/.config/guesthouse/recipes/$SATA_RECIPE.toml, as $user: a recipe whose one step lets Windows start from the SATA disk of the Proxmox VM, as Guesthouse installs it on NVMe." \
                "rm $home/.config/guesthouse/recipes/$SATA_RECIPE.toml"
        [ "$((ram * 1024))" -le "$spare" ] ||
            host_note "This host has $((spare / 1024)) GiB of RAM to spare now, beside 2 GiB for itself, and the VM takes $ram GiB whole at each start. Its hookscript won't start it until that's free."
        step machine "As $user: guesthouse-vm new $name --iso ${iso##*/} --kind windows --amd-card $card$server_args${new_driver_option:+ $new_driver_option ${driver##*/}} --cores $cores --ram $ram --disk $disk --remote-desktop on --set-up-for $SATA_RECIPE --yes. It makes the disk in $machine_dir." \
            "as $user: guesthouse-vm remove $machine_id --yes"
    elif [ "$part" = prepare ]; then
        host_note "The machine $name of $user is made already."
    fi

    if [ "$part" != prepare ]; then
        if [ -z "$made" ] && [ "$part" = finish ] && [ -z "$dry_run" ]; then
            die "there's no machine $name of $user yet. vm new $name --prepare makes it."
        fi
        if [ -z "$installed" ]; then
            case ,$(cat "$(file /sys/kernel/security/lsm)" 2>/dev/null), in
                *,landlock,*) ;;
                *) host_by_hand "Landlock doesn't run yet, and Guesthouse installs Windows in its jail. Reboot the host first, then run this again." ;;
            esac
        fi
        if [ -z "$vm_set_up" ]; then
            # setup-vm.sh puts the hookscript there, and would stop at the end without it.
            content=$(storage_content)
            case ,$content, in
                ,none,) host_by_hand "There's no storage $SNIPPETS_STORAGE for the hookscript, which setup-vm.sh puts there as a snippet." ;;
                ,-,) host_by_hand "Storage $SNIPPETS_STORAGE has no content line in /etc/pve/storage.cfg. Add snippets to what it holds, in Datacenter, Storage." ;;
                *,snippets,*) ;;
                *) step snippets "Let storage $SNIPPETS_STORAGE hold snippets as well as $content: pvesm set $SNIPPETS_STORAGE --content $content,snippets. The hookscript goes there." \
                    "pvesm set $SNIPPETS_STORAGE --content $content" ;;
            esac
        fi
        # The card is shared, so they don't stop this. The hookscript checks the RAM at each start.
        running=$(gpu_vms_running)
        [ -z "$running" ] || host_note "VM$running runs with the GPU now. The install and the VM share the card with it."
        if [ -z "$vm_made" ]; then
            used=$(pool_used)
            [ -n "$used" ] && host_note "$storage is $used % used. The disk takes up to $disk GiB there."
            if [ "${used:-0}" -ge 85 ] && [ -z "$pool_ok" ]; then
                host_by_hand "$storage is $used % used, 85 % or more. Make room, or say --pool-full-ok."
            fi
        fi
        [ -n "$installed" ] ||
            step install "As $user: guesthouse-vm install $machine_id. Windows installs by itself, in about 10 minutes, then starts once more for the recipe's step." \
                "as $user: guesthouse-vm remove $machine_id --yes"
        if [ -z "$vm_made" ]; then
            step stop_machine "Once the recipe's step has said it's done: as $user, guesthouse-vm stop $machine_id, so Windows shuts down cleanly with nothing booting in between. The machine stays in Guesthouse, off." \
                "as $user: guesthouse-vm start $machine_id, never while the VM runs"
            case $network in
                nat)
                    net="QEMU's own network, as Guesthouse has it, with Remote Desktop at 127.0.0.1:$rdp_port on this host"
                    [ -z "$agent_port" ] || net="$net, and Guesthouse's agent at 127.0.0.1:$agent_port" ;;
                bridge) net="a network card on $bridge, where Remote Desktop is shut until a rule in Windows lets it in" ;;
            esac
            step create "qm create $vmid --name $pve_name: $windows_title, OVMF with Microsoft's keys, q35, cpu host, $cores cores, $ram GiB, balloon 0, onboot 0, a new EFI disk and TPM, $net, and the machine's disk imported from $disk_path to $storage as sata0. Its notes say it needs Guesthouse." \
                "qm destroy $vmid --purge"
        fi
        [ -n "$vm_set_up" ] ||
            step setup_vm "setup-vm.sh --user $user $vmid $machine_id: the GPU's words and the agent's serial controller in args, memory and balloon, the hookscript in $SNIPPETS_STORAGE's snippets, and /etc/guesthouse/proxmox/$vmid.conf." \
                "qm set $vmid --delete args,hookscript, then rm /etc/guesthouse/proxmox/$vmid.conf"
        [ -n "$vm_running" ] || step start "qm start $vmid." "qm shutdown $vmid"
    fi

    print_plan
    if [ -n "$by_hand" ]; then
        [ -n "$dry_run" ] && [ -n "$plan" ] && say "That was a dry run, so nothing was changed." && return 2
        say "So nothing is done now."
        return 1
    fi
    if [ -z "$plan" ] && [ "$part" = prepare ]; then
        say "Nothing to do: the machine $name of $user is made."
        return 0
    fi
    if [ -z "$plan" ]; then
        say "Nothing to do: VM $vmid is made from the machine $name, and runs."
        say ""
        say_access
        return 0
    fi
    vm_go_ahead || return 2
    (trap clean_copies EXIT
     trap 'exit 1' HUP INT TERM
     vm_carry_out) || return 1
    say ""
    if [ "$part" = prepare ]; then
        say "Done. The machine $name is made. vm new $name --finish installs Windows and makes VM $vmid."
        return 0
    fi
    say "Done."
    say_access
}

vm() {
    case ${1:-} in
        new) shift && vm_new "$@" ;;
        refresh)
            shift
            # shellcheck source=packaging/proxmox/guesthouse-pve-vm-refresh.sh
            . "$HERE/guesthouse-pve-vm-refresh.sh" && vm_refresh "$@" ;;
        cleanup)
            shift
            # shellcheck source=packaging/proxmox/guesthouse-pve-vm-refresh.sh
            . "$HERE/guesthouse-pve-vm-refresh.sh" && vm_cleanup "$@" ;;
        *) die "vm takes new, refresh or cleanup." ;;
    esac
}
