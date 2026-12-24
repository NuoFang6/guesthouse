# Osmose on macOS and app windows on Linux

Osmose shows each Windows program in its own window on your Mac desktop. Linux provides the same feature under Apps. Notepad opens next to your browser and can be moved, resized, minimized and closed like any other window. It is off for every machine until you switch it on.

The other way to look at a machine is Show Screen, which is the whole Windows desktop in one window. A machine shows one or the other. Pressing Show Screen closes the app windows. On Linux, close the screen before opening a program. On macOS, opening a program switches the same viewer to Osmose.

## A machine that is there when you need it

A machine that is only used for its programs need not run all day. Open a program from Guesthouse, the viewer’s Dock menu on macOS, a Mac shortcut or your Linux launcher while the machine is paused, and it goes on in about a second and opens the program. If a program’s windows were still open when the machine was paused, they stay on your desktop with `(Paused)` in their titles. Click in one or press a key in it and the machine goes on. That first click or key only wakes the machine.

It also goes back to rest by itself. When the last app window has been closed for a minute and Windows is quiet, Guesthouse pauses the machine. It uses no processor time while it is paused, and keeps its memory. A download, a playing video, sound, somebody connected to it by Remote Desktop, a remote screen viewer or a program that is still working keeps it running, and Guesthouse looks again every minute. If Guesthouse cannot tell whether Windows is quiet, the machine stays on.

This happens to a machine that was started or continued by opening a program. One you started yourself, continued yourself or opened with Show Screen stays on. To choose for one machine, use **When Closing the Screen or Quitting** in Guesthouse on macOS, or `guesthouse-vm set NAME on-close` on Linux.

- `default` is the above.
- `keep` never pauses it. Use this for a machine with a program that works without a window, such as one that only has a tray icon.
- `pause` pauses it after the last window whoever started it, and also when its screen is closed.
- `shutdown` shuts it down instead.

A machine that cannot be paused, such as one on an Intel card on Linux or one that is installing, runs on.

## macOS on Apple silicon

Use a Windows 11 ARM64 machine with Kosmodrom, virtio-win serial (vioser) and a signed-in Windows user. The Mac app, agent and screen viewer must all support Osmose.

1. Select the Windows machine, open **Osmose** and turn on **Enable Osmose**. Start the machine, or restart it if already running. The switch is off by default and adds a private port only at the next boot.
2. Sign in to Windows. Windows Express and driver or clipboard support updates install the bundled helper in Program Files. The Guesthouse Osmose task starts it once in each session with ordinary user rights. For older guests, **Copy Osmose Helper to Windows Desktop** is still available. Open the copy as your ordinary Windows user.
3. Return to **Osmose** and choose **Open**. Notepad, Calculator and File Explorer are always offered. The page also reads Start menu shortcuts from the signed-in session. **Show All** includes help and uninstall shortcuts. A program must be installed in Windows. Open can start a stopped VM or continue a paused one, which requires the helper to start at sign-in.
4. Use the Mac title bar to move, minimize, resize or close a window. Closing asks the Windows program, so it can still ask to save. Clicks and drags inside the Windows title bar (such as tabs and double-click to maximize) pass straight through to Windows. Scrolling works over unfocused Osmose windows, trackpad pinch zooms, and the pointer follows the guest cursor shape. The viewer has one Dock tile per machine. Its menu lists windows and programs selected with **In Dock Menu**. The tile follows the active program’s icon when available.
5. Choose **Show Screen** in Guesthouse or the viewer’s Dock menu to leave the apps running on the Windows desktop. Switching off Osmose also returns to the desktop. To remove managed helpers see [removing Mac guest tools](mac-host.md). On upgrade, the limited logon task moves plain Startup shortcuts to the Desktop copies of `GuesthouseOsmose.exe` and `GuesthouseAppWindows.exe` into `%LOCALAPPDATA%\Guesthouse\Previous Startup`. It preserves those copies. Custom launch commands and shortcuts to other locations remain yours to manage.

### Add a Windows program to Mac Applications

Open the program once in Osmose to get its Windows icon. In Guesthouse, click **Add to Mac** beside that program. Find the shortcut under `~/Applications/Guesthouse/` in the folder for this machine. Drag it to the Dock to keep it there. Spotlight can take time to index a new shortcut. If the Windows icon was unavailable, remove and add the shortcut again after opening the program.

Opening the shortcut asks Guesthouse to start or continue the machine if needed and open that program in Osmose. Sign in to Windows if prompted. The shortcut exits after the handoff. Running windows still share one viewer per machine. A Guesthouse badge marks the shortcut and the viewer’s Dock icon. A thin blue line marks Windows menus and other borderless popups.

**Remove from Mac** removes the shortcut and leaves the Windows program installed. Turning off Osmose or moving the machine to the Trash in Guesthouse removes its shortcuts. You can add up to 128 per machine. Shortcuts belong to this Mac and library. Create new ones after moving to another Mac.

### Shortcuts, menus and typing

Mac shortcuts act on the front Osmose window and map to their Windows equivalents: `Command` with `A`, `C`, `V`, `X`, `Z`, `Y`, `S`, `F`, `N`, `T`, `W`, `P`, `R` and `O`, plus `Command+Shift+Z` to redo, `Command` with arrow keys for line and document ends, `Option` with arrow keys for word movement, and `Command` or `Option` with `Backspace` to erase a line or word. `Command+W` closes the current tab; `Command+Shift+W` or the red close button closes the window. `Command+Q`, `H`, `M`, `,`, `Tab` and `` ` `` stay with macOS. Shortcuts work on US, German and non-Latin keyboard layouts.

The menu bar provides **File**, **Edit** and **Window** menus for the window in front. **Window** lists open and covered Windows programs and **Show Screen**.

`Option` characters and dead keys type into Windows without opening Windows menu bars, and macOS input methods can commit text. This uses a text request in the Osmose helper; an older helper ignores it harmlessly until updated.

### Dragging files from Finder

Drag files or folders from Finder onto an Osmose window. Osmose brings the window forward, waits for Windows to focus it, and hands the drop to the clipboard helper.

Dropping onto a local File Explorer window copies the items into its active tab. Dropping onto any other program copies them to the Windows Desktop, as with **Show Screen**, and shows a brief notice in the window. Drops respect the machine’s **Sharing** settings for clipboard and dragging files to the guest.

### When Osmose is waiting

If Windows has not answered after five seconds, choose **Show Screen**, sign in and open `GuesthouseOsmose.exe`. Choosing **Show Screen** cancels a program start that is still waiting for the helper. Osmose waits up to 75 seconds for sign-in. After a timeout or a helper restart, check the desktop before opening the program again. Guesthouse never retries the launch automatically.

During a session, five seconds without a reply pauses input to the app windows. If the helper answers, input resumes. After twelve seconds without a reply, the viewer returns to the desktop. Pausing the machine suspends this timer. Open a program in Guesthouse, the Dock menu or a Mac shortcut to continue, click or press a key in a paused Osmose window, or choose **Show Screen** and then **Continue**.

### If Notepad accepts typing but stays black

Choose **Show Screen**. If the editor, menus and tabs are also missing on the Windows desktop, check **Display → Guesthouse Graphics Driver**. Osmose links to this page when Windows reports a driver older than 0.3.242. Starting with that package, Kosmodrom can retry with a smaller graphics context when Windows cannot supply a large contiguous memory block.

Save open work before updating. With the VM off, use the driver update on **Display** when a suitable package is offered, then start the VM and allow Windows to finish any restart. Confirm the installed version and reopen Notepad. Osmose never closes the editor to recover a missing picture.

Use the full Windows package, including its **Guesthouse Display Resize** sign-in task. Installing just the display INF can leave Windows spanning the boot display and Kosmodrom. If all programs disappear while Windows still shows a wallpaper, check that only the Kosmodrom display is active.

### Building for the Mac

Build the guest program on Windows with `cargo build --locked --release -p guesthouse-guest --target aarch64-pc-windows-msvc`. Set `GUESTHOUSE_WINDOWS_APP_HELPER` to the absolute path of that `guesthouse-guest.exe` when running `mac/build.sh`. The app bundles the copy as `GuesthouseOsmose.exe`. The filename selects the session helper when double-clicked. The Mac nightly builds it from the same commit as the app. For a build without it, rename the Windows binary to `GuesthouseOsmose.exe` and copy it to the guest. A separate copy can also run as `guesthouse-guest.exe viewer app-windows-serial`.

The viewer consumes one rmframes subscription and uses one Metal command buffer for all crops of an incoming frame. Input uses the existing shared-memory input ring. The app talks to the viewer through `apps.ctl` in the private run folder. The guest helper opens `com.ruxn.guesthouse.apps` there through `guesthouse-vmm`’s `apps.sock`. A catalog request does not start the DWM overlay. The driving connection starts it and uses the same window messages as Linux. Ending that connection releases the parked windows. No guest network is required.

### Mac limits

The viewer accepts up to 32 windows including menus and dialogs, with a combined visible area of 29,491,200 guest pixels (twice the largest desktop) and a maximum monitor dimension of 8192 pixels. If a layout exceeds these limits, use **Show Screen** to close unused windows before trying again. The Start menu list holds up to 2048 entries and the Dock menu up to 64 pinned shortcuts per machine.

The windows share one guest monitor and a single keyboard focus. Click a window or select its title in the Dock menu to give it the keyboard. During the switch, Osmose holds the first keystrokes until Windows confirms focus. If the window loses focus or Windows does not respond within a second, Osmose discards those keystrokes.

While Osmose is open, Windows has a desktop of 5120 × 2880, so that programs open at their usual size. Its scaling stays as it is, and Show Screen brings the former resolution back. If the machine pauses by itself with no windows open, it keeps that size so the next program opens without waking Windows first. Very large or numerous windows can still run out of space. If a window finds no room when its program opens, Osmose makes that window smaller and leaves the open ones as they are. Where that is not enough, all resizable windows share the room. Dialogs keep their size. The Dock menu includes programs that have yet to fit. Select a covered window there to bring it forward and try fitting the row again. Windows may enforce a larger minimum size.

Osmose uses SDR. The Windows title bar remains visible inside the Mac frame. Secure and locked desktops temporarily use the whole screen. Separate Dock processes for each Windows program are not provided. Input-method pre-edit text appears in a small bar at the bottom of the window rather than at the Windows text cursor.

## Linux prerequisites

- A Windows machine made by Guesthouse, with its agent working. Ubuntu and plain machines don't have it.
- A Wayland session on the host. The picture of each window is handed to the compositor as it comes from the guest, and that takes Wayland. In an X11 session the viewer says so and exits with an error. The machine's own screen still works there.

## Switching it on under Linux

Open the machine's settings, go to the Apps page and turn on Show Apps as Their Own Windows. It counts from the machine's next start, so restart a running machine. The same switch from a terminal is `guesthouse-vm set NAME app-windows on`.

The Apps page lists the programs Windows has in its Start menu, and the packaged ones such as Notepad, Calculator and what came from the Store. Open starts one. It starts the machine first if it is off, and continues it if it is paused. The In Launcher switch puts the program in your desktop's menu, as `Notepad (Office PC)` with the program's icon. Show All adds the uninstallers and help files that are left out at first. The machine's card also has Open Another App.

From a terminal, `guesthouse --app NAME PROGRAM` does the same as Open for a program given by its path or name in Windows, such as `notepad.exe`, and `guesthouse --app NAME --start-menu ID` takes a Start menu id as `guesthouse-vm apps NAME` lists them. [The commands](headless.md#one-step-from-a-click-to-a-window) have the rest.

## How it works under Linux

A session helper reports guest application window bounds so Guesthouse can mirror each window on the host. Launched on demand by the agent, it accepts only host connections that complete mutual authentication with its per-start key. Frames are presented without CPU copies, input events forward back to the guest window, popups map to menus, and window resizing is negotiated bidirectionally.

When the helper ends, because the machine goes back to Show Screen or the helper is stopped, it puts back what it changed as far as it can. Each window it moved goes back to where it was, unless it has been closed, minimized or maximized since, and Windows' scale goes back to what it was. If the helper is killed or the guest is turned off first, nothing is put back. The windows stay where the helper put them, and Windows keeps the scale it was set to.

Opening a window starts one viewer for the machine. It stays while the machine runs, even when no window is open, and ends when the machine stops.

## Linux limits

- The secure desktop, which shows for the User Account Control prompt, and the lock screen, show as one window of the whole screen. The programs are left where they are meanwhile and take no input.
- Resizing is new and has had little testing.
- It was tried on KDE Plasma and on GNOME with an NVIDIA card and a Windows 11 guest. On sway, Hyprland and niri the pictures show, but whether the mouse and keyboard work there has not been checked. COSMIC works in part. X11 is not supported.
- A program that is neither in the Start menu nor packaged is not listed on the Apps page. Open it by its path from a terminal.
