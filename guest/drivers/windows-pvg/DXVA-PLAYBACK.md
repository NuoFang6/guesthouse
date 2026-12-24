# Edge playback in the Windows ARM64 guest

The first set of runs compared the display timer before and after the change. For the newer packages see [vertical blank intervals](../../../tests/windows-pvg/vblank.md) and [the GPU copy measurements](#nv12-gpu-copy-packed-data-and-software).

One run per desktop, clip, mode and driver on 23 December 2026, Edge 159.0.4402.78 with its sandbox enabled, Windows 11 26H2, eight virtual CPUs, MacBook Pro M6. Both desktop modes reported 60 Hz. The test-signed clone packages were 0.4.5.4 before and 0.4.5.6 after the virtual blank timer change. They used the same user-mode DLLs, helper and decoder settings. The instrumented 0.4.5.5 build was used only for the separate timing breakdown.

Drops are **first second + following 23 seconds** of wall time. Media time shows how far playback had advanced at the last sample. A short media time means playback stalled. rAF is the mean number of animation callbacks per second after the first second. HW denotes `D3D11VideoDecoder` with `hardware yes` on the Mac. SW used `--disable-accelerated-video-decode` and reported `VpxVideoDecoder` or `Dav1dVideoDecoder`.

The CPU columns are for the **before** runs, in percent of one logical CPU. Edge includes the GPU process, also shown in parentheses. The Mac columns are `guesthouse-vmm`, `guesthouse-pvg-host` and `guesthouse-vdec`. Guest samples use process time deltas over about 24.2 seconds. Mac process time is sampled every half second, omitting the first second of the control request and the final partial interval. Both are averages across the observation window including any stalls, so a stalled player can have a lower average CPU cost.

| Desktop | Clip | Decode | Drops before | Drops after | rAF before / after | Media s before / after | Edge (GPU) | VMM / PVG / vdec |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1080p | Animation | — | — | — | 58.22 / 59.99 | — | 19.1 (9.0) | 50.4 / 5.4 / 0.0 |
| 1080p | VP9 720p | HW | 4 + 43 | 3 + 2 | 58.41 / 59.98 | 23.94 / 23.86 | 16.3 (11.2) | 59.1 / 4.5 / 1.9 |
| 1080p | VP9 720p | SW | 4 + 41 | 3 + 0 | 58.7 / 59.99 | 23.99 / 23.99 | 45.6 (10.6) | 85.5 / 6.7 / 0.0 |
| 1080p | VP9 1080p | HW | 5 + 33 | 3 + 2 | 58.79 / 60.02 | 23.91 / 23.88 | 26.6 (19.1) | 59.2 / 5.1 / 4.8 |
| 1080p | VP9 1080p | SW | 4 + 46 | 4 + 1 | 58.6 / 60.0 | 23.98 / 23.99 | 48.9 (10.3) | 91.3 / 5.4 / 0.0 |
| 1080p | AV1 4K | HW | 5 + 70 | 5 + 44 | 59.27 / 60.01 | 22.69 / 22.72 | 52.6 (48.0) | 85.6 / 2.8 / 6.6 |
| 1080p | AV1 4K | SW | 12 + 49 | 5 + 1 | 58.33 / 60.03 | 23.86 / 23.90 | 141.3 (16.0) | 184.5 / 5.6 / 0.0 |
| 5K | Animation | — | — | — | 58.91 / 60.01 | — | 37.3 (17.2) | 75.0 / 7.4 / 0.0 |
| 5K | VP9 720p | HW | 7 + 21 | 8 + 2 | 59.87 / 59.96 | 23.93 / 23.88 | 19.9 (13.3) | 62.3 / 5.5 / 2.7 |
| 5K | VP9 720p | SW | 5 + 21 | 5 + 3 | 61.13 / 59.92 | 23.99 / 23.99 | 41.8 (11.3) | 78.2 / 7.0 / 0.0 |
| 5K | VP9 1080p | HW | 6 + 49 | 7 + 2 | 59.05 / 59.96 | 23.95 / 23.88 | 23.9 (18.0) | 68.5 / 5.5 / 4.5 |
| 5K | VP9 1080p | SW | 8 + 22 | 7 + 4 | 60.57 / 59.85 | 23.98 / 23.99 | 47.7 (10.9) | 101.5 / 6.0 / 0.0 |
| 5K | AV1 4K | HW | 8 + 53 | 8 + 61 | 59.13 / 59.92 | 13.20 / 22.42 | 32.8 (29.1) | 71.8 / 2.5 / 4.3 |
| 5K | AV1 4K | SW | 7 + 46 | 6 + 3 | 59.52 / 59.91 | 23.88 / 23.87 | 100.4 (9.6) | 204.9 / 5.6 / 0.0 |

At both resolutions the moving bar reached 60 callbacks per second within 0.02 Hz after the change. Every hardware VP9 run then dropped **two** pictures after the first second, down from 21–49. Starting a clip still cost several pictures. The 1080p desktop's AV1 hardware run went from 70 to 44 drops after the first second but still lost about a second to buffering. Software AV1 there reached the end with only one drop after the first second.

On 5K, compare media time before comparing AV1 drop counts. The first hardware run stalled at 13.20 s, even though the page stayed visible and animated. In seconds 2–24 it dropped 53 of the 752 frames counted. With the new timer it reached 22.42 s and dropped 61 of 1,302. During those 23 seconds it still spent 1.35 s waiting. Stalls also appeared on the 1080p desktop in separate automatic-start and diagnostic runs. These are individual observations, with substantial variability in when the player runs out of buffered frames.

## Where the time went

The short clips in [DXVA.md](DXVA.md) start with Edge. In a separate fresh-profile test with automatic playback and media logging, the first VP9 hardware frame callback came after 921 ms, with 7 animation callbacks in the first second and 10 reported drops in the second. Software VP9 reached its first callback at 116 ms. The two runs still dropped 60 and 53 pictures, respectively, in seconds 2–24. The short tests establish decoder selection. A single such run cannot distinguish launch delay from sustained loss.

**Presentation.** [The driver](ruxnwddm/umd_present.c) advertises one RGB primary and no video overlay. The desktop uses composited flips. Across the 25 runs with display counters, `wddmtool pvg` recorded 34,448 desktop flips shown, zero failures and zero display blits. The only two superseded flips occurred in the initial software AV1 run at 1080p. Of the timed shows, 34,419 took under 2 ms and all took under 16 ms. Timing ends at the helper's acknowledgement, before physical scanout. Callbacks lagged even without video. Some video runs exceeded the requested rate. [The show acknowledgement](ruxnwddm/pvg_kosm_display.c) follows work initiated by Windows. The old [virtual blank timer](ruxnwddm/flip.c) corrected its next deadline towards that acknowledgement by up to 1/32 period **on every tick**. Adding that much each time gives 58.18 Hz at a requested 60 Hz. The changed timer advances from its previous deadline and keeps the existing late, idle and refresh-change handling.

**Decode and transfers.** A separate diagnostic package timed successful decoder submissions on the original clock. It recorded the calling process and thread and used performance counters in the [miniport](ruxnwddm/vdec_mux.h) and [UMD](ruxnwddm/umd_decoder.c). In each run the submission thread was the earliest thread by start time in Edge's GPU process, consistent with the GPU main thread. Values below are milliseconds. These runs include tracing overhead.

| Clip and desktop | Calls | To frame header | Read NV12 | Other PUT | GET and copy | Upload | Total mean / p95 | Over 16.67 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| VP9 720p on 1080p | 1,548 | 1.12 | 0.23 | 0.04 | 0.30 | 0.06 | 1.76 / 3.58 | 1 |
| AV1 4K on 1080p | 941 | 2.67 | 6.79 | 0.13 | 1.74 | 0.39 | 11.72 / 17.95 | 64 |
| AV1 4K on 5K | 429 | 2.71 | 5.97 | 0.09 | 1.48 | 0.53 | 10.78 / 12.88 | 5 |

A coded frame can be hidden or shown again. Submission counts need not equal displayed pictures. Time to the header includes sending compressed input, host processing and waiting for the reply. It does not isolate VideoToolbox. [The video gate](ruxnwddm/vdec.c) serializes this exchange through the packed reply. The rest of PUT includes any gate acquisition delay and allocation. This delay was small with one active decoder. Each 3840 × 2160 NV12 frame carries 12,441,600 bytes, or about 746 MB per second at 60 fps. Returning one picture to user mode takes 203 GET escapes of at most 60 KiB. Only the [upload](ruxnwddm/umd_resource_inner.c) takes the inner D3D context lock.

For AV1, successive calls on that thread started 18.41 and 18.42 ms apart on average while frames arrived. The gaps **outside** the timed decoder work averaged 6.69 and 7.65 ms. Both instrumented AV1 runs reported `DECODER_UNDERFLOW` and had no further completed submissions in the observation window. The host frame counts exactly matched the completed calls. The traces show too little throughput and an empty player queue. They do not establish which work occupied every gap or why playback failed to recover after the last underflow. The CPU transfer dominates the measured submission cost. The GPU upload alone accounts for a small fraction.

### AV1 and the D3D11 frame cap

The display timer and the [D3D11 frame cap](ruxnwddm/umd_framecap.c) operate independently. The [present path](ruxnwddm/umd_present.c) can sleep after an immediate present, which can take time away from decoder work on the same thread. A control on the new timer set `RUXNUMD_FRAME_CAP=0` only in the environment of the launched Edge process. AV1 reached 23.79 s with 13 drops after the first second on the 1080p desktop, and 23.72 s with 12 on 5K. This also exercised the playback page linked below.

For a matched comparison we then used that same page with both explicit settings in one boot, a fresh profile each time, display rate first at 1080p and off first at 5K. The settings apply only to immediate presents. This test did not trace individual sleeps.

| Desktop | RUXNUMD_FRAME_CAP | Drops | Media s | Waiting ms after 1 s | Edge (GPU) | VMM / PVG / vdec |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1080p | 1 | 6 + 31 | 23.14 | 553 | 50.8 (45.4) | 101.0 / 3.2 / 6.7 |
| 1080p | 0 | 4 + 169 | 18.80 | 4931 | 50.4 (44.6) | 106.1 / 2.7 / 5.3 |
| 5K | 1 | 8 + 6 | 1.34 | 22368 | 6.5 (4.5) | 119.3 / 0.4 / 0.2 |
| 5K | 0 | 11 + 64 | 23.08 | 501 | 54.2 (50.1) | 102.3 / 3.9 / 8.1 |

Turning the cap off did not reliably prevent underflow. At 1080p the two uncapped runs differed by 156 drops after the first second, and the second one stalled. With the order reversed on 5K the capped run stalled at 1.34 s. It showed only six further drops because playback stopped, while animation callbacks continued at 59.99 Hz. These observations give no basis for a global cap change. The timer fix leaves application frame caps unchanged.

The separate [D3D11 reference checks](../../../tests/windows-pvg/d3d11vdec-check.ps1) passed again on the changed timer, including VP9, AV1, H.264, HEVC, simultaneous decoders and restart after process exit during submission. With readback excluded, single-process VP9 720p took 1.090 and 1.074 ms per submitted frame on the two submission paths. AV1 4K took 9.828 and 9.790 ms. These timings omit the gaps between decoder calls in Edge.

## NV12 GPU copy, packed data and software

These later runs used the same Edge version, desktop refresh rate, sandbox, 24-second files and Mac. Package 0.4.5.12 used the precise interrupt clock and the [kernel import](#windows-iosurface-import-design) with the original `winemetal.dll`. The graphics and video helpers stayed the same throughout. Edge used its default frame cap. We started a fresh profile in a 1200 × 820 window for each playback and rotated the order for AV1. Display counters reported no flip failures during these 30 runs. The 1080p desktop was 1920 × 1080 at 150% scaling and 5K was 5120 × 2880 at 450%.

* **GPU** used `D3D11VideoDecoder` and the Mac helper reported hardware decode with IOSurfaces. This avoids sending NV12 through the stream. There are still two GPU copies. A per-picture fallback is possible, and we did not log every transfer during timing.
* **Bytes** used the same D3D11 decoder with `RUXNUMD_DXVA_BYTES=1`. The helper reported raw NV12. A full AV1 run sent 17,915,904,000 bytes for 1,440 pictures.
* **SW** used `Dav1dVideoDecoder` for AV1 and `VpxVideoDecoder` for VP9. There was no video helper session.

Drops give the first second plus the remaining 23 seconds, followed by total video frames including drops. **Media s** is the playback position at the last sample. **Wait ms** counts time from waiting to playing within seconds 2–24, including an unfinished wait. **ms / shown** divides wall time by total frames minus drops, so it includes stalls. **Edge ms** is the mean `processingDuration` in video frame callbacks. It includes queuing and can exceed the frame interval when several frames are in flight. The [D3D11 timings](DXVA.md#gpu-copy-and-compatibility) measure individual submissions separately.

The CPU columns are percentages of one logical CPU. Edge includes its GPU process, also shown separately, followed by Desktop Window Manager. The Mac processes are `guesthouse-vmm`, `guesthouse-pvg-host` and `guesthouse-vdec`. We divided process CPU time by elapsed time, using about 24.2 seconds on Windows and about 23 seconds on the Mac after skipping startup. The sampling intervals differ slightly. A stalled run can show low CPU usage.

| Desktop | Clip | Path | Run | Drops 1s + rest / total | Media s | Wait ms | ms / shown | Edge ms | Edge / GPU / DWM | VMM / PVG / vdec |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 1080p | VP9 720p | GPU | 1 | 4 + 2 / 1440 | 23.89 | 50 | 16.75 | 37.7 | 11.4 / 5.8 / 3.5 | 103.8 / 6.5 / 1.2 |
| 1080p | VP9 720p | Bytes | 1 | 3 + 2 / 1440 | 23.95 | 40 | 16.72 | 27.7 | 10.1 / 6.6 / 3.2 | 118.1 / 3.4 / 1.1 |
| 1080p | VP9 720p | SW | 1 | 3 + 1 / 1440 | 23.99 | 0 | 16.72 | 0.7 | 12.8 / 5.8 / 4.4 | 130.4 / 3.4 / 0.0 |
| 1080p | VP9 1080p | GPU | 1 | 4 + 3 / 1440 | 23.95 | 42 | 16.76 | 29.4 | 20.3 / 11.0 / 7.1 | 67.4 / 9.7 / 1.8 |
| 1080p | VP9 1080p | Bytes | 1 | 8 + 1 / 1439 | 23.84 | 39 | 16.79 | 30.5 | 33.7 / 23.2 / 7.1 | 81.1 / 6.3 / 4.4 |
| 1080p | VP9 1080p | SW | 1 | 2 + 1 / 1440 | 23.99 | 0 | 16.71 | 2.8 | 47.5 / 9.4 / 6.9 | 100.4 / 5.7 / 0.0 |
| 1080p | AV1 4K | GPU | 1 | 8 + 11 / 1389 | 23.00 | 697 | 17.52 | 65.8 | 25.5 / 13.9 / 6.8 | 67.6 / 9.9 / 2.3 |
| 1080p | AV1 4K | GPU | 2 | 4 + 5 / 1417 | 23.51 | 310 | 17.05 | 63.1 | 17.8 / 10.4 / 4.4 | 47.3 / 8.9 / 1.8 |
| 1080p | AV1 4K | GPU | 3 | 4 + 9 / 1409 | 23.34 | 425 | 17.19 | 64.7 | 18.8 / 11.6 / 5.0 | 50.9 / 7.6 / 1.5 |
| 1080p | AV1 4K | Bytes | 1 | 6 + 27 / 1380 | 22.93 | 814 | 17.82 | 68.6 | 51.0 / 47.3 / 1.7 | 107.9 / 3.2 / 5.1 |
| 1080p | AV1 4K | Bytes | 2 | 5 + 24 / 897 | 14.80 | 8862 | 27.66 | 69.5 | 36.9 / 34.6 / 1.0 | 74.4 / 2.0 / 3.2 |
| 1080p | AV1 4K | Bytes | 3 | 7 + 33 / 1346 | 22.34 | 1430 | 18.38 | 69.6 | 47.1 / 43.9 / 1.3 | 79.9 / 2.8 / 5.1 |
| 1080p | AV1 4K | SW | 1 | 2 + 1 / 1440 | 23.91 | 0 | 16.70 | 46.2 | 96.3 / 8.5 / 2.6 | 133.9 / 4.6 / 0.0 |
| 1080p | AV1 4K | SW | 2 | 4 + 5 / 1440 | 23.90 | 0 | 16.77 | 47.2 | 123.3 / 12.4 / 4.6 | 169.8 / 5.2 / 0.0 |
| 1080p | AV1 4K | SW | 3 | 3 + 1 / 1439 | 23.91 | 0 | 16.73 | 46.1 | 90.8 / 7.6 / 4.0 | 113.4 / 4.7 / 0.0 |
| 5K | VP9 720p | GPU | 1 | 5 + 3 / 1440 | 23.91 | 49 | 16.76 | 31.2 | 5.9 / 3.7 / 5.0 | 134.5 / 5.5 / 0.8 |
| 5K | VP9 720p | Bytes | 1 | 7 + 2 / 1440 | 23.90 | 44 | 16.77 | 32.7 | 8.8 / 6.6 / 5.6 | 130.4 / 5.7 / 1.4 |
| 5K | VP9 720p | SW | 1 | 4 + 3 / 1440 | 23.98 | 0 | 16.75 | 0.9 | 20.6 / 7.1 / 7.3 | 121.9 / 5.1 / 0.0 |
| 5K | VP9 1080p | GPU | 1 | 11 + 5 / 1440 | 23.89 | 15 | 16.85 | 30.1 | 22.2 / 12.3 / 15.7 | 67.2 / 9.9 / 1.8 |
| 5K | VP9 1080p | Bytes | 1 | 5 + 1 / 1440 | 23.93 | 58 | 16.74 | 27.8 | 10.4 / 7.4 / 4.4 | 105.2 / 3.3 / 1.3 |
| 5K | VP9 1080p | SW | 1 | 6 + 48 / 1440 | 23.98 | 0 | 17.32 | 2.4 | 46.1 / 10.5 / 9.2 | 106.2 / 5.5 / 0.0 |
| 5K | AV1 4K | GPU | 1 | 7 + 6 / 1434 | 23.77 | 48 | 16.89 | 62.3 | 19.9 / 11.2 / 11.0 | 56.0 / 9.0 / 1.9 |
| 5K | AV1 4K | GPU | 2 | 9 + 14 / 1416 | 23.48 | 266 | 17.23 | 65.0 | 12.6 / 7.9 / 7.9 | 48.5 / 8.9 / 1.6 |
| 5K | AV1 4K | GPU | 3 | 6 + 13 / 1405 | 23.28 | 511 | 17.32 | 66.4 | 23.4 / 11.6 / 12.8 | 79.0 / 9.8 / 1.9 |
| 5K | AV1 4K | Bytes | 1 | 11 + 52 / 1325 | 22.01 | 1663 | 19.03 | 71.1 | 56.9 / 50.2 / 6.5 | 116.5 / 4.9 / 6.1 |
| 5K | AV1 4K | Bytes | 2 | 8 + 33 / 1376 | 22.80 | 960 | 17.98 | 68.7 | 50.1 / 46.8 / 5.2 | 96.8 / 3.9 / 6.0 |
| 5K | AV1 4K | Bytes | 3 | 4 + 35 / 1353 | 22.42 | 1103 | 18.27 | 65.7 | 57.3 / 51.7 / 4.4 | 120.0 / 4.7 / 6.3 |
| 5K | AV1 4K | SW | 1 | 9 + 7 / 1439 | 23.87 | 20 | 16.88 | 46.2 | 113.7 / 11.3 / 7.5 | 154.2 / 6.0 / 0.0 |
| 5K | AV1 4K | SW | 2 | 12 + 2 / 1439 | 23.88 | 0 | 16.84 | 46.8 | 100.2 / 11.2 / 7.3 | 141.7 / 6.5 / 0.0 |
| 5K | AV1 4K | SW | 3 | 8 + 1 / 1439 | 23.89 | 0 | 16.78 | 46.4 | 163.7 / 18.4 / 12.3 | 170.0 / 6.8 / 0.0 |

**AV1 4K60.** On the 1080p desktop, switching from bytes to GPU copy reduced the median of three runs from 27 to 9 drops after the first second and from 18.38 to 17.19 ms per shown picture. On 5K it went from 35 to 13 drops and from 18.27 to 17.23 ms. Median Edge CPU usage fell from 47.1% to 18.8% and from 56.9% to 19.9%, respectively. Median VMM usage fell from 79.9% to 50.9% and from 116.5% to 56.0%. The graphics host used more CPU with GPU copy. The video helper used less.

All six GPU runs recovered after their waits. Their media positions at 24 seconds ranged from 23.00 to 23.77 seconds. Software playback had fewer drops and reached 23.87 to 23.91 seconds, at median Edge CPU costs of 96.3% on 1080p and 113.7% on 5K. The second 1080p run with bytes stopped advancing at 14.80 seconds. It had 897 total frames after 24 seconds. The medians above include that run. Its 24 further drops are misleading in isolation because the player waited for the final 8.19 seconds.

**VP9.** At 720p all paths lost one to three frames after the first second. The D3D11 submission test was faster with bytes at that size. At 1080p the GPU runs lost three and five frames after the first second on the two desktops. For the 1080p clip on 5K, bytes lost one frame after startup and software lost 48. These are single playback samples. The AV1 results do not imply that small pictures benefit as much.

### What stopped after AV1 underflow

A low drop count can hide an empty playback queue. In the 1080p byte run that did not resume, Edge reported `DECODER_UNDERFLOW` after 15.807 s of wall time. During seconds 17–24 the page continued to receive about 60 animation callbacks per second but received no video callbacks. The helper stopped at 901 coded pictures. AV1 picture counts include hidden references and can differ from presentation counts.

We traced a separate stress run on the 1080p desktop. The same file played at 1.7× for the first four seconds and at normal speed afterwards. Edge paused for buffering nine times. At the ninth pause playback stopped at 2.780 s of media time. The renderer released 170 of 177 decoded frames. It retained seven, with presentation timestamps from 2.833 to 2.933 s. Four of 181 decode requests remained pending. There were no more decoder outputs or releases from 2.56 s until a seek at 12 s. A diagnostic build of the graphics helper logged a 3840 × 2160 luma texture with 14 array slices. It logged no texture data.

We then traced GPU copy separately, starting at 2.5× for four seconds. The fourth and fifth pauses both ended when Edge held eight decoded frames. At the sixth pause it could reach only seven. The media position stayed at 1.566 s even after returning to normal speed. The page still updated at 60 Hz. The trace showed 105 outputs, 98 releases and four outstanding decoder requests. We matched the seven release tokens to media timestamps 1.633–1.733 s. All 108 Metal imports up to this point completed successfully. The next import came **10.919 seconds later**, after seeking to 12 s. Edge released all seven frames and resumed 43 ms after the seek. Playback advanced another 3.175 s over the next 3.2 s.

To check the count we took the destination array slice from each luma upload in order, and the AV1 reference map from the [DXVA index](../../../tests/windows-pvg/av1-index.py) before coded picture 109. We numbered coded pictures from 1, applied show-existing records without adding a picture and matched the seven presentation timestamps to the visible pictures at 60 fps.

| Owner before the seek | Coded pictures | Array slices, sorted |
| --- | --- | --- |
| AV1 references | 1, 66, 82, 83, 98, 99, 107, 108 | 0, 4, 5, 7, 9, 11, 12, 13 |
| Unreleased output | 99, 100, 101, 103, 104, 105, 106 | 1, 2, 3, 5, 6, 8, 10 |

Picture 99 in slice 5 was both a reference and an output. Together they occupied all 14 slices. Edge stopped submitting new pictures while the GPU had no outstanding import. These two induced stalls used tracing and faster playback, so they are excluded from the timing table. The timing runs had no per-frame trace and do not by themselves establish the same cause for every pause.

This fits the following mechanism in public Chromium sources. After an underflow the [renderer](https://raw.githubusercontent.com/chromium/chromium/main/media/renderers/video_renderer_impl.cc) increases its restart threshold, normally from [four](https://raw.githubusercontent.com/chromium/chromium/main/media/base/limits.h) up to twice the [initial queue size](https://raw.githubusercontent.com/chromium/chromium/main/media/renderers/video_renderer_impl.h). Without film grain the [AV1 decoder](https://raw.githubusercontent.com/chromium/chromium/main/media/gpu/av1_decoder.cc) budgets eight reference slots and five pictures in flight. The [D3D11 decoder in Chromium 138](https://chromium.googlesource.com/chromium/src/+/refs/tags/138.0.7181.1/media/gpu/windows/d3d11_video_decoder.cc) adds a spare. Its `CanReadWithoutStalling` checks client use. `GetPicture` also checks decoder references. A picture held only as a reference can therefore look available to the first check. All 14 slots can be busy while the renderer waits for its next picture and the decoder waits for a slot. The driver cannot safely reuse a picture still held by the client or the decoder. The buffer ownership and pause are measurable. The exact branch taken in Edge 159 is an inference from Chromium source.

## Reproduce the playback test

Use the [DXVA test package and source files](DXVA.md) and a fresh Edge profile per run. These commands produce 24-second local clips, with 1,440 frames at 60 fps, from the two short WebM samples. They concatenate the compressed frames before playback to avoid seeks in the browser. The 1080p case is the 720p source scaled and encoded again, so it tests the larger picture size on the same content.

```sh
ffmpeg -v error -stream_loop 11 -i vp9.webm -map 0:v:0 -c copy vp720.webm
ffmpeg -v error -stream_loop 3 -i av1.webm -map 0:v:0 -c copy av4k.webm
ffmpeg -v error -threads 1 -i vp9.webm -filter_threads 1 -vf scale=1920:1080 -an \
    -c:v libvpx-vp9 -threads 3 -row-mt 1 -tile-columns 1 -deadline realtime \
    -cpu-used 6 -lag-in-frames 0 -b:v 7M -g 60 vp1080-short.webm
ffmpeg -v error -stream_loop 11 -i vp1080-short.webm -map 0:v:0 -c copy vp1080.webm
```

Put [dxva-playback.html](../../../tests/windows-pvg/dxva-playback.html) next to those three files. Open it with `#raf` for the moving bar, or `#vp720`, `#vp1080` or `#av4k` for a video. Click Start after the browser has settled. The page prints per-second differences of cumulative counters and all playback state changes after 24 seconds. Use a new page for each run. Keep the tab visible and check the selected decoder in the DevTools Media panel. The page also exposes `begin()` and `finish()` for automation.

```powershell
$edge = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
$profile = Join-Path $env:TEMP ([guid]::NewGuid())
$page = ([uri](Resolve-Path .\dxva-playback.html).Path).AbsoluteUri + '#vp720'
$opts = @("--user-data-dir=$profile", '--no-first-run', '--no-default-browser-check',
          '--disable-sync', '--disable-background-networking', '--disable-component-update',
          '--window-size=1200,820', '--window-position=20,20', '--new-window')
# To test AV1, change the page fragment to #av4k.
# For packed NV12 only, uncomment the following line in a fresh shell.
# $env:RUXNUMD_DXVA_BYTES = "1"
# For software decode only, uncomment the following line.
# $opts += '--disable-accelerated-video-decode'
& $edge @opts $page
```

The measured runs used loopback DevTools to start playback after launching Edge and to collect page counters and Media events. They used the same sampling scheme as this page, with the controls and printed report added afterwards. The video occupied 960 × 540 CSS pixels. Windows selected 150% scaling at 1080p and 450% at 5K, so the two desktops also differ in composition work. The animation uses the same area. `requestAnimationFrame` describes the browser's opportunity to draw. It cannot verify the pixels that reached the physical Mac display. The drop counter comes from `getVideoPlaybackQuality()`. A player with an empty buffer can stop advancing without adding any drops.

Each row of the playback page's CSV includes the sum of per-frame processing times for that second, rounded to milliseconds. Divide the sum of this column by the number of video callbacks for the mean. It also reports how many callbacks exceeded 16.67 ms of processing, the count of animation gaps over 25 ms and the longest gap. Media time and the list of waiting and playing events help distinguish a stalled player from a smooth one.

## Windows IOSurface import design

The receiving D3D11 texture and its views stay in place. VideoToolbox chooses the source IOSurface on each decode. The goal is to carry no picture bytes over the decoder port or through a CPU upload. There are two GPU copies.

**Who submits.** The UMD asks for a copy through its existing device escape. Only the miniport issues `KOSM_OP_VDEC_IMPORT`, on the kernel ring. It keeps the Mac surface handle private throughout. The installed winemetal already backs DXMT staging textures with mapped GPU buffers [in its buffer allocator](dxmt-win/wm_kosm_res.c). Its shared display surface API does not support RG8 or texture arrays. No winemetal export or DLL change is required.

**Negotiation and isolation.** Require `KOSM_FEATURE_VDEC_IOSURFACE` and a successful probe of the kernel-ring import before asking the helper for `VDEC_OPEN_IOSURFACE`. The probe makes the graphics host reserve the decoder table for kernel imports for this VM. It must block ordinary context imports, surface-backed regions and scanout access to decoder slots before acknowledging, including for previously opened contexts. A guessed slot is otherwise enough to read a different client's picture. The acknowledgement lives in kernel-only memory between the surface table and the ring. An older host can advertise IOSurfaces for Linux without this protection. Lack of acknowledgement or `VDEC_FEAT_IOSURFACE` selects packed NV12. Linux sends no probe and retains its current interface. This needs a matching Mac Kosmodrom host library built with the Guesthouse extension. GPU2 between Windows components and DVX2 on the kernel ring require the staging lifetime check below. An older component selects bytes.

**One picture.** The UMD maps a pair of writable staging textures, R8 and RG8. It identifies the mappings and row pitches to the miniport. Those addresses are lookup keys only. Resolve the entire destination against live GPU regions of the calling process, excluding command storage, and send context and region IDs, serials, offsets and pitches. Validate layout and bounds again on the Mac. Both ends limit destination pitch to 16,384 bytes for compatibility with the earlier Apple GPUs. Consume the helper's surface metadata and terminal reply under the existing session checks. Match the retained slot and per-picture stamp atomically before encoding a Metal blit. A stale ID cannot authorize a different generation. The graphics host pins the IOSurface independently of its slot, holds both destination regions, and reports completion only after both planes finish. Then the miniport sends `FREE_SURFACE`. The UMD unmaps and queues both copies into the chosen array slice on the same inner D3D context as subsequent reads. Mapping again orders reuse after earlier GPU reads. Keep device locks out of the wait.

**Late writes.** Winemetal can return a staging suballocation to a shared slab while Metal still holds the whole region. A failed PUT after a successful TARGET therefore removes the pair from the decoder and keeps both resources on a process-wide list. The next mapping attempt or decoder destruction asks the miniport for `VIDEO_IDLE`. The kernel ring orders this probe after earlier imports. The graphics host counts pending writes even after a context has been detached. Only the pairs that were on the list before a successful probe may be released. A busy probe leaves the list intact and blocks new staging mappings in that process. If there is no later check or the host never answers, those resources remain held until process exit.

**Failures.** Bound the wait and allow one outstanding picture per session. A refusal before submission can use `READ_SURFACE` on the same retained picture and then free it. Never replay a compressed unit. With 16 sessions and a single synchronous stream a healthy client cannot fill the 32-slot table. Backpressure fails the affected decoder. A killed process loses its sessions at device destruction. An unknown ID, timeout or lost stream invalidates the connection. Stop and power down close it. A new owner resets the stream. No uncertain copy is explicitly freed as complete. The Metal completion owns its source use count and destination pins through cancellation, session teardown or helper death. Start a replacement decoder at a key frame. If the graphics host reaches its context close deadline with an unfinished blit, it keeps that context and withholds the close acknowledgement. The pages stay pinned until the host exits. This trades memory for safety in a GPU hang. P010 is outside this path.

## After the staging and timeout changes

Package 0.4.5.14 tries four staging pairs and flushes once before it reads a picture back as bytes. Same Mac, clone, Edge version, clips and 1080p desktop as in the table above, three runs of AV1 on each path in rotating order and one of VP9. **Underflows** counts the player's `DECODER_UNDERFLOW` events. **Byte reads / decoded** comes from the Mac helper. The AppKit input replay ran on the Mac for about half a minute during part of the third pair of AV1 runs.

| Desktop | Clip | Path | Run | Drops 1s + rest / total | Media s | Wait ms | Underflows | Byte reads / decoded | ms / shown | Edge ms | Edge / GPU / DWM | VMM / PVG / vdec |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 1080p | VP9 1080p | GPU | 1 | 4 + 2 / 1440 | 23.94 | 49 | 1 | 0 / 1440 | 16.74 | 29.5 | 23.0 / 11.5 / 7.9 | 54.6 / 10.7 / 2.1 |
| 1080p | AV1 4K | GPU | 1 | 8 + 18 / 1377 | 22.81 | 887 | 5 | 0 / 1440 | 17.77 | 66.5 | 26.8 / 15.1 / 6.5 | 73.8 / 10.7 / 2.4 |
| 1080p | AV1 4K | GPU | 2 | 4 + 1 / 1434 | 23.78 | 0 | 0 | 0 / 1440 | 16.80 | 53.9 | 25.4 / 14.6 / 8.0 | 67.7 / 11.5 / 2.4 |
| 1080p | AV1 4K | GPU | 3 | 4 + 6 / 1429 | 23.67 | 164 | 3 | 0 / 1440 | 16.91 | 58.9 | 17.4 / 9.9 / 4.3 | 45.3 / 7.8 / 1.7 |
| 1080p | AV1 4K | SW | 1 | 4 + 1 / 1440 | 23.92 | 0 | 0 | — | 16.73 | 46.5 | 101.7 / 10.5 / 3.9 | 147.3 / 4.8 / 0.0 |
| 1080p | AV1 4K | SW | 2 | 8 + 1 / 1438 | 23.87 | 0 | 0 | — | 16.80 | 45.9 | 98.8 / 8.8 / 3.0 | 127.9 / 4.3 / 0.0 |
| 1080p | AV1 4K | SW | 3 | 4 + 1 / 1440 | 23.91 | 0 | 0 | — | 16.73 | 46.2 | 102.5 / 9.7 / 4.3 | 122.7 / 4.2 / 0.0 |

No picture went through the byte path. AV1 hardware runs still underflowed 5, 0 and 3 times, against 5 to 9 times in the runs before, and waited up to 887 ms. Software decoding did not underflow. The spread between runs is large, and the stall with all 14 slices taken was not provoked again here. VP9 played with two drops after the first second and a single wait of 49 ms.

## What held AV1 back

Edge decodes, composites and presents on one thread. A browser trace of package 0.4.5.14 showed 7.7 ms on average in each present, up to 54 ms. It was the Direct3D 11 [frame cap](ruxnwddm/umd_framecap.c). After one slow frame it held every later present to a row of turns that had moved back, so that one picture was decoded between two presents and an empty queue was never refilled. With the cap off the same present took 0.24 ms. A present may now go two periods early, and each swap chain has turns of its own. A program that draws as fast as it can still gets 60 frames a second.

The driver also decodes on a [thread of its own](ruxnwddm/video_queue.h). Handing over a picture takes about 0.01 ms instead of 4 ms.

| AV1 4K60 in Edge, 1080p desktop | Package | Drops after the first second | Waits | Errors |
| --- | --- | --- | ---: | ---: |
| 24 s, four runs | 0.4.5.15 | 1, 6, 1, 1 | 1 | 0 |
| 200 s, video alone | 0.4.5.16 | stopped at 168 s | 0 | 1 |
| 200 s, with an animation | 0.4.5.16 | 9 in all | 0 | 0 |
| 200 s, video alone | 0.4.5.17 | 8 in all | 0 | 0 |
| 200 s, with an animation | 0.4.5.17 | 4 in all | 0 | 0 |
| 1,500 s, with builds on the Mac | 0.4.5.17 | 20 in all of 90,012 | 0 | 0 |
| 24 s | 0.4.5.18 | 0 | 0 | 0 |

The one stop came before the decoder thread. The Mac had answered every picture, and the player gave up about five seconds later, the miniport's limit for one picture. It has not come back in 1,900 s of playback and 160,000 pictures without a browser, and its cause is not known. The miniport now asks the port again after 250 ms and logs it.
