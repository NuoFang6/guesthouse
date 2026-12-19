/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Minimal KMDF (<wdf.h>) header stub for host C11 syntax-checking.
 */

#ifndef KOSMBUS_WDK_STUB_WDF_H
#define KOSMBUS_WDK_STUB_WDF_H

#include <ntddk.h>

typedef struct _WDFDRIVER__ *WDFDRIVER;
typedef struct _WDFDEVICE__ *WDFDEVICE;
typedef struct _WDFDEVICE_INIT WDFDEVICE_INIT, *PWDFDEVICE_INIT;
typedef struct _WDFINTERRUPT__ *WDFINTERRUPT;
typedef struct _WDFSPINLOCK__ *WDFSPINLOCK;
typedef struct _WDFQUEUE__ *WDFQUEUE;
typedef struct _WDFREQUEST__ *WDFREQUEST;
typedef struct _WDFFILEOBJECT__ *WDFFILEOBJECT;
typedef struct _WDFWORKITEM__ *WDFWORKITEM;
typedef struct _WDFTIMER__ *WDFTIMER;
typedef struct _WDFCHILDLIST__ *WDFCHILDLIST;
typedef struct _WDFMEMORY__ *WDFMEMORY;
typedef struct _WDFCMRESLIST__ *WDFCMRESLIST;
typedef PVOID WDFOBJECT;

#define WDF_NO_HANDLE            ((WDFOBJECT)0)
#define WDF_NO_OBJECT_ATTRIBUTES ((PWDF_OBJECT_ATTRIBUTES)0)

typedef enum _WDF_TRI_STATE {
	WdfFalse = 0,
	WdfTrue = 1,
	WdfUseDefault = 2
} WDF_TRI_STATE;

typedef enum _WDF_EXECUTION_LEVEL {
	WdfExecutionLevelInvalid = 0,
	WdfExecutionLevelInheritFromParent,
	WdfExecutionLevelPassive,
	WdfExecutionLevelDispatch
} WDF_EXECUTION_LEVEL;

typedef enum _WDF_SYNCHRONIZATION_SCOPE {
	WdfSynchronizationScopeInvalid = 0,
	WdfSynchronizationScopeInheritFromParent,
	WdfSynchronizationScopeDevice,
	WdfSynchronizationScopeQueue,
	WdfSynchronizationScopeNone
} WDF_SYNCHRONIZATION_SCOPE;

typedef enum _WDF_POWER_DEVICE_STATE {
	WdfPowerDeviceInvalid = 0,
	WdfPowerDeviceD0,
	WdfPowerDeviceD1,
	WdfPowerDeviceD2,
	WdfPowerDeviceD3,
	WdfPowerDeviceD3Final,
	WdfPowerDevicePrepareForHibernation
} WDF_POWER_DEVICE_STATE;

typedef enum _WDF_DEVICE_IO_TYPE {
	WdfDeviceIoUndefined = 0,
	WdfDeviceIoNeither,
	WdfDeviceIoBuffered,
	WdfDeviceIoDirect,
	WdfDeviceIoBufferedOrDirect
} WDF_DEVICE_IO_TYPE;

typedef enum _WDF_IO_QUEUE_DISPATCH_TYPE {
	WdfIoQueueDispatchInvalid = 0,
	WdfIoQueueDispatchSequential,
	WdfIoQueueDispatchParallel,
	WdfIoQueueDispatchManual
} WDF_IO_QUEUE_DISPATCH_TYPE;

typedef struct _WDF_OBJECT_CONTEXT_TYPE_INFO {
	ULONG Size;
	PCSTR ContextName;
	SIZE_T ContextSize;
} WDF_OBJECT_CONTEXT_TYPE_INFO, *PWDF_OBJECT_CONTEXT_TYPE_INFO;
typedef const WDF_OBJECT_CONTEXT_TYPE_INFO *PCWDF_OBJECT_CONTEXT_TYPE_INFO;

typedef VOID (NTAPI *PFN_WDF_OBJECT_CONTEXT_CLEANUP)(WDFOBJECT Object);
typedef VOID (NTAPI *PFN_WDF_OBJECT_CONTEXT_DESTROY)(WDFOBJECT Object);

typedef struct _WDF_OBJECT_ATTRIBUTES {
	ULONG Size;
	PFN_WDF_OBJECT_CONTEXT_CLEANUP EvtCleanupCallback;
	PFN_WDF_OBJECT_CONTEXT_DESTROY EvtDestroyCallback;
	WDF_EXECUTION_LEVEL ExecutionLevel;
	WDF_SYNCHRONIZATION_SCOPE SynchronizationScope;
	WDFOBJECT ParentObject;
	SIZE_T ContextSizeOverride;
	PCWDF_OBJECT_CONTEXT_TYPE_INFO ContextTypeInfo;
} WDF_OBJECT_ATTRIBUTES, *PWDF_OBJECT_ATTRIBUTES;

extern PVOID NTAPI WdfObjectGetTypedContextWorker(
	WDFOBJECT Handle,
	PCWDF_OBJECT_CONTEXT_TYPE_INFO TypeInfo);

#define WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(TYPE, castingfunction)              \
	static const WDF_OBJECT_CONTEXT_TYPE_INFO                              \
		_WDF_##TYPE##_TYPE_INFO = {                                    \
			sizeof(WDF_OBJECT_CONTEXT_TYPE_INFO),                  \
			#TYPE,                                                 \
			sizeof(TYPE)                                           \
		};                                                             \
	static inline TYPE *castingfunction(WDFOBJECT Handle)                  \
	{                                                                      \
		return (TYPE *)WdfObjectGetTypedContextWorker(                 \
			Handle, &_WDF_##TYPE##_TYPE_INFO);                     \
	}

#define WDF_OBJECT_ATTRIBUTES_INIT(Attributes)                                 \
	do {                                                                   \
		RtlZeroMemory((Attributes), sizeof(WDF_OBJECT_ATTRIBUTES));    \
		(Attributes)->Size = sizeof(WDF_OBJECT_ATTRIBUTES);            \
		(Attributes)->ExecutionLevel = WdfExecutionLevelInheritFromParent; \
		(Attributes)->SynchronizationScope = WdfSynchronizationScopeInheritFromParent; \
	} while (0)

#define WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(Attributes, ContextType)       \
	do {                                                                   \
		WDF_OBJECT_ATTRIBUTES_INIT(Attributes);                        \
		(Attributes)->ContextTypeInfo = &_WDF_##ContextType##_TYPE_INFO; \
	} while (0)

/* Driver config */
typedef NTSTATUS (NTAPI *PFN_WDF_DRIVER_DEVICE_ADD)(
	WDFDRIVER Driver, PWDFDEVICE_INIT DeviceInit);
typedef VOID (NTAPI *PFN_WDF_DRIVER_UNLOAD)(WDFDRIVER Driver);

typedef struct _WDF_DRIVER_CONFIG {
	ULONG Size;
	PFN_WDF_DRIVER_DEVICE_ADD EvtDriverDeviceAdd;
	PFN_WDF_DRIVER_UNLOAD EvtDriverUnload;
	ULONG DriverInitFlags;
	ULONG DriverPoolTag;
} WDF_DRIVER_CONFIG, *PWDF_DRIVER_CONFIG;

static inline VOID WDF_DRIVER_CONFIG_INIT(
	PWDF_DRIVER_CONFIG Config,
	PFN_WDF_DRIVER_DEVICE_ADD EvtDriverDeviceAdd)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->EvtDriverDeviceAdd = EvtDriverDeviceAdd;
}

/* PnP / Power callbacks */
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_PREPARE_HARDWARE)(
	WDFDEVICE Device, WDFCMRESLIST ResourcesRaw, WDFCMRESLIST ResourcesTranslated);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_RELEASE_HARDWARE)(
	WDFDEVICE Device, WDFCMRESLIST ResourcesTranslated);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_D0_ENTRY)(
	WDFDEVICE Device, WDF_POWER_DEVICE_STATE PreviousState);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_D0_EXIT)(
	WDFDEVICE Device, WDF_POWER_DEVICE_STATE TargetState);

typedef struct _WDF_PNPPOWER_EVENT_CALLBACKS {
	ULONG Size;
	PFN_WDF_DEVICE_D0_ENTRY EvtDeviceD0Entry;
	PFN_WDF_DEVICE_D0_EXIT EvtDeviceD0Exit;
	PFN_WDF_DEVICE_PREPARE_HARDWARE EvtDevicePrepareHardware;
	PFN_WDF_DEVICE_RELEASE_HARDWARE EvtDeviceReleaseHardware;
} WDF_PNPPOWER_EVENT_CALLBACKS, *PWDF_PNPPOWER_EVENT_CALLBACKS;

static inline VOID WDF_PNPPOWER_EVENT_CALLBACKS_INIT(
	PWDF_PNPPOWER_EVENT_CALLBACKS Callbacks)
{
	RtlZeroMemory(Callbacks, sizeof(*Callbacks));
	Callbacks->Size = sizeof(*Callbacks);
}

/* Interrupt config */
typedef BOOLEAN (NTAPI *PFN_WDF_INTERRUPT_ISR)(WDFINTERRUPT Interrupt, ULONG MessageID);
typedef VOID (NTAPI *PFN_WDF_INTERRUPT_DPC)(WDFINTERRUPT Interrupt, WDFOBJECT AssociatedObject);

typedef struct _WDF_INTERRUPT_CONFIG {
	ULONG Size;
	WDFSPINLOCK SpinLock;
	WDF_TRI_STATE ShareVector;
	BOOLEAN FloatingSave;
	BOOLEAN AutomaticSerialization;
	PFN_WDF_INTERRUPT_ISR EvtInterruptIsr;
	PFN_WDF_INTERRUPT_DPC EvtInterruptDpc;
	PCM_PARTIAL_RESOURCE_DESCRIPTOR InterruptRaw;
	PCM_PARTIAL_RESOURCE_DESCRIPTOR InterruptTranslated;
} WDF_INTERRUPT_CONFIG, *PWDF_INTERRUPT_CONFIG;

static inline VOID WDF_INTERRUPT_CONFIG_INIT(
	PWDF_INTERRUPT_CONFIG Config,
	PFN_WDF_INTERRUPT_ISR EvtInterruptIsr,
	PFN_WDF_INTERRUPT_DPC EvtInterruptDpc)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->EvtInterruptIsr = EvtInterruptIsr;
	Config->EvtInterruptDpc = EvtInterruptDpc;
	Config->ShareVector = WdfUseDefault;
}

/* Query interface config */
typedef struct _WDF_QUERY_INTERFACE_CONFIG {
	ULONG Size;
	PINTERFACE Interface;
	PCGUID InterfaceType;
	BOOLEAN SendQueryToParentStack;
	BOOLEAN ImportInterface;
} WDF_QUERY_INTERFACE_CONFIG, *PWDF_QUERY_INTERFACE_CONFIG;

static inline VOID WDF_QUERY_INTERFACE_CONFIG_INIT(
	PWDF_QUERY_INTERFACE_CONFIG Config,
	PINTERFACE Interface,
	PCGUID InterfaceType,
	PVOID UnusedCallback)
{
	UNREFERENCED_PARAMETER(UnusedCallback);
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->Interface = Interface;
	Config->InterfaceType = InterfaceType;
}

/* Dynamic ChildList & PDO enumeration */
typedef struct _WDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER {
	ULONG IdentificationDescriptionSize;
} WDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER, *PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER;

typedef struct _WDF_CHILD_ADDRESS_DESCRIPTION_HEADER {
	ULONG AddressDescriptionSize;
} WDF_CHILD_ADDRESS_DESCRIPTION_HEADER, *PWDF_CHILD_ADDRESS_DESCRIPTION_HEADER;

typedef NTSTATUS (NTAPI *PFN_WDF_CHILD_LIST_CREATE_DEVICE)(
	WDFCHILDLIST ChildList,
	PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER IdentificationDescription,
	PWDFDEVICE_INIT ChildInit);

typedef BOOLEAN (NTAPI *PFN_WDF_CHILD_LIST_IDENTIFICATION_DESCRIPTION_COMPARE)(
	WDFCHILDLIST ChildList,
	PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER FirstIdentificationDescription,
	PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER SecondIdentificationDescription);

typedef struct _WDF_CHILD_LIST_CONFIG {
	ULONG Size;
	ULONG IdentificationDescriptionSize;
	ULONG AddressDescriptionSize;
	PFN_WDF_CHILD_LIST_CREATE_DEVICE EvtChildListCreateDevice;
	PFN_WDF_CHILD_LIST_IDENTIFICATION_DESCRIPTION_COMPARE EvtChildListIdentificationDescriptionCompare;
} WDF_CHILD_LIST_CONFIG, *PWDF_CHILD_LIST_CONFIG;

static inline VOID WDF_CHILD_LIST_CONFIG_INIT(
	PWDF_CHILD_LIST_CONFIG Config,
	ULONG IdentificationDescriptionSize,
	PFN_WDF_CHILD_LIST_CREATE_DEVICE EvtChildListCreateDevice)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->IdentificationDescriptionSize = IdentificationDescriptionSize;
	Config->EvtChildListCreateDevice = EvtChildListCreateDevice;
}

typedef struct _WDF_DEVICE_PNP_CAPABILITIES {
	ULONG Size;
	WDF_TRI_STATE LockSupported;
	WDF_TRI_STATE EjectSupported;
	WDF_TRI_STATE Removable;
	WDF_TRI_STATE DockDevice;
	WDF_TRI_STATE UniqueID;
	WDF_TRI_STATE SilentInstall;
	WDF_TRI_STATE SurpriseRemovalOK;
	WDF_TRI_STATE HardwareDisabled;
	WDF_TRI_STATE NoDisplayInUI;
	ULONG Address;
	ULONG UINumber;
} WDF_DEVICE_PNP_CAPABILITIES, *PWDF_DEVICE_PNP_CAPABILITIES;

static inline VOID WDF_DEVICE_PNP_CAPABILITIES_INIT(
	PWDF_DEVICE_PNP_CAPABILITIES Caps)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->LockSupported = WdfUseDefault;
	Caps->EjectSupported = WdfUseDefault;
	Caps->Removable = WdfUseDefault;
	Caps->DockDevice = WdfUseDefault;
	Caps->UniqueID = WdfUseDefault;
	Caps->SilentInstall = WdfUseDefault;
	Caps->SurpriseRemovalOK = WdfUseDefault;
	Caps->HardwareDisabled = WdfUseDefault;
	Caps->NoDisplayInUI = WdfUseDefault;
	Caps->Address = 0xFFFFFFFFu;
	Caps->UINumber = 0xFFFFFFFFu;
}

/* File & I/O Queue config */
typedef VOID (NTAPI *PFN_WDF_DEVICE_FILE_CREATE)(
	WDFDEVICE Device, WDFREQUEST Request, WDFFILEOBJECT FileObject);
typedef VOID (NTAPI *PFN_WDF_FILE_CLOSE)(WDFFILEOBJECT FileObject);
typedef VOID (NTAPI *PFN_WDF_FILE_CLEANUP)(WDFFILEOBJECT FileObject);

typedef struct _WDF_FILEOBJECT_CONFIG {
	ULONG Size;
	PFN_WDF_DEVICE_FILE_CREATE EvtDeviceFileCreate;
	PFN_WDF_FILE_CLOSE EvtFileClose;
	PFN_WDF_FILE_CLEANUP EvtFileCleanup;
	WDF_TRI_STATE AutoForwardCleanupClose;
	ULONG FileObjectClass;
} WDF_FILEOBJECT_CONFIG, *PWDF_FILEOBJECT_CONFIG;

static inline VOID WDF_FILEOBJECT_CONFIG_INIT(
	PWDF_FILEOBJECT_CONFIG Config,
	PFN_WDF_DEVICE_FILE_CREATE EvtDeviceFileCreate,
	PFN_WDF_FILE_CLOSE EvtFileClose,
	PFN_WDF_FILE_CLEANUP EvtFileCleanup)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->EvtDeviceFileCreate = EvtDeviceFileCreate;
	Config->EvtFileClose = EvtFileClose;
	Config->EvtFileCleanup = EvtFileCleanup;
	Config->AutoForwardCleanupClose = WdfUseDefault;
}

typedef VOID (NTAPI *PFN_WDF_IO_QUEUE_IO_READ)(
	WDFQUEUE Queue, WDFREQUEST Request, SIZE_T Length);
typedef VOID (NTAPI *PFN_WDF_IO_QUEUE_IO_WRITE)(
	WDFQUEUE Queue, WDFREQUEST Request, SIZE_T Length);
typedef VOID (NTAPI *PFN_WDF_IO_QUEUE_IO_DEVICE_CONTROL)(
	WDFQUEUE Queue, WDFREQUEST Request, SIZE_T OutputBufferLength,
	SIZE_T InputBufferLength, ULONG IoControlCode);

typedef struct _WDF_IO_QUEUE_CONFIG {
	ULONG Size;
	WDF_IO_QUEUE_DISPATCH_TYPE DispatchType;
	WDF_TRI_STATE PowerManaged;
	BOOLEAN AllowZeroLengthRequests;
	BOOLEAN DefaultQueue;
	PFN_WDF_IO_QUEUE_IO_READ EvtIoRead;
	PFN_WDF_IO_QUEUE_IO_WRITE EvtIoWrite;
	PFN_WDF_IO_QUEUE_IO_DEVICE_CONTROL EvtIoDeviceControl;
} WDF_IO_QUEUE_CONFIG, *PWDF_IO_QUEUE_CONFIG;

static inline VOID WDF_IO_QUEUE_CONFIG_INIT(
	PWDF_IO_QUEUE_CONFIG Config,
	WDF_IO_QUEUE_DISPATCH_TYPE DispatchType)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->DispatchType = DispatchType;
	Config->PowerManaged = WdfUseDefault;
}

static inline VOID WDF_IO_QUEUE_CONFIG_INIT_DEFAULT_QUEUE(
	PWDF_IO_QUEUE_CONFIG Config,
	WDF_IO_QUEUE_DISPATCH_TYPE DispatchType)
{
	WDF_IO_QUEUE_CONFIG_INIT(Config, DispatchType);
	Config->DefaultQueue = TRUE;
}

/* WorkItem & Timer config */
typedef VOID (NTAPI *PFN_WDF_WORKITEM)(WDFWORKITEM WorkItem);
typedef struct _WDF_WORKITEM_CONFIG {
	ULONG Size;
	PFN_WDF_WORKITEM EvtWorkItemFunc;
	BOOLEAN AutomaticSerialization;
} WDF_WORKITEM_CONFIG, *PWDF_WORKITEM_CONFIG;

static inline VOID WDF_WORKITEM_CONFIG_INIT(
	PWDF_WORKITEM_CONFIG Config,
	PFN_WDF_WORKITEM EvtWorkItemFunc)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->EvtWorkItemFunc = EvtWorkItemFunc;
	Config->AutomaticSerialization = FALSE;
}

typedef VOID (NTAPI *PFN_WDF_TIMER)(WDFTIMER Timer);
typedef struct _WDF_TIMER_CONFIG {
	ULONG Size;
	PFN_WDF_TIMER EvtTimerFunc;
	ULONG Period;
	BOOLEAN AutomaticSerialization;
	ULONG TolerableDelay;
} WDF_TIMER_CONFIG, *PWDF_TIMER_CONFIG;

static inline VOID WDF_TIMER_CONFIG_INIT(
	PWDF_TIMER_CONFIG Config,
	PFN_WDF_TIMER EvtTimerFunc)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->EvtTimerFunc = EvtTimerFunc;
	Config->AutomaticSerialization = FALSE;
}

#define WDF_REL_TIMEOUT_IN_MS(Time) ((LONGLONG)(Time) * -10000LL)

/* KMDF API declarations */
extern NTSTATUS NTAPI WdfDriverCreate(PDRIVER_OBJECT DriverObject,
				      PCUNICODE_STRING RegistryPath,
				      PWDF_OBJECT_ATTRIBUTES DriverAttributes,
				      PWDF_DRIVER_CONFIG DriverConfig,
				      WDFDRIVER *Driver);
extern VOID NTAPI WdfDeviceInitSetPnpPowerEventCallbacks(
	PWDFDEVICE_INIT DeviceInit, PWDF_PNPPOWER_EVENT_CALLBACKS Callbacks);
extern VOID NTAPI WdfDeviceInitSetDeviceType(PWDFDEVICE_INIT DeviceInit,
					     DEVICE_TYPE DeviceType);
extern VOID NTAPI WdfDeviceInitSetIoType(PWDFDEVICE_INIT DeviceInit,
					 WDF_DEVICE_IO_TYPE IoType);
extern VOID NTAPI WdfDeviceInitSetExclusive(PWDFDEVICE_INIT DeviceInit,
					    BOOLEAN IsExclusiveObject);
extern VOID NTAPI WdfDeviceInitSetFileObjectConfig(
	PWDFDEVICE_INIT DeviceInit, PWDF_FILEOBJECT_CONFIG FileObjectConfig,
	PWDF_OBJECT_ATTRIBUTES FileObjectAttributes);
extern NTSTATUS NTAPI WdfDeviceInitAssignName(PWDFDEVICE_INIT DeviceInit,
					      PCUNICODE_STRING DeviceName);
extern NTSTATUS NTAPI WdfDeviceInitAssignSDDLString(PWDFDEVICE_INIT DeviceInit,
						    PCUNICODE_STRING SDDLString);
extern VOID NTAPI WdfFdoInitSetDefaultChildListConfig(
	PWDFDEVICE_INIT DeviceInit, PWDF_CHILD_LIST_CONFIG Config,
	PWDF_OBJECT_ATTRIBUTES DefaultChildListAttributes);
extern NTSTATUS NTAPI WdfDeviceCreate(PWDFDEVICE_INIT *DeviceInit,
				      PWDF_OBJECT_ATTRIBUTES DeviceAttributes,
				      WDFDEVICE *Device);
extern PDEVICE_OBJECT NTAPI WdfDeviceWdmGetDeviceObject(WDFDEVICE Device);
extern WDFDRIVER NTAPI WdfDeviceGetDriver(WDFDEVICE Device);
extern WDFCHILDLIST NTAPI WdfFdoGetDefaultChildList(WDFDEVICE Fdo);
extern WDFDEVICE NTAPI WdfChildListGetDevice(WDFCHILDLIST ChildList);
extern VOID NTAPI WdfChildListBeginScan(WDFCHILDLIST ChildList);
extern VOID NTAPI WdfChildListEndScan(WDFCHILDLIST ChildList);
extern NTSTATUS NTAPI WdfChildListAddOrUpdateChildDescriptionAsPresent(
	WDFCHILDLIST ChildList,
	PWDF_CHILD_IDENTIFICATION_DESCRIPTION_HEADER IdentificationDescription,
	PWDF_CHILD_ADDRESS_DESCRIPTION_HEADER AddressDescription);
extern PWDFDEVICE_INIT NTAPI WdfPdoInitAllocate(WDFDEVICE ParentDevice);
extern NTSTATUS NTAPI WdfPdoInitAssignDeviceID(PWDFDEVICE_INIT DeviceInit,
					       PCUNICODE_STRING DeviceID);
extern NTSTATUS NTAPI WdfPdoInitAddHardwareID(PWDFDEVICE_INIT DeviceInit,
					      PCUNICODE_STRING HardwareID);
extern NTSTATUS NTAPI WdfPdoInitAddCompatibleID(PWDFDEVICE_INIT DeviceInit,
						PCUNICODE_STRING CompatibleID);
extern NTSTATUS NTAPI WdfPdoInitAssignInstanceID(PWDFDEVICE_INIT DeviceInit,
						 PCUNICODE_STRING InstanceID);
extern NTSTATUS NTAPI WdfPdoInitAddDeviceText(PWDFDEVICE_INIT DeviceInit,
					      PCUNICODE_STRING DeviceDescription,
					      PCUNICODE_STRING DeviceLocation,
					      ULONG LocaleId);
extern VOID NTAPI WdfPdoInitSetDefaultLocale(PWDFDEVICE_INIT DeviceInit,
					     ULONG LocaleId);
extern VOID NTAPI WdfDeviceSetPnpCapabilities(WDFDEVICE Device,
					      PWDF_DEVICE_PNP_CAPABILITIES PnpCapabilities);
extern NTSTATUS NTAPI WdfFdoAddStaticChild(WDFDEVICE Fdo, WDFDEVICE Child);
extern NTSTATUS NTAPI WdfDeviceAddQueryInterface(WDFDEVICE Device,
						 PWDF_QUERY_INTERFACE_CONFIG InterfaceConfig);
extern NTSTATUS NTAPI WdfFdoQueryForInterface(WDFDEVICE Fdo,
					      PCGUID InterfaceType,
					      PINTERFACE Interface,
					      USHORT Size, USHORT Version,
					      PVOID InterfaceSpecificData);
extern NTSTATUS NTAPI WdfDeviceCreateSymbolicLink(WDFDEVICE Device,
						  PCUNICODE_STRING SymbolicLinkName);
extern NTSTATUS NTAPI WdfDeviceCreateDeviceInterface(WDFDEVICE Device,
						     PCGUID InterfaceClassGUID,
						     PCUNICODE_STRING ReferenceString);
extern PWDFDEVICE_INIT NTAPI WdfControlDeviceInitAllocate(
	WDFDRIVER Driver, PCUNICODE_STRING SDDLString);
extern VOID NTAPI WdfControlFinishInitializing(WDFDEVICE Device);
extern VOID NTAPI WdfDeviceInitFree(PWDFDEVICE_INIT DeviceInit);
extern VOID NTAPI WdfObjectDelete(WDFOBJECT Object);
extern ULONG NTAPI WdfCmResourceListGetCount(WDFCMRESLIST List);
extern PCM_PARTIAL_RESOURCE_DESCRIPTOR NTAPI WdfCmResourceListGetDescriptor(
	WDFCMRESLIST List, ULONG Index);
extern NTSTATUS NTAPI WdfInterruptCreate(WDFDEVICE Device,
					 PWDF_INTERRUPT_CONFIG Configuration,
					 PWDF_OBJECT_ATTRIBUTES Attributes,
					 WDFINTERRUPT *Interrupt);
extern BOOLEAN NTAPI WdfInterruptQueueDpcForIsr(WDFINTERRUPT Interrupt);
extern VOID NTAPI WdfInterruptAcquireLock(WDFINTERRUPT Interrupt);
extern VOID NTAPI WdfInterruptReleaseLock(WDFINTERRUPT Interrupt);
extern WDFDEVICE NTAPI WdfInterruptGetDevice(WDFINTERRUPT Interrupt);
extern NTSTATUS NTAPI WdfSpinLockCreate(PWDF_OBJECT_ATTRIBUTES SpinLockAttributes,
					WDFSPINLOCK *SpinLock);
extern VOID NTAPI WdfSpinLockAcquire(WDFSPINLOCK SpinLock);
extern VOID NTAPI WdfSpinLockRelease(WDFSPINLOCK SpinLock);
extern NTSTATUS NTAPI WdfIoQueueCreate(WDFDEVICE Device,
				       PWDF_IO_QUEUE_CONFIG Config,
				       PWDF_OBJECT_ATTRIBUTES QueueAttributes,
				       WDFQUEUE *Queue);
extern WDFDEVICE NTAPI WdfIoQueueGetDevice(WDFQUEUE Queue);
extern NTSTATUS NTAPI WdfIoQueueRetrieveNextRequest(WDFQUEUE Queue,
						    WDFREQUEST *OutRequest);
extern VOID NTAPI WdfIoQueuePurgeSynchronously(WDFQUEUE Queue);
extern NTSTATUS NTAPI WdfRequestForwardToIoQueue(WDFREQUEST Request,
						 WDFQUEUE DestinationQueue);
extern VOID NTAPI WdfRequestComplete(WDFREQUEST Request, NTSTATUS Status);
extern VOID NTAPI WdfRequestCompleteWithInformation(WDFREQUEST Request,
						    NTSTATUS Status,
						    ULONG_PTR Information);
extern NTSTATUS NTAPI WdfRequestRetrieveOutputBuffer(WDFREQUEST Request,
						     SIZE_T MinimumRequiredSize,
						     PVOID *Buffer,
						     SIZE_T *Length);
extern NTSTATUS NTAPI WdfRequestRetrieveInputBuffer(WDFREQUEST Request,
						    SIZE_T MinimumRequiredLength,
						    PVOID *Buffer,
						    SIZE_T *Length);
extern WDFDEVICE NTAPI WdfFileObjectGetDevice(WDFFILEOBJECT FileObject);
extern NTSTATUS NTAPI WdfWorkItemCreate(PWDF_WORKITEM_CONFIG Config,
					PWDF_OBJECT_ATTRIBUTES Attributes,
					WDFWORKITEM *WorkItem);
extern VOID NTAPI WdfWorkItemEnqueue(WDFWORKITEM WorkItem);
extern VOID NTAPI WdfWorkItemFlush(WDFWORKITEM WorkItem);
extern WDFOBJECT NTAPI WdfWorkItemGetParentObject(WDFWORKITEM WorkItem);
extern NTSTATUS NTAPI WdfTimerCreate(PWDF_TIMER_CONFIG Config,
				     PWDF_OBJECT_ATTRIBUTES Attributes,
				     WDFTIMER *Timer);
extern BOOLEAN NTAPI WdfTimerStart(WDFTIMER Timer, LONGLONG DueTime);
extern BOOLEAN NTAPI WdfTimerStop(WDFTIMER Timer, BOOLEAN Wait);
extern WDFOBJECT NTAPI WdfTimerGetParentObject(WDFTIMER Timer);

/* Standard SDDL string for device objects */
extern const UNICODE_STRING SDDL_DEVOBJ_SYS_ALL_ADM_RWX_WORLD_RW_RES_R;

#endif /* KOSMBUS_WDK_STUB_WDF_H */
