# Kosm EIS DirectWire Guest Bridge (Optional KWin Wayland Prototype)

## Overview

The primary Linux input path in Kosm-Input is:

`mac/screen (GCMouse / CGEventTap / AppKit)` -> `<run_dir>/input.ring` (16-byte binary SPSC + Dekker wake) -> QEMU `guesthouse-input-ring` -> `virtio-keyboard-pci` / `virtio-mouse-pci` / `virtio-tablet-pci` -> Linux `evdev` -> KWin/GNOME/games.

That path works everywhere (early boot, SDDM/GDM, Wayland, X11, games) without portal sessions or desktop permissions.

For KWin Wayland desktop sessions that want atomic compositor-level move+click (`ButtonAt`) in KWin's own logical coordinate regions (bypassing evdev -> libinput pointer warping), this directory provides an opt-in prototype bridge (`kosm_eis_bridge.c`) that consumes the exact same 16-byte `KosmInputEvent` binary records over a dedicated `virtio-serial` port (`/dev/virtio-ports/com.ruxn.guesthouse.input`) and injects them into KWin's EIS server (`libei`).

## Wire Format

Identical to `include/ui/kosm-input-ring.h` (`sizeof(KosmInputEvent) == 16`, little-endian):

| Offset | Type     | Field       | Meaning |
| ------ | -------- | ----------- | ------- |
| 0      | `uint8`  | `kind`      | `1`=KEY, `2`=BTN, `3`=REL, `4`=ABS, `5`=WHEEL, `6`=POINTER_TARGET, `7`=SYNC, `8`=REL_XY, `9`=ABS_XY |
| 1      | `uint8`  | `flags`     | bit 0: `SYNC`, bit 1: `NO_COALESCE` |
| 2      | `uint16` | `pad`       | `0` |
| 4      | `uint32` | `code`      | Linux `KEY_*`, button index, axis, or `x` (`0..32767`) / `(uint32_t)(int32_t)dx` |
| 8      | `int32`  | `value`     | `0/1`, signed delta, notches, or `y` (`0..32767`) / `dy` |
| 12     | `uint32` | `seq_or_ts` | monotonic sequence or microsecond timestamp |

## Atomic `ButtonAt` in KWin EIS

When a read batch contains `ABS_XY(x, y)` immediately followed by `BTN(code, down)`, the bridge merges both into a single EIS frame:

1. `ei_device_pointer_motion_absolute(dev, region_x, region_y)` (clamped strictly inside `[rx, rx + rw - 0.01]` for 2x HiDPI edge pixels)
2. `ei_device_button_button(dev, evdev_btn, down)`
3. `ei_device_frame(dev, serial, now_us)`

Consecutive `ABS_XY` events coalesce to the latest position; consecutive `REL_XY` events sum deltas cleanly before any button, key, or wheel event.

## Building & Testing

On Fedora Linux (with `libei-devel`):

```sh
cc -std=c11 -O2 -Wall -Wextra -Werror -DKOSM_EIS_WITH_LIBEI \
   kosm_eis_bridge.c $(pkg-config --cflags --libs libei-1.0) -o kosm-eis-bridge
```

Standalone protocol & `ButtonAt` self-test (no `libei` required; works on macOS or Linux):

```sh
cc -std=c11 -O2 -Wall -Wextra -Werror -fsanitize=address,undefined \
   -DKOSM_EIS_SELFTEST kosm_eis_bridge.c -o kosm-eis-selftest && ./kosm-eis-selftest
```
