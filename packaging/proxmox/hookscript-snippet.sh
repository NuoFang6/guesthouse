#!/bin/sh
# Guesthouse's hookscript for a VM with its GPU, as setup-vm.sh from the package guesthouse-pve puts it in a
# snippets storage, as guesthouse-pve.sh. It runs the package's hookscript, so the VM always has the one apt
# installed. On a host without the package, as after a restore elsewhere, it says so and the VM doesn't start.
# A VM that ran while the package was taken out still has its daemon and memory files at post-stop: those go,
# by the names hookscript.sh gives them, and the sockets in the user's run folder stay until the next start.
hook=/usr/share/guesthouse-pve/hookscript.sh
[ ! -x "$hook" ] || exec "$hook" "$@"
vmid=${1:-}
case $vmid in '' | *[!0-9]*) exit 0 ;; esac
say() {
    echo "guesthouse hookscript, VM $vmid, ${2:-}: there's no $hook, so the package guesthouse-pve isn't installed here$1" >&2
}
case ${2:-} in
    pre-start)
        say ", and nothing starts the GPU's daemon. Install it as docs/proxmox.md says, or take args and hookscript out of the VM's config to start it without the GPU." pre-start
        exit 1 ;;
    post-stop)
        systemctl stop "guesthouse-daemon-$vmid" 2>/dev/null
        systemctl reset-failed "guesthouse-daemon-$vmid" 2>/dev/null
        rm -f "/dev/shm/gpupv-ram.$vmid" "/dev/shm/gpupv-window.$vmid" "/run/guesthouse-pve/$vmid/ram" "/run/guesthouse-pve/$vmid/window"
        rmdir "/run/guesthouse-pve/$vmid" 2>/dev/null || true
        say ". Its daemon's unit, guesthouse-daemon-$vmid, is stopped, and its memory files in /dev/shm are gone. The sockets in the user's run folder stay until the next start." post-stop ;;
esac
exit 0
