# Native context checks shared by check and qemu.
# shellcheck shell=sh disable=SC2154

# The first virglrenderer that QEMU turns its async fences on for, which native context needs.
VIRGL_NATIVE=1.1.2
NATIVE_CONTEXT_ARGS="(^|[[:space:]'\"])name=opt/guesthouse/amd-mode,string=native([,[:space:]'\"]|$)"
NATIVE_CONTEXT_ARGS="$NATIVE_CONTEXT_ARGS|(^|[.,[:space:]'\"])(drm_native_context|property=drm_native_context,value)=(on|yes|true|1)([,[:space:]'\"]|$)"

# Keep the local build suffixes in sync with the update report.
native_renderer_kind() {
    case $1 in
        *+virgl130 | *+virgl130~test*) printf '%s\n' private ;;
        *+virgl1 | *+virgl1+*) printf '%s\n' system ;;
        *) return 1 ;;
    esac
}

check_native_vm() {
    title="VM $vmid"
    vga=$(vm_line vga "$config")
    case $vga in
        virtio-gl*) ;;
        *) fail "$title" "It asks for AMD's native context, with vga: ${vga:-std}." "It needs vga: virtio-gl." && return ;;
    esac
    qemu_version=$(installed pve-qemu-kvm)
    renderer_kind=$(native_renderer_kind "$qemu_version")
    case $renderer_kind in
        private)
            renderer=$(file /usr/lib/x86_64-linux-gnu/pve-qemu-kvm/libvirglrenderer.so.1)
            if ! libraries=$(ldd "$(file /usr/bin/qemu-system-x86_64)" 2>/dev/null) ||
                ! printf '%s\n' "$libraries" | grep -Fq "libvirglrenderer.so.1 => $renderer ("
            then
                fail "$title" "QEMU does not resolve its private virglrenderer." "Check the installed pve-qemu-kvm build."
                return
            fi
            virgl=1.3.0 ;;
        *)
            renderer=$(file /usr/lib/x86_64-linux-gnu/libvirglrenderer.so.1)
            virgl=$(installed libvirglrenderer1) ;;
    esac
    if [ -z "$renderer_kind" ] || [ -z "$virgl" ] || older "$virgl" "$VIRGL_NATIVE"; then
        fail "$title" "A Linux guest on AMD's native context, with virglrenderer ${virgl:-none} and pve-qemu-kvm ${qemu_version:-none}." \
            "It needs virglrenderer $VIRGL_NATIVE or newer with AMD's part, and a pve-qemu-kvm built against it."
        return
    fi
    # The AMD part is a build option, and only a library built with it has its commands, named amdgpu_ccmd.
    if ! grep -aqs amdgpu_ccmd "$renderer"; then
        fail "$title" "A Linux guest on AMD's native context, with virglrenderer $virgl, built without AMD's part." \
            "It needs virglrenderer built with -Ddrm-renderers=amdgpu-experimental."
        return
    fi
    label=virglrenderer
    [ "$renderer_kind" != private ] || label="QEMU's private virglrenderer"
    ok "$title" "A Linux guest on AMD's native context, with $label $virgl and AMD's part."
}
