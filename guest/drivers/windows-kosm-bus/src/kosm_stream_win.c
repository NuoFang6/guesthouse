/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Kosm-Bus v1.0 Windows 11 ARM64 KMDF multiplexed byte-stream driver
 * (kosmstream.sys, binding to child PDO KOSMBUS\STREAM).
 *
 * Exposes 5 Win32 overlapped device interfaces backed directly by Normal
 * Write-Back cacheable BAR 4 SPSC byte-stream rings, matching Linux
 * /dev/kosm/{agent,clipboard,drop,vdec,apps}:
 *   Ch 0: \\.\KosmAgent     (stream_shm +0x000000 TX 512K / +0x084000 RX 512K, MSI-X 10)
 *   Ch 1: \\.\KosmClipboard (stream_shm +0x108000 TX   1M / +0x20C000 RX   1M, MSI-X 11)
 *   Ch 2: \\.\KosmDrop      (stream_shm +0x310000 TX 256K / +0x354000 RX   4M, MSI-X 12)
 *   Ch 3: \\.\KosmVdec      (vdec_shm   +0x000000 TX   2M / +0x204000 RX   1M, MSI-X 13)
 *   Ch 4: \\.\KosmApps      (stream_shm +0x758000 TX 512K / +0x7DC000 RX 512K, MSI-X 14)
 */

#include <initguid.h>
#include "kosmbus.h"
#include <wdmsec.h>

#define KOSM_STREAM_MAX_CHUNK (1024u * 1024u) /* 1 MiB per wrap-split transfer */

typedef struct _KOSM_STREAM_SPEC {
	PCSTR    Name;
	PCWSTR   DeviceName;
	PCWSTR   SymLinkName;
	uint32_t ChannelId;
	uint64_t Bar4Base;
	uint64_t TxRelOff;
	uint32_t TxDataSize;
	uint64_t RxRelOff;
	uint32_t RxDataSize;
	uint32_t MsixVec;
	uint32_t TxDbQueue;
	uint32_t RxDbQueue;
} KOSM_STREAM_SPEC;

static const KOSM_STREAM_SPEC KosmStreamSpecs[KOSM_STREAM_CH_COUNT] = {
	[KOSM_STREAM_CH_AGENT] = {
		"agent",
		KOSM_STREAM_DEV_AGENT,
		KOSM_STREAM_LNK_AGENT,
		KOSM_STREAM_CH_AGENT,
		KOSM_BUS_BAR4_STREAM_OFFSET,
		KOSM_STREAM_AGENT_TX_OFFSET,
		KOSM_STREAM_AGENT_TX_DATA_SIZE,
		KOSM_STREAM_AGENT_RX_OFFSET,
		KOSM_STREAM_AGENT_RX_DATA_SIZE,
		KOSM_BUS_MSIX_STREAM_AGENT,
		KOSM_STREAM_CH_AGENT * 2u,
		KOSM_STREAM_CH_AGENT * 2u + 1u
	},
	[KOSM_STREAM_CH_CLIPBOARD] = {
		"clipboard",
		KOSM_STREAM_DEV_CLIPBOARD,
		KOSM_STREAM_LNK_CLIPBOARD,
		KOSM_STREAM_CH_CLIPBOARD,
		KOSM_BUS_BAR4_STREAM_OFFSET,
		KOSM_STREAM_CLIPBOARD_TX_OFFSET,
		KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE,
		KOSM_STREAM_CLIPBOARD_RX_OFFSET,
		KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE,
		KOSM_BUS_MSIX_STREAM_CLIPBOARD,
		KOSM_STREAM_CH_CLIPBOARD * 2u,
		KOSM_STREAM_CH_CLIPBOARD * 2u + 1u
	},
	[KOSM_STREAM_CH_DROP] = {
		"drop",
		KOSM_STREAM_DEV_DROP,
		KOSM_STREAM_LNK_DROP,
		KOSM_STREAM_CH_DROP,
		KOSM_BUS_BAR4_STREAM_OFFSET,
		KOSM_STREAM_DROP_TX_OFFSET,
		KOSM_STREAM_DROP_TX_DATA_SIZE,
		KOSM_STREAM_DROP_RX_OFFSET,
		KOSM_STREAM_DROP_RX_DATA_SIZE,
		KOSM_BUS_MSIX_STREAM_DROP,
		KOSM_STREAM_CH_DROP * 2u,
		KOSM_STREAM_CH_DROP * 2u + 1u
	},
	[KOSM_STREAM_CH_VDEC] = {
		"vdec",
		KOSM_STREAM_DEV_VDEC,
		KOSM_STREAM_LNK_VDEC,
		KOSM_STREAM_CH_VDEC,
		KOSM_BUS_BAR4_VDEC_OFFSET,
		KOSM_STREAM_VDEC_TX_OFFSET,
		KOSM_STREAM_VDEC_TX_DATA_SIZE,
		KOSM_STREAM_VDEC_RX_OFFSET,
		KOSM_STREAM_VDEC_RX_DATA_SIZE,
		KOSM_BUS_MSIX_STREAM_VDEC,
		KOSM_STREAM_CH_VDEC * 2u,
		KOSM_STREAM_CH_VDEC * 2u + 1u
	},
	[KOSM_STREAM_CH_APPS] = {
		"apps",
		KOSM_STREAM_DEV_APPS,
		KOSM_STREAM_LNK_APPS,
		KOSM_STREAM_CH_APPS,
		KOSM_BUS_BAR4_STREAM_OFFSET,
		KOSM_STREAM_APPS_TX_OFFSET,
		KOSM_STREAM_APPS_TX_DATA_SIZE,
		KOSM_STREAM_APPS_RX_OFFSET,
		KOSM_STREAM_APPS_RX_DATA_SIZE,
		KOSM_BUS_MSIX_STREAM_APPS,
		KOSM_STREAM_CH_APPS * 2u,
		KOSM_STREAM_CH_APPS * 2u + 1u
	},
};

typedef struct _KOSM_STREAM_DEVICE_CONTEXT KOSM_STREAM_DEVICE_CONTEXT, *PKOSM_STREAM_DEVICE_CONTEXT;

typedef struct _KOSM_STREAM_CHANNEL {
	PKOSM_STREAM_DEVICE_CONTEXT Parent;
	const KOSM_STREAM_SPEC     *Spec;

	WDFDEVICE   ControlDevice;
	WDFQUEUE    DefaultQueue;
	WDFQUEUE    PendingReadQueue;
	WDFQUEUE    PendingWriteQueue;
	WDFSPINLOCK IoLock;

	/* BAR 4 SPSC TX (guest -> host) and RX (host -> guest) rings */
	struct kosm_ring_hdr *TxHdr;
	UCHAR                *TxData;
	uint32_t              TxSize;
	uint32_t              TxMask;
	uint64_t              TxRegionLen;

	struct kosm_ring_hdr *RxHdr;
	UCHAR                *RxData;
	uint32_t              RxSize;
	uint32_t              RxMask;
	uint64_t              RxRegionLen;

	ULONG         MsixVector;
	BOOLEAN       MsixRegistered;
	BOOLEAN       RingsReady;
	volatile LONG Opened;
	volatile LONG Disconnected;
	volatile LONG Epoch;
} KOSM_STREAM_CHANNEL, *PKOSM_STREAM_CHANNEL;

typedef struct _KOSM_STREAM_CTRL_CONTEXT {
	PKOSM_STREAM_CHANNEL Channel;
} KOSM_STREAM_CTRL_CONTEXT, *PKOSM_STREAM_CTRL_CONTEXT;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(KOSM_STREAM_CTRL_CONTEXT, KosmStreamGetCtrlContext)

struct _KOSM_STREAM_DEVICE_CONTEXT {
	WDFDEVICE                  Device;
	KOSMBUS_INTERFACE_STANDARD BusIf;
	BOOLEAN                    BusIfAcquired;
	BOOLEAN                    EpochRegistered;
	struct kosm_svc_desc       SvcDesc;
	KOSM_STREAM_CHANNEL        Channels[KOSM_STREAM_CH_COUNT];
};

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(KOSM_STREAM_DEVICE_CONTEXT, KosmStreamGetDeviceContext)

/* ------------------------------------------------------------------------
 * Ring Header Validation & Connection State Helpers
 * ------------------------------------------------------------------------ */

static VOID KosmStreamSetGuestConnected(PKOSM_STREAM_CHANNEL Ch, uint32_t Connected)
{
	KosmStoreRelease32(KosmRingSvcStateU32(Ch->TxHdr, KOSM_STREAM_STATE_GUEST_CONN_OFF),
			   Connected);
	KosmStoreRelease32(KosmRingSvcStateU32(Ch->RxHdr, KOSM_STREAM_STATE_GUEST_CONN_OFF),
			   Connected);
}

static BOOLEAN KosmStreamHostConnected(const KOSM_STREAM_CHANNEL *Ch)
{
	uint32_t txHc;
	uint32_t rxHc;

	/*
	 * Ch 2 (drop) operates in direct-SHM mode without a persistent host socket
	 * toggling HOST_CONN_OFF; keep reads waiting cleanly for MSI-X 12.
	 */
	if (Ch->Spec->ChannelId == KOSM_STREAM_CH_DROP &&
	    KosmReadOnce32(KosmRingSvcStateU32(Ch->RxHdr,
					       KOSM_STREAM_STATE_DIRECT_SHM_OFF)) != 0u) {
		return TRUE;
	}

	txHc = KosmLoadAcquire32(KosmRingSvcStateU32(Ch->TxHdr,
						     KOSM_STREAM_STATE_HOST_CONN_OFF));
	rxHc = KosmLoadAcquire32(KosmRingSvcStateU32(Ch->RxHdr,
						     KOSM_STREAM_STATE_HOST_CONN_OFF));
	return ((txHc | rxHc) != 0u) ? TRUE : FALSE;
}

static NTSTATUS KosmStreamValidateRing(struct kosm_ring_hdr *Hdr,
				       uint64_t RegionLen,
				       uint32_t ExpectedDataSize,
				       uint32_t *OutDataOff,
				       uint32_t *OutDataSize)
{
	uint32_t magic;
	uint32_t version;
	uint32_t svcId;
	uint32_t dataOff;
	uint32_t dataSize;

	magic = KosmLoadAcquire32(&Hdr->magic);
	if (magic == 0u)
		return STATUS_DEVICE_NOT_READY;
	if (magic != KOSM_BUS_RING_MAGIC)
		return STATUS_DEVICE_DATA_ERROR;

	version = KosmReadOnce32(&Hdr->version);
	svcId = KosmReadOnce32(&Hdr->service_id);
	dataOff = KosmReadOnce32(&Hdr->data_offset);
	dataSize = KosmReadOnce32(&Hdr->data_size);

	if (version != KOSM_BUS_RING_VERSION || svcId != KOSM_BUS_SVC_STREAM)
		return STATUS_DEVICE_DATA_ERROR;

	if (dataOff < sizeof(struct kosm_ring_hdr) ||
	    dataSize == 0u ||
	    dataSize > ExpectedDataSize ||
	    !KosmIsPowerOfTwo(dataSize) ||
	    (uint64_t)dataOff + (uint64_t)dataSize > RegionLen) {
		return STATUS_DEVICE_DATA_ERROR;
	}

	*OutDataOff = dataOff;
	*OutDataSize = dataSize;
	return STATUS_SUCCESS;
}

static NTSTATUS KosmStreamCheckRings(PKOSM_STREAM_CHANNEL Ch)
{
	uint32_t txOff = 0u;
	uint32_t txSize = 0u;
	uint32_t rxOff = 0u;
	uint32_t rxSize = 0u;
	NTSTATUS status;

	if (Ch->RingsReady)
		return STATUS_SUCCESS;
	if (!Ch->TxHdr || !Ch->RxHdr)
		return STATUS_NO_SUCH_DEVICE;

	status = KosmStreamValidateRing(Ch->TxHdr, Ch->TxRegionLen,
					Ch->Spec->TxDataSize, &txOff, &txSize);
	if (!NT_SUCCESS(status))
		return status;

	status = KosmStreamValidateRing(Ch->RxHdr, Ch->RxRegionLen,
					Ch->Spec->RxDataSize, &rxOff, &rxSize);
	if (!NT_SUCCESS(status))
		return status;

	Ch->TxData = (UCHAR *)Ch->TxHdr + txOff;
	Ch->TxSize = txSize;
	Ch->TxMask = txSize - 1u;

	Ch->RxData = (UCHAR *)Ch->RxHdr + rxOff;
	Ch->RxSize = rxSize;
	Ch->RxMask = rxSize - 1u;

	Ch->RingsReady = TRUE;
	return STATUS_SUCCESS;
}

static VOID KosmStreamRingDoorbell(PKOSM_STREAM_CHANNEL Ch, uint32_t QueueId)
{
	PKOSM_STREAM_DEVICE_CONTEXT parent = Ch->Parent;

	if (parent && parent->BusIfAcquired) {
		parent->BusIf.RingDoorbell(parent->BusIf.InterfaceHeader.Context,
					   KOSM_BUS_SVC_STREAM, QueueId, 1u);
	}
}

/* ------------------------------------------------------------------------
 * Non-Blocking Ring Read / Write Execution & Pending Request Drainage
 * ------------------------------------------------------------------------ */

static BOOLEAN KosmStreamProcessReadRequest(PKOSM_STREAM_CHANNEL Ch,
					    WDFREQUEST Request,
					    SIZE_T Length,
					    BOOLEAN AllowPark)
{
	PVOID outBuf = NULL;
	SIZE_T outLen = 0;
	NTSTATUS status;
	ULONG_PTR info = 0;
	BOOLEAN completeNow = FALSE;
	BOOLEAN parkNow = FALSE;

	if (Length == 0) {
		WdfRequestCompleteWithInformation(Request, STATUS_SUCCESS, 0);
		return TRUE;
	}

	status = WdfRequestRetrieveOutputBuffer(Request, 1, &outBuf, &outLen);
	if (!NT_SUCCESS(status)) {
		WdfRequestComplete(Request, status);
		return TRUE;
	}
	if (outLen > Length)
		outLen = Length;

	WdfSpinLockAcquire(Ch->IoLock);

	if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) != 0 ||
	    !Ch->RxHdr || !Ch->TxHdr) {
		status = STATUS_DEVICE_REMOVED;
		completeNow = TRUE;
	} else {
		struct kosm_ring_hdr *rxHdr = Ch->RxHdr;
		uint64_t head = KosmLoadAcquire64(&rxHdr->head);
		uint64_t tail = KosmReadOnce64(&rxHdr->tail);
		uint64_t avail = KosmRingAvailable(head, tail);

		if (avail > (uint64_t)Ch->RxSize) {
			KosmStoreRelease64(&rxHdr->tail, head);
			status = STATUS_IO_DEVICE_ERROR;
			completeNow = TRUE;
		} else if (avail > 0ULL) {
			SIZE_T toRead = outLen;

			if ((uint64_t)toRead > avail)
				toRead = (SIZE_T)avail;
			if (toRead > KOSM_STREAM_MAX_CHUNK)
				toRead = KOSM_STREAM_MAX_CHUNK;

			KosmRingByteRead(Ch->RxData, Ch->RxSize, Ch->RxMask,
					 &tail, (UCHAR *)outBuf, toRead);
			KosmWriteOnce32(&rxHdr->cons_sleeping, 0u);
			KosmStoreRelease64(&rxHdr->tail, tail);
			KosmMb();

			if (KosmReadOnce32(&rxHdr->prod_sleeping) != 0u)
				KosmStreamRingDoorbell(Ch, Ch->Spec->RxDbQueue);

			status = STATUS_SUCCESS;
			info = (ULONG_PTR)toRead;
			completeNow = TRUE;
		} else if (!KosmStreamHostConnected(Ch)) {
			KosmMb();
			if (KosmLoadAcquire64(&rxHdr->head) == tail) {
				status = STATUS_SUCCESS;
				info = 0; /* Clean EOF on host disconnect */
				completeNow = TRUE;
			}
		} else if (AllowPark) {
			KosmWriteOnce32(&rxHdr->cons_sleeping, 1u);
			KosmStoreRelease32(&rxHdr->irq_state, KOSM_IRQ_ARMED);
			KosmMb();

			if (KosmLoadAcquire64(&rxHdr->head) != tail ||
			    !KosmStreamHostConnected(Ch)) {
				KosmWriteOnce32(&rxHdr->cons_sleeping, 0u);
			} else {
				status = WdfRequestForwardToIoQueue(Request,
								    Ch->PendingReadQueue);
				if (NT_SUCCESS(status)) {
					parkNow = TRUE;
				} else {
					KosmWriteOnce32(&rxHdr->cons_sleeping, 0u);
					completeNow = TRUE;
				}
			}
		}
	}

	WdfSpinLockRelease(Ch->IoLock);

	if (completeNow) {
		WdfRequestCompleteWithInformation(Request, status, info);
		return TRUE;
	}
	return parkNow;
}

static BOOLEAN KosmStreamProcessWriteRequest(PKOSM_STREAM_CHANNEL Ch,
					     WDFREQUEST Request,
					     SIZE_T Length,
					     BOOLEAN AllowPark)
{
	PVOID inBuf = NULL;
	SIZE_T inLen = 0;
	NTSTATUS status;
	ULONG_PTR info = 0;
	BOOLEAN completeNow = FALSE;
	BOOLEAN parkNow = FALSE;

	if (Length == 0) {
		WdfRequestCompleteWithInformation(Request, STATUS_SUCCESS, 0);
		return TRUE;
	}

	status = WdfRequestRetrieveInputBuffer(Request, 1, &inBuf, &inLen);
	if (!NT_SUCCESS(status)) {
		WdfRequestComplete(Request, status);
		return TRUE;
	}
	if (inLen > Length)
		inLen = Length;

	WdfSpinLockAcquire(Ch->IoLock);

	if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) != 0 ||
	    !Ch->TxHdr || !Ch->RxHdr) {
		status = STATUS_DEVICE_REMOVED;
		completeNow = TRUE;
	} else if (!KosmStreamHostConnected(Ch)) {
		status = STATUS_PIPE_BROKEN;
		completeNow = TRUE;
	} else {
		struct kosm_ring_hdr *txHdr = Ch->TxHdr;
		uint64_t head = KosmReadOnce64(&txHdr->head);
		uint64_t tail = KosmLoadAcquire64(&txHdr->tail);
		uint64_t used = head - tail;

		if (used > (uint64_t)Ch->TxSize) {
			status = STATUS_IO_DEVICE_ERROR;
			completeNow = TRUE;
		} else {
			uint64_t freeBytes = (uint64_t)Ch->TxSize - used;

			if (freeBytes > 0ULL) {
				SIZE_T chunk = inLen;

				if ((uint64_t)chunk > freeBytes)
					chunk = (SIZE_T)freeBytes;
				if (chunk > KOSM_STREAM_MAX_CHUNK)
					chunk = KOSM_STREAM_MAX_CHUNK;

				KosmRingByteWrite(Ch->TxData, Ch->TxSize, Ch->TxMask,
						  &head, (const UCHAR *)inBuf, chunk);

				if (KosmReadOnce32(&txHdr->prod_sleeping) != 0u)
					KosmWriteOnce32(&txHdr->prod_sleeping, 0u);

				KosmStoreRelease64(&txHdr->head, head);
				KosmMb();

				if (KosmReadOnce32(&txHdr->cons_sleeping) != 0u) {
					KosmStreamRingDoorbell(Ch, Ch->Spec->TxDbQueue);
					KosmWriteOnce64(&txHdr->prod_kicks,
							KosmReadOnce64(&txHdr->prod_kicks) + 1ULL);
				}

				status = STATUS_SUCCESS;
				info = (ULONG_PTR)chunk;
				completeNow = TRUE;
			} else if (AllowPark) {
				KosmWriteOnce64(&txHdr->prod_full,
						KosmReadOnce64(&txHdr->prod_full) + 1ULL);
				KosmWriteOnce32(&txHdr->prod_sleeping, 1u);
				KosmStoreRelease32(&txHdr->irq_state, KOSM_IRQ_ARMED);
				KosmMb();

				if ((head - KosmLoadAcquire64(&txHdr->tail)) < (uint64_t)Ch->TxSize ||
				    !KosmStreamHostConnected(Ch)) {
					KosmWriteOnce32(&txHdr->prod_sleeping, 0u);
				} else {
					if (KosmReadOnce32(&txHdr->cons_sleeping) != 0u)
						KosmStreamRingDoorbell(Ch, Ch->Spec->TxDbQueue);

					status = WdfRequestForwardToIoQueue(
						Request, Ch->PendingWriteQueue);
					if (NT_SUCCESS(status)) {
						parkNow = TRUE;
					} else {
						KosmWriteOnce32(&txHdr->prod_sleeping, 0u);
						completeNow = TRUE;
					}
				}
			}
		}
	}

	WdfSpinLockRelease(Ch->IoLock);

	if (completeNow) {
		WdfRequestCompleteWithInformation(Request, status, info);
		return TRUE;
	}
	return parkNow;
}

static VOID KosmStreamDrainPendingQueues(PKOSM_STREAM_CHANNEL Ch)
{
	WDFREQUEST req;
	NTSTATUS status;

	/* Drain parked overlapped read requests while RX ring has bytes or host closed */
	for (;;) {
		PVOID buf = NULL;
		SIZE_T len = 0;

		if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) == 0 &&
		    Ch->RxHdr && Ch->TxHdr &&
		    KosmLoadAcquire64(&Ch->RxHdr->head) == KosmReadOnce64(&Ch->RxHdr->tail) &&
		    KosmStreamHostConnected(Ch)) {
			break;
		}

		status = WdfIoQueueRetrieveNextRequest(Ch->PendingReadQueue, &req);
		if (!NT_SUCCESS(status))
			break;

		status = WdfRequestRetrieveOutputBuffer(req, 1, &buf, &len);
		if (!NT_SUCCESS(status)) {
			WdfRequestComplete(req, status);
			continue;
		}

		if (!KosmStreamProcessReadRequest(Ch, req, len, TRUE)) {
			if (!KosmStreamProcessReadRequest(Ch, req, len, TRUE)) {
				WdfRequestCompleteWithInformation(req, STATUS_DEVICE_BUSY, 0);
				break;
			}
		}
	}

	/* Drain parked overlapped write requests while TX ring has space or host closed */
	for (;;) {
		PVOID buf = NULL;
		SIZE_T len = 0;

		if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) == 0 &&
		    Ch->TxHdr && Ch->RxHdr &&
		    (KosmReadOnce64(&Ch->TxHdr->head) - KosmLoadAcquire64(&Ch->TxHdr->tail)) >=
			    (uint64_t)Ch->TxSize &&
		    KosmStreamHostConnected(Ch)) {
			break;
		}

		status = WdfIoQueueRetrieveNextRequest(Ch->PendingWriteQueue, &req);
		if (!NT_SUCCESS(status))
			break;

		status = WdfRequestRetrieveInputBuffer(req, 1, &buf, &len);
		if (!NT_SUCCESS(status)) {
			WdfRequestComplete(req, status);
			continue;
		}

		if (!KosmStreamProcessWriteRequest(Ch, req, len, TRUE)) {
			if (!KosmStreamProcessWriteRequest(Ch, req, len, TRUE)) {
				WdfRequestCompleteWithInformation(req, STATUS_DEVICE_BUSY, 0);
				break;
			}
		}
	}
}

/* ------------------------------------------------------------------------
 * MSI-X Vector 10..14 DPC & Host Epoch Callbacks
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmStreamMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_STREAM_CHANNEL ch = (PKOSM_STREAM_CHANNEL)Context;

	UNREFERENCED_PARAMETER(Vector);

	if (ch->RxHdr)
		KosmStoreRelease32(&ch->RxHdr->irq_state, KOSM_IRQ_ARMED);
	if (ch->TxHdr)
		KosmStoreRelease32(&ch->TxHdr->irq_state, KOSM_IRQ_ARMED);
	KosmMb();

	KosmStreamDrainPendingQueues(ch);
}

static VOID NTAPI KosmStreamOnEpoch(_In_ PVOID Context, _In_ ULONG NewEpoch)
{
	PKOSM_STREAM_DEVICE_CONTEXT devCtx = (PKOSM_STREAM_DEVICE_CONTEXT)Context;
	ULONG i;

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		PKOSM_STREAM_CHANNEL ch = &devCtx->Channels[i];

		InterlockedExchange(&ch->Epoch, (LONG)NewEpoch);
		KosmStreamDrainPendingQueues(ch);
	}
}

/* ------------------------------------------------------------------------
 * KMDF File & Overlapped I/O Queue Callbacks
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmStreamEvtFileCreate(
	_In_ WDFDEVICE Device,
	_In_ WDFREQUEST Request,
	_In_ WDFFILEOBJECT FileObject)
{
	PKOSM_STREAM_CTRL_CONTEXT ctrlCtx = KosmStreamGetCtrlContext(Device);
	PKOSM_STREAM_CHANNEL ch = ctrlCtx->Channel;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(FileObject);

	if (InterlockedCompareExchange(&ch->Opened, 1, 0) != 0) {
		WdfRequestComplete(Request, STATUS_DEVICE_BUSY);
		return;
	}

	WdfSpinLockAcquire(ch->IoLock);
	if (InterlockedCompareExchange(&ch->Disconnected, 0, 0) != 0 ||
	    !ch->TxHdr || !ch->RxHdr) {
		status = STATUS_NO_SUCH_DEVICE;
	} else {
		status = KosmStreamCheckRings(ch);
		if (NT_SUCCESS(status)) {
			KosmStreamSetGuestConnected(ch, 1u);
			KosmWriteOnce32(&ch->TxHdr->prod_sleeping, 0u);
			KosmWriteOnce32(&ch->RxHdr->cons_sleeping, 0u);
			KosmStoreRelease32(&ch->RxHdr->irq_state, KOSM_IRQ_ARMED);
			KosmStoreRelease32(&ch->TxHdr->irq_state, KOSM_IRQ_ARMED);
			KosmMb();
			KosmStreamRingDoorbell(ch, ch->Spec->TxDbQueue);
		}
	}
	WdfSpinLockRelease(ch->IoLock);

	if (!NT_SUCCESS(status))
		InterlockedExchange(&ch->Opened, 0);

	WdfRequestComplete(Request, status);
}

static VOID NTAPI KosmStreamEvtFileClose(_In_ WDFFILEOBJECT FileObject)
{
	WDFDEVICE device = WdfFileObjectGetDevice(FileObject);
	PKOSM_STREAM_CTRL_CONTEXT ctrlCtx = KosmStreamGetCtrlContext(device);
	PKOSM_STREAM_CHANNEL ch = ctrlCtx->Channel;

	WdfSpinLockAcquire(ch->IoLock);
	if (InterlockedCompareExchange(&ch->Disconnected, 0, 0) == 0 &&
	    ch->TxHdr && ch->RxHdr) {
		KosmWriteOnce32(&ch->TxHdr->prod_sleeping, 0u);
		KosmWriteOnce32(&ch->RxHdr->cons_sleeping, 0u);
		KosmStreamSetGuestConnected(ch, 0u);
		KosmMb();
		KosmStreamRingDoorbell(ch, ch->Spec->TxDbQueue);
	}
	WdfSpinLockRelease(ch->IoLock);

	InterlockedExchange(&ch->Opened, 0);
}

static VOID NTAPI KosmStreamEvtIoRead(
	_In_ WDFQUEUE Queue,
	_In_ WDFREQUEST Request,
	_In_ SIZE_T Length)
{
	WDFDEVICE device = WdfIoQueueGetDevice(Queue);
	PKOSM_STREAM_CHANNEL ch = KosmStreamGetCtrlContext(device)->Channel;
	ULONG attempt;

	for (attempt = 0; attempt < 2u; attempt++) {
		if (KosmStreamProcessReadRequest(ch, Request, Length, TRUE))
			return;
	}
	WdfRequestCompleteWithInformation(Request, STATUS_DEVICE_BUSY, 0);
}

static VOID NTAPI KosmStreamEvtIoWrite(
	_In_ WDFQUEUE Queue,
	_In_ WDFREQUEST Request,
	_In_ SIZE_T Length)
{
	WDFDEVICE device = WdfIoQueueGetDevice(Queue);
	PKOSM_STREAM_CHANNEL ch = KosmStreamGetCtrlContext(device)->Channel;
	ULONG attempt;

	for (attempt = 0; attempt < 2u; attempt++) {
		if (KosmStreamProcessWriteRequest(ch, Request, Length, TRUE))
			return;
	}
	WdfRequestCompleteWithInformation(Request, STATUS_DEVICE_BUSY, 0);
}

static VOID NTAPI KosmStreamEvtIoDeviceControl(
	_In_ WDFQUEUE Queue,
	_In_ WDFREQUEST Request,
	_In_ SIZE_T OutputBufferLength,
	_In_ SIZE_T InputBufferLength,
	_In_ ULONG IoControlCode)
{
	WDFDEVICE device = WdfIoQueueGetDevice(Queue);
	PKOSM_STREAM_CHANNEL ch = KosmStreamGetCtrlContext(device)->Channel;
	PKOSM_STREAM_CHANNEL_INFO infoOut = NULL;
	SIZE_T outLen = 0;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(InputBufferLength);

	if (IoControlCode != IOCTL_KOSM_STREAM_GET_INFO) {
		WdfRequestComplete(Request, STATUS_INVALID_DEVICE_REQUEST);
		return;
	}
	if (OutputBufferLength < sizeof(KOSM_STREAM_CHANNEL_INFO)) {
		WdfRequestComplete(Request, STATUS_BUFFER_TOO_SMALL);
		return;
	}

	status = WdfRequestRetrieveOutputBuffer(Request,
						sizeof(KOSM_STREAM_CHANNEL_INFO),
						(PVOID *)&infoOut, &outLen);
	if (!NT_SUCCESS(status)) {
		WdfRequestComplete(Request, status);
		return;
	}

	WdfSpinLockAcquire(ch->IoLock);
	RtlZeroMemory(infoOut, sizeof(*infoOut));
	infoOut->ChannelId = ch->Spec->ChannelId;
	infoOut->TxRingSize = ch->TxSize;
	infoOut->RxRingSize = ch->RxSize;
	infoOut->Epoch = (uint32_t)InterlockedCompareExchange(&ch->Epoch, 0, 0);
	if (ch->TxHdr && ch->RxHdr) {
		infoOut->HostConnected = KosmStreamHostConnected(ch) ? 1u : 0u;
		infoOut->DirectShm = KosmReadOnce32(
			KosmRingSvcStateU32(ch->RxHdr, KOSM_STREAM_STATE_DIRECT_SHM_OFF));
		infoOut->TxPendingBytes =
			KosmReadOnce64(&ch->TxHdr->head) -
			KosmLoadAcquire64(&ch->TxHdr->tail);
		infoOut->RxAvailableBytes =
			KosmLoadAcquire64(&ch->RxHdr->head) -
			KosmReadOnce64(&ch->RxHdr->tail);
	}
	WdfSpinLockRelease(ch->IoLock);

	WdfRequestCompleteWithInformation(Request, STATUS_SUCCESS,
					  sizeof(KOSM_STREAM_CHANNEL_INFO));
}

/* ------------------------------------------------------------------------
 * Channel Control Device Creation & Teardown
 * ------------------------------------------------------------------------ */

static NTSTATUS KosmStreamCreateChannelDevice(PKOSM_STREAM_DEVICE_CONTEXT DevCtx,
					      PKOSM_STREAM_CHANNEL Ch)
{
	WDFDRIVER driver = WdfDeviceGetDriver(DevCtx->Device);
	PWDFDEVICE_INIT devInit;
	UNICODE_STRING devName;
	UNICODE_STRING symLink;
	WDF_FILEOBJECT_CONFIG fileCfg;
	WDF_OBJECT_ATTRIBUTES attrs;
	WDF_IO_QUEUE_CONFIG queueCfg;
	WDFDEVICE ctrlDev = NULL;
	NTSTATUS status;

	devInit = WdfControlDeviceInitAllocate(
		driver, &SDDL_DEVOBJ_SYS_ALL_ADM_RWX_WORLD_RW_RES_R);
	if (!devInit)
		return STATUS_INSUFFICIENT_RESOURCES;

	WdfDeviceInitSetDeviceType(devInit, FILE_DEVICE_UNKNOWN);
	WdfDeviceInitSetIoType(devInit, WdfDeviceIoBuffered);
	WdfDeviceInitSetExclusive(devInit, TRUE);

	RtlInitUnicodeString(&devName, Ch->Spec->DeviceName);
	status = WdfDeviceInitAssignName(devInit, &devName);
	if (!NT_SUCCESS(status)) {
		WdfDeviceInitFree(devInit);
		return status;
	}

	WDF_FILEOBJECT_CONFIG_INIT(&fileCfg,
				   KosmStreamEvtFileCreate,
				   KosmStreamEvtFileClose,
				   NULL);
	WdfDeviceInitSetFileObjectConfig(devInit, &fileCfg, WDF_NO_OBJECT_ATTRIBUTES);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_STREAM_CTRL_CONTEXT);
	status = WdfDeviceCreate(&devInit, &attrs, &ctrlDev);
	if (!NT_SUCCESS(status))
		return status;

	KosmStreamGetCtrlContext(ctrlDev)->Channel = Ch;
	Ch->ControlDevice = ctrlDev;

	WDF_OBJECT_ATTRIBUTES_INIT(&attrs);
	attrs.ParentObject = ctrlDev;
	status = WdfSpinLockCreate(&attrs, &Ch->IoLock);
	if (!NT_SUCCESS(status))
		goto err_delete;

	/* Default parallel queue for overlapped ReadFile / WriteFile / DeviceIoControl */
	WDF_IO_QUEUE_CONFIG_INIT_DEFAULT_QUEUE(&queueCfg, WdfIoQueueDispatchParallel);
	queueCfg.PowerManaged = WdfFalse;
	queueCfg.EvtIoRead = KosmStreamEvtIoRead;
	queueCfg.EvtIoWrite = KosmStreamEvtIoWrite;
	queueCfg.EvtIoDeviceControl = KosmStreamEvtIoDeviceControl;
	status = WdfIoQueueCreate(ctrlDev, &queueCfg, WDF_NO_OBJECT_ATTRIBUTES,
				  &Ch->DefaultQueue);
	if (!NT_SUCCESS(status))
		goto err_delete;

	/* Manual queues for parked overlapped reads and writes (supports CancelIoEx) */
	WDF_IO_QUEUE_CONFIG_INIT(&queueCfg, WdfIoQueueDispatchManual);
	queueCfg.PowerManaged = WdfFalse;
	status = WdfIoQueueCreate(ctrlDev, &queueCfg, WDF_NO_OBJECT_ATTRIBUTES,
				  &Ch->PendingReadQueue);
	if (!NT_SUCCESS(status))
		goto err_delete;

	WDF_IO_QUEUE_CONFIG_INIT(&queueCfg, WdfIoQueueDispatchManual);
	queueCfg.PowerManaged = WdfFalse;
	status = WdfIoQueueCreate(ctrlDev, &queueCfg, WDF_NO_OBJECT_ATTRIBUTES,
				  &Ch->PendingWriteQueue);
	if (!NT_SUCCESS(status))
		goto err_delete;

	RtlInitUnicodeString(&symLink, Ch->Spec->SymLinkName);
	status = WdfDeviceCreateSymbolicLink(ctrlDev, &symLink);
	if (!NT_SUCCESS(status))
		goto err_delete;

	WdfControlFinishInitializing(ctrlDev);
	return STATUS_SUCCESS;

err_delete:
	WdfObjectDelete(ctrlDev);
	Ch->ControlDevice = NULL;
	return status;
}

static VOID KosmStreamTeardownChannels(PKOSM_STREAM_DEVICE_CONTEXT DevCtx)
{
	ULONG i;

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		PKOSM_STREAM_CHANNEL ch = &DevCtx->Channels[i];

		InterlockedExchange(&ch->Disconnected, 1);

		if (ch->MsixRegistered && DevCtx->BusIfAcquired) {
			DevCtx->BusIf.UnregisterMsixHandler(
				DevCtx->BusIf.InterfaceHeader.Context,
				ch->MsixVector);
			ch->MsixRegistered = FALSE;
		}

		if (ch->TxHdr && ch->RxHdr) {
			KosmWriteOnce32(&ch->TxHdr->irq_state, KOSM_IRQ_FIRED);
			KosmWriteOnce32(&ch->RxHdr->irq_state, KOSM_IRQ_FIRED);
			KosmStreamSetGuestConnected(ch, 0u);
			KosmMb();
		}
	}

	/* Wait for any already-running MSI-X/epoch DPCs before purging/deleting control devices */
	KeFlushQueuedDpcs();

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		PKOSM_STREAM_CHANNEL ch = &DevCtx->Channels[i];

		if (ch->DefaultQueue) {
			WdfIoQueuePurgeSynchronously(ch->DefaultQueue);
			ch->DefaultQueue = NULL;
		}
		if (ch->PendingReadQueue) {
			WdfIoQueuePurgeSynchronously(ch->PendingReadQueue);
			ch->PendingReadQueue = NULL;
		}
		if (ch->PendingWriteQueue) {
			WdfIoQueuePurgeSynchronously(ch->PendingWriteQueue);
			ch->PendingWriteQueue = NULL;
		}

		if (ch->ControlDevice) {
			WdfObjectDelete(ch->ControlDevice);
			ch->ControlDevice = NULL;
		}
		ch->IoLock = NULL;

		ch->TxHdr = NULL;
		ch->TxData = NULL;
		ch->RxHdr = NULL;
		ch->RxData = NULL;
		ch->RingsReady = FALSE;
	}
}

/* ------------------------------------------------------------------------
 * KMDF PnP Lifecycle for KOSMBUS\STREAM Child FDO
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmStreamEvtDevicePrepareHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesRaw,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_STREAM_DEVICE_CONTEXT devCtx = KosmStreamGetDeviceContext(Device);
	ULONG i;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(ResourcesRaw);
	UNREFERENCED_PARAMETER(ResourcesTranslated);

	status = WdfFdoQueryForInterface(Device,
					 &GUID_KOSMBUS_INTERFACE_STANDARD,
					 (PINTERFACE)&devCtx->BusIf,
					 sizeof(devCtx->BusIf),
					 KOSMBUS_INTERFACE_VERSION,
					 NULL);
	if (!NT_SUCCESS(status))
		return status;
	devCtx->BusIfAcquired = TRUE;

	status = devCtx->BusIf.GetServiceDesc(devCtx->BusIf.InterfaceHeader.Context,
					      KOSM_BUS_SVC_STREAM, &devCtx->SvcDesc);
	if (!NT_SUCCESS(status))
		return status;

	status = devCtx->BusIf.RegisterEpochCallback(
		devCtx->BusIf.InterfaceHeader.Context,
		KOSM_BUS_SVC_STREAM, KosmStreamOnEpoch, devCtx);
	if (!NT_SUCCESS(status))
		return status;
	devCtx->EpochRegistered = TRUE;

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		PKOSM_STREAM_CHANNEL ch = &devCtx->Channels[i];
		const KOSM_STREAM_SPEC *spec = &KosmStreamSpecs[i];
		uint64_t txOff = spec->Bar4Base + spec->TxRelOff;
		uint64_t rxOff = spec->Bar4Base + spec->RxRelOff;
		NTSTATUS ringStatus;

		RtlZeroMemory(ch, sizeof(*ch));
		ch->Parent = devCtx;
		ch->Spec = spec;
		ch->TxRegionLen = KOSM_STREAM_RING_DATA_OFFSET + (uint64_t)spec->TxDataSize;
		ch->RxRegionLen = KOSM_STREAM_RING_DATA_OFFSET + (uint64_t)spec->RxDataSize;

		ch->TxHdr = (struct kosm_ring_hdr *)devCtx->BusIf.GetBar4Va(
			devCtx->BusIf.InterfaceHeader.Context, txOff, ch->TxRegionLen);
		ch->RxHdr = (struct kosm_ring_hdr *)devCtx->BusIf.GetBar4Va(
			devCtx->BusIf.InterfaceHeader.Context, rxOff, ch->RxRegionLen);
		if (!ch->TxHdr || !ch->RxHdr) {
			status = STATUS_NO_SUCH_DEVICE;
			goto err_teardown;
		}

		ch->TxData = (UCHAR *)ch->TxHdr + KOSM_STREAM_RING_DATA_OFFSET;
		ch->TxSize = spec->TxDataSize;
		ch->TxMask = spec->TxDataSize - 1u;
		ch->RxData = (UCHAR *)ch->RxHdr + KOSM_STREAM_RING_DATA_OFFSET;
		ch->RxSize = spec->RxDataSize;
		ch->RxMask = spec->RxDataSize - 1u;

		ringStatus = KosmStreamCheckRings(ch);
		if (!NT_SUCCESS(ringStatus) && ringStatus != STATUS_DEVICE_NOT_READY) {
			status = ringStatus;
			goto err_teardown;
		}

		status = KosmStreamCreateChannelDevice(devCtx, ch);
		if (!NT_SUCCESS(status))
			goto err_teardown;

		ch->MsixVector = (devCtx->SvcDesc.msix_count >= KOSM_STREAM_CH_COUNT) ?
				 ((ULONG)devCtx->SvcDesc.msix_base + i) : spec->MsixVec;

		status = devCtx->BusIf.RegisterMsixHandler(
			devCtx->BusIf.InterfaceHeader.Context,
			ch->MsixVector, NULL, KosmStreamMsixDpc, ch);
		if (!NT_SUCCESS(status))
			goto err_teardown;
		ch->MsixRegistered = TRUE;

		DbgPrint("kosmstream: channel %s ready (tx=%uK rx=%uK msix=%u db=%u/%u)\n",
			 spec->Name,
			 (unsigned int)(ch->TxSize >> 10),
			 (unsigned int)(ch->RxSize >> 10),
			 (unsigned int)ch->MsixVector,
			 (unsigned int)spec->TxDbQueue,
			 (unsigned int)spec->RxDbQueue);
	}

	return STATUS_SUCCESS;

err_teardown:
	KosmStreamTeardownChannels(devCtx);
	if (devCtx->EpochRegistered) {
		devCtx->BusIf.UnregisterEpochCallback(
			devCtx->BusIf.InterfaceHeader.Context,
			KOSM_BUS_SVC_STREAM);
		devCtx->EpochRegistered = FALSE;
	}
	return status;
}

static NTSTATUS NTAPI KosmStreamEvtDeviceReleaseHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_STREAM_DEVICE_CONTEXT devCtx = KosmStreamGetDeviceContext(Device);

	UNREFERENCED_PARAMETER(ResourcesTranslated);

	if (devCtx->EpochRegistered && devCtx->BusIfAcquired) {
		devCtx->BusIf.UnregisterEpochCallback(
			devCtx->BusIf.InterfaceHeader.Context,
			KOSM_BUS_SVC_STREAM);
		devCtx->EpochRegistered = FALSE;
	}

	KosmStreamTeardownChannels(devCtx);

	if (devCtx->BusIfAcquired) {
		devCtx->BusIf.InterfaceHeader.InterfaceDereference(
			devCtx->BusIf.InterfaceHeader.Context);
		devCtx->BusIfAcquired = FALSE;
	}
	return STATUS_SUCCESS;
}

static VOID NTAPI KosmStreamEvtDeviceContextCleanup(_In_ WDFOBJECT DeviceObject)
{
	PKOSM_STREAM_DEVICE_CONTEXT devCtx =
		KosmStreamGetDeviceContext((WDFDEVICE)DeviceObject);

	if (devCtx)
		KosmStreamTeardownChannels(devCtx);
}

static NTSTATUS NTAPI KosmStreamEvtDeviceAdd(
	_In_ WDFDRIVER Driver,
	_Inout_ PWDFDEVICE_INIT DeviceInit)
{
	WDF_PNPPOWER_EVENT_CALLBACKS pnpCallbacks;
	WDF_OBJECT_ATTRIBUTES attrs;
	WDFDEVICE device;
	PKOSM_STREAM_DEVICE_CONTEXT devCtx;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Driver);

	WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpCallbacks);
	pnpCallbacks.EvtDevicePrepareHardware = KosmStreamEvtDevicePrepareHardware;
	pnpCallbacks.EvtDeviceReleaseHardware = KosmStreamEvtDeviceReleaseHardware;
	WdfDeviceInitSetPnpPowerEventCallbacks(DeviceInit, &pnpCallbacks);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_STREAM_DEVICE_CONTEXT);
	attrs.EvtCleanupCallback = KosmStreamEvtDeviceContextCleanup;
	status = WdfDeviceCreate(&DeviceInit, &attrs, &device);
	if (!NT_SUCCESS(status))
		return status;

	devCtx = KosmStreamGetDeviceContext(device);
	RtlZeroMemory(devCtx, sizeof(*devCtx));
	devCtx->Device = device;

	status = WdfDeviceCreateDeviceInterface(device, &GUID_DEVINTERFACE_KOSM_STREAM, NULL);
	if (!NT_SUCCESS(status))
		return status;

	return STATUS_SUCCESS;
}

NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath)
{
	WDF_DRIVER_CONFIG config;

	WDF_DRIVER_CONFIG_INIT(&config, KosmStreamEvtDeviceAdd);
	config.DriverPoolTag = KOSMBUS_POOL_TAG_STREAM;

	return WdfDriverCreate(DriverObject,
			       RegistryPath,
			       WDF_NO_OBJECT_ATTRIBUTES,
			       &config,
			       WDF_NO_HANDLE);
}
