// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
// Native macOS IOKit USB host shim compiled directly against Apple SDK headers.

#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOCFPlugIn.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/IOReturn.h>
#include <IOKit/usb/IOUSBLib.h>
#include <IOKit/usb/USB.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define GH_USB_OK    0
#define GH_USB_STALL 1
#define GH_USB_NAK   2
#define GH_USB_ERR  (-1)

#define GH_MAX_PIPES 64
#define GH_MAX_INTFS 32

typedef struct {
    uint8_t ep_addr;
    uint8_t pipe_ref;
    uint8_t xfer_type; // kUSBControl / kUSBBulk / kUSBInterrupt / kUSBIsoc
    uint8_t intf_idx;
} GhPipeEntry;

typedef struct {
    uint8_t intf_num;
    IOUSBInterfaceInterface300 **intf;
} GhIntfEntry;

typedef struct {
    IOUSBDeviceInterface300 **dev;
    GhIntfEntry intfs[GH_MAX_INTFS];
    size_t num_intfs;
    GhPipeEntry pipes[GH_MAX_PIPES];
    size_t num_pipes;
    uint8_t speed;
} GhUsbHandle;

static void gh_release_intfs(GhUsbHandle *h) {
    for (size_t i = 0; i < h->num_intfs; i++) {
        IOUSBInterfaceInterface300 **intf = h->intfs[i].intf;
        if (intf != NULL) {
            (*intf)->USBInterfaceClose(intf);
            (*intf)->Release(intf);
            h->intfs[i].intf = NULL;
        }
    }
    h->num_intfs = 0;
    h->num_pipes = 0;
}

static void gh_refresh_pipes_for_intf(GhUsbHandle *h, uint8_t intf_idx) {
    IOUSBInterfaceInterface300 **intf = h->intfs[intf_idx].intf;
    if (intf == NULL) {
        return;
    }
    uint8_t num_eps = 0;
    if ((*intf)->GetNumEndpoints(intf, &num_eps) != kIOReturnSuccess) {
        return;
    }
    for (uint8_t pipe_ref = 1; pipe_ref <= num_eps && h->num_pipes < GH_MAX_PIPES; pipe_ref++) {
        uint8_t direction = 0, number = 0, xfer_type = 0, interval = 0;
        uint16_t max_pkt = 0;
        if ((*intf)->GetPipeProperties(intf, pipe_ref, &direction, &number, &xfer_type, &max_pkt, &interval) !=
            kIOReturnSuccess) {
            continue;
        }
        uint8_t ep_addr = (uint8_t)(((direction == kUSBIn) ? 0x80 : 0x00) | (number & 0x0f));
        GhPipeEntry *p = &h->pipes[h->num_pipes++];
        p->ep_addr = ep_addr;
        p->pipe_ref = pipe_ref;
        p->xfer_type = xfer_type;
        p->intf_idx = intf_idx;
    }
}

static int gh_claim_all_intfs(GhUsbHandle *h) {
    gh_release_intfs(h);
    IOUSBFindInterfaceRequest req;
    req.bInterfaceClass = kIOUSBFindInterfaceDontCare;
    req.bInterfaceSubClass = kIOUSBFindInterfaceDontCare;
    req.bInterfaceProtocol = kIOUSBFindInterfaceDontCare;
    req.bAlternateSetting = kIOUSBFindInterfaceDontCare;

    io_iterator_t iter = IO_OBJECT_NULL;
    if ((*h->dev)->CreateInterfaceIterator(h->dev, &req, &iter) != kIOReturnSuccess) {
        return GH_USB_ERR;
    }
    io_service_t svc;
    while ((svc = IOIteratorNext(iter)) != IO_OBJECT_NULL && h->num_intfs < GH_MAX_INTFS) {
        IOCFPlugInInterface **plugin = NULL;
        SInt32 score = 0;
        if (IOCreatePlugInInterfaceForService(svc, kIOUSBInterfaceUserClientTypeID,
                                              kIOCFPlugInInterfaceID, &plugin, &score) == kIOReturnSuccess &&
            plugin != NULL) {
            IOUSBInterfaceInterface300 **intf = NULL;
            HRESULT hr = (*plugin)->QueryInterface(
                plugin, CFUUIDGetUUIDBytes(kIOUSBInterfaceInterfaceID300), (LPVOID *)&intf);
            (*plugin)->Release(plugin);
            if (hr == S_OK && intf != NULL) {
                IOReturn open_kr = (*intf)->USBInterfaceOpen(intf);
                if (open_kr == kIOReturnSuccess) {
                    uint8_t num = 0;
                    (*intf)->GetInterfaceNumber(intf, &num);
                    uint8_t idx = (uint8_t)h->num_intfs++;
                    h->intfs[idx].intf_num = num;
                    h->intfs[idx].intf = intf;
                    gh_refresh_pipes_for_intf(h, idx);
                } else {
                    (*intf)->Release(intf);
                }
            }
        }
        IOObjectRelease(svc);
    }
    IOObjectRelease(iter);
    return GH_USB_OK;
}

static int gh_try_open_service(io_service_t svc, uint16_t want_vid, uint16_t want_pid,
                               uint32_t want_loc, uint8_t *out_speed, void **out_handle) {
    IOCFPlugInInterface **plugin = NULL;
    SInt32 score = 0;
    if (IOCreatePlugInInterfaceForService(svc, kIOUSBDeviceUserClientTypeID, kIOCFPlugInInterfaceID,
                                          &plugin, &score) != kIOReturnSuccess ||
        plugin == NULL) {
        return 0;
    }
    IOUSBDeviceInterface300 **dev = NULL;
    HRESULT hr = (*plugin)->QueryInterface(plugin, CFUUIDGetUUIDBytes(kIOUSBDeviceInterfaceID300),
                                           (LPVOID *)&dev);
    (*plugin)->Release(plugin);
    if (hr != S_OK || dev == NULL) {
        return 0;
    }
    uint16_t vid = 0, pid = 0;
    uint32_t loc = 0;
    (*dev)->GetDeviceVendor(dev, &vid);
    (*dev)->GetDeviceProduct(dev, &pid);
    (*dev)->GetLocationID(dev, &loc);
    if (vid != want_vid || pid != want_pid || (want_loc != 0 && loc != want_loc)) {
        (*dev)->Release(dev);
        return 0;
    }
    IOReturn kr = (*dev)->USBDeviceOpen(dev);
    if (kr != kIOReturnSuccess) {
        kr = (*dev)->USBDeviceOpenSeize(dev);
    }
    if (kr != kIOReturnSuccess) {
        (*dev)->Release(dev);
        return -1;
    }
    GhUsbHandle *h = (GhUsbHandle *)calloc(1, sizeof(GhUsbHandle));
    if (h == NULL) {
        (*dev)->USBDeviceClose(dev);
        (*dev)->Release(dev);
        return -1;
    }
    h->dev = dev;
    uint8_t sp = 0;
    if ((*dev)->GetDeviceSpeed(dev, &sp) == kIOReturnSuccess) {
        h->speed = sp;
    }
    *out_speed = h->speed;
    *out_handle = h;
    return 1;
}

int gh_usb_open(uint16_t vid, uint16_t pid, uint32_t location_id, uint8_t *out_speed, void **out_handle) {
    if (out_speed == NULL || out_handle == NULL) {
        return GH_USB_ERR;
    }
    *out_handle = NULL;
    const char *classes[2] = { "IOUSBHostDevice", kIOUSBDeviceClassName };
    for (int c = 0; c < 2; c++) {
        CFMutableDictionaryRef match = IOServiceMatching(classes[c]);
        if (match == NULL) {
            continue;
        }
        io_iterator_t iter = IO_OBJECT_NULL;
        if (IOServiceGetMatchingServices(kIOMainPortDefault, match, &iter) != kIOReturnSuccess) {
            continue;
        }
        io_service_t svc;
        int found = 0;
        while ((svc = IOIteratorNext(iter)) != IO_OBJECT_NULL) {
            int r = gh_try_open_service(svc, vid, pid, location_id, out_speed, out_handle);
            IOObjectRelease(svc);
            if (r == 1) {
                found = 1;
                break;
            }
            if (r == -1) {
                found = -1;
                break;
            }
        }
        IOObjectRelease(iter);
        if (found == 1) {
            return GH_USB_OK;
        }
        if (found == -1) {
            return GH_USB_ERR;
        }
    }
    return GH_USB_ERR;
}

void gh_usb_close(void *handle) {
    GhUsbHandle *h = (GhUsbHandle *)handle;
    if (h == NULL) {
        return;
    }
    gh_release_intfs(h);
    if (h->dev != NULL) {
        (*h->dev)->USBDeviceClose(h->dev);
        (*h->dev)->Release(h->dev);
    }
    free(h);
}

int gh_usb_reset(void *handle) {
    GhUsbHandle *h = (GhUsbHandle *)handle;
    if (h == NULL || h->dev == NULL) {
        return GH_USB_ERR;
    }
    IOReturn kr = (*h->dev)->ResetDevice(h->dev);
    return (kr == kIOReturnSuccess) ? GH_USB_OK : GH_USB_ERR;
}

static int gh_map_kr(IOReturn kr) {
    if (kr == kIOReturnSuccess) {
        return GH_USB_OK;
    }
    if (kr == kIOUSBPipeStalled) {
        return GH_USB_STALL;
    }
    if (kr == kIOUSBTransactionTimeout || kr == kIOReturnTimeout || kr == kIOReturnAborted) {
        return GH_USB_NAK;
    }
    return GH_USB_ERR;
}

int gh_usb_control(void *handle, const uint8_t setup[8], uint8_t *buf, uint32_t len, uint32_t *out_len) {
    GhUsbHandle *h = (GhUsbHandle *)handle;
    if (h == NULL || h->dev == NULL || setup == NULL || out_len == NULL) {
        return GH_USB_ERR;
    }
    *out_len = 0;
    uint8_t bm = setup[0];
    uint8_t breq = setup[1];
    uint16_t wval = (uint16_t)setup[2] | ((uint16_t)setup[3] << 8);
    uint16_t widx = (uint16_t)setup[4] | ((uint16_t)setup[5] << 8);
    uint16_t wlen = (uint16_t)setup[6] | ((uint16_t)setup[7] << 8);

    // Intercept SET_CONFIGURATION so IOKit claims interfaces and refreshes pipe refs.
    if (bm == 0x00 && breq == 0x09) {
        IOReturn kr = (*h->dev)->SetConfiguration(h->dev, (uint8_t)(wval & 0xff));
        if (kr != kIOReturnSuccess) {
            return gh_map_kr(kr);
        }
        if ((wval & 0xff) != 0) {
            (void)gh_claim_all_intfs(h);
        } else {
            gh_release_intfs(h);
        }
        return GH_USB_OK;
    }
    // Intercept SET_INTERFACE to keep pipe map synchronized with alternate setting.
    if (bm == 0x01 && breq == 0x0b) {
        uint8_t intf_num = (uint8_t)(widx & 0xff);
        uint8_t alt = (uint8_t)(wval & 0xff);
        for (size_t i = 0; i < h->num_intfs; i++) {
            if (h->intfs[i].intf_num == intf_num && h->intfs[i].intf != NULL) {
                IOReturn kr = (*h->intfs[i].intf)->SetAlternateInterface(h->intfs[i].intf, alt);
                if (kr != kIOReturnSuccess) {
                    return gh_map_kr(kr);
                }
                h->num_pipes = 0;
                for (size_t j = 0; j < h->num_intfs; j++) {
                    gh_refresh_pipes_for_intf(h, (uint8_t)j);
                }
                return GH_USB_OK;
            }
        }
    }

    IOUSBDevRequestTO req;
    memset(&req, 0, sizeof(req));
    req.bmRequestType = bm;
    req.bRequest = breq;
    req.wValue = wval;
    req.wIndex = widx;
    req.wLength = (wlen < len) ? wlen : (uint16_t)len;
    req.pData = (req.wLength > 0) ? buf : NULL;
    req.noDataTimeout = 2000;
    req.completionTimeout = 5000;

    IOReturn kr = (*h->dev)->DeviceRequestTO(h->dev, &req);
    if (kr == kIOReturnSuccess) {
        *out_len = req.wLenDone;
        return GH_USB_OK;
    }
    return gh_map_kr(kr);
}

int gh_usb_transfer(void *handle, uint8_t ep_addr, uint8_t *buf, uint32_t len, uint32_t *out_len) {
    GhUsbHandle *h = (GhUsbHandle *)handle;
    if (h == NULL || out_len == NULL) {
        return GH_USB_ERR;
    }
    *out_len = 0;
    const GhPipeEntry *found = NULL;
    for (size_t i = 0; i < h->num_pipes; i++) {
        if (h->pipes[i].ep_addr == ep_addr) {
            found = &h->pipes[i];
            break;
        }
    }
    if (found == NULL) {
        return GH_USB_STALL;
    }
    IOUSBInterfaceInterface300 **intf = h->intfs[found->intf_idx].intf;
    if (intf == NULL) {
        return GH_USB_ERR;
    }
    uint32_t timeout_ms = (found->xfer_type == kUSBInterrupt) ? 25 : 2000;
    if ((ep_addr & 0x80) != 0) {
        UInt32 size = len;
        IOReturn kr = (*intf)->ReadPipeTO(intf, found->pipe_ref, buf, &size, timeout_ms, timeout_ms);
        if (kr == kIOReturnSuccess) {
            *out_len = (uint32_t)size;
            return GH_USB_OK;
        }
        return gh_map_kr(kr);
    } else {
        IOReturn kr = (*intf)->WritePipeTO(intf, found->pipe_ref, buf, len, timeout_ms, timeout_ms);
        if (kr == kIOReturnSuccess) {
            *out_len = len;
            return GH_USB_OK;
        }
        return gh_map_kr(kr);
    }
}
