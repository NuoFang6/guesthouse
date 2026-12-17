# macOS machines

This is about macOS as a guest, on a Linux host. For Guesthouse running on a Mac, see [the Mac host](mac-host.md).

This is a preview. It's in the app from 0.7.5, marked Preview in New Machine. Nothing for macOS is downloaded until you make a macOS machine.

A macOS machine gets its GPU from [reims-vgpu](https://github.com/steelbrain/reims-vgpu), which isn't mine. macOS draws with Metal, and the host runs that on Vulkan. It needs an NVIDIA or AMD card with its driver loaded, and `/dev/udmabuf`. I've only run it on an RTX 5090.

## Making one

In New Machine, choose macOS Tahoe. There's no ISO to pick.

1. The first time, the app downloads macOS support. That's reims-vgpu's QEMU, built with Guesthouse's network and display patches, and the guest drivers its repo has ready built. It's kept in `~/.local/share/guesthouse/parts`, so an update of the app doesn't fetch it again.
2. It makes the machine's boot image, and downloads Apple's installer from Apple, about 1 GiB.
3. The machine starts into the installer. Erase the disk in Disk Utility as APFS, then choose Reinstall macOS. That downloads the rest and takes a while.
4. Once macOS is installed, take the installer out in the machine's settings.

## Screen size and refresh rate

With the machine off, open **Display** and choose **Screen Size**. Each size shows its maximum
refresh rate. **Refresh Rate** lists the presets for that size. The virtual display changes at the
next start. Resizing the viewer window leaves these settings alone.

![macOS Display settings with 2560x1440 and 120 Hz selected](images/macos-display.png)

| Screen size | Virtual refresh rates |
| --- | --- |
| 1920x1080 | 60, 90, 120, 144 Hz |
| 2560x1440 | 60, 90, 120 Hz |
| 3840x2160 | 60 Hz |

The default is 60 Hz. If you choose a size that cannot use the current rate, the rate drops to
the highest available preset for the new size. The guest and viewer can draw fewer frames,
depending on the hardware and workload.

From the command line, choose the size first with `guesthouse-vm set NAME screen 2560x1440`,
then the rate with `guesthouse-vm set NAME refresh 120`. Both controls require a macOS part
with display mode support. Earlier parts keep the original 1920x1080 display at 60 Hz and
leave the controls hidden.

## What I've run

The screen, keyboard and mouse in the app's window, sound, the default network, and the jail. A USB drive handed to the machine showed up in Finder.

## What doesn't work yet, or hasn't run

- Shutting down from the app only works once you're logged in. At the login screen it ends in a power off.
- Only macOS Tahoe is offered.
- Nothing here has run on an AMD card.
- The shared folder and the other network modes haven't been tried from inside macOS.

## Apple's licence

Apple's licence for macOS only allows it on Apple hardware. Whether you run it here is up to you. Apple and macOS are trademarks of Apple Inc., and Guesthouse isn't made, endorsed or supported by Apple.
