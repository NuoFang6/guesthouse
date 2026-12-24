#!/bin/sh
# The record of what Guesthouse's setup did to a system started from a drive (drive-setup.sh), and
# its exact undo (drive-remove.sh): sourced by both. Every file it adds, every file it changes (with
# a copy as it was), every folder tree it puts in, every unit it enables, every DKMS module and every
# package it installs goes on a line of the manifest, as it's done:
#
#   # guesthouse drive manifest 1
#   add PATH          a file that wasn't there; undone by removing it
#   change PATH       a file that was; its copy is BACKUPS/PATH; undone by putting the copy back
#   tree PATH         a folder tree that wasn't there; undone by removing it all
#   aside PATH        a folder tree that was, moved to BACKUPS/PATH; undone by moving it back
#   unit NAME         a systemd unit enabled; undone by disabling it
#   dkms NAME/VERSION a DKMS module added; undone by removing it from every kernel
#   package NAME      a package the setup installed; undone by marking it as installed for others
#   dir PATH          a folder made for one of those; undone by removing it if it's empty
#   rebuild WHAT      initramfs or ldconfig, run again after the undo
#
# Paths are whole and have no spaces. The undo goes from the last line to the first. GH_ROOT puts
# every path under a folder, and GH_DRY=1 prints the system's commands instead of running them, for
# the tests (tests/windows/drive-manifest.sh).

GH_ROOT=${GH_ROOT:-}
GH_STATE=${GH_STATE:-$GH_ROOT/var/lib/guesthouse}
GH_MANIFEST=$GH_STATE/manifest
GH_BACKUPS=$GH_STATE/backup
GH_HEADER='# guesthouse drive manifest 1'
# Not a change, so the undo and older hosts pass over it. The host starts a system that was set up on
# Guesthouse's own VMM only if it's there (KNOWS_THE_OWN_VMM in drive_setup/plan.rs).
GH_KNOWS_OWN_VMM="# its guest mode knows Guesthouse's own VMM"

# Runs a command that changes the system (systemctl, dkms, a package manager), or prints it.
gh_run() {
    if [ "${GH_DRY:-0}" = 1 ]; then
        echo "run: $*"
    else
        "$@" < /dev/null
    fi
}

gh_line() {
    mkdir -p "$GH_STATE"
    [ -f "$GH_MANIFEST" ] || echo "$GH_HEADER" > "$GH_MANIFEST"
    grep -qxF "$1" "$GH_MANIFEST" || echo "$1" >> "$GH_MANIFEST"
}

gh_plain_path() {
    case $1 in
    /*) ;;
    *)
        echo "manifest: $1 isn't a whole path" >&2
        return 1
        ;;
    esac
    case $1 in
    *' '* | *'	'*)
        echo "manifest: $1 has a space" >&2
        return 1
        ;;
    esac
}

# Makes the folders PATH is in that aren't there, and records each, outermost first.
gh_dirs() {
    missing=
    at=$(dirname "$1")
    while [ "$at" != / ] && [ ! -d "$GH_ROOT$at" ]; do
        missing="$at $missing"
        at=$(dirname "$at")
    done
    for at in $missing; do
        mkdir "$GH_ROOT$at" && gh_line "dir $at"
    done
}

# Says a file at PATH is about to be written: recorded as added, or, if it's there, copied first and
# recorded as changed. A file recorded already keeps its first record, so its copy is the original.
gh_file() {
    gh_plain_path "$1" || return 1
    if [ -f "$GH_MANIFEST" ] && grep -q "^\(add\|change\) $1\$" "$GH_MANIFEST"; then
        mkdir -p "$GH_ROOT$(dirname "$1")"
        return 0
    fi
    if [ -e "$GH_ROOT$1" ] || [ -L "$GH_ROOT$1" ]; then
        mkdir -p "$GH_BACKUPS$(dirname "$1")"
        cp -a "$GH_ROOT$1" "$GH_BACKUPS$1"
        gh_line "change $1"
    else
        gh_dirs "$1"
        gh_line "add $1"
    fi
}

# Says a folder tree at PATH is about to be put in: recorded as new, or moved aside first.
gh_tree() {
    gh_plain_path "$1" || return 1
    if [ -f "$GH_MANIFEST" ] && grep -q "^\(tree\|aside\) $1\$" "$GH_MANIFEST"; then
        return 0
    fi
    if [ -e "$GH_ROOT$1" ]; then
        mkdir -p "$GH_BACKUPS$(dirname "$1")"
        mv "$GH_ROOT$1" "$GH_BACKUPS$1"
        gh_line "aside $1"
    else
        gh_dirs "$1"
        gh_line "tree $1"
    fi
    mkdir -p "$GH_ROOT$1"
}

# Removes a tree the manifest names, but never a top folder of the system's, whatever the line says.
gh_remove_tree() {
    gh_plain_path "$1" || return 1
    case $1 in
    / | /*/.. | /*/../* | /bin | /boot | /etc | /home | /lib | /lib64 | /opt | /root | /sbin | /srv | /usr | /usr/* | /var)
        case $1 in
        /usr/lib/wsl | /usr/src/?* | /usr/local/lib/guesthouse | /usr/lib/guesthouse) ;;
        *)
            echo "manifest: won't remove $1" >&2
            return 1
            ;;
        esac
        ;;
    esac
    rm -rf "$GH_ROOT$1"
}

# Enables a unit and records it.
gh_unit() {
    gh_run systemctl enable "$1" && gh_line "unit $1"
}

# Adds NAME/VERSION to DKMS and records it. An earlier setup may have added it already, which DKMS says no to,
# and its source is then the folder that this setup has just filled again.
gh_dkms() {
    [ -e "$GH_ROOT/var/lib/dkms/$1/source" ] || gh_run dkms add "$1" || return 1
    gh_line "dkms $1"
}
gh_package() { gh_line "package $1"; }
gh_rebuild() { gh_line "rebuild $1"; }

# What a package manager calls a package installed for another's sake, which its own clean-up takes
# away once nothing needs it. Packages aren't removed outright, as that can take software of the
# user's with them.
gh_mark_unneeded() {
    if command -v pacman > /dev/null; then
        gh_run pacman -D --asdeps "$@"
    elif command -v apt-mark > /dev/null; then
        gh_run apt-mark auto "$@"
    elif command -v dnf > /dev/null; then
        gh_run dnf mark dependency "$@" 2> /dev/null || gh_run dnf mark remove "$@"
    fi
}

gh_rebuild_now() {
    case $1 in
    ldconfig) gh_run ldconfig ;;
    initramfs)
        if command -v mkinitcpio > /dev/null; then
            gh_run mkinitcpio -P
        elif command -v dracut > /dev/null; then
            gh_run dracut --regenerate-all --force
        elif command -v update-initramfs > /dev/null; then
            gh_run update-initramfs -u -k all
        fi
        ;;
    esac
}

# Undoes the manifest, last line first, then removes it and the copies. Prints each step. Ends
# non-zero if a step failed, having done every other.
gh_undo() {
    [ -f "$GH_MANIFEST" ] || {
        echo "manifest: nothing to undo, $GH_MANIFEST isn't there"
        return 0
    }
    failed=0
    rebuilds=
    packages=
    lines=$(awk 'NR > 1 && $0 !~ /^#/ { line[++n] = $0 } END { for (i = n; i > 0; i--) print line[i] }' "$GH_MANIFEST")
    while read -r kind what; do
        [ -n "$kind" ] || continue
        case $kind in
        add) rm -f "$GH_ROOT$what" && echo "removed $what" ;;
        # A copy that isn't there was put back by an earlier undo that stopped part way.
        change) [ ! -e "$GH_BACKUPS$what" ] || { cp -a "$GH_BACKUPS$what" "$GH_ROOT$what" && echo "put back $what"; } ;;
        tree) gh_remove_tree "$what" && echo "removed $what" ;;
        aside) [ ! -e "$GH_BACKUPS$what" ] || { gh_remove_tree "$what" && mv "$GH_BACKUPS$what" "$GH_ROOT$what" && echo "put back $what"; } ;;
        dir) rmdir "$GH_ROOT$what" 2> /dev/null || [ -d "$GH_ROOT$what" ] || true ;;
        unit) gh_run systemctl disable "$what" && echo "disabled $what" ;;
        dkms) gh_run dkms remove "$what" --all && echo "removed DKMS module $what" ;;
        package) packages="$packages $what" ;;
        rebuild) rebuilds="$rebuilds $what" ;;
        *)
            echo "manifest: a line it doesn't know: $kind $what"
            false
            ;;
        esac || failed=1
    done << EOF
$lines
EOF
    if [ -n "$packages" ]; then
        # shellcheck disable=SC2086 # one word each
        gh_mark_unneeded $packages && echo "marked as no longer needed by Guesthouse:$packages" || failed=1
    fi
    gh_run systemctl daemon-reload || true
    for what in $rebuilds; do
        gh_rebuild_now "$what" || failed=1
    done
    if [ "$failed" = 0 ]; then
        rm -rf "$GH_BACKUPS" "$GH_MANIFEST"
        rmdir "$GH_STATE" 2> /dev/null || true
    else
        echo "manifest: a step failed; $GH_MANIFEST and the copies are kept"
    fi
    return "$failed"
}
