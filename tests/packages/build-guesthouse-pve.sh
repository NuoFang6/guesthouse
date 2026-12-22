#!/bin/bash
# Tests packaging/packages/build-guesthouse-pve.sh: its part in the container run here as it is, on a source
# made of this checkout's packaging/proxmox, with this system's dpkg-deb, and its part outside with a stand-in
# podman. Checks what goes in the package, its owners, modes, times and links, its control file and md5sums,
# that a second build gives the same file, and that the container has no network and the source read-only.
#
# Usage: tests/packages/build-guesthouse-pve.sh
set -u

HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
REPO=$(CDPATH='' cd -- "$HERE/../.." && pwd)
SCRIPT=$REPO/packaging/packages/build-guesthouse-pve.sh
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
failed=0
EPOCH=1765000000
DEB=guesthouse-pve_1.2.3-1_all.deb

fail() {
    printf 'FAILED: %s\n' "$*"
    failed=1
}

# A release's source as git archive gives it: packaging/proxmox and the licence, every file at one time.
SRC=$WORK/guesthouse-1.2.3-source
mkdir -p "$SRC/packaging"
cp -R "$REPO/packaging/proxmox" "$SRC/packaging/"
mkdir -p "$SRC/guest/linux/setup"
cp -R "$REPO/guest/linux/setup/guest" "$SRC/guest/linux/setup/"
cp "$REPO/LICENSE" "$SRC/"

inside() {
    SRC=$SRC STAGE=$1 OUT_DIR=$2 SOURCE_DATE_EPOCH=$EPOCH sh "$SCRIPT" --inside 1.2.3 >"$WORK/said" 2>&1
}

inside "$WORK/stage-a" "$WORK/a" || fail "the build stopped: $(cat "$WORK/said")"
deb=$WORK/a/$DEB
[ -f "$deb" ] || { fail "there's no $DEB: $(ls "$WORK/a" 2>&1)"; exit 1; }

# The control file.
[ "$(dpkg-deb -f "$deb" Package Version Architecture Depends)" = "$(printf 'Package: guesthouse-pve\nVersion: 1.2.3-1\nArchitecture: all\nDepends: pve-manager (>= 9.0~), qemu-server, curl, python3')" ] ||
    fail "the control file says: $(dpkg-deb -f "$deb" Package Version Architecture Depends)"
[ "$(dpkg-deb -f "$deb" Suggests)" = 7zip ] || fail "missing optional ISO reader."
size=$(dpkg-deb -f "$deb" Installed-Size)
[ "$size" -gt 50 ] && [ "$size" -lt 1000 ] || fail "Installed-Size is $size."
[ -z "$(dpkg-deb -f "$deb" Pre-Depends Recommends Conflicts Breaks)" ] || fail "it has more relations than it needs."
dpkg-deb -I "$deb" | grep -Eq ' (postinst|prerm|postrm|preinst|conffiles)$' && fail "it has maintainer scripts or conffiles."

# What's in it, whose, with which mode and time, and nothing else.
listing=$(dpkg-deb --fsys-tarfile "$deb" | tar -tvf - --full-time --utc)
when=$(date -u -d "@$EPOCH" '+%Y-%m-%d %H:%M:%S')
printf '%s\n' "$listing" | awk -v when="$when" '$2 != "root/root" || $4 " " $5 != when { bad = 1; print } END { exit bad }' >"$WORK/odd" ||
    fail "files that aren't root's or of the tag's time: $(cat "$WORK/odd")"
names=$(printf '%s\n' "$listing" | awk '{ print substr($1, 1, 10), $6, $7, $8 }' | sed 's/ *$//' | sort)
wanted=$(cat <<'EOF'
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-lxc.py
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-update-apply.py
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-status.py
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-update.py
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-linux.py
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-create.py
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-check.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-menu.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-vm-refresh.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-windows-server.py
-rw-r--r-- ./usr/share/guesthouse-pve/linux-guest.tar
-rw-r--r-- ./usr/share/doc/guesthouse-pve/copyright
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-host.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-native.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-qemu.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-setup.sh
-rw-r--r-- ./usr/share/guesthouse-pve/guesthouse-pve-vm.sh
-rwxr-xr-x ./usr/share/guesthouse-pve/guesthouse-pve-memfd.py
-rwxr-xr-x ./usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh
-rwxr-xr-x ./usr/share/guesthouse-pve/guesthouse-pve.sh
-rwxr-xr-x ./usr/share/guesthouse-pve/hookscript-snippet.sh
-rwxr-xr-x ./usr/share/guesthouse-pve/hookscript.sh
-rwxr-xr-x ./usr/share/guesthouse-pve/setup-vm.sh
drwxr-xr-x ./
drwxr-xr-x ./usr/
drwxr-xr-x ./usr/sbin/
drwxr-xr-x ./usr/share/
drwxr-xr-x ./usr/share/doc/
drwxr-xr-x ./usr/share/doc/guesthouse-pve/
drwxr-xr-x ./usr/share/guesthouse-pve/
lrwxrwxrwx ./usr/sbin/guesthouse-pve -> ../share/guesthouse-pve/guesthouse-pve.sh
EOF
)
[ "$names" = "$(printf '%s\n' "$wanted" | sed 's/ *$//' | sort)" ] || fail "the package has: $(printf '%s\n' "$names" | diff <(printf '%s\n' "$wanted" | sed 's/ *$//' | sort) - | grep '^[<>]')"

# Each script is the source's, the licence too, and the link leads to guesthouse-pve.sh, which runs through it.
dpkg-deb -x "$deb" "$WORK/x"
for script in "$SRC"/packaging/proxmox/*.{sh,py}; do
    name=${script##*/}
    case $name in build-pve-qemu-kvm.sh | guesthouse-pve-guest.sh | private-virgl.sh | setup.sh) continue ;; esac
    cmp -s "$script" "$WORK/x/usr/share/guesthouse-pve/$name" || fail "$name isn't the source's."
done
mkdir "$WORK/payload"
tar -xf "$WORK/x/usr/share/guesthouse-pve/linux-guest.tar" -C "$WORK/payload" || fail "invalid Linux payload"
cmp -s "$SRC/packaging/proxmox/guesthouse-pve-guest.sh" "$WORK/payload/guesthouse-pve-guest.sh" || fail "missing guest helper"
diff -r "$SRC/guest/linux/setup/guest" "$WORK/payload/setup" || fail "mismatched release scripts"
for helper in create linux windows-server; do
    name=guesthouse-pve-$helper.py
    cmp -s "$SRC/packaging/proxmox/$name" "$WORK/x/usr/share/guesthouse-pve/$name" || fail "wrong $name"
done
cmp -s "$SRC/LICENSE" "$WORK/x/usr/share/doc/guesthouse-pve/copyright" || fail "the copyright isn't the licence."
[ "$(readlink -f "$WORK/x/usr/sbin/guesthouse-pve")" = "$WORK/x/usr/share/guesthouse-pve/guesthouse-pve.sh" ] ||
    fail "/usr/sbin/guesthouse-pve leads to $(readlink -f "$WORK/x/usr/sbin/guesthouse-pve")"
# The public bootstrap detects setup and apply-capable update by these exact lines.
"$WORK/x/usr/sbin/guesthouse-pve" help >"$WORK/help"
grep -Eq '^[[:space:]]*(packaging/proxmox/guesthouse-pve[.]sh|guesthouse-pve) setup$' "$WORK/help" ||
    fail "the bootstrap cannot detect the packaged assistant."
grep -Eq '^[[:space:]]*(packaging/proxmox/guesthouse-pve[.]sh|guesthouse-pve) update($|[[:space:]]+\[)' "$WORK/help" ||
    fail "the bootstrap cannot detect the packaged update command."
"$WORK/x/usr/sbin/guesthouse-pve" status --help >"$WORK/help" && grep -q 'guesthouse-pve status' "$WORK/help" ||
    fail "the packaged status command does not show its help."
"$WORK/x/usr/sbin/guesthouse-pve" guard --help >"$WORK/help" && grep -q 'guesthouse-pve-apt-hook.sh' "$WORK/help" ||
    fail "the packaged guard command does not show its help."
for command in create linux windows-server; do
    "$WORK/x/usr/sbin/guesthouse-pve" "$command" --help >"$WORK/help" && grep -q "guesthouse-pve $command" "$WORK/help" ||
        fail "the packaged $command command does not show its help."
done
"$WORK/x/usr/sbin/guesthouse-pve" help 2>&1 | grep -q '^Usage: packaging/proxmox/guesthouse-pve.sh check' ||
    fail "guesthouse-pve help, through the link, says: $("$WORK/x/usr/sbin/guesthouse-pve" help 2>&1 | head -n 2)"
"$WORK/x/usr/sbin/guesthouse-pve" lxc --help >"$WORK/help" && grep -q 'guesthouse-pve lxc' "$WORK/help" ||
    fail "the packaged lxc command does not show its help."
dpkg-deb -e "$deb" "$WORK/control"
(cd "$WORK/x" && md5sum -c --quiet "$WORK/control/md5sums") || fail "md5sums doesn't match the files."
[ "$(wc -l <"$WORK/control/md5sums")" = "$(grep -c '^-' <<<"$wanted")" ] || fail "md5sums lacks a packaged file."

# Built again, somewhere else, with another umask and the source's files at another time, it's the same file.
touch "$SRC"/packaging/proxmox/*
(umask 077 && inside "$WORK/elsewhere/stage" "$WORK/b") || fail "the second build stopped: $(cat "$WORK/said")"
cmp -s "$deb" "$WORK/b/$DEB" || fail "a second build isn't the same file."

# Only a dispatcher that loads the native context check needs that file.
scripts=$SRC/packaging/proxmox
mv "$scripts/guesthouse-pve-native.sh" "$WORK/native"
inside "$WORK/no-native" "$WORK/incomplete-native" && fail "it packaged a missing native context check."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-native.sh' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
mv "$WORK/native" "$scripts/guesthouse-pve-native.sh"

mv "$scripts/guesthouse-pve-memfd.py" "$WORK/memfd"
inside "$WORK/no-memfd" "$WORK/incomplete-memfd" && fail "it packaged a missing memfd helper."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-memfd.py' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
mv "$WORK/memfd" "$scripts/guesthouse-pve-memfd.py"

# A script that has to be there and isn't stops it.
mv "$SRC/packaging/proxmox/hookscript.sh" "$WORK/hookscript.sh"
inside "$WORK/stage-c" "$WORK/c" && fail "it built without hookscript.sh."
grep -q 'the source has no packaging/proxmox/hookscript.sh' "$WORK/said" || fail "it stopped, but not for hookscript.sh: $(cat "$WORK/said")"
[ ! -e "$WORK/c/$DEB" ] || fail "it left a package without hookscript.sh."
mv "$WORK/hookscript.sh" "$SRC/packaging/proxmox/hookscript.sh"

# The workflow may use this builder on a previous release. Require the assistant only if that tag
# dispatches it; never issue a package advertising a setup action whose implementation is missing.
scripts=$SRC/packaging/proxmox
mv "$scripts/guesthouse-pve-menu.sh" "$WORK/menu"
inside "$WORK/no-menu" "$WORK/incomplete-menu" && fail "it packaged a missing guest menu."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-menu.sh' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
mv "$WORK/menu" "$scripts/guesthouse-pve-menu.sh"

mv "$scripts/guesthouse-pve-setup.sh" "$WORK/assistant"
inside "$WORK/no-assistant" "$WORK/incomplete" && fail "it packaged a missing setup implementation."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-setup.sh' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
cp "$scripts/guesthouse-pve.sh" "$WORK/dispatch"
sed -i '/guesthouse-pve-setup.sh/d' "$scripts/guesthouse-pve.sh"
inside "$WORK/previous" "$WORK/older" || fail "it couldn't build an older release: $(cat "$WORK/said")"
mv "$WORK/assistant" "$scripts/guesthouse-pve-setup.sh"
mv "$WORK/dispatch" "$scripts/guesthouse-pve.sh"

mv "$scripts/guesthouse-pve-lxc.py" "$WORK/lxc"
inside "$WORK/no-lxc" "$WORK/incomplete" && fail "it packaged a missing lxc implementation."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-lxc.py' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
cp "$scripts/guesthouse-pve.sh" "$WORK/dispatch"
sed -i '/guesthouse-pve-lxc.py/d' "$scripts/guesthouse-pve.sh"
inside "$WORK/pre-lxc" "$WORK/older" || fail "it couldn't build a release before lxc: $(cat "$WORK/said")"
[ -f "$WORK/pre-lxc/usr/share/guesthouse-pve/guesthouse-pve-update.py" ] || fail "the older release lost update."
mv "$WORK/lxc" "$scripts/guesthouse-pve-lxc.py"
mv "$WORK/dispatch" "$scripts/guesthouse-pve.sh"

mv "$scripts/guesthouse-pve-status.py" "$WORK/status"
inside "$WORK/no-status" "$WORK/incomplete" && fail "it packaged a missing status implementation."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-status.py' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
cp "$scripts/guesthouse-pve.sh" "$WORK/dispatch"
sed -i '/guesthouse-pve-status.py/d' "$scripts/guesthouse-pve.sh"
inside "$WORK/pre-status" "$WORK/older" || fail "it couldn't build a release before status: $(cat "$WORK/said")"
mv "$WORK/status" "$scripts/guesthouse-pve-status.py"
mv "$WORK/dispatch" "$scripts/guesthouse-pve.sh"

mv "$scripts/guesthouse-pve-apt-hook.sh" "$WORK/apt-hook"
inside "$WORK/no-apt-hook" "$WORK/incomplete" && fail "it packaged a missing APT hook implementation."
grep -q 'the source has no packaging/proxmox/guesthouse-pve-apt-hook.sh' "$WORK/said" || fail "wrong failure: $(cat "$WORK/said")"
cp "$scripts/guesthouse-pve.sh" "$WORK/dispatch"
sed -i '/guesthouse-pve-apt-hook.sh/d' "$scripts/guesthouse-pve.sh"
inside "$WORK/pre-apt-hook" "$WORK/older" || fail "it couldn't build a release before the APT hook: $(cat "$WORK/said")"
mv "$WORK/apt-hook" "$scripts/guesthouse-pve-apt-hook.sh"
mv "$WORK/dispatch" "$scripts/guesthouse-pve.sh"

# Outside: a stand-in podman records how it's run. The files' time comes from the source, as git archive has it.
mkdir -p "$WORK/bin"
cat >"$WORK/bin/podman" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >"$CALLS"
STUB
chmod +x "$WORK/bin/podman"
export CALLS=$WORK/calls
find "$SRC" -exec touch -h -d "@$EPOCH" {} +
tar -C "$WORK" -cJf "$WORK/guesthouse-1.2.3-source.tar.xz" guesthouse-1.2.3-source
outside() {
    : >"$CALLS"
    PATH=$WORK/bin:$PATH sh "$SCRIPT" --out "$WORK/out" "$@" >"$WORK/said" 2>&1
}
outside "$WORK/guesthouse-1.2.3-source.tar.xz" || fail "it stopped: $(cat "$WORK/said")"
run=$(cat "$CALLS")
case $run in *"--network none"*) ;; *) fail "the container has a network: $run" ;; esac
case $run in *"-e SOURCE_DATE_EPOCH=$EPOCH "*) ;; *) fail "the files' time isn't the source's: $run" ;; esac
case $run in *"guesthouse-1.2.3-source:/src:ro "*) ;; *) fail "the source isn't read-only: $run" ;; esac
case $run in *" $(sh "$REPO/packaging/images/image-of.sh" debian) sh /script/build-guesthouse-pve.sh --inside 1.2.3") ;;
    *) fail "it isn't the deb's image, by digest: $run" ;;
esac
SOURCE_DATE_EPOCH=1700000000 outside "$WORK/guesthouse-1.2.3-source.tar.xz"
grep -q -- '-e SOURCE_DATE_EPOCH=1700000000 ' "$CALLS" || fail "SOURCE_DATE_EPOCH isn't taken: $(cat "$CALLS")"

# A source from before the package gives none, and says so. A name that isn't a release's is refused.
rm "$SRC/packaging/proxmox/hookscript-snippet.sh"
tar -C "$WORK" -cJf "$WORK/guesthouse-1.2.3-source.tar.xz" guesthouse-1.2.3-source
outside "$WORK/guesthouse-1.2.3-source.tar.xz" || fail "a source from before the package stopped it: $(cat "$WORK/said")"
grep -q "from before guesthouse-pve" "$WORK/said" || fail "it doesn't say the source is from before it: $(cat "$WORK/said")"
[ ! -s "$CALLS" ] || fail "it ran a container for a source from before the package."
cp "$WORK/guesthouse-1.2.3-source.tar.xz" "$WORK/guesthouse-1.2-source.tar.xz"
outside "$WORK/guesthouse-1.2-source.tar.xz" && fail "it took a source whose version isn't three numbers."

[ "$failed" = 0 ] && echo "build-guesthouse-pve: all checks passed"
exit "$failed"
