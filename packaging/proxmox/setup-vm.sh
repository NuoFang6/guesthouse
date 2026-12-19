#!/bin/sh
# Sets a Proxmox VE VM up to run a Guesthouse machine's Windows with the GPU. It takes the GPU's words from
# `guesthouse-vm command MACHINE`, puts them in the VM's args: with the serial controller Guesthouse's agent in
# Windows looks for, sets memory: to the machine's RAM, puts
# the hookscript in a snippets storage and names it as the VM's hookscript, and writes what the hookscript reads
# to /etc/guesthouse/proxmox/VMID.conf. docs/proxmox.md says what else the VM needs, and what has run.
#
# From a clone, the snippet is hookscript.sh itself, as guesthouse.sh. From the package guesthouse-pve, it's
# hookscript-snippet.sh, as guesthouse-pve.sh, which runs the package's hookscript, so apt upgrade brings that one's
# changes. Each name is its own file, so a VM a clone set up keeps the copy it has.
#
# Usage: packaging/proxmox/setup-vm.sh [--user USER] [--slot N] [--ram SIZE] [--storage STORAGE]
#                                      [--render-address ADDRESS] [--agent-address ADDRESS]
#                                      [--memfd | --shm] [--dry-run] VMID MACHINE
#
# It runs as root on the Proxmox host, with the VM stopped. USER is the one that installed Guesthouse and made
# MACHINE, the user sudo was run by if it isn't given. N is the daemon's slot, 0 to 3, and the lowest of 1 to 3
# that no other VM here has if it isn't given, as Guesthouse's own machines take 0 first. SIZE is the guest's RAM,
# like 8G, the machine's if it isn't given. STORAGE holds snippets, local if it isn't given. ADDRESS is the render
# device's slot on pcie.0, 0x6 if it isn't given, or none for QEMU's choice. --agent-address is the same for the
# agent's serial controller, 0x8 if it isn't given, as Proxmox has USB at Guesthouse's 0x1d. --dry-run says
# what it would do.
#
# It can run again, after an update of Guesthouse or with other options. It only changes the GPU's words in
# args:, and leaves the rest of the line as it was. Any extra_daemon_env=, custom daemon= and memory_mode=memfd
# already in /etc/guesthouse/proxmox/VMID.conf are preserved, memory_mode unless --shm is passed, and a word on
# daemon_env= that guesthouse-vm command no longer prints moves to extra_daemon_env=.
set -eu

CONF_DIR=/etc/guesthouse/proxmox
# Where the package guesthouse-pve has these scripts, as hookscript-snippet.sh names it too.
PACKAGE_SHARE=/usr/share/guesthouse-pve
HERE=$(CDPATH='' cd -- "$(dirname -- "$(readlink -f -- "$0")")" && pwd)

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'setup-vm: %s\n' "$*" >&2
    exit 1
}

# The GPU's words, which the VM's args: may have from an earlier run. A flag and its value are one item here.
is_gpu_word() {
    case $1 in
        "-device vmbus-bridge,"* | "-device hv-timesync" | "-device gpupv-"* | "-chardev socket,id=gpg,"* | \
            "-chardev socket,id=gpv,"* | "-object memory-backend-file,id=gpio,"* | \
            "-object memory-backend-file,id=ram0,"* | "-machine memory-backend=ram0") return 0 ;;
    esac
    return 1
}

# The serial controller Guesthouse prints for its agent in Windows, which listens only while Windows sees it.
# Only the controller is taken. The port on it would be a socket QEMU makes in the user's run folder, and
# QEMU runs as root here.
is_agent_word() {
    case $1 in
        "-device virtio-serial-pci,id=agent-serial,"* | "-device virtio-serial-pci,id=agent-serial") return 0 ;;
    esac
    return 1
}

# Runs a command as USER in a session of its own, with no terminal and nothing to read, so it has no part in root's.
as_user() {
    as_user_name=$1
    shift
    setsid -w runuser -u "$as_user_name" -- "$@" </dev/null
}

# What goes in the snippets storage, and its name there: the package's snippet, or a clone's hookscript.
hook_files() {
    if [ "$HERE" = "$PACKAGE_SHARE" ]; then
        hook_from=$HERE/hookscript-snippet.sh
        hook_name=guesthouse-pve.sh
    else
        hook_from=$HERE/hookscript.sh
        hook_name=guesthouse.sh
    fi
}

# Whether VALUE, of one line, is wholly of the shape REGEX, an extended one.
shape() {
    case $1 in
        '' | *'
'*) return 1 ;;
    esac
    printf '%s\n' "$1" | grep -Eqx -e "$2"
}

# Replaces the first OLD in LINE with NEW, as plain text.
swap_first() {
    case $1 in
        *"$2"*) printf '%s%s%s' "${1%%"$2"*}" "$3" "${1#*"$2"}" ;;
        *) printf '%s' "$1" ;;
    esac
}

# What QEMU's line in the printed script has, one flag and its value on each line.
qemu_words() {
    awk '
        # The line of QEMU itself, after any of its environment, which the script prints first.
        /qemu-system-x86_64 \\$/ && !/^ *-/ && !/^ *#/ { inside = 1; next }
        inside && /^  -/ {
            line = $0
            sub(/^  /, "", line)
            sub(/ \\$/, "", line)
            print line
            if ($0 !~ / \\$/)
                inside = 0
            next
        }
        { inside = 0 }
    '
}

# Whether each path, and each folder above it, is root's and only root can write to it.
root_owned() {
    for path in "$@"; do
        while :; do
            info=$(stat -c '%u %A' -- "$path" 2>/dev/null) || return 1
            [ "${info%% *}" = 0 ] || return 1
            case ${info#* } in
                ?????w????* | ????????w?*)
                    # A folder writable by all with its sticky bit, like /tmp, still keeps others' files apart, but not this.
                    return 1
                    ;;
            esac
            [ "$path" = / ] && break
            path=$(dirname -- "$path")
        done
    done
}

main() {
    user=${SUDO_USER:-} slot='' ram='' storage=local render_address=0x6 agent_address=0x8 memory_mode='' dry_run=''
    while [ $# -gt 0 ]; do
        case $1 in
            --user) [ $# -gt 1 ] || die "$1 needs a value."; user=$2; shift 2 ;;
            --slot) [ $# -gt 1 ] || die "$1 needs a value."; slot=$2; shift 2 ;;
            --ram) [ $# -gt 1 ] || die "$1 needs a value."; ram=$2; shift 2 ;;
            --storage) [ $# -gt 1 ] || die "$1 needs a value."; storage=$2; shift 2 ;;
            --render-address) [ $# -gt 1 ] || die "$1 needs a value."; render_address=$2; shift 2 ;;
            --agent-address) [ $# -gt 1 ] || die "$1 needs a value."; agent_address=$2; shift 2 ;;
            --memfd) memory_mode=memfd; shift ;;
            --shm) memory_mode=shm; shift ;;
            --dry-run) dry_run=1; shift ;;
            -*) die "there's no option $1." ;;
            *) break ;;
        esac
    done
    [ $# -eq 2 ] || die "name the VM's ID and the Guesthouse machine, such as: setup-vm.sh 101 windows"
    vmid=$1
    machine=$2
    case $vmid in
        '' | *[!0-9]*) die "$vmid isn't a VM ID." ;;
    esac
    case $machine in
        -* | '' | *[[:cntrl:]]*) die "the machine name can't be empty, start with -, or have control characters." ;;
    esac
    [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox host."
    command -v qm >/dev/null || die "there's no qm, so this isn't a Proxmox VE host."
    [ -n "$user" ] || die "name the user that installed Guesthouse, with --user."
    [ "$user" != root ] || die "Guesthouse runs as an ordinary user, not as root."
    uid=$(id -u "$user" 2>/dev/null) || die "there's no user $user."
    home=$(getent passwd "$user" | cut -d: -f6)
    # A user's install of install.sh's comes first, then Guesthouse's package, as the app has it.
    program=$home/.local/lib/guesthouse/current
    [ -x "$program/guesthouse-vm" ] || [ ! -x /usr/libexec/guesthouse/guesthouse-vm ] || program=/usr/libexec/guesthouse
    [ -x "$program/guesthouse-vm" ] || die "$user has no Guesthouse at $program, and Guesthouse's package isn't installed."
    hook_files
    for file in "$HERE/hookscript.sh" "$hook_from"; do
        [ -f "$file" ] || die "${file##*/} isn't beside this script."
    done
    root_owned "$HERE" "$HERE/hookscript.sh" "$hook_from" "$HERE/setup-vm.sh" ||
        die "$HERE has a file or folder that someone other than root can change, and the hookscript from it runs as root. Clone Guesthouse as root into a folder of root's, as docs/proxmox.md says."

    config=$(qm config "$vmid") || die "there's no VM $vmid."
    status=$(qm status "$vmid")
    [ "$status" = "status: stopped" ] || [ -n "$dry_run" ] || die "VM $vmid has to be stopped first."
    check_vm
    read_existing_conf
    if [ -z "$memory_mode" ]; then
        memory_mode=${existing_memory_mode:-shm}
    fi
    if [ "$memory_mode" = memfd ]; then
        [ -x "$HERE/guesthouse-pve-memfd.py" ] || die "guesthouse-pve-memfd.py isn't beside this script."
        root_owned "$HERE/guesthouse-pve-memfd.py" ||
            die "$HERE/guesthouse-pve-memfd.py can be changed by someone other than root."
    fi

    if [ -z "$slot" ]; then
        slot=$(free_slot)
    fi
    case $slot in
        0 | 1 | 2 | 3) ;;
        *) die "the slot is 0 to 3, not $slot." ;;
    esac
    case $render_address in
        none | 0x[0-9a-f] | 0x1[0-9a-f]) ;;
        *) die "the render device's address is a slot on pcie.0 such as 0x6, or none, not $render_address." ;;
    esac
    case $agent_address in
        none | 0x[0-9a-f] | 0x1[0-9a-f]) ;;
        *) die "the agent's controller's address is a slot on pcie.0 such as 0x8, or none, not $agent_address." ;;
    esac
    [ "$agent_address" = none ] || [ "$agent_address" != "$render_address" ] ||
        die "the render device and the agent's controller can't both be at $render_address."

    say "asking Guesthouse for $machine's words, as $user"
    printed=$(as_user "$user" env -i HOME="$home" USER="$user" LOGNAME="$user" PATH=/usr/local/bin:/usr/bin:/bin \
        XDG_RUNTIME_DIR="/run/user/$uid" GUESTHOUSE_PROGRAM="$program" "$program/guesthouse-vm" command "$machine") ||
        die "guesthouse-vm command $machine failed."
    make_words
    carry_daemon_env
    write_conf
    make_args

    hook=$(pvesm path "$storage:snippets/$hook_name") || die "there's no storage $storage."
    pvesm status --content snippets 2>/dev/null | awk 'NR > 1 { print $1 }' | grep -qx "$storage" ||
        die "storage $storage doesn't hold snippets. pvesm set $storage --content with snippets added turns it on."

    hook_dir=$(dirname -- "$hook")
    memfd_note=''
    if [ "$memory_mode" = memfd ] && [ "$HERE" != "$PACKAGE_SHARE" ]; then
        memfd_note=" and guesthouse-pve-memfd.py at $hook_dir/guesthouse-pve-memfd.py"
    fi
    if [ -n "$dry_run" ]; then
        printf '\n%s\n\n%s\n\n%s\n\n%s\n' "it would put ${hook_from##*/} at $hook$memfd_note, and write $CONF_DIR/$vmid.conf:" \
            "$conf_text" "and run:" \
            "qm set $vmid --memory $memory --balloon 0 --hookscript $storage:snippets/$hook_name --args '$args'"
        return 0
    fi
    mkdir -p "$hook_dir" "$CONF_DIR"
    install -m 0755 "$hook_from" "$hook"
    if [ "$memory_mode" = memfd ] && [ "$HERE" != "$PACKAGE_SHARE" ]; then
        install -m 0755 "$HERE/guesthouse-pve-memfd.py" "$hook_dir/guesthouse-pve-memfd.py"
    fi
    printf '%s\n' "$conf_text" >"$CONF_DIR/$vmid.conf.new"
    # The config first, so a qm set that fails leaves the file and args: as they were, and agreeing.
    qm set "$vmid" --memory "$memory" --balloon 0 --hookscript "$storage:snippets/$hook_name" --args "$args" >/dev/null || {
        rm -f "$CONF_DIR/$vmid.conf.new"
        die "qm set failed, and VM $vmid is as it was."
    }
    mv "$CONF_DIR/$vmid.conf.new" "$CONF_DIR/$vmid.conf"
    say "VM $vmid is set up, with $ram in slot $slot. qm start $vmid starts it with the GPU."
}

# What Windows on GPU-PV needs of the VM, that this script doesn't set itself.
check_vm() {
    printf '%s\n' "$config" | grep -q '^bios: ovmf$' || die "VM $vmid needs bios: ovmf, the UEFI firmware."
    printf '%s\n' "$config" | grep -Eq '^machine: (pc-)?q35' || die "VM $vmid needs a q35 machine type."
    printf '%s\n' "$config" | grep -Eq '^ostype: win(10|11)$' ||
        say "note: VM $vmid's ostype isn't win10 or win11, and Proxmox gives Windows its Hyper-V flags by that."
    printf '%s\n' "$config" | grep -Eq '^cpu: host' || say "note: VM $vmid's cpu isn't host, and only host has run."
    case $(printf '%s\n' "$config" | sed -n 's/^args: //p') in
        *[\'\"\\]*) die "VM $vmid's args: has quotes or backslashes, so this can't tell its words apart. Edit it by hand." ;;
    esac
}

# The lowest of 1 to 3 that no other VM's file names.
free_slot() {
    for n in 1 2 3; do
        taken=''
        for file in "$CONF_DIR"/*.conf; do
            [ -f "$file" ] && [ "$file" != "$CONF_DIR/$vmid.conf" ] || continue
            grep -qx "slot=$n" "$file" && taken=1
        done
        [ -n "$taken" ] || {
            say "$n"
            return
        }
    done
    die "slots 1 to 3 are taken. Name one with --slot."
}

# The GPU's words from the printed script, with this VM's run folder and memory files in place of the printed ones.
make_words() {
    # Since 0.13.0 Guesthouse makes the run folder's notes folder on the same line: mkdir -p RUN RUN-notes.
    printed_run=$(printf '%s\n' "$printed" |
        sed -n -e 's|^mkdir -p \(/.*/guesthouse/run[-0-9]*\)$|\1|p' \
            -e 's|^mkdir -p \(/[^ ]*/guesthouse/run[-0-9]*\) \1-notes$|\1|p' | head -n 1)
    printed_ram_file=$(printf '%s\n' "$printed" | sed -n 's/^ *GUESTHOUSE_RAM_FILE=\([^ ]*\) \\$/\1/p')
    printed_window_file=$(printf '%s\n' "$printed" | sed -n 's/^ *GUESTHOUSE_WINDOW_FILE=\([^ ]*\) \\$/\1/p')
    printed_ram=$(printf '%s\n' "$printed" | sed -n 's/^ *GUESTHOUSE_RAM=\([^ ]*\) \\$/\1/p')
    # They are only looked for in the words, as text. Each has to be what Guesthouse prints, and nothing else.
    shape "$printed_run" "/run/user/$uid/guesthouse/run(-[0-9]+)?" && shape "$printed_ram_file" "(/[A-Za-z0-9_.-]+)+" &&
        shape "$printed_window_file" "(/[A-Za-z0-9_.-]+)+" && shape "$printed_ram" "[1-9][0-9]*G" ||
        die "guesthouse-vm command printed a script this doesn't know. Its version may be newer than this script."
    ram=${ram:-$printed_ram}
    case $ram in
        [1-9]*G) ;;
        *) die "the RAM is a number of GiB, like 8G, not $ram." ;;
    esac
    case ${ram%G} in
        *[!0-9]*) die "the RAM is a number of GiB, like 8G, not $ram." ;;
    esac
    memory=$((${ram%G} * 1024))
    case $slot in
        0) run=/run/user/$uid/guesthouse/run ;;
        *) run=/run/user/$uid/guesthouse/run-$slot ;;
    esac
    gpu_words=$(printf '%s\n' "$printed" | qemu_words | while IFS= read -r word; do
        if is_gpu_word "$word"; then
            printf '%s\n' "$word"
        fi
    done)
    printf '%s\n' "$gpu_words" | grep -q '^-device gpupv-render,' ||
        die "guesthouse-vm command $machine printed no GPU words. Its notes, from setup-vm.sh --dry-run's run of it, may say why."
    if [ "${memory_mode:-shm}" = memfd ]; then
        ram_path=/run/guesthouse-pve/$vmid/ram
        window_path=/run/guesthouse-pve/$vmid/window
    else
        ram_path=/dev/shm/gpupv-ram.$vmid
        window_path=/dev/shm/gpupv-window.$vmid
    fi
    gpu_words=$(printf '%s\n' "$gpu_words" | while IFS= read -r word; do
        word=$(swap_first "$word" "path=$printed_run/" "path=$run/")
        word=$(swap_first "$word" "mem-path=$printed_ram_file," "mem-path=$ram_path,")
        word=$(swap_first "$word" "mem-path=$printed_window_file," "mem-path=$window_path,")
        case $word in
            "-object memory-backend-file,id=ram0,size="*)
                rest=${word#-object memory-backend-file,id=ram0,size=}
                word="-object memory-backend-file,id=ram0,size=$ram,${rest#*,}"
                ;;
            "-device gpupv-render,"*)
                [ "$render_address" = none ] || word="$word,bus=pcie.0,addr=$render_address"
                ;;
            # QEMU runs as root here, so each channel only takes a daemon that runs as the user.
            "-device gpupv-global,"* | "-device gpupv-vgpu,"*)
                word="$word,owner=$uid"
                ;;
        esac
        printf '%s\n' "$word"
    done)
    check_gpu_words
    # Guesthouse prints the controller since 0.16. An older one has no agent that looks for it.
    agent_word=''
    if printf '%s\n' "$printed" | qemu_words | grep -Eq '^-device virtio-serial-pci,id=agent-serial(,|$)'; then
        agent_word='-device virtio-serial-pci,id=agent-serial'
        [ "$agent_address" = none ] || agent_word="$agent_word,bus=pcie.0,addr=$agent_address"
    fi
    # The daemon's words for the card, and any others, except those the hookscript sets for this VM.
    # Root reads them at each start, so only plain words, and the script stops at anything else.
    daemon_env=''
    daemon_lines=$(printf '%s\n' "$printed" | sed -n '/^# The daemon\./,/^# QEMU connects/ s/^ *\(GUESTHOUSE_.*\) \\$/\1/p')
    while IFS= read -r word; do
        [ -n "$word" ] || continue
        printf '%s\n' "$word" | grep -Eqx 'GUESTHOUSE_[A-Z0-9_]+=[A-Za-z0-9_@%+=:,./-]*' ||
            die "the daemon's environment has $word, which this can't pass on, as it has quotes or a space."
        case $word in
            GUESTHOUSE_RAM=* | GUESTHOUSE_RAM_FILE=* | GUESTHOUSE_WINDOW_FILE=* | GUESTHOUSE_SLOT=*) ;;
            GUESTHOUSE_PVE_*) die "the daemon's environment cannot set reserved variable ${word%%=*}." ;;
            *) daemon_env="${daemon_env:+$daemon_env }$word" ;;
        esac
    done <<EOF
$daemon_lines
EOF
}

# QEMU runs these as root, so each has to be exactly the shape Guesthouse prints today, with this VM's paths.
check_gpu_words() {
    hex='0x[0-9a-f]+'
    id='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
    if [ "${memory_mode:-shm}" = memfd ]; then
        win_re="/run/guesthouse-pve/$vmid/window"
        ram_re="/run/guesthouse-pve/$vmid/ram"
    else
        win_re="/dev/shm/gpupv-window\\.$vmid"
        ram_re="/dev/shm/gpupv-ram\\.$vmid"
    fi
    while IFS= read -r word; do
        printf '%s\n' "$word" | grep -Eqx \
            -e "-device vmbus-bridge,mmio-base=$hex,mmio-size=$hex" \
            -e "-device hv-timesync" \
            -e "-chardev socket,id=gpg,path=$run/global\\.sock,reconnect-ms=[0-9]+" \
            -e "-chardev socket,id=gpv,path=$run/vgpu\\.sock,reconnect-ms=[0-9]+" \
            -e "-object memory-backend-file,id=gpio,size=64G,mem-path=$win_re,share=on" \
            -e "-device gpupv-global,chardev=gpg,instanceid=$id,iomem=gpio,iomem-base=$hex,owner=$uid" \
            -e "-device gpupv-vgpu,chardev=gpv,instanceid=$id,owner=$uid" \
            -e "-object memory-backend-file,id=ram0,size=${ram%G}G,mem-path=$ram_re,share=on(,align=2M)?" \
            -e "-machine memory-backend=ram0" \
            -e "-device gpupv-render,channel=$id,hostcaps=[0-9]+(,version=[0-9]+)?(,vendor-id=$hex,device-id=$hex)?(,bus=pcie\\.0,addr=$hex)?" ||
            die "guesthouse-vm command printed $word, which this doesn't know. Guesthouse may be newer than this script."
    done <<EOF
$gpu_words
EOF
    [ "$(printf '%s\n' "$gpu_words" | wc -l)" -eq 10 ] ||
        die "guesthouse-vm command printed other GPU words than the ten this knows. Guesthouse may be newer than this script."
}

# Keeps what the user set in an existing VMID.conf across re-runs: extra_daemon_env=, a custom daemon=, and
# memory_mode=. daemon_env= is read for carry_daemon_env.
read_existing_conf() {
    existing_daemon=''
    extra_daemon_env=''
    old_daemon_env=''
    existing_memory_mode=''
    [ -f "$CONF_DIR/$vmid.conf" ] || return 0
    [ -r "$CONF_DIR/$vmid.conf" ] || die "cannot read $CONF_DIR/$vmid.conf."
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            daemon=*) existing_daemon=${line#daemon=} ;;
            daemon_env=*) old_daemon_env=${line#daemon_env=} ;;
            extra_daemon_env=*) extra_daemon_env=${line#extra_daemon_env=} ;;
            memory_mode=*) existing_memory_mode=${line#memory_mode=} ;;
        esac
    done <"$CONF_DIR/$vmid.conf"
    case $existing_memory_mode in
        '' | shm | memfd) ;;
        *) die "$CONF_DIR/$vmid.conf has memory_mode=$existing_memory_mode, expected shm or memfd." ;;
    esac
    if [ -n "$existing_daemon" ]; then
        case $existing_daemon in
            /*) ;;
            *) die "$CONF_DIR/$vmid.conf has daemon=$existing_daemon, which must be an absolute path." ;;
        esac
        case $existing_daemon in
            *[!A-Za-z0-9_./:-]*)
                die "$CONF_DIR/$vmid.conf has daemon=$existing_daemon, which can only have letters, digits and _ . / : -." ;;
        esac
        say "note: preserving custom daemon=$existing_daemon from $CONF_DIR/$vmid.conf."
    fi
    case $extra_daemon_env in
        *[![:space:]]*)
            set -f
            for word in $extra_daemon_env; do
                word_rc=0
                env_word "$word" || word_rc=$?
                case $word_rc in
                    1) die "$CONF_DIR/$vmid.conf has extra_daemon_env with $word, and only GUESTHOUSE_NAME=VALUE words, with no quotes or spaces, go there." ;;
                    2) die "$CONF_DIR/$vmid.conf has extra_daemon_env with reserved variable ${word%%=*}." ;;
                esac
            done
            set +f
            ;;
        *) extra_daemon_env='' ;;
    esac
}

# Whether $1 is a word the hookscript passes on to the daemon: a plain GUESTHOUSE_NAME=VALUE, with no quotes or
# spaces. It ends with 2 for a name the hookscript sets for each VM itself.
env_word() {
    printf '%s\n' "$1" | grep -Eqx 'GUESTHOUSE_[A-Z0-9_]+=[A-Za-z0-9_@%+=:,./-]*' || return 1
    case $1 in
        GUESTHOUSE_SLOT=* | GUESTHOUSE_RAM=* | GUESTHOUSE_RAM_FILE=* | GUESTHOUSE_WINDOW_FILE=* | GUESTHOUSE_PVE_*) return 2 ;;
    esac
}

# Switches of the user's on daemon_env=, where the docs put them before there was extra_daemon_env=, move to
# extra_daemon_env=, as daemon_env= is written anew from what guesthouse-vm command prints. A name it prints, or
# that extra_daemon_env= has already, keeps the value that one has.
carry_daemon_env() {
    carried=''
    set -f
    for word in $old_daemon_env; do
        case " $daemon_env $extra_daemon_env " in
            *" ${word%%=*}="*) continue ;;
        esac
        word_rc=0
        env_word "$word" || word_rc=$?
        case $word_rc in
            1) die "$CONF_DIR/$vmid.conf has $word on daemon_env=, which can't move to extra_daemon_env=, as only GUESTHOUSE_NAME=VALUE words, with no quotes or spaces, go there. Take it out or put it right, and run this again." ;;
            2) die "$CONF_DIR/$vmid.conf has ${word%%=*} on daemon_env=, which the hookscript sets for each VM. Take it out, and run this again." ;;
        esac
        carried="${carried:+$carried }$word"
    done
    set +f
    [ -n "$carried" ] || return 0
    extra_daemon_env="${extra_daemon_env:+$extra_daemon_env }$carried"
    say "note: moving $carried from daemon_env= to extra_daemon_env=, as guesthouse-vm command doesn't print it."
}

write_conf() {
    conf_text="# Written by Guesthouse's packaging/proxmox/setup-vm.sh for VM $vmid, from the machine $machine.
# The hookscript reads it. Run setup-vm.sh again rather than changing it, as args: has to agree.
user=$user
slot=$slot
ram=$ram
machine=$machine
daemon_env=$daemon_env"
    [ -z "${existing_daemon:-}" ] || conf_text="$conf_text
daemon=$existing_daemon"
    [ -z "${extra_daemon_env:-}" ] || conf_text="$conf_text
extra_daemon_env=$extra_daemon_env"
    [ "${memory_mode:-shm}" != memfd ] || conf_text="$conf_text
memory_mode=memfd"
}

# The GPU's words first, in the printed order, then the agent's controller, and then whatever else args: had.
make_args() {
    rest=''
    set -f
    # shellcheck disable=SC2046
    set -- $(printf '%s\n' "$config" | sed -n 's/^args: //p')
    set +f
    while [ $# -gt 0 ]; do
        if [ $# -ge 2 ] && { is_gpu_word "$1 $2" || is_agent_word "$1 $2"; }; then
            shift 2
            continue
        fi
        rest="$rest $1"
        shift
    done
    args=$(printf '%s\n' "$gpu_words" | tr '\n' ' ' | sed 's/ $//')${agent_word:+ $agent_word}$rest
}

main "$@"
