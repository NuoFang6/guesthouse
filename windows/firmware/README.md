# The firmware of native machines on Windows

`build.ps1` builds [EDK2](https://github.com/tianocore/edk2)'s OVMF for x64 from a checkout you have, at the commit it names. It takes the source out of git, so files that are only in the folder don't get in. It changes nothing in that checkout or on the PC, and downloads nothing. It needs Python, NASM, iasl, git, cargo and Visual Studio 2022's compiler, at the versions it names. In a new folder it leaves:

| File | What it is |
|---|---|
| `OVMF_CODE.fd` | The firmware. The same source and tools give the same file, wherever the folder is. |
| `OVMF_VARS.fd` | Empty variables. A machine that starts with them has no Secure Boot until somebody puts keys in. |
| `OVMF_VARS.secboot.fd` | Variables with the keys, so Secure Boot is on from the first start. |
| `keys/` | The certificates in it. `platform-key.cer` is made new in each build, unless `-PlatformKey` names an older one. Its private half is never written anywhere. |
| `licences/`, `built-from.txt`, `SHA256SUMS` | What a release has to carry, and what this was made from. `Built by:` is a hash over `build.ps1` and the tool below, and a release takes only a firmware by its own checkout's. |

Each machine gets its own copy of one of the variable files, which `guesthouse-vmm --code OVMF_CODE.fd --uefi-vars COPY.fd` keeps up to date.

## The list of revoked programs

EDK2 doesn't have it, and **a release needs it**: without it, boot loaders with known holes start with Secure Boot on. Take `PostSignedObjects/SignedByKEK2023/dbx_x64.efiauth2` from Microsoft's [secureboot_objects](https://github.com/microsoft/secureboot_objects) at commit `92b433ecf7154c7bf1b8f45245233bdde6cd14e5` (2026-09-01, 291 entries) and give it as `-Revocations`. The script knows it by its SHA-256, `524c796ade42db0048b656f6cf3863832174ae7f58cad6986d1ccae1e3d3ecd1`, and takes no other. A newer list has to be named in the script and here. The older `DBXUpdate.bin` is out of date. Windows also adds to the list itself when it updates.

## Where the variables are, and what that protects

Secure Boot is worth as much as the variables with its keys. On a PC, and in QEMU with KVM, System Management Mode keeps the operating system from writing them past the firmware. The Windows Hypervisor Platform has no such mode. With the variables in a flash chip, a guest's kernel could write whatever it likes into them, and OVMF refuses to start with Secure Boot like that.

So the guest gets no flash with variables. `guesthouse-vmm` keeps them, and the firmware asks it for each one (EDK2's `QEMU_PV_VARS`, `shared/vmm/src/devices/uefi_vars.rs`). The rules of the UEFI specification are checked there. The guest can only send requests, and none is believed because it seems to come from the firmware: that runs in the guest too, and what is in the guest's memory can be changed.

So once a machine has a platform key, nothing in the guest can

- change or delete the keys (`PK`, `KEK`, `db`, `dbx`) without a signature by the holder of the right one,
- turn Secure Boot off, or get into the mode in which the setup screen changes keys without a signature.

And once a program that isn't the firmware's could have started, nothing in the guest can have a program start before the system (`Driver####`, `SysPrep####`) or write what only the firmware should.

The host decides the rest, with two options of `guesthouse-vmm`:

| Option | What it does |
|---|---|
| `--secure-boot 0` | Turns Secure Boot off for this machine. The keys stay, and stay protected. |
| `--unlock-secure-boot-keys 1` | Lets the setup screen change the keys, until this process ends. So can any other program that starts before the system, so it is for this one purpose only. |

Without the second, the setup screen says that it was refused, or, for "Reset Secure Boot Keys", does nothing. A machine without a platform key is in setup mode: there everybody can put keys in, and the platform key, which has to be the last, ends that.

What it doesn't do:

- An old signed change is refused by its time, but the time is gone with the variable. After its holder deletes `db`, for example, with a signature, an older signed `db` is accepted again. The specification has it so.
- It protects the guest from what runs in it, not from this PC. Whoever can write the machine's files can change its variables.
- Memory the firmware has while the system runs isn't guarded. A kernel can change the firmware's code there, but gains no key by it. A reset clears the firmware's memory and gives back the CMOS as it was, so the next start finds nothing of that.
- A variable that belongs to whoever signed it first (authenticated, but none of the keys) is refused. Nothing we start has needed one.

`build.ps1 -Flash` makes the other kind, with its variables in a flash chip (`--vars`) and without Secure Boot.

## The tool

`guesthouse-firmware-store`, the crate in this folder, reads and writes EDK2's variable files. `list FILE` shows what is in one, and `fill` is what `build.ps1` puts the keys in with.
