/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
/* Thin macOS vmnet.framework C shim for bridged networking in net-helper. */

#include <dispatch/dispatch.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/uio.h>
#include <unistd.h>
#include <vmnet/vmnet.h>
#include <xpc/xpc.h>

#define GH_VMNET_TIMEOUT_NS (5LL * NSEC_PER_SEC)
#define GH_VMNET_DEFAULT_MTU 1500u
#define GH_VMNET_DEFAULT_MAX_PKT 1514u

struct gh_vmnet_handle {
    interface_ref iface;
    dispatch_queue_t queue;
    uint32_t mtu;
    uint32_t max_pkt_size;
    int wake_wr_fd;
};

static void gh_vmnet_stop_and_release_iface(interface_ref iface, dispatch_queue_t queue) {
    if (!iface) {
        return;
    }
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    if (!sem) {
        return;
    }
    vmnet_return_t st = vmnet_stop_interface(iface, queue, ^(vmnet_return_t s) {
        (void)s;
        dispatch_semaphore_signal(sem);
    });
    if (st == VMNET_SUCCESS) {
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, GH_VMNET_TIMEOUT_NS));
    }
    dispatch_release(sem);
}

int gh_vmnet_open_bridged(
    const char *ifname,
    int wake_wr_fd,
    struct gh_vmnet_handle **out_handle,
    uint32_t *out_mtu,
    uint32_t *out_max_pkt_size,
    uint32_t *out_status
) {
    if (!ifname || ifname[0] == '\0' || wake_wr_fd < 0 || !out_handle || !out_mtu ||
        !out_max_pkt_size || !out_status) {
        if (out_status) {
            *out_status = VMNET_INVALID_ARGUMENT;
        }
        return -1;
    }

    *out_handle = NULL;
    *out_mtu = 0;
    *out_max_pkt_size = 0;
    *out_status = VMNET_FAILURE;

    xpc_object_t desc = xpc_dictionary_create(NULL, NULL, 0);
    if (!desc) {
        *out_status = VMNET_MEM_FAILURE;
        return -1;
    }
    /* Never set vmnet_mtu_key in desc for VMNET_BRIDGED_MODE; vmnet.h returns an error. */
    xpc_dictionary_set_uint64(desc, vmnet_operation_mode_key, VMNET_BRIDGED_MODE);
    xpc_dictionary_set_string(desc, vmnet_shared_interface_name_key, ifname);
    xpc_dictionary_set_bool(desc, vmnet_allocate_mac_address_key, false);

    dispatch_queue_t queue = dispatch_queue_create("com.guesthouse.vmnet-bridged", DISPATCH_QUEUE_SERIAL);
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    if (!queue || !sem) {
        if (sem) {
            dispatch_release(sem);
        }
        if (queue) {
            dispatch_release(queue);
        }
        xpc_release(desc);
        *out_status = VMNET_MEM_FAILURE;
        return -1;
    }

    __block vmnet_return_t start_status = VMNET_FAILURE;
    __block uint32_t mtu = 0;
    __block uint32_t max_pkt_size = 0;

    interface_ref iface = vmnet_start_interface(
        desc,
        queue,
        ^(vmnet_return_t status, xpc_object_t param) {
            start_status = status;
            if (status == VMNET_SUCCESS && param) {
                uint64_t m = xpc_dictionary_get_uint64(param, vmnet_mtu_key);
                uint64_t p = xpc_dictionary_get_uint64(param, vmnet_max_packet_size_key);
                mtu = (uint32_t)(m > UINT32_MAX ? UINT32_MAX : m);
                max_pkt_size = (uint32_t)(p > UINT32_MAX ? UINT32_MAX : p);
            }
            dispatch_semaphore_signal(sem);
        }
    );

    xpc_release(desc);

    long wait_rc = 0;
    if (iface) {
        wait_rc = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, GH_VMNET_TIMEOUT_NS));
    }
    dispatch_release(sem);

    if (!iface || wait_rc != 0 || start_status != VMNET_SUCCESS) {
        if (iface && wait_rc == 0) {
            gh_vmnet_stop_and_release_iface(iface, queue);
        }
        dispatch_release(queue);
        *out_status = (wait_rc != 0) ? VMNET_FAILURE : (uint32_t)start_status;
        return -1;
    }

    struct gh_vmnet_handle *h = calloc(1, sizeof(*h));
    if (!h) {
        gh_vmnet_stop_and_release_iface(iface, queue);
        dispatch_release(queue);
        *out_status = VMNET_MEM_FAILURE;
        return -1;
    }

    h->iface = iface;
    h->queue = queue;
    h->mtu = mtu != 0 ? mtu : GH_VMNET_DEFAULT_MTU;
    h->max_pkt_size = max_pkt_size != 0 ? max_pkt_size : GH_VMNET_DEFAULT_MAX_PKT;
    h->wake_wr_fd = wake_wr_fd;

    int wake_fd = h->wake_wr_fd;
    vmnet_return_t cb_status = vmnet_interface_set_event_callback(
        h->iface,
        VMNET_INTERFACE_PACKETS_AVAILABLE,
        h->queue,
        ^(interface_event_t mask, xpc_object_t ev) {
            (void)mask;
            (void)ev;
            uint8_t b = 1;
            ssize_t r = write(wake_fd, &b, 1);
            (void)r;
        }
    );
    if (cb_status != VMNET_SUCCESS) {
        gh_vmnet_stop_and_release_iface(h->iface, h->queue);
        dispatch_release(h->queue);
        free(h);
        *out_status = (uint32_t)cb_status;
        return -1;
    }

    *out_handle = h;
    *out_mtu = h->mtu;
    *out_max_pkt_size = h->max_pkt_size;
    *out_status = VMNET_SUCCESS;
    return 0;
}

ssize_t gh_vmnet_read(struct gh_vmnet_handle *h, uint8_t *buf, size_t buf_len, uint32_t *out_status) {
    if (!h || !buf || buf_len == 0) {
        if (out_status) {
            *out_status = VMNET_INVALID_ARGUMENT;
        }
        return -1;
    }
    struct iovec iov = { .iov_base = buf, .iov_len = buf_len };
    struct vmpktdesc pkt = {
        .vm_pkt_size = buf_len,
        .vm_pkt_iov = &iov,
        .vm_pkt_iovcnt = 1,
        .vm_flags = 0,
    };
    int cnt = 1;
    vmnet_return_t st = vmnet_read(h->iface, &pkt, &cnt);
    if (out_status) {
        *out_status = (uint32_t)st;
    }
    if (st != VMNET_SUCCESS) {
        return -1;
    }
    if (cnt <= 0) {
        return 0;
    }
    return (ssize_t)pkt.vm_pkt_size;
}

int gh_vmnet_write(struct gh_vmnet_handle *h, const uint8_t *buf, size_t len, uint32_t *out_status) {
    if (!h || !buf || len == 0) {
        if (out_status) {
            *out_status = VMNET_INVALID_ARGUMENT;
        }
        return -1;
    }
    struct iovec iov = { .iov_base = (void *)buf, .iov_len = len };
    struct vmpktdesc pkt = {
        .vm_pkt_size = len,
        .vm_pkt_iov = &iov,
        .vm_pkt_iovcnt = 1,
        .vm_flags = 0,
    };
    int cnt = 1;
    vmnet_return_t st = vmnet_write(h->iface, &pkt, &cnt);
    if (out_status) {
        *out_status = (uint32_t)st;
    }
    if (st != VMNET_SUCCESS) {
        return -1;
    }
    return (cnt == 1) ? 0 : -1;
}

void gh_vmnet_close(struct gh_vmnet_handle *h) {
    if (!h) {
        return;
    }
    vmnet_interface_set_event_callback(h->iface, 0, NULL, NULL);
    dispatch_sync(h->queue, ^{});
    gh_vmnet_stop_and_release_iface(h->iface, h->queue);
    dispatch_release(h->queue);
    free(h);
}
