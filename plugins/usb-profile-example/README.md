# USB group example

This example needs the Linux host with the proposed `usb-provider` capability and Python 3.
It reports selected roles in the Plugins tab. It never opens a USB node or a guest port.

1. Add this folder as a plugin. Enable it for a running machine and review the profiles.
2. In **Hardware → USB Devices**, open **Read only** on an unattached device.
   Add **Device info**. Any device with valid USB IDs works for this profile.
3. Choose **Share info** beside **usb-profile-example · Identify device**.
   The plugin status should change from “Choose a group in USB Devices.” to “Selected info”.
4. Choose **Stop sharing**. The plugin should report “Sharing stopped.”
   Clear the local group before choosing different functions.

For **Call setup**, add **Camera** and **Microphone** from one or two devices.
**Stereo camera and board** requires both a camera and a board's serial port, each with the IDs its
slot names. They are made up, so put in your own devices' IDs to try it.
Only the roles, IDs and interface classes are shared, along with the profile ID and key.
No video frames, microphone samples or board readings are sent. Unplugging either member
ends the whole selection on the next host check. Plugging it back in requires another choice.

The wired controller profile illustrates an optional model-specific layout. It is a
static suggestion for the host. Input events never go to this program. The host
remains responsible for the generic mapping and for starting or stopping a stream.

Run `python3 -B -m unittest discover -s tests` here to test the program against a fake host.

## Windows driver suggestion

The final profile provides setup instructions only. It needs just `usb-provider`.
Replace `abcd:0001`, the model and the instructions with details you have verified.
The host can show this text in **Read only** for a single matching device. Matching
sends the plugin no event. **Attach** hands the real device to Windows, which
chooses the driver. The generic **Identify device** profile still needs explicit sharing.

### Optional installer

Use this only if you have a trusted, redistributable driver package with a signed
driver and an unattended installer. The example ships none. To adapt the manifest,

1. Change the top-level capabilities to `["usb-provider", "guest-install"]`.
2. Add `driver_installer = "bin/setup.exe"` inside the Windows driver profile.
3. Place the installer at `guest/windows/bin/setup.exe`. Append these tables,
   replacing the placeholder with the first column from
   `sha256sum guest/windows/bin/setup.exe`. List each additional payload file too.

```toml
[guest.windows]
version = "1.0.0"
run_once = [{ program = "bin/setup.exe", args = [] }]

[guest.windows.sha256]
"bin/setup.exe" = "REPLACE_WITH_64_LOWERCASE_HEX_DIGITS"
```

Review the arguments and files in **Windows installation** before approving the
plugin. The installer runs as SYSTEM when Guesthouse provisions the Windows
payload at VM startup, even if the device is absent. A changed payload can run
it again. USB matching and **Attach** never launch it. Check Device Manager
after attachment. **Detach** returns the hardware to Linux. Removing the plugin
removes its managed files, while installed drivers may need their own uninstaller.
See [Windows payloads](../../docs/plugins.md#a-windows-payload) for details.
