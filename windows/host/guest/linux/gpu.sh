#!/bin/sh
# Runs at every start of a Linux guest on a Windows host. It makes sure the network card asks for an
# address, puts the host's GPU files from the files disk at /usr/lib/wsl, where WSL has them, loads
# dxgkrnl, the guest's half of GPU-PV, building it first if this kernel has none (and ghkms, the
# desktop's display, on a machine made with one), and says on the serial port what came of each.
set -u
here=$(dirname "$0")
say() {
    printf 'guesthouse: %s\n' "$*" > /dev/ttyS0
}
say_each() {
    while IFS= read -r line; do say "$1: $line"; done
}

# Hyper-V has its network card, its sockets and GPU-PV on its bus. Guesthouse's own VMM can have the bus
# too, with the clock and the sockets on it, but its network card is virtio's and it has no GPU-PV. Its name
# in the firmware's tables tells the two apart.
if [ -d /sys/bus/vmbus ] && ! grep -qsx Guesthouse /sys/class/dmi/id/sys_vendor; then on_hyper_v=yes; else on_hyper_v=no; fi

# The listener for the host's request to shut down is a service of its own, so it outlives this
# script. A guest installed before it existed has none, and this script comes from the files disk at
# every start, so it puts the listener in place and starts it here, before anything slow. A guest
# that has it gets its files refreshed, and the service is started only if it isn't running.
for file in shutdown.sh guesthouse-shutdown.service; do
    if [ -f "$here/$file" ] && ! cmp -s "$here/$file" "/usr/lib/guesthouse/$file"; then
        mkdir -p /usr/lib/guesthouse
        cp "$here/$file" "/usr/lib/guesthouse/$file"
    fi
done
if [ -f /usr/lib/guesthouse/guesthouse-shutdown.service ]; then
    systemctl enable /usr/lib/guesthouse/guesthouse-shutdown.service 2>&1 | say_each shutdown
    systemctl is-active -q guesthouse-shutdown.service || systemctl start guesthouse-shutdown.service 2>&1 | say_each shutdown
fi

files=/run/guesthouse/files
mkdir -p "$files"
# FAT keeps no modes, so every file shows as readable and runnable, and none as writable.
if ! mountpoint -q "$files"; then
    mount -o ro,uid=0,gid=0,fmask=0222,dmask=0222 LABEL=CIDATA "$files" || say "files disk: not found"
fi

# The disk of a machine that is a copy has the original's SSH host keys and machine id. The host
# gives it a number for that, by which it makes its own, once (new-identity.sh), and restarts, as the
# machine id is read at boot. It's before the network is waited for, which goes by that id too.
if [ -f "$files/guesthouse/copy" ] && [ -f "$here/new-identity.sh" ]; then
    log=/run/guesthouse/identity.log
    if [ "$(sh "$here/new-identity.sh" "$files/guesthouse/copy" 2> "$log")" = renewed ]; then
        say "identity: this copy has new SSH host keys and a new machine id, and restarts"
        systemctl reboot
        exit 0
    fi
    say_each identity < "$log"
fi

# Copy and paste with the host's viewer, on a machine with a desktop whose VMM has a port for it. The
# files disk's own files are put in place at each start, so an older guest gets them too, and before
# anyone signs in, as the display manager waits for this script.
if [ -f /etc/guesthouse/desktop ] && [ -f "$here/clipboard.py" ] &&
    [ -e /dev/virtio-ports/com.ruxn.guesthouse.clipboard ]; then
    wants=/etc/systemd/user/graphical-session.target.wants
    mkdir -p /usr/lib/guesthouse "$wants"
    # Without the files disk this script is the copy beside the helper.
    if { [ "$here" = /usr/lib/guesthouse ] ||
        install -m 644 "$here/clipboard.py" /usr/lib/guesthouse/clipboard.py; } &&
        install -m 644 "$here/guesthouse-clipboard.service" /etc/systemd/user/ &&
        install -m 644 "$here/70-guesthouse-clipboard.rules" /etc/udev/rules.d/ &&
        ln -sf ../guesthouse-clipboard.service "$wants/guesthouse-clipboard.service"; then
        udevadm control --reload 2>&1 | say_each clipboard
        udevadm trigger --subsystem-match=virtio-ports 2>&1 | say_each clipboard
        say "clipboard: its helper starts with the desktop"
    else
        say "clipboard: its helper isn't in place"
    fi
fi

# The serial port is the host's window on this guest, and dxgkrnl logs each driver request the host
# refuses as a kernel error, a handful per nvidia-smi, which is normal over GPU-PV. Only the kernel's
# critical messages and worse go to the console now. The rest are still in dmesg and the journal,
# and this script writes to the port itself, so its lines are unaffected.
printf 'kernel.printk = 3 4 1 3\n' > /etc/sysctl.d/90-guesthouse-console.conf
sysctl -q -p /etc/sysctl.d/90-guesthouse-console.conf

# The machine's network card, by its driver, so it asks for an address whatever its MAC, which the
# installer's own settings may be tied to. Fedora's NetworkManager asks on every card as it is.
netplan=/etc/netplan/90-guesthouse.yaml
if command -v netplan > /dev/null && [ ! -f "$netplan" ]; then
    if [ "$on_hyper_v" = yes ]; then driver=hv_netvsc; else driver=virtio_net; fi
    printf 'network:\n  version: 2\n  ethernets:\n    guesthouse:\n      match:\n        driver: %s\n      dhcp4: true\n' "$driver" > "$netplan"
    chmod 600 "$netplan"
    netplan apply 2>&1 | say_each netplan
fi
# SSH over a Hyper-V socket, so the host reaches this guest's sshd with no network: a socket unit on
# vsock port 22 that hands each connection to sshd on the loopback. install.sh puts the units in
# a new guest, and this puts them in one installed before they existed, or updates them, as the
# files disk holds the host's own copies and the host writes them afresh at every start. It's before the
# wait for an address, which a machine with its network off never gets.
units=/etc/systemd/system
changed=no
for unit in guesthouse-ssh.socket guesthouse-ssh.service; do
    if [ -f "$files/guesthouse/$unit" ] && ! cmp -s "$files/guesthouse/$unit" "$units/$unit"; then
        install -m 644 "$files/guesthouse/$unit" "$units/$unit" && changed=yes
    fi
done
if [ "$on_hyper_v" = no ]; then
    # Virtio's module may have the sockets by then, and systemd would say at each start that hv_sock failed.
    rm -f /etc/modules-load.d/guesthouse-hv_sock.conf
elif [ -f "$files/guesthouse/guesthouse-hv_sock.conf" ] &&
    ! cmp -s "$files/guesthouse/guesthouse-hv_sock.conf" /etc/modules-load.d/guesthouse-hv_sock.conf; then
    install -m 644 "$files/guesthouse/guesthouse-hv_sock.conf" /etc/modules-load.d/guesthouse-hv_sock.conf
fi
# The host's calls to this guest, for SSH, and this guest's to the host, for its shared folders, are both on
# hv_sock. Only one module can have a guest's sockets, and on Guesthouse's own VMM virtio's often has them
# first, though that VMM has no such device. It goes, then.
if [ -d /sys/bus/vmbus ] && [ ! -d /sys/module/hv_sock ]; then
    if [ "$on_hyper_v" = no ] && [ -d /sys/module/vmw_vsock_virtio_transport ]; then
        modprobe -r vmw_vsock_virtio_transport 2>&1 | say_each sockets
    fi
    modprobe hv_sock 2>&1 | say_each sockets
fi
if [ -d /sys/bus/vmbus ] && [ -f "$units/guesthouse-ssh.socket" ]; then
    if [ "$changed" = yes ]; then
        systemctl daemon-reload
    fi
    if ! systemctl is-enabled --quiet guesthouse-ssh.socket 2> /dev/null; then
        systemctl enable guesthouse-ssh.socket 2>&1 | say_each ssh
    fi
    systemctl start guesthouse-ssh.socket 2>&1 | say_each ssh
    if systemctl is-active --quiet guesthouse-ssh.socket; then
        say "ssh: listening on vsock port 22"
    else
        say "ssh: the socket isn't listening, so the host's SSH port reaches nothing"
    fi
fi

# DHCP may still be answering, so the address gets a minute before anything needs the network.
waited=0
while [ "$waited" -lt 60 ] && [ -z "$(ip -4 -o address show scope global)" ]; do
    sleep 2
    waited=$((waited + 2))
done
ip -o link show | say_each link
ip -o address show | say_each address
networkctl --no-legend list 2>&1 | say_each networkctl
journalctl -b -u systemd-networkd --no-pager -n 15 2>&1 | say_each networkd
resolvectl dns 2>&1 | say_each dns

mkdir -p /usr/lib/wsl
if [ -d "$files/wsl" ] && ! mountpoint -q /usr/lib/wsl; then
    mount --bind "$files/wsl" /usr/lib/wsl
fi
echo /usr/lib/wsl/lib > /etc/ld.so.conf.d/ld.wsl.conf
ldconfig 2> /dev/null
# WSL puts these on everyone's PATH, nvidia-smi among them, and so does this. The single quotes
# keep $PATH for the login shell to expand.
# shellcheck disable=SC2016
printf 'PATH="$PATH:/usr/lib/wsl/lib"\n' > /etc/profile.d/guesthouse-wsl.sh

# Who may sign in by SSH with a password: the loopback, where the host's relay arrives, this PC, by
# the addresses the host wrote, and a bridged guest's own networks (ssh-from.sh). Keys are taken from
# anywhere. Settings sshd
# won't read are put back as they were, and sshd reads them again when they change.
ssh_from=/etc/ssh/sshd_config.d/10-guesthouse-from.conf
if [ -f "$here/ssh-from.sh" ] && [ -d /etc/ssh/sshd_config.d ]; then
    gateways=$(ip -4 route show default | awk '{ print $3 }')
    networks=$(ip -4 route show scope link | awk '$1 ~ /\// { print $1 }')
    if sh "$here/ssh-from.sh" "$files/guesthouse/hosts.txt" "$gateways" "$networks" > "$ssh_from.new" &&
        ! cmp -s "$ssh_from.new" "$ssh_from"; then
        if [ -f "$ssh_from" ]; then cp "$ssh_from" "$ssh_from.old"; fi
        mv "$ssh_from.new" "$ssh_from"
        if said=$(sshd -t 2>&1); then
            # sshd is ssh.service on Ubuntu, sshd.service on Fedora.
            for unit in ssh.service sshd.service; do
                if systemctl cat "$unit" > /dev/null 2>&1; then
                    systemctl try-reload-or-restart "$unit" 2>&1 | say_each ssh
                fi
            done
        else
            printf '%s\n' "$said" | say_each ssh
            if [ -f "$ssh_from.old" ]; then mv "$ssh_from.old" "$ssh_from"; else rm -f "$ssh_from"; fi
        fi
    fi
    rm -f "$ssh_from.new" "$ssh_from.old"
    if [ -f "$ssh_from" ]; then
        say "ssh: passwords only from $(sed -n 's/^Match Address [*],!//p' "$ssh_from" | sed 's/,!/, /g')"
    fi
fi

# Without GPU-PV dxgkrnl never loads, so building it would only fetch its compiler and its
# source again at every start.
if [ "$on_hyper_v" = no ]; then
    say "dxgkrnl: not built, as this machine isn't on Hyper-V"
elif ! modprobe dxgkrnl 2> /dev/null; then
    say "dxgkrnl: building it for $(uname -r)"
    log=/var/log/guesthouse-dxgkrnl.log
    if sh "$here/dxgkrnl/build.sh" > "$log" 2>&1 && modprobe dxgkrnl; then
        say "dxgkrnl: built"
    else
        say "dxgkrnl: the build failed, and its log's end follows"
        tail -n 30 "$log" | say_each build
    fi
fi

# A machine made with a desktop draws it on ghkms, built for each kernel like dxgkrnl, and after
# it, which brings the compiler. The display manager and the presenter wait for this script.
if [ "$on_hyper_v" = yes ] && [ -f /etc/guesthouse/desktop ] && ! modprobe ghkms 2> /dev/null; then
    say "ghkms: building it for $(uname -r)"
    log=/var/log/guesthouse-ghkms.log
    if sh "$here/ghkms/build.sh" > "$log" 2>&1 && modprobe ghkms; then
        say "ghkms: built"
    else
        say "ghkms: the build failed, and its log's end follows"
        tail -n 30 "$log" | say_each build
    fi
fi

# The disk can be made larger while the machine is stopped, so the root partition, the last on it,
# takes whatever room it has at every start. growpart says NOCHANGE and fails when there's none.
root=$(findmnt -no SOURCE /)
root_name=${root##*/}
parent=$(lsblk -no PKNAME "$root" 2> /dev/null | head -n 1)
number=$(cat "/sys/class/block/$root_name/partition" 2> /dev/null)
if [ -n "$parent" ] && [ -n "$number" ] && command -v growpart > /dev/null; then
    if grown=$(growpart "/dev/$parent" "$number" 2>&1); then
        say "disk: $grown"
        resize2fs "$root" 2>&1 | say_each disk
    fi
fi

# The host's shared folders, when it gives any, by 9p over a Hyper-V socket to the host's Plan 9
# server, with the options hcsshim's Linux guests mount theirs with (internal/guest/storage/plan9).
# The host writes the file naming them at each boot, a line each, "NAME PORT rw" or "NAME PORT ro",
# and each is mounted at /mnt/NAME: /mnt/shared, then /mnt/shared2 and on. The file is taken away
# when the machine has no share, and a folder of these the file doesn't name is unmounted.
wanted=" "
if [ -f "$files/guesthouse/share" ]; then
    while read -r share_name share_port share_mode; do
        case "$share_name" in shared | shared[0-9]*) ;; *) continue ;; esac
        case "$share_port" in '' | *[!0-9]*) continue ;; esac
        share=/mnt/$share_name
        wanted="$wanted$share "
        mkdir -p "$share"
        if ! mountpoint -q "$share"; then
            # The socket's descriptor is handed to mount, which keeps the connection once it has it.
            python3 - "$share_name" "$share_port" "$share_mode" "$share" << 'EOF' 2>&1 | say_each share
import socket, subprocess, sys
name, port, mode, target = sys.argv[1:5]
packet = 65536
connection = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
connection.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, packet)
connection.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, packet)
connection.connect((socket.VMADDR_CID_HOST, int(port)))
fd = connection.fileno()
options = f"trans=fd,rfdno={fd},wfdno={fd},msize={packet}"
if mode == "ro":
    options += ",ro,noload"
options += f",aname={name}"
sys.exit(subprocess.run(["mount", "-t", "9p", "-o", options, target, target], pass_fds=[fd]).returncode)
EOF
        fi
        if mountpoint -q "$share"; then say "share: at $share"; else say "share: not mounted at $share"; fi
    done < "$files/guesthouse/share"
fi
for share in /mnt/shared /mnt/shared[0-9]*; do
    case "$wanted" in *" $share "*) continue ;; esac
    if mountpoint -q "$share"; then umount "$share"; fi
done

if [ -e /dev/dxg ]; then say "dxg: present"; else say "dxg: missing"; fi
for driver in /usr/lib/wsl/drivers/*; do
    [ -d "$driver" ] && say "host driver: ${driver##*/}"
done
if [ "$on_hyper_v" = yes ] && [ -x /usr/lib/wsl/lib/nvidia-smi ]; then
    /usr/lib/wsl/lib/nvidia-smi -L 2>&1 | say_each nvidia-smi
fi
say "report done"
