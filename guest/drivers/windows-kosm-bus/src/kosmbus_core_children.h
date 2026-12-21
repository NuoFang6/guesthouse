/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Service metadata, parent-to-child bus interface, MSI-X fan-out, and KMDF
 * ChildList PDO enumeration for kosmbus.sys (included by kosmbus_core.c).
 */

#pragma once

/* ------------------------------------------------------------------------
 * Service Metadata Lookup Helpers
 * ------------------------------------------------------------------------ */

typedef struct _KOSMBUS_SVC_META {
	ULONG   ServiceId;
	ULONG64 FeatureBit;
	PCWSTR  HardwareId;
	PCWSTR  InstanceId;
	PCWSTR  Description;
	PCWSTR  Location;
} KOSMBUS_SVC_META;

static const KOSMBUS_SVC_META KosmBusServiceMeta[] = {
	{
		KOSM_BUS_SVC_INPUT,
		KOSM_BUS_F_SVC_INPUT,
		KOSMBUS_HWID_INPUT,
		L"INPUT_0",
		L"Guesthouse Kosm-Bus Virtual Input Controller",
		L"Kosm-Bus Service 2 (Input)"
	},
	{
		KOSM_BUS_SVC_FS,
		KOSM_BUS_F_SVC_FS,
		KOSMBUS_HWID_FS,
		L"FS_0",
		L"Guesthouse Kosm-Bus Shared Filesystem Controller",
		L"Kosm-Bus Service 3 (FS)"
	},
	{
		KOSM_BUS_SVC_STREAM,
		KOSM_BUS_F_SVC_STREAM,
		KOSMBUS_HWID_STREAM,
		L"STREAM_0",
		L"Guesthouse Kosm-Bus Multiplexed Stream Controller",
		L"Kosm-Bus Service 4 (Stream)"
	},
	{
		KOSM_BUS_SVC_NET,
		KOSM_BUS_F_SVC_NET,
		KOSMBUS_HWID_NET,
		L"NET_0",
		L"Guesthouse Kosm-Bus Multi-Queue Network Adapter",
		L"Kosm-Bus Service 5 (Net)"
	},
	{
		KOSM_BUS_SVC_AUDIO,
		KOSM_BUS_F_SVC_AUDIO,
		KOSMBUS_HWID_AUDIO,
		L"AUDIO_0",
		L"Guesthouse Kosm-Bus Audio Controller",
		L"Kosm-Bus Service 6 (Audio)"
	},
	{
		KOSM_BUS_SVC_MEMCTRL,
		KOSM_BUS_F_SVC_MEMCTRL,
		KOSMBUS_HWID_MEMCTRL,
		L"MEMCTRL_0",
		L"Guesthouse Kosm-Bus Memory Pressure Controller",
		L"Kosm-Bus Service 7 (MemCtrl)"
	},
};

static const KOSMBUS_SVC_META *KosmBusLookupServiceMeta(ULONG ServiceId)
{
	SIZE_T i;

	for (i = 0; i < ARRAYSIZE(KosmBusServiceMeta); i++) {
		if (KosmBusServiceMeta[i].ServiceId == ServiceId)
			return &KosmBusServiceMeta[i];
	}
	return NULL;
}

static VOID KosmBusReadServiceDesc(PKOSMBUS_DEVICE_CONTEXT Bus,
				   ULONG Index,
				   struct kosm_svc_desc *Out)
{
	ULONG *dst = (ULONG *)Out;
	ULONG base = kosm_bus_svc_dir_offset(Index);
	SIZE_T i;

	for (i = 0; i < sizeof(*Out) / sizeof(ULONG); i++)
		dst[i] = KosmBusReadReg32(Bus->Bar0Va, base + (ULONG)(i * sizeof(ULONG)));
}

static ULONG KosmBusReadServiceEpoch(PKOSMBUS_DEVICE_CONTEXT Bus, ULONG ServiceId)
{
	if (ServiceId >= KOSM_BUS_MAX_SERVICES)
		return 0u;

	if (Bus->AdminPage &&
	    KosmLoadAcquire32(&Bus->AdminPage->magic) == KOSM_BUS_ADMIN_MAGIC) {
		return KosmLoadAcquire32(&Bus->AdminPage->service_epochs[ServiceId]);
	}

	if (!Bus->Bar0Va)
		return 0u;

	return KosmBusReadReg32(Bus->Bar0Va,
				kosm_bus_svc_dir_offset(ServiceId) +
					(ULONG)offsetof(struct kosm_svc_desc, epoch));
}

static WDFINTERRUPT KosmBusFindInterruptForVector(PKOSMBUS_DEVICE_CONTEXT Bus,
						  ULONG Vector)
{
	if (!Bus || Vector >= Bus->NumVectors || Vector >= Bus->NumInterrupts)
		return NULL;
	return Bus->Interrupts[Vector];
}

/* ------------------------------------------------------------------------
 * Parent-to-Child Bus Interface Implementation (KOSMBUS_INTERFACE_STANDARD)
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmBusInterfaceReference(_In_ PVOID Context)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;

	if (bus)
		InterlockedIncrement(&bus->ReferenceCount);
}

static VOID NTAPI KosmBusInterfaceDereference(_In_ PVOID Context)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;

	if (bus)
		InterlockedDecrement(&bus->ReferenceCount);
}

static VOID NTAPI KosmBusIfRingDoorbell(
	_In_ PVOID Context,
	_In_ ULONG ServiceId,
	_In_ ULONG QueueId,
	_In_ ULONG Value)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;
	ULONG off;

	if (!bus || !bus->Bar0Va || !InterlockedCompareExchange(&bus->HardwareReady, 0, 0))
		return;
	if (ServiceId >= KOSM_BUS_MAX_SERVICES || QueueId >= KOSM_BUS_MAX_QUEUES_PER_SVC)
		return;

	off = kosm_bus_doorbell_offset(ServiceId, QueueId);
	if ((ULONG64)off + sizeof(ULONG) > bus->Bar0Len)
		return;

	KosmBusWriteReg32(bus->Bar0Va, off, Value);
}

static PVOID NTAPI KosmBusIfGetBar4Va(
	_In_ PVOID Context,
	_In_ ULONG64 Offset,
	_In_ ULONG64 Length)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;

	if (!bus || !bus->Bar4Va || !InterlockedCompareExchange(&bus->HardwareReady, 0, 0))
		return NULL;
	if (Offset > bus->Bar4Len || Length > bus->Bar4Len - Offset)
		return NULL;

	return bus->Bar4Va + Offset;
}

static NTSTATUS NTAPI KosmBusIfRegisterMsixHandler(
	_In_ PVOID Context,
	_In_ ULONG Vector,
	_In_opt_ PFN_KOSMBUS_MSIX_ISR IsrCallback,
	_In_opt_ PFN_KOSMBUS_MSIX_DPC DpcCallback,
	_In_opt_ PVOID CbContext)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;
	WDFINTERRUPT intr;
	NTSTATUS status = STATUS_SUCCESS;

	if (!bus || Vector >= KOSMBUS_MAX_MSIX_VECTORS || Vector >= bus->NumVectors)
		return STATUS_INVALID_PARAMETER;
	if (!IsrCallback && !DpcCallback)
		return STATUS_INVALID_PARAMETER;

	intr = KosmBusFindInterruptForVector(bus, Vector);
	if (!intr)
		return STATUS_DEVICE_NOT_READY;

	if (InterlockedCompareExchange(&bus->InterruptsConnected, 0, 0) != 0) {
		WdfInterruptAcquireLock(intr);
		if (bus->MsixTable[Vector].Registered) {
			status = STATUS_DEVICE_BUSY;
		} else {
			bus->MsixTable[Vector].IsrCallback = IsrCallback;
			bus->MsixTable[Vector].DpcCallback = DpcCallback;
			bus->MsixTable[Vector].Context = CbContext;
			bus->MsixTable[Vector].Registered = 1;
		}
		WdfInterruptReleaseLock(intr);
	} else {
		KIRQL irql;

		KeAcquireSpinLock(&bus->MsixLock, &irql);
		if (bus->MsixTable[Vector].Registered) {
			status = STATUS_DEVICE_BUSY;
		} else {
			bus->MsixTable[Vector].IsrCallback = IsrCallback;
			bus->MsixTable[Vector].DpcCallback = DpcCallback;
			bus->MsixTable[Vector].Context = CbContext;
			bus->MsixTable[Vector].Registered = 1;
		}
		KeReleaseSpinLock(&bus->MsixLock, irql);
	}

	return status;
}

static VOID NTAPI KosmBusIfUnregisterMsixHandler(
	_In_ PVOID Context,
	_In_ ULONG Vector)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;
	WDFINTERRUPT intr;

	if (!bus || Vector >= KOSMBUS_MAX_MSIX_VECTORS)
		return;

	intr = KosmBusFindInterruptForVector(bus, Vector);
	if (intr && InterlockedCompareExchange(&bus->InterruptsConnected, 0, 0) != 0) {
		WdfInterruptAcquireLock(intr);
		bus->MsixTable[Vector].Registered = 0;
		bus->MsixTable[Vector].IsrCallback = NULL;
		bus->MsixTable[Vector].DpcCallback = NULL;
		bus->MsixTable[Vector].Context = NULL;
		WdfInterruptReleaseLock(intr);
	} else {
		KIRQL irql;

		KeAcquireSpinLock(&bus->MsixLock, &irql);
		bus->MsixTable[Vector].Registered = 0;
		bus->MsixTable[Vector].IsrCallback = NULL;
		bus->MsixTable[Vector].DpcCallback = NULL;
		bus->MsixTable[Vector].Context = NULL;
		KeReleaseSpinLock(&bus->MsixLock, irql);
	}
}

static NTSTATUS NTAPI KosmBusIfRegisterEpochCallback(
	_In_ PVOID Context,
	_In_ ULONG ServiceId,
	_In_ PFN_KOSMBUS_EPOCH_CB Callback,
	_In_opt_ PVOID CbContext)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;
	KIRQL irql;
	ULONG curEpoch;

	if (!bus || !Callback || ServiceId >= KOSM_BUS_MAX_SERVICES)
		return STATUS_INVALID_PARAMETER;

	curEpoch = KosmBusReadServiceEpoch(bus, ServiceId);

	KeAcquireSpinLock(&bus->EpochLock, &irql);
	if (bus->EpochSlots[ServiceId].Callback != NULL) {
		KeReleaseSpinLock(&bus->EpochLock, irql);
		return STATUS_DEVICE_BUSY;
	}
	bus->EpochSlots[ServiceId].Callback = Callback;
	bus->EpochSlots[ServiceId].Context = CbContext;
	bus->EpochSlots[ServiceId].LastEpoch = curEpoch;
	KeReleaseSpinLock(&bus->EpochLock, irql);

	return STATUS_SUCCESS;
}

static VOID NTAPI KosmBusIfUnregisterEpochCallback(
	_In_ PVOID Context,
	_In_ ULONG ServiceId)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;
	KIRQL irql;

	if (!bus || ServiceId >= KOSM_BUS_MAX_SERVICES)
		return;

	KeAcquireSpinLock(&bus->EpochLock, &irql);
	bus->EpochSlots[ServiceId].Callback = NULL;
	bus->EpochSlots[ServiceId].Context = NULL;
	KeReleaseSpinLock(&bus->EpochLock, irql);
}

static NTSTATUS NTAPI KosmBusIfGetServiceDesc(
	_In_ PVOID Context,
	_In_ ULONG ServiceId,
	_Out_ struct kosm_svc_desc *OutDesc)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;

	if (!bus || !OutDesc || ServiceId >= KOSM_BUS_MAX_SERVICES)
		return STATUS_INVALID_PARAMETER;

	*OutDesc = bus->ServiceDescs[ServiceId];
	return STATUS_SUCCESS;
}

static const struct kosm_admin_page *NTAPI KosmBusIfGetAdminPage(_In_ PVOID Context)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;

	return bus ? bus->AdminPage : NULL;
}

static ULONG NTAPI KosmBusIfGetMsixVectorCount(_In_ PVOID Context)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;

	return bus ? bus->NumVectors : 0u;
}

/* ------------------------------------------------------------------------
 * MSI-X Interrupt Service Routine, DPC Fan-Out, and Admin Epoch Handler
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmBusAdminDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSMBUS_DEVICE_CONTEXT bus = (PKOSMBUS_DEVICE_CONTEXT)Context;
	ULONG svcId;

	UNREFERENCED_PARAMETER(Vector);

	if (!bus || !InterlockedCompareExchange(&bus->HardwareReady, 0, 0))
		return;

	for (svcId = 0; svcId < KOSM_BUS_MAX_SERVICES; svcId++) {
		PFN_KOSMBUS_EPOCH_CB cb = NULL;
		PVOID cbCtx = NULL;
		ULONG curEpoch = KosmBusReadServiceEpoch(bus, svcId);
		KIRQL irql;

		KeAcquireSpinLock(&bus->EpochLock, &irql);
		if (curEpoch != bus->EpochSlots[svcId].LastEpoch) {
			bus->EpochSlots[svcId].LastEpoch = curEpoch;
			cb = bus->EpochSlots[svcId].Callback;
			cbCtx = bus->EpochSlots[svcId].Context;
		}
		KeReleaseSpinLock(&bus->EpochLock, irql);

		if (cb)
			cb(cbCtx, curEpoch);
	}
}

static BOOLEAN NTAPI KosmBusEvtInterruptIsr(
	_In_ WDFINTERRUPT Interrupt,
	_In_ ULONG MessageID)
{
	PKOSMBUS_INTERRUPT_CONTEXT ictx = KosmBusGetInterruptContext(Interrupt);
	PKOSMBUS_DEVICE_CONTEXT bus = ictx->Bus;
	ULONG vector = ictx->VectorIndex;
	PKOSMBUS_MSIX_SLOT slot;
	BOOLEAN queueDpc = FALSE;

	UNREFERENCED_PARAMETER(MessageID);

	if (!bus || vector >= KOSMBUS_MAX_MSIX_VECTORS)
		return FALSE;

	slot = &bus->MsixTable[vector];
	InterlockedIncrement64(&slot->InterruptCount);

	if (!slot->Registered)
		return TRUE;

	if (slot->IsrCallback) {
		queueDpc = slot->IsrCallback(slot->Context, vector);
	} else if (slot->DpcCallback) {
		queueDpc = TRUE;
	}

	if (queueDpc && slot->DpcCallback) {
		InterlockedExchange(&ictx->Pending, 1);
		WdfInterruptQueueDpcForIsr(Interrupt);
	}

	return TRUE;
}

static VOID NTAPI KosmBusEvtInterruptDpc(
	_In_ WDFINTERRUPT Interrupt,
	_In_ WDFOBJECT AssociatedObject)
{
	PKOSMBUS_INTERRUPT_CONTEXT ictx = KosmBusGetInterruptContext(Interrupt);
	PKOSMBUS_DEVICE_CONTEXT bus = ictx->Bus;
	ULONG vector;
	PFN_KOSMBUS_MSIX_DPC dpcCb = NULL;
	PVOID cbCtx = NULL;

	UNREFERENCED_PARAMETER(AssociatedObject);

	if (!bus)
		return;
	if (InterlockedExchange(&ictx->Pending, 0) == 0)
		return;

	vector = ictx->VectorIndex;
	if (vector >= KOSMBUS_MAX_MSIX_VECTORS)
		return;

	WdfInterruptAcquireLock(Interrupt);
	if (bus->MsixTable[vector].Registered) {
		dpcCb = bus->MsixTable[vector].DpcCallback;
		cbCtx = bus->MsixTable[vector].Context;
	}
	WdfInterruptReleaseLock(Interrupt);

	if (dpcCb)
		dpcCb(cbCtx, vector);
}

/* ------------------------------------------------------------------------
 * KMDF Dynamic ChildList PDO Enumeration (KOSMBUS\INPUT, FS, STREAM, NET, AUDIO)
 * ------------------------------------------------------------------------ */

static BOOLEAN NTAPI KosmBusEvtChildListCompare(
	_In_ WDFCHILDLIST ChildList,
	_In_ PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER First,
	_In_ PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER Second)
{
	const KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION *a =
		(const KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION *)First;
	const KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION *b =
		(const KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION *)Second;

	UNREFERENCED_PARAMETER(ChildList);

	return (a->ServiceId == b->ServiceId) ? TRUE : FALSE;
}

static NTSTATUS NTAPI KosmBusEvtChildListCreateDevice(
	_In_ WDFCHILDLIST ChildList,
	_In_ PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER IdentificationDescription,
	_In_ PWDFDEVICE_INIT ChildInit)
{
	WDFDEVICE parentDevice = WdfChildListGetDevice(ChildList);
	PKOSMBUS_DEVICE_CONTEXT bus = KosmBusGetDeviceContext(parentDevice);
	const KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION *id =
		(const KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION *)IdentificationDescription;
	const KOSMBUS_SVC_META *meta = KosmBusLookupServiceMeta(id->ServiceId);
	UNICODE_STRING hwid;
	UNICODE_STRING instanceId;
	UNICODE_STRING descText;
	UNICODE_STRING locText;
	WDF_OBJECT_ATTRIBUTES pdoAttrs;
	WDF_DEVICE_PNP_CAPABILITIES pnpCaps;
	WDF_QUERY_INTERFACE_CONFIG qiConfig;
	KOSMBUS_INTERFACE_STANDARD busInterface;
	WDFDEVICE pdo;
	PKOSMBUS_PDO_CONTEXT pdoCtx;
	NTSTATUS status;

	if (!meta)
		return STATUS_INVALID_PARAMETER;

	WdfDeviceInitSetDeviceType(ChildInit, FILE_DEVICE_BUS_EXTENDER);
	WdfPdoInitSetDefaultLocale(ChildInit, KOSMBUS_LOCALE_EN_US);

	RtlInitUnicodeString(&hwid, meta->HardwareId);
	RtlInitUnicodeString(&instanceId, meta->InstanceId);
	RtlInitUnicodeString(&descText, meta->Description);
	RtlInitUnicodeString(&locText, meta->Location);

	status = WdfPdoInitAssignDeviceID(ChildInit, &hwid);
	if (!NT_SUCCESS(status))
		return status;

	status = WdfPdoInitAddHardwareID(ChildInit, &hwid);
	if (!NT_SUCCESS(status))
		return status;

	status = WdfPdoInitAssignInstanceID(ChildInit, &instanceId);
	if (!NT_SUCCESS(status))
		return status;

	status = WdfPdoInitAddDeviceText(ChildInit, &descText, &locText,
					 KOSMBUS_LOCALE_EN_US);
	if (!NT_SUCCESS(status))
		return status;

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&pdoAttrs, KOSMBUS_PDO_CONTEXT);
	status = WdfDeviceCreate(&ChildInit, &pdoAttrs, &pdo);
	if (!NT_SUCCESS(status))
		return status;

	pdoCtx = KosmBusGetPdoContext(pdo);
	pdoCtx->Bus = bus;
	pdoCtx->ServiceId = id->ServiceId;
	pdoCtx->Desc = id->Desc;

	WDF_DEVICE_PNP_CAPABILITIES_INIT(&pnpCaps);
	pnpCaps.Removable = WdfFalse;
	pnpCaps.UniqueID = WdfTrue;
	pnpCaps.SilentInstall = WdfTrue;
	pnpCaps.SurpriseRemovalOK = WdfTrue;
	pnpCaps.Address = id->ServiceId;
	pnpCaps.UINumber = id->ServiceId;
	WdfDeviceSetPnpCapabilities(pdo, &pnpCaps);

	RtlZeroMemory(&busInterface, sizeof(busInterface));
	busInterface.InterfaceHeader.Size = sizeof(busInterface);
	busInterface.InterfaceHeader.Version = KOSMBUS_INTERFACE_VERSION;
	busInterface.InterfaceHeader.Context = bus;
	busInterface.InterfaceHeader.InterfaceReference = KosmBusInterfaceReference;
	busInterface.InterfaceHeader.InterfaceDereference = KosmBusInterfaceDereference;
	busInterface.RingDoorbell = KosmBusIfRingDoorbell;
	busInterface.GetBar4Va = KosmBusIfGetBar4Va;
	busInterface.RegisterMsixHandler = KosmBusIfRegisterMsixHandler;
	busInterface.UnregisterMsixHandler = KosmBusIfUnregisterMsixHandler;
	busInterface.RegisterEpochCallback = KosmBusIfRegisterEpochCallback;
	busInterface.UnregisterEpochCallback = KosmBusIfUnregisterEpochCallback;
	busInterface.GetServiceDesc = KosmBusIfGetServiceDesc;
	busInterface.GetAdminPage = KosmBusIfGetAdminPage;
	busInterface.GetMsixVectorCount = KosmBusIfGetMsixVectorCount;

	WDF_QUERY_INTERFACE_CONFIG_INIT(&qiConfig,
					(PINTERFACE)&busInterface,
					&GUID_KOSMBUS_INTERFACE_STANDARD,
					NULL);
	status = WdfDeviceAddQueryInterface(pdo, &qiConfig);
	if (!NT_SUCCESS(status))
		return status;

	DbgPrint("kosmbus: enumerated child PDO svc_id=%u msix=%u+%u shm=%#llx+%#llx\n",
		 (unsigned int)id->ServiceId,
		 (unsigned int)id->Desc.msix_base,
		 (unsigned int)id->Desc.msix_count,
		 (unsigned long long)id->Desc.shm_offset,
		 (unsigned long long)id->Desc.shm_size);
	return STATUS_SUCCESS;
}

static NTSTATUS KosmBusEnumerateChildren(PKOSMBUS_DEVICE_CONTEXT Bus)
{
	WDFCHILDLIST childList = WdfFdoGetDefaultChildList(Bus->Device);
	ULONG spawnedMask = 0u;
	ULONG i;
	NTSTATUS status = STATUS_SUCCESS;

	WdfChildListBeginScan(childList);

	for (i = 0; i < KOSM_BUS_MAX_SERVICES; i++) {
		const struct kosm_svc_desc *desc = &Bus->ServiceDescs[i];
		const KOSMBUS_SVC_META *meta;
		KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION childDesc;

		if ((desc->flags & KOSM_BUS_SVC_F_ENABLED) == 0u)
			continue;
		if (desc->service_id >= KOSM_BUS_MAX_SERVICES)
			continue;
		if ((spawnedMask & (1u << desc->service_id)) != 0u)
			continue;

		meta = KosmBusLookupServiceMeta(desc->service_id);
		if (!meta)
			continue;
		if ((Bus->HostFeatures & meta->FeatureBit) == 0ULL)
			continue;

		RtlZeroMemory(&childDesc, sizeof(childDesc));
		childDesc.Header.IdentificationDescriptionSize = sizeof(childDesc);
		childDesc.ServiceId = desc->service_id;
		childDesc.Desc = *desc;

		status = WdfChildListAddOrUpdateChildDescriptionAsPresent(
			childList, &childDesc.Header, NULL);
		if (!NT_SUCCESS(status)) {
			DbgPrint("kosmbus: failed to add child svc_id=%u: %#x\n",
				 (unsigned int)desc->service_id,
				 (unsigned int)status);
			break;
		}
		spawnedMask |= (1u << desc->service_id);
	}

	WdfChildListEndScan(childList);
	return status;
}
