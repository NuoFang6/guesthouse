#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Builds the decoder as a plain program, without its sandbox: the base the benchmark compares with.
# The app's decoder is mac/vdec's cargo program, which mac/build-core.sh builds. The default folder
# is the one mac/nightly.sh --helpers takes, where this one would take that one's place, so give a
# folder of its own.
#
#   sh mac/vdec/build.sh [FOLDER]
set -eu

here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$here/../../target/mac-helpers}
mkdir -p "$out"

xcrun clang -arch arm64 -O2 -Wall -Wextra -Werror -fobjc-arc \
    "$here/guesthouse_vdec.m" \
    -framework Foundation -framework CoreFoundation -framework CoreMedia \
    -framework CoreVideo -framework IOSurface -framework VideoToolbox -lcompression \
    -o "$out/guesthouse-vdec"

codesign --force --options runtime --sign - "$out/guesthouse-vdec"
echo "built $out/guesthouse-vdec"
