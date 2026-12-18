# Proposal for guest CPU placement on Linux hosts

A VM can already have access to every host thread. Show that in Overview before asking someone to change a setting. For example, a VM with 16 virtual CPUs on a host with 32 available threads can run 16 at once, and Linux can choose among all 32.

## What this draft implements

On Linux hosts, open **Hardware → Processor and Memory**. The [placement controller](../linux/app-core/src/cpu_placement.rs) and [vCPU worker](../linux/app-core/src/vcpu_control.rs) are native. Existing machines keep their settings.

1. With the machine off, choose **Cores** and optionally **Two Threads per Guest Core**. For example, eight complete sibling pairs can expose eight cores and sixteen threads. With sixteen pairs the guest can use thirty-two threads. An incomplete pair cannot back a two-thread guest core.
2. Select **Use the entire CPU** to share the eligible host threads, or **One per core** to avoid siblings. The latter requires guest SMT off and enough separate cores. The worker respects the initial affinity and excludes CPUs reserved by other slots.
3. Turn on **Prefer 3D V-Cache** to use the VM load rule below. This switch is independent of guest size. Hardware shows the verified placement while the worker is active. Turning off the preference returns to the selected normal placement.

The rest of this document describes the broader proposal. Overview, per-game detection and recovery after an unexpected worker exit remain open. The worker retains the initial thread set and stops if it can no longer verify ownership. It cannot restore settings after it is forcibly killed.

## Hardware

Keep the current settings on upgrade. Show the saved choice and the effective placement separately.

| Control | Choices | Effect |
| --- | --- | --- |
| Guest CPU size | Supported virtual cores and threads | Changes the topology on the next boot |
| Normal placement | Keep startup settings, Use the entire CPU, One thread per physical core | Chooses which host threads can run the existing vCPUs |
| Prefer 3D V-Cache | Off, Automatic, Selected games where supported | Temporarily narrows the chosen set while the workload fits |

Default to **Keep startup settings** and **Off**. Keep existing Core Pinning and explicit assignments in control. Explain how to release a fixed pin before enabling automatic placement. Leave host scheduling and all other VMs alone.

**Use the entire CPU** lets Linux share every eligible thread with the VM. If that is already the effective mask, show it and skip the write. The existing [move-vcpus request](plugins.md) uses `all` to restore startup placement, which can itself be pinned. Preserve that meaning.

## Work out what fits

1. Intersect online logical CPUs with the machine's effective CPU set, reservations and host restrictions. Group the remaining IDs by physical core using sibling lists. Count the actual permitted siblings. A core with one available thread contributes one, even if another core has two.
2. Offer only layouts that the launcher and guest support. For example, 12 complete dual-threaded cores allow examples of 6 cores with 12 threads and 12 with 24. Six single-threaded cores could instead offer 3 with 3 and 6 with 6. Respect machine minimums and validate partial sibling groups and hybrid cores individually.
3. Check the [selector](../linux/app-core/src/limits.rs) and launcher together. Keep the saved size if the allowed CPUs change. Report any mismatch and ask for a compatible layout before applying a new size.
4. Group CPUs by shared L3. Offer a preference only when a larger cache domain is identifiable and eligible. If Linux cannot identify one, keep the normal layout and explain why.

## While the VM runs

Use the [existing vCPU mapping](../linux/app-core/src/vcpu_move.rs) to identify the current machine's threads. A shared placement needs a verified per-vCPU mask. Avoid changing QEMU helpers or the viewer when the normal pin layout cannot fit. Intersect the preferred group with the selected normal set.

The automatic rule divides the change in summed vCPU runtime by elapsed time to estimate occupied threads. For a preferred group with H eligible threads, enter after eight consecutive one-second intervals below 0.80 × H and restore normal placement after two above 0.90 × H. These thresholds need testing across more workloads. A sibling thread and a full core can contribute different amounts of work. Recheck capacity when the host CPU set changes.

In Overview, show the effective core and thread counts and the reason for the last change. For example, **Game active · 8 cores** can become **High demand · 16 cores** while the guest still sees 16 virtual CPUs.

| Guest | Specific behavior |
| --- | --- |
| Windows | Offer Selected games only with a reliable foreground signal. Restore normal placement on loss of focus, missing data or sustained demand, including shader compilation. |
| Linux | Support automatic placement without an open viewer or an additional guest service. Verify the resulting topology inside the guest. |
| macOS | Preserve the [CPU model and clock](../linux/app-core/src/vm_args/macos.rs). Keep the current single-thread-per-core launch by default. Validate additional virtual threads separately. Use host L3 information for placement. |

## Recovery and verification

Snapshot each affected thread's identity and allowed CPUs. Verify every change. If a write fails, roll back the changes still owned by this controller and report incomplete recovery. Restore normal placement on stale measurements or disconnect. After resume, rediscover threads and wait for fresh samples. Never restore a mask onto a reused thread ID.

Check fixed pins, restricted CPU sets, equal cache sizes, mixed cores, two simultaneous VMs and restart during a transition. Verify the guest CPU count stays constant across live changes. An external trial would require per-vCPU readback, scoped updates and reliable restoration on disconnect.
