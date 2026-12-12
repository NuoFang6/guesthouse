# Vulkan coverage check

Run this in a Linux guest to find out whether holes in an alpha mask come from the filter, a depth write after `discard`, or a difference between the depth and colour passes. It renders a synthetic 64 × 64 image offscreen. It needs no game, display server, root access or Guesthouse management tools.

## Run in the guest

Use a little-endian guest with Python 3.9 or later, a C11 compiler available as `cc`, the Vulkan development headers and loader, and `glslangValidator` or `glslang`. If installed, `spirv-val` checks each compiled shader. The device needs Vulkan 1.3 with dynamic rendering, synchronization2, sampled RGBA8, a BGRA8 colour attachment, a D32 float depth attachment and coherent host-visible memory.

From this directory, choose a new output directory for each run.

```sh
python3 compare.py run first
python3 compare.py check first
```

If the Vulkan loader offers more than one device, select a driver using its installed JSON manifest. To compare Kosmodrom with a software reference, set these variables to their respective manifests in the guest. The filename depends on the distribution and architecture.

```sh
python3 compare.py run gpu --icd "$GPU_ICD"
python3 compare.py run software --icd "$LAVAPIPE_ICD"
python3 compare.py check gpu software
```

Each run builds the executable and shaders in a temporary directory. The output directory holds nine readbacks, each containing 4,096 BGRA8 pixels followed by 4,096 little-endian D32 floats in the same row order. Keep readbacks outside the source tree. The `check` command only needs Python and reads the files without modifying them.

## Read the result

The first draw renders slanted strips and discards fragments below the alpha cutoff. The second draws a more distant background. A surviving strip must be green with depth 0.75. A hole must show blue with depth 0.5. The red channel records sampled alpha and the last channel magnifies values near 0.5.

- `nearest` and `linear` keep the cutoff between sample levels. The checker derives coverage independently from strip geometry and an ideal clamped texture.
- `edge` tests four filter positions between 510/1024 and 513/1024. Inside a narrow band around the cutoff, two implementations may choose different sides. The checker requires the colour, magnified sample and depth to agree with the decision. It also checks a byte-for-byte repeat.
- `manual` uses four explicit texel reads and interpolation at the same positions. A difference confined to `edge` suggests filter precision. It does not establish a driver fault.
- `invariant` disables colour writes in the depth prepass and uses `EQUAL` in the subsequent colour pass. Both pipelines mark the vertex position invariant. Colour and depth must match the single-pass linear draw.
- `mixed` marks the position invariant only in the prepass. Two extra processes try Mesa's `vs_position_always_invariant=true` and `false`. A driver may ignore the setting. The default check reports colour changes as controls and always checks prepass depth. Add `--require-invariance` to `run` or `check` to require matching colour for the default and forced-on cases on the first driver. The forced-off case remains a control.

Exit status zero means the required checks passed. Any other status indicates a failed check, a malformed capture or an execution error. The tolerances are specific to this scene. This check cannot establish Vulkan conformance.

## Run in an existing test VM

From a POSIX host with Python, OpenSSH and an already verified SSH host key, use a configured SSH destination. The guest also needs `tar` and a temporary directory that permits execution.

```sh
python3 in_vm.py test-guest
python3 in_vm.py test-guest --icd "$GUEST_GPU_ICD" --reference "$GUEST_LAVAPIPE_ICD"
```

Both manifest paths must be absolute paths in the guest. The wrapper sends only the four source files needed to run the check. It builds, compares and removes the temporary directory in the guest on normal exit. It prints a bounded text report and does not download files or manage VM power. The limit is 16 KiB and the timeout is 120 seconds. Use the guest-local commands to keep readbacks.

## Test the checker

```sh
python3 -B test_compare.py
```

The tests use synthetic pixels and local subprocesses. They need no Vulkan driver or SSH connection.
