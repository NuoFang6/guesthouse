#!/bin/sh
# The drive setup's manifest (windows/host/guest/linux/drive/drive-manifest.sh): what it records as
# a setup adds, changes and enables, and that drive-remove.sh then leaves a made-up system exactly as
# it was. Everything happens under a folder of its own (GH_ROOT), and the system's commands are only
# printed (GH_DRY=1). Run with sh (dash) and bash.
set -eu
drive=$(cd "$(dirname "$0")/../../windows/host/guest/linux/drive" && pwd)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export GH_ROOT=$root GH_DRY=1
failed=0
check() { # WHAT EXPECTED GOT
    if [ "$2" != "$3" ]; then
        printf 'FAIL %s\n--- expected\n%s\n--- got\n%s\n' "$1" "$2" "$3"
        failed=1
    else
        echo "ok $1"
    fi
}
listing() { (cd "$root" && find . -path ./var/lib/guesthouse -prune -o -print | LC_ALL=C sort | while read -r p; do
    if [ -f "$p" ]; then echo "$p $(cat "$p")"; else echo "$p"; fi
done); }

# A made-up system: a file the setup changes, a folder it moves aside, a file it doesn't touch.
mkdir -p "$root/etc/apt/sources.list.d" "$root/usr/lib/wsl/lib" "$root/home/user"
echo "Types: deb" > "$root/etc/apt/sources.list.d/ubuntu.sources"
echo "the user's own" > "$root/usr/lib/wsl/lib/theirs.so"
echo "notes" > "$root/home/user/notes.txt"
before=$(listing)

# shellcheck source=../../windows/host/guest/linux/drive/drive-manifest.sh
. "$drive/drive-manifest.sh"
gh_file /etc/apt/sources.list.d/ubuntu.sources
echo "Types: deb deb-src" > "$root/etc/apt/sources.list.d/ubuntu.sources"
gh_file /etc/apt/sources.list.d/ubuntu.sources # again: its first copy stays
echo "Types: deb deb-src again" > "$root/etc/apt/sources.list.d/ubuntu.sources"
gh_file /usr/local/lib/guesthouse/guest-mode.sh
echo "#!/bin/sh" > "$root/usr/local/lib/guesthouse/guest-mode.sh"
gh_tree /opt/ghkms-mesa
echo "mesa" > "$root/opt/ghkms-mesa/libgallium.so"
gh_tree /usr/lib/wsl
echo "host's" > "$root/usr/lib/wsl/libdxcore.so"
gh_unit guesthouse-guest-mode.service > /dev/null
module=dxgkrnl/1.4ee82e228f38
check "a new module is added to DKMS" "run: dkms add $module" "$(gh_dkms "$module")"
# DKMS keeps a link to the source of each module that it has.
mkdir -p "$root/var/lib/dkms/$module/source"
check "a second setup doesn't add it again" "" "$(gh_dkms "$module")"
rm -r "$root/var/lib/dkms"
check "one that DKMS doesn't take isn't recorded" "refused" "$(
    gh_run() { return 3; }
    gh_dkms ghkms/1.1 && echo taken || echo refused
)"
gh_package dkms
gh_rebuild ldconfig
check "a path with a space is refused" "refused" "$(gh_file '/etc/a b' 2> /dev/null && echo taken || echo refused)"
check "a system folder is never removed" "refused" "$(gh_remove_tree /usr 2> /dev/null && echo removed || echo refused)"

check "the manifest" "# guesthouse drive manifest 1
change /etc/apt/sources.list.d/ubuntu.sources
dir /usr/local
dir /usr/local/lib
dir /usr/local/lib/guesthouse
add /usr/local/lib/guesthouse/guest-mode.sh
dir /opt
tree /opt/ghkms-mesa
aside /usr/lib/wsl
unit guesthouse-guest-mode.service
dkms dxgkrnl/1.4ee82e228f38
package dkms
rebuild ldconfig" "$(cat "$root/var/lib/guesthouse/manifest")"
check "the changed file's copy is the original" "Types: deb" \
    "$(cat "$root/var/lib/guesthouse/backup/etc/apt/sources.list.d/ubuntu.sources")"

said=$(sh "$drive/drive-remove.sh")
check "the system is as it was" "$before" "$(listing | grep -v -e '^\./var$' -e '^\./var/lib$')"
check "nothing of the setup is left" "" "$(cd "$root" && find opt usr/local var -type f 2> /dev/null)"
check "the module is removed, then the unit disabled, last first" "run: dkms remove dxgkrnl/1.4ee82e228f38 --all
run: systemctl disable guesthouse-guest-mode.service" "$(echo "$said" | grep -e 'disable ' -e 'dkms remove')"
check "the manifest is gone" "gone" "$([ -e "$root/var/lib/guesthouse" ] && echo kept || echo gone)"
check "a second removal finds nothing to undo" "manifest: nothing to undo" \
    "$(sh "$drive/drive-remove.sh" | grep -o 'manifest: nothing to undo')"
exit "$failed"
