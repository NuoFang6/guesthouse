# Building and installing the display driver

You build this in Windows, and sign it on the machine that will run it. Nothing here gives you a signed driver, because I don't have a certificate Microsoft would accept, and I'm not sure this driver could get one.

## What you need

- A Windows 11 machine or VM to build in. It doesn't need a GPU.
- The Enterprise WDK ISO, from [Microsoft's download page](https://learn.microsoft.com/en-us/windows-hardware/drivers/download-the-wdk). It has the compiler, the SDK and the WDK in one file, so there's nothing to install. You accept Microsoft's licence yourself when you download it. I can't include it here, and don't put it in this repo.

## Building

Mount the ISO, run `LaunchBuildEnv.cmd` from it, and in that window, from this folder:

    msbuild GuesthouseDisplay.sln /m /p:Configuration=Release /p:Platform=x64 /p:SignMode=Off

The driver is in `x64\Release\GuesthouseDisplay`. You want `GuesthouseDisplay.dll` and `GuesthouseDisplay.inf` from there. The catalog file that's beside them gets replaced in the next step.

Warnings are not errors in this project, as newer compilers flag the forked code in places I haven't touched. My files build with none.

## Getting it into the app

The app does the installing below by itself, on each machine. It needs the DLL and INF in its program folder, and those are binaries, so they aren't in git.

A release has to carry them: `packaging/build-in-images.sh --display-driver FOLDER`, with those two files in `FOLDER`, and it refuses to make a release without it. `RELEASING.md` has the steps. The scripts and settings from this folder, and both licences, go in with them.

A build from source can't make the DLL on Linux, so it has no driver. That works, and the machine's row says so: Windows stays on its basic display, at about 64 Hz with no HDR. If you've built the driver, `GUESTHOUSE_DISPLAY_DRIVER=FOLDER` when you run `install.sh --from-source` or `packaging/build-release.sh` puts it in.

## Installing by hand

In the Windows guest, make a folder with `vdd_settings.xml` in it, and a `pkg` folder inside holding the DLL and INF. Then, in a command prompt as an administrator, from this folder. Windows won't run a script that isn't signed unless you say so, and this says so for this one run only:

    powershell -ExecutionPolicy Bypass -File setup\sign-and-install.ps1 C:\the\folder

After that, so that the screen comes up by itself:

    powershell -ExecutionPolicy Bypass -File setup\install-take-over.ps1 1920 1080 60

That has `take-over-display.ps1` run when anyone signs in at the console, with your size and refresh rate. It runs from `C:\Program Files\Guesthouse\idd`, so copy it there first, and Guesthouse Tools have to be in the guest. Only do this in a Guesthouse guest. On a real PC it leaves a monitor on a real GPU as it is, but the driver's display is still there beside it, where nothing shows it.

## What the certificate means

Windows won't install a driver package unless someone it trusts signed the catalog. So `sign-and-install.ps1` does this on your machine:

1. Makes a new certificate, just for this machine.
2. Puts it in the machine's Trusted Root and Trusted Publishers stores.
3. Signs the driver's catalog with it.
4. Deletes the private key.

Step 2 is the part to think about. A trusted root is powerful: while its key exists, it could vouch for anything on that machine. That's why step 4 is there. The key can't be exported, it's deleted before the install, and nothing is ever signed with it again. So nobody has that key afterwards, me included, and a new build means a new certificate.

Every install makes its own certificate, so there's nothing shared between machines to leak. A new install on the same machine removes the certificate from the last one first, along with any key a run that died might have left.

If you want it gone, remove the driver with `pnputil`, then delete the certificate named "Guesthouse display driver, this machine only" from both stores in `certlm.msc`.

A release can carry a catalog signed once, for every machine: `setup/make-catalog.ps1` makes it unsigned where the driver is built, and it is signed with the publisher's certificate before it ships. When `pkg` holds a `GuesthouseDisplay.cat` that Windows reads as validly signed, by a certificate issued for signing code by a CA Windows already trusts, `sign-and-install.ps1` uses it as it is: it puts that publisher's certificate in Trusted Publishers, so Windows installs the driver without asking, and skips steps 1 to 4. No root is added and no key is made. A catalog the machine signed itself never counts as one. Guesthouse Tools (`guest/windows-tools`) installs the driver this way.

This has only ever been done in a VM, and that's what it's for. I wouldn't run it on a machine that isn't a guest.

## Secure Boot

You can leave it on. I installed this with Secure Boot on, and it loaded and showed the right picture on that boot and the next, with no test signing and no warnings in Windows' Code Integrity log. The driver runs in user mode, so there's no kernel driver of ours for Secure Boot to refuse.

What I haven't tried:

- Memory integrity. It was off in my test.
- Smart App Control turned on. It was in evaluation mode in my test, and a self-signed driver could well upset it.
- Anti-cheat software, which may not like a home-made root certificate. I don't know.
