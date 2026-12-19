# vm refresh and vm cleanup, for packaging/proxmox/guesthouse-pve-vm.sh, which reads this file in
# after guesthouse-pve-host.sh. It isn't run on its own.
#
# vm refresh [VMID | --all] [--dry-run] [--yes]
#   Re-runs setup-vm.sh on stopped GPU-PV VMs listed in /etc/guesthouse/proxmox/VMID.conf, keeping
#   their slot, RAM, snippet storage, custom PCI addresses, extra_daemon_env and custom daemon=.
#   Running or paused VMs are never modified; the safe maintenance sequence is printed instead.
#   A VM with neither Guesthouse's hookscript nor gpupv-render in args: is left to do by hand.
#
# vm cleanup [--dry-run] [--yes]
#   Removes orphaned /etc/guesthouse/proxmox/VMID.conf files whose Proxmox VM config no longer
#   exists and whose guesthouse-daemon-VMID unit is not active. With no VM configs at all in
#   /etc/pve/qemu-server, it removes nothing.
#
# Exit codes:
#   0  Done, or nothing to change now (including when all target VMs are running).
#   1  Failed, or manual action is needed (missing machine name, dry-run error, active daemon).
#   2  Usage error, --dry-run with planned changes, or declined / no terminal.
# shellcheck shell=sh disable=SC2154

refresh_guards() {
    [ -n "$ROOT" ] || [ "$(id -u)" = 0 ] || die "this runs as root, on the Proxmox host."
    check_proxmox
    [ ! -e "$(file /etc/pve/corosync.conf)" ] ||
        die "this host is in a cluster, and vm hasn't been tried there. A VM with the GPU can't migrate."
    ha=$(file /etc/pve/ha/resources.cfg)
    if [ -s "$ha" ] && grep -q '^vm:' "$ha"; then
        die "HA manages VMs here, and HA hasn't been tried with a VM that has the GPU."
    fi
}

# Reads /etc/guesthouse/proxmox/VMID.conf line by line without sourcing it.
# Falls back to setup-vm.sh's header comment when machine= is absent in older files.
parse_vm_conf() {
    r_user='' r_slot='' r_ram='' r_machine='' r_daemon='' r_extra_env=''
    r_comment_machine='' r_machine_from_comment=''
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            user=*) r_user=${line#user=} ;;
            slot=*) r_slot=${line#slot=} ;;
            ram=*) r_ram=${line#ram=} ;;
            machine=*) r_machine=${line#machine=} ;;
            daemon=*) r_daemon=${line#daemon=} ;;
            extra_daemon_env=*) r_extra_env=${line#extra_daemon_env=} ;;
            "# Written by Guesthouse's "*" for VM $2, from the machine "*.)
                r_comment_machine=${line#*", from the machine "}
                r_comment_machine=${r_comment_machine%.}
                ;;
        esac
    done <"$1"
    if [ -z "$r_machine" ] && [ -n "$r_comment_machine" ]; then
        r_machine=$r_comment_machine
        r_machine_from_comment=1
    fi
    case $r_daemon in
        *[![:space:]]*) ;;
        *) r_daemon='' ;;
    esac
    case $r_extra_env in
        *[![:space:]]*) ;;
        *) r_extra_env='' ;;
    esac
}

# Extracts the snippets storage name from a hookscript: value like local:snippets/guesthouse.sh.
detect_storage() {
    r_storage=$SNIPPETS_STORAGE
    case $1 in
        *:snippets/*)
            cand=${1%%:*}
            printf '%s\n' "$cand" | grep -Eqx '[A-Za-z0-9_.-]+' && r_storage=$cand
            ;;
    esac
}

# Extracts existing PCI addresses for gpupv-render and agent-serial from args:, so custom slots stay.
detect_pci_addresses() {
    r_render_addr=''
    r_agent_addr=''
    prev=''
    set -f
    for word in $1; do
        if [ "$prev" = -device ]; then
            case $word in
                gpupv-render,*)
                    case ,$word, in
                        *,addr=*)
                            addr=${word#*,addr=}
                            addr=${addr%%,*}
                            case $addr in
                                0x[0-9a-f] | 0x1[0-9a-f]) r_render_addr=$addr ;;
                            esac
                            ;;
                        *) r_render_addr=none ;;
                    esac
                    ;;
                virtio-serial-pci,id=agent-serial)
                    r_agent_addr=none
                    ;;
                virtio-serial-pci,id=agent-serial,*)
                    case ,$word, in
                        *,addr=*)
                            addr=${word#*,addr=}
                            addr=${addr%%,*}
                            case $addr in
                                0x[0-9a-f] | 0x1[0-9a-f]) r_agent_addr=$addr ;;
                            esac
                            ;;
                        *) r_agent_addr=none ;;
                    esac
                    ;;
            esac
        fi
        prev=$word
    done
    set +f
}

# Lists numeric VMIDs present as VMID.conf in /etc/guesthouse/proxmox, sorted numerically.
list_conf_vmids() {
    conf_dir=$(file /etc/guesthouse/proxmox)
    for f in "$conf_dir"/*.conf; do
        [ -f "$f" ] || continue
        id=${f##*/}
        id=${id%.conf}
        case $id in '' | *[!0-9]*) continue ;; esac
        printf '%s\n' "$id"
    done | sort -n
}

# Validates one VM and adds it to the refresh plan, notes or by_hand list.
plan_refresh_vm() {
    vmid=$1
    single_target=$2
    gh_conf=$(file "/etc/guesthouse/proxmox/$vmid.conf")
    pve_conf=$(file "/etc/pve/qemu-server/$vmid.conf")
    if [ ! -f "$pve_conf" ]; then
        if [ -n "$single_target" ]; then
            host_by_hand "VM $vmid has /etc/guesthouse/proxmox/$vmid.conf, but /etc/pve/qemu-server/$vmid.conf isn't there. Run $SELF vm cleanup to remove orphaned VM configs."
        else
            host_note "Skipping VM $vmid: /etc/pve/qemu-server/$vmid.conf isn't there (orphaned /etc/guesthouse/proxmox/$vmid.conf). Run $SELF vm cleanup to remove it."
        fi
        return 0
    fi

    parse_vm_conf "$gh_conf" "$vmid"
    bad_conf=''
    case $r_user in '' | root | -* | *[!A-Za-z0-9_.-]*) bad_conf=1 ;; esac
    case $r_slot in 0 | 1 | 2 | 3) ;; *) bad_conf=1 ;; esac
    case $r_ram in
        [1-9]*G)
            case ${r_ram%G} in *[!0-9]*) bad_conf=1 ;; esac
            ;;
        *) bad_conf=1 ;;
    esac
    if [ -n "$bad_conf" ]; then
        host_by_hand "VM $vmid: /etc/guesthouse/proxmox/$vmid.conf needs valid user, slot (0 to 3) and ram (such as 8G). Run $SETUP_VM_SELF $vmid MACHINE by hand."
        return 0
    fi
    if [ -z "$r_machine" ]; then
        host_by_hand "VM $vmid: machine name isn't in /etc/guesthouse/proxmox/$vmid.conf. Run $SETUP_VM_SELF --user $r_user --slot $r_slot --ram $r_ram $vmid MACHINE once so future refreshes know it."
        return 0
    fi
    case $r_machine in
        -* | *[[:cntrl:]]*)
            host_by_hand "VM $vmid: /etc/guesthouse/proxmox/$vmid.conf has an unusable machine name. Run $SETUP_VM_SELF $vmid MACHINE by hand."
            return 0
            ;;
    esac

    vm_cfg=$(vm_config "$pve_conf")
    r_hook=$(vm_line hookscript "$vm_cfg")
    r_args=$(vm_line args "$vm_cfg")
    detect_storage "$r_hook"
    detect_pci_addresses "$r_args"

    case $r_hook in
        */guesthouse.sh | */guesthouse-pve.sh) ;;
        '')
            # Proxmox gives a removed VM's ID to the next new VM, and the old file here stays. Without the
            # hookscript or the GPU's words, this may be that other VM, and setup-vm.sh would take it over.
            case " $r_args " in
                *" -device gpupv-render,"*) ;;
                *)
                    host_by_hand "VM $vmid has neither Guesthouse's hookscript nor the GPU's words in args:, so it may be another VM that was given the ID after VM $vmid was removed, and vm refresh leaves it alone. If it is Guesthouse's, run $SETUP_VM_SELF --user $r_user --slot $r_slot --ram $r_ram $vmid $r_machine. If not, remove /etc/guesthouse/proxmox/$vmid.conf."
                    return 0
                    ;;
            esac
            ;;
        *)
            safe_hook=$(printf '%s' "$r_hook" | tr -d '[:cntrl:]')
            host_by_hand "VM $vmid uses custom hookscript $safe_hook, so vm refresh won't overwrite it. Review and update VM $vmid by hand (or run $SETUP_VM_SELF $vmid $r_machine if you want to replace it)."
            return 0
            ;;
    esac

    vm_state=$(qm status "$vmid" 2>/dev/null) || vm_state=''
    case $vm_state in
        "status: stopped") ;;
        "status: running" | "status: paused" | "status: running "* | "status: paused "*)
            state_word=${vm_state#status: }
            state_word=${state_word%% *}
            host_note "VM $vmid is $state_word, so it won't be changed. Refresh it during a maintenance window: qm shutdown $vmid, then $SELF vm refresh $vmid, then qm start $vmid."
            running_skipped=$((running_skipped + 1))
            return 0
            ;;
        *)
            host_by_hand "VM $vmid has status '${vm_state:-unknown}', not stopped, so it won't be changed. Check qm status $vmid first."
            return 0
            ;;
    esac

    set -- --user "$r_user" --slot "$r_slot" --ram "$r_ram" --storage "$r_storage"
    [ -z "$r_render_addr" ] || set -- "$@" --render-address "$r_render_addr"
    [ -z "$r_agent_addr" ] || set -- "$@" --agent-address "$r_agent_addr"
    rc=0
    preview=$(sh "$SETUP_VM" "$@" --dry-run "$vmid" "$r_machine" 2>&1) || rc=$?
    if [ "$rc" -ne 0 ]; then
        err=$(printf '%s\n' "$preview" | grep -v '^$' | tail -n 3 | tr '\n' ' ' | sed 's/ $//')
        host_by_hand "VM $vmid ($r_machine): setup-vm.sh --dry-run failed: ${err:-exit $rc}."
        return 0
    fi

    cmd_summary="setup-vm.sh --user $r_user --slot $r_slot --ram $r_ram --storage $r_storage"
    [ -z "$r_render_addr" ] || cmd_summary="$cmd_summary --render-address $r_render_addr"
    [ -z "$r_agent_addr" ] || cmd_summary="$cmd_summary --agent-address $r_agent_addr"
    cmd_summary="$cmd_summary $vmid $r_machine"

    details=''
    case $r_hook in
        */guesthouse.sh)
            if [ "$HERE" = "$PACKAGE_SHARE" ] ||
                printf '%s\n' "$preview" | grep -qF -- "--hookscript $r_storage:snippets/guesthouse-pve.sh"; then
                details="$details Upgrades copied guesthouse.sh to the package wrapper guesthouse-pve.sh."
            fi
            ;;
    esac
    [ -z "$r_machine_from_comment" ] || details="$details Records machine=$r_machine in /etc/guesthouse/proxmox/$vmid.conf."
    [ -z "$r_extra_env" ] || details="$details Preserves extra_daemon_env=$r_extra_env."
    r_carried=$(printf '%s\n' "$preview" |
        sed -n 's/^note: moving \(.*\) from daemon_env= to extra_daemon_env=, .*/\1/p' | head -n 1)
    [ -z "$r_carried" ] || details="$details Moves $r_carried from daemon_env= to extra_daemon_env=."
    [ -z "$r_daemon" ] || details="$details Preserves custom daemon=$r_daemon."

    what="Refresh VM $vmid ($r_machine): $cmd_summary.$details"
    undo="restore the previous /etc/guesthouse/proxmox/$vmid.conf and VM $vmid settings recorded in $HOST_LOG, or re-run $SETUP_VM_SELF with the previous Guesthouse version"
    step "refresh_$vmid" "$what" "$undo"
    refresh_items="${refresh_items}${vmid}${sep}${r_user}${sep}${r_slot}${sep}${r_ram}${sep}${r_storage}${sep}${r_render_addr}${sep}${r_agent_addr}${sep}${r_machine}
"
}

apply_refresh_items() {
    mkdir -p "$(dirname -- "$(file "$HOST_LOG")")"
    log "vm refresh: start"
    while IFS="$sep" read -r item_vmid item_user item_slot item_ram item_storage item_render item_agent item_machine; do
        [ -n "$item_vmid" ] || continue
        say ""
        say "Refreshing VM $item_vmid ($item_machine)..."
        now_state=$(qm status "$item_vmid" 2>/dev/null) || now_state=''
        if [ "$now_state" != "status: stopped" ]; then
            say "  VM $item_vmid is no longer stopped (${now_state:-unknown}), so it isn't touched."
            log "vm refresh $item_vmid: failed, status changed to ${now_state:-unknown}"
            say ""
            say "That failed, so I've stopped. What was done before it stays, and $HOST_LOG says what it was."
            return 1
        fi
        pve_conf=$(file "/etc/pve/qemu-server/$item_vmid.conf")
        gh_conf=$(file "/etc/guesthouse/proxmox/$item_vmid.conf")
        if [ -f "$pve_conf" ]; then
            prev_cfg=$(vm_config "$pve_conf")
            log "vm refresh $item_vmid: previous memory=$(vm_line memory "$prev_cfg") hookscript=$(vm_line hookscript "$prev_cfg")"
            log "vm refresh $item_vmid: previous args=$(vm_line args "$prev_cfg")"
        fi
        if [ -f "$gh_conf" ]; then
            prev_gh=$(grep -v '^[[:space:]]*#' "$gh_conf" 2>/dev/null | tr '\n' ' ' | sed 's/ $//') || prev_gh=''
            log "vm refresh $item_vmid: previous conf: $prev_gh"
        fi
        set -- --user "$item_user" --slot "$item_slot" --ram "$item_ram" --storage "$item_storage"
        [ -z "$item_render" ] || set -- "$@" --render-address "$item_render"
        [ -z "$item_agent" ] || set -- "$@" --agent-address "$item_agent"
        if run sh "$SETUP_VM" "$@" "$item_vmid" "$item_machine" </dev/null; then
            log "vm refresh $item_vmid: done. To undo: restore previous /etc/guesthouse/proxmox/$item_vmid.conf and VM $item_vmid settings logged above, or re-run $SETUP_VM_SELF with the previous Guesthouse version"
        else
            log "vm refresh $item_vmid: failed, stopping"
            say ""
            say "That failed, so I've stopped. What was done before it stays, and $HOST_LOG says what it was."
            return 1
        fi
    done <<ITEMS
$refresh_items
ITEMS
    log "vm refresh: done"
}

vm_refresh() {
    target_vmid='' all='' dry_run='' yes=''
    while [ $# -gt 0 ]; do
        case $1 in
            --all) all=1 && shift ;;
            --dry-run) dry_run=1 && shift ;;
            --yes) yes=1 && shift ;;
            -*) die "vm refresh has no option $1." ;;
            *)
                [ -z "$target_vmid" ] || die "give one VM ID, or --all."
                target_vmid=$1
                shift ;;
        esac
    done
    if [ -n "$all" ] && [ -n "$target_vmid" ]; then
        die "give either a VM ID or --all, not both."
    fi
    if [ -z "$all" ] && [ -z "$target_vmid" ]; then
        die "vm refresh takes a VM ID or --all."
    fi
    if [ -n "$target_vmid" ]; then
        case $target_vmid in
            '' | *[!0-9]*) die "$target_vmid isn't a VM ID." ;;
        esac
    fi
    refresh_guards
    plan='' notes='' by_hand='' refresh_items='' running_skipped=0

    if [ -n "$target_vmid" ]; then
        gh_conf=$(file "/etc/guesthouse/proxmox/$target_vmid.conf")
        [ -f "$gh_conf" ] || die "there's no /etc/guesthouse/proxmox/$target_vmid.conf for VM $target_vmid."
        plan_refresh_vm "$target_vmid" 1
    else
        vmids=$(list_conf_vmids)
        if [ -z "$vmids" ]; then
            say "Nothing to do: no VM configs in /etc/guesthouse/proxmox."
            return 0
        fi
        for id in $vmids; do
            plan_refresh_vm "$id" ''
        done
    fi

    print_plan
    if [ -z "$plan" ]; then
        if [ -n "$by_hand" ]; then
            say "Nothing else to do here."
            return 1
        fi
        if [ "$running_skipped" -gt 0 ]; then
            say "Nothing to refresh now: stop running VMs first, as shown above."
        else
            say "Nothing to do."
        fi
        return 0
    fi
    vm_go_ahead || return 2
    apply_refresh_items || return 1
    say ""
    say "Done. $HOST_LOG has each step and how to undo it."
    if [ -n "$by_hand" ]; then
        say "What's left to do by hand is above."
        return 1
    fi
    return 0
}

# /etc/pve/qemu-server is this node's own folder in pmxcfs, so it's empty after the node is renamed, with every
# VM still there under the old name.
proxmox_lists_a_vm() {
    for f in "$(file /etc/pve/qemu-server)"/*.conf; do
        [ -f "$f" ] && return 0
    done
    return 1
}

daemon_is_active() {
    daemon_rc=0
    daemon_state=$(systemctl is-active "guesthouse-daemon-$1" 2>/dev/null) || daemon_rc=$?
    [ "$daemon_rc" -eq 0 ] && return 0
    case $daemon_state in
        active | activating | deactivating | reloading) return 0 ;;
    esac
    return 1
}

apply_cleanup_items() {
    mkdir -p "$(dirname -- "$(file "$HOST_LOG")")"
    log "vm cleanup: start"
    while IFS="$sep" read -r item_vmid item_slot; do
        [ -n "$item_vmid" ] || continue
        say ""
        say "Removing orphaned /etc/guesthouse/proxmox/$item_vmid.conf..."
        if [ -e "$(file "/etc/pve/qemu-server/$item_vmid.conf")" ]; then
            say "  /etc/pve/qemu-server/$item_vmid.conf exists now, so /etc/guesthouse/proxmox/$item_vmid.conf isn't removed."
            log "vm cleanup $item_vmid: failed, /etc/pve/qemu-server/$item_vmid.conf now exists"
            return 1
        fi
        if daemon_is_active "$item_vmid"; then
            say "  guesthouse-daemon-$item_vmid is ${daemon_state:-active} now, so /etc/guesthouse/proxmox/$item_vmid.conf isn't removed."
            log "vm cleanup $item_vmid: failed, guesthouse-daemon-$item_vmid is ${daemon_state:-active}"
            return 1
        fi
        target=$(file "/etc/guesthouse/proxmox/$item_vmid.conf")
        prev_gh=$(grep -v '^[[:space:]]*#' "$target" 2>/dev/null | tr '[:cntrl:]' ' ' | sed 's/ $//') || prev_gh=''
        log "vm cleanup $item_vmid: removing /etc/guesthouse/proxmox/$item_vmid.conf ($prev_gh)"
        if run rm -f -- "$target"; then
            log "vm cleanup $item_vmid: done (freed slot $item_slot). To undo: restore /etc/guesthouse/proxmox/$item_vmid.conf from backup, or re-run $SETUP_VM_SELF"
        else
            log "vm cleanup $item_vmid: failed, stopping"
            say ""
            say "That failed, so I've stopped. What was done before it stays, and $HOST_LOG says what it was."
            return 1
        fi
    done <<ITEMS
$cleanup_items
ITEMS
    log "vm cleanup: done"
}

vm_cleanup() {
    dry_run='' yes=''
    while [ $# -gt 0 ]; do
        case $1 in
            --dry-run) dry_run=1 && shift ;;
            --yes) yes=1 && shift ;;
            *) die "vm cleanup has no option $1." ;;
        esac
    done
    refresh_guards
    plan='' notes='' by_hand='' cleanup_items=''
    vmids=$(list_conf_vmids)
    if [ -n "$vmids" ] && ! proxmox_lists_a_vm; then
        host_by_hand "Proxmox lists no VMs in /etc/pve/qemu-server, and /etc/guesthouse/proxmox has files for VMs $(printf '%s' "$vmids" | tr '\n' ' ' | sed 's/ $//'), so none is removed. After a node is renamed, /etc/pve/qemu-server is empty while the VMs' configs stay under /etc/pve/nodes/OLD-NAME/qemu-server. Check qm list and /etc/pve/nodes. If this host has no VMs, remove those files by hand."
        print_plan
        say "Nothing was changed."
        return 1
    fi
    for id in $vmids; do
        [ ! -e "$(file "/etc/pve/qemu-server/$id.conf")" ] || continue
        gh_conf=$(file "/etc/guesthouse/proxmox/$id.conf")
        parse_vm_conf "$gh_conf" "$id"
        safe_slot=$r_slot
        case $safe_slot in 0 | 1 | 2 | 3) ;; *) safe_slot='?' ;; esac
        if daemon_is_active "$id"; then
            host_by_hand "Warning: skipping /etc/guesthouse/proxmox/$id.conf (slot $safe_slot): guesthouse-daemon-$id is ${daemon_state:-active}. Stop it first with systemctl stop guesthouse-daemon-$id."
            continue
        fi
        safe_user=$r_user
        case $safe_user in '' | root | -* | *[!A-Za-z0-9_.-]*) safe_user='' ;; esac
        safe_ram=$r_ram
        case $safe_ram in
            [1-9]*G)
                case ${safe_ram%G} in *[!0-9]*) safe_ram='' ;; esac
                ;;
            *) safe_ram='' ;;
        esac
        safe_machine=$r_machine
        case $safe_machine in '' | -* | *[[:cntrl:]]* | *"$sep"*) safe_machine='' ;; esac
        slot_desc=''
        [ "$safe_slot" = '?' ] || slot_desc=" (frees slot $safe_slot${safe_user:+ of $safe_user})"
        what="Remove orphaned /etc/guesthouse/proxmox/$id.conf$slot_desc: /etc/pve/qemu-server/$id.conf doesn't exist and guesthouse-daemon-$id isn't active."
        if [ -n "$safe_machine" ] && [ -n "$safe_user" ]; then
            slot_opt=''
            [ "$safe_slot" = '?' ] || slot_opt=" --slot $safe_slot"
            undo="restore /etc/guesthouse/proxmox/$id.conf from backup, or re-run $SETUP_VM_SELF --user $safe_user$slot_opt${safe_ram:+ --ram $safe_ram} $id $safe_machine after restoring VM $id"
        else
            undo="restore /etc/guesthouse/proxmox/$id.conf from backup, or re-run $SETUP_VM_SELF $id MACHINE after restoring VM $id"
        fi
        step "cleanup_$id" "$what" "$undo"
        cleanup_items="${cleanup_items}${id}${sep}${safe_slot}
"
    done

    print_plan
    if [ -z "$plan" ]; then
        if [ -n "$by_hand" ]; then
            say "Nothing else to do here."
            return 1
        fi
        say "Nothing to do: no orphaned VM configs in /etc/guesthouse/proxmox."
        return 0
    fi
    vm_go_ahead || return 2
    apply_cleanup_items || return 1
    say ""
    say "Done. $HOST_LOG has each step and how to undo it."
    if [ -n "$by_hand" ]; then
        say "What's left to do by hand is above."
        return 1
    fi
    return 0
}
