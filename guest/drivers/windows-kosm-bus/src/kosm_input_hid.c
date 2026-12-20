/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Kosm-Bus v1.0 Windows 11 ARM64 Virtual HID Framework (VHF) input driver
 * (kosminput.sys, binding to child PDO KOSMBUS\INPUT).
 *
 * Consumes fixed 16-byte binary input events directly from the Normal
 * Write-Back cacheable BAR 4 SPSC input ring (offset KOSM_BUS_BAR4_INPUT_OFFSET,
 * 64 KiB, capacity 2048) triggered by MSI-X vector 4 (KOSM_BUS_MSIX_INPUT_BASE).
 *
 * Translates Linux/evdev keycodes, mouse buttons, relative motion, wheels, and
 * absolute tablet coordinates (0..32767) into composite HID reports submitted
 * through VHF:
 *   - Report ID 1: Boot/Standard Keyboard (Usage Page 0x07)
 *   - Report ID 2: Relative Mouse (Usage Page 0x01)
 *   - Report ID 3: Absolute Digitizer / Tablet (Usage Page 0x0D + 0x01 X/Y)
 */

#include <initguid.h>
#include "kosmbus.h"
#include <vhf.h>

#include "kosm_input_hid_report.h"

/*
 * Drains queued BAR 4 input events into VHF HID reports, updates tail with
 * release ordering, rings the input doorbell if producer is parked, and
 * re-arms MSI-X coalescing with a full Dekker barrier.
 */
static VOID KosmInputDrain(PKOSM_INPUT_CONTEXT Ctx)
{
	struct kosm_ring_hdr *hdr = Ctx->Hdr;
	ULONG total = 0u;
	ULONG pass;
	BOOLEAN needWork = FALSE;

	if (!hdr)
		return;

	WdfSpinLockAcquire(Ctx->DrainLock);
	if (InterlockedCompareExchange(&Ctx->Removing, 0, 0) != 0) {
		WdfSpinLockRelease(Ctx->DrainLock);
		return;
	}

	for (pass = 0; pass < KOSM_INPUT_MAX_DRAIN_PASSES; pass++) {
		uint64_t head = KosmLoadAcquire64(&hdr->head);
		uint64_t avail = KosmRingAvailable(head, Ctx->Tail);
		ULONG batch = 0u;

		if (avail > (uint64_t)Ctx->Capacity) {
			DbgPrint("kosminput: ring desync (head=%llu tail=%llu cap=%u); resyncing\n",
				 (unsigned long long)head,
				 (unsigned long long)Ctx->Tail,
				 (unsigned int)Ctx->Capacity);
			Ctx->Tail = head;
			KosmStoreRelease64(&hdr->tail, Ctx->Tail);
			avail = 0ULL;
		}

		while (avail > 0ULL && total < KOSM_INPUT_MAX_DRAIN_EVENTS) {
			struct kosm_input_event ev;
			uint32_t slot = (uint32_t)(Ctx->Tail & (uint64_t)Ctx->Mask);

			RtlCopyMemory(&ev, &Ctx->Entries[slot], sizeof(ev));
			Ctx->Tail++;
			avail--;
			batch++;
			total++;

			KosmInputDispatchEvent(Ctx, &ev);
		}

		if (batch > 0u) {
			KosmInputSyncDirty(Ctx);
			KosmStoreRelease64(&hdr->tail, Ctx->Tail);
			KosmWriteOnce64(&hdr->cons_batches,
					KosmReadOnce64(&hdr->cons_batches) + 1ULL);
			KosmMb();
			if (KosmReadOnce32(&hdr->prod_sleeping) != 0u) {
				Ctx->BusIf.RingDoorbell(Ctx->BusIf.InterfaceHeader.Context,
							KOSM_BUS_SVC_INPUT, 0u,
							(ULONG)Ctx->Tail);
			}
		}

		if (total >= KOSM_INPUT_MAX_DRAIN_EVENTS) {
			needWork = TRUE;
			break;
		}

		if (!KosmRingArmIrqAndCheck(hdr, Ctx->Tail))
			break;
	}

	if (pass == KOSM_INPUT_MAX_DRAIN_PASSES)
		needWork = TRUE;

	WdfSpinLockRelease(Ctx->DrainLock);

	if (needWork && InterlockedCompareExchange(&Ctx->Removing, 0, 0) == 0)
		WdfWorkItemEnqueue(Ctx->DrainWorkItem);
}

static VOID NTAPI KosmInputDrainWorkItem(_In_ WDFWORKITEM WorkItem)
{
	WDFDEVICE device = (WDFDEVICE)WdfWorkItemGetParentObject(WorkItem);
	PKOSM_INPUT_CONTEXT ctx = KosmInputGetContext(device);

	KosmInputDrain(ctx);
}

static VOID NTAPI KosmInputMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_INPUT_CONTEXT ctx = (PKOSM_INPUT_CONTEXT)Context;

	UNREFERENCED_PARAMETER(Vector);
	KosmInputDrain(ctx);
}

static VOID NTAPI KosmInputOnEpoch(_In_ PVOID Context, _In_ ULONG NewEpoch)
{
	PKOSM_INPUT_CONTEXT ctx = (PKOSM_INPUT_CONTEXT)Context;
	uint64_t head;
	uint64_t hdrTail;

	WdfSpinLockAcquire(ctx->DrainLock);
	if (InterlockedCompareExchange(&ctx->Removing, 0, 0) == 0 && ctx->Hdr) {
		head = KosmLoadAcquire64(&ctx->Hdr->head);
		hdrTail = KosmReadOnce64(&ctx->Hdr->tail);
		if (head - ctx->Tail > (uint64_t)ctx->Capacity || hdrTail != ctx->Tail) {
			ctx->Tail = (head - hdrTail <= (uint64_t)ctx->Capacity) ? hdrTail : head;
		}
		KosmWriteOnce32(&ctx->Hdr->epoch, NewEpoch);

		/* Release any stuck keys/buttons across host restart */
		RtlZeroMemory(&ctx->KbdState, sizeof(ctx->KbdState));
		ctx->MouseState.Buttons = 0u;
		ctx->TabletState.Flags = KOSM_HID_DIG_IN_RANGE;
		ctx->DirtyKbd = TRUE;
		ctx->DirtyMouse = TRUE;
		ctx->DirtyTablet = TRUE;
		KosmInputSyncDirty(ctx);
	}
	WdfSpinLockRelease(ctx->DrainLock);

	KosmInputDrain(ctx);
}

static VOID NTAPI KosmInputVhfWriteReport(
	_In_ PVOID VhfClientContext,
	_In_ VHFOPERATIONHANDLE VhfOperationHandle,
	_In_ PVOID VhfOperationContext,
	_In_ PHID_XFER_PACKET HidTransferPacket)
{
	PKOSM_INPUT_CONTEXT ctx = (PKOSM_INPUT_CONTEXT)VhfClientContext;

	UNREFERENCED_PARAMETER(VhfOperationContext);

	if (HidTransferPacket && HidTransferPacket->reportId == KOSM_HID_REPORT_ID_KBD &&
	    HidTransferPacket->reportBuffer && HidTransferPacket->reportBufferLen >= 2u) {
		ctx->LedState = HidTransferPacket->reportBuffer[1];
	}
	VhfAsyncOperationComplete(VhfOperationHandle, STATUS_SUCCESS);
}

/* ------------------------------------------------------------------------
 * KMDF PnP / Power Callbacks for KOSMBUS\INPUT Child FDO
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmInputEvtDevicePrepareHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesRaw,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_INPUT_CONTEXT ctx = KosmInputGetContext(Device);
	struct kosm_ring_hdr *hdr;
	uint32_t magic;
	uint32_t version;
	uint32_t svcId;
	uint32_t cap;
	uint32_t entrySize;
	uint32_t descOff;
	uint64_t head;
	uint64_t tail;
	VHF_CONFIG vhfCfg;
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
					   KOSM_BUS_SVC_INPUT, &ctx->SvcDesc);
	if (!NT_SUCCESS(status))
		return status;

	hdr = (struct kosm_ring_hdr *)ctx->BusIf.GetBar4Va(
		ctx->BusIf.InterfaceHeader.Context,
		KOSM_BUS_BAR4_INPUT_OFFSET,
		KOSM_BUS_BAR4_INPUT_SIZE);
	if (!hdr)
		return STATUS_NO_SUCH_DEVICE;

	magic = KosmLoadAcquire32(&hdr->magic);
	version = KosmReadOnce32(&hdr->version);
	svcId = KosmReadOnce32(&hdr->service_id);
	cap = KosmReadOnce32(&hdr->capacity);
	entrySize = KosmReadOnce32(&hdr->entry_size);
	descOff = KosmReadOnce32(&hdr->desc_offset);

	if (magic != KOSM_BUS_RING_MAGIC ||
	    version != KOSM_BUS_RING_VERSION ||
	    svcId != KOSM_BUS_SVC_INPUT ||
	    entrySize != KOSM_INPUT_SLICE_ENTRY_SIZE ||
	    cap != KOSM_INPUT_SLICE_CAPACITY ||
	    descOff != KOSM_INPUT_SLICE_DESC_OFFSET ||
	    !KosmIsPowerOfTwo(cap) ||
	    (uint64_t)descOff + (uint64_t)cap * (uint64_t)entrySize > KOSM_BUS_BAR4_INPUT_SIZE) {
		DbgPrint("kosminput: invalid input ring hdr magic=%#x ver=%u svc=%u cap=%u\n",
			 (unsigned int)magic, (unsigned int)version,
			 (unsigned int)svcId, (unsigned int)cap);
		return STATUS_DEVICE_DATA_ERROR;
	}

	ctx->Hdr = hdr;
	ctx->Entries = (const struct kosm_input_event *)((const UCHAR *)hdr + descOff);
	ctx->Capacity = cap;
	ctx->Mask = cap - 1u;

	head = KosmLoadAcquire64(&hdr->head);
	tail = KosmReadOnce64(&hdr->tail);
	if (head - tail > (uint64_t)cap) {
		tail = head;
		KosmStoreRelease64(&hdr->tail, tail);
	}
	ctx->Tail = tail;

	/* Initialize Virtual HID Framework composite device */
	VHF_CONFIG_INIT(&vhfCfg,
			WdfDeviceWdmGetDeviceObject(Device),
			(USHORT)sizeof(KosmInputHidReportDescriptor),
			(PUCHAR)KosmInputHidReportDescriptor);
	vhfCfg.VhfClientContext = ctx;
	vhfCfg.VendorID = KOSM_BUS_PCI_VENDOR;
	vhfCfg.ProductID = KOSM_BUS_PCI_DEVICE;
	vhfCfg.VersionNumber = 0x0100u;
	vhfCfg.EvtVhfAsyncOperationWriteReport = KosmInputVhfWriteReport;

	status = VhfCreate(&vhfCfg, &ctx->VhfHandle);
	if (!NT_SUCCESS(status)) {
		DbgPrint("kosminput: VhfCreate failed: %#x\n", (unsigned int)status);
		return status;
	}

	status = VhfStart(ctx->VhfHandle);
	if (!NT_SUCCESS(status)) {
		DbgPrint("kosminput: VhfStart failed: %#x\n", (unsigned int)status);
		VhfDelete(ctx->VhfHandle, TRUE);
		ctx->VhfHandle = NULL;
		return status;
	}
	ctx->VhfStarted = TRUE;

	ctx->MsixVector = (ctx->SvcDesc.msix_count > 0u) ?
			  (ULONG)ctx->SvcDesc.msix_base : KOSM_BUS_MSIX_INPUT_BASE;

	status = ctx->BusIf.RegisterEpochCallback(ctx->BusIf.InterfaceHeader.Context,
						  KOSM_BUS_SVC_INPUT,
						  KosmInputOnEpoch, ctx);
	if (!NT_SUCCESS(status))
		goto err_vhf;
	ctx->EpochRegistered = TRUE;

	status = ctx->BusIf.RegisterMsixHandler(ctx->BusIf.InterfaceHeader.Context,
						ctx->MsixVector,
						NULL, KosmInputMsixDpc, ctx);
	if (!NT_SUCCESS(status))
		goto err_epoch;
	ctx->MsixRegistered = TRUE;

	/* Advertise active keyboard/mouse/tablet capabilities */
	KosmStoreRelease32(KosmRingSvcStateU32(hdr, KOSM_INPUT_SVC_STATE_CAPS_OFF),
			   KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET |
				   KOSM_INPUT_CAP_KBD);
	KosmStoreRelease32(KosmRingSvcStateU32(hdr, KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF),
			   KOSM_INPUT_POINTER_TABLET);

	InterlockedExchange(&ctx->Removing, 0);
	KosmInputDrain(ctx);

	DbgPrint("kosminput: ready (cap=%u, msix=%u)\n",
		 (unsigned int)cap, (unsigned int)ctx->MsixVector);
	return STATUS_SUCCESS;

err_epoch:
	ctx->BusIf.UnregisterEpochCallback(ctx->BusIf.InterfaceHeader.Context,
					   KOSM_BUS_SVC_INPUT);
	ctx->EpochRegistered = FALSE;
err_vhf:
	VhfDelete(ctx->VhfHandle, TRUE);
	ctx->VhfHandle = NULL;
	ctx->VhfStarted = FALSE;
	return status;
}

static NTSTATUS NTAPI KosmInputEvtDeviceReleaseHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_INPUT_CONTEXT ctx = KosmInputGetContext(Device);

	UNREFERENCED_PARAMETER(ResourcesTranslated);

	InterlockedExchange(&ctx->Removing, 1);

	if (ctx->Hdr) {
		KosmWriteOnce32(&ctx->Hdr->irq_state, KOSM_IRQ_FIRED);
		KosmMb();
	}

	if (ctx->BusIfAcquired) {
		if (ctx->MsixRegistered) {
			ctx->BusIf.UnregisterMsixHandler(
				ctx->BusIf.InterfaceHeader.Context,
				ctx->MsixVector);
			ctx->MsixRegistered = FALSE;
		}
		if (ctx->EpochRegistered) {
			ctx->BusIf.UnregisterEpochCallback(
				ctx->BusIf.InterfaceHeader.Context,
				KOSM_BUS_SVC_INPUT);
			ctx->EpochRegistered = FALSE;
		}
	}

	/* Ensure all in-flight MSI-X/epoch DPCs exit before deleting VHF/workitem */
	KeFlushQueuedDpcs();
	if (ctx->DrainLock) {
		WdfSpinLockAcquire(ctx->DrainLock);
		WdfSpinLockRelease(ctx->DrainLock);
	}

	if (ctx->DrainWorkItem)
		WdfWorkItemFlush(ctx->DrainWorkItem);

	if (ctx->VhfHandle) {
		VhfDelete(ctx->VhfHandle, TRUE);
		ctx->VhfHandle = NULL;
		ctx->VhfStarted = FALSE;
	}

	if (ctx->BusIfAcquired) {
		ctx->BusIf.InterfaceHeader.InterfaceDereference(
			ctx->BusIf.InterfaceHeader.Context);
		ctx->BusIfAcquired = FALSE;
	}

	ctx->Hdr = NULL;
	ctx->Entries = NULL;
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmInputEvtDeviceAdd(
	_In_ WDFDRIVER Driver,
	_Inout_ PWDFDEVICE_INIT DeviceInit)
{
	WDF_PNPPOWER_EVENT_CALLBACKS pnpCallbacks;
	WDF_OBJECT_ATTRIBUTES attrs;
	WDF_WORKITEM_CONFIG workCfg;
	WDFDEVICE device;
	PKOSM_INPUT_CONTEXT ctx;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Driver);

	WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpCallbacks);
	pnpCallbacks.EvtDevicePrepareHardware = KosmInputEvtDevicePrepareHardware;
	pnpCallbacks.EvtDeviceReleaseHardware = KosmInputEvtDeviceReleaseHardware;
	WdfDeviceInitSetPnpPowerEventCallbacks(DeviceInit, &pnpCallbacks);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_INPUT_CONTEXT);
	status = WdfDeviceCreate(&DeviceInit, &attrs, &device);
	if (!NT_SUCCESS(status))
		return status;

	ctx = KosmInputGetContext(device);
	RtlZeroMemory(ctx, sizeof(*ctx));
	ctx->Device = device;

	WDF_OBJECT_ATTRIBUTES_INIT(&attrs);
	attrs.ParentObject = device;
	status = WdfSpinLockCreate(&attrs, &ctx->DrainLock);
	if (!NT_SUCCESS(status))
		return status;

	WDF_WORKITEM_CONFIG_INIT(&workCfg, KosmInputDrainWorkItem);
	WDF_OBJECT_ATTRIBUTES_INIT(&attrs);
	attrs.ParentObject = device;
	status = WdfWorkItemCreate(&workCfg, &attrs, &ctx->DrainWorkItem);
	if (!NT_SUCCESS(status))
		return status;

	return STATUS_SUCCESS;
}

NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath)
{
	WDF_DRIVER_CONFIG config;

	WDF_DRIVER_CONFIG_INIT(&config, KosmInputEvtDeviceAdd);
	config.DriverPoolTag = KOSMBUS_POOL_TAG_INPUT;

	return WdfDriverCreate(DriverObject,
			       RegistryPath,
			       WDF_NO_OBJECT_ATTRIBUTES,
			       &config,
			       WDF_NO_HANDLE);
}
