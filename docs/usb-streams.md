# Stream USB inputs from Linux

This is a review build, and a normal release leaves it out: the release QEMU has none of the models and the release has no relay, so the app never offers **Stream to VM**. It needs the Linux app, the relay under `usb-streams/` beside the app and QEMU built with the models in `qemu/usb-streams/`. It uses Python 3, Linux evdev, PipeWire and GStreamer with PyGObject, GstApp, PipeWire, JPEG, audio conversion and video scaling elements. A controller alone needs neither PipeWire nor GStreamer. The usual user permissions for the selected input still apply.

## Build it in

A Linux build with the streams is made on purpose, with a flag that a normal release does not use:

```sh
packaging/build-release.sh --usb-streams --out /var/tmp/guesthouse-usb-preview
```

The flag adds the models in `qemu/usb-streams/` to the QEMU that stage builds, and puts the relay in `usb-streams/` beside the app. Without it neither is in the build. A package that repackages a release, such as the Nix one, therefore has the feature only if the release it repackages was built with the flag. This build has not been run end to end yet, and the models have not been compiled against the pinned QEMU in CI.

## Manage USB devices on Windows and macOS

The Linux host uses the same **Hardware → USB Devices** card for both guests. The hardware ID stays below the alias. The host checks the running VM before offering **Stream to VM**. If the check fails, use **Look Again**. A missing model leaves the entire selection local.

| Task | Controls on either guest |
| --- | --- |
| Name a device | Open **Read only**, edit **Alias** and choose **Save**. |
| Select individual inputs | Use **Add** or **Remove** for each function. **Clear** clears the local group. |
| Send the selected inputs | Choose **Stream to VM** and later **Stop stream**. Linux keeps the device. |
| Hand over the whole device | Choose **Attach**, then **Detach** to return it to Linux. Stop streaming first. |

The gamepad format is selected automatically. Only Windows can offer extra Windows driver instructions when a matching plugin supplies them. The standard buttons stay in place.

## Choose inputs

1. Start the VM with the matching QEMU build. In **Hardware → USB Devices**, open **Read only** on an unattached device.
2. Choose **Add** beside **Camera**, **Microphone** or **Gamepad**. Repeat for another device if needed. A webcam does not automatically contribute its microphone.
3. Review the local group. For example, use video from a webcam and sound from a headset. **Stream to VM** appears for a supported group on a running VM. Remove unrelated roles to stream. **Share info** only sends the selected metadata to an approved plugin.
4. Click **Stream to VM**. Select the virtual camera or microphone in the guest application. The relay starts media capture when the guest opens its endpoint. The gamepad starts sending state when streaming begins.
5. Use **Stop stream** before switching to physical **Attach**. Selecting another VM or closing the window also ends the session. So does the app's **Pause**: it stops the stream, and after **Continue** the group has to be selected again. If one source disappears, reselect the group after reconnecting it.

## macOS component

The macOS gamepad uses a standard HID Game Pad collection. Its 13-byte input report contains two little-endian button bytes, an eight-way hat with 8 for neutral, four signed 16-bit stick coordinates and two unsigned 8-bit triggers. Y increases downwards. Button order is south, east, west, north, left and right shoulders, select, start, left and right stick clicks and guide. The separate extended collection preserves unmapped controls. A game's support for a generic controller can vary.

For a preview build, use a fresh output directory and run
`packaging/build-macos-part.sh --usb-streams --out /var/tmp/guesthouse-usb-preview`.
This builds a separate preview archive and checks all four models. It leaves normal release builds and the installed download pin unchanged. Use a disposable test setup. A regular component with only physical passthrough cannot stream.

1. Check **System Information → USB** before adding the group and after stopping it. Look for one camera, one microphone and two controller interfaces when the whole group is active.
2. Check the camera in a video app and the microphone in **Sound → Input**. Confirm actual frames and audio with permissions granted. USB enumeration alone cannot establish either.
3. Check standard gamepad input and the extended collection independently. Stop, reconnect, and make sure fresh consent is required.

The complete group uses four ports on the virtual xHCI controller. The camera and microphone use one each. The gamepad needs two. The relay requests direct ports so QEMU cannot route high-speed inputs through an automatically inserted full-speed hub. If space runs out, it rolls back this group. Detach an unused device or select fewer inputs before trying again.

## What the relay needs on Linux

The app starts the relay with the first `python3` on `PATH`, in isolated mode. It needs these on the host, and none of them is installed or declared by the app or by any package:

- Python 3 with PyGObject (`gi`), for the camera and microphone.
- GStreamer with the GstApp and PipeWire plugins, the JPEG decode and encode elements, `audioconvert`, `audioresample` and `videoscale`, for the camera and microphone.
- `pw-dump`, from PipeWire's tools, to find the exact source.
- Read access to the controller's evdev node, for the gamepad. A controller alone needs none of the above.

Everything the relay prints goes to `usb-stream.log` in the machine's folder of plugin logs under the app's state folder (`plugin-logs/MACHINE/usb-stream.log`). It is replaced at each start. When streaming ends by itself, the message names this file. A missing PyGObject or GStreamer plugin shows there.

## How the relay selects sources

The host verifies the USB enumeration and the QEMU process before inserting devices. It checks that the physical device has not already been handed to this VM. Plugging a device into the same port does not authorize a replacement. The relay looks up the exact PipeWire source using the physical USB parent, checks the endpoint and object serial during the session, and disables default routing. A missing or ambiguous source stops the operation. Configure a unique input on Linux before trying again.

| Selected input | Guest endpoint | Limits |
| --- | --- | --- |
| Camera | UVC, MJPEG at 1280 × 720, nominally 30 fps | Direct JPEG first, then conversion from raw or other JPEG modes. No exposure changes or generated frames. Actual cadence depends on the source. |
| Microphone | USB Audio Class 1, mono PCM at 48 kHz, signed 16-bit | Conversion and resampling happen on Linux. No playback or output control. |
| Gamepad | Standard HID gamepad on macOS, XUSB on Windows. Both include a separate vendor-defined HID collection. | Standard controls are mapped to the common layout. Extra controls need a compatible reader. No output reports are forwarded. |

## Generic gamepad behavior

The input source is a dedicated evdev node with gamepad or joystick buttons and absolute axes. The app does not grab the device. The relay checks its character device identity, reads complete state and sends a neutral report on stop. The virtual USB identity is fixed by the guest compatibility model. It does not identify or filter the physical controller.

A single matching plugin may suggest face button and axis order through the [USB profile API](plugins.md#read-only-usb-groups). If multiple profiles match or required controls are missing, use the capability-based layout. A plugin never receives the live reports through this API. A model-specific correction belongs in the profile. Avoid a vendor switch in the host.

The extended HID endpoint uses a vendor-defined usage so the main game input does not appear twice. Each 352-byte report has a 96-byte button bitmap indexed by Linux input code, least significant bit first, followed by 64 signed little-endian 32-bit absolute axis readings. Unavailable entries are zero. Only gamepad button ranges are forwarded. This report preserves additional axes, hats, paddles and joystick buttons for aware applications. It does not carry keyboard, pointer, separate sensor interfaces, raw USB traffic, battery readings or force feedback.

## Verify the route

- In the guest, select the virtual camera and verify the subject changes while a different camera stays idle. Close preview and confirm Linux releases the capture stream.
- Select the virtual microphone. Check the meter while speaking only into the selected source. Close the recorder before unplugging it.
- In Windows, run `joy.cpl` and test the sticks, triggers, D-pad and buttons. Check extra controls with a reader for the HID format above. The standard controller panel cannot validate that format.
- Stop during a held direction. Check that input returns to neutral, then remove and reconnect a source. Nothing should resume without another selection.
- If starting fails, verify user permissions, the active PipeWire profile and that the running QEMU includes the new device models. Do not change global access permissions or substitute the default input.

## Repeatable checks

Run the Python tests from the repository root.

```sh
python3 -B -m unittest discover -s linux/app/usb-streams/tests -v
```

Set `USB_TEST_QEMU` to an absolute path to the test QEMU executable and `USB_TEST_BIOS` to its BIOS folder to include two QMP cycles per controller model with three ports already occupied. That test uses the qtest accelerator, no disk and no network. The GStreamer test uses generated media. Neither test opens a physical camera or microphone.

The [Linux gamepad specification](https://docs.kernel.org/input/gamepad.html) explains physical button positions and axis conventions.
