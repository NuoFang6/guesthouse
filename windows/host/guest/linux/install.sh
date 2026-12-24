#!/bin/sh
# Run by Ubuntu's or Fedora's installer once it has installed: puts Guesthouse's files in the new system,
# makes its administrator, and turns on the service that gives it the host's GPU at every start, and the one that shuts it
# down when the host asks.
# Usage: install.sh FILES_DISK TARGET
set -eu
files=$1
target=$2

mkdir -p "$target/usr/lib/guesthouse"
cp -r "$files/guesthouse/." "$target/usr/lib/guesthouse/"
rm -f "$target/usr/lib/guesthouse/account"

# The account file holds "user password". The guest has the files disk read-only, so the host
# takes the file off it, with user-data, before the installed system first starts. The password is
# then kept nowhere but the guest's own shadow file and the host's account file beside the disk.
read -r user password < "$files/guesthouse/account"
# The administrators' group is sudo on Ubuntu, wheel on Fedora.
admins=sudo
chroot "$target" getent group sudo > /dev/null || admins=wheel
chroot "$target" useradd --create-home --shell /bin/bash --groups "adm,$admins" "$user"
printf '%s:%s\n' "$user" "$password" | chroot "$target" chpasswd

# The files disk is FAT, which keeps no modes: everything comes off it executable, which systemd
# warns about for units.
find "$target/usr/lib/guesthouse" -type f ! -name '*.sh' ! -name guesthouse-presenter -exec chmod 0644 {} +
chroot "$target" systemctl enable /usr/lib/guesthouse/guesthouse-gpu.service
chroot "$target" systemctl enable /usr/lib/guesthouse/guesthouse-shutdown.service

# SSH over a Hyper-V socket, for the host to reach this guest with no network. The units go where
# systemd looks for them, as the socket finds its service by name, and gpu.sh puts them there again
# at every start, so a guest installed before them has them too.
cp "$files/guesthouse/guesthouse-ssh.socket" "$files/guesthouse/guesthouse-ssh.service" \
    "$target/etc/systemd/system/"
chmod 0644 "$target/etc/systemd/system/guesthouse-ssh.socket" "$target/etc/systemd/system/guesthouse-ssh.service"
# On Guesthouse's own VMM another module may have the sockets already, and hv_sock then fails at each start.
if ! grep -qsx Guesthouse /sys/class/dmi/id/sys_vendor; then
    cp "$files/guesthouse/guesthouse-hv_sock.conf" "$target/etc/modules-load.d/"
    chmod 0644 "$target/etc/modules-load.d/guesthouse-hv_sock.conf"
fi
chroot "$target" systemctl enable guesthouse-ssh.socket

# A machine made with a desktop says which in its files disk's guesthouse\desktop. Ubuntu's gets it
# here, from the installer; Fedora's kickstart runs desktop.sh inside the new system after this.
if [ -f "$files/guesthouse/desktop" ] && [ ! -f "$target/etc/fedora-release" ]; then
    sh "$files/guesthouse/desktop.sh" "$(cat "$files/guesthouse/desktop")" "$files/guesthouse/desktop-files" "$target" "$user"
fi
[ -f "$target/etc/fedora-release" ] || rm -rf "$target/usr/lib/guesthouse/desktop-files"
