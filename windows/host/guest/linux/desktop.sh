#!/bin/sh
# Run as a machine made with a desktop installs: the new system gets GNOME, KDE Plasma, Sway or
# Hyprland, drawn by
# the host's GPU through ghkms and Guesthouse's Mesa, and shown in the Windows host's own viewer by
# the presenter. Ubuntu's install.sh runs it from the installer, on the new system at /target;
# Fedora's kickstart runs it inside the new system, at /. The installer's network fetches the
# packages, so the machine is "Installing" until this is done, and a failure fails the install.
#
# ghkms itself is built at the first start by gpu.sh, like dxgkrnl (it needs the running kernel's
# headers); the display manager waits for that (gdm's drop-in below). Hyper-V's own display stays
# for the console, hidden from the compositors.
#
# Usage: desktop.sh gnome|plasma|sway|hyprland PAYLOAD TARGET USER
#   PAYLOAD holds the presenter, and ghkms-mesa.tar.gz (Guesthouse's Mesa, built for this release) or,
#   for a release with no build of it, mesa-patches/ and build.sh to build it here.
set -eu
desktop=$1
payload=$2
target=$3
user=$4

say() {
    printf 'guesthouse: desktop: %s\n' "$*" > /dev/ttyS0
    printf 'desktop: %s\n' "$*"
}
in_target() {
    if [ "$target" = / ]; then
        "$@"
    elif [ "$target" = /target ] && command -v in-target > /dev/null; then
        in-target "$@" # Debian's installer: it mounts what the target needs
    elif command -v curtin > /dev/null; then
        # Ubuntu's installer: a plain chroot there has no name resolution (seen: apt can't reach
        # the archive), curtin's gives it the installer's.
        curtin in-target --target="$target" -- "$@"
    elif command -v arch-chroot > /dev/null; then
        arch-chroot "$target" "$@"
    else
        chroot "$target" "$@"
    fi
}

# On Guesthouse's own VMM there is no ghkms, nothing for the presenter to reach, and no GPU-PV for our
# Mesa. The desktop is then on the framebuffer that the firmware leaves, by the kernel's simple driver,
# or on Debian by Xorg, drawn by the processor with the release's own Mesa. That VMM can have Hyper-V's
# bus too, for the clock, so its name in the firmware's tables tells the two apart.
if [ -d /sys/bus/vmbus ] && ! grep -qsx Guesthouse /sys/class/dmi/id/sys_vendor; then on_hyper_v=yes; else on_hyper_v=no; fi

distro=$(. "$target/etc/os-release" && echo "$ID")
# gdm is the display manager for every desktop: it's the one seen working on ghkms (sddm isn't yet),
# and it starts GNOME, Plasma, Sway and Hyprland sessions alike.
case $distro in
ubuntu | debian) gdm=gdm3 ;;
*) gdm=gdm ;;
esac
case $distro/$desktop in
ubuntu/gnome) packages="ubuntu-desktop-minimal" session=ubuntu ;;
debian/gnome) packages="gnome-core" session=gnome ;;
fedora/gnome) packages="@gnome-desktop" session=gnome ;;
arch/gnome) packages="gnome-shell evolution-data-server gnome-session gnome-control-center gnome-console nautilus" session=gnome ;;
ubuntu/plasma | debian/plasma) packages="kde-plasma-desktop" session=plasma ;;
fedora/plasma) packages="@kde-desktop" session=plasma ;;
arch/plasma) packages="plasma-desktop konsole dolphin" session=plasma ;;
# Debian and Ubuntu keep the wallpaper Sway's own config names in a package of its own (seen: black).
ubuntu/sway | debian/sway) packages="sway swaybg sway-backgrounds foot wmenu" session=sway ;;
*/sway) packages="sway swaybg foot wmenu" session=sway ;;
*/hyprland) packages="hyprland kitty" session=hyprland ;;
*)
    say "no desktop '$desktop' for $distro"
    exit 1
    ;;
esac
packages="$gdm $packages"
# What the clipboard's helper (gpu.sh puts it in place) reaches the desktop's clipboard with.
case $distro/$desktop in
ubuntu/gnome | debian/gnome) packages="$packages python3-gi" ;;
fedora/gnome) packages="$packages python3-gobject" ;;
arch/gnome) packages="$packages python-gobject" ;;
# Plasma may also run on X11.
arch/plasma) packages="$packages python wl-clipboard xclip" ;;
*/plasma) packages="$packages wl-clipboard xclip" ;;
arch/*) packages="$packages python wl-clipboard" ;;
*) packages="$packages wl-clipboard" ;;
esac
# Debian's kernel has no simple driver for a display, only the older framebuffer, which only Xorg draws on
# (seen). gdm falls back to that by itself for GNOME, but Plasma's session on it has another name.
if [ "$on_hyper_v" = no ] && [ "$distro" = debian ]; then
    case $desktop in
    plasma)
        packages="$packages kwin-x11 xserver-xorg"
        session=plasmax11
        ;;
    sway | hyprland)
        say "$desktop needs a display that Debian's kernel doesn't have on Guesthouse's own VMM: choose GNOME, Plasma or another distribution"
        exit 1
        ;;
    esac
fi
if [ "$on_hyper_v" = yes ]; then
    [ -f "$payload/guesthouse-presenter" ] && { [ -f "$payload/ghkms-mesa.tar.gz" ] || [ -d "$payload/mesa-patches" ]; } || {
        say "no desktop files at $payload"
        exit 1
    }
fi

# What Guesthouse's Mesa links to, as a desktop may not bring all of it (ldd of its libraries on each
# release), and what gpu.sh builds ghkms and dxgkrnl with.
say "installing $desktop ($packages) on $distro"
case $distro in
ubuntu)
    curtin in-target --target="$target" -- sh -c \
        'echo "gdm3 shared/default-x-display-manager select gdm3" | debconf-set-selections'
    curtin in-target --target="$target" -- env DEBIAN_FRONTEND=noninteractive apt-get update -q
    curtin in-target --target="$target" -- env DEBIAN_FRONTEND=noninteractive apt-get install -y -q \
        $packages libllvm22 libz3-4 libdisplay-info3 libsensors5 libxml2-16 libedit2 libxshmfence1 \
        libx11-xcb1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 libxcb-sync1 libxcb-xfixes0 \
        libwayland-client0 libdrm2 libexpat1 libzstd1 build-essential git
    curtin in-target --target="$target" -- env DEBIAN_FRONTEND=noninteractive dpkg-reconfigure gdm3 || true
    echo /usr/sbin/gdm3 > "$target/etc/X11/default-display-manager"
    gdm_conf=$target/etc/gdm3/custom.conf
    ;;
debian)
    # Its Mesa is built here (below), which brings what it links to.
    in_target sh -c 'echo "gdm3 shared/default-x-display-manager select gdm3" | debconf-set-selections'
    in_target env DEBIAN_FRONTEND=noninteractive apt-get update -q
    in_target env DEBIAN_FRONTEND=noninteractive apt-get install -y -q $packages build-essential git
    echo /usr/sbin/gdm3 > "$target/etc/X11/default-display-manager"
    gdm_conf=$target/etc/gdm3/daemon.conf
    ;;
fedora)
    in_target dnf install -y $packages llvm-libs spirv-tools-libs libdisplay-info lm_sensors-libs libedit \
        libxml2 libxshmfence libX11-xcb libxcb libwayland-client expat zlib-ng-compat libzstd gcc make git
    gdm_conf=$target/etc/gdm/custom.conf
    ;;
arch)
    in_target pacman -S --needed --noconfirm $packages base-devel git
    gdm_conf=$target/etc/gdm/custom.conf
    ;;
esac

if [ "$on_hyper_v" = yes ]; then
    say "Guesthouse's Mesa into /opt/ghkms-mesa"
    rm -rf "$target/opt/ghkms-mesa"
    mkdir -p "$target/opt"
    if [ -f "$payload/ghkms-mesa.tar.gz" ]; then
        tar -xzf "$payload/ghkms-mesa.tar.gz" -C "$target/opt"
    else
        # No build of it for this release beside the service (Debian and Arch, a rolling release, have
        # none): it's built here from upstream Mesa and Guesthouse's patches, as the release builds are.
        say "building Guesthouse's Mesa on $distro (this takes a while)"
        mkdir -p "$target/var/tmp/guesthouse-mesa"
        cp -r "$payload/mesa-patches" "$payload/build.sh" "$target/var/tmp/guesthouse-mesa/"
        # Its output goes to the build's log; on a failure the end of it goes to the serial port too, as
        # an installer may keep what its commands print out of sight (subiquity: the journal).
        if ! in_target bash /var/tmp/guesthouse-mesa/build.sh /var/tmp/guesthouse-mesa/mesa-patches \
            /var/tmp/guesthouse-mesa/out > "$target/var/tmp/guesthouse-mesa/build.log" 2>&1; then
            say "the Mesa build failed; its log ends:"
            tail -n 40 "$target/var/tmp/guesthouse-mesa/build.log" | sed 's/^/guesthouse: mesa: /' > /dev/ttyS0
            tail -n 40 "$target/var/tmp/guesthouse-mesa/build.log"
            exit 1
        fi
        tar -xzf "$target"/var/tmp/guesthouse-mesa/out/*/ghkms-mesa.tar.gz -C "$target/opt"
        rm -rf "$target/var/tmp/guesthouse-mesa" "$target/opt/src/ghkms-mesa" "$target/opt/src/libdrm"
    fi
    # First in the loader's cache, so every program (kwin_wayland included, which ignores
    # LD_LIBRARY_PATH) gets it, and Vulkan programs Dozen. Debian's and Ubuntu's is lib/x86_64-linux-gnu,
    # Fedora's lib64, Arch's lib: the first, in that order, that holds Mesa (ls sorts, so lib came first
    # on Debian, which holds only the folder; seen).
    for libdir in lib/x86_64-linux-gnu lib64 lib; do
        [ -e "$target/opt/ghkms-mesa/$libdir/libgbm.so.1" ] && break
    done
    echo "/opt/ghkms-mesa/$libdir" > "$target/etc/ld.so.conf.d/00-ghkms-mesa.conf"
    in_target ldconfig
    mkdir -p "$target/etc/vulkan/icd.d"
    cp "$target/opt/ghkms-mesa/share/vulkan/icd.d/dzn_icd.x86_64.json" "$target/etc/vulkan/icd.d/"

    say "ghkms as the desktop's display"
    echo ghkms > "$target/etc/modules-load.d/ghkms.conf"
    cat > "$target/etc/udev/rules.d/70-ghkms.rules" << 'EOF'
# ghkms is the desktop's display; Hyper-V's own stays for the console only.
SUBSYSTEM=="drm", KERNEL=="card*", KERNELS=="ghkms", SYMLINK+="dri/ghkms"
SUBSYSTEM=="drm", KERNEL=="card*", DRIVERS=="hyperv_drm", TAG+="mutter-device-ignore"
EOF
    mkdir -p "$target/etc/environment.d"
    echo KWIN_DRM_DEVICES=/dev/dri/ghkms > "$target/etc/environment.d/90-ghkms.conf"
    # Sway (wlroots) takes its display from WLR_DRM_DEVICES, Hyprland (aquamarine) from AQ_DRM_DEVICES.
    # gdm starts them with pam_env, which reads /etc/environment and not environment.d (guess), so it
    # goes in both.
    case $desktop in
    sway) display_variable=WLR_DRM_DEVICES ;;
    hyprland) display_variable=AQ_DRM_DEVICES ;;
    *) display_variable= ;;
    esac
    if [ -n "$display_variable" ]; then
        echo "$display_variable=/dev/dri/ghkms" >> "$target/etc/environment.d/90-ghkms.conf"
        grep -q "^$display_variable=" "$target/etc/environment" 2> /dev/null ||
            echo "$display_variable=/dev/dri/ghkms" >> "$target/etc/environment"
    fi
elif [ "$desktop" = sway ]; then
    # wlroots draws with no graphics card only if it is told to.
    grep -q "^WLR_RENDERER=" "$target/etc/environment" 2> /dev/null ||
        echo WLR_RENDERER=pixman >> "$target/etc/environment"
fi
mkdir -p "$target/etc/guesthouse"
echo "$desktop" > "$target/etc/guesthouse/desktop"

if [ "$on_hyper_v" = yes ]; then
    say "the presenter, for the host's viewer"
    install -D -m 0755 "$payload/guesthouse-presenter" "$target/usr/lib/guesthouse/guesthouse-presenter"
    cp "$target/usr/lib/guesthouse/guesthouse-presenter.service" "$target/etc/systemd/system/"
    in_target systemctl enable guesthouse-presenter.service
fi

# gdm is the display manager. A package's own enabling doesn't take inside the installer (seen: gdm
# installed, disabled, no display-manager.service), so it's enabled here, which makes that alias too.
# Fedora's KDE brings Plasma's own login manager, which holds display-manager.service (seen):
# gdm takes it over.
for other in plasmalogin.service sddm.service; do
    in_target systemctl disable "$other" 2> /dev/null || true
done
in_target systemctl enable --force gdm.service
# Debian's gdm.service has no [Install] (its package links the alias from its own script, which
# doesn't run here), so enabling it links nothing (seen): the alias is made here.
if [ ! -L "$target/etc/systemd/system/display-manager.service" ]; then
    ln -sf /usr/lib/systemd/system/gdm.service "$target/etc/systemd/system/display-manager.service"
fi
# The display manager starts once gpu.sh has loaded dxgkrnl and ghkms (built at the first start).
mkdir -p "$target/etc/systemd/system/gdm.service.d"
cat > "$target/etc/systemd/system/gdm.service.d/guesthouse.conf" << 'EOF'
[Unit]
Wants=guesthouse-gpu.service
After=guesthouse-gpu.service
EOF

say "signing $user in at start, in the $session session"
mkdir -p "$(dirname "$gdm_conf")"
cat > "$gdm_conf" << EOF
[daemon]
AutomaticLoginEnable=true
AutomaticLogin=$user
WaylandEnable=true
EOF
mkdir -p "$target/var/lib/AccountsService/users"
printf '[User]\nSession=%s\nSystemAccount=false\n' "$session" > "$target/var/lib/AccountsService/users/$user"
home=$target/home/$user
mkdir -p "$home/.config"
echo yes > "$home/.config/gnome-initial-setup-done"
# Ubuntu's initial setup also shows its welcome (--upgrade-user) unless this release's stamp is there.
release=$(. "$target/etc/os-release" && echo "${VERSION_ID:-}")
mkdir -p "$home/.config/gnome-initial-setup"
touch "$home/.config/gnome-initial-setup/upgrade-$release-done"
printf '[Daemon]\nAutolock=false\nLockOnResume=false\n' > "$home/.config/kscreenlockerrc"
# Plasma dims an idle screen and turns it off (seen: a dimmed desktop in the viewer), and sleeps.
printf '[AC][Display]\nDimDisplayWhenIdle=false\nTurnOffDisplayWhenIdle=false\n\n[AC][SuspendAndShutdown]\nAutoSuspendAction=0\n' \
    > "$home/.config/powerdevilrc"
# Plasma's Welcome Center opens at the first login unless it has seen this Plasma (seen on Fedora).
printf '[General]\nLastSeenVersion=99.0.0\nShowUpdatePage=false\n' > "$home/.config/plasma-welcomerc"
# Hyprland writes a config of its own with a warning across the top when the user has none (seen on
# Arch); the example it ships is the same with no warning.
for example in hyprland.lua hyprland.conf; do
    if [ -f "$target/usr/share/hypr/$example" ]; then
        mkdir -p "$home/.config/hypr"
        cp "$target/usr/share/hypr/$example" "$home/.config/hypr/$example"
        break
    fi
done
in_target chown -R "$user:$user" "/home/$user/.config"
# A virtual machine doesn't sleep or lock on its own: the host's own lock covers it.
in_target systemctl mask sleep.target suspend.target hibernate.target hybrid-sleep.target
mkdir -p "$target/etc/dconf/db/local.d" "$target/etc/dconf/profile"
printf 'user-db:user\nsystem-db:local\n' > "$target/etc/dconf/profile/user"
cat > "$target/etc/dconf/db/local.d/00-guesthouse" << 'EOF'
[org/gnome/desktop/session]
idle-delay=uint32 0

[org/gnome/desktop/screensaver]
lock-enabled=false

[org/gnome/settings-daemon/plugins/power]
sleep-inactive-ac-type='nothing'

[org/gnome/shell]
welcome-dialog-last-shown-version='999'
EOF
in_target dconf update 2> /dev/null || true
in_target systemctl set-default graphical.target
say "done"
