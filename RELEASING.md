# Cutting a release

The Linux host and the Windows host are released apart, each with a version of its own, so each goes out when it has something new. The Linux host's version is `version` in the workspace's `Cargo.toml`, and its tags are `vVERSION`. The Windows host's is `windows/version.txt`, and its tags are `windows-vVERSION`. A Linux release never changes `windows/version.txt`, and a Windows release never changes `Cargo.toml`'s version. Both start from `main`, so a release of either has what's merged by then, and the Windows host's installer carries what the Linux host shares with it, such as the NVAPI wrapper, as `main` has it.

## The quick way, for either host

1. **Run Release.** In the Actions tab, run `Release` (`.github/workflows/release.yml`) from `main` with the new `version`, like `0.11.0`, and the `host`, `linux` or `windows`. It checks that the version is well-formed and newer than the host's last tag, and that no tag or open release pull request for it exists. It opens the pull request `Release VERSION` (`Release Windows VERSION` for Windows) that changes only the version files, as `scripts/release-bump.sh` does, and turns on auto-merge. When the checks pass and it merges, the run tags that merge commit and pushes the tag. If a required check fails, or it hasn't merged in two hours, the run fails and says so, and nothing is tagged. Fix it, close the pull request, and run Release again. It needs the secret `RELEASE_PR_TOKEN`, as the pull request's checks and the tag's build don't start from `GITHUB_TOKEN`, and stops at once without it.

2. **Read the draft and publish it.** The tag starts the build, which makes the draft, as the sections below say. Publish it by hand: for Linux as the latest release, for Windows with "Set as the latest release" unticked. Nothing publishes by itself.

3. **The rest follows.** Publishing starts `Release files`, `Release credits` and `Point the installer`. With `RELEASE_PR_TOKEN` set, that one turns on auto-merge for its pull request, so `main` points at the release once the checks pass. If the AppImage wasn't on files.ruxn.com in time, that pull request is a draft and waits for a person, as step 7 says. A Windows release's site pull request (step 5 of the Windows host's steps) comes from the same workflow.

Everything below is what that does, and the fallback if a part of it fails.

## The Linux host

CI builds it from the tag, and makes the GitHub release as a draft. I read the draft and publish it, and the rest follows by itself. Building by hand on my own PC, below that, is the fallback. `SHA256SUMS` lists the hash of each file in the release.

### From the tag, in CI

1. **Set the version,** as step 1 of the by-hand way says. The `Release` workflow does this and step 2 too.

2. **Tag it and push the tag.** Tag the commit that pull request became on `main`.

   ```sh
   git tag vVERSION
   git push origin vVERSION
   ```

3. **CI builds it.** The tag starts the `Release build` workflow (`.github/workflows/release-build.yml`). It does steps 3 to 6 of the by-hand way:
   - It stops if the tag isn't on `main`, or isn't the version in `Cargo.toml`.
   - The display driver follows step 3's rule. If nothing compiled in `guest/drivers/windows-display` changed since the release before (lines that are only comments don't count), that release's DLL and INF go in again, checked against its `SHA256SUMS`. Otherwise a Windows runner builds it, with Visual Studio's WDK rather than the Enterprise WDK ISO. Then try the new driver in a guest before publishing.
   - It runs `packaging/build-in-images.sh` in `/var/tmp/guesthouse-release`, then step 5's three tests on what it built.
   - It makes the release as a draft, with the five files and notes drafted by `scripts/release-notes.py`. The notes come from the pull requests merged since the release before, squashed or with a merge commit, under the area each title starts with. They're only this host's: a pull request whose title names another host ("Mac host: ...", "Windows app: ..."), or that touched only another host's files (`mac/`, `windows/`, a host's own crates), is left out, and so are release and version pull requests and the ones pointing the installer or the site at a release. Whatever is left out is listed with why in a comment at the end, to put back by hand. A comment at the top says whether the tests passed.

   Nobody sees a draft, and nothing points at it. If the workflow fails, fix it and run it again from the Actions tab, with the tag and "release" ticked. That replaces a draft's files, and never touches a published release. With "release" unticked it only builds and tests.

4. **Read the draft and publish it.** Write the opening, sort the lines, and drop what nobody using it would notice. Check that the comment says the tests passed. Then publish it, as the latest release.

5. **Publishing starts the rest.** `Release files` puts the AppImage and its `.sha256` on files.ruxn.com. `Point the installer` opens the pull request of step 7, and `Release credits` writes the Thanks into the notes. Then go on from step 7.

`Release files` needs the publish address on files.ruxn.com's Worker. Until that's there, publish the AppImage by hand, as the end of step 6 says.

### By hand

The same release, built on my own PC. Pointing `main` at the release, the credits in its notes and the site's deploy follow by themselves from the release being published, as steps 6 to 8 say.

The order matters. `install.sh` on `main` is what points people at a release, so it changes last, once everything it names is really there.

Below, `VERSION` is the version with no `v`, like `0.2.0`, and `BUILD_FOLDER` is a new folder with about 10 GB free. Use a neutral one like `/var/tmp/guesthouse-release`, and never one under my home folder. Its path ends up in the binaries, as the compilers write down where each source file was. It has to be new because an old one keeps its QEMU tree, and the patch wouldn't get applied again.

1. **Set the version.** Change `version` in the workspace's `Cargo.toml`, run `cargo check` so `Cargo.lock` follows (or run `scripts/release-bump.sh linux VERSION`, which does both), and merge that into `main` with a pull request. `main` takes nothing else, and the checks have to pass.

2. **Tag it.** Tag the commit that pull request became on `main`. The download URLs have a `v` in them, so the tag must too.

   ```sh
   git tag vVERSION
   ```

3. **Build the display driver.** This one step is in Windows, as [guest/drivers/windows-display/BUILDING.md](guest/drivers/windows-display/BUILDING.md) says, from the tagged commit. Copy `GuesthouseDisplay.dll` and `GuesthouseDisplay.inf` to a folder on this PC, outside the repo. They never go in git.

   If nothing compiled in `guest/drivers/windows-display` has changed since my last build, I reuse that build and skip Windows. `git diff LAST_BUILD vVERSION -- guest/drivers/windows-display` shows it. The docs, the licences, `vdd_settings.xml` and the scripts in `setup/` don't count, as step 4 takes those from the tree.

4. **Build it in the images.** It needs podman or docker and no root, and takes a commit with nothing uncommitted. It stops if the release needs a glibc above 2.39, if the bundled source is missing, if it has no display driver, if it couldn't download OpenSSH for Windows, if the guest's window app didn't build, or if an archive has a link that points nowhere. The driver's licences go in beside it.

   ```sh
   packaging/build-in-images.sh --out BUILD_FOLDER --display-driver DRIVER_FOLDER --mcp-dir MCP_FOLDER
   ```

   `MCP_FOLDER` holds `ruxn-mcp`, the file [shared/mcp/mcp.json](shared/mcp/mcp.json) names for `linux_x86_64`, downloaded from its `base`, checked against its `sha256` and made executable. Without `--mcp-dir` the build goes through and the release has no `ruxn-mcp`.

   With `--tools TOOLS_FOLDER` the guests get Guesthouse Tools signed: the folder holds the signed payload as `payload/` and the signed setup as `guesthouse-tools-setup.exe`, as [guest/windows-tools/README.md](guest/windows-tools/README.md) says how to make. Without it the build packs the setup itself, unsigned.

   The last lines it prints are the version and two hashes for step 7.

5. **Try it.** Both of these need the release in `BUILD_FOLDER`, and neither touches your real home folder.

   ```sh
   tests/install/run.sh
   tests/install/real-run.sh BUILD_FOLDER NEW_SCRATCH_FOLDER
   tests/install/real-in-containers.sh BUILD_FOLDER
   ```

6. **Upload it.** Push the tag, then make the release with these five files, and no others. Nothing points at it yet, so a mistake here costs nothing.

   ```sh
   git push origin vVERSION
   gh release create vVERSION --title VERSION --notes-file NOTES \
     BUILD_FOLDER/guesthouse-VERSION-x86_64.tar.xz \
     BUILD_FOLDER/guesthouse-installer-VERSION.AppImage \
     BUILD_FOLDER/guesthouse-VERSION-source.tar.xz \
     BUILD_FOLDER/guesthouse-VERSION-bundled-source.tar \
     BUILD_FOLDER/SHA256SUMS
   ```

   Write `NOTES` without a credits section. Once the release is published, the `Release credits` workflow adds one to the notes: a line for each pull request of someone outside the project that was merged since the release before, as `scripts/release-credits.py` finds them. To see it first, run `scripts/release-credits.py TAG`. If the workflow didn't run, run it from the Actions tab with the tag. The README's Thanks list names projects, not people.

   The two sources are there for the GPL and the LGPL, so a release doesn't go out without them. They have to stay up for as long as the payload does.

   The site's download button points at the AppImage on files.ruxn.com, not at GitHub. Publishing the release starts the `Release files` workflow, which puts it there with its hash. If it can't, publish them by hand with the file drop's `files` tool:

   ```sh
   cd BUILD_FOLDER
   sha256sum guesthouse-installer-VERSION.AppImage > /tmp/guesthouse-installer-VERSION.AppImage.sha256
   files publish guesthouse guesthouse-installer-VERSION.AppImage
   files publish guesthouse /tmp/guesthouse-installer-VERSION.AppImage.sha256
   ```

7. **Point `main` at it, last of all.** Publishing the release starts the `Point the installer` workflow. It downloads the payload and the source again and checks them against `SHA256SUMS`, waits for the AppImage's `.sha256` on files.ruxn.com, and opens the pull request `Point the installer at VERSION`. That one sets `RELEASE_VERSION`, `PAYLOAD_SHA256` and `SOURCE_SHA256` in `install.sh`, `version` and `hash` in `packaging/nix/package.nix`, the version in the README's note, and in `site/public/index.html` the Linux version at the top, the AppImage's links, name and size, and the release's link, name and size, all by `scripts/point-installer.py`. If the AppImage isn't on files.ruxn.com within half an hour, the pull request is a draft: publish it, then mark it ready. Read the pull request, and merge it once the checks pass. From that moment the one line installs this release, `--update` and `--check-update` offer it to everyone, and the flake gives it to NixOS. If the workflow didn't run, run it from the Actions tab with the tag, or do the same by hand with `scripts/point-installer.py VERSION SHA256SUMS PAYLOAD_BYTES APPIMAGE_BYTES`.

   The merge starts the Packages workflow, as it changes `install.sh`. It downloads the release, checks it against the two hashes, and puts a copy of its files on pkg.ruxn.com, the deb, rpm and pacman packages in their signed repositories with an attestation each, and last of all `guesthouse/latest.json`. From that moment `--check-update` and the app in a package offer it too. Watch the run. If it fails, run it again from the Actions tab: what it published already stays as it is.

8. **The site deploys itself.** A change to `site/` on `main` runs the `Site deploy` workflow, which does what `cf deploy public` in `site` did. Open the page after the merge and see that it names the new version. If the workflow fails, run it again from the Actions tab, or deploy by hand as before.

9. **Check it from the outside.** Run `install.sh --dry-run` from the raw URL, in a fake HOME. It should download, verify and show the plan.

If something's wrong after step 7, revert that one commit, and everyone goes back to the release before. A file on a release must never change once `main` names it: fix it with a new version.

## Proxmox's package

The Proxmox package workflow builds each new `pve-qemu-kvm` from Proxmox the night it comes out and puts it in the `testing` suite of `pkg.ruxn.com/proxmox`. A version that's in either suite already isn't built again. When our patch changes and Proxmox's version doesn't, run the workflow by hand with a new suffix, such as `+gpupv2`. It refuses a version that's published.

The Packages workflow puts each release's deb in that `testing` too, in a job of its own after the release's repositories are up, and `guesthouse-pve` with it. That one is built from the release's source, `guesthouse-VERSION-source.tar.xz`, checked against `install.sh`'s hash, by `packaging/packages/build-guesthouse-pve.sh`, so its scripts are the tag's, and goes in Guesthouse's apt repository beside the deb. Both are the files Guesthouse's apt repository has, so their attestations hold. If that job was cancelled, the Proxmox refresh workflow brings the release the next morning, or right away when it's run by hand.

`stable` gets a set, the packages that have run together with a GPU-PV VM on a real card. Run the Proxmox stable workflow with each package `testing` has and the version that ran, such as `guesthouse=0.20.0-1 guesthouse-pve=0.20.0-1 pve-qemu-kvm=11.1.3-4+gpupv2`. `guesthouse` and `guesthouse-pve` are of one release, as the scripts go with that release's Guesthouse, and a set that names two releases is refused. So a set with a Guesthouse from before `guesthouse-pve` can't go to `stable` once `testing` has a `guesthouse-pve`: promote it before the first release that has one. It waits for a reviewer's approval in the `proxmox-stable` environment. `packaging/packages/proxmox-set.sh promote` then checks `testing`'s signature and each file, and refuses a set that leaves out a package `testing` has, that names `guesthouse` and `guesthouse-pve` of two releases, or that `stable` has something newer of. It copies the same files to `stable`, leaving a package that `stable` has in that version already as it is, and the workflow signs `stable`'s index again. `testing` keeps the newest three builds of each package and whatever `stable` has, so a set can name the Guesthouse that `stable` has with a newer `pve-qemu-kvm`. A set whose Guesthouse three newer releases have pushed out of `testing` has to run on a card again with a newer one.

## The Windows host

The Windows host is built and released by hand, on a Windows PC, for now. A tag starts no build. `Release build, Windows host` (`.github/workflows/release-windows.yml`) runs only when it's started from the Actions tab, with a tag that's pushed already.

`guesthouse-windows-latest.json`, which names the installer and its SHA-256, is signed with the release key (see [The release key](#the-release-key)). The app offers only a file a release key signed, then checks the installer against that SHA-256 before it runs it. The signer, `guesthouse-control`'s `sign_latest`, signs the file and reads it back as the app does, and leaves it as it was if the app wouldn't take it.

### By hand

This is on Windows, from a clean checkout, with git, cargo, gh and the cf CLI on PATH and each signed in. The display driver comes from a build of `guest/drivers/windows-display` named with `-DisplayDriver FOLDER` (its `BUILDING.md` says how to build it), or is built here with `-BuildDisplayDriver`, which needs a Visual Studio with the WDK. Release the driver build that was tried on the guests.

1. **Set the version.** Change `windows/version.txt` to the new version (`scripts/release-bump.sh windows VERSION` does it), three numbers and no `v`, and merge that into `main` with a pull request, `Windows VERSION`. It takes nothing else, and the checks have to pass. The service says this version to the app, the installer puts it in Settings > Apps, and the app compares it with the newest to offer the update. The `Release` workflow does this step and pushes the tag `windows-vVERSION` on the merge, which builds nothing.

2. **Build it and try it.** From a checkout of `main` at that merge, run `powershell -ExecutionPolicy Bypass -File scripts\windows-release.ps1 -DryRun -DisplayDriver FOLDER`. It stops if the tree isn't clean, or if the tag or the installer of this version is published already, as a published file never changes; when the `Release` workflow pushed the tag, give `-BuildOnly -DryRun` instead, which leaves out only the tag's check. It builds the app and the installer into `target\windows-release\VERSION\`, with `guesthouse-setup-VERSION.exe`, its `.sha256`, WinFsp's source and an unsigned `guesthouse-windows-latest.json`, and publishes nothing. Install it on this PC with `guesthouse-setup-VERSION.exe --silent`, make a new Windows machine and start a Linux one, and see each one's screen in Guesthouse's own viewer.

3. **Release it.** With the release key's private half in `GUESTHOUSE_RELEASE_KEY` (from the password manager, for these commands only), run the script again without `-DryRun`. It builds again, signs the latest file, tags the commit `windows-vVERSION` and pushes the tag, and makes the GitHub release `Windows VERSION` with the installer, its `.sha256` and WinFsp's source, which isn't marked latest, as that's the Linux host's. Then it publishes WinFsp's source if it isn't up yet, the installer, its `.sha256` and, last of all, `guesthouse-windows-latest.json` to the file drop with `cf r2 objects put`: the bucket `ruxn-files`, at `pub/guesthouse/`, which files.ruxn.com serves as `/p/guesthouse/`. It downloads the installer back to check it. From the moment the latest file is up, every app offers the new version.

   When the tag is on GitHub already, the script stops before building, so the files built in step 2 are released by its steps 4 and 5 by hand, in their order:

   ```powershell
   cargo build --release --locked -p guesthouse-control --example sign_latest
   target\release\examples\sign_latest.exe sign target\windows-release\VERSION\guesthouse-windows-latest.json
   gh release create windows-vVERSION SETUP SETUP.sha256 WINFSP-SOURCE --repo ruxnlabs/guesthouse --verify-tag --latest=false --title "Windows VERSION" --notes "..."
   cf r2 objects put pub/guesthouse/NAME --bucket-name ruxn-files --file FILE --content-type application/octet-stream
   ```

   `sign_latest` runs with the key in its environment only. `cf r2 objects put` goes once for each file, the installer, then its `.sha256`, then `guesthouse-windows-latest.json`, and WinFsp's source first if it isn't up. The notes are the script's own. Then download the installer back from files.ruxn.com and from the release, and check both against its SHA-256.

   Publishing the release starts `Release files`, which sees no `guesthouse-windows-latest.json` among the release's files, says it was released by hand, and uploads nothing.

4. **Point the site at it. This is automatic.** Publishing the release also starts `Point the installer`, the same workflow as Linux's. For a `windows-vVERSION` release it downloads the installer and checks it against its `.sha256`, waits up to half an hour for that `.sha256` on files.ruxn.com to show the same hash, then opens `Point the site at Windows VERSION`. That changes only the Windows version in the line at the top and the installer's link, name, size and hash link in `site/public/index.html`, and nothing else, and it stops if any of those places isn't found exactly once. With `RELEASE_PR_TOKEN` set it turns on auto-merge, so the site follows once the checks pass, and `Site deploy` puts it up. If the hash never shows, the pull request is a draft and waits for a person. If the workflow fails, run `Point the installer` again from the Actions tab with the tag, like `windows-v0.12.0`, or set those places in `site/public/index.html` by hand in a pull request.

If the release is wrong, publish a new version: a file on the file drop never changes once it's up. To stop apps offering a broken one meanwhile, put the previous version's `guesthouse-windows-latest.json` back.

### Guesthouse's own VMM

The installer carries what a machine on [Guesthouse's own VMM](docs/windows-host.md#guesthouses-own-vmm) needs if the script gets both `-Firmware FOLDER` and `-TpmLibrary FOLDER`. Without them, machines of that installer run on Hyper-V only. As long as no machine may start on it (`MAY_START` in `windows/host/src/windows/native_vmm.rs`), a release needs neither. Once one may, the script stops without them. It also does once `windows/own-vmm-parts.json` is there.

Both are built by hand before, from the same checkout of EDK2, as [windows/firmware/README.md](windows/firmware/README.md) and [windows/tpm/README.md](windows/tpm/README.md) say. The firmware has to be built with `-Revocations`, as the installer's script refuses one that lets known bad boot loaders start. Every file is checked against the folder's `SHA256SUMS` before anything is built or copied, and `guesthouse-tpm.exe` against `windows/tpm/check.ps1`. Both builds note by which scripts they were made, and a release takes only those of its own checkout, so after a change to `windows/firmware` or `windows/tpm` they are built again. Every file that goes into an installer is searched for private keys in the usual forms (PEM, PuTTY, RSA and elliptic curves in DER, PKCS #12 and Windows' own), and one that is found stops the build. The search can't see a key that is compressed, encrypted or written as a plain number, so keep keys out of these folders in any case. The finished installer is read back, and has to have every file that the service asks for before it starts such a machine.

CI can build neither. It would need EDK2 `edk2-stable202611` with its submodules, NASM 2.16.01, iasl 20230628, Python, MSVC 14.44.35207 and Microsoft's list of revoked programs, each fetched from its project and checked against a SHA-256 in this repo. The other way is what remoteman does: publish one build of both, pin its SHA-256 here and have CI fetch it. Which of the two it is, and whether every release has the same platform key (`-PlatformKey`), isn't decided. The second way is written and off: nothing is published and nothing is pinned, so CI builds an installer without the parts. This turns it on:

1. **Make the file,** from the checkout that both were built with:

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\windows-parts.ps1 make -Firmware FOLDER -TpmLibrary FOLDER -Out FOLDER
   ```

   It writes `guesthouse-vmm-parts-HASH.tar`, with the start of its SHA-256 in its name, and its pin, `own-vmm-parts.json`. The same two builds always give the same file. It has the firmware, the TPM's library, their licences and their `SHA256SUMS`. The certificates in `keys/` stay out, and the same search for private keys stops the script. `-UnmarkedFirmware` is for a firmware from before its build noted the scripts: it goes in on your word that this checkout makes it, and the script writes the note.
2. **Publish the file once,** and it never changes: `cf r2 objects put pub/guesthouse/guesthouse-vmm-parts-HASH.tar --bucket-name ruxn-files --file FILE --content-type application/x-tar`. Download it back and check its SHA-256.
3. **Pin it:** put `own-vmm-parts.json` into `windows/` with a pull request.

From then on `Release build, Windows host` fetches that file with `scripts/windows-parts.ps1 fetch`, and stops if it isn't there, isn't whole, has another SHA-256 or was made by other scripts than the tag's. By hand, run the same command first, and give `windows-release.ps1` the two folders that it names. A change to the firmware's `build.ps1` or its tool in `src` (its tests aside), `windows/edk2.ps1`, or the TPM's `build.ps1`, `layout.c` or patches needs a new file and a new pin, and the release stops until it has them.

### In CI, started by hand

`Release build, Windows host` builds the installer on a Windows runner from a tag that's pushed already, with `scripts/windows-release.ps1 -BuildOnly`, which builds the display driver there. With "release" on, it makes the release `Windows VERSION` as a draft, not marked latest, with the installer, its `.sha256`, WinFsp's source and the signed `guesthouse-windows-latest.json`. Download the installer from the draft and try it as step 2 says. Publishing the draft starts `Release files`, which puts the files on files.ruxn.com with the latest file last, and `Point the installer`.

## The release key

One Ed25519 key signs what the apps fetch from files.ruxn.com and then trust: the Windows host's `guesthouse-windows-latest.json`, and the guest driver packages' manifests, `guesthouse-windows-setup-latest.json` (and `guesthouse-windows-driver-latest.json`, for Mac apps from before the driver's setup program) and `guesthouse-linux-driver-latest.json`, which the Mac app fetches. Its public half is in `RELEASE_KEYS` in `shared/update-check/src/signed.rs`, the list every host checks against. Its private half, in hex, is the `GUESTHOUSE_RELEASE_KEY` secret, which `release-windows.yml`, `windows-pvg.yml` and `linux-package.yml` pass to their signing steps only, and is kept in the password manager too; it is never in the repo.

Make a key with `cargo run -p guesthouse-update-check --example release_key -- new-key KEY-FILE`, which writes the private half to KEY-FILE and prints the public half. A new key goes into `RELEASE_KEYS` in a release of each host before the first file it signs, and an old one comes out once no published file is signed with it. `cargo run -p guesthouse-update-check --example release_key -- sign-driver MANIFEST` signs a driver manifest by hand, as the workflows do. `verify-driver MANIFEST` says whether a manifest is signed by a key in `RELEASE_KEYS`. When a version's manifest is up without such a signature, as the first ones went up, or under a key that has come out, the next run of its workflow signs that manifest as it is and replaces only it, after checking every file it names is up with the SHA-256 it gives (`scripts/driver-manifest-resign.sh`).

When a guest driver gains features that need a newer Mac helper, enter the first Guesthouse **Mac app version** that includes that helper in the driver workflow’s `macos_features_from` input. For automatic builds, the corresponding repository variable is `KOSM_LINUX_MACOS_FEATURES_FROM` or `KOSM_WINDOWS_MACOS_FEATURES_FROM`. Use a version verified with that release. Leave the field empty when there is no known requirement. The signer binds this advisory to the package with a second signature, so older installers can still verify the package. Existing published versions keep their original manifest.
