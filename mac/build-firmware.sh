#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Stages ARM64 EDK2 UEFI firmware (edk2-aarch64-code.fd and edk2-arm-vars.fd, plus optional
# edk2-aarch64-secure-code.fd) into a helpers/bundle Resources folder without requiring
# qemu/mac/build.sh. Verifies SHA-256 digests when expected hashes are provided and records
# SHA256SUMS and SOURCE.txt beside the staged firmware.
#
#   sh mac/build-firmware.sh [--helpers FOLDER] [--out FOLDER] [--from DIR]
#       [--code FILE] [--vars FILE] [--secure-code FILE]
#       [--code-sha256 HEX] [--vars-sha256 HEX] [--secure-code-sha256 HEX]
#       [--compat-qemu-dir]
#
#   --helpers FOLDER       stage into FOLDER/Resources/firmware (default: target/mac-helpers)
#   --out FOLDER           stage directly into FOLDER instead of FOLDER/Resources/firmware
#   --from DIR             search DIR first for firmware images (or set GUESTHOUSE_FIRMWARE_SRC)
#   --code FILE            explicit edk2-aarch64-code.fd (or .bz2) path (env: GUESTHOUSE_FIRMWARE_CODE)
#   --vars FILE            explicit edk2-arm-vars.fd / edk2-aarch64-vars.fd (or .bz2) path
#                          (env: GUESTHOUSE_FIRMWARE_VARS)
#   --secure-code FILE     optional edk2-aarch64-secure-code.fd (or .bz2) path
#                          (env: GUESTHOUSE_FIRMWARE_SECURE_CODE)
#   --code-sha256 HEX      expected SHA-256 of uncompressed edk2-aarch64-code.fd
#                          (env: GUESTHOUSE_FIRMWARE_CODE_SHA256)
#   --vars-sha256 HEX      expected SHA-256 of uncompressed edk2-arm-vars.fd
#                          (env: GUESTHOUSE_FIRMWARE_VARS_SHA256)
#   --secure-code-sha256 HEX
#                          expected SHA-256 of uncompressed edk2-aarch64-secure-code.fd
#                          (env: GUESTHOUSE_FIRMWARE_SECURE_CODE_SHA256)
#   --compat-qemu-dir      with --helpers, also mirror code/vars into FOLDER/Resources/qemu
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
helpers=$repo/target/mac-helpers
out=
from_dir=${GUESTHOUSE_FIRMWARE_SRC:-}
code_src=${GUESTHOUSE_FIRMWARE_CODE:-}
vars_src=${GUESTHOUSE_FIRMWARE_VARS:-}
secure_src=${GUESTHOUSE_FIRMWARE_SECURE_CODE:-}
code_sha=${GUESTHOUSE_FIRMWARE_CODE_SHA256:-}
vars_sha=${GUESTHOUSE_FIRMWARE_VARS_SHA256:-}
secure_sha=${GUESTHOUSE_FIRMWARE_SECURE_CODE_SHA256:-}
compat_qemu=no

while [ $# -gt 0 ]; do
    case $1 in
        --helpers) helpers=${2:?--helpers wants a folder}; shift 2 ;;
        --out) out=${2:?--out wants a folder}; shift 2 ;;
        --from) from_dir=${2:?--from wants a folder}; shift 2 ;;
        --code) code_src=${2:?--code wants a file}; shift 2 ;;
        --vars) vars_src=${2:?--vars wants a file}; shift 2 ;;
        --secure-code) secure_src=${2:?--secure-code wants a file}; shift 2 ;;
        --code-sha256) code_sha=${2:?--code-sha256 wants a 64-hex digest}; shift 2 ;;
        --vars-sha256) vars_sha=${2:?--vars-sha256 wants a 64-hex digest}; shift 2 ;;
        --secure-code-sha256) secure_sha=${2:?--secure-code-sha256 wants a 64-hex digest}; shift 2 ;;
        --compat-qemu-dir) compat_qemu=yes; shift ;;
        -h | --help) sed -n '3,28p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) printf 'build-firmware.sh: unknown argument %s\n' "$1" >&2; exit 2 ;;
    esac
done

abs_path() {
    case $1 in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s\n' "$PWD/$1" ;;
    esac
}

helpers=$(abs_path "$helpers")
if [ -n "$out" ]; then
    dest=$(abs_path "$out")
else
    dest=$helpers/Resources/firmware
fi
[ -z "$from_dir" ] || from_dir=$(abs_path "$from_dir")
[ -z "$code_src" ] || code_src=$(abs_path "$code_src")
[ -z "$vars_src" ] || vars_src=$(abs_path "$vars_src")
[ -z "$secure_src" ] || secure_src=$(abs_path "$secure_src")

command -v shasum >/dev/null 2>&1 || { echo "build-firmware.sh: shasum is missing" >&2; exit 1; }

validate_sha_arg() {
    label=$1
    value=$2
    [ -z "$value" ] && return 0
    lower=$(printf '%s' "$value" | tr 'A-F' 'a-f')
    if ! printf '%s' "$lower" | grep -Eqx '[0-9a-f]{64}'; then
        printf 'build-firmware.sh: invalid %s SHA-256 digest: %s\n' "$label" "$value" >&2
        exit 2
    fi
}

validate_sha_arg "code" "$code_sha"
validate_sha_arg "vars" "$vars_sha"
validate_sha_arg "secure-code" "$secure_sha"

# Find the first existing raw or .bz2 file matching any candidate name in a directory.
find_in_dir() {
    dir=$1
    shift
    [ -d "$dir" ] || return 1
    for candidate in "$@"; do
        if [ -f "$dir/$candidate" ]; then
            printf '%s\n' "$dir/$candidate"
            return 0
        fi
        if [ -f "$dir/$candidate.bz2" ]; then
            printf '%s\n' "$dir/$candidate.bz2"
            return 0
        fi
    done
    return 1
}

search_dirs() {
    for dir in \
        "$from_dir" \
        "${GUESTHOUSE_FIRMWARE_DIR:-}" \
        "$repo/target/firmware-cache" \
        "$repo/mac/build/firmware" \
        "$repo/target/qemu-mac/build/pc-bios" \
        "$repo/target/qemu-mac/qemu/pc-bios" \
        "$repo/target/mac-helpers/Resources/qemu" \
        "/opt/homebrew/share/qemu" \
        "/usr/local/share/qemu" \
        "/usr/share/qemu" \
        "/usr/share/AAVMF"; do
        if [ -n "$dir" ] && [ -d "$dir" ]; then
            printf '%s\n' "$dir"
        fi
    done
}

if [ -z "$code_src" ]; then
    while IFS= read -r dir; do
        [ -n "$dir" ] || continue
        if found=$(find_in_dir "$dir" edk2-aarch64-code.fd QEMU_EFI.fd); then
            code_src=$found
            break
        fi
    done <<EOF
$(search_dirs)
EOF
fi

if [ -z "$vars_src" ]; then
    while IFS= read -r dir; do
        [ -n "$dir" ] || continue
        if found=$(find_in_dir "$dir" edk2-arm-vars.fd edk2-aarch64-vars.fd QEMU_VARS.fd); then
            vars_src=$found
            break
        fi
    done <<EOF
$(search_dirs)
EOF
fi

if [ -z "$secure_src" ]; then
    while IFS= read -r dir; do
        [ -n "$dir" ] || continue
        if found=$(find_in_dir "$dir" edk2-aarch64-secure-code.fd); then
            secure_src=$found
            break
        fi
    done <<EOF
$(search_dirs)
EOF
fi

[ -n "$code_src" ] && [ -f "$code_src" ] || {
    echo "build-firmware.sh: edk2-aarch64-code.fd not found (pass --from DIR or --code FILE)" >&2
    exit 1
}
[ -n "$vars_src" ] && [ -f "$vars_src" ] || {
    echo "build-firmware.sh: edk2-arm-vars.fd not found (pass --from DIR or --vars FILE)" >&2
    exit 1
}

work=$(mktemp -d)
cleanup() {
    rm -rf "$work"
}
trap cleanup EXIT INT TERM HUP

# Unpack raw or .bz2 image, validate flash alignment, and verify optional SHA-256.
stage_image() {
    src=$1
    dst=$2
    expected_sha=$3
    label=$4
    tmp=$work/$(basename "$dst").tmp

    case $src in
        *.bz2)
            command -v bunzip2 >/dev/null 2>&1 || {
                echo "build-firmware.sh: bunzip2 is missing (needed for $src)" >&2
                exit 1
            }
            bunzip2 -c "$src" >"$tmp"
            ;;
        *)
            cp "$src" "$tmp"
            ;;
    esac

    size=$(wc -c <"$tmp" | tr -d ' ')
    if [ "$size" -eq 0 ] || [ $((size % 4096)) -ne 0 ]; then
        printf 'build-firmware.sh: %s (%s) has invalid size %s bytes (must be non-empty 4 KiB multiple)\n' \
            "$label" "$src" "$size" >&2
        exit 1
    fi

    got=$(shasum -a 256 "$tmp" | awk '{ print $1 }')
    if [ -n "$expected_sha" ]; then
        want=$(printf '%s' "$expected_sha" | tr 'A-F' 'a-f')
        if [ "$got" != "$want" ]; then
            printf 'build-firmware.sh: %s SHA-256 mismatch:\n  expected: %s\n  actual:   %s\n' \
                "$label" "$want" "$got" >&2
            exit 1
        fi
    fi

    chmod 0644 "$tmp"
    mv -f "$tmp" "$dst"
    printf '%s\n' "$got"
}

mkdir -p "$dest"
code_dst=$dest/edk2-aarch64-code.fd
vars_dst=$dest/edk2-arm-vars.fd
code_got=$(stage_image "$code_src" "$code_dst" "$code_sha" "edk2-aarch64-code.fd")
vars_got=$(stage_image "$vars_src" "$vars_dst" "$vars_sha" "edk2-arm-vars.fd")

secure_got=
if [ -n "$secure_src" ] && [ -f "$secure_src" ]; then
    secure_dst=$dest/edk2-aarch64-secure-code.fd
    secure_got=$(stage_image "$secure_src" "$secure_dst" "$secure_sha" "edk2-aarch64-secure-code.fd")
fi

# Copy EDK2 license text when available beside the firmware source.
for lic_candidate in \
    "$(dirname "$code_src")/edk2-licenses.txt" \
    "$(dirname "$code_src")/licences/edk2-licenses.txt"; do
    if [ -f "$lic_candidate" ]; then
        mkdir -p "$dest/licences"
        cp "$lic_candidate" "$dest/licences/edk2-licenses.txt"
        break
    fi
done

{
    printf '%s  edk2-aarch64-code.fd\n' "$code_got"
    printf '%s  edk2-arm-vars.fd\n' "$vars_got"
    if [ -n "$secure_got" ]; then
        printf '%s  edk2-aarch64-secure-code.fd\n' "$secure_got"
    fi
} >"$dest/SHA256SUMS"

{
    echo "ARM64 EDK2 UEFI firmware staged by mac/build-firmware.sh."
    printf '  edk2-aarch64-code.fd: sha256=%s\n' "$code_got"
    printf '  edk2-arm-vars.fd: sha256=%s\n' "$vars_got"
    if [ -n "$secure_got" ]; then
        printf '  edk2-aarch64-secure-code.fd: sha256=%s\n' "$secure_got"
    fi
    if [ -f "$dest/licences/edk2-licenses.txt" ]; then
        echo "Licences are in licences/edk2-licenses.txt."
    fi
} >"$dest/SOURCE.txt"

if [ "$compat_qemu" = yes ] && [ -z "$out" ]; then
    qemu_res=$helpers/Resources/qemu
    mkdir -p "$qemu_res"
    cp "$code_dst" "$qemu_res/edk2-aarch64-code.fd"
    cp "$vars_dst" "$qemu_res/edk2-aarch64-vars.fd"
    if [ -n "$secure_got" ]; then
        cp "$dest/edk2-aarch64-secure-code.fd" "$qemu_res/edk2-aarch64-secure-code.fd"
    fi
fi

printf 'done: %s (code=%s, vars=%s)\n' "$dest" "$code_got" "$vars_got"
