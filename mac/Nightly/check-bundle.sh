#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Checks an app that mac/nightly.sh made with --helpers: that what the app runs is inside it, signed as
# it should be, and starts. It looks at the app, or at the app inside a disk image, and changes nothing.
#
#   sh mac/Nightly/check-bundle.sh APP_OR_DMG [--lookup]
#
# It checks that
#   - Contents/Helpers has guesthouse-vmm, guesthouse-kosm-helper, guesthouse-fsd,
#     guesthouse-pvg-host with libkosm_host.dylib beside it, rmhost, guesthouse-screen,
#     guesthouse-vdec and guesthouse-share (and no qemu-system-aarch64 unless
#     GUESTHOUSE_EXPECT_QEMU=1), and Contents/Resources/firmware has the EDK2 firmware and
#     kosmfb.rom;
#   - codesign --verify --deep --strict passes, every Mach-O file has the hardened runtime and all have
#     the identity the app has (the Team ID, or ad hoc together), so library validation lets helpers
#     load their bundled libraries;
#   - guesthouse-vmm has the hypervisor entitlement and nothing else, carries identifier
#     com.ruxn.guesthouse.vmm, guesthouse-kosm-helper carries identifier
#     com.ruxn.guesthouse.kosm-helper with hardened runtime and zero entitlements, and the graphics
#     process, guesthouse-fsd, rmhost, guesthouse-vdec and guesthouse-share have no entitlements
#     (if qemu-system-aarch64 is present, its entitlement and -device help checks still run);
#   - guesthouse-vmm prints its version, and the graphics process says --frames and carries its own
#     identity (mac/pvg-host/Info.plist), by which Metal keeps its cache;
#   - guesthouse-vdec is the decoder that confines itself (mac/vdec), not the plain one vdec/build.sh
#     makes: it says the plain one's usage line, and, given a socket that listens, connects to it from
#     inside its sandbox even with GUESTHOUSE_JAIL=off. Nothing is decoded;
#   - with GUESTHOUSE_WINDOWS_APP_HELPER set, the app contains the same Windows ARM64 executable;
#   - if ruxn-mcp is in Contents/Helpers, it has no entitlements and says its version;
#   - with --lookup, the app's own lookup (the core's tools and firmware search, the one the app calls)
#     finds all of it inside the bundle.
set -eu

target=${1:?usage: check-bundle.sh APP_OR_DMG [--lookup]}
lookup=no
[ "${2:-}" != --lookup ] || lookup=yes
here=$(cd "$(dirname "$0")" && pwd)
mount=
cleanup() {
    status=$?
    if [ -n "$mount" ]; then hdiutil detach -quiet "$mount" >/dev/null 2>&1 || true; rmdir "$mount" 2>/dev/null || true; fi
    exit "$status"
}
trap cleanup EXIT INT TERM HUP
case $target in
    *.dmg)
        mount=$(mktemp -d)
        hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mount" "$target"
        app=$mount/Guesthouse.app
        ;;
    *) app=$target ;;
esac
[ -d "$app/Contents" ] || { echo "check-bundle.sh: $app is not an app" >&2; exit 1; }

failed=0
check() { # DESCRIPTION, then a command
    description=$1
    shift
    if "$@" >/dev/null 2>&1; then echo "ok: $description"; else echo "FAIL: $description"; failed=1; fi
}
helpers=$app/Contents/Helpers
qemu=$helpers/qemu-system-aarch64
vmm=$helpers/guesthouse-vmm

if [ -n "${GUESTHOUSE_WINDOWS_APP_HELPER:-}" ]; then
    osmose=$app/Contents/Resources/GuesthouseOsmose.exe
    check "Osmose is a Windows ARM64 executable" sh -c 'file -b "$1" | grep -Eiq "PE32[+].*(aarch64|arm64)"' sh "$osmose"
    check "Osmose matches the Windows build" cmp "$GUESTHOUSE_WINDOWS_APP_HELPER" "$osmose"
fi

for program in guesthouse-vmm guesthouse-kosm-helper guesthouse-fsd guesthouse-pvg-host rmhost guesthouse-screen guesthouse-vdec guesthouse-share; do
    check "$program is in Contents/Helpers" test -x "$helpers/$program"
done
if [ "${GUESTHOUSE_EXPECT_QEMU:-0}" = 1 ]; then
    check "qemu-system-aarch64 is in Contents/Helpers" test -x "$qemu"
else
    check "qemu-system-aarch64 is not bundled in Contents/Helpers" test ! -e "$qemu"
fi
for program in guesthouse-vmm guesthouse-kosm-helper guesthouse-fsd guesthouse-vdec guesthouse-share; do
    check "$program is an arm64 Mach-O" sh -c 'file -b "$1" | grep -q "Mach-O.*arm64"' sh "$helpers/$program"
done
# The graphics process loads Kosmodrom from beside itself and serves no machine without it.
check "libkosm_host.dylib is beside guesthouse-pvg-host, an arm64 library" \
    sh -c 'file -b "$1" | grep -q "Mach-O.*dynamically linked shared library.*arm64"' sh "$helpers/libkosm_host.dylib"
check "main executable is arm64 Mach-O without SwiftUI" sh -c '
    bin="$1/Contents/MacOS/Guesthouse"
    test -x "$bin" && file -b "$bin" | grep -q "Mach-O.*arm64" && ! otool -L "$bin" | grep -q "SwiftUI"
' sh "$app"
check "standalone firmware is in Contents/Resources/firmware" sh -c '
    test -s "$1/edk2-aarch64-code.fd" && (test -s "$1/edk2-arm-vars.fd" || test -s "$1/edk2-aarch64-vars.fd")
' sh "$app/Contents/Resources/firmware"
rom_path=
if [ -s "$app/Contents/Resources/firmware/kosmfb.rom" ]; then
    rom_path=$app/Contents/Resources/firmware/kosmfb.rom
elif [ -s "$app/Contents/Resources/qemu/kosmfb.rom" ]; then
    rom_path=$app/Contents/Resources/qemu/kosmfb.rom
fi
check "the framebuffer option ROM is bundled, a whole number of 16 KiB" sh -c '
    test -n "$1" && test -s "$1" && test "$(( $(wc -c <"$1") % 16384 ))" -eq 0
' sh "$rom_path"
if [ -e "$qemu" ]; then
    check "QEMU's firmware is in Contents/Resources/qemu" test -s "$app/Contents/Resources/qemu/edk2-aarch64-code.fd" -a -s "$app/Contents/Resources/qemu/edk2-aarch64-vars.fd"
    check "the libraries QEMU loads are in Contents/Frameworks" test -n "$(ls "$app/Contents/Frameworks" 2>/dev/null)"
    check "the notice and the licences are in the app" test -s "$app/Contents/Resources/NOTICE.txt" -a -s "$app/Contents/Resources/licences/Guesthouse-License.txt" -a -d "$app/Contents/Resources/qemu/licences"
else
    check "the notice and the licences are in the app" test -s "$app/Contents/Resources/NOTICE.txt" -a -s "$app/Contents/Resources/licences/Guesthouse-License.txt"
fi
check "codesign --verify --deep --strict" codesign --verify --deep --strict "$app"

# Every Mach-O file: the hardened runtime, and one identity. Ad hoc has no team, so the signature's
# kind is compared then.
identity_of() { codesign -dv "$1" 2>&1 | sed -n 's/^TeamIdentifier=//p; s/^Signature=//p' | tr '\n' ' '; }
app_identity=$(identity_of "$app")
find "$app" -type f | while IFS= read -r file; do
    file -b "$file" | grep -q 'Mach-O' || continue
    flags=$(codesign -dv "$file" 2>&1 | sed -n 's/^CodeDirectory.*flags=\(0x[0-9a-f]*\)(\(.*\)).*/\2/p')
    case $flags in *runtime*) ;; *) echo "FAIL: no hardened runtime on ${file#"$app"/}"; exit 1 ;; esac
    [ "$(identity_of "$file")" = "$app_identity" ] || { echo "FAIL: ${file#"$app"/} is signed by another identity"; exit 1; }
done && echo "ok: every Mach-O file has the hardened runtime and the app's identity" || failed=1

entitlements_of() { codesign -d --entitlements - --xml "$1" 2>/dev/null | tr -d ' \n\t'; }
if [ -e "$qemu" ]; then
    case $(entitlements_of "$qemu") in
        *"<key>com.apple.security.hypervisor</key><true/>"*) echo "ok: QEMU has the hypervisor entitlement" ;;
        *) echo "FAIL: QEMU lacks the hypervisor entitlement"; failed=1 ;;
    esac
    # An ad hoc build has no team, so its QEMU also has the entitlement that lets it load the bundle's
    # libraries; a build signed by a team must not have it.
    allowed='com.apple.security.hypervisor'
    case $app_identity in adhoc*) allowed="$allowed\\|com.apple.security.cs.disable-library-validation" ;; esac
    other=$(entitlements_of "$qemu" | grep -o '<key>[^<]*</key>' | grep -vc "$allowed" || true)
    [ "$other" = 0 ] && echo "ok: QEMU has no other entitlement" || { echo "FAIL: QEMU has $other other entitlements"; failed=1; }
fi
case $(entitlements_of "$vmm") in
    *"<key>com.apple.security.hypervisor</key><true/>"*) echo "ok: guesthouse-vmm has the hypervisor entitlement" ;;
    *) echo "FAIL: guesthouse-vmm lacks the hypervisor entitlement"; failed=1 ;;
esac
vmm_other=$(entitlements_of "$vmm" | grep -o '<key>[^<]*</key>' | grep -vc 'com.apple.security.hypervisor' || true)
[ "$vmm_other" = 0 ] && echo "ok: guesthouse-vmm has no other entitlement" || { echo "FAIL: guesthouse-vmm has $vmm_other other entitlements"; failed=1; }
check "guesthouse-vmm has its own identity" sh -c 'codesign -dv "$1" 2>&1 | grep -q "^Identifier=com.ruxn.guesthouse.vmm$"' sh "$vmm"
kosm_helper=$helpers/guesthouse-kosm-helper
if [ -e "$kosm_helper" ]; then
    check "guesthouse-kosm-helper is an executable arm64 Mach-O" \
        sh -c 'test -x "$1" && file -b "$1" | grep -q "Mach-O.*arm64"' sh "$kosm_helper"
    check "guesthouse-kosm-helper signature is valid with hardened runtime" sh -c '
        codesign --verify --strict "$1" \
            && codesign -dv "$1" 2>&1 | sed -n "s/^CodeDirectory.*flags=0x[0-9a-f]*(\(.*\)).*/\1/p" | grep -q "runtime"
    ' sh "$kosm_helper"
    check "guesthouse-kosm-helper has its own identity" \
        sh -c 'codesign -dv "$1" 2>&1 | grep -q "^Identifier=com.ruxn.guesthouse.kosm-helper$"' sh "$kosm_helper"
    kosm_ent=$(entitlements_of "$kosm_helper" | grep -o '<key>[^<]*</key>' || true)
    if [ -z "$kosm_ent" ]; then
        echo "ok: guesthouse-kosm-helper has zero entitlements"
    else
        echo "FAIL: guesthouse-kosm-helper has entitlements ($kosm_ent)"; failed=1
    fi
else
    echo "FAIL: guesthouse-kosm-helper is missing from Contents/Helpers"; failed=1
fi
# Only guesthouse-vmm (and fallback qemu-system-aarch64) may carry com.apple.security.hypervisor.
for helper in "$helpers"/*; do
    [ -f "$helper" ] || continue
    file -b "$helper" | grep -q 'Mach-O' || continue
    case $(basename "$helper") in
        guesthouse-vmm | qemu-system-aarch64) continue ;;
    esac
    case $(entitlements_of "$helper") in
        *"com.apple.security.hypervisor"*)
            echo "FAIL: $(basename "$helper") must not carry com.apple.security.hypervisor"
            failed=1
            ;;
    esac
done
case $app_identity in
    adhoc*)
        pvg_other=$(entitlements_of "$helpers/guesthouse-pvg-host" | grep -o '<key>[^<]*</key>' | grep -vc 'com.apple.security.cs.disable-library-validation' || true)
        [ "$pvg_other" = 0 ] && echo "ok: guesthouse-pvg-host has only the adhoc library-validation entitlement" || { echo "FAIL: guesthouse-pvg-host has unexpected entitlements"; failed=1; }
        ;;
    *)
        if [ -z "$(entitlements_of "$helpers/guesthouse-pvg-host" | grep -o '<key>[^<]*</key>' || true)" ]; then
            echo "ok: guesthouse-pvg-host has no entitlements"
        else
            echo "FAIL: guesthouse-pvg-host has entitlements"; failed=1
        fi
        ;;
esac
if [ -z "$(entitlements_of "$helpers/rmhost" | grep -o '<key>[^<]*</key>' || true)" ]; then
    echo "ok: rmhost has no entitlements"
else
    echo "FAIL: rmhost has entitlements"; failed=1
fi
for program in guesthouse-fsd guesthouse-vdec guesthouse-share; do
    if [ ! -e "$helpers/$program" ]; then
        echo "FAIL: $program is not there to look at its entitlements"; failed=1
    elif [ -z "$(entitlements_of "$helpers/$program" | grep -o '<key>[^<]*</key>' || true)" ]; then
        echo "ok: $program has no entitlements"
    else
        echo "FAIL: $program has entitlements"; failed=1
    fi
done
screen_ent=$(entitlements_of "$helpers/guesthouse-screen")
case "$screen_ent" in
    *'<key>com.apple.security.device.audio-input</key><true/>'*) ;;
    *) echo "FAIL: guesthouse-screen lacks audio input"; failed=1 ;;
esac
case "$screen_ent" in
    *'<key>com.apple.security.device.camera</key><true/>'*) ;;
    *) echo "FAIL: guesthouse-screen lacks camera access"; failed=1 ;;
esac
check "the app describes running VM playback adjustment" plutil -extract NSAudioCaptureUsageDescription raw -o /dev/null "$app/Contents/Info.plist"
check "the viewer describes running VM playback adjustment" sh -c 'launchctl plist __TEXT,__info_plist "$1" | grep -q NSAudioCaptureUsageDescription' sh "$helpers/guesthouse-screen"
check "the app describes microphone access" plutil -extract NSMicrophoneUsageDescription raw -o /dev/null "$app/Contents/Info.plist"
check "the screen viewer describes microphone access" sh -c 'launchctl plist __TEXT,__info_plist "$1" | grep -q NSMicrophoneUsageDescription' sh "$helpers/guesthouse-screen"
check "the app describes camera access" plutil -extract NSCameraUsageDescription raw -o /dev/null "$app/Contents/Info.plist"
check "the screen viewer describes camera access" sh -c 'launchctl plist __TEXT,__info_plist "$1" | grep -q NSCameraUsageDescription' sh "$helpers/guesthouse-screen"
[ "$(echo "$screen_ent" | grep -o '<key>[^<]*</key>' | wc -l)" -eq 2 ] || {
    echo "FAIL: guesthouse-screen has unexpected entitlements"; failed=1;
}
check "guesthouse-screen has its own identity" sh -c 'codesign -dv "$1" 2>&1 | grep -q "^Identifier=com.ruxn.guesthouse.screen$"' sh "$helpers/guesthouse-screen"

if [ -e "$qemu" ]; then
    check "the bundled QEMU starts and has the pvg-fwd device" sh -c '"$1" -device help | grep -q "\"pvg-fwd\""' sh "$qemu"
fi
check "guesthouse-vmm says its version" sh -c '"$1" --version | grep -q "^guesthouse-vmm "' sh "$vmm"
check "the graphics process says --frames" sh -c '"$1" 2>&1 | grep -q -- --frames' sh "$helpers/guesthouse-pvg-host"
check "the graphics process has its own identity (Info.plist in the program)" sh -c 'codesign -dv "$1" 2>&1 | grep -q "^Identifier=com.ruxn.guesthouse.pvg-host$"' sh "$helpers/guesthouse-pvg-host"
check "guesthouse-vdec says the decoder's usage line, byte for byte" sh -c '
    said=$("$1" 2>&1); status=$?
    [ "$status" = 2 ] && [ "$said" = "usage: $1 --socket /path/to/vdec.sock" ]' sh "$helpers/guesthouse-vdec"
# The decoder connects only once it has entered its sandbox, so the connection
# is the moment to ask the system, by the call the decoder's own test asks it with. No sleeping, and
# no frame: the socket never says a word. The plain decoder connects too, but unconfined and silent.
confines='
import ctypes, os, socket, subprocess, sys, tempfile
program = sys.argv[1]
check = ctypes.CDLL(None).sandbox_check
check.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int)
folder = tempfile.mkdtemp(prefix="gh-vdec.", dir="/tmp")
path = os.path.join(folder, "vdec.sock")
try:
    for off in (False, True):
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(path)
        listener.listen(1)
        listener.settimeout(5)
        env = {k: v for k, v in os.environ.items() if k != "GUESTHOUSE_JAIL"}
        if off:
            env["GUESTHOUSE_JAIL"] = "off"
        child = subprocess.Popen([program, "--socket", path], env=env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            listener.accept()[0].close()
            confined = check(child.pid, None, 0)
        except OSError:
            confined = None
        child.kill()
        said = child.communicate()[1].decode(errors="replace")
        listener.close()
        os.unlink(path)
        if confined is None:
            sys.exit("it did not connect within 5 s")
        if confined != 1 or "without a sandbox" in said:
            sys.exit("it connected from outside a sandbox: " + (said.strip().splitlines() or ["silent"])[0])
finally:
    os.rmdir(folder)
'
if [ ! -x "$helpers/guesthouse-vdec" ]; then
    echo "FAIL: guesthouse-vdec is not there to see that it confines itself"; failed=1
elif why=$(python3 -I -c "$confines" "$helpers/guesthouse-vdec" 2>&1); then
    echo "ok: guesthouse-vdec connects from its sandbox even with GUESTHOUSE_JAIL=off"
else
    echo "FAIL: guesthouse-vdec is not the decoder that confines itself: $why"; failed=1
fi
check "rmhost says what it is" sh -c '"$1" 2>&1 | grep -qi rmhost' sh "$helpers/rmhost"
if [ -e "$helpers/swtpm" ]; then
    check "swtpm is executable and an arm64 Mach-O" sh -c 'test -x "$1" && file -b "$1" | grep -q "Mach-O.*arm64"' sh "$helpers/swtpm"
    case $app_identity in
        adhoc*)
            swtpm_other=$(entitlements_of "$helpers/swtpm" | grep -o '<key>[^<]*</key>' | grep -vc 'com.apple.security.cs.disable-library-validation' || true)
            [ "$swtpm_other" = 0 ] && echo "ok: swtpm has no unexpected entitlements" || { echo "FAIL: swtpm has unexpected entitlements"; failed=1; }
            ;;
        *)
            if [ -z "$(entitlements_of "$helpers/swtpm" | grep -o '<key>[^<]*</key>' || true)" ]; then
                echo "ok: swtpm has no entitlements"
            else
                echo "FAIL: swtpm has entitlements"; failed=1
            fi
            ;;
    esac
    check "swtpm prints its version" sh -c '"$1" --version | grep -qi "TPM emulator"' sh "$helpers/swtpm"
fi
if [ -e "$helpers/ruxn-mcp" ]; then
    if [ -z "$(entitlements_of "$helpers/ruxn-mcp" | grep -o '<key>[^<]*</key>' || true)" ]; then
        echo "ok: ruxn-mcp has no entitlements"
    else
        echo "FAIL: ruxn-mcp has entitlements"; failed=1
    fi
    check "ruxn-mcp says its version" sh -c '"$1" --version | grep -q "^ruxn-mcp "' sh "$helpers/ruxn-mcp"
fi

if [ "$lookup" = yes ]; then
    repo=$(cd "$here/../.." && pwd)
    [ -f "$repo/Cargo.toml" ] || repo=$(cd "$here/../../.." && pwd)
    check "the app's own lookup finds the helpers and the firmware inside the bundle" \
        env GUESTHOUSE_BUNDLE_APP="$app" cargo test --manifest-path "$repo/Cargo.toml" -p guesthouse-host-mac --test bundle_lookup
fi
[ "$failed" = 0 ] || { echo "check-bundle.sh: something is wrong with $app"; exit 1; }
echo "check-bundle.sh: all fine"
