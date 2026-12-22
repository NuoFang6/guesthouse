/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <mach/mach.h>
#import <unistd.h>

#include "screen_shim.h"

void gh_screen_host_resources(GHHostResources *out) {
    @autoreleasepool {
        *out = (GHHostResources){
            .gpu_percent = -1,
            .memory_used = UINT64_MAX,
            .memory_total = NSProcessInfo.processInfo.physicalMemory,
        };
        mach_port_t host = mach_host_self();
        host_cpu_load_info_data_t cpu;
        mach_msg_type_number_t count = HOST_CPU_LOAD_INFO_COUNT;
        if (host_statistics(host, HOST_CPU_LOAD_INFO, (host_info_t)&cpu, &count) == KERN_SUCCESS) {
            out->cpu_busy = (uint64_t)cpu.cpu_ticks[CPU_STATE_USER] + cpu.cpu_ticks[CPU_STATE_SYSTEM]
                          + cpu.cpu_ticks[CPU_STATE_NICE];
            out->cpu_total = out->cpu_busy + cpu.cpu_ticks[CPU_STATE_IDLE];
        }
        vm_statistics64_data_t vm;
        count = HOST_VM_INFO64_COUNT;
        if (host_statistics64(host, HOST_VM_INFO64, (host_info64_t)&vm, &count) == KERN_SUCCESS) {
            uint64_t pages = vm.internal_page_count - MIN(vm.internal_page_count, vm.purgeable_count);
            out->memory_used = (pages + vm.wire_count + vm.compressor_page_count) * (uint64_t)getpagesize();
        }
        mach_port_deallocate(mach_task_self(), host);

        io_service_t gpu = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOAccelerator"));
        if (!gpu) return;
        id stats = CFBridgingRelease(IORegistryEntryCreateCFProperty(
            gpu, CFSTR("PerformanceStatistics"), kCFAllocatorDefault, 0));
        IOObjectRelease(gpu);
        if ([stats isKindOfClass:NSDictionary.class]) {
            id busy = stats[@"Device Utilization %"];
            if ([busy isKindOfClass:NSNumber.class]) out->gpu_percent = [busy doubleValue];
        }
    }
}
