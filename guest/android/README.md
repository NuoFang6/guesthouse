# The Android image

An Android machine boots Guesthouse's own build of LineageOS 24 (Android 17) for VMs, its `virtio_x86_64`
target, as a userdebug build. It draws through QEMU's virtio GPU on the host's card: OpenGL ES through virgl
and Vulkan through Venus, on NVIDIA, AMD or Intel. It is based on LineageOS and isn't an official LineageOS
build. Android is a trademark of Google LLC, and LineageOS a trademark of LineageOS. The image isn't made or
endorsed by either, and holds no Google apps or services.

What Guesthouse adds to LineageOS:

- **Its setup app** (`vendor-guesthouse/setup`), which runs at each boot. It reads the machine's choices,
  turns Play services on or off, and makes a long press of power shut down, which is how the app stops it.
- **microG** (Apache-2.0), as Play services. It's in every image and off unless the machine has Play services.
  LineageOS fakes Google's signature for microG's real key only in a build made debuggable, which is why the
  build is userdebug. LineageOS still runs it as a non-debuggable system (`ro.debuggable=0`), so there's no
  root over adb.
- **Digitalis** (Apache-2.0), an open ARM64 backend for AOSP's Berberis, so ARM64-only apps run.
- **GRUB reading the machine's choices.** The app passes them as words in the SMBIOS SKU, `-smbios
  type=1,sku=guesthouse microg`. GRUB puts them on the kernel's line as `androidboot.guesthouse.*`, and
  Android has them as `ro.boot.guesthouse.*`.

## Signing keys

The image is signed with keys of Guesthouse's own: the release key for the OTA and the default certificate, and
the platform, shared, media, network stack, Bluetooth, NFC and SDK sandbox keys. `make-keys.sh FOLDER` makes them,
and their private halves go in a secret store and nowhere in a repository. `build.sh` reads them from `/keys` and
stops if one is missing. A machine made from an image signed with other keys can't take this one's apps over its
data disk, so a new key set goes with a new image.

These are the certificates of the published images, as `apksigner verify --print-certs` gives their SHA-256:

| Key | Certificate SHA-256 |
|---|---|
| release key (OTA, default) | `6627e1658d83ccd87586ce03a7ba93576e5d4a73f9bca8e9e234bc9816ec0ad8` |
| platform | `2ce56563fce96125c66315386826e2b5811763027a7d8ad82f03f9628952e56e` |
| shared | `643bf0e15f8beebd77c53b6da1d0331a2b494bfde544cc3eb1f49f0333aaa132` |
| media | `1b2f4e2a7011a56761391989afddf3a98cdde956d0cb232c853ec023edb73315` |
| network stack | `65975fcd371d4fc22e105292276f970b01d406ff06d980ad569416bd0205efbc` |

microG keeps its own signature. The APEX modules keep the certificates their own sources name, which are
AOSP's and public; signing them too would take LineageOS's `lineage-priv-template`, a key for each.

## Building it

The build needs about 300 GB of disk, 64 GB of RAM for its container, and an hour and a half on 16 cores the
first time. Later builds only build what changed.

```sh
docker build -f guest/android/Containerfile -t guesthouse-android-build guest/android
mkdir -p ~/lineage24
docker run --rm --user="$(id -u):$(id -g)" -e HOME=/src/.home -e JOBS=12 --memory=64g \
    -v ~/lineage24:/src -v "$PWD/guest/android:/guesthouse:ro" -v ~/android-keys:/keys:ro guesthouse-android-build \
    bash /guesthouse/build.sh sync
```

The system disk is `out/target/product/virtio_x86_64/disk-vda.img`. A machine is made from a folder holding
it as `vda.qcow2`: `qemu-img convert -O qcow2 disk-vda.img vda.qcow2`. The source of each project it was
built from is pinned in `pinned-manifest.xml` at the top of the tree.

## Where machines get it

The app and `guesthouse-vm new --kind android` download the published image from files.ruxn.com, a
compressed qcow2 of `disk-vda.img`, and keep it only if its SHA-256 is the one in
`shared/catalog/src/android.rs`. A new build is published under a new name, with its checksum there.
Each published image has its pinned manifest beside it, `…-manifest.xml`.

A machine's system disk holds `/metadata`, where Android keeps the key to its data disk. A machine
can't be moved to a newer image by swapping its system disk: its data disk wouldn't open, and Android
would start in recovery.

## Sources

LineageOS's sources are at https://github.com/LineageOS, at the revisions in the image's pinned manifest.
Guesthouse's changes are this folder: `vendor-guesthouse/` and `patches/`. microG is from
https://github.com/microg/GmsCore and Digitalis from https://github.com/DigitalisX64.
