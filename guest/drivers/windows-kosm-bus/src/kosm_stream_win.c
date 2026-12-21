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
	PCWSTR   CompatSymLinkName;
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
		KOSM_STREAM_COMPAT_AGENT,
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
		KOSM_STREAM_COMPAT_CLIPBOARD,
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
		KOSM_STREAM_COMPAT_DROP,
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
		KOSM_STREAM_COMPAT_VDEC,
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
		KOSM_STREAM_COMPAT_APPS,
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
	BOOLEAN       CompatSymLinkCreated;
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

#include "kosm_stream_win_io.h"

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

	if (Ch->Spec->CompatSymLinkName) {
		UNICODE_STRING compatLink;
		NTSTATUS compatStatus;

		RtlInitUnicodeString(&compatLink, Ch->Spec->CompatSymLinkName);
		compatStatus = IoCreateSymbolicLink(&compatLink, &devName);
		if (NT_SUCCESS(compatStatus)) {
			Ch->CompatSymLinkCreated = TRUE;
		} else if (compatStatus == STATUS_OBJECT_NAME_COLLISION) {
			DbgPrint("kosmstream: compat symlink %wZ already exists; keeping %wZ\n",
				 &compatLink, &symLink);
		} else {
			DbgPrint("kosmstream: compat symlink %wZ failed (0x%08x)\n",
				 &compatLink, compatStatus);
		}
	}

	WdfControlFinishInitializing(ctrlDev);
	return STATUS_SUCCESS;

err_delete:
	if (Ch->CompatSymLinkCreated && Ch->Spec->CompatSymLinkName) {
		UNICODE_STRING compatLink;

		RtlInitUnicodeString(&compatLink, Ch->Spec->CompatSymLinkName);
		(void)IoDeleteSymbolicLink(&compatLink);
		Ch->CompatSymLinkCreated = FALSE;
	}
	Ch->DefaultQueue = NULL;
	Ch->PendingReadQueue = NULL;
	Ch->PendingWriteQueue = NULL;
	Ch->IoLock = NULL;
	Ch->ControlDevice = NULL;
	WdfObjectDelete(ctrlDev);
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
		WDFQUEUE defQ = ch->DefaultQueue;
		WDFQUEUE readQ = ch->PendingReadQueue;
		WDFQUEUE writeQ = ch->PendingWriteQueue;
		WDFDEVICE ctrlDev = ch->ControlDevice;

		ch->DefaultQueue = NULL;
		ch->PendingReadQueue = NULL;
		ch->PendingWriteQueue = NULL;
		ch->ControlDevice = NULL;

		if (defQ)
			WdfIoQueuePurgeSynchronously(defQ);
		if (readQ)
			WdfIoQueuePurgeSynchronously(readQ);
		if (writeQ)
			WdfIoQueuePurgeSynchronously(writeQ);

		if (ch->CompatSymLinkCreated && ch->Spec && ch->Spec->CompatSymLinkName) {
			UNICODE_STRING compatLink;

			RtlInitUnicodeString(&compatLink, ch->Spec->CompatSymLinkName);
			(void)IoDeleteSymbolicLink(&compatLink);
			ch->CompatSymLinkCreated = FALSE;
		}

		ch->IoLock = NULL;

		if (ctrlDev) {
			if (ch->Spec && ch->Spec->SymLinkName) {
				UNICODE_STRING primLink;

				RtlInitUnicodeString(&primLink, ch->Spec->SymLinkName);
				(void)IoDeleteSymbolicLink(&primLink);
			}
			WdfObjectDelete(ctrlDev);
		}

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
