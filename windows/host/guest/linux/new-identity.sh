#!/bin/sh
# Gives the guest of a copy of a machine SSH host keys and a machine id of its own, as its disk has
# the original's. Two guests with one machine id also ask for the same address by DHCP. gpu.sh runs
# this at every start, with the file in which the host wrote the copy's number. It prints "renewed" if
# it made them, and the guest has to restart then. It prints nothing if it had them already.
#
# The number is kept on the guest's own disk once all is made. So a try that was cut off is made again,
# and so are the keys of a copy that went back to a snapshot from before, or was copied once more.
#
# The host name stays. Guesthouse gives each Linux guest the same one.
set -eu
# Each of these can be set by a test, which has no guest.
root=${GUESTHOUSE_GUEST_ROOT:-}
uuid_source=${GUESTHOUSE_UUID_SOURCE:-/proc/sys/kernel/random/uuid}
kept=$root/var/lib/guesthouse/copy

number=$(tr -d '\r\n' < "$1")
case "$number" in '' | *[!0-9a-f]*) exit 0 ;; esac
if [ -f "$kept" ] && [ "$(cat "$kept")" = "$number" ]; then
    exit 0
fi

# Made beside the old ones and then moved in, so a guest cut off here still has a whole set. A guest
# without sshd has none to make.
if [ -d "$root/etc/ssh" ] && command -v ssh-keygen > /dev/null; then
    made=$(mktemp -d "$root/etc/ssh/.guesthouse-keys.XXXXXX")
    mkdir -p "$made/etc/ssh"
    ssh-keygen -A -f "$made" > /dev/null
    # Only kinds of keys that aren't made again go first. The rest are replaced in one move each.
    for old in "$root"/etc/ssh/ssh_host_*_key "$root"/etc/ssh/ssh_host_*_key.pub; do
        if [ -e "$old" ] && [ ! -e "$made/etc/ssh/${old##*/}" ]; then
            rm -f "$old"
        fi
    done
    mv -f "$made"/etc/ssh/ssh_host_* "$root/etc/ssh/"
    rm -rf "$made"
fi

# A whole id, and not an empty file, with which the next boot would be a first boot to systemd.
tr -d '-' < "$uuid_source" > "$root/etc/machine-id.new"
chmod 444 "$root/etc/machine-id.new"
mv -f "$root/etc/machine-id.new" "$root/etc/machine-id"
# D-Bus keeps its own where that isn't a link to systemd's, as on older systems.
dbus=$root/var/lib/dbus/machine-id
if [ -f "$dbus" ] && [ ! -L "$dbus" ]; then
    ln -sf /etc/machine-id "$dbus"
fi
# dhcpcd, as on Debian, has a number of its own that it asks for an address by, and a secret that it
# makes IPv6 addresses with. It makes itself both at its next start.
rm -f "$root/var/lib/dhcpcd/duid" "$root/var/lib/dhcpcd/secret"
# Fedora's SELinux wants each file labelled by where it is.
if [ -z "$root" ] && command -v restorecon > /dev/null; then
    restorecon -R /etc/ssh /etc/machine-id || true
fi

mkdir -p "${kept%/*}"
printf '%s\n' "$number" > "$kept.new"
sync
mv -f "$kept.new" "$kept"
sync
echo renewed
