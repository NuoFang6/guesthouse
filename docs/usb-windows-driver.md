# Use a Windows driver for a USB device

If Linux lists the device but lacks its driver, start Windows and choose **Hardware → USB Devices → Attach**. This works without a profile. The USB ID stays below the alias. Compare it with the device label before attaching.

An enabled plugin can suggest a model in **Read only** for a device with no recognized function. The list keeps the same two buttons. A single exact match adds a short note below the name and enables **Attach** in the editor. Save unfinished alias edits first. Review the provider, device name and hardware ID, then confirm **Attach**. A suggestion alone does not share information or authorize a handoff.

If **Setup instructions** appears, select the **i** beside the name to read the plugin’s steps. **Driver installer included** means the plugin lists a setup program in its Windows package. The **i** shows which one. Check **Plugins → Windows installation** before approving it. During VM startup, Guesthouse runs the installer as SYSTEM when it provisions the approved package, even without a connected device. Opening this row and using **Attach** never run the installer. Check Device Manager to confirm which driver Windows chose.

- Windows gets the whole physical device, including any additional interfaces. Linux loses access until you select **Detach** or stop the VM. Finish print jobs and unmount storage first. Detaching or removing the plugin leaves installed drivers in Windows. Use the vendor’s uninstaller if needed.
- Check Device Manager in Windows. Install a compatible signed driver through Windows Update or the manufacturer if necessary. For a printer, check **Printers & scanners**. A model suggestion does not guarantee driver support.
- With no profile, two matching profiles or an unavailable plugin, close the editor and use the regular **Attach** button. Stop active metadata sharing before attaching.
- A missing USB node, denied host access or a device in use may prevent attachment. A Windows driver cannot recover a device Linux cannot enumerate. After reconnecting, select the device again.

## Testing a profile

Use the [example](../plugins/usb-profile-example/README.md) with verified model IDs. The host matches the declared vendor and product pair locally. The example gives instructions without shipping a driver. The optional installer reference must match an existing `guest.windows.run_once` program. The profile cannot change descriptors, install software or attach a device by itself. Check that cancellation leaves the device on Linux. Retry after reconnecting or restarting the plugin and verify that an old confirmation no longer works.

See [how Windows selects a driver](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/how-windows-selects-a-driver-for-a-device) and [how Windows enumerates a USB printer](https://learn.microsoft.com/en-us/windows-hardware/drivers/print/printer-connected-to-a-usb-port).
