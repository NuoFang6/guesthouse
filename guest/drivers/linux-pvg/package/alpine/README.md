# Kosmodrom for Alpine Linux 3.25 aarch64

For a local Mac nightly, [build the three APKs](#build) in an Alpine container
and stage them in the helpers directory. Before signing the app, `mac/nightly.sh`
copies them into `Contents/Resources/alpine/3.25/aarch64/`. Each build
generates a signing key inside the disposable container. Only the public key,
signed packages and signed index leave it. The app supplies that public key
to the installer for this transaction only.

* `guesthouse-kosm-lts` contains the PCI driver `pvg.ko` for one Alpine LTS
  kernel ABI. OpenRC or udev can load it through its PCI alias.
* `guesthouse-kosm-mesa` supplies KosmicKrisp, built for musl from the same
  Mesa tree as the Mac host. It registers a Vulkan ICD and selects Alpine's
  Zink OpenGL driver in login sessions with access to a working Kosmodrom
  render node. An explicit `MESA_LOADER_DRIVER_OVERRIDE` takes precedence.
  Mesa's loader also selects Zink for the pvg device before login. The
  package disables 10-bit Zink visuals and supplies Xfwm's compositing
  defaults for new profiles. Existing per-user settings take precedence.
* `guesthouse-kosm-mesa-openrc` contains the device recovery and Xfce
  setup services. Install it together with its matching Mesa revision.

## Installation

Use the [custom ISO flow](../../../../../mac/README.md) with the original
Alpine Standard aarch64 image, an online mirror and a normal `sys` install.
The live session uses simpledrm. A temporary overlay stages the files under
`/etc` for Alpine's `lbu` and supplies a CMA reservation through
`KERNELOPTS` unless one was already set. The installer writes that setting
to the installed bootloader. The original ISO and its bootloader stay intact.

When installing from the serial console, Alpine's `alpine-conf` 3.23.0-r0
passes the Linux name `ttyAMA0` to GRUB's numeric `--unit` option.
On this live image, Guesthouse prepares a temporary copy of `setup-disk`
under `/usr/local/sbin` for the installer. It selects the firmware console
for GRUB on that UART and keeps `console=ttyAMA0,115200` for Linux.
Existing local installers and installed systems are left alone.

At first disk boot OpenRC checks the running and installed kernel versions,
verifies all three APKs, installs their dependencies from Alpine and loads the
module. Once the device reports `up` and has a DRM card, the service removes
the staged files and disables itself. Troubleshooting starts with
`/var/log/guesthouse-kosm.log`. For a temporary mirror failure, retry with
`rc-service guesthouse-kosm start` or reboot.

The module lives under its kernel's own modules directory. It does not hold
back updates to linux-lts. After a kernel ABI change, install an APK built
for the new ABI. Keep simpledrm available for kernels without a matching
module. The installed system needs no permanent framebuffer blacklist.
The APK signature covers package contents. Alpine's stock LTS kernel
reports two [module flags](https://docs.kernel.org/admin-guide/tainted-kernels.html)
in `/sys/module/pvg/taint`. `O` means the module was built outside the
kernel tree. `E` means the kernel could not verify a module signature.
Removing both requires integrating the driver into the kernel build and
signing it with a key that kernel trusts. The APK key is used only by apk.

On subsequent boots the [device recovery service](mesa/guesthouse-udev.initd)
runs between `udev-trigger` and `udev-settle`. Alpine's `eudev=3.2.15-r0`
can lose the daemon during device discovery, consistent with
[eudev issue 304](https://github.com/eudev-project/eudev/pull/304).
If OpenRC reports a crash, the service restarts the daemon and replays
Alpine's device triggers once. A slow queue alone does not trigger a restart.
Guests using mdev or other eudev revisions skip this check.

## Existing installations

Use the package directory from a trusted Guesthouse build matching the
Mac graphics helper. Check the kernel ABI first. For example, the module
ending in `.7.3.8.0-r2.apk` requires `uname -r` to print `7.3.8-0-lts`.
Check that the bootloader reserves CMA memory. The test guest used
`cma=512M` with 2 GiB of RAM. The APKs leave the bootloader unchanged.

Run the following as root in the extracted `3.25/aarch64` directory,
then reboot. Keep the public key alongside the APKs for future manual
updates. Each build has its own signing key.

```sh
(
    set -e
    sha256sum -c SHA256SUMS
    keys=$(mktemp -d)
    trap 'rm -rf "$keys"' EXIT
    cp ./*.rsa.pub "$keys/"
    apk verify --keys-dir "$keys" ./guesthouse-kosm-*.apk
    for key in /lib/apk/keys/*.pub /etc/apk/keys/*.pub; do
        if [ -f "$key" ]; then cp "$key" "$keys/"; fi
    done
    apk add --keys-dir "$keys" --cache-predownload ./guesthouse-kosm-*.apk
)
```

## Desktop

The graphics packages leave the desktop choice to the user. We tested Xfce
on native Xorg and on Wayland with labwc and XWayland, as well as Weston.
Xfce on Xorg can run OpenGL and Vulkan applications directly.

After `setup-desktop xfce`, reboot with the Alpine community repository
available. On a boot with the `xfce4` metapackage installed, the
[guesthouse-xfce service](mesa/guesthouse-xfce.initd) checks for three
components before LightDM starts. It installs only the missing components
from the guest's configured Alpine repositories.

* With `xdg-user-dirs`, Xfce's startup script creates the standard user
  directories, including Desktop and Downloads, before xfdesktop reads
  the desktop folder's metadata.
* `gpg-agent` provides the agent started by the default Xfce session.
* `xfce4-notifyd` handles notifications from the power manager and other
  applications. The service skips it if a system-wide D-Bus session service
  already provides `org.freedesktop.Notifications`.

Without `xfce4`, the check remains enabled and installs nothing. After
successful setup it removes itself from the default runlevel. If the
mirror is unavailable, login can proceed and the service retries on the
next boot. To retry manually, run `rc-service guesthouse-xfce restart`
as root and start a fresh Xfce session.

Alpine's Xorg 21.1.26 needs `dmabuf_capable` to preserve the explicit
LINEAR layout when Glamor imports DRI3 buffers. Without it, Zink rejects
the implicit layout even though `glxinfo` reports acceleration. The Mesa
APK enables this experimental server-wide option in
`/usr/share/X11/xorg.conf.d/20-guesthouse-kosm.conf`. It takes effect the
next time Xorg starts. Check `/var/log/Xorg.0.log` for `dmabuf_capable` and
the Glamor renderer if a custom server configuration overrides it.

The [Xfwm defaults](mesa/xfwm4.xml) set both `use_compositing=true` and
`vblank_mode=xpresent`. Xfwm 4.20 connects its settings change handler
before it reads the initial settings. Writing a missing `use_compositing`
value can activate its compositor before Xfwm has read the vsync mode.
The normal startup then finds its own compositor already running. Supplying
the default through Xfconf keeps activation in the normal startup sequence.

## Build

From the Guesthouse root on an ARM64 Docker host, use an empty output
directory. The container needs the main and community repositories.

```sh
mkdir -p target/mac-helpers/Resources/alpine
docker run --rm -v "$PWD:/src:ro" -w /src \
  -v "$PWD/target/mac-helpers/Resources/alpine:/out" \
  alpine:3.25 sh guest/drivers/linux-pvg/package/alpine/build.sh /out
```

Pass `--helpers target/mac-helpers` to `mac/nightly.sh` with the other Mac
helpers in that directory. Without these APKs the installer still loads
simpledrm, but it skips automatic Kosmodrom installation.

The build takes the kernel version from `linux-lts-dev` and verifies both
the Mesa Git tree and the Wayland protocols archive. For a native build
with an existing abuild environment, run the two `stage.sh` scripts with
the arguments in their headers, then run `abuild -r` in each staged
directory. Keep the public key filename unchanged.

The [Alpine Mesa patch](mesa/push-descriptor-template.patch) keeps dynamic
buffer writes on ordinary descriptor sets. Push sets have no storage for
those addresses. Vulkan excludes dynamic buffer descriptors from push
layouts (VUID-VkDescriptorSetLayoutCreateInfo-flags-00280).

## Verify

After booting the installed system, check the following as root.

```sh
uname -r
grep Cma /proc/meminfo
apk list --installed 'guesthouse-kosm-*'
cat /sys/bus/pci/drivers/pvg/*/kosm
cat /proc/fb
ls -l /dev/dri
```

In the desktop user's terminal, use `vulkaninfo --summary` and `glxinfo -B`
from vulkan-tools and mesa-utils. Look for an Apple GPU and Zink. On native
Xorg, run `vkcube --wsi xcb --c 300` and then `glxgears` to check that both
Vulkan and GLX present moving frames. On Wayland use `--wsi wayland` for
the cube and XWayland for GLX.

Check the first Xfce login with a fresh profile. On screen 0 the same
Xfwm window should own the `WM_S0`, `_NET_WM_CM_S0` and
`XFWM4_COMPOSITING_MANAGER` X11 selections. For a diagnostic session,
set `G_MESSAGES_DEBUG=xfwm4` and capture standard output as well as
standard error. LightDM normally discards standard output. Expect one
`Compositor using XPresent for vsync` message.

In the same session, check that `xdg-user-dir DESKTOP` points to an
existing directory, that `gpg-connect-agent --no-autostart 'GETINFO pid' /bye`
returns a running agent's PID and that `notify-send "Guesthouse" "Xfce test"`
displays a notification. Check `~/.xsession-errors` for xfdesktop file
metadata errors and libnotify proxy warnings from xfce4-power-manager.
