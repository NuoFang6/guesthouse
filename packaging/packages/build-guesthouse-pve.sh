#!/bin/sh
# Builds guesthouse-pve, the deb of Guesthouse's scripts for Proxmox VE, from a release's source: the same
# guesthouse-VERSION-source.tar.xz the release has, whose hash install.sh names. So its scripts are the ones of
# packaging/proxmox at the release's tag, and go with that release's Guesthouse. It comes out unsigned, as
# Guesthouse's own packages do: publish-repo.sh signs the index it goes in.
#
# Usage: packaging/packages/build-guesthouse-pve.sh [--out FOLDER] SOURCE
#
# SOURCE is guesthouse-VERSION-source.tar.xz. The package, guesthouse-pve_VERSION-1_all.deb, ends up in FOLDER,
# build/packages if it isn't given. PACKAGE_RELEASE and PACKAGER are build-packages.sh's. A source from before
# the package, without packaging/proxmox/hookscript-snippet.sh, gives none, and it says so. It needs podman or
# docker and no root, and publishes nothing.
#
# What goes in: each script of packaging/proxmox in /usr/share/guesthouse-pve, executable when it starts with
# #!, except the QEMU build scripts and setup.sh, which aren't for the host; /usr/sbin/guesthouse-pve, a link to
# guesthouse-pve.sh there; and the licence. It's built in a container of the image Guesthouse's own deb is,
# with no network, and comes out the same file each time: every file's time is the newest of the source's
# packaging/proxmox, which is the tag's commit's, as git archive gives every file that, unless
# SOURCE_DATE_EPOCH says.
set -eu

PACKAGE_RELEASE=${PACKAGE_RELEASE:-1}
PACKAGER=${PACKAGER:-ruxn labs <packages@ruxn.com>}
HOMEPAGE=https://github.com/ruxnlabs/guesthouse
SHARE=/usr/share/guesthouse-pve
# What isn't for the host: the build of pve-qemu-kvm, which needs the whole repository, and the one line,
# which installs this package.
LEFT_OUT='build-pve-qemu-kvm.sh private-virgl.sh setup.sh'
# What has to be there.
NEEDED='guesthouse-pve.sh guesthouse-pve-host.sh guesthouse-pve-qemu.sh guesthouse-pve-vm.sh setup-vm.sh hookscript.sh hookscript-snippet.sh'
# Proxmox VE 9's, which has qm and runs the hookscript, and curl, which host and qemu read the suites with.
DEPENDS='pve-manager (>= 9.0~), qemu-server, curl'

REPO=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
OUT=$REPO/build/packages

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'build-guesthouse-pve: %s\n' "$*" >&2
    exit 1
}

# The rest runs in the container, as its root. SRC, STAGE and OUT_DIR are for the tests, which run it as it is.

hand_back() {
    [ -z "${OWNER:-}" ] || chown -R "$OWNER" "$OUT_DIR"
}

# What dpkg counts as the installed size: each file's KiB, rounded up, and 1 for each folder and link.
installed_size() {
    find "$1" -mindepth 1 -path "$1/DEBIAN" -prune -o -printf '%y %s\n' |
        awk '$1 == "f" { kib += int(($2 + 1023) / 1024); next } { kib += 1 } END { print kib }'
}

inside() {
    VERSION=$1
    SRC=${SRC:-/src}
    STAGE=${STAGE:-/work/stage}
    OUT_DIR=${OUT_DIR:-/out}
    trap hand_back EXIT
    [ -n "${SOURCE_DATE_EPOCH:-}" ] || die "SOURCE_DATE_EPOCH is the files' time, and isn't set."
    rm -rf "$STAGE"
    mkdir -p "$STAGE$SHARE" "$STAGE/usr/sbin" "$STAGE/usr/share/doc/guesthouse-pve" "$STAGE/DEBIAN"
    # Older release archives need only the Python helpers their dispatcher calls.
    python=
    for name in guesthouse-pve-update.py guesthouse-pve-lxc.py guesthouse-pve-status.py; do
        if grep -Fq "$name" "$SRC/packaging/proxmox/guesthouse-pve.sh"; then
            [ -f "$SRC/packaging/proxmox/$name" ] || die "the source has no packaging/proxmox/$name."
            install -m 0644 "$SRC/packaging/proxmox/$name" "$STAGE$SHARE/"
            python=', python3'
        fi
    done
    if [ -f "$STAGE$SHARE/guesthouse-pve-update.py" ] &&
        grep -Fq 'guesthouse-pve-update-apply.py' "$STAGE$SHARE/guesthouse-pve-update.py"; then
        [ -f "$SRC/packaging/proxmox/guesthouse-pve-update-apply.py" ] ||
            die "the source has no packaging/proxmox/guesthouse-pve-update-apply.py."
        install -m 0644 "$SRC/packaging/proxmox/guesthouse-pve-update-apply.py" "$STAGE$SHARE/"
        python=', python3'
    fi
    if grep -Fq 'guesthouse-pve-memfd.py' "$SRC/packaging/proxmox/hookscript.sh" 2>/dev/null; then
        [ -f "$SRC/packaging/proxmox/guesthouse-pve-memfd.py" ] ||
            die "the source has no packaging/proxmox/guesthouse-pve-memfd.py."
        install -m 0755 "$SRC/packaging/proxmox/guesthouse-pve-memfd.py" "$STAGE$SHARE/"
        python=', python3'
    fi
    DEPENDS="$DEPENDS$python"
    for script in "$SRC"/packaging/proxmox/*.sh; do
        name=${script##*/}
        [ "$name" != guesthouse-pve-guest.sh ] || continue  # Sent only inside linux-guest.tar.
        case " $LEFT_OUT " in *" $name "*) continue ;; esac
        mode=0644
        [ "$(head -c 2 "$script")" != '#!' ] || mode=0755
        cp "$script" "$STAGE$SHARE/$name"
        chmod "$mode" "$STAGE$SHARE/$name"
    done
    if grep -Fq 'guesthouse-pve-menu.sh' "$STAGE$SHARE/guesthouse-pve-setup.sh" 2>/dev/null; then
        NEEDED="$NEEDED guesthouse-pve-menu.sh"
        for part in create linux windows-server; do
            name=guesthouse-pve-$part.py
            [ -f "$SRC/packaging/proxmox/$name" ] || die "the source has no packaging/proxmox/$name."
            install -m 0644 "$SRC/packaging/proxmox/$name" "$STAGE$SHARE/"
        done
    fi
    if grep -Fq 'linux-guest.tar' "$STAGE$SHARE/guesthouse-pve-linux.py" 2>/dev/null; then
        [ -f "$SRC/guest/linux/setup/guest/amd/setup-amd.sh" ] || die "the source lacks Linux guest setup."
        # The guest receives the helper and its matching release scripts as one unit.
        tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
            --mode='u+rwX,go+rX,go-w' --transform='s,^guest/,setup/,' -cf "$STAGE$SHARE/linux-guest.tar" \
            -C "$SRC/packaging/proxmox" guesthouse-pve-guest.sh -C "$SRC/guest/linux/setup" guest/
        chmod 0644 "$STAGE$SHARE/linux-guest.tar"
    fi
    # This builder also packages earlier tags. Only a source that dispatches setup needs its part.
    if grep -Fq 'guesthouse-pve-setup.sh' "$STAGE$SHARE/guesthouse-pve.sh"; then
        NEEDED="$NEEDED guesthouse-pve-setup.sh"
    fi
    if grep -Fq 'guesthouse-pve-native.sh' "$STAGE$SHARE/guesthouse-pve.sh"; then
        NEEDED="$NEEDED guesthouse-pve-native.sh"
    fi
    if grep -Fq 'guesthouse-pve-check.sh' "$STAGE$SHARE/guesthouse-pve.sh"; then
        NEEDED="$NEEDED guesthouse-pve-check.sh"
    fi
    if grep -Fq 'guesthouse-pve-apt-hook.sh' "$STAGE$SHARE/guesthouse-pve.sh"; then
        NEEDED="$NEEDED guesthouse-pve-apt-hook.sh"
    fi
    if grep -Fq 'guesthouse-pve-vm-refresh.sh' "$STAGE$SHARE/guesthouse-pve-vm.sh" 2>/dev/null; then
        NEEDED="$NEEDED guesthouse-pve-vm-refresh.sh"
    fi
    for name in $NEEDED; do
        [ -f "$STAGE$SHARE/$name" ] || die "the source has no packaging/proxmox/$name."
    done
    ln -s "../share/guesthouse-pve/guesthouse-pve.sh" "$STAGE/usr/sbin/guesthouse-pve"
    cp "$SRC/LICENSE" "$STAGE/usr/share/doc/guesthouse-pve/copyright"
    chmod 0644 "$STAGE/usr/share/doc/guesthouse-pve/copyright"
    find "$STAGE" -type d -exec chmod 0755 {} +
    cat >"$STAGE/DEBIAN/control" <<EOF
Package: guesthouse-pve
Version: $VERSION-$PACKAGE_RELEASE
Architecture: all
Maintainer: $PACKAGER
Installed-Size: $(installed_size "$STAGE")
Depends: $DEPENDS
Section: admin
Priority: optional
Homepage: $HOMEPAGE
Description: Guesthouse's GPU for Windows VMs on Proxmox VE
 guesthouse-pve checks a Proxmox VE host for VMs with Guesthouse's GPU-PV,
 sets the host up, puts in the pve-qemu-kvm with the GPU-PV devices and makes
 such a VM, each after a yes. Its hookscript starts Guesthouse's daemon beside
 each VM. Its scripts are the ones of the Guesthouse release of its version.
EOF
    if [ -f "$STAGE$SHARE/guesthouse-pve-lxc.py" ]; then
        echo ' It can also share a render node with an unprivileged container.' >>"$STAGE/DEBIAN/control"
    fi
    if [ -f "$STAGE$SHARE/guesthouse-pve-windows-server.py" ]; then
        sed -i '/^Depends:/a Suggests: 7zip' "$STAGE/DEBIAN/control"
        sed -i 's/^Description:.*/Description: Guesthouse and shared GPU setup on Proxmox VE/' "$STAGE/DEBIAN/control"
        echo ' It prepares manual ISO installations and AMD native context for Linux VMs.' >>"$STAGE/DEBIAN/control"
    fi
    chmod 0644 "$STAGE/DEBIAN/control"
    (cd "$STAGE" && find . -path ./DEBIAN -prune -o -type f -print | LC_ALL=C sort | sed 's|^\./||' | xargs md5sum) \
        >"$STAGE/DEBIAN/md5sums"
    chmod 0644 "$STAGE/DEBIAN/md5sums"
    find "$STAGE" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
    mkdir -p "$OUT_DIR"
    dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$OUT_DIR/guesthouse-pve_${VERSION}-${PACKAGE_RELEASE}_all.deb" >/dev/null
    say "built guesthouse-pve_${VERSION}-${PACKAGE_RELEASE}_all.deb"
}

main() {
    while [ $# -gt 0 ]; do
        case $1 in
            --out) OUT=$2 && shift 2 ;;
            --inside)
                shift
                inside "$@"
                return
                ;;
            -*) die "there's no option $1." ;;
            *) break ;;
        esac
    done
    [ $# -eq 1 ] || die "name the source, guesthouse-VERSION-source.tar.xz."
    source=$1
    [ -f "$source" ] || die "there's no file called $source."
    version=${source##*/}
    version=${version#guesthouse-}
    version=${version%-source.tar.xz}
    printf '%s' "$version" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' ||
        die "$source isn't called guesthouse-VERSION-source.tar.xz with a version of three numbers."
    printf '%s' "$PACKAGE_RELEASE" | grep -Eqx '[0-9]+(\.[0-9]+)?' || die "PACKAGE_RELEASE is a number, or two with a dot."
    ENGINE=$(command -v podman || command -v docker) || die "this needs podman or docker."
    # Podman without root maps the container's root to the caller already, and Docker's is root here.
    case ${ENGINE##*/} in
        docker) OWNER=$(id -u):$(id -g) ;;
        *) OWNER= ;;
    esac
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    top=guesthouse-$version-source
    tar -xJf "$source" -C "$work" --no-same-owner "$top/packaging/proxmox" "$top/LICENSE" 2>"$work/tar.err" ||
        die "$source has no $top/packaging/proxmox or LICENSE: $(head -n 3 "$work/tar.err")"
    if [ ! -f "$work/$top/packaging/proxmox/hookscript-snippet.sh" ]; then
        say "$version's source is from before guesthouse-pve, with no packaging/proxmox/hookscript-snippet.sh, so there's no package of it."
        return 0
    fi
    if grep -Fq 'linux-guest.tar' "$work/$top/packaging/proxmox/guesthouse-pve-linux.py" 2>/dev/null; then
        tar -xJf "$source" -C "$work" --no-same-owner "$top/guest/linux/setup/guest" ||
            die "this release needs guest/linux/setup/guest."
    fi
    epoch=${SOURCE_DATE_EPOCH:-$(find "$work/$top/packaging/proxmox" -type f -printf '%T@\n' | sort -n | tail -n 1 | cut -d . -f 1)}
    mkdir -p "$OUT"
    OUT=$(CDPATH='' cd -- "$OUT" && pwd)
    "$ENGINE" run --rm --network none --security-opt label=disable -e "OWNER=$OWNER" -e "PACKAGER=$PACKAGER" \
        -e "PACKAGE_RELEASE=$PACKAGE_RELEASE" -e "SOURCE_DATE_EPOCH=$epoch" -v "$work/$top:/src:ro" \
        -v "$REPO/packaging/packages/build-guesthouse-pve.sh:/script/build-guesthouse-pve.sh:ro" -v "$OUT:/out" \
        "${DEB_IMAGE:-$(sh "$REPO/packaging/images/image-of.sh" debian)}" sh /script/build-guesthouse-pve.sh --inside "$version"
    say "the package is in $OUT"
}

{ main "$@"; }
