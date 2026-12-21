/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
/*
 * Private Mach IPC protocol between sandboxed guesthouse-vdec and
 * guesthouse-pvg-host (VM-scoped Mach bootstrap service guesthouse.<id>.vdec).
 *
 * Transfers VideoToolbox hardware-decoded IOSurface Mach ports with zero raw
 * pixel copies across processes, plus bounded-slot release and crash cleanup.
 */
#ifndef GH_VDEC_MACH_PROTO_H
#define GH_VDEC_MACH_PROTO_H

#include <mach/mach.h>
#include <stdint.h>

#define VDEC_MACH_VERSION          1u
#define VDEC_MACH_MAX_SLOTS        32u
#define VDEC_MACH_SURFACE_OWN      0x80000000u
#define VDEC_MACH_SURFACE_BASE     16000u
#define VDEC_MACH_SERVICE_NAME_MAX 128u
#define VDEC_MACH_TIMEOUT_MS       2000u

/* Requests: guesthouse-vdec -> guesthouse-pvg-host */
#define VDEC_MACH_MSG_HELLO         0x56440001
#define VDEC_MACH_MSG_IMPORT        0x56440002
#define VDEC_MACH_MSG_RELEASE       0x56440003
#define VDEC_MACH_MSG_CLOSE_SESSION 0x56440004

/* Replies: guesthouse-pvg-host -> guesthouse-vdec (via send-once reply port) */
#define VDEC_MACH_MSG_HELLO_ACK     0x56448001
#define VDEC_MACH_MSG_IMPORT_ACK    0x56448002
#define VDEC_MACH_MSG_RELEASE_ACK   0x56448003
#define VDEC_MACH_MSG_CLOSE_ACK     0x56448004

/* Status codes */
#define VDEC_MACH_STATUS_OK         0u
#define VDEC_MACH_STATUS_ERR        1u
#define VDEC_MACH_STATUS_FULL       2u
#define VDEC_MACH_STATUS_BAD_HANDLE 3u

/* Import flags */
#define VDEC_MACH_IMPORT_STRICT_BP  (1u << 0)

/* HELLO: registers the decoder's liveness port so pvg-host receives
 * MACH_NOTIFY_DEAD_NAME if guesthouse-vdec exits or crashes. */
typedef struct vdec_mach_hello_msg {
	mach_msg_header_t header;
	mach_msg_body_t body;
	mach_msg_port_descriptor_t alive_port;
	uint32_t version;
	uint32_t flags;
} vdec_mach_hello_msg;

typedef struct vdec_mach_hello_ack_msg {
	mach_msg_header_t header;
	uint32_t version;
	uint32_t status;
	uint32_t max_slots;
	uint32_t epoch;
} vdec_mach_hello_ack_msg;

/* IMPORT: transfers a hardware-decoded IOSurface Mach port to pvg-host. */
typedef struct vdec_mach_import_msg {
	mach_msg_header_t header;
	mach_msg_body_t body;
	mach_msg_port_descriptor_t surface;
	uint32_t version;
	uint32_t session_id;
	uint32_t width;
	uint32_t height;
	uint32_t fourcc;
	uint32_t flags;
	uint64_t frame_id;
	uint64_t pts;
	uint64_t send_ts_ns;
} vdec_mach_import_msg;

typedef struct vdec_mach_import_ack_msg {
	mach_msg_header_t header;
	uint32_t version;
	uint32_t status;
	uint32_t surface_handle; /* KOSM_SURFACE_OWN | (BASE + slot) */
	uint32_t evicted_handle; /* nonzero if an unpinned LRU slot was evicted */
	uint32_t iosurface_id;
	uint32_t y_stride;
	uint32_t uv_stride;
	uint32_t reserved;
	uint64_t recv_ts_ns;     /* monotonic timestamp when pvg-host imported the surface */
} vdec_mach_import_ack_msg;

/* RELEASE: drops ownership of one previously imported surface handle. */
typedef struct vdec_mach_release_msg {
	mach_msg_header_t header;
	uint32_t version;
	uint32_t session_id;
	uint32_t surface_handle;
	uint32_t flags;
} vdec_mach_release_msg;

typedef struct vdec_mach_release_ack_msg {
	mach_msg_header_t header;
	uint32_t version;
	uint32_t status;
} vdec_mach_release_ack_msg;

/* CLOSE_SESSION: drops all unpinned surfaces owned by (pid, session_id). */
typedef struct vdec_mach_close_msg {
	mach_msg_header_t header;
	uint32_t version;
	uint32_t session_id;
} vdec_mach_close_msg;

typedef struct vdec_mach_close_ack_msg {
	mach_msg_header_t header;
	uint32_t version;
	uint32_t status;
	uint32_t released_count;
} vdec_mach_close_ack_msg;

#endif /* GH_VDEC_MACH_PROTO_H */
