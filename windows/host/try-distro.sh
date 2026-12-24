#!/bin/sh
# Sets up a distribution on Guesthouse's own VMM as New Machine makes it, and starts it from its own disk, without the
# installed service, without administrator rights and with no window. For Git Bash on Windows.
#
# Usage: try-distro.sh DISTRO IMAGES TRIAL [MINUTES]
#   DISTRO   ubuntu, fedora, debian or arch
#   IMAGES   a folder that has DISTRO/ with the installer and its publisher's lists, downloaded by hand
#   TRIAL    a new folder, where the machine and trial.log go. They stay there.
#   MINUTES  how long setting it up may take, 60 if it isn't said
# GUESTHOUSE_TEST_FIRMWARE names the folder with the built firmware. GUESTHOUSE_TRIAL_DESKTOP is gnome, plasma, sway or
# hyprland for a machine with a desktop, and GUESTHOUSE_TRIAL_ASKS a script to run in the guest that was set up.
#
# The guest downloads its packages from its distribution's servers. It has 2 GB of memory and 2 processors.
set -eu
distro=$1
images=$(cygpath -am "$2")/$distro
trial=$(cygpath -am "$3")
minutes=${4:-60}
least_free=$((90 * 1000 * 1000 * 1000))
GUESTHOUSE_TEST_FIRMWARE=$(cygpath -am "${GUESTHOUSE_TEST_FIRMWARE:?names no folder}")
export GUESTHOUSE_TEST_FIRMWARE
if [ -n "${GUESTHOUSE_TRIAL_ASKS:-}" ]; then
    GUESTHOUSE_TRIAL_ASKS=$(cygpath -am "$GUESTHOUSE_TRIAL_ASKS")
    export GUESTHOUSE_TRIAL_ASKS
fi
cd "$(dirname "$0")/../.."

if [ -e "$trial" ]; then
    echo "$trial is there already."
    exit 1
fi
free=$(df -B1 --output=avail "$(dirname "$trial")" | tail -n 1 | tr -d ' ')
# As much as a guest and the copy of its installer take.
if [ "$free" -lt $((least_free + 20 * 1000 * 1000 * 1000)) ]; then
    echo "Only $free bytes are free, and 90 GB have to stay."
    exit 1
fi

# The tests run from copies in the trial's folder, so that one can go on building meanwhile and all steps are of one
# version.
program() {
    package=$1
    said=$(cargo test --locked -j 4 -p "$package" --lib --no-run 2>&1) || {
        echo "$said"
        exit 1
    }
    built=$(echo "$said" | sed -n 's/.*Executable unittests src.lib\.rs (\(.*\))$/\1/p' | tr '\\' /)
    cp "$built" "$trial/programs/$package.exe"
}

run() {
    echo "== $2"
    "$trial/programs/$1.exe" --ignored --exact --nocapture "$2" 2>&1 | tee "$trial/step.log"
    cat "$trial/step.log" >> "$trial/test.log"
    # The test's own word, as the pipe has only what tee says, and this step's alone.
    grep -q "^test result: ok. 1 passed" "$trial/step.log"
}

mkdir -p "$trial/iso" "$trial/programs"
cargo build --locked -j 4 -p guesthouse-vmm --bin guesthouse-vmm
cargo build --locked -j 4 -p guesthouse-folders --bin guesthouse-folders
cp target/debug/guesthouse-vmm.exe target/debug/guesthouse-folders.exe "$trial/programs/"
program guesthouse-service
program guesthouse-host-windows
# Nothing reads the image before its checksum and its publisher's signature are checked, by the service's own code.
GUESTHOUSE_TEST_IMAGES=$images
export GUESTHOUSE_TEST_IMAGES
run guesthouse-service fetch::tests::an_installer_downloaded_by_hand_is_the_one_its_publisher_signed
image=$(ls "$images"/*.iso)

# What the files disk takes of it. Windows' own tar reads an ISO with nothing attached.
tar=$(cygpath -u "$SYSTEMROOT")/System32/tar.exe
case $distro in
    ubuntu) parts='.disk/info EFI casper/vmlinuz casper/initrd' ;;
    debian) parts='.disk/info EFI install.amd/vmlinuz install.amd/initrd.gz' ;;
    fedora) parts='EFI images/pxeboot' ;;
    arch) parts='EFI arch/boot/x86_64 loader' ;;
esac
# shellcheck disable=SC2086 # one word for each
"$tar" -xf "$image" -C "$trial/iso" $parts

export GUESTHOUSE_TRIAL="$trial" GUESTHOUSE_TRIAL_IMAGE="$image" GUESTHOUSE_TRIAL_ISO="$trial/iso" \
    GUESTHOUSE_TRIAL_MINUTES="$minutes" GUESTHOUSE_TEST_VMM="$trial/programs/guesthouse-vmm.exe"
tests=windows::native_vmm::tests::distro
run guesthouse-host-windows $tests::a_distribution_is_set_up_on_the_own_vmm
run guesthouse-host-windows $tests::a_distribution_that_was_set_up_starts_from_its_own_disk
run guesthouse-host-windows $tests::a_distribution_that_was_set_up_has_ssh_without_a_network_and_a_shared_folder
du -sm "$trial"/*
