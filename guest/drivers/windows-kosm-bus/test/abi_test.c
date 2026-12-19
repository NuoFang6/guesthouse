/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Host C11 ABI verification suite for windows-kosm-bus.
 *
 * Verifies every kosm_bus_proto.h structure size, field offset, BAR 0 / BAR 4
 * memory layout invariant, doorbell offset calculation, and MSI-X vector map.
 */

#include <stdio.h>
#include <stdlib.h>

#include "kosm_bus_proto.h"

static unsigned g_checks = 0;

#define CHECK_EQ(expr, expected)                                               \
	do {                                                                   \
		unsigned long long _a = (unsigned long long)(expr);            \
		unsigned long long _b = (unsigned long long)(expected);        \
		g_checks++;                                                    \
		if (_a != _b) {                                                \
			fprintf(stderr, "FAIL %s:%d: %s = %#llx, expected %#llx\n", \
				__FILE__, __LINE__, #expr, _a, _b);            \
			exit(1);                                               \
		}                                                              \
	} while (0)

int main(void)
{
	/* PCI identity (Profil B Function 1: 1af4:10f2, subsys 5258:4b42) */
	CHECK_EQ(KOSM_BUS_PCI_VENDOR, 0x1af4u);
	CHECK_EQ(KOSM_BUS_PCI_DEVICE, 0x10f2u);
	CHECK_EQ(KOSM_BUS_PCI_SUBSYS_VENDOR, 0x5258u);
	CHECK_EQ(KOSM_BUS_PCI_SUBSYS_DEVICE, 0x4b42u);
	CHECK_EQ(KOSM_BUS_GPU_PCI_VENDOR, 0x1af4u);
	CHECK_EQ(KOSM_BUS_GPU_PCI_DEVICE, 0x10f1u);
	CHECK_EQ(KOSM_BUS_MAGIC, 0x4b425553u);
	CHECK_EQ(KOSM_BUS_PROTO_VER, 0x00010000u);

	/* BAR 0 layout & helper math */
	CHECK_EQ(KOSM_BUS_BAR0_SIZE, 0x80000u);
	CHECK_EQ(kosm_bus_svc_dir_offset(0), 0x1000u);
	CHECK_EQ(kosm_bus_svc_dir_offset(15), 0x13c0u);
	CHECK_EQ(kosm_bus_doorbell_page_offset(0), 0x04000u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_INPUT, 0), 0x0c000u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_STREAM, kosm_stream_tx_queue(KOSM_STREAM_CH_AGENT)), 0x14000u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_STREAM, kosm_stream_rx_queue(KOSM_STREAM_CH_VDEC)), 0x141c0u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_NET, kosm_net_tx_queue(0)), 0x18000u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_NET, kosm_net_rx_queue(0)), 0x18100u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_AUDIO, KOSM_AUDIO_QUEUE_PLAYBACK), 0x1c000u);
	CHECK_EQ(kosm_bus_doorbell_offset(KOSM_BUS_SVC_AUDIO, KOSM_AUDIO_QUEUE_CAPTURE), 0x1c040u);

	/* MSI-X 32-vector map */
	CHECK_EQ(KOSM_BUS_MSIX_ADMIN, 0u);
	CHECK_EQ(KOSM_BUS_MSIX_INPUT_BASE, 4u);
	CHECK_EQ(KOSM_BUS_MSIX_FS_BASE, 6u);
	CHECK_EQ(KOSM_BUS_MSIX_STREAM_AGENT, 10u);
	CHECK_EQ(KOSM_BUS_MSIX_STREAM_CLIPBOARD, 11u);
	CHECK_EQ(KOSM_BUS_MSIX_STREAM_DROP, 12u);
	CHECK_EQ(KOSM_BUS_MSIX_STREAM_VDEC, 13u);
	CHECK_EQ(KOSM_BUS_MSIX_STREAM_APPS, 14u);
	CHECK_EQ(KOSM_BUS_MSIX_NET_RX_BASE, 16u);
	CHECK_EQ(KOSM_BUS_MSIX_NET_TX_BASE, 20u);
	CHECK_EQ(KOSM_BUS_MSIX_AUDIO_PLAYBACK, 24u);
	CHECK_EQ(KOSM_BUS_MSIX_AUDIO_CAPTURE, 25u);
	CHECK_EQ(KOSM_BUS_MSIX_MEMCTRL, 26u);
	CHECK_EQ(KOSM_BUS_MSIX_VECTORS_DEFAULT, 32u);

	/* Core wire structures: sizes & key offsets */
	CHECK_EQ(sizeof(struct kosm_svc_desc), 64u);
	CHECK_EQ(offsetof(struct kosm_svc_desc, service_id), 0u);
	CHECK_EQ(offsetof(struct kosm_svc_desc, flags), 8u);
	CHECK_EQ(offsetof(struct kosm_svc_desc, msix_base), 18u);
	CHECK_EQ(offsetof(struct kosm_svc_desc, shm_offset), 24u);
	CHECK_EQ(offsetof(struct kosm_svc_desc, shm_size), 32u);
	CHECK_EQ(offsetof(struct kosm_svc_desc, epoch), 48u);

	CHECK_EQ(sizeof(struct kosm_ring_hdr), 512u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, magic), 0u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, capacity), 16u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, desc_offset), 24u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, data_offset), 28u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, data_size), 32u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, head), 128u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, prod_sleeping), 136u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, tail), 256u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, cons_sleeping), 264u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, irq_state), 268u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, epoch), 272u);
	CHECK_EQ(offsetof(struct kosm_ring_hdr, svc_state), 384u);

	CHECK_EQ(sizeof(struct kosm_desc), 32u);
	CHECK_EQ(offsetof(struct kosm_desc, meta), 24u);

	CHECK_EQ(sizeof(struct kosm_admin_page), 4096u);
	CHECK_EQ(offsetof(struct kosm_admin_page, clock_seq), 128u);
	CHECK_EQ(offsetof(struct kosm_admin_page, host_pressure_level), 256u);
	CHECK_EQ(offsetof(struct kosm_admin_page, service_epochs), 384u);
	CHECK_EQ(offsetof(struct kosm_admin_page, service_states), 448u);

	/* Service 2: Input */
	CHECK_EQ(sizeof(struct kosm_input_event), 16u);
	CHECK_EQ(offsetof(struct kosm_input_event, kind), 0u);
	CHECK_EQ(offsetof(struct kosm_input_event, flags), 1u);
	CHECK_EQ(offsetof(struct kosm_input_event, code), 4u);
	CHECK_EQ(offsetof(struct kosm_input_event, value), 8u);
	CHECK_EQ(offsetof(struct kosm_input_event, seq_or_ts), 12u);
	CHECK_EQ(KOSM_BUS_BAR4_INPUT_OFFSET, 0x00000000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_INPUT_SIZE, 0x00010000ULL);

	/* Service 3: FS */
	CHECK_EQ(sizeof(struct kosm_fs_ctrl_header), 256u);
	CHECK_EQ(sizeof(struct kosm_fs_req_desc), 32u);
	CHECK_EQ(sizeof(struct kosm_fs_rep_desc), 32u);
	CHECK_EQ(sizeof(struct kosm_fs_notify_desc), 32u);
	CHECK_EQ(KOSM_BUS_BAR4_FS_OFFSET, 0x00010000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_FS_SIZE, 0x01a00000ULL);

	/* Service 4: Stream + isolated VDEC */
	CHECK_EQ(sizeof(struct kosm_vdec_shm_hello), 16u);
	CHECK_EQ(KOSM_BUS_BAR4_VDEC_OFFSET, 0x01a10000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_VDEC_SIZE, 0x00400000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_STREAM_OFFSET, 0x01e10000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_STREAM_SIZE, 0x00c00000ULL);
	CHECK_EQ(KOSM_STREAM_CH_COUNT, 5u);

	/* Service 5: Net */
	CHECK_EQ(sizeof(struct kosm_net_header), 256u);
	CHECK_EQ(offsetof(struct kosm_net_header, mtu), 16u);
	CHECK_EQ(offsetof(struct kosm_net_header, num_queues), 20u);
	CHECK_EQ(offsetof(struct kosm_net_header, mac), 24u);
	CHECK_EQ(offsetof(struct kosm_net_header, tx_ring_off), 32u);
	CHECK_EQ(offsetof(struct kosm_net_header, rx_ring_off), 48u);
	CHECK_EQ(offsetof(struct kosm_net_header, tx_arena_off), 64u);
	CHECK_EQ(offsetof(struct kosm_net_header, rx_arena_off), 80u);
	CHECK_EQ(sizeof(struct kosm_net_ring_ctrl), 128u);
	CHECK_EQ(offsetof(struct kosm_net_ring_ctrl, arena_tail), 0u);
	CHECK_EQ(sizeof(struct kosm_net_desc), 32u);
	CHECK_EQ(offsetof(struct kosm_net_desc, data_off), 0u);
	CHECK_EQ(offsetof(struct kosm_net_desc, data_len), 4u);
	CHECK_EQ(offsetof(struct kosm_net_desc, arena_next), 8u);
	CHECK_EQ(offsetof(struct kosm_net_desc, flags), 12u);
	CHECK_EQ(KOSM_BUS_BAR4_NET_OFFSET, 0x02a10000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_NET_SIZE, 0x01000000ULL);
	CHECK_EQ(KOSM_NET_DEFAULT_MTU, 32768u);
	CHECK_EQ(KOSM_NET_DEFAULT_QUEUES, 2u);

	/* Service 6: Audio */
	CHECK_EQ(sizeof(struct kosm_audio_header), 256u);
	CHECK_EQ(offsetof(struct kosm_audio_header, playback_rate), 12u);
	CHECK_EQ(offsetof(struct kosm_audio_header, mixer_volume), 36u);
	CHECK_EQ(offsetof(struct kosm_audio_header, mixer_muted), 40u);
	CHECK_EQ(offsetof(struct kosm_audio_header, playback_active), 44u);
	CHECK_EQ(offsetof(struct kosm_audio_header, capture_active), 48u);
	CHECK_EQ(offsetof(struct kosm_audio_header, host_playback_running), 52u);
	CHECK_EQ(offsetof(struct kosm_audio_header, playback_ring_off), 60u);
	CHECK_EQ(offsetof(struct kosm_audio_header, capture_ring_off), 68u);
	CHECK_EQ(offsetof(struct kosm_audio_header, playback_frames_consumed), 80u);
	CHECK_EQ(KOSM_BUS_BAR4_AUDIO_OFFSET, 0x03a10000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_AUDIO_SIZE, 0x00200000ULL);

	/* Admin slice & total BAR 4 budget */
	CHECK_EQ(KOSM_BUS_BAR4_ADMIN_OFFSET, 0x03c10000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_ADMIN_SIZE, 0x00200000ULL);
	CHECK_EQ(KOSM_BUS_BAR4_USED_SIZE, 0x03e10000ULL);

	printf("kosm-bus C11 ABI layout test PASSED (%u checks)\n", g_checks);
	return 0;
}
