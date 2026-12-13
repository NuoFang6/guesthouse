#!/bin/sh
# Sourced only for --private-virgl, in the disposable Debian build container.
# Pin the same upstream source as packaging/build-release.sh. Only AMD native context
# is in scope here. Updates to Debian's libvirglrenderer1 won't update this copy.
VIRGL_COMMIT=ca50e008863837e094747a69974dde3ae148aeaa
VIRGL_DIR=/usr/lib/x86_64-linux-gnu/pve-qemu-kvm
VIRGL_LIB=$VIRGL_DIR/libvirglrenderer.so.1

build_private_virgl() {
    apt-get install -y -qq --no-install-recommends python3-yaml pkg-config libdrm-dev libepoxy-dev libgbm-dev >/dev/null
    pkg-config --atleast-version=2.4.121 libdrm_amdgpu ||
        die "AMD native context needs libdrm_amdgpu >= 2.4.121."
    git clone -q --depth 1 --branch virglrenderer-1.3.0 \
        https://gitlab.freedesktop.org/virgl/virglrenderer.git /tmp/virgl-src
    [ "$(git -C /tmp/virgl-src rev-parse HEAD)" = "$VIRGL_COMMIT" ] ||
        die "the virglrenderer tag moved."
    meson setup /tmp/virgl-build /tmp/virgl-src --prefix=/opt/virgl --libdir=lib \
        --wrap-mode=nodownload -Dplatforms=egl -Ddrm-renderers=amdgpu-experimental \
        -Dvenus=false -Dvideo=false -Dtests=false -Dbuildtype=release
    ninja -C /tmp/virgl-build install
    PKG_CONFIG_PATH=/opt/virgl/lib/pkgconfig pkg-config --exact-version=1.3.0 virglrenderer ||
        die "pkg-config cannot find virglrenderer 1.3.0."
    # Proxmox runs QEMU during packaging, before the .deb exists.
    install -Dm644 /opt/virgl/lib/libvirglrenderer.so.1 "$VIRGL_LIB"
    grep -aq amdgpu_ccmd "$VIRGL_LIB" || die "virglrenderer lacks AMD native context."
    printf '\nBundled virglrenderer 1.3.0 (%s)\n\n' "$VIRGL_COMMIT" >>debian/copyright
    for licence in /tmp/virgl-src/COPYING* /tmp/virgl-src/LICENSE*; do
        [ -f "$licence" ] || continue
        cat "$licence" >>debian/copyright
        return
    done
    die "no virglrenderer licence found."
}

# Check every insertion point, including the version QEMU actually configured with.
# dh_shlibdeps still sees the private library and picks up its own dependencies.
private_virgl_rules() {
    awk -v dir="$VIRGL_DIR" -v lib="$VIRGL_LIB" '
        $0 == "\t./configure \\" {
            print "\tPKG_CONFIG_PATH=/opt/virgl/lib/pkgconfig ./configure \\"
            configure++
            next
        }
        $0 == "\t    --enable-zstd" {
            print $0 " \\"
            print "\t    --extra-ldflags=-Wl,-rpath," dir
            # Check before compiling QEMU. Both Debian 1.1.0 and 1.3.0 expose
            # drm_native_context, but QEMU omits async fences with 1.1.0.
            print "\tgrep -Fxq \"#define VIRGL_VERSION_MAJOR 1\" build/config-host.h"
            print "\tgrep -Fxq \"#define VIRGL_VERSION_MINOR 3\" build/config-host.h"
            print "\tgrep -Fxq \"#define VIRGL_VERSION_MICRO 0\" build/config-host.h"
            flags++
            next
        }
        $0 == "\t$(MAKE) DESTDIR=$(destdir) install" {
            print
            print "\tinstall -Dm644 " lib " $(destdir)" lib
            copy++
            next
        }
        sub(/^\tdh_shlibdeps -- -xlibglusterfs0/, "\tdh_shlibdeps -- -xlibvirglrenderer1 -xlibglusterfs0") { deps++ }
        { print }
        END { if (configure != 1 || flags != 1 || copy != 1 || deps != 1) exit 1 }
    ' debian/rules >debian/rules.new || die "review the new pve-qemu debian/rules before bundling virglrenderer."
    cat debian/rules.new >debian/rules
    rm debian/rules.new
    # The private SONAME has no dpkg owner in the build container. Tell dpkg-shlibdeps
    # which dependency to exclude even if it resolves the absolute RUNPATH first.
    printf '\nlibvirglrenderer 1 libvirglrenderer1\n' >>debian/shlibs.local
    sed -i "/^Package: pve-qemu-kvm\$/a XB-Guesthouse-Virgl: 1.3.0 amd $VIRGL_COMMIT" debian/control
}

check_private_virgl() {
    [ "$(dpkg-deb -f "$1" Guesthouse-Virgl)" = "1.3.0 amd $VIRGL_COMMIT" ] ||
        die "the package lost its virglrenderer source information."
    depends=$(dpkg-deb -f "$1" Depends)
    case $depends in
        *libvirglrenderer*) die "the package depends on the system virglrenderer." ;;
        *libdrm-amdgpu1*) ;;
        *) die "the private renderer's libdrm-amdgpu1 dependency is missing." ;;
    esac
    files=$(find /tmp/gpupv-check -name 'libvirglrenderer.so*')
    [ "$files" = "/tmp/gpupv-check$VIRGL_LIB" ] && [ ! -L "$files" ] && grep -aq amdgpu_ccmd "$files" ||
        die "expected a single private AMD library in the package."
    # Test the stripped copy from the package at its absolute RUNPATH, with Debian's
    # system library still present and no LD_LIBRARY_PATH to override the search.
    install -m644 "$files" "$VIRGL_LIB"
    unset LD_LIBRARY_PATH
    readelf -d "$2" | grep -F '(RUNPATH)' | grep -F "[$VIRGL_DIR]" >/dev/null ||
        die "QEMU lacks the private RUNPATH."
    ldd "$2" | grep -F "libvirglrenderer.so.1 => $VIRGL_LIB (" >/dev/null ||
        die "QEMU does not load its private virglrenderer."
    check_private_devices "$2"
}

check_private_devices() {
    properties=$("$1" -device virtio-vga-gl,help)
    for property in drm_native_context blob hostmem; do
        say "$properties" | grep -E "^[[:space:]]*$property=" >/dev/null ||
            die "virtio-vga-gl lacks $property."
    done
    # Older GPU-PV builds listed both devices but rejected setup-vm.sh's owner=.
    for device in gpupv-global gpupv-vgpu; do
        "$1" -device "$device,help" | grep -E '^[[:space:]]*owner=' >/dev/null ||
            die "$device lacks owner."
    done
}
