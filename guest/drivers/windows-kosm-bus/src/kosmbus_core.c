/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Kosm-Bus v1.0 Windows 11 ARM64 KMDF PCIe Bus FDO driver (kosmbus.sys).
 *
 * Binds to Profil B Function 1 (PCI\VEN_1AF4&DEV_10F2&SUBSYS_4B425258),
 * sibling to ruxnwddm on Function 0 (1af4:10f1).
 *
 * Responsibilities:
 *   - Maps BAR 0 (512 KiB Device/Uncached MMIO via PAGE_READWRITE|PAGE_NOCACHE)
 *     and BAR 4 (64 MiB or VMM-configured Write-Back SHM via PAGE_READWRITE).
 *   - Validates KOSM_BUS_MAGIC and KOSM_BUS_PROTO_VER, negotiates global
 *     feature bits, reads the 16-entry BAR 0 Service Directory, locates the
 *     BAR 4 Admin Page, and asserts KOSM_BUS_STATUS_GUEST_OK.
 *   - Connects up to 32 MSI-X message interrupts and fans out ISR/DPC
 *     callbacks to registered service drivers (vector 0 handled internally
 *     for Admin/Epoch updates; vectors 4..26 dispatched to child services).
 *   - Enumerates dynamic KMDF child PDOs (KOSMBUS\INPUT, KOSMBUS\FS,
 *     KOSMBUS\STREAM, KOSMBUS\NET, KOSMBUS\AUDIO, KOSMBUS\MEMCTRL) for all
 *     host-advertised services and exports GUID_KOSMBUS_INTERFACE_STANDARD.
 */

#include <initguid.h>
#include "kosmbus.h"

#define KOSMBUS_LOCALE_EN_US 0x0409u

/* Forward declarations */
NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath);

static NTSTATUS NTAPI KosmBusEvtDeviceAdd(
	_In_ WDFDRIVER Driver,
	_Inout_ PWDFDEVICE_INIT DeviceInit);

static NTSTATUS NTAPI KosmBusEvtDevicePrepareHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesRaw,
	_In_ WDFCMRESLIST ResourcesTranslated);

static NTSTATUS NTAPI KosmBusEvtDeviceReleaseHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesTranslated);

static NTSTATUS NTAPI KosmBusEvtDeviceD0Entry(
	_In_ WDFDEVICE Device,
	_In_ WDF_POWER_DEVICE_STATE PreviousState);

static NTSTATUS NTAPI KosmBusEvtDeviceD0Exit(
	_In_ WDFDEVICE Device,
	_In_ WDF_POWER_DEVICE_STATE TargetState);

static BOOLEAN NTAPI KosmBusEvtInterruptIsr(
	_In_ WDFINTERRUPT Interrupt,
	_In_ ULONG MessageID);

static VOID NTAPI KosmBusEvtInterruptDpc(
	_In_ WDFINTERRUPT Interrupt,
	_In_ WDFOBJECT AssociatedObject);

static NTSTATUS NTAPI KosmBusEvtChildListCreateDevice(
	_In_ WDFCHILDLIST ChildList,
	_In_ PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER IdentificationDescription,
	_In_ PWDFDEVICE_INIT ChildInit);

static BOOLEAN NTAPI KosmBusEvtChildListCompare(
	_In_ WDFCHILDLIST ChildList,
	_In_ PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER First,
	_In_ PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER Second);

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
	ULONG i;

	for (i = 0; i < Bus->NumInterrupts; i++) {
		WDFINTERRUPT intr = Bus->Interrupts[i];
		PKOSMBUS_INTERRUPT_CONTEXT ictx;

		if (!intr)
			continue;
		ictx = KosmBusGetInterruptContext(intr);
		if (Vector >= ictx->BaseVector &&
		    Vector < ictx->BaseVector + ictx->MessageCount) {
			return intr;
		}
	}
	return NULL;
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
	ULONG vector = ictx->BaseVector + MessageID;
	PKOSMBUS_MSIX_SLOT slot;
	BOOLEAN queueDpc = FALSE;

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
		ULONG bit = (MessageID < 32u) ? (1u << MessageID) : 1u;

		InterlockedOr(&ictx->PendingMask, (LONG)bit);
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
	ULONG mask;
	ULONG bitIdx;

	UNREFERENCED_PARAMETER(AssociatedObject);

	if (!bus)
		return;

	mask = (ULONG)InterlockedExchange(&ictx->PendingMask, 0);
	for (bitIdx = 0; mask != 0u && bitIdx < 32u; bitIdx++) {
		ULONG vector;
		PFN_KOSMBUS_MSIX_DPC dpcCb = NULL;
		PVOID cbCtx = NULL;

		if ((mask & (1u << bitIdx)) == 0u)
			continue;
		mask &= ~(1u << bitIdx);

		vector = ictx->BaseVector + bitIdx;
		if (vector >= KOSMBUS_MAX_MSIX_VECTORS)
			continue;

		WdfInterruptAcquireLock(Interrupt);
		if (bus->MsixTable[vector].Registered) {
			dpcCb = bus->MsixTable[vector].DpcCallback;
			cbCtx = bus->MsixTable[vector].Context;
		}
		WdfInterruptReleaseLock(Interrupt);

		if (dpcCb)
			dpcCb(cbCtx, vector);
	}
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

/* ------------------------------------------------------------------------
 * PnP / Power Hardware Lifecycle
 * ------------------------------------------------------------------------ */

static VOID KosmBusUnmapHardware(PKOSMBUS_DEVICE_CONTEXT Bus)
{
	ULONG i;
	KIRQL irql;

	InterlockedExchange(&Bus->InterruptsConnected, 0);
	InterlockedExchange(&Bus->HardwareReady, 0);

	if (Bus->Bar0Va) {
		ULONG statusReg = KosmBusReadReg32(Bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS);

		KosmBusWriteReg32(Bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS,
				  statusReg & ~KOSM_BUS_STATUS_GUEST_OK);
	}

	KosmBusIfUnregisterMsixHandler(Bus, KOSM_BUS_MSIX_ADMIN);

	KeAcquireSpinLock(&Bus->EpochLock, &irql);
	RtlZeroMemory(Bus->EpochSlots, sizeof(Bus->EpochSlots));
	KeReleaseSpinLock(&Bus->EpochLock, irql);

	KeAcquireSpinLock(&Bus->MsixLock, &irql);
	RtlZeroMemory(Bus->MsixTable, sizeof(Bus->MsixTable));
	KeReleaseSpinLock(&Bus->MsixLock, irql);

	for (i = 0; i < Bus->NumInterrupts; i++) {
		if (Bus->Interrupts[i]) {
			WdfObjectDelete(Bus->Interrupts[i]);
			Bus->Interrupts[i] = NULL;
		}
	}
	Bus->NumInterrupts = 0u;
	Bus->NumVectors = 0u;

	Bus->AdminPage = NULL;

	if (Bus->Bar4Va) {
		MmUnmapIoSpace(Bus->Bar4Va, (SIZE_T)Bus->Bar4Len);
		Bus->Bar4Va = NULL;
		Bus->Bar4Len = 0ULL;
	}

	if (Bus->Bar0Va) {
		MmUnmapIoSpace((PVOID)(ULONG_PTR)Bus->Bar0Va, (SIZE_T)Bus->Bar0Len);
		Bus->Bar0Va = NULL;
		Bus->Bar0Len = 0ULL;
	}
}

static NTSTATUS NTAPI KosmBusEvtDevicePrepareHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesRaw,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSMBUS_DEVICE_CONTEXT bus = KosmBusGetDeviceContext(Device);
	ULONG resCount = WdfCmResourceListGetCount(ResourcesTranslated);
	PHYSICAL_ADDRESS memPhys[6];
	ULONG64 memLen[6];
	USHORT memFlags[6];
	ULONG memCount = 0u;
	ULONG bar0Idx = 0xFFFFFFFFu;
	ULONG bar4Idx = 0xFFFFFFFFu;
	ULONG i;
	ULONG magic;
	ULONG protoVer;
	ULONG devStatus;
	ULONG64 shmRegSize;
	ULONG64 supportedFeatures;
	ULONG64 adminOff;
	NTSTATUS status;

	RtlZeroMemory(memPhys, sizeof(memPhys));
	RtlZeroMemory(memLen, sizeof(memLen));
	RtlZeroMemory(memFlags, sizeof(memFlags));

	/* First pass: collect PCI memory BARs and connect MSI-X interrupts */
	for (i = 0; i < resCount; i++) {
		PCM_PARTIAL_RESOURCE_DESCRIPTOR descTrans =
			WdfCmResourceListGetDescriptor(ResourcesTranslated, i);
		PCM_PARTIAL_RESOURCE_DESCRIPTOR descRaw =
			WdfCmResourceListGetDescriptor(ResourcesRaw, i);

		if (!descTrans || !descRaw)
			continue;

		if (descTrans->Type == CmResourceTypeMemory ||
		    descTrans->Type == CmResourceTypeMemoryLarge) {
			ULONG64 start = 0ULL;
			ULONG64 len = RtlCmDecodeMemIoResource(descTrans, &start);

			if (memCount < ARRAYSIZE(memPhys) && len > 0ULL) {
				memPhys[memCount].QuadPart = (LONGLONG)start;
				memLen[memCount] = len;
				memFlags[memCount] = descTrans->Flags;
				memCount++;
			}
		} else if (descTrans->Type == CmResourceTypeInterrupt &&
			   bus->NumInterrupts < KOSMBUS_MAX_MSIX_VECTORS) {
			WDF_INTERRUPT_CONFIG intrConfig;
			WDF_OBJECT_ATTRIBUTES intrAttrs;
			WDFINTERRUPT intr = NULL;
			PKOSMBUS_INTERRUPT_CONTEXT ictx;
			ULONG msgCount = 1u;

			if ((descRaw->Flags & CM_RESOURCE_INTERRUPT_MESSAGE) != 0u &&
			    descRaw->u.MessageInterrupt.Raw.MessageCount > 0u) {
				msgCount = descRaw->u.MessageInterrupt.Raw.MessageCount;
			}
			if (bus->NumVectors >= KOSMBUS_MAX_MSIX_VECTORS)
				continue;
			if (bus->NumVectors + msgCount > KOSMBUS_MAX_MSIX_VECTORS)
				msgCount = KOSMBUS_MAX_MSIX_VECTORS - bus->NumVectors;

			WDF_INTERRUPT_CONFIG_INIT(&intrConfig,
						  KosmBusEvtInterruptIsr,
						  KosmBusEvtInterruptDpc);
			intrConfig.InterruptRaw = descRaw;
			intrConfig.InterruptTranslated = descTrans;

			WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(
				&intrAttrs, KOSMBUS_INTERRUPT_CONTEXT);

			status = WdfInterruptCreate(Device, &intrConfig, &intrAttrs, &intr);
			if (!NT_SUCCESS(status)) {
				DbgPrint("kosmbus: WdfInterruptCreate failed at vec %u: %#x\n",
					 (unsigned int)bus->NumVectors,
					 (unsigned int)status);
				goto err_cleanup;
			}

			ictx = KosmBusGetInterruptContext(intr);
			ictx->Bus = bus;
			ictx->BaseVector = bus->NumVectors;
			ictx->MessageCount = msgCount;
			ictx->PendingMask = 0;

			bus->Interrupts[bus->NumInterrupts++] = intr;
			bus->NumVectors += msgCount;
		}
	}

	/* Identify BAR 0 (non-prefetchable MMIO >= 512 KiB) */
	for (i = 0; i < memCount; i++) {
		if ((memFlags[i] & CM_RESOURCE_MEMORY_PREFETCHABLE) == 0u &&
		    memLen[i] >= KOSM_BUS_BAR0_SIZE) {
			bar0Idx = i;
			break;
		}
	}
	if (bar0Idx == 0xFFFFFFFFu && memCount > 0u && memLen[0] >= KOSM_BUS_BAR0_SIZE)
		bar0Idx = 0u;

	if (bar0Idx == 0xFFFFFFFFu) {
		DbgPrint("kosmbus: BAR 0 MMIO resource (>= %#x B) not found\n",
			 (unsigned int)KOSM_BUS_BAR0_SIZE);
		status = STATUS_NO_SUCH_DEVICE;
		goto err_cleanup;
	}

	/* Map BAR 0 as Device / Uncached MMIO */
	bus->Bar0Phys = memPhys[bar0Idx];
	bus->Bar0Len = memLen[bar0Idx];
	bus->Bar0Va = (volatile UCHAR *)MmMapIoSpaceEx(
		bus->Bar0Phys,
		(SIZE_T)bus->Bar0Len,
		PAGE_READWRITE | PAGE_NOCACHE);
	if (!bus->Bar0Va) {
		DbgPrint("kosmbus: MmMapIoSpaceEx(BAR 0) failed\n");
		status = STATUS_INSUFFICIENT_RESOURCES;
		goto err_cleanup;
	}

	/* Validate BAR 0 magic and ABI version */
	magic = KosmBusReadReg32(bus->Bar0Va, KOSM_BUS_REG_MAGIC);
	if (magic != KOSM_BUS_MAGIC) {
		DbgPrint("kosmbus: bad BAR 0 magic %#x (expected %#x)\n",
			 (unsigned int)magic, (unsigned int)KOSM_BUS_MAGIC);
		status = STATUS_NO_SUCH_DEVICE;
		goto err_cleanup;
	}

	protoVer = KosmBusReadReg32(bus->Bar0Va, KOSM_BUS_REG_PROTO_VER);
	if ((protoVer >> 16) != KOSM_BUS_PROTO_MAJOR) {
		DbgPrint("kosmbus: unsupported ABI version %u.%u (expected %u.x)\n",
			 (unsigned int)(protoVer >> 16),
			 (unsigned int)(protoVer & 0xFFFFu),
			 (unsigned int)KOSM_BUS_PROTO_MAJOR);
		status = STATUS_REVISION_MISMATCH;
		goto err_cleanup;
	}
	bus->ProtoVersion = protoVer;

	/* Identify BAR 4 SHM resource (prefetchable aperture; last BAR if BAR 2 present) */
	for (i = memCount; i > 0u; i--) {
		ULONG idx = i - 1u;

		if (idx == bar0Idx)
			continue;
		if ((memFlags[idx] & CM_RESOURCE_MEMORY_PREFETCHABLE) != 0u &&
		    memLen[idx] >= KOSM_BUS_PAGE_SIZE) {
			bar4Idx = idx;
			break;
		}
	}
	if (bar4Idx == 0xFFFFFFFFu) {
		for (i = memCount; i > 0u; i--) {
			ULONG idx = i - 1u;

			if (idx != bar0Idx && memLen[idx] >= KOSM_BUS_PAGE_SIZE) {
				bar4Idx = idx;
				break;
			}
		}
	}
	if (bar4Idx == 0xFFFFFFFFu) {
		DbgPrint("kosmbus: BAR 4 SHM resource not found\n");
		status = STATUS_NO_SUCH_DEVICE;
		goto err_cleanup;
	}

	bus->Bar4Phys = memPhys[bar4Idx];
	bus->Bar4Len = memLen[bar4Idx];
	shmRegSize = KosmBusReadReg64(bus->Bar0Va, KOSM_BUS_REG_SHM_BAR4_SIZE_LO);
	if (shmRegSize != 0ULL && shmRegSize < bus->Bar4Len)
		bus->Bar4Len = shmRegSize;

	/* Map BAR 4 as Normal Write-Back cacheable memory for ARM64 atomics */
	bus->Bar4Va = (UCHAR *)MmMapIoSpaceEx(
		bus->Bar4Phys,
		(SIZE_T)bus->Bar4Len,
		PAGE_READWRITE);
	if (!bus->Bar4Va) {
		DbgPrint("kosmbus: MmMapIoSpaceEx(BAR 4, %llu B) failed\n",
			 (unsigned long long)bus->Bar4Len);
		status = STATUS_INSUFFICIENT_RESOURCES;
		goto err_cleanup;
	}

	if (bus->NumVectors == 0u) {
		DbgPrint("kosmbus: no MSI-X interrupt vectors assigned\n");
		status = STATUS_INSUFFICIENT_RESOURCES;
		goto err_cleanup;
	}

	/* Negotiate 64-bit global features */
	bus->HostFeatures = KosmBusReadReg64(bus->Bar0Va, KOSM_BUS_REG_FEATURES_LO);
	supportedFeatures = KOSM_BUS_F_MSIX |
			    KOSM_BUS_F_SHM_BAR4 |
			    KOSM_BUS_F_DIRECT_DOORBELL_PAGES |
			    KOSM_BUS_F_IRQ_COALESCE |
			    KOSM_BUS_F_CLOCK_SYNC |
			    KOSM_BUS_F_SVC_ADMIN |
			    KOSM_BUS_F_SVC_INPUT |
			    KOSM_BUS_F_SVC_FS |
			    KOSM_BUS_F_SVC_STREAM |
			    KOSM_BUS_F_SVC_NET |
			    KOSM_BUS_F_SVC_AUDIO |
			    KOSM_BUS_F_SVC_MEMCTRL;
	bus->GuestFeatures = bus->HostFeatures & supportedFeatures;
	KosmBusWriteReg64(bus->Bar0Va, KOSM_BUS_REG_ACK_FEATURES_LO, bus->GuestFeatures);

	/* Read BAR 0 Service Directory (16 x 64 B at 0x1000..0x13FF) */
	bus->NumServices = KosmBusReadReg32(bus->Bar0Va, KOSM_BUS_REG_NUM_SERVICES);
	if (bus->NumServices > KOSM_BUS_MAX_SERVICES)
		bus->NumServices = KOSM_BUS_MAX_SERVICES;

	for (i = 0; i < KOSM_BUS_MAX_SERVICES; i++)
		KosmBusReadServiceDesc(bus, i, &bus->ServiceDescs[i]);

	/* Locate shared Admin Page inside BAR 4 */
	if (bus->ServiceDescs[KOSM_BUS_SVC_ADMIN].shm_size >= KOSM_BUS_ADMIN_PAGE_SIZE)
		adminOff = bus->ServiceDescs[KOSM_BUS_SVC_ADMIN].shm_offset;
	else
		adminOff = KOSM_BUS_BAR4_ADMIN_OFFSET;

	if (adminOff <= bus->Bar4Len &&
	    KOSM_BUS_ADMIN_PAGE_SIZE <= bus->Bar4Len - adminOff) {
		bus->AdminPage = (struct kosm_admin_page *)(bus->Bar4Va + adminOff);
	}

	for (i = 0; i < KOSM_BUS_MAX_SERVICES; i++)
		bus->EpochSlots[i].LastEpoch = KosmBusReadServiceEpoch(bus, i);

	/* Connect Admin MSI-X vector 0 for host epoch/reset notifications */
	status = KosmBusIfRegisterMsixHandler(bus, KOSM_BUS_MSIX_ADMIN,
					      NULL, KosmBusAdminDpc, bus);
	if (!NT_SUCCESS(status)) {
		DbgPrint("kosmbus: failed to bind Admin MSI-X vector 0: %#x\n",
			 (unsigned int)status);
		goto err_cleanup;
	}

	InterlockedExchange(&bus->HardwareReady, 1);

	/* Complete guest readiness handshake in DEVICE_STATUS */
	devStatus = KosmBusReadReg32(bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS);
	if ((devStatus & KOSM_BUS_STATUS_HOST_READY) == 0u) {
		DbgPrint("kosmbus: host HOST_READY bit not yet set (status=%#x)\n",
			 (unsigned int)devStatus);
	}
	KosmBusWriteReg32(bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS,
			  (devStatus & ~KOSM_BUS_STATUS_RESET_REQ) |
				  KOSM_BUS_STATUS_GUEST_OK);

	/* Enumerate KMDF child PDOs for all enabled services */
	status = KosmBusEnumerateChildren(bus);
	if (!NT_SUCCESS(status))
		goto err_cleanup;

	DbgPrint("kosmbus: v%u.%u ready: BAR0=%llu KiB NC, BAR4=%llu MiB WB, %u MSI-X vectors, features=%#llx (ack=%#llx)\n",
		 (unsigned int)(protoVer >> 16),
		 (unsigned int)(protoVer & 0xFFFFu),
		 (unsigned long long)(bus->Bar0Len >> 10),
		 (unsigned long long)(bus->Bar4Len >> 20),
		 (unsigned int)bus->NumVectors,
		 (unsigned long long)bus->HostFeatures,
		 (unsigned long long)bus->GuestFeatures);
	return STATUS_SUCCESS;

err_cleanup:
	KosmBusUnmapHardware(bus);
	return status;
}

static NTSTATUS NTAPI KosmBusEvtDeviceReleaseHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSMBUS_DEVICE_CONTEXT bus = KosmBusGetDeviceContext(Device);

	UNREFERENCED_PARAMETER(ResourcesTranslated);

	KosmBusUnmapHardware(bus);
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmBusEvtDeviceD0Entry(
	_In_ WDFDEVICE Device,
	_In_ WDF_POWER_DEVICE_STATE PreviousState)
{
	PKOSMBUS_DEVICE_CONTEXT bus = KosmBusGetDeviceContext(Device);

	InterlockedExchange(&bus->InterruptsConnected, 1);

	if (bus->Bar0Va && InterlockedCompareExchange(&bus->HardwareReady, 0, 0)) {
		ULONG statusReg = KosmBusReadReg32(bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS);

		KosmBusWriteReg32(bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS,
				  (statusReg & ~KOSM_BUS_STATUS_RESET_REQ) |
					  KOSM_BUS_STATUS_GUEST_OK);
		if (PreviousState != WdfPowerDeviceD3Final)
			KosmBusAdminDpc(bus, KOSM_BUS_MSIX_ADMIN);
	}
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmBusEvtDeviceD0Exit(
	_In_ WDFDEVICE Device,
	_In_ WDF_POWER_DEVICE_STATE TargetState)
{
	PKOSMBUS_DEVICE_CONTEXT bus = KosmBusGetDeviceContext(Device);

	UNREFERENCED_PARAMETER(TargetState);

	InterlockedExchange(&bus->InterruptsConnected, 0);

	if (bus->Bar0Va) {
		ULONG statusReg = KosmBusReadReg32(bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS);

		KosmBusWriteReg32(bus->Bar0Va, KOSM_BUS_REG_DEVICE_STATUS,
				  statusReg & ~KOSM_BUS_STATUS_GUEST_OK);
	}
	return STATUS_SUCCESS;
}

/* ------------------------------------------------------------------------
 * KMDF Driver Entry & Device Add
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmBusEvtDeviceAdd(
	_In_ WDFDRIVER Driver,
	_Inout_ PWDFDEVICE_INIT DeviceInit)
{
	WDF_PNPPOWER_EVENT_CALLBACKS pnpCallbacks;
	WDF_CHILD_LIST_CONFIG childConfig;
	WDF_OBJECT_ATTRIBUTES devAttrs;
	WDFDEVICE device;
	PKOSMBUS_DEVICE_CONTEXT bus;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Driver);

	WdfDeviceInitSetDeviceType(DeviceInit, FILE_DEVICE_BUS_EXTENDER);

	WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpCallbacks);
	pnpCallbacks.EvtDevicePrepareHardware = KosmBusEvtDevicePrepareHardware;
	pnpCallbacks.EvtDeviceReleaseHardware = KosmBusEvtDeviceReleaseHardware;
	pnpCallbacks.EvtDeviceD0Entry = KosmBusEvtDeviceD0Entry;
	pnpCallbacks.EvtDeviceD0Exit = KosmBusEvtDeviceD0Exit;
	WdfDeviceInitSetPnpPowerEventCallbacks(DeviceInit, &pnpCallbacks);

	WDF_CHILD_LIST_CONFIG_INIT(&childConfig,
				   sizeof(KOSMBUS_PDO_IDENTIFICATION_DESCRIPTION),
				   KosmBusEvtChildListCreateDevice);
	childConfig.EvtChildListIdentificationDescriptionCompare =
		KosmBusEvtChildListCompare;
	WdfFdoInitSetDefaultChildListConfig(DeviceInit, &childConfig,
					    WDF_NO_OBJECT_ATTRIBUTES);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&devAttrs, KOSMBUS_DEVICE_CONTEXT);
	status = WdfDeviceCreate(&DeviceInit, &devAttrs, &device);
	if (!NT_SUCCESS(status))
		return status;

	bus = KosmBusGetDeviceContext(device);
	RtlZeroMemory(bus, sizeof(*bus));
	bus->Device = device;
	KeInitializeSpinLock(&bus->MsixLock);
	KeInitializeSpinLock(&bus->EpochLock);

	return STATUS_SUCCESS;
}

NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath)
{
	WDF_DRIVER_CONFIG config;

	WDF_DRIVER_CONFIG_INIT(&config, KosmBusEvtDeviceAdd);
	config.DriverPoolTag = KOSMBUS_POOL_TAG_CORE;

	return WdfDriverCreate(DriverObject,
			       RegistryPath,
			       WDF_NO_OBJECT_ATTRIBUTES,
			       &config,
			       WDF_NO_HANDLE);
}
