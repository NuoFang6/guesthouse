#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Stages a standalone macOS swtpm binary and its non-system shared libraries (such as libtpms
# and OpenSSL) into a helpers folder laid out for mac/nightly.sh --helpers:
#
#   swtpm                 goes to Contents/Helpers/swtpm
#   Frameworks/           relocated non-system dylibs (found via @loader_path/../Frameworks and
#                         @loader_path/Frameworks)
#   Resources/swtpm/      SOURCE.txt and package licences
#
#   sh mac/build-swtpm.sh [--helpers FOLDER] [--swtpm PATH] [--optional]
#
#   --helpers FOLDER  target helpers staging folder (default: target/mac-helpers)
#   --swtpm PATH      explicit path to swtpm binary (default: GUESTHOUSE_SWTPM, PATH, Homebrew)
#   --optional        exit 0 with a notice when swtpm is not installed on this host
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
out=$repo/target/mac-helpers
swtpm_src=${GUESTHOUSE_SWTPM:-}
optional=no

while [ $# -gt 0 ]; do
    case $1 in
        --helpers) out=${2:?--helpers wants a folder}; shift 2 ;;
        --swtpm) swtpm_src=${2:?--swtpm wants a binary path}; shift 2 ;;
        --optional) optional=yes; shift ;;
        -h | --help) sed -n '3,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) printf 'build-swtpm.sh: unknown argument %s\n' "$1" >&2; exit 2 ;;
    esac
done

case $out in /*) ;; *) out=$PWD/$out ;; esac
if [ -n "$swtpm_src" ]; then
    case $swtpm_src in /*) ;; *) swtpm_src=$PWD/$swtpm_src ;; esac
fi

[ "$(uname -s)" = Darwin ] || { echo "build-swtpm.sh: swtpm bundling runs on macOS only" >&2; exit 1; }
for tool in otool install_name_tool codesign python3; do
    command -v "$tool" >/dev/null 2>&1 || { printf 'build-swtpm.sh: %s is missing\n' "$tool" >&2; exit 1; }
done

if [ -z "$swtpm_src" ]; then
    if found=$(command -v swtpm 2>/dev/null); then
        swtpm_src=$found
    else
        for candidate in /opt/homebrew/bin/swtpm /usr/local/bin/swtpm; do
            if [ -x "$candidate" ]; then
                swtpm_src=$candidate
                break
            fi
        done
    fi
fi

if [ -z "$swtpm_src" ] || [ ! -x "$swtpm_src" ]; then
    if [ "$optional" = yes ]; then
        echo "build-swtpm.sh: swtpm not found; skipping (install with: brew install swtpm)"
        exit 0
    fi
    echo "build-swtpm.sh: swtpm not found (install with: brew install swtpm, or pass --swtpm PATH)" >&2
    exit 1
fi

swtpm_real=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$swtpm_src")
if ! file -b "$swtpm_real" | grep -q 'Mach-O.*arm64'; then
    printf 'build-swtpm.sh: %s is not an arm64 Mach-O executable\n' "$swtpm_real" >&2
    exit 1
fi

work=$(mktemp -d)
cleanup() {
    rm -rf "$work"
}
trap cleanup EXIT INT TERM HUP

helpers=$out
frameworks=$helpers/Frameworks
mkdir -p "$helpers" "$frameworks"
staged=$helpers/swtpm
cp "$swtpm_real" "$staged"
chmod u+w,a+x "$staged"

is_system() {
    case $1 in
        /usr/lib/* | /System/*) return 0 ;;
        *) return 1 ;;
    esac
}

resolve_ref() {
    origin=$1
    ref=$2
    case $ref in
        @loader_path/*)
            printf '%s\n' "$(dirname "$origin")/${ref#@loader_path/}"
            ;;
        @executable_path/*)
            printf '%s\n' "$(dirname "$swtpm_real")/${ref#@executable_path/}"
            ;;
        @rpath/*)
            leaf=${ref#@rpath/}
            while IFS= read -r dir; do
                [ -n "$dir" ] || continue
                case $dir in
                    @loader_path*) dir=$(dirname "$origin")${dir#@loader_path} ;;
                    @executable_path*) dir=$(dirname "$swtpm_real")${dir#@executable_path} ;;
                esac
                if [ -f "$dir/$leaf" ]; then
                    printf '%s\n' "$dir/$leaf"
                    return 0
                fi
            done <<EOF
$(dirname "$origin")
$(otool -l "$origin" | awk '/LC_RPATH/ { r = 1 } r && /path / { print $2; r = 0 }')
/opt/homebrew/lib
/usr/local/lib
EOF
            printf 'build-swtpm.sh: %s, needed by %s, was not found\n' "$ref" "$origin" >&2
            exit 1
            ;;
        *)
            printf '%s\n' "$ref"
            ;;
    esac
}

bundle_deps() {
    file=$1
    origin=$2
    prefix=$3
    otool -L "$file" | tail -n +2 | awk '{ print $1 }' | while IFS= read -r ref; do
        [ -n "$ref" ] || continue
        is_system "$ref" && continue
        real_ref=$(resolve_ref "$origin" "$ref")
        real=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$real_ref")
        name=$(basename "$ref")
        [ "$name" = "$(basename "$file")" ] && continue
        if [ ! -f "$frameworks/$name" ]; then
            cp "$real" "$frameworks/$name"
            printf '%s\t%s\n' "$name" "$real" >>"$work/copied.txt"
            chmod u+w "$frameworks/$name"
            install_name_tool -id "@rpath/$name" "$frameworks/$name" 2>/dev/null
            (bundle_deps "$frameworks/$name" "$real" "@loader_path")
        fi
        install_name_tool -change "$ref" "$prefix/$name" "$file" 2>/dev/null
    done
}

: >"$work/copied.txt"
bundle_deps "$staged" "$swtpm_real" "@rpath"

# Remove builder-specific LC_RPATH entries and attach relocatable app/helpers rpaths.
otool -l "$staged" | awk '/LC_RPATH/ { r = 1 } r && /path / { print $2; r = 0 }' | while IFS= read -r rpath; do
    [ -n "$rpath" ] || continue
    install_name_tool -delete_rpath "$rpath" "$staged" 2>/dev/null || true
done
install_name_tool -add_rpath @loader_path/../Frameworks -add_rpath @loader_path/Frameworks "$staged" 2>/dev/null

while IFS="$(printf '\t')" read -r name _real; do
    [ -n "$name" ] || continue
    codesign --force -s - "$frameworks/$name" >/dev/null 2>&1
done <"$work/copied.txt"
codesign --force -s - "$staged" >/dev/null 2>&1

# Verify no non-system external dylib references remain on swtpm or the dylibs copied for it.
check_list=$work/check_list.txt
printf '%s\n' "$staged" >"$check_list"
while IFS="$(printf '\t')" read -r name _real; do
    [ -n "$name" ] || continue
    printf '%s\n' "$frameworks/$name" >>"$check_list"
done <"$work/copied.txt"

left=$(while IFS= read -r target; do
    otool -L "$target" | tail -n +2 | awk '{ print $1 }'
done <"$check_list" | grep -v -e '^/usr/lib/' -e '^/System/' -e '^@loader_path/' -e '^@rpath/' || true)
[ -z "$left" ] || { printf 'build-swtpm.sh: unresolved external library references:\n%s\n' "$left" >&2; exit 1; }

version_line=$("$staged" --version 2>&1 | head -n 1 || true)
[ -n "$version_line" ] || { echo "build-swtpm.sh: staged swtpm failed --version smoke check" >&2; exit 1; }

# Record source metadata and copy available package license files.
meta=$helpers/Resources/swtpm
mkdir -p "$meta/licences"
swtpm_pkg=$(dirname "$(dirname "$swtpm_real")")
for notice in "$swtpm_pkg"/COPYING* "$swtpm_pkg"/LICENSE* "$swtpm_pkg"/LICENCE*; do
    [ -f "$notice" ] || continue
    cp "$notice" "$meta/licences/"
done
while IFS="$(printf '\t')" read -r name real; do
    [ -n "$name" ] || continue
    pkg=$(dirname "$(dirname "$real")")
    for notice in "$pkg"/COPYING* "$pkg"/LICENSE* "$pkg"/LICENCE* "$pkg"/LGPL* "$pkg"/GPL*; do
        [ -f "$notice" ] || continue
        mkdir -p "$meta/licences/$name"
        cp "$notice" "$meta/licences/$name/"
    done
done <"$work/copied.txt"

{
    printf 'swtpm staged by mac/build-swtpm.sh: %s\n' "$version_line"
    echo "Bundled libraries in Frameworks/:"
    if [ -s "$work/copied.txt" ]; then
        while IFS="$(printf '\t')" read -r name real; do
            pkg=$(dirname "$(dirname "$real")")
            printf '  %s (%s %s)\n' "$name" "$(basename "$(dirname "$pkg")")" "$(basename "$pkg")"
        done <"$work/copied.txt"
    else
        echo "  (none; statically linked against non-system dependencies)"
    fi
} >"$meta/SOURCE.txt"

printf 'done: %s (%s)\n' "$staged" "$version_line"
