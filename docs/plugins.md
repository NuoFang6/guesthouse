# Writing a plugin

Guesthouse runs plugins on a Linux host for machines it starts itself. Each program runs as the current user, with the permissions of that account. The capabilities below govern the operations Guesthouse performs for the plugin. The Plugins tab is available when the host implements it.

## Review and enable

Put `plugin.toml` and any program it names at the root of a ZIP or together in one enclosing folder. Use Deflate or Store. The limit is 4096 files and 512 MiB of uncompressed content. In a machine’s **Plugins** tab, **Choose ZIP** opens a private snapshot and displays its identity and permissions. **Install and Turn On** installs the reviewed contents and grants consent on that machine. Cancelling discards the snapshot. By default a changed package requires fresh consent.

You can choose a symbolic link to a regular ZIP. Entries inside the ZIP and files in plugin folders must be ordinary files or directories. The reader rejects links inside packages.

Select a permission to inspect its scope, including any declared guest ports or USB devices. This leaves the review open. One confirmation grants the listed permissions together for the selected machine.

Turn on **Always trust this extension** before confirming to save the decision for this plugin ID on this machine. It takes effect when you choose a matching ZIP or turn the plugin back on. A change to the requested permissions, targets or program entry point requires another review. Turn the switch off under the plugin to clear the saved decision. Switching it on opens a review. Cancelling the review leaves trust unchanged. This leaves the current installation running. Use **Turn Off** to stop it.

For an unsigned plugin, approval applies only to the exact folder contents, including executable bits. A publisher can optionally sign updates with the same Ed25519 key. Only enable **Always trust this extension** if you trust that key to supply future code that runs as your Linux user. The first review establishes trust in the included key. Guesthouse does not certify the publisher’s identity.

To sign a package, compute the ordinary folder digest with only the root file `publisher.ed25519` excluded. Sign the UTF-8 bytes of `Guesthouse plugin v1\n<digest>\n` using lowercase hex for the digest and a single LF at each `\n`. Store the raw 32-byte public key followed by the 64-byte signature in `publisher.ed25519`. The full install digest still covers that file. A missing or invalid signature cannot match an approval for a signed publisher.

Include a plain text `LICENSE`, `LICENSE.txt` or `COPYING` in the plugin folder. You can also include `NOTICE` or `NOTICE.txt`. **License** opens these files in a separate dialog during review and after installation. Files over 64 KiB each are identified by name for reading in the package. Closing the dialog leaves the decision to install pending.

The [Linux CLI](headless.md#plugins) accepts a ZIP or a folder with `guesthouse-vm plugins install ZIP_OR_FOLDER`. Run `guesthouse-vm plugins enable MACHINE ID` to review its permissions. Repeat with `--yes --sha256 SHA256` using the digest it printed. Use `plugins list MACHINE`, `plugins disable MACHINE ID`, `plugins logs MACHINE ID` or `plugins remove ID` to inspect and manage it.

### Showing settings

Enabled plugins with settings start collapsed. Select the arrow to the left of a plugin to show or hide its options. Its name, status and main actions stay visible. Each machine keeps its own expanded rows while the app is open. Collapsing a row leaves the plugin running and preserves its settings.

## The manifest

```toml
api = 1
id = "pad-bridge"
name = "Pad Bridge"
description = "Gives the machine the pads plugged into this PC."
version = "1.2.0"
needs_guesthouse = "0.21.0"
run = "bin/pad-bridge"
capabilities = ["events", "guest-port", "usb-devices"]

[[guest_port]]
name = "control"
kind = "serial"

[[guest_port]]
name = "bulk"
kind = "tcp"
guest = 43241

[[usb_devices]]
match = "045e:028e"
label = "Xbox 360 pad"

[[setting]]
key = "pads"
label = "Pads"
kind = "choice"
choices = ["auto", "always", "off"]
default = "auto"

```

A key Guesthouse doesn't know is refused with its name and line, and so is anything else that doesn't
fit what follows. Every text in a manifest is plain text, with no character that draws nothing, as it
is shown to you before you say yes.

- `api` is the version of the plugin API the plugin is made for, 1 today. A manifest for another is
  refused with both numbers, and read no further.
- `id` is 2 to 40 lowercase letters, digits and hyphens, starting with a letter. It names the plugin's
  folder, its endpoint and its serial ports, so keep it from one
  version to the next.
- `name` is at most 40 characters and `description` at most 160, each one line.
- `version` is the plugin's own, three numbers such as `1.2.0`. `needs_guesthouse` is the oldest
  Guesthouse it works with, when that is newer than the first to speak its API. An older Guesthouse
  lists it, and says why it won't turn it on.
- `targets = ["windows", "macos"]` limits the plugin to those guests. Use one or more distinct
  `machine.os` values from `windows`, `ubuntu`, `macos`, `android` and `plain`. Omit the field for any guest.
  This describes the guest OS independently of the host. The ZIP picker checks the selected machine
  before review and again before installation. An incompatible plugin stays visible in grey with a
  reason. You can still turn it off or remove it. Folder and CLI installation add to the shared shelf.
  Enabling and running the plugin check the guest on each machine.
- `run` is the program Guesthouse starts on this PC, a path in the folder in forward slashes, at most
  200 characters of letters, digits and `. _ -`. `external` means a program you start yourself, as
  [below](#a-program-you-start-yourself). A plugin with only `guest-install` can omit the host program.
- `capabilities` lists what it asks for, each a word from [the list](#capabilities), once.
- `[[guest_port]]`, needed with `guest-port` and only with it: at most 8 ports, each a `name` of up to
  20 lowercase letters, digits and hyphens, and a `kind`, `serial` or `tcp`. A TCP port says which port
  the guest listens on as `guest`, never one of Guesthouse's own (7791 and 8765 to 8769), and never
  twice.
- `[[usb_profile]]` declares a [read-only group](#read-only-usb-groups) for `usb-provider`.
  This capability and `usb-devices` cannot appear in the same plugin.
- `[[usb_devices]]`, needed with `usb-devices` and only with it: at most 32, each a `match` of a vendor
  id and a product id in lowercase hex, `045e:028e`, or a vendor id and `*`, `045e:*`, with an optional
  `label` of up to 40 characters.
- `[[setting]]`: at most 24 rows. Each has a `key` of up to 32 lowercase letters, digits and
  underscores, starting with a letter, a `label` of up to 40 characters, a `kind`, a `default` that
  fits it, and a `scope`, `machine` (each machine has its own value, the default) or `app` (one value
  for every machine). A `toggle` is `true` or `false`. A `choice` has 2 to 16 `choices`, and its value
  is one of them. A `number` is a whole number, with an optional `min` and `max`. A `text` is one line,
  of at most `longest` characters, 200 unless it says, and at most 1000. The Plugins tab draws the
  rows under a plugin that is on for the machine: a switch, chips, or a field with Set, which checks
  what is typed against the row. `guesthouse-vm plugins set MACHINE PLUGIN KEY VALUE` sets one too, a
  toggle as `on` or `off`. Guesthouse keeps a machine's values in its `plugins.json`, and the app's in
  `~/.config/guesthouse/plugin-settings.json`, and a value is the row's default until one is set. A
  plugin of a running machine gets every value again in a `settings` message as soon as one changes.

## Capabilities

Each is something Guesthouse does for the plugin, with its own checks. None hands out what Guesthouse
keeps to itself: the guest's agent or its token, the helpers' keys, QEMU's monitor, a machine's files or
the daemon's environment. The second column is what you read before you say yes, after the plugin's
name.

| Capability | What you read | What Guesthouse does |
|---|---|---|
| `events` | sees when the machine starts, restarts and stops | sends the events it subscribes to |
| `watch-screen` | sees the guest's screen | hands it a connection to the machine's mirror |
| `guest-install` | installs components in Windows | verifies, provisions and removes an approved Windows component |
| `guest-port` | can talk to its own program in the guest | makes its ports at each start and hands them over |
| `memory-status` | reads RAM figures for this PC and the guest | reports the current run's starting RAM and separate host and guest measurements |
| `move-vcpus` | moves the machine's virtual CPUs between this PC's cores | changes CPU placement for the current run |
| `usb-provider` | receives the USB details of a group you choose | sends a snapshot after you select **Share info** |
| `usb-devices` | gives the machine USB devices from its list, and takes them back | lists, attaches and detaches the devices its list matches |
| `show-screen` | opens the machine's screen, and can make it fill a monitor | starts the screen, or brings it forward, filling a monitor if asked |

Before them, you read that the plugin's program runs as you and can do anything you can, and that what
you allow is what Guesthouse hands it, not a limit on what the program can do on this PC. The consent lists the ports and USB devices the plugin declares.

The list only grows. A word this Guesthouse doesn't know is refused with that word, never dropped, so a
plugin made for a newer Guesthouse says so instead of running with less.

## The program and its lifecycle

`guesthouse-plugin-host` runs a machine's plugins, a program of its own for each running machine that
has one, as `guesthouse-remote-view` is for remote view. It starts once the machine's start is done
and the desktop is up, so the start's own restarts of QEMU don't make plugins come and go, it outlives
the app, and it ends once the machine is off. A plugin turned on while the machine runs starts then;
one turned off or removed ends then, as does one whose folder is installed again, which waits for you
to say yes to the new one.

It starts the plugin's program in the plugin's folder, in a process group of its own, with no input,
and with these in its environment:

- `GUESTHOUSE_PLUGIN_SOCKET`, the plugin's socket;
- `GUESTHOUSE_PLUGIN`, the plugin's id;
- `GUESTHOUSE_MACHINE`, the machine's id;
- `GUESTHOUSE_PLUGIN_STATE`, a folder for the program's own files, such as its settings, a cache or
  what it learns, `~/.local/state/guesthouse/plugin-data/ID`, which only your user may open. It is the
  plugin's on every machine, so a program that keeps something for one machine keeps it under the
  machine's id, and it stays when the plugin is removed.

Treat the plugin's own folder as read-only. It is what you said yes to, by its SHA-256, so a program
that writes there, a file next to itself or Python's `__pycache__` the first time it imports a module
of its own, changes it, and the plugin stops and waits for you to say yes again. Python can be told
not to write there with `PYTHONDONTWRITEBYTECODE=1`, or `sys.dont_write_bytecode = True` before the
first import.

What the program prints, on both outputs, is the plugin's log,
`~/.local/state/guesthouse/plugin-logs/MACHINE/ID.log`, held to 1 MiB by keeping its start and its
newest lines. Each start of the machine begins a new one and keeps the last beside it as `ID.log.old`.
The Plugins tab's Log button and `guesthouse-vm plugins logs` show it.

When the machine stops, Guesthouse tells a plugin that subscribed to `stopped`, and closes its link;
when the plugin is turned off, it closes the link. The program then has a second to end by itself,
which is what it should do once its link closes, then its process group is asked to end, and two
seconds later what is left of it is killed.

A program that ends with status 0 has ended, and is left so until the machine's next start. One that
fails, or is killed, starts again after 1 second, then 5, then 30 at every stop after, and one that has
stopped three times in two minutes stays off until the machine's next start, with the reason in its
row. A run of two minutes starts the waits again from the shortest. A program is started again only
while its folder still has the SHA-256 you said yes to; one whose files changed stays off and waits
for you.

## A program you start yourself

With `run = "external"` Guesthouse starts nothing. While the machine runs, the plugin host serves the
plugin's socket and waits, and a program you run connects to it and says which plugin it is.
`guesthouse-vm plugins list MACHINE --json` gives the socket's path as `socket`; for the machine in slot
0 it is `$XDG_RUNTIME_DIR/guesthouse/run-notes/plugins/ID.sock`, and `run-1-notes` to `run-3-notes` for
slots 1 to 3. The socket is there only while the machine runs, and is made again at each start, so a
program that outlives a machine connects again when it starts.

Turning off or removing an `external` plugin stops new requests. Its program can keep using a
serial port or `mirror.sock` descriptor it already received until the connection closes or the VM stops.
Stop the VM to end any remaining access.

## The link

Link v1 exchanges one JSON object per message, up to 64 KiB, with `t` naming its type. Both peers send `v = 1` in their hello. The field `fds` counts resources delivered with that answer. The plugin sends no resources. The shared codec accepts complete messages and requires no OS socket type. Its golden fixtures in `shared/plugins/tests/golden` apply to every transport.

On Linux, `GUESTHOUSE_PLUGIN_SOCKET` names a private Unix `SOCK_SEQPACKET` endpoint. Each packet is one message and `SCM_RIGHTS` carries the resources in that packet. A future Windows named-pipe or macOS Unix-socket adapter must preserve message boundaries, the 64 KiB limit, peer identity and the association between resources and their answer. A host that cannot supply the requested resource returns the usual refusal for that request ID. Plugins using the Linux socket API directly need a native adapter to run on another host.

Only your user may connect, as the kernel says of the peer. For a plugin whose program Guesthouse
started, only a process in that program's process group may connect, so no other program takes a
plugin's place while its own starts again: a helper the program starts in a new process group or
session can't connect. A connection says who it is within five seconds or is closed, and a plugin has
one link at a time.

The plugin speaks first:

```json
{"t":"hello","v":1,"plugin":"pad-bridge"}
```

`plugin` must be the id the socket is for. Guesthouse answers with its own hello, and sends nothing,
not even that, before:

```json
{"granted":["events","guest-port"],"machine":{"id":"games","name":"Games","os":"windows"},"plugin":"pad-bridge","settings":{"pads":"auto"},"t":"hello","v":1}
```

- `machine.os` is `windows`, `ubuntu`, `macos`, `android` or `plain`.
- `granted` is what you said yes to on this machine, by its words.
- `settings` has every row's value, by key: a value that no longer fits its row, as one an older
  version of the plugin kept, is passed over for the row's default.

A request carries an `id`, a whole number the plugin picks, and its answer the same `id`, with `ok`.
When `ok` is false, `error` says why in words a person can read; a refusal never ends the link, and the
plugin may ask again. A request for a capability you didn't grant is refused, as is one the plugin's
manifest doesn't allow, such as a port it doesn't declare or a device off its list.

What a plugin sends:

| `t` | Fields | What it is |
|---|---|---|
| `hello` | `v`, `plugin` | first, and once |
| `status` | `level` (`ok`, `warn` or `error`), `text` | a line for the plugin's row, cut to 200 characters and shown as plain text |
| `subscribe` | `id`, `kinds` | the events to send from now on, by name. Those that hold now come at once. |
| `watch-screen` | `id` | the machine's mirror |
| `guest-port` | `id`, `name` | one of its guest ports |
| `memory-status` | `id` | [read this machine's RAM figures](#reading-ram) |
| `move-vcpus` | `id`, `to` | `vcache`, `other`, `all` or this PC's CPUs, such as `0-7,16-23` |
| `usb-list` | `id` | the devices plugged in that its list matches |
| `usb-attach`, `usb-detach` | `id`, `device` | a device by the id `usb-list` gives, such as `usb-2-9` |
| `show-screen` | `id`, `fullscreen`, and `output` with `fullscreen` | opens the machine's screen, or brings it forward, filling the monitor of that connector's name, such as `DP-1`, or the one it is on |

What Guesthouse sends:

| `t` | Fields | What it is |
|---|---|---|
| `hello` | as above | first, once the plugin has said who it is |
| `answer` | `id`, `ok`, and as it applies `error`, `fds`, `port`, `devices`, `memory` | `fds` counts the resources that came with it; `port` is a TCP guest port's port on this PC's loopback; `devices` is `usb-list`'s, each with `id`, `vendor`, `product`, `name` and `attached` |
| `usb-group` | `profile`, `key`, `members` | chosen USB details or an empty list when sharing ends |
| `event` | `kind`, and `reason` with `stopped` | something that happened to the machine |
| `settings` | `settings` | every value again, after one changed |
| `revoked` | `capability` | a capability you took back, which Guesthouse refuses from then on. This Guesthouse ends the plugin instead when what you granted changes, and starts it with the new grant. |

The events, in the order a start, a restart and a stop go through them: `qemu-up`, `qemu-replaced` (a
start ran QEMU again, as it can while it sets the machine up), `agent-ready`, `start-finished`,
`guest-restarting`, `signed-in`, `nobody-signed-in`, `stopping` and `stopped`, whose `reason` says why
in words.

What each request does:

- `watch-screen` returns a connection to `mirror.sock` on a Windows GPU-PV machine that started
  with an approved screen reader. The reply grants a socket. The plugin must still send its
  `Hello` on that socket using the [Linux frame protocol](../linux/frame-socket/src/lib.rs).
  The primary viewer controls buffer placement. A mirror requesting host memory can run alone
  or with a viewer that also requests it. If a GPU viewer is present, the daemon closes the
  host-memory mirror, even if the mirror connected first.

  The plugin link and the frame socket have separate lifetimes. If the frame socket closes, a
  reader that can import DMA-BUFs can request `watch-screen` again on the same link and send
  `Hello` with `wants_memory = false` on the new socket. A reader that cannot import them should
  close its plugin link to release its reservation. Until then, a second plugin is told which
  plugin holds the reservation. Close both connections when finished.
- `guest-port` hands a serial port over as a connection, `fds` 1, once the process listening on its
  socket is the machine's own QEMU. A TCP port's answer has `port`, the loopback port QEMU forwards to
  it.
- `move-vcpus` changes placement until the machine stops. Use `all` to restore the starting placement.
- `usb-attach` and `usb-detach` take only a device plugged in that the list matches. One this PC is
  using, as a keyboard, goes only when the list names its product, not its maker alone, and one this
  user can't open is refused with where to fix that. Attaching what is attached, or detaching what
  isn't, is done. What a plugin attached stays attached when the plugin ends, until the machine stops.

Guesthouse does one request at a time, on one thread for all of a machine's plugins.
`guest-port`, `watch-screen`, `memory-status`, `move-vcpus`, `show-screen` and the `usb-` requests count towards at most 30 a minute
for each plugin; past that they are refused until a minute has gone. A plugin that stops reading, so
that its socket fills, loses its link, as does one that sends a packet longer than 64 KiB.

A packet that can't be read is refused when it has an `id` to answer, and logged either way. A request
of a type this Guesthouse doesn't know is refused with its name; a message without an `id` of a type it
doesn't know is passed over.

## Reading RAM

Declare `capabilities = ["memory-status"]` and wait for `memory-status` in the hello's `granted` list.
Send `{"t":"memory-status","id":12}` on the running machine's link. The request takes no machine
selector or size. It cannot change the guest's RAM or its startup settings.

```json
{
  "t": "answer", "id": 12, "ok": true,
  "memory": {
    "host": {"total_bytes": 34359738368, "available_bytes": 12884901888, "boot_bytes": 8589934592},
    "guest": {"total_bytes": 8321499136, "available_bytes": 3221225472, "age_ms": 1500}
  }
}
```

| Field | Source on a Linux host |
|---|---|
| `host.total_bytes` and `host.available_bytes` | Linux `MemTotal` and `MemAvailable` bounded by the plugin host's visible cgroup v2 limits. These exclude swap. Other VMs and the host reserve still matter for any allocation decision. |
| `host.boot_bytes` | The running QEMU process's `-m` value. Automatic sizing can make this differ from the saved manual amount. It stays fixed even if the guest gains or returns memory later. |
| `guest.total_bytes` and `guest.available_bytes` | Windows reports `TotalVisibleMemorySize` and `FreePhysicalMemory` through its agent. A managed Ubuntu guest reports `MemTotal` and `MemAvailable` over its existing SSH connection settings. Guesthouse converts the counts to bytes. |
| `guest.age_ms` | Milliseconds on the host since it started the guest query. |

The first request starts a background query and can return `"guest": null`. Ask again on the same
link for the reading. Linux starts at most one query per ten seconds for all readers of this run.
It drops samples at 20 seconds and on a detected reboot or QEMU replacement. A missing, invalid
or unsupported guest reading stays `null`. Never infer guest usage from host availability or
boot size. If Guesthouse cannot identify the running machine or read the host counts, it refuses
the request. The plugin receives no agent credentials, command output or attached resources.

### Live RAM and external plugins

On Linux, the “Set RAM automatically” option chooses how much RAM a Windows GPU-PV
machine starts with. In a regular build that amount stays fixed until shutdown.
In a [Live RAM test build](headless.md#windows-live-memory-preview), Guesthouse can
also adjust it while Windows runs.

An external plugin can follow those changes with `memory-status`. The v1 API is
read-only for RAM. It cannot enable the controller or request a change in size.
The manifest check rejects `memory-request` and `memory-start`.

To check a reader, use a disposable Windows image and the same workload in both builds.
Start the machine directly with automatic RAM on. Record readings at startup, under
load and after the workload exits.

- Compare `host.boot_bytes` with `ram-this-run` in `guesthouse-vm show NAME` after converting
  GiB to bytes. Both should stay fixed for the run.
- In the test build, record `ram-current` when available. This is the driver's acknowledged
  grant in MiB. Compare a fresh `guest.total_bytes` with Windows' `TotalVisibleMemorySize`
  in KiB multiplied by 1024. Check `guest.age_ms` and treat a missing sample as unknown.
- To measure how much RAM Linux recovered, track the allocated blocks of QEMU's RAM
  file separately. The grant and the guest's visible total can both differ from the
  memory Linux backs.

## Read-only USB groups

On Linux a plugin with a program can declare up to eight profiles. Each has a unique
`id`, a display `name` and one to four slots. Each role can occur once in a profile.
An optional `match` restricts a slot to an exact lowercase USB vendor and product pair.
The [example](../plugins/usb-profile-example) also works with an unrecognized device.

```toml
capabilities = ["usb-provider"]

[[usb_profile]]
id = "calls"
name = "Call setup"
slots = [{ role = "camera" }, { role = "microphone" }]
```

The roles are `camera`, `gamepad`, `microphone`, `playback`, `serial-port` and `info`.
These are descriptions of selected functions. A generic video or audio input cannot
fill a camera or microphone slot. Use `info` to inspect an unknown device.

A plugin can suggest that Windows handle a device with its own driver. For example,

```toml
[[usb_profile]]
id = "example-printer"
name = "Example label printer"
windows_driver = true
setup_instructions = "After attaching, open Printers & scanners in Windows and select the printer."
slots = [{ role = "info", match = "abcd:0001" }]
```

Use a verified vendor and product pair for one exact `info` slot. The host
matches it locally. Only a separate user action can attach the physical device.
This profile cannot participate in **Share info** or change the USB identity.
Windows selects a compatible driver from the actual device descriptors.

- `setup_instructions` is an optional line of plain text (1–220 characters).
  The host can display it with the plugin ID. It never runs as a command.
- `driver_installer` optionally names a program such as `bin/setup.exe` already
  listed in this package's `guest.windows.run_once`. It requires the existing
  [Windows payload](#a-windows-payload) and `guest-install` approval. The reference
  describes the package contents. It cannot verify suitability or installation.
  The installer can run as SYSTEM during provisioning even when the USB device
  is absent. Viewing a match or attaching the device never runs the installer.

Both fields require `windows_driver = true`. See the
[plugin example](../plugins/usb-profile-example/README.md#windows-driver-suggestion)
for a guidance-only profile and how to reference a packaged installer, and
[Use a Windows driver for a USB device](usb-windows-driver.md) for what the user sees.

A single gamepad slot with an exact match can suggest a static `layout`. The four
`face` entries are Linux button codes for south, east, west and north. The six `axes`
entries are left X/Y, right X/Y and the left and right triggers. Each set uses distinct
codes. An enabled profile supplies data only. It cannot request live input or select a
device. A host providing streaming should fall back to the generic layout when there
is no unique match or required controls are missing.

The user adds individual functions under **Read only**. Only a complete match shows
**Share info** for the connected plugin. Approving a manifest alone sends no selection.
One group at a time may be active for each plugin and machine. The host sends a single
link v1 packet with no file descriptors. For example, a one-slot info profile can receive

```json
{"t":"usb-group","profile":"info","key":"3faabcbbe65022d43f416f6babd30904","members":[{"role":"info","vendor":4660,"product":43981,"interface_classes":[255]}]}
```

The key is stable for the machine ID, plugin ID and profile ID. It identifies a logical
group, even if the user later changes devices. Never use it as a permission or hardware ID.
Match members by role. Numeric IDs are unsigned 16-bit values. Interface classes are sorted,
distinct bytes. This packet excludes local aliases, serial numbers, paths and live data.

**Stop sharing**, a missing or replaced member, physical attachment or a guest restart ends the
entire selection, and the app says why. When QEMU's monitor doesn't answer, the selection stays until
a later check can tell. The host normally checks once per second.
An empty `members` list means forget the selection. Discard it on link closure or revocation
as well. Reconnecting always needs another click. Prior data cannot be recalled.
The grant governs what Guesthouse sends. An installed program still runs as your user.

A guest companion would need its own `guest-port` grant. This extension creates no guest
device and sends no data to the guest by itself.

## Guest ports

Ports are made at the machine's start, from what the plugins on it declare, so they're there for
every QEMU a start runs. Turning on a plugin with a port while the machine runs gives it the port from
the next start.

- A **serial** port is a virtio serial port of the plugin's own, on the device Guesthouse adds for
  plugins' ports beside the agent's. In the guest it is `com.ruxn.guesthouse.plugin.ID.PORT`: a
  Windows program opens it as `\\.\Global\com.ruxn.guesthouse.plugin.ID.PORT`, which only SYSTEM and
  administrators may do, and a Linux one finds it in `/dev/virtio-ports/`. It needs no network and no
  firewall rule, so it suits a service. A machine has at most 30 serial ports for its plugins, and a
  macOS or Android machine has none.
- A **TCP** port is a forward from a loopback port QEMU picks to the port the guest listens on, as the
  agent's is. The guest service must configure its own access and authenticate local clients. Two plugins on one
  machine can't have the same TCP port in the guest: the one first by id has it, and the other is told
  so.

The guest can't reach this PC's loopback, so a link is always made from this PC to the guest, or over
the serial port.

## A Windows payload

Select **Windows installation** in the permission details to see the declared files,
service accounts, firewall rules and installer commands before deciding. There is one
approval for the package. Opening this list makes no changes inside Windows.

This optional capability requires a Windows guest. A package with a Windows payload may omit `targets` or set `targets = ["windows"]`. Add `guest-install` to the
manifest and declare the files below. Review the service account, executable names
and arguments before approving a package. Installers run as SYSTEM. The host
program only receives the optional `key` field of its v1 hello when it has an
active grant and a key for the current start.

```toml
api = 1
id = "guest-notifier"
name = "Guest Notifier"
version = "1.0.0"
capabilities = ["guest-install"]

[guest.windows]
version = "1.0.0"
session = "notify.exe"

[guest.windows.sha256]
"notify.exe" = "REPLACE_WITH_THE_64_LOWERCASE_HEX_DIGITS"
```

Put the executable in `guest/windows/notify.exe`. Run `sha256sum guest/windows/notify.exe`
and replace the placeholder with the first column before packaging the ZIP.
A plugin with a host program can request additional capabilities. Declare
`guest-port` and a named TCP port before referring to it in `firewall`.

- `version` is the payload's own.
- `service` runs as a Windows service, `GuesthousePlugin_ID`, started with Windows and again after 5,
  10 and 30 seconds when it stops. It runs as SYSTEM unless `account` is `local-service` or
  `network-service`, Windows' accounts for a service that needs less, which can't open a serial port.
- `session` runs as whoever signs in, from the value `GuesthousePlugin_ID` in Windows' Run key for
  every account, and at once for whoever is at the console when it is installed.
- `firewall` names the TCP guest ports Windows' firewall lets in, as above.
- `run_once` is up to 8 installers, such as a driver's own setup, each with up to 16 arguments of up
  to 260 characters. They run once, in order, as SYSTEM, when the payload is installed. One with
  `may_restart` may ask for Windows to restart, which Guesthouse says once the start is done, and never
  does itself.
- `sha256` lists every file of the payload, 1 to 256, by its path in `guest/windows`, with its SHA-256
  in lowercase hex. Each program above is one of them, and an `.exe`, and a payload runs at least one.

At each start, once the desktop is up and before the plugins' programs start, Guesthouse asks the
guest which payloads it has, by a digest of all the manifest says of each, and installs every one
that differs, so a new version, a changed file, or a snapshot from before either, is put right. Its
files go to the guest as Guesthouse's own do, through its agent, and Guesthouse's own script installs
them, with the manifest only as data, once Windows has checked each file's SHA-256. The plugin never
reaches the agent.

The payload goes in `C:\Program Files\Guesthouse Plugins\ID`. `C:\ProgramData\Guesthouse Plugins\ID`
holds `key.txt`, the key of this start of the machine, which the plugin's program on this PC is given
in its hello and which only SYSTEM, administrators and the service's account can read, so read it
again for each connection; and `state`, a folder for the plugin's own files, which its service may
change. Only SYSTEM and administrators can change either folder. Neither is one of Guesthouse's own,
so Guesthouse's updates in the guest leave a plugin's alone.

Turning a plugin off for a machine, or removing it, takes its payload out of the guest at once while
the machine runs, and at its next start otherwise: the service, the Run value and both folders. Its
managed firewall rules are removed with it. Guesthouse retries failed cleanup at the next start. What an installer put in Windows stays, for its own uninstaller.
A plugin that waits for you to say yes again keeps the payload Windows has until you do.

Guesthouse signs nothing for a plugin, adds no certificate to Windows and never turns on test signing.
A program needs no signature; a driver in a payload needs its own publisher's.

## Reports

The diagnostic summary and suggested Linux support issue report how many plugins are enabled on the selected machine. When any are enabled, `machine/enabled-plugins.txt` lists each ID and the version the user approved. This records the machine’s configuration even when it is stopped. Settings, logs and executable paths are omitted from the inventory.

[Try the machine events example](../plugins/example/README.md).

## Extending a plugin

A package can include private libraries, helper programs and data under `components/NAME/`. This is a folder convention. It adds no permission or manifest field. Guesthouse starts the declared program in the plugin directory. Resolve helper paths from that directory and keep writable files in `GUESTHOUSE_PLUGIN_STATE`. For a Linux helper under `components/video/bin`, a runpath of `$ORIGIN/../lib` can locate its private libraries. Include any required licenses. Use real files for library names, since the ZIP reader rejects symlinks.

A plugin can be an executable in any language or a program the user starts separately.
Keep its own interface, storage and application protocol in that program. For example,
a plugin can use a declared guest port to speak a protocol agreed with its companion
in the guest. Guesthouse does not need to understand that protocol.

The manifest and link have independent versions. Additive link fields can be ignored
by an older reader. New privileged operations require a named capability, a host
implementation and an updated grant. Declare the minimum compatible host version
when the plugin depends on a new feature. Keep incompatible manifest changes for a
new API version and incompatible message changes for a new link version.

A host adapter authenticates its peer and delivers one complete object with its
resources. Call `parse_delivery` with the owned resources for that message. The
adapter must discard a failed delivery together with all of its resources. A
stream adapter must reassemble partial reads and separate coalesced messages
before decoding. Never put a native handle value in JSON.
