/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Kosm-Bus v1.0 Windows 11 ARM64 NetAdapterCx / NDIS 6.80 multi-queue
 * network adapter driver (kosmnet.sys, binding to child PDO KOSMBUS\NET).
 *
 * Maps the 16 MiB Normal Write-Back BAR 4 Net slice (KOSM_BUS_BAR4_NET_OFFSET):
 *   - Page 0 (+0x0000): struct kosm_net_header (MAC, MTU up to 32768+, features,
 *     link state, active queue count 2..4, TX/RX ring and circular arena offsets)
 *   - TX queues 0..N-1: Doorbell Page 5 queues 0..3, MSI-X 20..23
 *   - RX queues 0..N-1: Doorbell Page 5 queues 4..7, MSI-X 16..19
 *
 * Features:
 *   - Multi-queue lock-free SPSC packet rings + 64 B aligned circular arenas
 *   - TX doorbell batching (KOSM_NET_TX_KICK_BATCH = 16) + Dekker wakeup
 *   - MSI-X RX DPC coalescing (KOSM_IRQ_FIRED / KOSM_IRQ_ARMED handshake)
 *   - Checksum offload (IPv4/IPv6 TCP/UDP) and TSOv4/TSOv6 GSO offload
 */

#include <initguid.h>
#include "kosmbus.h"
#include <netadaptercx.h>
#include <net/virtualaddress.h>
#include <net/checksum.h>
#include <net/gso.h>

#define KOSM_NET_ETH_HLEN        14u
#define KOSM_NET_TX_KICK_BATCH   16u
#define KOSM_NET_LINK_SPEED_10G  10000000000ULL

typedef struct _KOSM_NET_ADAPTER_CONTEXT KOSM_NET_ADAPTER_CONTEXT, *PKOSM_NET_ADAPTER_CONTEXT;

typedef struct _KOSM_NET_TX_QUEUE {
	PKOSM_NET_ADAPTER_CONTEXT Adapter;
	NETPACKETQUEUE            NetQueue;
	const NET_RING_COLLECTION *Rings;
	NET_EXTENSION             VaExt;
	NET_EXTENSION             ChecksumExt;
	NET_EXTENSION             GsoExt;

	uint32_t                   QueueIdx;
	struct kosm_ring_hdr      *Hdr;
	struct kosm_net_ring_ctrl *Ctrl;
	struct kosm_net_desc      *Descs;
	UCHAR                     *Arena;
	uint32_t                   ArenaSize;
	uint32_t                   RingEntries;
	uint32_t                   RingMask;

	uint64_t Head;
	uint32_t ArenaHead;
	uint32_t Epoch;
	uint32_t PendingKick;

	ULONG   MsixVector;
	BOOLEAN MsixRegistered;

	volatile LONG64 Packets;
	volatile LONG64 Bytes;
	volatile LONG64 Drops;
} KOSM_NET_TX_QUEUE, *PKOSM_NET_TX_QUEUE;

typedef struct _KOSM_NET_RX_QUEUE {
	PKOSM_NET_ADAPTER_CONTEXT Adapter;
	NETPACKETQUEUE            NetQueue;
	const NET_RING_COLLECTION *Rings;
	NET_EXTENSION             VaExt;
	NET_EXTENSION             ChecksumExt;

	uint32_t                     QueueIdx;
	struct kosm_ring_hdr        *Hdr;
	struct kosm_net_ring_ctrl   *Ctrl;
	const struct kosm_net_desc  *Descs;
	const UCHAR                 *Arena;
	uint32_t                     ArenaSize;
	uint32_t                     RingEntries;
	uint32_t                     RingMask;

	uint64_t Tail;
	uint32_t ArenaTail;
	uint32_t Epoch;

	ULONG   MsixVector;
	BOOLEAN MsixRegistered;

	volatile LONG64 Packets;
	volatile LONG64 Bytes;
	volatile LONG64 Drops;
} KOSM_NET_RX_QUEUE, *PKOSM_NET_RX_QUEUE;

typedef struct _KOSM_NET_QUEUE_REF {
	PKOSM_NET_TX_QUEUE Tx;
	PKOSM_NET_RX_QUEUE Rx;
} KOSM_NET_QUEUE_REF, *PKOSM_NET_QUEUE_REF;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(KOSM_NET_QUEUE_REF, KosmNetGetQueueRef)

struct _KOSM_NET_ADAPTER_CONTEXT {
	WDFDEVICE                  Device;
	NETADAPTER                 NetAdapter;
	KOSMBUS_INTERFACE_STANDARD BusIf;
	BOOLEAN                    BusIfAcquired;
	BOOLEAN                    EpochRegistered;
	BOOLEAN                    AdapterStarted;
	struct kosm_svc_desc       SvcDesc;

	UCHAR                  *SliceVa;
	struct kosm_net_header *Hdr;
	uint32_t                Features;
	uint32_t                Mtu;
	uint16_t                NumQueues;
	uint16_t                RingEntries;
	uint32_t                TxArenaSize;
	uint32_t                RxArenaSize;
	UCHAR                   MacAddr[6];

	/* Active NetAdapterCx offload states updated by OS callbacks */
	BOOLEAN TxCsumIpv4Enabled;
	BOOLEAN TxCsumTcpEnabled;
	BOOLEAN TxCsumUdpEnabled;
	BOOLEAN RxCsumIpv4Enabled;
	BOOLEAN RxCsumTcpEnabled;
	BOOLEAN RxCsumUdpEnabled;
	BOOLEAN GsoV4Enabled;
	BOOLEAN GsoV6Enabled;

	KOSM_NET_TX_QUEUE TxQueues[KOSM_NET_MAX_QUEUES];
	KOSM_NET_RX_QUEUE RxQueues[KOSM_NET_MAX_QUEUES];
};

typedef struct _KOSM_NET_ADAPTER_REF {
	PKOSM_NET_ADAPTER_CONTEXT Adapter;
} KOSM_NET_ADAPTER_REF, *PKOSM_NET_ADAPTER_REF;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(KOSM_NET_ADAPTER_CONTEXT, KosmNetGetDeviceContext)
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(KOSM_NET_ADAPTER_REF, KosmNetGetAdapterRef)

/* ------------------------------------------------------------------------
 * Circular Packet Arena Allocator (exact mirror of host net/ring.rs)
 * ------------------------------------------------------------------------ */

static BOOLEAN KosmNetAllocArena(uint32_t ArenaHead,
				 uint32_t ArenaTail,
				 uint32_t ArenaSize,
				 uint32_t AlignedLen,
				 uint32_t *OutOff,
				 uint32_t *OutNext,
				 BOOLEAN *OutWrapped)
{
	if (AlignedLen == 0u || AlignedLen >= ArenaSize ||
	    ArenaHead >= ArenaSize || ArenaTail >= ArenaSize) {
		return FALSE;
	}

	if (ArenaHead >= ArenaTail) {
		uint32_t end = ArenaHead + AlignedLen;

		if (end < ArenaSize) {
			*OutOff = ArenaHead;
			*OutNext = end;
			*OutWrapped = FALSE;
			return TRUE;
		}
		if (end == ArenaSize && ArenaTail > 0u) {
			*OutOff = ArenaHead;
			*OutNext = 0u;
			*OutWrapped = FALSE;
			return TRUE;
		}
		if (AlignedLen < ArenaTail) {
			*OutOff = 0u;
			*OutNext = AlignedLen;
			*OutWrapped = TRUE;
			return TRUE;
		}
		return FALSE;
	}

	if (ArenaHead + AlignedLen < ArenaTail) {
		*OutOff = ArenaHead;
		*OutNext = ArenaHead + AlignedLen;
		*OutWrapped = FALSE;
		return TRUE;
	}
	return FALSE;
}

static BOOLEAN KosmNetIsValidMac(const UCHAR Mac[6])
{
	ULONG i;
	UCHAR allZero = 0u;

	if ((Mac[0] & 0x01u) != 0u) /* multicast/broadcast */
		return FALSE;
	for (i = 0; i < 6u; i++)
		allZero |= Mac[i];
	return (allZero != 0u) ? TRUE : FALSE;
}

static VOID KosmNetKickTx(PKOSM_NET_TX_QUEUE Txq)
{
	PKOSM_NET_ADAPTER_CONTEXT adapter = Txq->Adapter;

	Txq->PendingKick = 0u;
	KosmMb();
	if (KosmReadOnce32(&Txq->Hdr->cons_sleeping) != 0u) {
		adapter->BusIf.RingDoorbell(adapter->BusIf.InterfaceHeader.Context,
					    KOSM_BUS_SVC_NET,
					    kosm_net_tx_queue(Txq->QueueIdx),
					    (ULONG)Txq->Head);
		KosmWriteOnce64(&Txq->Hdr->prod_kicks,
				KosmReadOnce64(&Txq->Hdr->prod_kicks) + 1ULL);
	}
}

static BOOLEAN KosmNetTxTryReserve(PKOSM_NET_TX_QUEUE Txq,
				   uint32_t AlignedLen,
				   uint32_t *OutOff,
				   uint32_t *OutNext,
				   BOOLEAN *OutWrapped)
{
	uint64_t tail = KosmLoadAcquire64(&Txq->Hdr->tail);
	uint32_t arenaTail;

	if ((Txq->Head - tail) >= (uint64_t)Txq->RingEntries)
		return FALSE;

	arenaTail = KosmLoadAcquire32(&Txq->Ctrl->arena_tail);
	return KosmNetAllocArena(Txq->ArenaHead, arenaTail, Txq->ArenaSize,
				 AlignedLen, OutOff, OutNext, OutWrapped);
}

/* ------------------------------------------------------------------------
 * MSI-X Interrupt DPCs (RX Vectors 16..19, TX Vectors 20..23) & Epoch
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmNetRxMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_NET_RX_QUEUE rxq = (PKOSM_NET_RX_QUEUE)Context;

	UNREFERENCED_PARAMETER(Vector);

	if (!rxq || !rxq->Hdr || !rxq->NetQueue)
		return;

	/* Suppress further RX MSI-X until NetAdapterCx drains and re-arms */
	KosmStoreRelease32(&rxq->Hdr->irq_state, KOSM_IRQ_FIRED);
	NetRxQueueNotifyMoreReceivedPacketsAvailable(rxq->NetQueue);
}

static VOID NTAPI KosmNetTxMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_NET_TX_QUEUE txq = (PKOSM_NET_TX_QUEUE)Context;

	UNREFERENCED_PARAMETER(Vector);

	if (!txq || !txq->Hdr || !txq->NetQueue)
		return;

	KosmWriteOnce32(&txq->Hdr->prod_sleeping, 0u);
	NetTxQueueNotifyMoreCompletedPacketsAvailable(txq->NetQueue);
}

static VOID KosmNetPublishLinkState(PKOSM_NET_ADAPTER_CONTEXT Adapter)
{
	NET_ADAPTER_LINK_STATE linkState;
	BOOLEAN linkUp;

	if (!Adapter->NetAdapter || !Adapter->Hdr)
		return;

	linkUp = ((KosmReadOnce32(&Adapter->Hdr->link_state) & KOSM_NET_LINK_UP) != 0u)
			 ? TRUE : FALSE;

	NET_ADAPTER_LINK_STATE_INIT(
		&linkState,
		linkUp ? KOSM_NET_LINK_SPEED_10G : 0ULL,
		linkUp ? MediaConnectStateConnected : MediaConnectStateDisconnected,
		linkUp ? MediaDuplexStateFull : MediaDuplexStateUnknown,
		NetAdapterPauseFunctionTypeUnsupported,
		NetAdapterAutoNegotiationFlagNone);

	NetAdapterSetLinkState(Adapter->NetAdapter, &linkState);
}

static VOID NTAPI KosmNetOnEpoch(_In_ PVOID Context, _In_ ULONG NewEpoch)
{
	PKOSM_NET_ADAPTER_CONTEXT adapter = (PKOSM_NET_ADAPTER_CONTEXT)Context;
	uint16_t q;

	UNREFERENCED_PARAMETER(NewEpoch);

	KosmNetPublishLinkState(adapter);

	for (q = 0; q < adapter->NumQueues; q++) {
		if (adapter->TxQueues[q].NetQueue) {
			NetTxQueueNotifyMoreCompletedPacketsAvailable(
				adapter->TxQueues[q].NetQueue);
		}
		if (adapter->RxQueues[q].NetQueue && adapter->RxQueues[q].Hdr) {
			KosmStoreRelease32(&adapter->RxQueues[q].Hdr->irq_state,
					   KOSM_IRQ_FIRED);
			NetRxQueueNotifyMoreReceivedPacketsAvailable(
				adapter->RxQueues[q].NetQueue);
		}
	}
}

#include "kosm_net_ndis_datapath.h"

/* ------------------------------------------------------------------------
 * Header Validation & KMDF / NetAdapterCx Hardware Lifecycle
 * ------------------------------------------------------------------------ */

static NTSTATUS KosmNetValidateHeader(const struct kosm_net_header *Hdr,
				      uint16_t *OutQueues,
				      uint16_t *OutEntries,
				      uint32_t *OutTxArena,
				      uint32_t *OutRxArena)
{
	uint32_t magic = KosmLoadAcquire32(&Hdr->magic);
	uint32_t version = KosmReadOnce32(&Hdr->version);
	uint16_t nq = Hdr->num_queues;
	uint16_t entries = Hdr->ring_entries;
	uint32_t txSize = KosmReadOnce32(&Hdr->tx_arena_size);
	uint32_t rxSize = KosmReadOnce32(&Hdr->rx_arena_size);
	uint16_t q;

	if (magic != KOSM_NET_MAGIC || version != KOSM_NET_VERSION)
		return STATUS_DEVICE_DATA_ERROR;

	if (nq == 0u || nq > KOSM_NET_MAX_QUEUES ||
	    entries < 2u || entries > KOSM_NET_RING_ENTRIES ||
	    !KosmIsPowerOfTwo(entries) ||
	    txSize < KOSM_NET_ARENA_ALIGN ||
	    rxSize < KOSM_NET_ARENA_ALIGN ||
	    (txSize & (KOSM_NET_ARENA_ALIGN - 1u)) != 0u ||
	    (rxSize & (KOSM_NET_ARENA_ALIGN - 1u)) != 0u) {
		return STATUS_DEVICE_DATA_ERROR;
	}

	for (q = 0; q < nq; q++) {
		uint32_t txR = KosmReadOnce32(&Hdr->tx_ring_off[q]);
		uint32_t rxR = KosmReadOnce32(&Hdr->rx_ring_off[q]);
		uint32_t txA = KosmReadOnce32(&Hdr->tx_arena_off[q]);
		uint32_t rxA = KosmReadOnce32(&Hdr->rx_arena_off[q]);

		if ((uint64_t)txR + KOSM_NET_RING_REGION_SIZE > KOSM_BUS_BAR4_NET_SIZE ||
		    (uint64_t)rxR + KOSM_NET_RING_REGION_SIZE > KOSM_BUS_BAR4_NET_SIZE ||
		    (uint64_t)txA + txSize > KOSM_BUS_BAR4_NET_SIZE ||
		    (uint64_t)rxA + rxSize > KOSM_BUS_BAR4_NET_SIZE ||
		    txR < KOSM_BUS_PAGE_SIZE || rxR < KOSM_BUS_PAGE_SIZE) {
			return STATUS_DEVICE_DATA_ERROR;
		}
	}

	*OutQueues = nq;
	*OutEntries = entries;
	*OutTxArena = txSize;
	*OutRxArena = rxSize;
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmNetEvtDevicePrepareHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesRaw,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_NET_ADAPTER_CONTEXT ctx = KosmNetGetDeviceContext(Device);
	NET_ADAPTER_LINK_LAYER_CAPABILITIES linkCaps;
	NET_ADAPTER_LINK_LAYER_ADDRESS linkAddr;
	NET_ADAPTER_TX_CAPABILITIES txCaps;
	NET_ADAPTER_RX_CAPABILITIES rxCaps;
	ULONG rxMsixBase;
	ULONG txMsixBase;
	uint16_t q;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(ResourcesRaw);
	UNREFERENCED_PARAMETER(ResourcesTranslated);

	status = WdfFdoQueryForInterface(Device,
					 &GUID_KOSMBUS_INTERFACE_STANDARD,
					 (PINTERFACE)&ctx->BusIf,
					 sizeof(ctx->BusIf),
					 KOSMBUS_INTERFACE_VERSION,
					 NULL);
	if (!NT_SUCCESS(status))
		return status;
	ctx->BusIfAcquired = TRUE;

	status = ctx->BusIf.GetServiceDesc(ctx->BusIf.InterfaceHeader.Context,
					   KOSM_BUS_SVC_NET, &ctx->SvcDesc);
	if (!NT_SUCCESS(status))
		return status;

	ctx->SliceVa = (UCHAR *)ctx->BusIf.GetBar4Va(
		ctx->BusIf.InterfaceHeader.Context,
		KOSM_BUS_BAR4_NET_OFFSET,
		KOSM_BUS_BAR4_NET_SIZE);
	if (!ctx->SliceVa)
		return STATUS_NO_SUCH_DEVICE;

	ctx->Hdr = (struct kosm_net_header *)(ctx->SliceVa + KOSM_NET_HDR_OFF);
	status = KosmNetValidateHeader(ctx->Hdr, &ctx->NumQueues, &ctx->RingEntries,
				       &ctx->TxArenaSize, &ctx->RxArenaSize);
	if (!NT_SUCCESS(status))
		return status;

	ctx->Features = KosmReadOnce32(&ctx->Hdr->features);
	ctx->Mtu = KosmReadOnce32(&ctx->Hdr->mtu);
	if (ctx->Mtu < KOSM_NET_MIN_MTU || ctx->Mtu > (KOSM_NET_MAX_MTU - KOSM_NET_ETH_HLEN))
		ctx->Mtu = KOSM_NET_DEFAULT_MTU;

	/* MAC address from BAR 4 Net Page 0 header (struct kosm_net_header::mac) */
	RtlCopyMemory(ctx->MacAddr, ctx->Hdr->mac, sizeof(ctx->MacAddr));
	if (!KosmNetIsValidMac(ctx->MacAddr)) {
		ctx->MacAddr[0] = 0x52u;
		ctx->MacAddr[1] = 0x54u;
		ctx->MacAddr[2] = 0x00u;
		ctx->MacAddr[3] = 0x4Bu;
		ctx->MacAddr[4] = 0x42u;
		ctx->MacAddr[5] = 0x01u;
	}

	rxMsixBase = (ctx->SvcDesc.msix_count >= KOSM_BUS_MSIX_NET_COUNT) ?
		     (ULONG)ctx->SvcDesc.msix_base : KOSM_BUS_MSIX_NET_RX_BASE;
	txMsixBase = rxMsixBase + KOSM_BUS_MSIX_NET_RX_COUNT;

	for (q = 0; q < ctx->NumQueues; q++) {
		PKOSM_NET_TX_QUEUE txq = &ctx->TxQueues[q];
		PKOSM_NET_RX_QUEUE rxq = &ctx->RxQueues[q];
		uint32_t txROff = KosmReadOnce32(&ctx->Hdr->tx_ring_off[q]);
		uint32_t rxROff = KosmReadOnce32(&ctx->Hdr->rx_ring_off[q]);
		uint32_t txAOff = KosmReadOnce32(&ctx->Hdr->tx_arena_off[q]);
		uint32_t rxAOff = KosmReadOnce32(&ctx->Hdr->rx_arena_off[q]);

		txq->Adapter = ctx;
		txq->QueueIdx = q;
		txq->Hdr = (struct kosm_ring_hdr *)(ctx->SliceVa + txROff);
		txq->Ctrl = (struct kosm_net_ring_ctrl *)(ctx->SliceVa + txROff +
							  KOSM_NET_RING_CTRL_OFF);
		txq->Descs = (struct kosm_net_desc *)(ctx->SliceVa + txROff +
						      KOSM_NET_RING_DESC_OFF);
		txq->Arena = ctx->SliceVa + txAOff;
		txq->ArenaSize = ctx->TxArenaSize;
		txq->RingEntries = ctx->RingEntries;
		txq->RingMask = ctx->RingEntries - 1u;
		txq->MsixVector = txMsixBase + q;

		rxq->Adapter = ctx;
		rxq->QueueIdx = q;
		rxq->Hdr = (struct kosm_ring_hdr *)(ctx->SliceVa + rxROff);
		rxq->Ctrl = (struct kosm_net_ring_ctrl *)(ctx->SliceVa + rxROff +
							  KOSM_NET_RING_CTRL_OFF);
		rxq->Descs = (const struct kosm_net_desc *)(ctx->SliceVa + rxROff +
							    KOSM_NET_RING_DESC_OFF);
		rxq->Arena = ctx->SliceVa + rxAOff;
		rxq->ArenaSize = ctx->RxArenaSize;
		rxq->RingEntries = ctx->RingEntries;
		rxq->RingMask = ctx->RingEntries - 1u;
		rxq->MsixVector = rxMsixBase + q;
	}

	/* Configure NetAdapterCx capabilities (MTU up to 32768, multi-queue, offloads) */
	NET_ADAPTER_LINK_LAYER_CAPABILITIES_INIT(&linkCaps,
						 KOSM_NET_LINK_SPEED_10G,
						 KOSM_NET_LINK_SPEED_10G);
	NetAdapterSetLinkLayerCapabilities(ctx->NetAdapter, &linkCaps);
	NetAdapterSetLinkLayerMtuSize(ctx->NetAdapter, ctx->Mtu);

	NET_ADAPTER_LINK_LAYER_ADDRESS_INIT(&linkAddr, sizeof(ctx->MacAddr), ctx->MacAddr);
	NetAdapterSetPermanentLinkLayerAddress(ctx->NetAdapter, &linkAddr);
	NetAdapterSetCurrentLinkLayerAddress(ctx->NetAdapter, &linkAddr);

	NET_ADAPTER_TX_CAPABILITIES_INIT(&txCaps, ctx->NumQueues);
	txCaps.MaximumNumberOfFragments = 32u;
	txCaps.FragmentRingNumberOfElementsHint = ctx->RingEntries;
	txCaps.FragmentBufferAlignment = NET_ADAPTER_FRAGMENT_DEFAULT_ALIGNMENT;

	NET_ADAPTER_RX_CAPABILITIES_INIT_SYSTEM_MANAGED(
		&rxCaps, ctx->Mtu + KOSM_NET_ETH_HLEN, ctx->NumQueues);
	rxCaps.FragmentRingNumberOfElementsHint = ctx->RingEntries;
	rxCaps.FragmentBufferAlignment = NET_ADAPTER_FRAGMENT_DEFAULT_ALIGNMENT;

	NetAdapterSetDataPathCapabilities(ctx->NetAdapter, &txCaps, &rxCaps);

	if ((ctx->Features & KOSM_NET_F_CSUM) != 0u) {
		NET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES txCsum;
		NET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES rxCsum;
		NET_ADAPTER_OFFLOAD_LAYER3_FLAGS l3 =
			(NET_ADAPTER_OFFLOAD_LAYER3_FLAGS)(
				NetAdapterOffloadLayer3FlagIPv4NoOptions |
				NetAdapterOffloadLayer3FlagIPv6NoExtensions);
		NET_ADAPTER_OFFLOAD_LAYER4_FLAGS l4 =
			(NET_ADAPTER_OFFLOAD_LAYER4_FLAGS)(
				NetAdapterOffloadLayer4FlagTcpNoOptions |
				NetAdapterOffloadLayer4FlagUdp);

		NET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES_INIT(
			&txCsum, l3, KosmNetEvtOffloadSetTxChecksum);
		txCsum.Layer4Flags = l4;
		NetAdapterOffloadSetTxChecksumCapabilities(ctx->NetAdapter, &txCsum);

		NET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES_INIT(
			&rxCsum, KosmNetEvtOffloadSetRxChecksum);
		NetAdapterOffloadSetRxChecksumCapabilities(ctx->NetAdapter, &rxCsum);

		if ((ctx->Features & (KOSM_NET_F_TSO4 | KOSM_NET_F_TSO6)) != 0u) {
			NET_ADAPTER_OFFLOAD_GSO_CAPABILITIES gsoCaps;
			ULONG gsoL3 = 0u;

			if ((ctx->Features & KOSM_NET_F_TSO4) != 0u)
				gsoL3 |= (ULONG)NetAdapterOffloadLayer3FlagIPv4NoOptions;
			if ((ctx->Features & KOSM_NET_F_TSO6) != 0u)
				gsoL3 |= (ULONG)NetAdapterOffloadLayer3FlagIPv6NoExtensions;

			NET_ADAPTER_OFFLOAD_GSO_CAPABILITIES_INIT(
				&gsoCaps,
				(NET_ADAPTER_OFFLOAD_LAYER3_FLAGS)gsoL3,
				NetAdapterOffloadLayer4FlagTcpNoOptions,
				KOSM_NET_MAX_FRAME_LEN - KOSM_NET_ETH_HLEN,
				2u,
				KosmNetEvtOffloadSetGso);
			NetAdapterOffloadSetGsoCapabilities(ctx->NetAdapter, &gsoCaps);
		}
	}

	status = ctx->BusIf.RegisterEpochCallback(ctx->BusIf.InterfaceHeader.Context,
						  KOSM_BUS_SVC_NET,
						  KosmNetOnEpoch, ctx);
	if (!NT_SUCCESS(status))
		return status;
	ctx->EpochRegistered = TRUE;

	KosmNetPublishLinkState(ctx);

	status = NetAdapterStart(ctx->NetAdapter);
	if (!NT_SUCCESS(status)) {
		ctx->BusIf.UnregisterEpochCallback(ctx->BusIf.InterfaceHeader.Context,
						   KOSM_BUS_SVC_NET);
		ctx->EpochRegistered = FALSE;
		return status;
	}
	ctx->AdapterStarted = TRUE;

	DbgPrint("kosmnet: ready mtu=%u queues=%u features=%#x arena=%uK\n",
		 (unsigned int)ctx->Mtu,
		 (unsigned int)ctx->NumQueues,
		 (unsigned int)ctx->Features,
		 (unsigned int)(ctx->TxArenaSize >> 10));
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmNetEvtDeviceReleaseHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_NET_ADAPTER_CONTEXT ctx = KosmNetGetDeviceContext(Device);
	uint16_t q;

	UNREFERENCED_PARAMETER(ResourcesTranslated);

	if (ctx->AdapterStarted && ctx->NetAdapter) {
		NetAdapterStop(ctx->NetAdapter);
		ctx->AdapterStarted = FALSE;
	}

	if (ctx->BusIfAcquired) {
		if (ctx->EpochRegistered) {
			ctx->BusIf.UnregisterEpochCallback(
				ctx->BusIf.InterfaceHeader.Context,
				KOSM_BUS_SVC_NET);
			ctx->EpochRegistered = FALSE;
		}
		for (q = 0; q < ctx->NumQueues; q++) {
			if (ctx->RxQueues[q].Hdr)
				KosmStoreRelease32(&ctx->RxQueues[q].Hdr->irq_state, KOSM_IRQ_FIRED);
			if (ctx->TxQueues[q].Hdr) {
				KosmStoreRelease32(&ctx->TxQueues[q].Hdr->irq_state, KOSM_IRQ_FIRED);
				KosmWriteOnce32(&ctx->TxQueues[q].Hdr->prod_sleeping, 0u);
			}
			KosmMb();

			if (ctx->RxQueues[q].MsixRegistered) {
				ctx->BusIf.UnregisterMsixHandler(
					ctx->BusIf.InterfaceHeader.Context,
					ctx->RxQueues[q].MsixVector);
				ctx->RxQueues[q].MsixRegistered = FALSE;
			}
			if (ctx->TxQueues[q].MsixRegistered) {
				ctx->BusIf.UnregisterMsixHandler(
					ctx->BusIf.InterfaceHeader.Context,
					ctx->TxQueues[q].MsixVector);
				ctx->TxQueues[q].MsixRegistered = FALSE;
			}
		}
		KeFlushQueuedDpcs();

		ctx->BusIf.InterfaceHeader.InterfaceDereference(
			ctx->BusIf.InterfaceHeader.Context);
		ctx->BusIfAcquired = FALSE;
	}

	ctx->SliceVa = NULL;
	ctx->Hdr = NULL;
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmNetEvtDeviceAdd(
	_In_ WDFDRIVER Driver,
	_Inout_ PWDFDEVICE_INIT DeviceInit)
{
	WDF_PNPPOWER_EVENT_CALLBACKS pnpCallbacks;
	WDF_OBJECT_ATTRIBUTES attrs;
	WDFDEVICE device;
	PKOSM_NET_ADAPTER_CONTEXT ctx;
	NETADAPTER_INIT *adapterInit;
	NET_ADAPTER_DATAPATH_CALLBACKS datapathCbs;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Driver);

	status = NetDeviceInitConfig(DeviceInit);
	if (!NT_SUCCESS(status))
		return status;

	WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpCallbacks);
	pnpCallbacks.EvtDevicePrepareHardware = KosmNetEvtDevicePrepareHardware;
	pnpCallbacks.EvtDeviceReleaseHardware = KosmNetEvtDeviceReleaseHardware;
	WdfDeviceInitSetPnpPowerEventCallbacks(DeviceInit, &pnpCallbacks);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_NET_ADAPTER_CONTEXT);
	status = WdfDeviceCreate(&DeviceInit, &attrs, &device);
	if (!NT_SUCCESS(status))
		return status;

	ctx = KosmNetGetDeviceContext(device);
	RtlZeroMemory(ctx, sizeof(*ctx));
	ctx->Device = device;

	adapterInit = NetAdapterInitAllocate(device);
	if (!adapterInit)
		return STATUS_INSUFFICIENT_RESOURCES;

	NET_ADAPTER_DATAPATH_CALLBACKS_INIT(&datapathCbs,
					    KosmNetEvtCreateTxQueue,
					    KosmNetEvtCreateRxQueue);
	NetAdapterInitSetDatapathCallbacks(adapterInit, &datapathCbs);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_NET_ADAPTER_REF);
	status = NetAdapterCreate(adapterInit, &attrs, &ctx->NetAdapter);
	NetAdapterInitFree(adapterInit);
	if (!NT_SUCCESS(status))
		return status;

	KosmNetGetAdapterRef(ctx->NetAdapter)->Adapter = ctx;
	return STATUS_SUCCESS;
}

NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath)
{
	WDF_DRIVER_CONFIG config;

	WDF_DRIVER_CONFIG_INIT(&config, KosmNetEvtDeviceAdd);
	config.DriverPoolTag = KOSMBUS_POOL_TAG_NET;

	return WdfDriverCreate(DriverObject,
			       RegistryPath,
			       WDF_NO_OBJECT_ATTRIBUTES,
			       &config,
			       WDF_NO_HANDLE);
}
