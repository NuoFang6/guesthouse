#!/bin/sh
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Builds and runs the local AppKit Osmose replay (osmose.inc + osmose_hostile.inc) under ASan/UBSan.
set -eu

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
OUT_DIR=${CARGO_TARGET_DIR:-"$ROOT/target"}
mkdir -p "$OUT_DIR"
OUT="$OUT_DIR/replay"

# shellcheck disable=SC2086
xcrun clang ${GH_PROBE:-} ${GH_REPLAY_CFLAGS:-} -Wall -Wextra -Werror -g -O1 -fobjc-arc \
    -fsanitize=address,undefined -mmacosx-version-min=27.0 \
    -I"$ROOT/mac/screen/shim" -I"$ROOT/mac/screen/tests" -I"$ROOT/mac/rmframes" \
    "$ROOT/mac/screen/tests/replay.m" \
    "$ROOT/mac/screen/shim/presenter.m" \
    "$ROOT/mac/screen/shim/pasteboard.m" \
    "$ROOT/mac/screen/shim/window.m" \
    "$ROOT/mac/screen/shim/pill.m" \
    "$ROOT/mac/screen/shim/helpers.m" \
    "$ROOT/mac/screen/shim/fast_input.m" \
    "$ROOT/mac/screen/shim/resource_card.m" \
    -framework AppKit -framework ApplicationServices -framework QuartzCore \
    -framework CoreGraphics -framework GameController -framework ImageIO \
    -framework Carbon -framework Metal -framework IOSurface \
    -framework Foundation -framework CoreFoundation -framework Security \
    -o "$OUT"

GUESTHOUSE_SCREEN_DRAWABLES=3 "$OUT"
