#!/bin/sh
# APT DPkg::Pre-Install-Pkgs (Version 2) guard for pve-qemu-kvm on Proxmox VE.
# With no arguments, runs as an APT pre-install hook reading Version 2 lines from stdin.
# With CLI flags, manages /etc/apt/apt.conf.d/90guesthouse-pve.
#
# Usage:
#   guesthouse-pve-apt-hook.sh                            (APT hook mode, stdin)
#   guesthouse-pve-apt-hook.sh --enable [--dry-run] [--yes]
#   guesthouse-pve-apt-hook.sh --disable [--dry-run] [--yes]
#   guesthouse-pve-apt-hook.sh --status
set -u
export LC_ALL=C

ROOT=${GUESTHOUSE_PVE_ROOT:-}
PACKAGE_SHARE=/usr/share/guesthouse-pve
APT_HOOK_CONF=/etc/apt/apt.conf.d/90guesthouse-pve
HOOK_TARGET=$PACKAGE_SHARE/guesthouse-pve-apt-hook.sh
HOST_LOG=/var/log/guesthouse-pve.log
APT_HOOK_TEXT='DPkg::Pre-Install-Pkgs { "/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh || { test ! -e /usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh && cat >/dev/null; }"; };
DPkg::Tools::Options::/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh::Version "2";'

NATIVE_CONTEXT_ARGS="(^|[[:space:]'\"])name=opt/guesthouse/amd-mode,string=native([,[:space:]'\"]|$)"
NATIVE_CONTEXT_ARGS="$NATIVE_CONTEXT_ARGS|(^|[.,[:space:]'\"])(drm_native_context|property=drm_native_context,value)=(on|yes|true|1)([,[:space:]'\"]|$)"

file() { printf '%s%s' "$ROOT" "$1"; }
say() { printf '%s\n' "$*"; }
warn() { printf 'W: (guesthouse-pve) %s\n' "$*" >&2; }
die() { printf 'guesthouse-pve guard: %s\n' "$*" >&2; exit 2; }

log() {
    log_path=$(file "$HOST_LOG")
    log_dir=${log_path%/*}
    [ -d "$log_dir" ] || mkdir -p "$log_dir" 2>/dev/null || return 0
    printf '%s %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$*" >>"$log_path"
}

# Scan /etc/pve/qemu-server/*.conf (current + [PENDING], ignoring snapshots) for an args: regex.
scan_qemu_vms() {
    pattern=$1
    qemu_dir=$(file /etc/pve/qemu-server)
    [ -d "$qemu_dir" ] || return 0
    [ -r "$qemu_dir" ] && [ -x "$qemu_dir" ] || return 1
    for conf in "$qemu_dir"/*.conf; do
        [ -f "$conf" ] || continue
        [ -r "$conf" ] || return 1
        id=${conf##*/}
        id=${id%.conf}
        case $id in '' | *[!0-9]*) continue ;; esac
        if awk -v pat="$pattern" '
            /^\[/ { snapshot = tolower($0) !~ /^\[(pve:)?pending\][[:space:]]*$/ }
            !snapshot && /^args:/ && $0 ~ pat { found = 1; exit }
            END { exit !found }
        ' "$conf" 2>/dev/null; then
            printf '%s\n' "$id"
        fi
    done
}

find_gpupv_vms() {
    ids=''
    orphans=''
    pmxcfs=0
    [ ! -e "$(file /etc/pve/.version)" ] || pmxcfs=1
    gh_dir=$(file /etc/guesthouse/proxmox)
    if [ -d "$gh_dir" ]; then
        [ -r "$gh_dir" ] && [ -x "$gh_dir" ] || return 1
        for conf in "$gh_dir"/*.conf; do
            [ -f "$conf" ] || continue
            id=${conf##*/}
            id=${id%.conf}
            case $id in '' | *[!0-9]*) continue ;; esac
            if [ "$pmxcfs" = 1 ] && [ ! -e "$(file "/etc/pve/qemu-server/$id.conf")" ]; then
                orphans="${orphans:+$orphans }$id"
                continue
            fi
            ids="$ids
$id"
        done
    fi
    if [ -n "$orphans" ]; then
        warn "ignoring orphaned /etc/guesthouse/proxmox config(s) for missing VM(s): $orphans (remove unused files under /etc/guesthouse/proxmox/)."
    fi
    scanned=$(scan_qemu_vms '(^|[[:space:]])-device[[:space:]]+gpupv-') || return 1
    printf '%s\n%s\n' "$ids" "$scanned" | grep -E '^[0-9]+$' | sort -nu | tr '\n' ' ' | sed 's/ $//'
}

find_native_vms() {
    if [ ! -d "$(file /etc/pve/qemu-server)" ]; then
        warn "/etc/pve/qemu-server is missing; cannot check AMD native-context VMs."
        return 0
    fi
    scanned=$(scan_qemu_vms "$NATIVE_CONTEXT_ARGS") || return 1
    printf '%s\n' "$scanned" | grep -E '^[0-9]+$' | sort -nu | tr '\n' ' ' | sed 's/ $//'
}

# Whether the pve-qemu-kvm now installed, of version $1 as APT gives it, is a build of Guesthouse's: +gpupv in
# its version, or the patches' own field, which a build with another --suffix has too. - is none installed.
installed_is_ours() {
    case $1 in
        -) return 1 ;;
        *+gpupv*) return 0 ;;
    esac
    [ -n "$(dpkg-query -W -f='${Guesthouse-Patches}' pve-qemu-kvm 2>/dev/null | tr -d ' \t\r\n')" ]
}

check_incoming_qemu() {
    deb_file=$1
    new_ver=$2
    old_ver=$3
    if [ "${GUESTHOUSE_PVE_ALLOW_STOCK_QEMU:-}" = 1 ]; then
        warn "GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1 is set; allowing pve-qemu-kvm $new_ver without GPU-PV or native-context checks."
        return 0
    fi
    if ! command -v dpkg-deb >/dev/null 2>&1; then
        warn "dpkg-deb is not available; cannot inspect pve-qemu-kvm ($new_ver); allowing install."
        return 0
    fi
    gh_patches=''
    gh_virgl=''
    pkg_version=$new_ver
    if [ -r "$deb_file" ]; then
        if deb_ver=$(dpkg-deb -f -- "$deb_file" Version 2>/dev/null); then
            [ -z "$deb_ver" ] || pkg_version=$deb_ver
            gh_patches=$(dpkg-deb -f -- "$deb_file" Guesthouse-Patches 2>/dev/null || true)
            gh_virgl=$(dpkg-deb -f -- "$deb_file" Guesthouse-Virgl 2>/dev/null || true)
        else
            warn "dpkg-deb could not inspect $deb_file; falling back to version $new_ver."
        fi
    fi
    gh_patches=$(printf '%s' "$gh_patches" | tr -d ' \t\r\n')
    gh_virgl=$(printf '%s' "$gh_virgl" | tr -d ' \t\r\n')

    has_gpupv=0
    [ -z "$gh_patches" ] || has_gpupv=1
    case $pkg_version in
        *+gpupv*) has_gpupv=1 ;;
    esac

    has_virgl=0
    [ -z "$gh_virgl" ] || has_virgl=1
    case $pkg_version in
        *+virgl130* | *+virgl1 | *+virgl1+* | *+virgl1~*) has_virgl=1 ;;
    esac

    if ! gpupv_vms=$(find_gpupv_vms); then
        warn "cannot read VM configurations; skipping GPU-PV guard check."
        return 0
    fi
    if ! native_vms=$(find_native_vms); then
        warn "cannot read VM configurations; skipping AMD native-context guard check."
        return 0
    fi

    lacks=0
    [ -z "$gpupv_vms" ] || [ "$has_gpupv" = 1 ] || lacks=1
    [ -z "$native_vms" ] || [ "$has_virgl" = 1 ] || lacks=1
    # Only replacing a build of Guesthouse's loses anything. A host still on Proxmox's own QEMU, or with none, goes
    # on as before, as a refusal here would stop the rest of the upgrade too.
    if [ "$lacks" = 1 ] && ! installed_is_ours "$old_ver"; then
        if [ "$old_ver" = - ]; then
            was="no pve-qemu-kvm is installed"
        else
            was="the installed $old_ver isn't Guesthouse's build either"
        fi
        warn "Allowing pve-qemu-kvm $pkg_version, as $was. The GPU VMs here need Guesthouse's build, which guesthouse-pve qemu puts in."
        return 0
    fi

    blocked=0
    if [ -n "$gpupv_vms" ] && [ "$has_gpupv" = 0 ]; then
        warn "Refusing pve-qemu-kvm $pkg_version: no Guesthouse-Patches field and no +gpupv version marker."
        warn "Affected GPU-PV VM(s): $gpupv_vms. Stock Proxmox QEMU cannot start GPU-PV VMs."
        blocked=1
    fi
    if [ -n "$native_vms" ] && [ "$has_virgl" = 0 ]; then
        warn "Refusing pve-qemu-kvm $pkg_version: no +virgl1 or +virgl130 version marker and no Guesthouse-Virgl field for AMD native context."
        warn "Affected native-context VM(s): $native_vms."
        warn "To keep the installed build, as docs/proxmox.md says: apt-mark hold pve-qemu-kvm. Proxmox's QEMU fixes then wait for a new build."
        blocked=1
    fi
    if [ "$blocked" = 1 ]; then
        warn "To allow this intentionally, run: GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1 apt ..."
        warn "Or disable this guard permanently with: guesthouse-pve guard disable"
        return 1
    fi
    if [ -z "$gpupv_vms" ] && [ -z "$native_vms" ] && [ "$has_gpupv" = 0 ]; then
        warn "pve-qemu-kvm $pkg_version has no GPU-PV support, but no GPU-PV or AMD native-context VMs are configured; allowing install."
    fi
    return 0
}

run_apt_hook() {
    cr=$(printf '\r')
    if ! IFS= read -r header; then
        warn "empty APT hook input; skipping check."
        return 0
    fi
    header=${header%"$cr"}
    if [ "$header" != "VERSION 2" ]; then
        warn "unsupported APT hook protocol '$header' (expected VERSION 2); skipping check."
        cat >/dev/null 2>&1 || :
        return 0
    fi

    saw_blank=0
    while IFS= read -r line; do
        line=${line%"$cr"}
        if [ -z "$line" ]; then
            saw_blank=1
            break
        fi
    done
    if [ "$saw_blank" = 0 ]; then
        warn "incomplete APT hook input (missing package list); skipping check."
        return 0
    fi

    found_qemu=0
    qemu_file=''
    qemu_newver=''
    qemu_oldver=''
    while IFS=' ' read -r pkg oldver direction newver action || [ -n "${pkg:-}" ]; do
        [ -n "$pkg" ] || continue
        action=${action%"$cr"}
        : "$direction"
        case $pkg in
            guesthouse-pve | guesthouse-pve:*)
                if [ "$action" = '**REMOVE**' ] && [ -e "$(file "$APT_HOOK_CONF")" ]; then
                    warn "guesthouse-pve is being removed while $APT_HOOK_CONF is active. Remove $APT_HOOK_CONF or reinstall guesthouse-pve to restore QEMU protection."
                fi
                continue ;;
            pve-qemu-kvm | pve-qemu-kvm:*) ;;
            *) continue ;;
        esac
        [ -n "$action" ] || continue
        case $action in
            '**'*) continue ;;
        esac
        [ "$newver" != '-' ] || continue
        found_qemu=1
        qemu_file=$action
        qemu_newver=$newver
        qemu_oldver=$oldver
    done

    [ "$found_qemu" = 1 ] || return 0
    check_incoming_qemu "$qemu_file" "$qemu_newver" "$qemu_oldver"
}

hook_is_enabled() {
    conf=$(file "$APT_HOOK_CONF")
    [ -f "$conf" ] || return 1
    awk '
        { sub(/^[[:space:]]+/, "") }
        /^$/ || /^\/\// || /^#/ { next }
        /DPkg::Pre-Install-Pkgs/ && /guesthouse-pve-apt-hook\.sh/ { found = 1; exit }
        END { exit !found }
    ' "$conf" 2>/dev/null
}

confirm() {
    if [ -n "$dry_run" ]; then
        say ""
        say "That was a dry run, so nothing was changed."
        return 2
    fi
    [ -z "$yes" ] || return 0
    printf 'Go ahead? Type yes: '
    answer=''
    IFS= read -r answer </dev/tty || answer=''
    case $answer in
        y | Y | yes | Yes | YES) return 0 ;;
    esac
    say "Stopped. Nothing was changed."
    return 2
}

cmd_status() {
    if hook_is_enabled; then
        say "APT pre-install guard is enabled ($APT_HOOK_CONF)."
        if [ ! -x "$(file "$HOOK_TARGET")" ]; then
            warn "$HOOK_TARGET is missing or not executable; the guard is inactive until you remove $APT_HOOK_CONF or reinstall guesthouse-pve."
        fi
        return 0
    fi
    say "APT pre-install guard is disabled ($APT_HOOK_CONF is not active)."
    return 1
}

cmd_enable() {
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox host."
    if [ ! -x "$(file "$HOOK_TARGET")" ]; then
        printf 'guesthouse-pve guard: %s is missing or not executable. Install guesthouse-pve first.\n' "$HOOK_TARGET" >&2
        return 1
    fi
    target=$(file "$APT_HOOK_CONF")
    if [ -f "$target" ] && [ "$(cat "$target")" = "$APT_HOOK_TEXT" ]; then
        say "APT pre-install guard is already enabled in $APT_HOOK_CONF."
        say "Nothing to do."
        return 0
    fi
    kept=''
    say "The plan, as root:"
    if [ -e "$target" ]; then
        kept=$APT_HOOK_CONF.guesthouse-pve.save
        [ ! -e "$(file "$kept")" ] || kept=$APT_HOOK_CONF.guesthouse-pve.$(date +%Y%m%d%H%M%S).save
        say " 1. Write $APT_HOOK_CONF to guard pve-qemu-kvm updates with $HOOK_TARGET. The existing file is kept as $kept."
        say "    To undo: mv $kept $APT_HOOK_CONF."
    else
        say " 1. Write $APT_HOOK_CONF to guard pve-qemu-kvm updates with $HOOK_TARGET."
        say "    To undo: rm $APT_HOOK_CONF."
    fi
    confirm || return $?
    install -d -m 755 "${target%/*}" || return 1
    if [ -n "$kept" ]; then
        cp -p "$target" "$(file "$kept")" || return 1
    fi
    if ! { printf '%s\n' "$APT_HOOK_TEXT" >"$target.new" && chmod 644 "$target.new" && mv -f "$target.new" "$target"; }; then
        rm -f "$target.new"
        return 1
    fi
    if [ -n "$kept" ]; then
        log "guard enable: wrote $APT_HOOK_CONF (saved previous as $kept). To undo: mv $kept $APT_HOOK_CONF"
    else
        log "guard enable: wrote $APT_HOOK_CONF. To undo: rm $APT_HOOK_CONF"
    fi
    say ""
    say "Done. $APT_HOOK_CONF is active. $HOST_LOG has what was done."
    return 0
}

cmd_disable() {
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox host."
    target=$(file "$APT_HOOK_CONF")
    if [ ! -e "$target" ]; then
        say "APT pre-install guard is already disabled ($APT_HOOK_CONF is not present)."
        say "Nothing to do."
        return 0
    fi
    say "The plan, as root:"
    say " 1. Remove $APT_HOOK_CONF to disable the APT pre-install guard for pve-qemu-kvm."
    say "    To undo: guesthouse-pve guard enable."
    confirm || return $?
    rm -f "$target" || return 1
    log "guard disable: removed $APT_HOOK_CONF. To undo: guesthouse-pve guard enable"
    say ""
    say "Done. $APT_HOOK_CONF was removed. $HOST_LOG has what was done."
    return 0
}

main() {
    if [ $# -eq 0 ]; then
        run_apt_hook
        return $?
    fi
    action='' dry_run='' yes=''
    while [ $# -gt 0 ]; do
        case $1 in
            --enable | --disable | --status)
                [ -z "$action" ] || die "choose one of --enable, --disable or --status."
                action=${1#--}
                shift ;;
            --dry-run) dry_run=1 && shift ;;
            --yes) yes=1 && shift ;;
            -h | --help)
                say "Usage: guesthouse-pve-apt-hook.sh [--enable | --disable | --status] [--dry-run] [--yes]"
                return 0 ;;
            *) die "unknown option $1." ;;
        esac
    done
    [ -n "$action" ] || die "name an action: --enable, --disable or --status."
    if [ "$action" = status ] && { [ -n "$dry_run" ] || [ -n "$yes" ]; }; then
        die "--status does not take --dry-run or --yes."
    fi
    "cmd_$action"
}

main "$@"
