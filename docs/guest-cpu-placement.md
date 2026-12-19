# Use the entire CPU on a Linux host

Open **Hardware → Processor and Memory**. **Use the entire CPU** is off by default. The regular profile, core count and pinning stay available as before.

With the VM powered off, turn the switch on to share all eligible CPU threads with Linux. Guesthouse keeps the saved count and pinning for when you turn it off. Linux can still schedule host applications on those same cores. A busy VM can slow the host. RAM remains editable. Only one extra choice appears while the switch is on.

| CPU mode | Where the vCPUs can run |
| --- | --- |
| Standard | Linux can schedule each vCPU on the full eligible set. |
| Automatic | Prefer the larger L3 group while the workload fits, then return to the full set. Without a distinct larger L3, use Standard placement. |

## What changes at startup

The [controller](../linux/app-core/src/cpu_placement.rs) counts online logical CPUs allowed by the host affinity mask, excluding threads reserved by other VM slots. Each eligible thread contributes one vCPU. Complete pairs on every available core give two threads per virtual core. A mixed or incomplete topology uses one virtual core per eligible thread. The guest gets no more cores than this PC has, a macOS guest at most 64 vCPUs, as XNU runs no more, and any guest at most 255, as past that QEMU needs x2APIC with interrupt remapping. A cap keeps pairs whole, and Hardware says when one applies. The macOS CPU model and clock stay unchanged.

## What changes while running

Switching CPU mode keeps the guest CPU count fixed. Automatic sums the vCPUs' time on a CPU and time waiting in the run queue for one over each one-second interval, so a guest kept waiting on the narrow set counts as busy. It narrows placement after eight intervals below 80% of the eligible larger-cache group's capacity. It narrows only to a group with at least half the full set's threads, and at least the guest's least cores, so while other VMs hold most of the group it keeps the full set. It restores the full set after two above 90% or on missing or stale samples. These thresholds estimate CPU demand, not cache misses.

The [worker](../linux/app-core/src/vcpu_control.rs) maps QEMU vCPU threads, verifies identity and affinity, and rolls back changes it still owns on a handled failure. It takes the full set from QEMU's own thread, which no worker moves, so after a worker that was killed the next one widens and rolls back to that set. It avoids helper threads and refuses competing manual moves. Forced worker termination and suspend recovery still need testing. Neither mode changes Linux scheduling policy.
