# Proposal for per-VM scheduling on Linux hosts

A compile inside a VM can compete with the Linux desktop for CPU time. A host scheduling control would let the user try background mode for just that machine. Keep its virtual CPU count, allowed cores, cache preference and nice values unchanged.

## What this draft implements

On a Linux host, open **Hardware → Processor and Memory → Host Scheduling**. The [controller](../linux/app-core/src/cpu_scheduling.rs) supports all three choices below. It offers Automatic when Linux exposes CPU pressure. Hardware shows the verified policy and the reason for the current state while the [vCPU worker](../linux/app-core/src/vcpu_control.rs) runs. Existing machines stay on Default.

The worker uses the Linux host's `chrt` command and reads the policy back from each vCPU thread. It runs independently of the viewer. Selecting Default releases its changes. The initial thread set is fixed for the lifetime of the worker. Recovery after a forced worker exit and rediscovery across suspend are still open.

## Hardware

| Host scheduling | Requested behavior |
| --- | --- |
| Default | Preserve the policy the VM started with. |
| Background | Request SCHED_BATCH for eligible vCPU threads while this setting is active. |
| Automatic | Request background mode during sustained CPU pressure and release it when pressure subsides. |

Keep Default selected until repeatable tests show where Automatic helps. Show the requested mode and the effective policy separately. A machine set to Automatic can still show **Standard · Waiting for sustained CPU pressure**.

## Applying a change

1. Use the [host thread mapping](../linux/app-core/src/vcpu_pin.rs) for the current VM. Check thread identity and permissions before each update. Leave QEMU helper threads, the viewer and other machines alone.
2. Save the original policy and parameters per thread. Only change ordinary SCHED_OTHER threads. Leave real-time, deadline and externally managed threads alone. Explain unsupported or mixed states.
3. Read back each policy after applying it. On failure, roll back changes owned by this controller. Report any partial restoration. Reject competing requests for the same threads.
4. Release on disable, disconnect or VM replacement. Restore only if the same thread still has the policy this controller applied. After resume, rediscover the threads and collect new samples.

## Evaluating automatic mode

Automatic samples the Linux CPU pressure indicator `some avg10` once a second. After three consecutive readings at or above 8%, request background mode. After 15 below 2%, restore the prior policy. On missing or stale data, release the request. Pressure measures time waiting for CPU. The percentage does not scale with the number of physical cores or SMT threads.

Record each transition and its reason. Compare host wake-up delays and guest throughput in the same interval. Include tail latency, frame times and runs in which the policy never changed. Keep affinity, guest size and cache preference constant within each comparison.

Verify the default path, pressure spikes, unsupported hosts, dropped connections, partial failures, thread ID reuse, external changes and two concurrent VMs. A trial plugin would need a host-owned request scoped to the current VM, policy readback and automatic release.
