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
**Stereo camera and board** requires both the monitor's stereo camera and the Dimenco SR status interface.
Only the roles, IDs and interface classes are shared, along with the profile ID and key.
No video frames, microphone samples or board readings are sent. Unplugging either member
ends the whole selection on the next host check. Plugging it back in requires another choice.

The wired controller profile illustrates an optional model-specific layout. It is a
static suggestion for the host. Input events never go to this program. The host
remains responsible for the generic mapping and for starting or stopping a stream.

Run `python3 -B -m unittest discover -s tests` here to test the program against a fake host.

## Windows driver suggestion

The last profile illustrates an exact device match with example IDs. Change the two IDs
and the label to a model you have verified before installing your own copy. The host
matches this profile locally. It does not send the program a device event or allow it
to install a driver. A host with the Windows driver UI may offer the user a separate
physical attachment. The generic **Identify device** profile still needs explicit sharing.
