# Vertical blank intervals on Windows 11 ARM64 at 2560 × 1520

23 December 2026, MacBook Pro M6, 8 virtual CPUs. The same test account changed modes on one desktop and ran the native [vblank.exe](vblank.c) in each. The program opens the display adapter, discards ten waits and measures five seconds' worth of D3DKMTWaitForVerticalBlankEvent calls with QueryPerformanceCounter. The program makes no timer resolution request. NtQueryTimerResolution returned 15.625 ms in all six samples. Each row is one run. The intervals include scheduling delays in the waiting thread.

| Requested Hz | Interrupt time | Samples | Observed Hz | Mean ms | Min / p05 / p50 / p95 / max ms |
| ---: | --- | ---: | ---: | ---: | --- |
| 60 | Tick | 300 | 59.985 | 16.671 | 12.162 / 15.117 / 16.629 / 18.245 / 21.271 |
| 60 | Precise | 300 | 59.799 | 16.723 | 13.535 / 14.984 / 16.706 / 18.044 / 34.729 |
| 120 | Tick | 600 | 119.978 | 8.335 | 0.451 / 6.984 / 8.328 / 9.589 / 14.129 |
| 120 | Precise | 600 | 119.609 | 8.361 | 1.988 / 6.973 / 8.301 / 9.622 / 22.984 |
| 240 | Tick | 1200 | 235.708 | 4.243 | 0.249 / 3.475 / 4.104 / 5.076 / 24.193 |
| 240 | Precise | 1200 | 235.091 | 4.254 | 0.060 / 3.423 / 4.158 / 5.052 / 34.528 |

The tick-based clock in 0.4.5.9 already delivered 119.978 Hz at 120 Hz. The simulated 160 and 320 Hz bursts did not appear in these runs. With KeQueryInterruptTimePrecise in the [scheduler](../../guest/drivers/windows-pvg/ruxnwddm/flip.c) (0.4.5.10), the central 90% of the gaps at 120 Hz ranged from 6.973 to 9.622 ms. Outliers remained, including one wait of 34.528 ms at 240 Hz. Neither build sustained 240 Hz in this test. The change makes the scheduler and scan line independent of coarse interrupt-time updates. These samples do not demonstrate a frame rate gain.

Build [vblank.c](vblank.c) using the command in its header. Set 2560 × 1520 under Settings, System, Display. Pick each refresh rate under Advanced display and run vblank.exe from that desktop with no video player or browser open.
