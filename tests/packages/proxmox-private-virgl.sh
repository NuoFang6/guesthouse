#!/bin/sh
# Offline. Exercise both build plans with a recorder in place of the container engine.
set -eu
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir -p packaging/proxmox qemu bin debian
cp "$repo/packaging/proxmox/build-pve-qemu-kvm.sh" packaging/proxmox/
cp "$repo/qemu/qemu-gpupv.patch" "$repo/qemu/qemu-host-loopback.patch" qemu/
cat >bin/podman <<'RECORDER'
#!/bin/sh
printf '%s\n' "$*" >args
RECORDER
chmod +x bin/podman
export PATH="$work/bin:$PATH" IMAGE=offline
script=packaging/proxmox/build-pve-qemu-kvm.sh
recipe=packaging/proxmox/private-virgl.sh
standard=$(sh "$script" --fingerprint)
sh "$script" 11.1.3-4
grep -Fq "build/proxmox:/build" args
grep -Fq "sh /script/build-pve-qemu-kvm.sh --inside 11.1.3-4 +gpupv1 $standard" args
cp "$repo/$recipe" "$recipe"
private=$(sh "$script" --private-virgl --fingerprint)
[ "$private" != "$standard" ]
diff -r build/proxmox/patches build/proxmox-private-virgl/patches
sh "$script" --private-virgl --suffix +gpupv4 11.1.3-4
grep -Fq "build/proxmox-private-virgl:/build" args
grep -Fq " --private-virgl --inside 11.1.3-4 +gpupv4+virgl130~test1 $private" args
echo '# changed' >>"$recipe"
[ "$(sh "$script" --private-virgl --fingerprint)" != "$private" ]
[ "$(sh "$script" --fingerprint)" = "$standard" ]

die() { echo "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }
# shellcheck source=packaging/proxmox/private-virgl.sh
. "./$recipe"
printf 'Package: pve-qemu-kvm\n' >debian/control
# Excerpts from pve-qemu 11.1.3-4. Exercise the generated checks without compiling.
cat >debian/rules <<'RULES'
export CFLAGS
	./configure \
	    --enable-virglrenderer \
	    --enable-zstd
	$(MAKE) DESTDIR=$(destdir) install
	dh_shlibdeps -- -xlibglusterfs0 -xlibgfxdr0
RULES
private_virgl_rules
grep -Fq 'PKG_CONFIG_PATH=/opt/virgl/lib/pkgconfig ./configure \' debian/rules
grep -Fq -- "-Wl,-rpath,$VIRGL_DIR" debian/rules
grep -Fq -- '$(destdir)'"$VIRGL_LIB" debian/rules
grep -Fq -- '-xlibvirglrenderer1 -xlibglusterfs0 -xlibgfxdr0' debian/rules
grep -Fxq "XB-Guesthouse-Virgl: 1.3.0 amd $VIRGL_COMMIT" debian/control
grep 'grep -Fxq .*VIRGL_VERSION_' debian/rules >check-version
printf '#define VIRGL_VERSION_MAJOR 1\n#define VIRGL_VERSION_MICRO 0\n#define VIRGL_VERSION_MINOR 3\n' >build/config-host.h
sh -e check-version
sed -i 's/MINOR 3/MINOR 1/' build/config-host.h
if sh -e check-version; then die "accepted Debian's 1.1.0 headers"; fi
if (private_virgl_rules) 2>/dev/null; then die "accepted changed Proxmox rules"; fi

mock_qemu() {
    case $2 in
        virtio-vga-gl,help) printf '  blob=<bool>\n  drm_native_context=<bool>\n  hostmem=<size>\n' ;;
        gpupv-global,help | gpupv-vgpu,help) [ "$2" = "${missing:-}" ] || echo '  owner=<uint32>' ;;
    esac
}
check_private_devices mock_qemu
for missing in gpupv-global,help gpupv-vgpu,help; do
    if (check_private_devices mock_qemu) 2>/dev/null; then die "accepted missing owner in $missing"; fi
done
echo 'Both Proxmox build plans passed.'
