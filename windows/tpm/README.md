# The TPM of native machines on Windows

`guesthouse-tpm.exe` is a machine's TPM 2.0: the [reference TPM](https://github.com/TrustedComputingGroup/TPM) of the Trusted Computing Group (TCG), which calculates with [OpenSSL](https://github.com/openssl/openssl). It is for Windows guests. Linux guests and development can use the small one that is built into `guesthouse-vmm` (`--tpm-builtin 1`).

It is a lot of C that reads what a guest wrote. So each machine's TPM is a process of its own, in a jail that lets it open no file, start no program and use no network (`shared/jail`). Whoever starts it hands it two pipes, a third one for what the user should know, and the open file with its state (`shared/tpm/src/windows/start.rs`). The Rust code here is what the C code stands on: time, random numbers, the state and the little of OpenSSL that its arithmetic needs around it.

`guesthouse-vmm` starts it with `--tpm-program guesthouse-tpm.exe --tpm-state FILE`, and `guesthouse-vmm --new-full-tpm-state FILE` makes that file for a new machine. The built-in TPM's file is another one, and neither reads the other's. A command that takes longer than a minute ends the process, and the guest then has no TPM until it's started anew. The minute goes on while the PC sleeps, as far as the code tells: a PC that is put to sleep in the middle of a command may take the guest's TPM away like that. No key is lost by it, and nobody has seen it yet.

A VMM that runs in a container can start nothing. Whoever starts it there starts the TPM first, and has the VMM inherit the pipes, whose numbers `--tpm-handles` says (`shared/tpm/src/windows/for_vmm.rs`). The VMM then has neither the state's file nor its path. The TPM ends by itself when the VMM is gone, however that went, and whoever started it ends it if it doesn't.

Tests that run the VMM with this program need its path in `GUESTHOUSE_TEST_TPM_PROGRAM`. Without it they say that they are skipped, and with `GUESTHOUSE_TEST_ALL=1` they fail.

## Building it

None of the C code is in this repository. `build.ps1` takes it from a checkout of [EDK2](https://github.com/tianocore/edk2) that you have, which brings both as submodules, at the commit that `windows/edk2.ps1` names. It changes nothing in that checkout or on the PC, and downloads nothing. It needs git and Visual Studio 2022's compiler, at the version it names.

    powershell -ExecutionPolicy Bypass -File windows\tpm\build.ps1 -Edk2 FOLDER -Out FOLDER
    $env:GUESTHOUSE_TPM_LIB = 'FOLDER'
    cargo build --release -p guesthouse-tpm-program
    powershell -ExecutionPolicy Bypass -File windows\tpm\check.ps1 -Program target\release\guesthouse-tpm.exe

Cargo links only a library that this `build.ps1` made, with the patches and switches that are here now. After a change to any of them it says so, and the library has to be built again, into a new folder. Without `GUESTHOUSE_TPM_LIB` it builds too, as in everybody's checkout and in CI, and says when it is started that there is no TPM in it. `check.ps1` stops if the program lacks one of the compiler's protections or needs a library that it shouldn't. An installed app has to carry the two files in `licences/`.

| What | Version |
|---|---|
| EDK2 | edk2-stable202611, `556dcfb466e9f05affeaff881d738807f8156d3c` |
| TCG's reference TPM | 1.84, `bc29a21d44b01396223c152a4834e52318591770` |
| OpenSSL | 3.5.7 of 9 June 2026, `8cf17aaeb4599f8af87fefd810b5b5fee90fe69e` |

## What is changed

`build.ps1` has a list of the switches that differ from TCG's own profile, with the reasons. TCG's simulator for developers is off, with its fixed keys and its commands of its own, and `layout.c` stops the build if anything of it is on. So is what no guest of ours asks for. `ALG_ECSCHNORR` stays on for one reason: TCG's test of its own algorithms doesn't compile without it.

There is one patch, `patches/1-secret-numbers-take-the-same-time.patch`. TCG's code hands secret numbers to OpenSSL without the mark that they are secret. With it, OpenSSL raises to a power in the same time whatever the number is.

Of OpenSSL only the arithmetic, the curves, AES and SHA are compiled, in C and not in assembler: no TLS, no certificates, no parser and none of its random numbers.

## Taking in a new version

Both have to stay current, as holes are found in both. OpenSSL announces them [on its site](https://openssl-library.org/news/vulnerabilities/), and TCG [on its own](https://trustedcomputinggroup.org/about/security/). EDK2 takes in new versions of OpenSSL a while after they are out, and new ones of the TPM more rarely.

1. Put EDK2's new tag and commit into `windows/edk2.ps1`. The firmware is built from the same commit, so build and test that as well.
2. Run `build.ps1`. It stops with the new SHA-256 of the source. Look at what changed in both (`git log` and `git diff` between the two commits in the submodules; for OpenSSL also `CHANGES.md`), then put the sum into `build.ps1`.
3. It also stops where a switch has another name, a patch no longer fits or a file is gone. `cargo build` stops where TCG's code asks the platform for something new.
4. If a structure in the state has changed, the twelve numbers in `layout.c` have too, and the TPM refuses every state from before. **Machines would lose their keys.** Such a version needs code in `src/engine/nv.rs` first that reads the old state. The numbers can't show a structure that means something else at the same length, so also look at the changes in `PERSISTENT_DATA`, `STATE_RESET_DATA`, `STATE_CLEAR_DATA`, `ORDERLY_DATA`, `OBJECT` and `NV_INDEX`.
5. `cargo test -p guesthouse-tpm-program` with `GUESTHOUSE_TPM_LIB` set, `check.ps1`, and a guest that was there before: its sealed secrets have to come out.

If one of the two needs a fix that EDK2 doesn't have yet, check that commit out in EDK2's submodule and let `Assert-Commit` know it, rather than carry the fix as a patch.

Holes in this version, as far as its own sources tell: OpenSSL's `CHANGES.md` names none that 3.5.7 still has. What was found after June 2026 can't be seen there. TCG's code comes without a list of fixes. One test here tries what we know of CVE-2025-2884.

## What the state file is, and what it can't do

One file for each machine, with everything the TPM remembers (`shared/tpm/src/state.rs`). A command is answered once what it changed is on the disk. If that fails, the TPM has failed, and answers nothing but errors until the machine is reset.

- Whoever can read the file can open the guest's disk. So only the system, administrators and its owner may, and a file that anybody else can read is refused.
- A guest that has taken over its TPM's process can do with this one file what it likes: destroy its own keys, or make the file longer until the disk is full. Nothing stops the second while the machine runs, as Windows has no right to write into a file that leaves out making it longer. The next start cuts the file back, and what the TPM had saved is still there if the guest left it alone.
- An old copy that is put back isn't noticed. The TPM is then what it was, and so is its count of wrong passwords. Going back to a snapshot does the same, on purpose.
- Two copies of a machine have the same TPM, and the same identity. A copy that is to be another machine needs a new file, and its guest has to be set up with it anew.
- The first use of a password after a start is answered with "send that again" once, while the TPM notes on the disk that passwords are in use. If the machine is then killed or loses its power, that counts as one wrong guess, as in every TPM. A new TPM allows 3 wrong guesses, and forgets one in 1000 seconds. Guests set that as they like: Windows takes 32 and 10 minutes, as far as we know.

## Its identity

The seeds that all its keys come from are made at the first start, from Windows' own random numbers. No two machines have the same, and nobody else knows them.

A TPM in a PC has a certificate from its maker for one of those keys, the endorsement key. This one has none: nobody would trust one from us, and one that says it is from a real maker would be a lie. Its maker is `GHST`, which isn't in TCG's list. Windows 11 (26H2, build 26300) installs and runs without that certificate: it calls the TPM ready, finds its PCRs as the firmware's log says, and a program's key made in the TPM signs. At each start it notes an error 1040 of TPM-WMI, as the certificate is the one thing that it misses for attestation. BitLocker with a key in the TPM and Windows Hello haven't been tried yet. While it was installed, Windows wrote that BitLocker can't go by Secure Boot here, as an entry is missing in the firmware's log (`CurrentPolicy`, event 813), and why hasn't been looked into. What doesn't work is proving to somebody else that the PC has a real TPM: attestation of the device, for example at a company that sets PCs up by it, and some games' protection against cheating.

It answers that it was designed to comply with FIPS 140-2 (`TPM_PT_MODES`), as TCG's code does with the switch that has it follow those rules. Nobody has certified it.

## Compared with TCG's profile for PCs

**The profile's side of this table is from memory** (PC Client Platform TPM Profile, versions 1.05 and 1.06). It has to be compared with the document before anybody relies on it. This TPM's side is what it answers, and `src/engine/tests.rs` holds it to that.

| What | Profile | This TPM |
|---|---|---|
| Version of the TPM library | 1.59 or later | 1.84 |
| PCRs | 24, with SHA-256 or SHA-384 | 24, with SHA-256. The guest's firmware can switch SHA-1 or SHA-384 on (`TPM2_PCR_Allocate`) |
| Algorithms | RSA 2048, P-256, P-384, AES 128 and 256, SHA-1, SHA-256, SHA-384 | the same |
| Keys that stay | room for 7 | 49 when it is new, and always 7 |
| Keys and sessions loaded at once | 3 and 3 | 3 and 3 |
| Sessions in all | 64 | 64 |
| Memory for the guest's data | about 7 KB, an index of up to 2048 bytes | 64 KiB in all, an index of up to 2048 bytes |
| Longest command | 4096 bytes, or what the registers take | 3968 bytes, which is what they take |
| Localities | 0 to 4 | the TPM knows 0 to 4, `guesthouse-vmm` gives the guest 0 |
| Start of a system measured while it runs (DRTM, PCRs 17 to 22) | optional | no |
| Interrupts | optional | no, guests ask until the answer is there |
| Certificate of the endorsement key | from the maker | none, see above |
