# Share a Linux printer with Windows

**Linux keeps the printer.** Windows gets its own network queue for an existing CUPS share. Both systems can submit jobs. CUPS schedules the work on the physical printer.

Start a Windows VM on Linux that has a network and open **Hardware → Printers → Manage**. Opening the list checks local CUPS shares and asks the guest agent for just the queues created by this feature. A Windows queue persists after shutdown.

1. Choose **Add to Windows** beside the IPPS address you want. Check **Settings → Bluetooth & devices → Printers & scanners** in Windows. The queue name includes a short Guesthouse ID.
2. To undo this, choose **Remove from Windows** on the same row. Check the VM and address. **Cancel** changes nothing. Confirm **Remove** to delete only the Windows queue, even if the Linux server is offline.
3. Linux keeps its queue, sharing settings and jobs. Other VMs keep their queues. Removing a Windows queue does not revoke access at the print server or cancel jobs already submitted there.

## How the app recognizes its queues

The app gives each new Windows queue a random receipt and records it with the address and Windows port in that queue's comment. Before removal it rechecks the VM, receipt, name, port and address. It skips unrelated printers and refuses to remove a queue with pending jobs or one shared or published by Windows.

If you renamed the Windows queue, edited its comment, changed its port or installed it before this feature, manage it directly in **Printers & scanners**. Do the same after an uncertain result. Inspect Windows before adding another copy.

## If the printer is missing

- Open **Manage** again after a change. Check local queues with `lpstat -r -v` and advertisements with `ippfind -T 2 _ipps._tcp --local --print`. New queues require a matching local CUPS destination, a simple queue name and a DNS address on the standard IPPS port. Windows must be able to reach and trust the server.
- Check the Windows print service and Guesthouse agent. Removing a Windows copy requires a running guest. Discovery never publishes a queue, changes trust, starts a forward or opens a firewall port.
- If you need a manufacturer USB driver, finish pending jobs first. **USB Devices → Attach** hands the entire physical device to the VM. Linux temporarily loses access. Use **Detach** or stop the VM to give it back. A shared IPPS queue covers printing only.

## What has not been tested

The Windows side has been tried only against a stand-in for the print service, and the Linux side only with fixed text. Nobody has yet printed through the real IPPS route from a Windows VM to the CUPS server on the host. Two things this depends on are untested:

- Whether a Windows VM on the default NAT network (passt) can resolve the host's `.local` name. The guest's DNS goes to the host's resolver, which often does not answer `.local`, and mDNS multicast does not cross passt.
- Whether Windows trusts the certificate CUPS makes for itself. Guesthouse does not change trust, so Windows may refuse the connection until you trust the certificate yourself.

If **Add to Windows** fails, or the queue appears but does not print, one of these is the likely cause. A VM on a bridged network reaches the host as any other machine on the LAN does. A VM with no network cannot reach CUPS, so the card is not offered.

See [CUPS sharing](https://openprinting.github.io/cups/doc/sharing.html), [local discovery](https://openprinting.github.io/cups/doc/man-ippfind.html), [Add-Printer](https://learn.microsoft.com/en-us/powershell/module/printmanagement/add-printer?view=windowsserver2025-ps) and [Remove-Printer](https://learn.microsoft.com/en-us/powershell/module/printmanagement/remove-printer?view=windowsserver2025-ps).
