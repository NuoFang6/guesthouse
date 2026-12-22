# Proxmox VE

A Windows guest with GPU-PV can be an ordinary Proxmox VM. `qm` starts and stops it, Proxmox Backup Server backs it up, and its disks, network and USB devices are Proxmox's. It takes three things: a `pve-qemu-kvm` built with the GPU-PV devices, the daemon running beside each VM, and the GPU's words in the VM's config.

A tester has run this on one host since 20 November 2026. The runs below say what worked there and with which versions. The walkthrough for packages that provide the assistant is under [the one line](#the-one-line).

## What it ran on

| | |
|---|---|
| Host | Proxmox VE 9.2, Debian 13, kernel `7.0.14-29-pve` |
| Card | Radeon 780M, `1002:15bf`, an integrated RDNA3 GPU |
| QEMU | `pve-qemu-kvm 11.1.3-2+gpupv1`, and since 22 November `11.1.3-4+gpupv1` |
| Guesthouse | 0.7.0, and the guest was made with 0.6.2. From 21 November one VM's daemon was a build of #271 on 0.7.1. Since 22 November both run 0.7.5's own daemon |
| Guest | Windows 11 Pro, build 26300, with AMD's driver from Adrenalin 26.10.2 (32.0.32015.12012) |

The six patches in those packages are the `hw/hyperv` commits of `qemu/qemu-gpupv.patch` from 0.7.0. They're the same in 0.7.5. The first day ran on an earlier build with the same six patches, `11.1.3-2+virgl1+gpupv1`, which differed only in being built against virglrenderer 1.3.0 instead of Debian's 1.1.0. The table under [what ran](#what-ran) says which build each part ran on, where "both" means the two 11.1.3-2 builds. On `11.1.3-4+gpupv1` so far: both VMs started and stopped with `qm`, side by side, and its last row.

On 10 December an existing Windows 11 VM on that 780M ran with `guesthouse=0.19.1-1` and `pve-qemu-kvm=11.1.3-4+gpupv3` from `testing`. The packages were put in by hand and the VM used an earlier copy of the hookscript. The guest agent answered, Direct3D 11 and 12, Vulkan and OpenGL found the card, and `qm shutdown` stopped the daemon and cleared its memory files. The [test report](https://github.com/ruxnlabs/guesthouse/issues/826#issuecomment-7596111353) is for that pair.

## The one line

Run this as root at a terminal on a single Proxmox VE 9 host on amd64. It takes the same line for every card the setup can use. The card stays with its host driver so Guesthouse can share it.

```sh
curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh
```

The bootstrap adds [the signed repository](#the-repository), checks its key and installs `guesthouse-pve`. When the installed package provides `guesthouse-pve setup` and the command has a terminal, it starts the assistant. Each step shows its changes and asks before applying them. With an older package, without a terminal, or with `sh -s -- --check-only`, the bootstrap runs `check` and prints the manual steps.

### Updating an existing Proxmox host

To update an existing Proxmox VE 9 host from the signed repository, run the same bootstrap with `--update` as root at a terminal:

```sh
curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh -s -- --update
```

At a terminal, it puts in the key, the pin and `guesthouse-gpupv.sources` where they aren't there already, as the one line does, runs `apt-get update` of that file alone, upgrades `guesthouse-pve` from it, and starts `guesthouse-pve update` when the installed package has it, which shows its plan and asks before it changes anything. With `--suite testing` on a host where `guesthouse-pve` is installed and the file names `stable`, it leaves the package as it is and passes `--suite testing` to `guesthouse-pve update`, which switches the file once you say yes.

Without a terminal, or with `--dry-run`, it changes nothing: it writes no file and runs no `apt-get`. It says what a run at a terminal would do, then shows the installed `guesthouse-pve`'s own update preview, or its `check` for a release without `update`. That preview is the installed release's, which a run at a terminal upgrades first. Once a current `guesthouse-pve` is installed, run `guesthouse-pve update` directly; see [updating](#updating) for `--dry-run`, `--refresh`, `--migrate-sources`, `--unhold-qemu`, and `--suite testing`.

### Choosing a guest

With a package that includes the guest menu, run `guesthouse-pve setup` at a terminal. An unfinished Windows plan takes priority. A completed plan shows the connection details again. Windows 11 and Server use separate plan directories. Use `guesthouse-pve setup --menu` to choose another task without discarding it. **Windows → Windows 11** continues the automated GPU-PV flow below. Host preparation, the Windows-oriented compatibility report, package updates and the update preview are separate menu entries.

For manual ISO creation and Linux, the menu previews the change and asks for `yes` on a standalone Proxmox VE 9 host. The commands `create` and `linux` default to a preview. Add `--apply` after reviewing the plan. They never start or stop a guest. Use trusted guests and installation media. A shared card can reset under load and interrupt all its users.

#### Linux workstation or server

Choose **Linux → Workstation / Desktop** or **Server**, then a distribution. The distribution labels the new VM and is checked against the installed OS before guest setup. Supply an ISO volume already listed by Proxmox, choose disk storage and, if needed, a Linux bridge. Without a bridge the VM has no network adapter. For example, to preview a Debian server and later configure its display, use these commands at different stages.

```sh
guesthouse-pve create --vmid 301 --profile server --distro debian --iso local:iso/debian.iso --storage local-lvm --bridge vmbr0
# Install the OS, install and enable qemu-guest-agent inside the VM, then shut it down.
guesthouse-pve linux --vmid 301 --profile server --distro debian
# After applying the display settings, start the VM and preview the guest-side step.
guesthouse-pve linux --vmid 301 --profile server --distro debian --guest
```

For an existing x86-64 Linux VM with OS type `l26`, go straight to the second command. It sets `vga` and `args` for AMD native context using virtio-gl. Keep SSH or serial access for headless use. This requires a single amdgpu render node, a compatible QEMU and an AMD-enabled virglrenderer. The standard GPU-PV package alone is insufficient. Both profiles use the installed system and leave desktop installation to the operator. ROCm, HIP and /dev/kfd are outside this path.

The optional **Set up Mesa** step requires a running, writable x86-64 systemd guest with virtio_gpu and network access to its package repositories. Enable the QEMU Guest Agent on both sides. New Linux VMs get the Proxmox agent channel automatically. The guest OS and agent installation remain manual.

The preview inspects the host only. With `--guest --apply`, the guest agent receives a bundle from this release. A transient service runs as guest root, checks the distribution and native context, installs dependencies, replaces the Guesthouse scripts under `/usr/lib/nvfwd` and sets up power-button handling, boot checks and a Mesa update hook. Take a recovery point first. A failed build can leave partial changes. The command confirms service startup only. Follow `journalctl -fu guesthouse-pve-amd-setup.service` in the guest and verify radeonsi and RADV with the intended user after setup.

Fedora, Ubuntu and Debian can build matching 64-bit Mesa packages if necessary. Allow at least 8 GiB for the build plus dependencies and time for a potentially long compilation. Debian-family setup may enable source repositories. Arch and CachyOS require Mesa packages that already enable amdgpu-virtio. Other distributions need manual setup. No automatic reboot or fallback to Venus is provided.

Use an existing QEMU built with AMD native context support. The helper checks the QEMU properties and the renderer it actually loads. It accepts known local builds with a system or private renderer. Keep the compatible QEMU package on hold and review APT changes before upgrading. A replacement with the regular GPU-PV package can leave the Linux VM unable to start.

#### Windows Server

**Windows → Windows Server** can inspect a local ISO with `7z` or `7zz` and list x64 images, including Server Core and Desktop Experience when identified. Install the optional Debian package `7zip` if needed. To create a VM, supply a Proxmox ISO volume. The VM uses the `win11` hardware defaults with UEFI, TPM 2.0 and SATA. Select the Server edition and install manually from the console. This manual route leaves GPU-PV off and also covers Server Core.

```sh
guesthouse-pve windows-server --iso /var/lib/vz/template/iso/server.iso
guesthouse-pve create --vmid 302 --profile windows-server --iso local:iso/server.iso --storage local-lvm
```

For a separate **experimental GPU-PV installation**, choose **Windows → Windows Server → Experimental GPU-PV**. This path requires matching builds of Guesthouse and the Proxmox scripts. A user-installed Guesthouse takes precedence over the package. Verify that its `guesthouse-vm help` lists `--windows-server-index`. Prepare a trusted x64 Windows Server 2025 ISO, the matching Windows GPU driver and a license. Use media that can install without an interactive product key.

Select the numeric image index from your own ISO. Only Standard and Datacenter with Desktop Experience, including Evaluation, are eligible. The installer checks WIM metadata for build 26100 and passes the index to Windows Setup. An image name alone cannot qualify. The plan in `/var/lib/guesthouse-pve/setup-server` retains that choice across a host reboot. The installer checks the edition again inside Windows. Driver and guest tool compatibility still need hardware testing.

For example, if the listing shows the intended edition at index 4, validate the media first. The second command previews the usual Windows VM workflow. The interactive assistant can prepare the host for it.

```sh
guesthouse-pve windows-server --iso /srv/server.iso --windows-server-index 4
guesthouse-pve vm new server-test --vmid 304 --iso /srv/server.iso --windows-server-index 4 --card 0000:c4:00.0 --driver /srv/driver.exe --dry-run
```

#### LXC

If the installed package provides `guesthouse-pve lxc`, the menu offers it for an existing stopped, unprivileged container. Use the render group ID from inside the container. Run `guesthouse-pve lxc --help` for the available options.

### Setting up Windows from the terminal

1. Put a Windows 11 x64 ISO on the host. You can get it from [Microsoft](https://www.microsoft.com/en-us/software-download/windows11). Bring the manufacturer's Windows driver installer for the Guesthouse release you're using. For AMD you can also paste an HTTPS link of your choice and the host downloads it. An existing NVIDIA setup can reuse its Windows driver. The selected GPU needs its Linux driver running on the host. [Card and driver support](card-support.md).
2. Pick the card by its PCI address if several are available. Setup shows the manufacturer, PCI ID and, when available, the model. A card bound to `vfio-pci` stays with passthrough. The Radeon 780M has run on Proxmox, and an RX 6800 XT was set up manually on another host. NVIDIA under Proxmox still needs a hardware run. Intel support is experimental.
3. Choose the VM ID, disk storage and sizes. Review the plan before proceeding. When Landlock needs a host reboot, setup asks and defaults to waiting. After the reboot, run the same public line with the same suite, or run `guesthouse-pve setup`. It resumes the saved plan for that VM.
4. Sign in to Windows with the account and password file reported at the end. Setup forwards Remote Desktop to a port on the host's loopback address. For example, if it prints `127.0.0.1:3389`, run `ssh -N -L 13389:127.0.0.1:3389 root@PVE-HOST` on your computer and connect your RDP client to `127.0.0.1:13389`. Substitute the printed port if it differs. The Proxmox console can go black after boot because Windows draws on Guesthouse's display.

Guesthouse keeps each machine in a folder named after its ID. For example, a machine named `Win11--Test` may have the ID `win11-test` or `win11-test-2` if the first ID is taken. Setup shows the password file for the assigned ID. The Proxmox VM keeps the chosen name when it is a valid DNS name, otherwise setup uses the normalized name.

Repeating a completed setup prints that VM's connection details. To create another Windows VM, use [`vm new`](#making-a-vm). For a VM on a bridge, see [Remote Desktop on a bridge](#things-to-know).

### The package and repository

It takes `stable`, or `testing` with `curl -fsSL https://pkg.ruxn.com/proxmox-setup.sh | sh -s -- --suite testing`. It reads the suite's index first, and changes nothing when the suite has no `guesthouse-pve` yet, as `stable` hasn't until a set with it has run on a card. It then gives the line with the other suite. It writes the source and the pin that `host` writes, in the same files, so `host` and `qemu` find them and add nothing twice: the pin keeps the repository's `pve-qemu-kvm` out at -1, so `apt upgrade` leaves Proxmox's until `qemu` asks for the GPU-PV one, also when no other source has `pve-qemu-kvm`, as on a fresh host with only Proxmox's enterprise repository and no subscription. Then it says that Proxmox's own updates don't come either, and that `host --no-subscription` puts that right. Guesthouse itself comes with `host`. A source or a pin that's there already stays as it is, and so does the suite the source names, but `host`'s pin from before, at 100, which it puts anew. A key file with Guesthouse's key alone stays, and one with more keys, or another, is fetched anew. Another file that names the repository, as with another suite or its own `Signed-By`, stops it before anything changes: two would give apt two suites, or stop apt altogether. `apt-get update` reads only the repository's file, so another source that fails, as Proxmox's enterprise repository does without a subscription, doesn't stop it. Then `apt-get install --no-remove --no-install-recommends guesthouse-pve`. It stops with nothing changed when it isn't run as root, or not on Proxmox VE 9 on amd64, when there's no `gpg` to check the key with, or when the key isn't the one with that fingerprint alone. What it changed goes in `/var/log/guesthouse-pve.log`, with `host`'s. Nothing runs until its last line, so a download that gets cut off does nothing.

The script, the key and the packages all come from pkg.ruxn.com, so the fingerprint check guards against a wrong key file, not against the server itself. The same by hand, with the fingerprint read here. It takes the key only when it's that one alone, as the one line does, and gpg gets a folder of its own:

```sh
install -d /etc/apt/keyrings
key=$(mktemp) && home=$(mktemp -d)
curl -fsSL https://pkg.ruxn.com/ruxn-pkg.gpg -o "$key"
[ "$(gpg --homedir "$home" --show-keys --with-colons "$key" 2>/dev/null | awk -F: '$1 == "pub" { p = 1; next } $1 == "fpr" && p { print $10; p = 0 }')" = \
  80BE19F31995110352B875E22425E7C41C3ACA45 ] && install -m 644 "$key" /etc/apt/keyrings/ruxn-pkg.gpg
rm -rf "$key" "$home"
printf '%s\n' 'Package: pve-qemu-kvm' 'Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm' 'Pin-Priority: -1' \
  >/etc/apt/preferences.d/guesthouse-gpupv
printf '%s\n' 'Types: deb' 'URIs: https://pkg.ruxn.com/proxmox' 'Suites: stable' 'Components: main' \
  'Signed-By: /etc/apt/keyrings/ruxn-pkg.gpg' >/etc/apt/sources.list.d/guesthouse-gpupv.sources
apt update && apt install guesthouse-pve
```

Unlike the one line, this doesn't look for another file that names the repository, and `apt update` stops at Proxmox's enterprise repository without a subscription. Turn that off first, or read this file alone: `apt-get update -o Dir::Etc::SourceList=/etc/apt/sources.list.d/guesthouse-gpupv.sources -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0`.

The package has the scripts of `packaging/proxmox` in `/usr/share/guesthouse-pve`, and `guesthouse-pve` in `/usr/sbin`, a link to `guesthouse-pve.sh` there. It doesn't have `build-pve-qemu-kvm.sh`, which needs the whole repository. Its version is a Guesthouse release's, and it's built from that release's source, the `guesthouse-VERSION-source.tar.xz` whose hash `install.sh` names, so its scripts are the ones of the release's tag. `packaging/packages/build-guesthouse-pve.sh` builds it, and a second build gives the same file. It needs Proxmox VE 9, `qemu-server` and `curl`, and nothing of Guesthouse's: Guesthouse comes with `host`, from the same suite, or stays the user's own from `install.sh`. `apt upgrade` brings each new one, and with it the hookscript of each VM it set up, [below](#setting-a-vm-up). To take it out, run `guesthouse-pve guard disable` (or `rm -f /etc/apt/apt.conf.d/90guesthouse-pve`) and `apt remove guesthouse-pve`, then remove the source and the pin, as long as nothing else needs them.

The one line and the package have run in a Debian 13 container, with Proxmox's own `pve-qemu-kvm`, Proxmox's enterprise repository failing beside it, and a signed repository of their own in place of pkg.ruxn.com: `guesthouse-pve` alone came in, and `apt upgrade` left Proxmox's `pve-qemu-kvm` as it was, both with `pve-no-subscription` on and with the enterprise repository alone. In the second case, `host`'s pin from before, at 100, let `apt upgrade` take the repository's build, and the one line put it right. And on made-up hosts in `tests/proxmox/run.sh`. Not on a Proxmox host yet.

## Sharing a render node with an LXC container

An unprivileged container can use a render node directly through the host's GPU driver.
This works independently of the QEMU build and Guesthouse's Windows daemon. Use a trusted
container. Other users of the card share the load and can be affected by a GPU reset.

On a standalone Proxmox VE 9 host without HA, choose the render node under `/dev/dri`.
Before shutting down the container, run `getent group render` inside it and check that
the application user belongs to that group. Use the container's numeric GID, which can
differ from the host's. Install the user-space graphics libraries in the container.

Keep the container stopped while you preview and apply the change. Replace the ID,
device and group below with the values for your machine.

```sh
guesthouse-pve lxc --ctid 303 --device /dev/dri/renderD128 --gid 992
guesthouse-pve lxc --ctid 303 --device /dev/dri/renderD128 --gid 992 --apply
```

The first command prints a plan. The second adds one free `devN` entry with UID 0 and
mode 0660. It checks the configuration digest before writing and leaves a matching
entry alone. Start the container yourself and check the renderer as the application
user. To undo, stop the container and verify the entry with `pct config 303`. If this
command added `dev0` and it still maps the same node, run `pct set 303 --delete dev0`.

## Checking a host

```
guesthouse-pve check
```

From a clone of Guesthouse, each command here is `packaging/proxmox/guesthouse-pve.sh` in place of `guesthouse-pve`, and `setup-vm.sh` is in the same folder. These scripts run as root, and `setup-vm.sh` copies the hookscript that Proxmox runs as root at every start. So clone Guesthouse as root into a folder only root can change, such as `/root/guesthouse`, and run them from there, not from a checkout of the Guesthouse user's. The package's scripts are root's anyway.

It runs as root and only reads. It says what the host has and lacks for a VM with the GPU, and then what to put right, in that order: Proxmox's enterprise repository left on without a subscription, a card that `vfio-pci` has or that its driver is kept off, Landlock with the `lsm=` line for the host's boot loader, the `pve-qemu-kvm`, whether its QEMU has the GPU-PV devices and what `setup-vm.sh` gives them, `owner=` among them, and what keeps it, a newer one from Proxmox, the user's groups, lingering and Guesthouse's GPU files, the packages for making a Windows guest and swtpm's AppArmor rules, where Guesthouse's package gets its updates, and each VM's `args:`, `memory:` and file in `/etc/guesthouse/proxmox` against each other, as the hookscript checks them. For a VM on a bridge it notes that Remote Desktop is shut from the LAN, below. `guesthouse-check`'s own lines come after the user's. It ends with 1 if something stops a VM or the making of its guest. `--report` prints the same without the names of users, the host and VMs, and without users' paths, for an issue.

It has run on the host here, where it found nothing to put right, and on made-up hosts in `tests/proxmox/run.sh`. `tests/proxmox/setup-vm.sh` feeds `setup-vm.sh` made-up printed scripts.

## Setting a host up

```
guesthouse-pve host [--user NAME] [--suite stable|testing] [--no-subscription] [--dry-run] [--yes]
```

It runs as root and does what `check` would say for the host itself, and only what isn't done yet. It makes an ordinary user, `guesthouse` unless `--user` names another, puts it in the groups `kvm` and `render` and turns lingering on. It adds the signed repository `pkg.ruxn.com/proxmox`, in the file [the repository](#the-repository) below has for it, with the key checked against its fingerprint, and installs Guesthouse's package from there with `apt-get install --no-remove --no-install-recommends` once a dry run shows apt removes nothing for it. It says what the dry run brings, how many packages and their size, and the log keeps the dry run. On a host where apt doesn't know the package yet that comes after `apt-get update`, so the plan gives what a fresh Proxmox VE 9.3 got: 78 new packages, about 1.1 GB on disk, with gcc and GTK 4 among them. What it only recommends, pkexec with polkit and passt, is for the app on a desktop, and polkit would be a new service on the host. The package brings swtpm, 7zip, genisoimage and swtpm's AppArmor rules with it, and has the GPU's files from the start. A user who has Guesthouse from `install.sh` already keeps it, and the package isn't installed beside it. Last, it puts Landlock on the kernel's line, in `/etc/kernel/cmdline` or `/etc/default/grub` as the host boots, keeps the old file beside it as `.guesthouse-pve`, and runs `proxmox-boot-tool refresh` or `update-grub`. The list for `lsm=` is the modules the kernel runs now, with Landlock first, so none of them goes. On a fresh Proxmox VE 9.3 that's `lsm=landlock,lockdown,yama,apparmor,ima,evm`, and after the reboot the kernel runs `lockdown,capability,landlock,yama,apparmor,ima,evm`. The kernel's built-in list still names `integrity`, which it no longer has as a module of its own: it's `ima` and `evm` now.

It takes `stable` unless `--suite testing` says, and reads the suite's index before it changes anything. A suite that isn't there stops it there, with what to do, as apt would fail at it, and so does a suite with no Guesthouse yet when none is installed. An installed one stays until the suite has a newer one. `stable` is like that until its first set. The repository has a `pve-qemu-kvm` with GPU-PV too, which sorts above Proxmox's own of the same version, so the next `apt full-upgrade` would take it. `host` leaves `pve-qemu-kvm` alone, so beside the source it writes a pin at -1 for it in `/etc/apt/preferences.d/guesthouse-gpupv`, and apt keeps Proxmox's. apt never takes a version at -1, also when no other source has `pve-qemu-kvm`, as with Proxmox's enterprise repository and no subscription. The pin names `pve-qemu-kvm` alone, so Guesthouse comes from the repository as ever. [`qemu`](#putting-its-pve-qemu-kvm-in) below puts its own pin in that file in its place, and a pin that's there already stays, but `host`'s from before, at 100: apt took the repository's build over that where no other source had one, as the installed version has 100 too, so `host` writes its pin at -1 in its place, and `check` warns when `apt upgrade` would take the repository's build though `qemu` wasn't asked. A key file with Guesthouse's key and another is fetched anew, as one without it is. A file for the other suite stays as it is unless `--suite` names one. A file with other words, or another file that names this repository, stays as it is too. When none of them has the repository on, `host` leaves Guesthouse's own repository and the package alone, and says what to do by hand. Going from `testing` to `stable` takes away no Guesthouse that's installed, as apt keeps a newer version until `stable` has a newer one still. The pin below for `pve-qemu-kvm`, at 1001, does take `stable`'s, older or not.

Guesthouse's own apt repository has each release the day it's out, and with both, apt would take every release from there, before it has run on a card with the `pve-qemu-kvm` here. So a Proxmox host doesn't take it. When `guesthouse.sources` is there, as the install page and `host` before had it, `host` moves it aside, as `guesthouse.sources.guesthouse-pve.save`, which apt passes over. It does that for a package that's installed already too, and then runs `apt-get update`. That package stays as it is until the suite has a newer one. Another file that names that repository is left to be changed by hand. The app's update reads `guesthouse.sources` alone when it's there, and every source when it isn't, so it then takes what the suite has. Its check still reads Guesthouse's own `latest.json`, so it may name a release the suite doesn't have yet.

It shows each change and how to undo it, and waits for yes; `--yes` doesn't ask and `--dry-run` stops after the plan. What it did goes in `/var/log/guesthouse-pve.log`. It never reboots: the new kernel line counts from the next boot, and it says so. It stops before changing anything on a host in a cluster or with HA, or with Proxmox's enterprise repository on and no subscription, as apt can't update there. A fresh Proxmox VE has it on, in `pve-enterprise.sources` and `ceph.sources`. With `--no-subscription` it turns it off there instead, with `Enabled: no`, keeps the old file beside it as `.guesthouse-pve.save`, which apt passes over, and adds the same from `download.proxmox.com` as no-subscription in `pve-no-subscription.sources` and `ceph-no-subscription.sources`, as Proxmox's docs on package repositories have it. An enterprise repository in a `.list` file is left to be changed by hand. With a subscription the enterprise repository stays. It leaves `pve-qemu-kvm` and the VMs alone, as `qemu` is for that. A second run on a host it set up does nothing.

The hookscript and `setup-vm.sh` take the package's Guesthouse, in `/usr/libexec/guesthouse`, when the user has none in their home.

## Putting its pve-qemu-kvm in

```
guesthouse-pve qemu [--suite stable|testing] [--no-apt-hook] [--dry-run] [--yes]
```

It runs as root and puts in the `pve-qemu-kvm` with the GPU-PV devices from [the repository](#the-repository) below, in place of Proxmox's own. It takes the suite of the file `host` wrote, and when there's none, it adds that file and the key as `host` does, with `stable` unless `--suite testing` says. `--suite` with the other suite changes the file, as `host` does, and Guesthouse's package follows it too. Before it changes anything it reads the suite's index, and stops when the suite isn't there, as `stable` isn't yet, or has no `pve-qemu-kvm`. When the sources name the repository with more than one suite, apt would take the newest build of all of them, so it leaves that to be put right by hand. It also stops when `dpkg --audit` names a package that isn't fully installed, `pve-qemu-kvm` among them, as apt's run would take that in and its error would look like this one's, and when the QEMU doesn't list its devices, as when it doesn't start, so what it lacks isn't known.

It writes the pin below in `/etc/apt/preferences.d/guesthouse-gpupv`, in place of `host`'s, and keeps what was there beside it as `guesthouse-gpupv.guesthouse-pve.save`, or with the time in its name when that's there already, as the plan says. apt passes over either without a word. Unless `--no-apt-hook` is passed, it also installs `/etc/apt/apt.conf.d/90guesthouse-pve` by default (when `/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh` is present and no hook file exists yet) to block accidental stock Proxmox QEMU replacements during later `apt` runs. It takes a hold off `pve-qemu-kvm`, as apt can't change a held package, and the pin keeps it from then on. Then `apt-get update`, and `apt-get install --no-remove --allow-downgrades pve-qemu-kvm` once a dry run of it removes nothing and takes a build with `+gpupv`. It names nothing else, and `--no-remove` refuses rather than removes. The suite's build may sort below what's installed, a build of your own or `testing`'s after a change to `stable`, hence `--allow-downgrades`, and the plan says so before it asks. When a step fails, as when apt would have to remove `qemu-server` and `proxmox-ve` for the suite's build, it puts back what it changed before, last first: the hold, the APT guard file it added, the pin, the suite or the file it added, then `apt-get update`. The key stays. So a refusal leaves nothing that a later `apt full-upgrade` would act on. A dry run that takes nothing for a QEMU that lacks something counts as a failure too. When apt's run fails after dpkg has put the new package in, as when its script or another package's fails, nothing goes back: the pin belongs to what's installed then. It says so, and names `dpkg --configure -a` and `dpkg --audit`. Last, it reads the new QEMU's devices again, and says the `Guesthouse-Patches` of what it got.

It does nothing when the QEMU that Proxmox starts has the GPU-PV devices and what `setup-vm.sh` gives them, and a hold or a pin keeps it, as `apt-cache policy` has it. When the pin keeps `pve-qemu-kvm` to the repository's builds but apt would put another in place of the one installed at the next `apt upgrade`, as for a build of your own without a hold, it says so, and so does `check`. QEMU ends with 0 for `-device NAME,help` whatever the name, so it reads what QEMU lists. A build of your own that's held stays, also with `--suite`, which then changes only the suite, and it says how to take the repository's in its place: `apt-mark unhold pve-qemu-kvm`, then `qemu` again. On a host without AMD native context VMs, a held build that lacks something, such as `owner=`, is replaced. It doesn't compare `Guesthouse-Patches` with the Guesthouse that's installed, as Guesthouse's package doesn't say which patches its daemon was made with. The suite's set is what pairs the two, and the devices and their properties are what a VM needs to start, which the hookscript checks again at each start.

VMs that run keep the QEMU they started with until they're next started, by a stop and start or `qm reboot`, not a restart inside the guest. It names those with the GPU. When a current or pending VM configuration asks for AMD native context, `qemu` refuses to replace QEMU with the repository build or lift a hold. Keep a [compatible build](#building-for-amd-native-context) on hold. This guard applies to the command. Check APT pins and holds before a separate system upgrade. It shows the plan with each step's undo, asks, and logs as `host` does, and stops on the same hosts, but needs no `/dev/kvm`. It ends with 1 when the QEMU it got still lacks something.

To go back to Proxmox's own, first disable the APT guard with `guesthouse-pve guard disable` (or `rm -f /etc/apt/apt.conf.d/90guesthouse-pve`), or set `GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1` for that `apt` command. Then put `host`'s pin back with `mv /etc/apt/preferences.d/guesthouse-gpupv.guesthouse-pve.save /etc/apt/preferences.d/guesthouse-gpupv`, or the `.save` with the time in its name that the plan named, and run `apt update && apt install --allow-downgrades pve-qemu-kvm=VERSION` with Proxmox's version. With `host`'s pin, `apt full-upgrade` takes Proxmox's next release. The source stays, as Guesthouse's package comes from there too. Where there's no `.save`, as when `qemu` wrote the pin to no file, `host`'s pin goes there instead. The source may bring Guesthouse by then, as `host`, run after `qemu`, keeps both files and writes no pin of its own:

```sh
printf '%s\n' 'Package: pve-qemu-kvm' 'Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm' 'Pin-Priority: -1' \
  >/etc/apt/preferences.d/guesthouse-gpupv
```

Removing the pin would let apt take the repository's build again, as it sorts above Proxmox's of the same version.

It has run on made-up hosts in `tests/proxmox/run.sh`, and with apt and dpkg in a Debian 13 container, with small packages of its own in signed repositories, not on a Proxmox host yet.

## Making a VM

```
guesthouse-pve vm new NAME --vmid ID --iso WINDOWS.iso --card PCI --driver INSTALLER.exe [--user NAME] [--prepare|--finish] [--dry-run] [--yes]
```

It runs as root, on a host that `host` has set up, and makes a Proxmox VM of a new Guesthouse machine, the way [the guest](#the-guest) below was made by hand. It has two parts, as Guesthouse installs Windows in its jail, which needs Landlock, and that may wait for a reboot after `host`. Without `--prepare` or `--finish` it does what's left of both.

- `--prepare` makes the Guesthouse machine as the selected user with the `proxmox-sata` recipe. Give the PCI address and the manufacturer's Windows installer with `--card PCI --driver PATH`. AMD also accepts the existing `--amd-driver PATH`. Intel uses its own installer. On NVIDIA, the first setup prepares the driver for the user. Later VMs can omit `--driver` to reuse it, including when you select a second NVIDIA card. A private ISO or installer is staged as the Guesthouse user. The prepared machine keeps the ISO until Windows finishes installing.
- `--finish`: `guesthouse-vm install NAME`. Once the recipe has said it's done, `guesthouse-vm stop NAME`, and a wait for its QEMU to let go of the disk. Then `qm create` with the machine's disk imported as `sata0`, `setup-vm.sh` and `qm start`. Before the install, the `local` storage gets `snippets` added to what it holds, if it hasn't it, as a fresh Proxmox VE 9.3 hasn't, since `setup-vm.sh` puts the hookscript there.

Guesthouse installs Windows on NVMe, and Proxmox has no NVMe disk to give it. Windows keeps its SATA driver from loading at boot with a `StartOverride` key, which it puts back at each boot from another disk, so the recipe's one step sets `storahci` to start at boot and takes the key out, just before the machine shuts down. Recipe steps run as the guest's administrator once Windows is up, as [recipes](recipes.md) says.

The VM has what [its config](#the-vms-config) below has, with `onboot: 0` and two lines in its notes: that it needs Guesthouse, and that on a host without it, it starts only once `args` and `hookscript` are taken out. The network is QEMU's own by default, as Guesthouse has it, with `-netdev user` and an e1000e card at `addr=0x7` in `args:`, and Remote Desktop forwarded to `127.0.0.1:PORT` on the host, the first port from 3389 that no VM forwards, or `--rdp-port`. `--agent-port PORT` forwards Guesthouse's agent in Windows as well. `--network bridge --bridge vmbr0` puts the card on a bridge instead, where Remote Desktop is shut until a rule in Windows lets it in, as [Remote Desktop on a bridge](#things-to-know) says.

The RAM is what the host can spare now, beside 2 GiB for itself, and 8 GiB at most, unless `--ram` says. Proxmox doesn't count it, so a host with other VMs needs room for it at each start, and the hookscript checks that. `--cores` is 4 and `--disk` 64 GiB unless they say. It says how full the storage for the disk is, `local-lvm` unless `--storage` says, and stops at 85 % unless `--pool-full-ok`. Other VMs with the GPU may run, as the card is shared, and it names them.

It shows its plan, each step with its undo, and goes on as `host` does. What's done is read from the machine and the VM and skipped, so after a stop it goes on from there. It leaves a VM of that ID that it didn't make alone. The machine stays in Guesthouse, off. Don't start it while the VM runs, as it's the same Windows.

An earlier form of it made one VM on the host here, from a Windows 11 machine of Guesthouse 0.16.2's package: Windows booted from `sata0`, with the GPU working.

## Updating

```
guesthouse-pve update [--suite stable|testing] [--refresh] [--migrate-sources] [--unhold-qemu] [--yes] [--dry-run]
```

Run `guesthouse-pve update --dry-run` as root on the Proxmox host for a strictly read-only preview.
It reads the local APT index and shows installed and candidate package versions, APT's simulated
plan, and how the plan affects each GPU-PV VM. Add `--refresh` to update only
`guesthouse-gpupv.sources` before previewing, leaving all other APT sources and host files alone. A
candidate version can appear even when a hold keeps the installed package in place. Read the plan
for actual changes, including dependencies and removals. A failed simulation leaves the plan
incomplete.

Without `--dry-run`, `guesthouse-pve update` applies Guesthouse package updates safely on a
standalone Proxmox VE 9 host on amd64 with no cluster, no HA, and a clean `dpkg --audit`. It
refreshes `guesthouse-gpupv.sources` alone, checks for legacy pitfalls (an enabled desktop
`guesthouse.sources`, a held `pve-qemu-kvm`, a user-home install under `~/.local/lib/guesthouse/`,
and copied hookscripts), and simulates a `--no-remove --only-upgrade --no-install-recommends`
upgrade. Pass `--unhold-qemu` to lift a hold on `pve-qemu-kvm` when no VM needs AMD native context
(or when a compatible AMD-enabled repository build replaces it with `o=Proxmox` pinned out), and
`--suite stable|testing` to switch suites. It refuses any package removal, `qemu-utils`, replacing
GPU-PV QEMU with Proxmox's stock `pve-qemu-kvm` while GPU-PV VMs exist, or dropping AMD virgl
support while native-context VMs exist. It prints the plan, undo steps, and VM impact, asks for
`yes` at `/dev/tty` (or takes `--yes`), logs to `/var/log/guesthouse-pve.log`, checks QEMU's GPU-PV
devices and `owner=` afterward, and prints the follow-up VM checklist. Running or paused VMs are
never stopped automatically.

While Guesthouse's desktop repository, `pkg.ruxn.com/guesthouse/apt`, is enabled, apt could take
`guesthouse` from it, a release not yet tested with `pve-qemu-kvm`, so `update` refuses before it
changes anything. `--migrate-sources` moves `/etc/apt/sources.list.d/guesthouse.sources` aside when
that file names the desktop repository alone and `pkg.ruxn.com/proxmox` is configured. Another file
that names it, or no `pkg.ruxn.com/proxmox` source, is refused too, and the message says what to do.

With `--suite`, `--migrate-sources` or `--unhold-qemu`, the first plan comes from the index as it is
before those changes, and says so. Once the sources, the pin or the hold have changed, `update`
refreshes `pkg.ruxn.com/proxmox`'s index if the sources changed, simulates again, shows APT's new
plan with each version and any downgrade marked, and its effect on each VM, and asks again before it
installs (`--yes` answers that too). A no puts back what the run changed. It installs exactly the
versions of the plan it showed, as `name=version`, and simulates that first: when the index changed
meanwhile, as Proxmox's daily `pveupdate` can change it, it refuses and installs nothing. When
`apt-get install` fails, it says that `dpkg --configure -a` finishes what dpkg left half done and
`dpkg --audit` says what's left, as `qemu` does.

The apply path has not run on a Proxmox VE host yet. It ran in a Debian 13 container with local
repositories before the second question, the exact versions and the refusal of the desktop
repository were added. Those, and `setup.sh --update` changing nothing without a terminal, have run
on made-up hosts in `tests/proxmox/run.sh` alone.

Use `qm config VMID --current` to find the VM's `hookscript:` volume, then `pvesm path VOLUME` to
find the file. The packaged setup puts a small `guesthouse-pve.sh` wrapper there that executes
`/usr/share/guesthouse-pve/hookscript.sh`. An APT upgrade of `guesthouse-pve` replaces that target.
A full hookscript copied from a checkout needs to be maintained at its snippet path, even if it
matches the package's hook today. For a custom hook or an unclear origin, review the file and
its configuration before deciding what to update.

The project hook reads `/etc/guesthouse/proxmox/VMID.conf`. It uses an explicit `daemon=` path if
set. Otherwise it looks first for an executable `guesthouse-daemon` in the configured user's
`~/.local/lib/guesthouse/current/`, then in `/usr/libexec/guesthouse/`. APT updates the latter through
the `guesthouse` package. Update the home installation separately as that user. Check the actual
daemon path before updating a VM that uses a different hook.

After applying updates, use a maintenance window to shut down an affected running VM with
`qm shutdown VMID`. Use `qm status VMID` to confirm that it has stopped, then run `qm start VMID` and
check the Proxmox task log. This starts QEMU from the installed package and runs the VM's
configured hook, which starts its daemon. Rebooting the guest OS within a running VM keeps
the same host processes.

### Refreshing and cleaning up VMs

```
guesthouse-pve vm refresh [VMID | --all] [--dry-run] [--yes]
guesthouse-pve vm cleanup [--dry-run] [--yes]
```

`vm refresh` re-runs `setup-vm.sh` for stopped GPU-PV VMs after an update so their `args:` and
hookscript snippet stay current. Running or paused VMs are skipped. User-maintained
`extra_daemon_env=` settings and any explicit `daemon=` path in
`/etc/guesthouse/proxmox/VMID.conf` are preserved. `vm cleanup` removes orphaned
`/etc/guesthouse/proxmox/VMID.conf` files that have no matching `/etc/pve/qemu-server/VMID.conf`
and no active `guesthouse-daemon-VMID` unit, freeing their daemon slots.

What ran, from a build of `guesthouse-pve` 0.22.0-1: on a nested Proxmox VE 9.3.1 host, kernel
7.0.14-30-pve, `vm cleanup --dry-run` and then `--yes` removed an orphaned file and kept the others.
On a Proxmox VE 9 host with a Radeon 780M, kernel 7.0.14-34-pve and `guesthouse` 0.22.0-1,
`setup-vm.sh` and `vm refresh` kept a Windows 11 VM's `extra_daemon_env=GUESTHOUSE_VRAM=4G`. At its
next start the daemon had it, and Windows showed 4096 MB of dedicated memory.

## Checking host status

```
guesthouse-pve status [--urgent-only | --json]
```

Strictly read-only, with no `apt-get update`. It checks installed and candidate versions of
`guesthouse`, `guesthouse-pve`, and `pve-qemu-kvm`, how far `pve-qemu-kvm` trails Proxmox's own
package, pin and APT guard status, Landlock, `InRelease` `Valid-Until` freshness, GPU-PV and AMD
native-context VMs including running QEMU or daemon processes still executing a deleted binary
(`/proc/<pid>/exe` ending in `(deleted)`), and orphaned `/etc/guesthouse/proxmox/VMID.conf` files.
It exits `0` when healthy and `1` when urgent action is needed. `--urgent-only` prints nothing on a
healthy host so it can be called from `/etc/update-motd.d/` or a timer; `--json` emits machine-readable
output.

## Protecting pve-qemu-kvm with an APT guard

```
guesthouse-pve guard enable [--dry-run] [--yes]
guesthouse-pve guard disable [--dry-run] [--yes]
guesthouse-pve guard status
```

Installs or removes `/etc/apt/apt.conf.d/90guesthouse-pve`, a `DPkg::Pre-Install-Pkgs` hook calling
`/usr/share/guesthouse-pve/guesthouse-pve-apt-hook.sh` (with a fallback when the script has been
removed so uninstalling `guesthouse-pve` does not break subsequent `apt` runs). During any `apt`
run it blocks replacing `pve-qemu-kvm` with Proxmox's stock build while GPU-PV VMs exist, or with a
build lacking AMD virgl support while AMD native-context VMs exist. It only refuses to replace a build
of Guesthouse's: on a host still on Proxmox's own QEMU, or with none, the install goes on with a
warning, so the rest of the upgrade isn't stopped. Internal hook errors warn and
exit `0` so unrelated upgrades are not blocked. Set `GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1` in the
environment to override it on purpose, or undo it with `guesthouse-pve guard disable` (or
`rm -f /etc/apt/apt.conf.d/90guesthouse-pve`).

What ran, from a build of `guesthouse-pve` 0.22.0-1. On a nested Proxmox VE 9.3.1 host, kernel
7.0.14-30-pve, `status`, `status --urgent-only` and `status --json` found pmxcfs and Landlock,
called a GPU-PV VM on Proxmox's `pve-qemu-kvm` 11.1.3-4 urgent, and listed an orphaned file in
`/etc/guesthouse/proxmox`. With the guard on there, `apt-get remove guesthouse-pve` and then
`apt-get install guesthouse-pve` left APT working. On a Proxmox VE 9 host with a Radeon 780M and
`pve-qemu-kvm` 11.1.3-4+virgl1+gpupv5 held, `status` told three GPU-PV VMs and one on AMD native
context apart, with the hookscript and daemon of each. In a Debian 13 container with real `dpkg`
and `apt-get`, the guard refused Proxmox's 11.1.4-1 over 11.1.3-4+gpupv3, let 11.1.3-4+gpupv4 in,
and let 11.1.4-1 in with `GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1`.

## Why its own pve-qemu-kvm

Proxmox starts every VM with `/usr/bin/qemu-system-x86_64` from its package `pve-qemu-kvm`, and a VM can't name another one. Proxmox's QEMU knows nothing of GPU-PV. Guesthouse's own QEMU has the devices, but none of Proxmox's patches: its backup, its machine types and the rest that `qemu-server` expects. And the devices can't be added from outside, as a VMBus device has to be inside QEMU's process, and Proxmox builds QEMU without modules.

So the package is Proxmox's, built from Proxmox's source, with the Windows guest's part of Guesthouse's patch at the end of its patch series. On 11.1.3-2, Proxmox's 74 patches and all of Guesthouse's touch no file in common, and they apply without a conflict. The six `hw/hyperv` commits apply on their own too. The rest of Guesthouse's patch is for Linux guests and the app's viewer, and isn't in the package.

For a VM without `vmbus-bridge` the six commits change nothing that runs. In `vmbus.c` the bridge gets two properties that default to 0 and a channel's offer gets a field, and `acpi-build.c` gets a branch that's only taken when the bridge has an MMIO window.

## The repository

The package is also in a signed apt repository, so there's nothing to build. Guesthouse's own deb is there beside it, the same file as in Guesthouse's apt repository, and `host` installs it from here, and so is `guesthouse-pve`, which [the one line](#the-one-line) installs. It has two suites. `testing` gets a new build the night Proxmox puts out a new `pve-qemu-kvm`, so Proxmox's fixes aren't held back for long, and the night after a change to the patches is merged, as the next `+gpupvN` of the same Proxmox version: `11.1.3-4+gpupv2` follows `11.1.3-4+gpupv1`. Each package names its patches' fingerprint in its field `Guesthouse-Patches`, which `apt show pve-qemu-kvm` prints and `build-pve-qemu-kvm.sh --fingerprint` prints for a checkout. `testing` also gets each Guesthouse release the day it's out, with the `guesthouse-pve` of the same release. Nothing reaches `stable` on its own: the Guesthouse, the `guesthouse-pve` and the `pve-qemu-kvm` that have run together with a GPU-PV VM on a real card go there together, as one set, so a host that takes them from `stable` runs Guesthouse's daemon with the QEMU and the scripts it was checked with. Each package has a build attestation, so `gh attestation verify FILE --repo ruxnlabs/guesthouse` checks it came from this repo's workflow. The key is the one Guesthouse's own packages use, with the fingerprint `80BE19F31995110352B875E22425E7C41C3ACA45`, and its public half is in this repo as [`packaging/packages/ruxn-pkg.asc`](../packaging/packages/ruxn-pkg.asc).

As root on the host, for `stable`:

```sh
install -d /etc/apt/keyrings
key=$(mktemp)
curl -fsSL https://pkg.ruxn.com/ruxn-pkg.gpg -o "$key"
gpg --show-keys --with-colons "$key" | grep -q '^fpr:::::::::80BE19F31995110352B875E22425E7C41C3ACA45:$' &&
  install -m 644 "$key" /etc/apt/keyrings/ruxn-pkg.gpg
rm -f "$key"
printf '%s\n' 'Types: deb' 'URIs: https://pkg.ruxn.com/proxmox' 'Suites: stable' 'Components: main' \
  'Signed-By: /etc/apt/keyrings/ruxn-pkg.gpg' >/etc/apt/sources.list.d/guesthouse-gpupv.sources
printf '%s\n' 'Package: pve-qemu-kvm' 'Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm' 'Pin-Priority: 1001' '' \
  'Package: pve-qemu-kvm' 'Pin: release o=Proxmox' 'Pin-Priority: -1' >/etc/apt/preferences.d/guesthouse-gpupv
apt update && apt install pve-qemu-kvm
```

For `testing`, write `testing` in place of `stable`. On a host that `host` set up, the key and the source are there already, and this pin takes the place of the one `host` wrote. [`qemu`](#putting-its-pve-qemu-kvm-in) above does these steps. The pin takes the place of the hold. It keeps `pve-qemu-kvm` to this repository's builds, even when Proxmox's is newer, and `apt upgrade` still takes each new build here. Its second part keeps Proxmox's own out even when this repository is no longer among apt's sources, as when its file is removed or turned off. Without that, the next `apt upgrade` after a newer Proxmox release would take Proxmox's, and VMs with the GPU wouldn't start on it. A package that's held already needs `apt-mark unhold pve-qemu-kvm` first. To go back to Proxmox's own on purpose, on a host without `host`'s setup, remove the two files, the source and the pin with both its parts (and run `guesthouse-pve guard disable` or `rm -f /etc/apt/apt.conf.d/90guesthouse-pve`, or set `GUESTHOUSE_PVE_ALLOW_STOCK_QEMU=1`, if the APT guard is active), then `apt update && apt install --allow-downgrades pve-qemu-kvm=VERSION` with Proxmox's version. On a host that `host` set up, the source brings Guesthouse too, so `host`'s pin goes back in place of this one instead, as `qemu` above says.

Between a new Proxmox release and its build here, `apt list --upgradable` shows nothing for `pve-qemu-kvm`, as the pin keeps Proxmox's out. A `qemu-server` that asks for a newer `pve-qemu-kvm` waits for that build too.

Both suites' indexes are signed again each day, and say how long they're good for.

The debug symbols aren't in the repository. They stay with the workflow's run for 30 days.

## Building the package

To build it yourself instead, or a version the repository doesn't have:

```
packaging/proxmox/build-pve-qemu-kvm.sh 11.1.3-4
```

The argument is what to build of `git.proxmox.com/git/pve-qemu.git`: a version, which is the commit Proxmox calls "bump version to 11.1.3-4", or a commit or a branch. `newest` builds the version of `pve-qemu-kvm` that Proxmox's `pve-no-subscription` repository has now. The package gets Proxmox's version with `+gpupv1` after it, and `--suffix` names another, such as one above the repository's newest. The script needs podman or docker and no root. It builds in a Debian 13 container, with the build's dependencies from Proxmox's `pve-no-subscription` repository, and checks Proxmox's archive key against the hash in the script. It takes about ten minutes, and leaves the package, its debug symbols and `SHA256SUMS` in `build/proxmox`. On a PC with little RAM, `DEB_BUILD_OPTIONS=parallel=3` before the command limits the build to three jobs. With 7 GiB and eight jobs, the kernel killed a compiler for want of memory.

It takes the patches from `qemu/qemu-gpupv.patch` in the same checkout: every commit that touches `hw/hyperv/` or `include/hw/hyperv/`. If one of those also touches anything but `hw/i386/acpi-build.c`, it stops, so a new commit is looked at before it goes into the package. `qemu/qemu-host-loopback.patch` goes in after them, whole: it gives QEMU's user network `host-loopback=off`, as every QEMU of Guesthouse's has, and changes nothing for a VM that doesn't ask for it. `--patches-only` writes the patches to `build/proxmox/patches` and stops there. `--fingerprint` prints the patches' fingerprint and stops: 16 hex digits of a hash of each patch's name and diffs, without commit ids, dates and git's index lines, so the same code written out again keeps it. The package carries it as `Guesthouse-Patches`, and the build checks it's there.

At the end it unpacks the package and looks in its QEMU's list for each device the VM's `args:` name, and for the bridge's `mmio-base`, and fails if one is missing.

The workflow `.github/workflows/proxmox.yml` runs the script for a pull request that changes the patch or the script, so a patch that stops applying fails there and names the patch and the file, and each night. At night `packaging/packages/proxmox-plan.sh` decides: it builds Proxmox's newest version when the repository has no package of it, or when the newest one's `Guesthouse-Patches` isn't the checkout's, and otherwise builds nothing. A build there goes into `testing`. A run by hand does the same for a version, or builds the suffix it's given. For a commit or a branch of `pve-qemu.git` it builds `+gpupv1`, and the publish step refuses it if that's published already. An index the plan can't read stops the night's run, rather than count from nothing.

`11.1.3-2+gpupv1` and the `11.1.3-4+gpupv1` that runs here were built with the same steps, by hand, before the script. The script has built `11.1.3-4+gpupv1` too, in 11 minutes with three jobs, and its package has the same files, version and dependencies as the one that runs.

### Building for AMD native context

To run a Windows GPU-PV guest alongside a Linux VM using AMD native context, build
QEMU with a private copy of virglrenderer. From a clone, for example:

```sh
packaging/proxmox/build-pve-qemu-kvm.sh --private-virgl --suffix +gpupv4 11.1.3-4
```

This puts `pve-qemu-kvm_11.1.3-4+gpupv4+virgl130~test1_amd64.deb` under
`build/proxmox-private-virgl/`. It builds against virglrenderer 1.3.0 with the
experimental AMD renderer and checks that the packaged QEMU loads its own copy
from `/usr/lib/x86_64-linux-gnu/pve-qemu-kvm/`. The system library stays in place.
The package records the source commit in `Guesthouse-Virgl`. With this option the
fingerprint covers the private build recipe too.

Use the local package with the hold described below. Run `guesthouse-pve check` and
`guesthouse-pve update --dry-run` before restarting guests. Rebuild the package for
updates to QEMU **and** the private renderer. Updating Debian's `libvirglrenderer1`
alone leaves the bundled copy unchanged. Relevant pull requests build both variants.
The nightly job still publishes the ordinary GPU-PV build only.

## Installing a build of your own

```
apt install ./pve-qemu-kvm_11.1.3-4+gpupv1_amd64.deb
apt-mark hold pve-qemu-kvm
```

It replaced one package, and added and removed nothing. VMs that are running keep the QEMU they started with until they're next started. `qemu` leaves a build like this alone while it's held and has the GPU-PV devices and what `setup-vm.sh` gives them.

The hold matters. `11.1.3-4+gpupv1` sorts above Proxmox's `11.1.3-4` and below its next release, so without the hold the next update puts Proxmox's package back, and every VM with GPU-PV words in its `args:` stops starting, as QEMU doesn't know the devices. Other VMs don't mind either package.

With the hold, Proxmox's QEMU fixes, security fixes among them, don't reach the host until a build of the new release is installed. `apt list --upgradable` shows when one is waiting. Each new `pve-qemu-kvm` from Proxmox needs a new build before it's installed, and `build-pve-qemu-kvm.sh newest` builds the one the repository has. A `qemu-server` that asks for a newer `pve-qemu-kvm` would be held back too.

To install a build over a held one, `apt install --allow-change-held-packages ./FILE`, then `apt-mark hold pve-qemu-kvm` again. A build that sorts lower also needs `--allow-downgrades`.

## The guest

The Windows here was made and installed with Guesthouse first, with `guesthouse-vm` on the host itself, as [without a window](headless.md) says. Then its disk went into a new Proxmox VM with `qm disk import`, with a new EFI disk and a new TPM state. With the render device at the PCI address Guesthouse had given it, Windows found the same GPU and needed nothing new.

A second VM was a Windows that already existed, with Guesthouse's files put into it by hand and no agent. That's a change of its own, and isn't on this page.

## Setting a VM up

```
/usr/share/guesthouse-pve/setup-vm.sh --user USER 101 MACHINE
```

It runs as root on the host, with the VM stopped, for a VM whose disk is a Guesthouse machine's, as above. It asks `guesthouse-vm command MACHINE`, as USER, for the GPU's words, and puts them at the start of the VM's `args:`, with the run folder of the VM's slot and with memory files named for the VM. It sets `memory:` to the machine's RAM, and `balloon: 0`. It puts the hookscript in the `local` storage's snippets, and names it as the VM's hookscript. From the package, that's `hookscript-snippet.sh` as `guesthouse-pve.sh`: a few lines that run the package's `/usr/share/guesthouse-pve/hookscript.sh`, so each `apt upgrade` of the package is the hookscript's too. On a host without the package, as after a restore on another host, the VM doesn't start, and the start's log says the package is missing. A VM that ran while the package was taken out still has its daemon and memory files when it stops: then the snippet stops the unit `guesthouse-daemon-VMID` and removes the two files in `/dev/shm`, and the sockets in the user's run folder stay until the next start. From a clone, it's `hookscript.sh` itself, as `guesthouse.sh`, a copy that stays as it is until `setup-vm.sh` runs again. The two have names of their own, so a VM that a clone set up keeps its copy when another VM is set up from the package, until `setup-vm.sh` from the package runs for it too. `check` takes either as Guesthouse's, and says when a VM's snippet needs the package and it isn't there. And it writes `/etc/guesthouse/proxmox/101.conf`, which the hookscript reads: the user, the slot, the RAM, the Guesthouse `machine=` ID, and the rest of the daemon's environment that `guesthouse-vm command` printed (`daemon_env=`), such as the card. Put switches of your own, such as `GUESTHOUSE_AMD_GIVE_WAY=1` for [sharing an AMD card](card-support.md#amd-environment-variables), on an `extra_daemon_env=` line instead (validated the same way and passed after `daemon_env=`). Re-running `setup-vm.sh` or `guesthouse-pve vm refresh` preserves `extra_daemon_env=` and any explicit `daemon=` path. A switch on `daemon_env=`, where these docs put them before, moves to `extra_daemon_env=` when `setup-vm.sh` runs again, and it says which. A name that `guesthouse-vm command` prints keeps its printed value.

- The slot is the lowest of 1 to 3 that no other VM's file names. Guesthouse's own machines take 0 first. `--slot` names one.
- The render device goes at `bus=pcie.0,addr=0x6`, which is where Guesthouse had it for the machine here. `--render-address` names another slot, and `none` leaves it to QEMU.
- Since 0.16, Guesthouse's agent in Windows, and its service's work at the console, run only while Windows sees the agent's virtio serial controller. `guesthouse-vm command` prints it at `addr=0x1d`, where Proxmox's q35 has USB, so it goes at `bus=pcie.0,addr=0x8`, which Proxmox leaves free. `--agent-address` names another slot, and `none` leaves it to QEMU. The port on it isn't taken: its socket would be made by QEMU, as root, in the user's run folder. The agent answers on QEMU's own network, so for a VM on a bridge the controller only lets the service do its work.
- `--ram` gives the guest other RAM than the machine's, and `--storage` another storage for the snippet.
- `--memfd` opts the VM into sealed memfds (see [below](#sealed-memfd-memory-opt-in)) and is preserved across re-runs; `--shm` switches it back to `/dev/shm`.
- The rest of `args:` stays as it was. Run it again after an update of Guesthouse, or for another slot or RAM, and it only replaces the GPU's words and the agent's controller.
- It stops if the VM hasn't `bios: ovmf` and a q35 machine type, and notes an `ostype` other than `win10` or `win11` and a `cpu` other than `host`. The disks, the TPM, the network and the rest of the config below are yours.
- Root runs what it writes, as QEMU's words and the daemon's environment, and those come from a program in the user's home. So it takes only words of the shapes `guesthouse-vm command` prints today, with this VM's paths, and stops at anything else. A newer Guesthouse that prints other words needs a newer script.
- If `qm set` fails, the VM and its file stay as they were.
- `--dry-run` prints the file and the `qm set` it would run, and changes nothing.

The hookscript does this, at each start and stop.

- In `pre-start`, it checks that `memory:` matches the RAM, that `args:` names the VM's memory files and the slot's sockets, that the QEMU Proxmox starts, `/usr/bin/kvm`, has each GPU device in `args:` and each property given to it there, that no other daemon of the user's is in the slot, that 2 GiB of RAM is left once the guest's is taken, and that `/dev/shm` has room for it. If any of that fails, the VM doesn't start. Then it starts the daemon as the user, as the systemd unit `guesthouse-daemon-VMID`, and waits for both sockets. The daemon's output goes to `daemon.out` in the run folder.
- For QEMU it reads `kvm -device help` and `kvm -device NAME,help`, as QEMU ends with 0 for a device it doesn't know too. Without `gpupv-global` it says the `pve-qemu-kvm` is Proxmox's own, or another without GPU-PV. With the devices but without a property, such as `owner=` in `11.1.3-4+gpupv1`, it says the build is older than the Guesthouse that set the VM up. Either way it names the package's version and what's missing. If QEMU lists nothing, it only warns, and the VM starts as before.
- In `post-stop`, it stops the unit and removes the sockets and the two memory files.
- The unit is ordered before `pve-guests.service`, so when the host shuts down, Proxmox shuts the guest down before the daemon stops. At boot, with `onboot: 1`, it waits up to 90 seconds for the user's `/run/user/UID`.

### Sealed memfd memory (opt-in)

By default, Proxmox VMs back guest RAM and the 64 GiB IO window with regular files in `/dev/shm`
(`memory_mode=shm`). The Linux kernel refuses to seal tmpfs files in `/dev/shm`, so `/dev/udmabuf`
rejects guest RAM ranges with `EINVAL` and the daemon falls back to slower address lookups; raising
`udmabuf.size_limit_mb` has no effect while `/dev/shm` files are used.

Opt a VM into sealed memfds with `setup-vm.sh --memfd`, which writes `memory_mode=memfd` to
`/etc/guesthouse/proxmox/VMID.conf` and points `args:` at `/run/guesthouse-pve/VMID/{ram,window}`.
Pass `setup-vm.sh --shm` to switch a VM back to regular `/dev/shm` files (`memory_mode=shm`).
At `pre-start`, `hookscript.sh` launches `/usr/share/guesthouse-pve/guesthouse-pve-memfd.py` as a
root-owned holder inside the VM's systemd unit. The holder creates sealed memfds
(`F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW`) for the 64 GiB sparse IO window
(`gpupv-iomem` / `gpupv-iomem-<slot>`) and the guest's RAM (`gpupv-ram` / `gpupv-ram-<slot>`), which
it claims in full before the start through a mapping that asks for huge pages, as Guesthouse's own
start does, and with `posix_fallocate` on a kernel before 5.14. It links `/run/guesthouse-pve/VMID/{ram,window}` to its own
root-owned `/proc/<pid>/fd/<n>` entries, and starts `guesthouse-daemon` after dropping privileges to
the configured Guesthouse user with the sealed memfds handed over on descriptors 12 and 13.

Single allocations above `udmabuf.size_limit_mb` (64 MiB by default) still fall back unless that
kernel parameter is raised. Do not restart the daemon while QEMU is running: QEMU continues holding
the old memfds.

What ran, on 19 December, from a build of `guesthouse-pve` 0.22.0-1: the Radeon 780M host on Proxmox
VE 9, kernel 7.0.14-34-pve, with `guesthouse` 0.22.0-1 and a Windows 11 VM. `setup-vm.sh --memfd`
wrote `memory_mode=memfd` and the VM's `/run/guesthouse-pve` paths, and `check` said the VM was ok.
At `qm start` the holder ran as root, with its links in a folder of root's at mode `0700`, and the
daemon ran as the user. `daemon.out` had no `/dev/udmabuf` refusals, and Windows had the Radeon 780M
with Direct3D 12. `qm shutdown` stopped the daemon and the holder and removed the VM's folder. That
build claimed the RAM with `posix_fallocate`. The claim on huge pages came after it.

## The VM's config

These are the lines that matter, as they ran, written out for VM 101 with the daemon in slot 1 of the user with uid 1000. `setup-vm.sh` writes the `args:`, `memory:` and `balloon:` lines:

```
bios: ovmf
machine: pc-q35-11.1
ostype: win11
cpu: host,flags=-nested-virt
memory: 8192
balloon: 0
vga: std,memory=8
efidisk0: ...,efitype=4m
tpmstate0: ...,version=v2.0
args: -device vmbus-bridge,mmio-base=0x10000000000,mmio-size=0x1000000000 -device hv-timesync -chardev socket,id=gpg,path=/run/user/1000/guesthouse/run-1/global.sock,reconnect-ms=500 -object memory-backend-file,id=gpio,size=64G,mem-path=/dev/shm/gpupv-window.101,share=on -device gpupv-global,chardev=gpg,instanceid=711dad3a-73ce-468b-90a9-ede6906841b2,iomem=gpio,iomem-base=0x10000000000 -chardev socket,id=gpv,path=/run/user/1000/guesthouse/run-1/vgpu.sock,reconnect-ms=500 -device gpupv-vgpu,chardev=gpv,instanceid=7a1e2f30-4c55-4d6e-9f10-0123456789ab -object memory-backend-file,id=ram0,size=8G,mem-path=/dev/shm/gpupv-ram.101,share=on -machine memory-backend=ram0 -device gpupv-render,channel=7a1e2f30-4c55-4d6e-9f10-0123456789ab,hostcaps=1,version=43,bus=pcie.0,addr=0x6 -device virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x8
```

- `args:` holds the GPU's words from `guesthouse-vm command NAME`, in its order: the bridge, the clock's service, the two sockets, the two memory files and the three GPU devices. With Guesthouse 0.16 or later, the agent's serial controller follows. By hand, copy `mmio-base` and `iomem-base` from what it prints for your PC, and `vendor-id` and `device-id` on `gpupv-render` if it prints them. `bus=pcie.0,addr=` puts the render device where Guesthouse had it. Without it, Windows found the device at a new address and installed its driver again by itself.
- `memory:` is in MiB, and has to match the RAM backend's `size=` and the daemon's `GUESTHOUSE_RAM`. Proxmox passes `-m` from it, and `-machine memory-backend=ram0` makes the file the guest's RAM.
- `balloon: 0`, as the RAM file is taken whole at the start. A balloon wasn't tried.
- `vga: std` shows the firmware and the boot. After that, Windows draws its desktop on Guesthouse's display driver, and Proxmox's console stays black. Use Remote Desktop or another remote desktop program.
- `cpu: host,flags=-nested-virt` is Proxmox's word with Hyper-V's flags for `ostype: win11`, with `svm` off, as Guesthouse has it. Guesthouse's three more flags, `hv-stimer-direct`, `hv-frequencies` and `hv-tlbflush`, weren't needed.
- The rest is Proxmox's as usual. A SATA disk and a VirtIO SCSI disk both ran, and so did a VirtIO network card on a bridge, three USB devices from the host with `usbN: host=`, and both `localtime: 0` and Proxmox's default for Windows.

## The daemon beside it

Each VM has its own daemon, as [standalone](standalone.md) describes: started before QEMU, with `GUESTHOUSE_RAM_FILE` and `GUESTHOUSE_WINDOW_FILE` on `/dev/shm`, `GUESTHOUSE_SLOT`, `GUESTHOUSE_RAM` and `GUESTHOUSE_AMD_CARD`, and stopped after QEMU has gone, with the two files removed. It runs as the ordinary user that installed Guesthouse and ran its setup, and reads that user's store.

- Proxmox runs QEMU as root. It opened the user's memory files, which are mode 600, and both sockets.
- The user needs lingering on, with `loginctl enable-linger`, so that `/run/user/UID` is there without a login.
- A backup of a VM that's off starts QEMU paused, so the daemon has to come up for it as well.
- `hookscript.sh` does this, as [setting a VM up](#setting-a-vm-up) says.

## What ran

| | | Build |
|---|---|---|
| `qm start` and `qm shutdown` | the GPU is working after each | both |
| A timer that runs `qm start` each morning and `qm shutdown` each evening | | both |
| A restart inside Windows | the GPU is working after it | `+virgl1+gpupv1` |
| `qm stop`, the power cut | the next start is fine, and Windows notes the unclean end | `+virgl1+gpupv1` |
| Backup to Proxmox Backup Server, VM running | snapshot mode, 64 GiB in 8 minutes, the guest kept running, and the GPU was fine after | `+virgl1+gpupv1` |
| Backup, VM off | 1 minute. QEMU and the daemon start for it and stop after | `+virgl1+gpupv1` |
| Backup of a 980 GiB VM, running | 1 hour 39 minutes | `+virgl1+gpupv1` |
| `qmrestore` as a new VM | the config comes with `args:` and the hookscript. The paths in `args:` name the old VM and needed changing, then it started with the GPU working | `+virgl1+gpupv1` |
| Two GPU-PV VMs at once | both GPUs working | both |
| A USB licence dongle passed through | works in Windows | both |
| #271's video, `GUESTHOUSE_AMD_VIDEO=1` with `_CLOSE=1` and `_REST=1500` | a RustDesk session encoded 3440x1440 with `hevc_amf` on the earlier build. On both, RustDesk's codec probe opened its six encoders at each start of the service | both |
| Four guests on the card, below | | `+gpupv1` |
| 0.7.5's own daemon, in both VMs | the GPU is working. With the video switches, RustDesk's probe opened its six encoders, and each was closed | `11.1.3-4+gpupv1` |
| A reboot of the host, with one VM on `onboot: 1` | Proxmox shut the guest down, and its daemon stopped 3 seconds later. After the boot the VM started by itself, with the GPU working | `11.1.3-4+gpupv1` |
| `setup-vm.sh` and `hookscript.sh`, on the imported VM | the `args:` it wrote was the same, word for word, as the one that had run, and run again it left them so. `qm start` started the daemon and the GPU was working, and `qm shutdown` stopped it and removed the files. With `memory:` changed, the start was refused | `11.1.3-4+gpupv1` |

All but the last row ran with a config written by hand and with the hookscript that `hookscript.sh` was written from, which takes the same steps in the same order. It also ran a watcher beside each VM, which isn't part of this.

GravityMark 1.89, Direct3D 12, 1920x1080, was 6599 in the imported VM and 6531 in the other one on the earlier build, 6447 in the imported one on `11.1.3-2+gpupv1`, beside the other VM, and 6468 there on `11.1.3-4+gpupv1` with 0.7.5's daemon. The same Windows under Guesthouse's own start was 6287 to 6553.

Four guests shared the card at once, by three routes: the two Windows VMs on GPU-PV, a Debian VM on Proxmox's VirGL (`vga: virtio-gl`), and a container given `/dev/dri/renderD128`. Nothing failed and nothing reset.

| | Windows A, GravityMark | Windows B, GravityMark | Debian VM, glmark2 | Container, vkmark |
|---|---|---|---|---|
| each alone | 6243 | 6169 | 75 | 4624 |
| both Windows | 2950 | 2961 | | |
| all four | 2945 | 2973 | 8 | 163 |

From amdgpu's counts in fdinfo, the two Windows guests had 49 % and 47 % of the card's 3D time. Beside them, the two small Linux loads got 5 % and 1 %.

## Things to know

- **Don't install `qemu-utils`.** On Proxmox it removes `proxmox-ve`, `pve-manager`, `pve-qemu-kvm` and `qemu-server`. Proxmox's own packages have `qemu-img` already. Guesthouse's setup check named it on every Debian host up to 0.7.0. Since 0.7.1 it names a package only for a tool that's missing, so on Proxmox it doesn't.
- **Landlock is off in Proxmox's kernel.** Without it Guesthouse won't start a GPU machine of its own unless the machine is allowed to run unjailed, and the guest has to be made and started with Guesthouse first. The host here runs with `lsm=landlock,lockdown,yama,integrity,apparmor` on the kernel's line, which is Proxmox's list with Landlock first. A daemon on a host without it wasn't tried.
- **Proxmox doesn't count the guest's RAM.** By default it's a file in `/dev/shm` (or with `--memfd`, a sealed memfd held by the root-owned holder beside the daemon), so Proxmox shows a VM using under 100 MiB, while the whole of its RAM is taken from the start. Leave room for it yourself, and with the default `/dev/shm` mode also leave room in `/dev/shm`, which is half the RAM by default.
- **The three RAM sizes go together.** `memory:`, the `size=` of the RAM backend and `GUESTHOUSE_RAM`. `setup-vm.sh` sets all three, and the hookscript refuses to start a VM when they differ, so what QEMU does then wasn't seen.
- **A restore to another VM ID** keeps the old ID wherever `args:` has it, as in the memory files' names above, and has no file in `/etc/guesthouse/proxmox`. `setup-vm.sh` for the new ID should put both right, which hasn't been tried.
- **A start that QEMU refuses** ends with an error in Proxmox's task, after the hookscript has started the daemon. When that happened here, on a wrong device word in `args:`, the daemon saw QEMU go and ended by itself 5 seconds later, and the memory files were gone. A daemon that's left is stopped by the VM's next start, or by `systemctl stop guesthouse-daemon-VMID`. A start cut off before QEMU, as when `qm start` itself was ended, leaves the daemon and both memory files, which hold the guest's RAM, the same way. That happened here once, and the next start took over.
- **Remote Desktop on a bridge.** Guesthouse sets Windows' firewall up for its own network, and lets port 3389 in only from 10.0.2.2, the host there. A VM on a Proxmox bridge has no such host, so Remote Desktop from the LAN stays shut until a rule in Windows lets it in. A tester on Proxmox ran into this after `--remote-desktop on`. Proxmox's console is black after the boot, and Windows+P with Duplicate put the desktop there for him.
- **Removing a VM** leaves its file in `/etc/guesthouse/proxmox`, and `setup-vm.sh` counts its slot as taken until the file goes. `guesthouse-pve vm cleanup` removes orphaned config files.
- **Four daemons at most** for one user at a time, one in each slot, and Guesthouse's own machines use the same slots.
- **QEMU runs as root, without Guesthouse's jail.** That's how Proxmox runs every VM. The daemon is still jailed. `setup-vm.sh` gives both channels the user's uid as `owner=`, and each takes a daemon only from that user's socket and holds at most 16 MiB of its frames for the guest. A `pve-qemu-kvm` built before that doesn't know `owner=`, and the VM doesn't start on it. `testing`'s `11.1.3-4+gpupv1` of 27 November is one: `-device gpupv-global,help` lists no `owner`. `check` says so, and `qemu` puts in a newer one. Or build it again with `build-pve-qemu-kvm.sh`, then run `setup-vm.sh` again.

## Not tried

- `hookscript.sh` itself at a reboot of the host, and for a backup. Both ran with the hookscript it was written from.
- A run from the published one line through the packaged assistant to a new VM on a fresh host.
- The `qemu` command with the release packages on a Proxmox host. The 10 December repository build was put in by hand.
- `setup-vm.sh` for more than one VM, and for a VM that isn't a copy of a Guesthouse machine.
- GPU-PV on Proxmox with an NVIDIA or Intel card.
- Live migration, HA and clusters, snapshots with or without RAM, suspend to disk, memory hotplug and the balloon.
- Linux guests with the Windows GPU-PV devices. Linux on AMD native context uses virtio-gpu instead.
- A release's daemon between 0.7.1 and 0.7.4, and any `pve-qemu-kvm` other than the ones above.
- A remote desktop session on 0.7.5's daemon with the video switches. Its codec probe ran, a session hasn't yet.
- `setup.sh --update` and `guesthouse-pve update` (applying upgrades) on a live Proxmox host. They have run on made-up hosts in `tests/proxmox/run.sh`, and the apply path in a Debian 13 container, before it asked again after a source, pin or hold change and installed exact versions.
- The guard refusing a `pve-qemu-kvm` on a live host. On the nested host above it refused Proxmox's over Proxmox's own, which it lets through now.
- `guesthouse-pve vm refresh --all` on a live host, and what `vm refresh` and `vm cleanup` gained after the runs in [refreshing and cleaning up VMs](#refreshing-and-cleaning-up-vms): leaving a reused VM ID alone, refusing an empty `/etc/pve/qemu-server`, and moving words from `daemon_env=` to `extra_daemon_env=`.
- Sealed memfds with a `vzdump` backup or a restart of the daemon, and their RAM claimed on huge pages on a Proxmox host.
- More than a few days' running.
