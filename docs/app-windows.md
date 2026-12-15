# Osmose on macOS and app windows on Linux

Osmose shows each Windows program in its own window on your Mac desktop. Linux provides the same feature under Apps. Notepad opens next to your browser and can be moved, resized, minimized and closed like any other window. It is off for every machine until you switch it on.

The other way to look at a machine is Show Screen, which is the whole Windows desktop in one window. A machine shows one or the other. Pressing Show Screen closes the app windows. On Linux, close the screen before opening a program. On macOS, opening a program switches the same viewer to Osmose.

## macOS on Apple silicon

Use a Windows 11 ARM64 machine with Kosmodrom, virtio-win serial (vioser) and a signed-in Windows user. The Mac app, agent and screen viewer must all support Osmose.

1. Select the Windows machine, open **Osmose** and turn on **Enable Osmose**. Start the machine, or restart it if already running. The switch is off by default and adds a private port only at the next boot.
2. On first use, choose **Copy Osmose Helper to Windows Desktop** if the build includes the helper. Otherwise drag `GuesthouseOsmose.exe` onto **Show Screen**. In Windows, open the file as your ordinary user. For future sign-ins, put a shortcut to it in the folder opened by **Win+R** and `shell:startup`. Keep just one copy running. If you already have a startup shortcut to an older helper, update its target.
3. Return to **Osmose** and choose **Open**. Notepad, Calculator and File Explorer are always offered. The page also reads Start menu shortcuts from the signed-in session. **Show All** includes help and uninstall shortcuts. A program must be installed in Windows. Open can start a stopped VM, which requires the helper to start at sign-in.
4. Use the Mac title bar to move, minimize, resize or close a window. Closing asks the Windows program, so it can still ask to save. The viewer has one Dock tile per machine. Its menu lists windows and programs selected with **In Dock Menu**. The tile follows the active program’s icon when available.
5. Choose **Show Screen** in Guesthouse or the viewer’s Dock menu to leave the apps running on the Windows desktop. Switching off Osmose also returns to the desktop. To remove the helper, remove its Startup shortcut and exit the process in Windows.

### If Notepad accepts typing but stays black

Choose **Show Screen**. If the editor, menus and tabs are also missing on the Windows desktop, check **Display → Guesthouse Graphics Driver**. Osmose links to this page when Windows reports a driver older than 0.3.242. Starting with that package, Kosmodrom can retry with a smaller graphics context when Windows cannot supply a large contiguous memory block.

Save open work before updating. With the VM off, use the driver update on **Display** when a suitable package is offered, then start the VM and allow Windows to finish any restart. Confirm the installed version and reopen Notepad. Osmose never closes the editor to recover a missing picture.

Use the full Windows package, including its **Guesthouse Display Resize** sign-in task. Installing just the display INF can leave Windows spanning the boot display and Kosmodrom. If all programs disappear while Windows still shows a wallpaper, check that only the Kosmodrom display is active.

### Building for the Mac

Build the guest program on Windows with `cargo build --locked --release -p guesthouse-guest --target aarch64-pc-windows-msvc`. Set `GUESTHOUSE_WINDOWS_APP_HELPER` to the absolute path of that `guesthouse-guest.exe` when running `mac/build.sh`. The app bundles the copy as `GuesthouseOsmose.exe`. The filename selects the session helper when double-clicked. The Mac nightly workflow currently omits this helper. For a build without it, rename the Windows binary to `GuesthouseOsmose.exe` and copy it to the guest. A separate copy can also run as `guesthouse-guest.exe viewer app-windows-serial`.

The viewer consumes one rmframes subscription and uses one Metal command buffer for all crops of an incoming frame. Input uses the existing QMP connection. The app talks to the viewer through `apps.ctl` in the private run folder. The guest helper opens `com.ruxn.guesthouse.apps` there through QEMU’s `apps.sock`. A catalog request does not start the DWM overlay. The driving connection starts it and uses the same window messages as Linux. Ending that connection releases the parked windows. No guest network is required.

### Mac limits

The windows share one guest monitor and a single keyboard focus. Click a window or select its title in the Dock menu to give it the keyboard. During the switch, Osmose holds the first keystrokes until Windows confirms focus. If the window loses focus or Windows does not respond within a second, Osmose discards those keystrokes.

Very large or numerous windows can run out of space. The viewer keeps the current Windows resolution and DPI. If a second window is covered on arrival or you select a covered window from the Dock, Osmose asks resizable windows to fit side by side. A dialog can temporarily prevent an app from resizing. Dismiss the dialog before resizing that window. For more room, set a larger resolution in Show Screen first. Osmose uses SDR. The Windows title bar remains visible inside the Mac frame. Secure and locked desktops temporarily use the whole screen. Separate Dock processes for each Windows program are not provided.

## Linux prerequisites

- A Windows machine made by Guesthouse, with its agent working. Ubuntu and plain machines don't have it.
- A Wayland session on the host. The picture of each window is handed to the compositor as it comes from the guest, and that takes Wayland. In an X11 session the viewer says so and exits with an error. The machine's own screen still works there.

## Switching it on under Linux

Open the machine's settings, go to the Apps page and turn on Show Apps as Their Own Windows. It counts from the machine's next start, so restart a running machine. The same switch from a terminal is `guesthouse-vm set NAME app-windows on`.

The Apps page lists the programs Windows has in its Start menu. Open starts one, and starts the machine first if it is off. The In Launcher switch puts the program in your desktop's menu, as `Notepad (Office PC)` with the program's icon. Show All adds the uninstallers and help files that are left out at first. The machine's card also has Open Another App.

From a terminal, `guesthouse --app NAME PROGRAM` does the same as Open for a program given by its path or name in Windows, such as `notepad.exe`, and `guesthouse --app NAME --start-menu ID` takes a Start menu id as `guesthouse-vm apps NAME` lists them. [The commands](headless.md#one-step-from-a-click-to-a-window) have the rest.

## How it works under Linux

A small helper runs in the Windows session. It tells Guesthouse where each program window is, and Guesthouse opens a window on the host for each one. The helper is started through the agent when it is needed. It listens only to the host, and only to a caller that shows it has the key of the helper's start, which the guest makes anew at each start and only the agent and the app learn. The helper shows the app it has the key too, and neither sends it. The picture comes from the guest's frames without a copy, and a click, a key or a scroll on the host window goes to the guest's window. Menus and drop-downs are popups of the window they belong to. A host window's size is asked of the guest's window, and the guest's window can ask for a size of its own.

When the helper ends, because the machine goes back to Show Screen or the helper is stopped, it puts back what it changed as far as it can. Each window it moved goes back to where it was, unless it has been closed, minimized or maximized since, and Windows' scale goes back to what it was. If the helper is killed or the guest is turned off first, nothing is put back. The windows stay where the helper put them, and Windows keeps the scale it was set to.

Opening a window starts one viewer for the machine. It stays while the machine runs, even when no window is open, and ends when the machine stops.

## Linux limits

- The secure desktop, which shows for the User Account Control prompt, and the lock screen, show as one window of the whole screen. The programs are left where they are meanwhile and take no input.
- Rounded window corners show dark in the corners.
- Resizing is new and has had little testing.
- It was tried on KDE Plasma with an NVIDIA card and a Windows 11 guest. On GNOME, sway, Hyprland and niri the pictures show, but whether the mouse and keyboard work there has not been checked. COSMIC works in part. X11 is not supported.
- A program that has no Start menu shortcut, such as the Store's Notepad and Calculator, is not listed on the Apps page. Open it by name from a terminal.
