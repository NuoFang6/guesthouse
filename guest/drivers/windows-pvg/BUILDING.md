# Building the Windows graphics driver

Everything here is cross-built on an arm64 Mac. Nothing needs Visual Studio, the package's catalog is made on Windows. The production DXMT shader helpers use Xcode's Metal compiler. The kernel driver is built with clang and lld-link against Microsoft's driver kit. The user-mode parts are built with llvm-mingw.

## What you need

All of it goes in one folder, called `ROOT` below. None of it is in this repo.

| Where in `ROOT` | What | From |
|---|---|---|
| `.tools/llvm-mingw` | llvm-mingw 20261117, the macOS universal build | [its releases](https://github.com/mstorsjo/llvm-mingw/releases) |
| `.tools/wdk/microsoft.windows.wdk.arm64` | Microsoft's driver kit for arm64, 10.0.28000 | the `Microsoft.Windows.WDK.ARM64` package on nuget.org, unzipped |
| `.tools/wdk/microsoft.windows.sdk.cpp`, `.tools/wdk/microsoft.windows.sdk.cpp.arm64` | the Windows SDK's headers and arm64 libraries, 10.0.28000 | the `Microsoft.Windows.SDK.CPP` and `Microsoft.Windows.SDK.CPP.arm64` packages, unzipped |
| `.tools/src/dxmt` | DXMT at commit `faa73e4a0686e432ce5d3bb99a02b5363d76885c` | `git clone https://github.com/3Shain/dxmt` |
| `.tools/src/mesa` | Mesa (`pvg-air`) at the source pin in `mac/build-kosm-host.sh` | `git clone -b pvg-air https://github.com/ruxnlabs/mesa` |
| `.venv/bin/meson`, `.venv/bin/cmake` | meson, cmake, mako, pyyaml, packaging | `python3 -m venv ROOT/.venv && ROOT/.venv/bin/pip install meson cmake mako pyyaml packaging` |

Also `ninja`, `python3`, `lld-link` (`LLD_LINK` names it if it isn't `/opt/homebrew/bin/lld-link`), and `osslsigncode` from Homebrew, plus `llvm`, `spirv-tools`, `spirv-llvm-translator`, `libclc`, `bison`, and `pkgconf` for the Mesa tools and Windows Vulkan/OpenGL ICDs.

Microsoft's packages are under Microsoft's licence, which you accept when you fetch them. Don't commit them or pass them on.

## Steps

1. DXMT's shader compiler, airconv, and the LLVM 15 it needs, for the Mac and for Windows on arm64 (and 32-bit x86 for WoW64). This takes a while the first time, and fetches LLVM 15.0.7's source and checks its SHA-256:

        sh dxmt-win/airconv-build.sh ROOT

   After changing the airconv patches, use a fresh build root. The fetch step applies the patches when it first creates `ROOT/.tools/airconv-src`.

2. The kernel driver, the user-mode driver and the tools:

        sh ruxnwddm/build.sh ROOT

3. `winemetal.dll`, DXMT's Direct3D 11, Direct3D 12, and DXGI under our names (`ruxnd3d11.dll`, `ruxnd3d12.dll`, `ruxndxgi.dll`), and the test programs:

        sh dxmt-win/build.sh ROOT

   To rebuild only the two winemetal DLLs for an existing DXMT package after step 1, use `RUXN_STANDIN=0 CHECKS=0 sh dxmt-win/build.sh ROOT --winemetal`. The outputs are `ROOT/build/dxmt-win/obj/winemetal.dll` (ARM64X) and `ROOT/build/dxmt-win/obj-x86/winemetal32.dll` (x86). Both must go into the package before generating its catalog. Set `DEVELOPER_DIR` to an Xcode installation with the Metal toolchain for both build steps.

4. In the dedicated Mesa build checkout, prepare the same verified source tree as the Mac helper and Windows CI. Run from `guest/drivers/windows-pvg` with `ROOT` replaced by the build directory:

        tree=$(sh ../../../mac/build-kosm-host.sh --source-tree ROOT/.tools/src/mesa)
        git -C ROOT/.tools/src/mesa read-tree -m -u HEAD "$tree"

   Build Mesa's native SPIR-V and AIR tools, then the Vulkan 1.4 (`ruxnvk.dll`) and OpenGL 4.6 (`ruxngl.dll`) ICDs:

        sh vk-win/mesa-tools-build.sh ROOT
        sh vk-win/build.sh ROOT
        sh gl-win/build.sh ROOT

The output is in `ROOT/build/ruxnwddm`, `ROOT/build/dxmt-win`, `ROOT/build/vk-win`, and `ROOT/build/gl-win`. `ruxnumd.dll`, `winemetal.dll`, `ruxndxgi.dll`, `ruxnd3d11.dll`, `ruxnd3d12.dll`, `ruxnvk.dll`, and `ruxngl.dll` are built as ARM64X hybrid DLLs so both native arm64 and x64 apps under Prism load them, alongside 32-bit x86 companion DLLs (`ruxnumd32.dll`, `winemetal32.dll`, `ruxndxgi32.dll`, `ruxnd3d11_32.dll`, `ruxnd3d12_32.dll`, `ruxnvk32.dll`, `ruxngl32.dll`) for 32-bit x86 WoW64 processes.

## Check DXIL shader inputs

On a Windows ARM64 test guest with Kosmodrom, put `d3d12more-x64.exe` from the DXMT build beside its `ruxndxgi.dll`, `ruxnd3d12.dll` and `winemetal.dll`. In a command prompt run

    set RUXN_AIR_CACHE=0
    d3d12more-x64.exe dxmt inputmask

The two controls and three partial-mask cases should each report `wrong=0/256` for both colour patterns. The vertex and pixel shaders read all four components even when the input usage mask reports only X. This test runs only when named in direct DXMT mode because the modified shaders are unsigned.

## Signing

Build the Kosmodrom panel on Windows before gathering the files to sign. From the repository root,
run `rustup target add aarch64-pc-windows-msvc` and
`cargo build --locked --release --target aarch64-pc-windows-msvc -p guesthouse-kosm-panel`.
Put `target/aarch64-pc-windows-msvc/release/guesthouse-kosm-panel.exe` beside the driver files.
`release/sign.ps1` signs the panel with the same test certificate as the graphics driver.

Windows only loads a kernel driver that's signed. For a test build, make your own test certificate and set `SIGN_CERT` and `SIGN_KEY` to its PEM certificate and key before step 2. Without them the driver is built and not signed. The user-mode DLLs don't need a signature of their own, but the package's catalog, `ruxnwddm-full.cat`, covers every file in it and must be signed with the same certificate. The catalog is made on Windows, with PowerShell's `New-FileCatalog -CatalogVersion 2.0` over the package's folder, and signed with `Set-AuthenticodeSignature` (or with `Inf2Cat` and `signtool` from the driver kit).

Never put the private key in the package or in this repo. `release/package.sh` refuses a folder that has one.

## The setup program

The driver is installed by one file, `guesthouse-guest-setup.exe`. Three steps make it, all on the Mac:

1. `dotnet build -c Release release/GuesthouseResize.csproj -o SIGNED_DIR` builds the display helper, and `ruxnmft/build.sh ROOT` the video decoder's DLLs; put them beside the signed driver files.
2. `release/payload.sh SIGNED_DIR PAYLOAD` lays out what the program installs: `setup.ps1`, `driver\` with the INF, the catalog and the INF's files, the display helper, the Kosmodrom panel, and the public certificate when `SIGNED_DIR` has one. It prints the version, from the INF's `DriverVer`.
3. Build `windows/setup` twice, for Windows on ARM with `--features guest` (the program) and for the Mac (the packer), then pack:
   `guesthouse-setup --pack --exe target/aarch64-pc-windows-gnullvm/release/guesthouse-setup.exe --payload PAYLOAD --version VERSION --out guesthouse-guest-setup.exe`.

To sign with your own certificate, sign the exes and DLLs in `PAYLOAD` before step 3, and the packed exe after it; signing the packed exe changes nothing the program reads. `guesthouse-setup --pack --uninstaller --exe ... --version VERSION --out PAYLOAD/uninstall.exe` makes the uninstaller ahead, so that it is signed with the rest.

Try it in a guest with `guesthouse-guest-setup.exe --dry-run`, which changes nothing.

## The package of loose files

Mac apps from before the setup program fetch the driver as loose files. With the files signed, `release/package.sh SIGNED_DIR OUT_DIR` lays that package out: each file under the name it's published by, a `.sha256` beside each, and `guesthouse-windows-driver-latest.json`. `SIGNED_DIR` holds `ruxnwddm.sys`, `ruxnwddm-full.inf`, `ruxnwddm-full.cat`, `ruxnumd.dll`, `winemetal.dll`, `ruxndxgi.dll`, `ruxnd3d11.dll`, `ruxnd3d12.dll`, `ruxnvk.dll`, `ruxnvk_icd.json`, `ruxngl.dll`, the 32-bit x86 WoW64 files (`ruxnumd32.dll`, `winemetal32.dll`, `ruxndxgi32.dll`, `ruxnd3d11_32.dll`, `ruxnd3d12_32.dll`, `ruxnvk32.dll`, `ruxnvk32_icd.json`, `ruxngl32.dll`), `guesthouse-kosm-panel.exe`, and the public certificate as `ruxn-driver.cer`.
