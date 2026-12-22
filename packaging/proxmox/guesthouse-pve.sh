#!/bin/sh
# Sets up guests and shared GPU access on Proxmox VE 9.
# docs/proxmox.md says what each part is for.
# Usage: packaging/proxmox/guesthouse-pve.sh check [--report]
#        packaging/proxmox/guesthouse-pve.sh status [--urgent-only | --json]
#        packaging/proxmox/guesthouse-pve.sh host [--user NAME] [--suite stable|testing] [--no-subscription] [--dry-run] [--yes]
#        packaging/proxmox/guesthouse-pve.sh update [--suite stable|testing] [--refresh] [--migrate-sources] [--unhold-qemu] [--yes] [--dry-run]
#        packaging/proxmox/guesthouse-pve.sh qemu [--suite stable|testing] [--no-apt-hook] [--dry-run] [--yes]
#        packaging/proxmox/guesthouse-pve.sh guard enable|disable [--dry-run] [--yes] | status
#        packaging/proxmox/guesthouse-pve.sh vm new NAME --vmid ID [--user NAME] [--iso PATH] [--driver PATH]
#                [--card PCI] [--cores N] [--ram GIB] [--disk GIB] [--storage STORAGE] [--network nat|bridge]
#                [--rdp-port PORT] [--agent-port PORT] [--bridge BRIDGE] [--prepare|--finish]
#                [--windows-server-index INDEX] [--pool-full-ok] [--dry-run] [--yes]
#        packaging/proxmox/guesthouse-pve.sh vm refresh [VMID | --all] [--dry-run] [--yes]
#        packaging/proxmox/guesthouse-pve.sh vm cleanup [--dry-run] [--yes]
#        packaging/proxmox/guesthouse-pve.sh lxc --ctid ID --device /dev/dri/renderD128 --gid GID [--dry-run|--confirm|--apply]
#        packaging/proxmox/guesthouse-pve.sh setup
#        packaging/proxmox/guesthouse-pve.sh setup --menu
#        packaging/proxmox/guesthouse-pve.sh create --vmid ID --profile desktop|server|windows-server
#                [--distro NAME] --iso STORAGE:iso/FILE.iso --storage STORAGE [--dry-run|--confirm|--apply]
#        packaging/proxmox/guesthouse-pve.sh linux --vmid ID --profile desktop|server --distro NAME
#                [--guest] [--dry-run|--confirm|--apply]
#        packaging/proxmox/guesthouse-pve.sh windows-server --iso PATH [--windows-server-index INDEX]
#
# setup resumes a saved Windows plan. Use --menu to choose another task.
# create prepares a stopped VM for manual ISO installation. linux configures AMD native context
# on a stopped VM. With --guest it prepares Mesa via the QEMU Guest Agent on a running VM.
# Windows Server 2025 GPU-PV is experimental and needs a matching Guesthouse runtime.
# They run as root on the host, as /etc/pve and the users' homes are root's to read.
# lxc previews sharing a render node with a stopped, unprivileged CT. Use its render group ID.
# update previews (--dry-run) or applies checked GPU-VM package updates without stopping VMs.
# status prints a read-only summary of packages, protection, kernel, repo signatures and GPU VMs.
# guard enables, disables or checks the APT pre-install QEMU hook in /etc/apt/apt.conf.d/90guesthouse-pve.
# check only reads: it changes nothing and opens no device, and of other programs it runs only
# guesthouse-check, as its user, and QEMU, to list its devices. It says what the host has and lacks, in the
# order to put it right. --report prints the same without the names of users, the host and VMs, and without
# users' paths, for pasting into an issue. It ends with 1 if something stops a VM from starting with the GPU,
# or stops Guesthouse from making the guest, with 0 if not, and with 2 if it can't tell.
#
# host prepares the ordinary user (guesthouse by default), kvm and render groups, lingering, Guesthouse
# from the signed Proxmox repository, and Landlock on the kernel line. A user's own installation stays.
# It uses the configured suite, otherwise stable. --suite selects stable or testing. It moves the old
# guesthouse.sources aside and pins the repository's QEMU out until qemu asks for it. With enterprise
# sources but no subscription, --no-subscription replaces them with their no-subscription equivalents.
# Cluster and HA hosts are refused. A kernel line it can't safely change is left to do by hand.
# host shows the plan and rollback steps and asks first. --dry-run only shows them. --yes runs the plan.
# Changes go in /var/log/guesthouse-pve.log. Exit 0 means ready, 1 means failed or manual work left,
# 2 means dry run or declined. A kernel-line change counts from the next boot. host never reboots.
#
# qemu checks the QEMU Proxmox starts for the GPU-PV devices and properties. A working pinned or held
# build stays. AMD native context VMs require a held build with AMD support. For other VMs,
# qemu fetches the suite's index, updates the pins, enables the APT QEMU guard unless --no-apt-hook,
# removes a hold and installs only pve-qemu-kvm after an apt simulation, with --no-remove. It restores its
# changes except the key if a step fails. Then it looks at the installed devices again. Running VMs keep
# their QEMU until they're next started, and it names those with the GPU. It shows the plan and
# asks, and ends, as host does, and with 1 when the QEMU it got still lacks something.
#
# vm new makes a Proxmox VM of a new Guesthouse machine, in two parts with a reboot between them if need
# be. --prepare takes --iso, --card (PCI address) and --driver (the maker's Windows installer).
# --amd-driver still works on AMD. guesthouse-vm new unpacks AMD's or Intel's driver. Intel is experimental.
# NVIDIA setup runs once per user. With an existing setup its default card and driver stay and --driver
# can be omitted. The new machine uses the named card. Private installers and ISOs are copied for the user.
# --finish installs Windows with Landlock, runs the SATA recipe, shuts down, imports the disk, sets up the
# hookscript in local snippets and starts the VM. NAT forwards RDP to loopback; a bridge gives it LAN access.
# Without either switch it resumes both parts. RAM defaults to what the host can spare, up to 8 GiB.
# Storage 85 % full needs --pool-full-ok. An unrelated VM ID is refused. It shows the plan and asks as host does.
#
# GUESTHOUSE_PVE_ROOT puts a folder in front of every file it reads or writes and of QEMU, so the tests can
# give it a host of their own. lxc refuses a test root. The other programs it runs come from PATH.
set -u
export LC_ALL=C

ROOT=${GUESTHOUSE_PVE_ROOT:-}
# The folder of this script, where its parts are. A link to it leads there too.
HERE=$(CDPATH='' cd -- "$(dirname -- "$(readlink -f -- "$0")")" && pwd)
# Where the package guesthouse-pve has these scripts, with guesthouse-pve in /usr/sbin. What's said to run next is
# named as it's run here: from the package, or from a clone.
PACKAGE_SHARE=/usr/share/guesthouse-pve
SELF=packaging/proxmox/guesthouse-pve.sh SETUP_VM_SELF=packaging/proxmox/setup-vm.sh
BUILD_SELF=packaging/proxmox/build-pve-qemu-kvm.sh
[ "$HERE" != "$PACKAGE_SHARE" ] || SELF=guesthouse-pve SETUP_VM_SELF=$PACKAGE_SHARE/setup-vm.sh BUILD_SELF="a clone's $BUILD_SELF"
# The cards Windows has run on with GPU-PV under Proxmox, as docs/proxmox.md has them. Which cards Guesthouse
# itself knows is guesthouse-check's to say, and this asks it.
PROXMOX_RAN_CARDS='1002:15bf'
# What the host needs left of its RAM beside a guest's, as the hookscript has it.
RESERVE_MIB=2048
# The devices setup-vm.sh puts in a VM's args:, and what it always gives them, as DEVICE.PROPERTY.
QEMU_DEVICES='vmbus-bridge hv-timesync gpupv-global gpupv-vgpu gpupv-render'
QEMU_PROPERTIES='vmbus-bridge.mmio-base vmbus-bridge.mmio-size gpupv-global.chardev gpupv-global.instanceid
gpupv-global.iomem gpupv-global.iomem-base gpupv-global.owner gpupv-vgpu.chardev gpupv-vgpu.instanceid
gpupv-vgpu.owner gpupv-render.channel gpupv-render.hostcaps'
# What Guesthouse's installer puts in swtpm's local AppArmor rules, each a line of its own.
SWTPM_RULE='owner /run/user/[0-9]*/guesthouse/** rwk,'
SWTPM_SOCKET_RULE='unix (send, receive) type=stream addr=none,'
# How long guesthouse-check may take. It reads files and asks no one, so it's done in a second.
CHECK_SECONDS=60
# Where Guesthouse's Debian package puts the release, for every user. An install of install.sh's is in a
# user's home and comes first for that user, as the app has it.
PACKAGE_PROGRAM=/usr/libexec/guesthouse
# Where that package comes from on Proxmox: this repository, with the pve-qemu-kvm it was checked with, in
# the file docs/proxmox.md has for it. Guesthouse's own apt repository, as docs/install.md has it, brings each
# release before that, and a Proxmox host doesn't take it.
PROXMOX_REPO=https://pkg.ruxn.com/proxmox
PROXMOX_REPO_PATTERN='pkg[.]ruxn[.]com/proxmox/?([[:space:]]|$)'
GPUPV_SOURCES=/etc/apt/sources.list.d/guesthouse-gpupv.sources
OWN_REPO_PATTERN='pkg[.]ruxn[.]com/guesthouse/apt/?([[:space:]]|$)'
OWN_SOURCES=/etc/apt/sources.list.d/guesthouse.sources

# The results are kept split by the unit separator, as a tab would let read join empty fields.
sep=$(printf '\037')
tab=$(printf '\t')
results=''
failed=0
report=''

die() {
    printf 'guesthouse-pve: %s\n' "$*" >&2
    exit 2
}

# One result: the state (ok, note, warning or failed), the title, what was found, and the fix.
result() {
    results="$results$1$sep$2$sep$3$sep${4:-}
"
    [ "$1" != failed ] || failed=1
}

ok() { result ok "$@"; }
note() { result note "$@"; }
warning() { result warning "$@"; }
fail() { result failed "$@"; }

file() { printf '%s%s' "$ROOT" "$1"; }

# A user's name as it's printed: USER for --report.
shown() {
    if [ -n "$report" ]; then
        printf 'USER'
    else
        printf '%s' "$1"
    fi
}

has() { command -v "$1" >/dev/null 2>&1; }

# A package's status and installed version, such as "hi 1.0": what was asked for (h for one on hold) and i.
package_status() {
    dpkg-query -W -f='${db:Status-Abbrev}${Version}\n' "$1" 2>/dev/null | sed -n 's/^\([a-z]\)i *\(.*\)/\1i \2/p' | head -n 1
}

installed() { package_status "$1" | sed 's/^[a-z]i //'; }

# Whether version $1 is lower than $2, as Debian sorts them.
older() { dpkg --compare-versions "$1" lt "$2"; }

# Proxmox's version of a build of ours: what comes before +virgl or +gpupv.
base_version() { printf '%s\n' "$1" | sed -e 's/+virgl.*//' -e 's/+gpupv.*//'; }

# A VM's config without its snapshots, which follow in sections of their own.
vm_config() { sed '/^\[/,$d' "$1"; }

vm_line() { printf '%s\n' "$2" | sed -n "s/^$1: //p" | head -n 1; }

# --- The host ---

check_proxmox() {
    has pveversion || die "there's no pveversion, so this isn't a Proxmox VE host."
    # pmxcfs makes /etc/pve. Without it running, the folder is empty and every VM would seem to be missing.
    [ -e "$(file /etc/pve/.version)" ] || die "/etc/pve is empty, so pve-cluster isn't running. Start it first."
    pve=$(pveversion 2>/dev/null | sed -n 's|^pve-manager/\([^/ ]*\).*|\1|p')
    debian=$(cat "$(file /etc/debian_version)" 2>/dev/null)
    kernel=$(cat "$(file /proc/sys/kernel/osrelease)" 2>/dev/null)
    case $pve in
        9.*) ok "Proxmox VE" "pve-manager $pve, Debian ${debian:-?}, kernel ${kernel:-?}." ;;
        '') warning "Proxmox VE" "pveversion said no version." "Only Proxmox VE 9 has run." ;;
        *) warning "Proxmox VE" "pve-manager $pve, Debian ${debian:-?}, kernel ${kernel:-?}." \
            "Only Proxmox VE 9 on Debian 13 has run." ;;
    esac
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

# For the display function in dev, with its PCI vendor in vendor.
card_details() {
    host_driver=''
    [ -L "$dev/driver" ] && host_driver=$(basename "$(readlink "$dev/driver")")
    render=''
    for node in "$dev"/drm/renderD*; do
        [ -e "$node" ] && render=${node##*/}
    done
    case $vendor in
        1002) maker=AMD want=amdgpu drivers=amdgpu ;;
        10de) maker=NVIDIA want=nvidia drivers='nvidia|nvidia_drm|nvidia-drm' ;;
        8086) maker=Intel want='i915 or xe' drivers='i915|xe' ;;
        *) return 1 ;;
    esac
    case $vendor:$host_driver in
        1002:amdgpu | 10de:nvidia | 8086:i915 | 8086:xe) bound=yes ;;
        *) bound=no ;;
    esac
}

# How the kernel's line is changed. proxmox-boot-tool keeps the boot partitions of a ZFS root in step, with
# systemd-boot on UEFI, which reads /etc/kernel/cmdline, or with GRUB, which reads /etc/default/grub.
# boot_kind says which: systemd-boot, pbt-grub (GRUB through proxmox-boot-tool) or grub.
boot_kind() {
    uuids=$(file /etc/kernel/proxmox-boot-uuids)
    if [ -s "$uuids" ] && [ -d "$(file /sys/firmware/efi)" ] && [ -f "$(file /etc/kernel/cmdline)" ] &&
        ! grep -qw grub "$uuids"; then
        printf 'systemd-boot'
    elif [ -s "$uuids" ]; then
        printf 'pbt-grub'
    else
        printf 'grub'
    fi
}

boot_loader() {
    case $(boot_kind) in
        systemd-boot) printf 'Add %s to /etc/kernel/cmdline, run proxmox-boot-tool refresh' "$1" ;;
        pbt-grub) printf 'Add %s to GRUB_CMDLINE_LINUX_DEFAULT in /etc/default/grub, run proxmox-boot-tool refresh' "$1" ;;
        *) printf 'Add %s to GRUB_CMDLINE_LINUX_DEFAULT in /etc/default/grub, run update-grub' "$1" ;;
    esac
}

# The list for lsm=: the modules running now, with Landlock first. capability is always on and isn't named.
# It's the running list and not the kernel's CONFIG_LSM, which on Proxmox's kernel 7.0 still names integrity,
# a module it no longer has: it runs ima and evm instead.
lsm_line() {
    printf 'lsm=landlock'
    printf '%s\n' "$1" | tr ',' '\n' | grep -vx -e capability -e landlock -e '' | while IFS= read -r name; do
        printf ',%s' "$name"
    done
}

mib_of() {
    sed -n "s/^$1: *\([0-9]*\) kB$/\1/p" "$(file /proc/meminfo)" 2>/dev/null | awk '{ print int($1 / 1024) }'
}

# --- QEMU ---

# apt's version table for pve-qemu-kvm, one "version priority" on each line, the newest first. apt is told
# to keep its cache in memory, so a stale cache isn't written anew.
qemu_versions() {
    apt-cache -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache= policy pve-qemu-kvm 2>/dev/null |
        awk '/Version table:/ { t = 1; next }
            t { sub(/^ *(\*\*\* )?/, ""); if (NF == 2 && $2 ~ /^-?[0-9]+$/) print $1, $2 }'
}

# A package's state as dpkg has it, such as "iF 1.0" for one that's half configured, or nothing.
package_state() {
    dpkg-query -W -f='${db:Status-Abbrev}${Version}\n' "$1" 2>/dev/null | head -n 1
}

# Whether that state is one dpkg left half done: unpacked, half installed or half configured, or waiting for
# triggers.
half_done() {
    case $1 in
        ?[UHFWt]*) return 0 ;;
    esac
    return 1
}

# What the QEMU Proxmox starts lacks of what setup-vm.sh writes: the devices, and once it has them all, what
# setup-vm.sh gives them. Proxmox starts every VM with this one, whatever is first in root's PATH. QEMU ends
# with 0 for -device NAME,help whatever the name, so only what it lists counts. It ends with 2, and prints
# why, when QEMU lists no devices or no properties for one, as when it doesn't start: then what it lacks
# isn't known.
qemu_lacks() {
    qemu=$(file /usr/bin/qemu-system-x86_64)
    devices=$("$qemu" -device help 2>/dev/null)
    ended=$?
    case $devices in
        *'name "'*) ;;
        *)
            printf '/usr/bin/qemu-system-x86_64 -device help ended with %s and listed no devices' "$ended"
            return 2 ;;
    esac
    lacks=''
    for name in $QEMU_DEVICES; do
        printf '%s\n' "$devices" | grep -qF "name \"$name\"" || lacks="${lacks:+$lacks, }$name"
    done
    if [ -z "$lacks" ]; then
        for name in $QEMU_DEVICES; do
            known=$("$qemu" -device "$name,help" 2>/dev/null | sed -n 's/^  *\([A-Za-z0-9_.-]*\)=.*/\1/p')
            if [ -z "$known" ] && printf '%s\n' "$QEMU_PROPERTIES" | tr ' ' '\n' | grep -q "^${name}[.]"; then
                printf '/usr/bin/qemu-system-x86_64 -device %s,help listed no properties' "$name"
                return 2
            fi
            for want in $QEMU_PROPERTIES; do
                [ "${want%%.*}" = "$name" ] || continue
                printf '%s\n' "$known" | grep -qxF "${want#*.}" || lacks="${lacks:+$lacks, }${want#*.}= on $name"
            done
        done
    fi
    printf '%s' "$lacks"
}

# What keeps the installed pve-qemu-kvm, of status and version, from Proxmox's, as apt sees it: hold; pin and
# its priority, when that's above Proxmox's newest and apt keeps it; repo and apt's candidate, when a pin above
# Proxmox's newest puts another build with GPU-PV in its place at apt upgrade; or nothing. Sets newest to
# Proxmox's newest, as "version priority".
qemu_kept() {
    versions=$(qemu_versions)
    candidate=$(apt-cache -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache= policy pve-qemu-kvm 2>/dev/null |
        sed -n 's/^ *Candidate: *//p' | head -n 1)
    newest=$(printf '%s\n' "$versions" | grep -v -e '+gpupv' -e '+virgl' | head -n 1)
    ours=$(printf '%s\n' "$versions" | awk -v v="$version" '$1 == v { print $2; exit }')
    theirs=$(printf '%s\n' "$versions" | awk -v v="$candidate" '$1 == v { print $2; exit }')
    kept=''
    if [ "${status%% *}" = hi ]; then
        kept=hold
    elif [ -z "$newest" ]; then
        return
    elif [ "$candidate" = "$version" ] && [ "${ours:-0}" -gt "${newest#* }" ]; then
        kept="pin $ours"
    elif [ "$candidate" != "$version" ] && [ "${theirs:-0}" -gt "${newest#* }" ]; then
        case $candidate in
            *+gpupv*) kept="repo $candidate" ;;
        esac
    fi
}

# --- Guesthouse ---

in_group() {
    awk -F: -v g="$2" -v u="$1" '$1 == g { n = split($4, m, ","); for (i = 1; i <= n; i++) if (m[i] == u) found = 1 }
        END { exit !found }' "$(file /etc/group)"
}

# --- Printing ---

# What --report leaves out beyond what's printed as USER: the homes and names of all ordinary users and the
# host's name, wherever they come up, such as in guesthouse-check's lines. Each is taken as it is, not as a
# pattern, and only where it stands alone, so a host called pve doesn't change pve-manager. A user called
# guesthouse keeps Guesthouse's own folders and programs.
private() {
    if [ -z "$report" ]; then
        cat
        return
    fi
    host=$(cat "$(file /etc/hostname)" 2>/dev/null)
    users=$(awk -F: '$3 >= 1000 && $3 < 65534 { printf "%s %s|", $1, $6 }' "$(file /etc/passwd)" 2>/dev/null)
    awk -v host="$host" -v users="$users" '
        function alone(s, word, to,    out, i, before, after) {
            out = ""
            while ((i = index(s, word)) > 0) {
                before = i > 1 ? substr(s, i - 1, 1) : " "
                after = substr(s, i + length(word), 1)
                if (before !~ /[A-Za-z0-9_.-]/ && after !~ /[A-Za-z0-9_-]/ && !(word == "guesthouse" && before == "/"))
                    out = out substr(s, 1, i - 1) to
                else
                    out = out substr(s, 1, i - 1 + length(word))
                s = substr(s, i + length(word))
            }
            return out s
        }
        function literal(s, word, to,    out, i) {
            out = ""
            while ((i = index(s, word)) > 0) {
                out = out substr(s, 1, i - 1) to
                s = substr(s, i + length(word))
            }
            return out s
        }
        BEGIN {
            count = split(users, line, "|")
            for (i = 1; i <= count; i++)
                if (split(line[i], f, " ") == 2) { n++; name[n] = f[1]; home[n] = f[2] }
        }
        {
            for (i = 1; i <= n; i++)
                if (home[i] != "" && home[i] != "/")
                    $0 = literal($0, home[i], "~")
            for (i = 1; i <= n; i++)
                $0 = alone($0, name[i], "USER")
            if (host != "")
                $0 = alone($0, host, "HOST")
            gsub(/\/run\/user\/[0-9]+/, "/run/user/UID")
            print
        }'
}

main() {
    [ $# -gt 0 ] || die "name what to do: setup, create, linux, windows-server, lxc, check, status, update, guard, host, qemu or vm."
    command=$1
    shift
    case $command in
        lxc) exec python3 -IB "$HERE/guesthouse-pve-lxc.py" "$@" ;;
        setup)
            . "$HERE/guesthouse-pve-host.sh" && . "$HERE/guesthouse-pve-check.sh" &&
                . "$HERE/guesthouse-pve-setup.sh" && setup "$@" ;;
        create) exec python3 -IB "$HERE/guesthouse-pve-create.py" "$@" ;;
        linux) exec python3 -IB "$HERE/guesthouse-pve-linux.py" "$@" ;;
        windows-server) exec python3 -IB "$HERE/guesthouse-pve-windows-server.py" "$@" ;;
        check) . "$HERE/guesthouse-pve-check.sh" && check "$@" ;;
        status) exec python3 -IB "$HERE/guesthouse-pve-status.py" "$(sources_of "$PROXMOX_REPO_PATTERN")" "$@" ;;
        update) exec python3 -IB "$HERE/guesthouse-pve-update.py" "$(sources_of "$PROXMOX_REPO_PATTERN")" "$@" ;;
        guard)
            [ $# -gt 0 ] || die "guard takes enable, disable or status."
            case $1 in
                enable | disable | status) act="--$1"; shift; exec "$HERE/guesthouse-pve-apt-hook.sh" "$act" "$@" ;;
                *) exec "$HERE/guesthouse-pve-apt-hook.sh" "$@" ;;
            esac ;;
        host) . "$HERE/guesthouse-pve-host.sh" && host "$@" ;;
        qemu)
            # shellcheck source=packaging/proxmox/guesthouse-pve-native.sh
            . "$HERE/guesthouse-pve-native.sh" &&
                . "$HERE/guesthouse-pve-host.sh" && . "$HERE/guesthouse-pve-qemu.sh" && qemu_command "$@" ;;
        vm) . "$HERE/guesthouse-pve-host.sh" && . "$HERE/guesthouse-pve-vm.sh" && vm "$@" ;;
        -h | --help | help) sed -n '2,/^set -u$/ { /^#/ s/^# \{0,1\}//p }' "$0" | sed "s|packaging/proxmox/guesthouse-pve.sh|$SELF|" ;;
        *) die "there's no $command. There are setup, create, linux, windows-server, lxc, check, status, update, guard, host, qemu and vm." ;;
    esac
}

main "$@"
