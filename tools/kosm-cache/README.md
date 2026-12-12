# Inspect Vulkan pipeline archives and Kosm traces

These standalone tools need Python 3.9 or newer with the standard library,
including SQLite and zlib. Run the examples from the repository root.
The default commands read local files. They need no running guest, GPU or
driver installation. Keep recordings, archives and generated reports out of
source control.

## Find missing pipelines

```sh
python3 -IB tools/kosm-cache/foz-coverage wanted.foz first.foz second.foz
python3 -IB tools/kosm-cache/foz-coverage wanted.foz first.foz second.foz \
    --details coverage.tsv --subset pipelines.foz
```

The first archive supplies the requested keys. Each key consists of an object
type and a hash. The JSON report counts missing keys, identifiers without a
payload and records with a payload, both by source and across all sources.
A payload count alone says nothing about whether a driver compiled it.

The optional TSV lists every requested key. The optional v6 archive contains
matched graphics, compute and ray tracing pipelines whose dependencies could
be resolved. It can include extra keys needed for layouts, immutable samplers,
shader modules, render passes, base pipelines and pipeline libraries. Records
are copied in dependency order. A temporary SQLite index is used for this
operation. Both output paths must be new files on a filesystem that supports
hard links.

The reader accepts Fossilize StreamArchive v5 and v6. A truncated request
list fails. A truncated source contributes only its complete records and
reports the offset of its unfinished tail. Export checks the selected
payloads, their optional checksums and the supported resource envelopes.
A later copy of a corrupt record can still supply the description. Inspect
`subset.blocked_roots` and `subset.issues` even on success. A partial set or
an empty set is a valid result. Validate SPIR-V separately. Each input is
limited to two million records. Extracted records
are limited to 64 MiB each, both stored and expanded.

## Check or warm a Mesa cache

```sh
python3 -IB tools/kosm-cache/warm.py pipelines.foz
```

The dry run checks a complete v6 archive, including record headers,
compression, checksums when present, duplicate keys and pipeline counts.
It prints JSON with a SHA-256 digest. It does not open a cache or run any
external command. A list of identifiers alone is insufficient for replay.

### Optional replay on Linux AArch64

Use only a trusted archive, driver manifest, driver and executables. Replaying
submits shaders to the driver. Use a fresh cache directory for experiments.
For an existing cache, stop every application that writes to it first.
The directory lock coordinates instances of this tool only. Mesa can evict
entries and an unsuccessful run can still leave cache changes.

Set `ICD`, `VULKANINFO` and `REPLAY` to the paths of a KosmicKrisp JSON
manifest, native vulkaninfo and native fossilize-replay. The manifest must
specify an absolute library_path. The cache root must already exist, be
owned by the unprivileged user running the command, and have no symlinks
or group or world write permission. Supply the parent of mesa_shader_cache_sf.

```sh
cache=$(mktemp -d)
python3 -IB tools/kosm-cache/warm.py pipelines.foz --apply \
    --cache-dir "$cache" --icd "$ICD" --vulkaninfo "$VULKANINFO" --replay "$REPLAY"
```

The replay uses a clean environment with one ICD and Mesa's single-file
cache. Use `--application NAME` to request a Mesa executable profile,
`--cache-size 2G` to set the cache limit, `--threads N` to select workers and
`--timeout SECONDS` to limit each replay. Defaults are three workers and
120 seconds. `--verbose` prints escaped diagnostics to standard error.

A probe in a temporary directory checks the GPU identity and cache UUID.
Verification requires all requested pipeline keys in a fresh Fossilize
receipt, matching pipeline counts and device IDs, and a replay with cache
hits, zero misses and stable archive files. At most two replays run. A
matching receipt in `.kosm-warm` can skip later replays. The shortcut relies
on local filesystem metadata for the cache files. Use `--force` to recheck.

The output parser expects the English Fossilize log and the version of
`--replayer-cache` that names a receipt `r.<uuid>.1.foz` with the low nibble
of each UUID byte first. The Mesa cache must have the single-file v6 layout
and emit hit and miss statistics. Other layouts or diagnostics may fail
verification. The command caps each program's output at 8 MiB. A verified
replay does not measure application startup or prove rendering correctness.

## Read a saved trace

```sh
python3 -IB tools/kosm-cache/diag.py report capture.trace
python3 -IB tools/kosm-cache/diag.py report capture.trace \
    --pid 42 --at-ms 1700000000000 --window-ms 550
```

This optional reader accepts one **unversioned** diagnostic format. It
does not enable tracing or control a running process. A compatible producer
is required to obtain the file. The tool does not assume that a released
driver or host produces this format.

Each record is an ASCII line with whitespace-separated fields. Times are
Unix milliseconds. The three accepted layouts are

```text
P time key kind status library1 library2 library3 descriptor
L time library options kind status
U time guest_pid context_serial key action width height depth cumulative_calls
```

Pipeline keys are 32 hexadecimal characters. A refused creation may use
`-` when no key is available. The pipeline kind is `render`, `mesh` or
`compute`. A successful creation uses `built`. Render and mesh descriptors
are normalized little-endian records of 104 and 108 bytes respectively,
encoded as hex, or `-` when absent. Other layouts need a different decoder.
The depth field uses the low three bits for the comparison, bit 3 for
writes and bit 4 for depth testing. The reader accepts up to 200,000 lines
of 1,024 bytes each. It warns about an incomplete final line and ignores it.

Process and time filters affect only use records. The default time window
extends 550 ms on each side. The report counts samples and leaves the
cumulative counters out of the totals. A sampled use records an encoding
attempt. The build summary applies to the whole trace.

## Compare dark pixels in saved images

```sh
python3 -IB tools/kosm-cache/diag.py roi before.png after.png \
    --region 20 40 100 80 --region 200 40 100 80 --threshold 24
```

A rectangle is `X Y WIDTH HEIGHT` in pixels from the top left. Choose
up to eight rectangles, for example a subject and an unchanged control
area. Each output line is JSON with counts in the same order. A pixel
counts when all three RGB channels are below the threshold. Alpha is
ignored. Use identically framed non-interlaced 8-bit RGB or RGBA PNGs.
Limits are 32 MiB per file, 8,192 pixels per side and 8,388,608 pixels in
total. The comparison works on encoded RGB values without color management.

## Offline tests

```sh
python3 -IB -W error -m unittest discover -s tools/kosm-cache -v
```

The tests use synthetic records, small generated PNGs and temporary caches.
They simulate the driver and replay receipts. The process tests on POSIX
use the local Python interpreter to exercise output and timeout limits.
