/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Minimal Windows Virtual HID Framework (<vhf.h>) stub for host C11
 * syntax-checking of kosm_input_hid.c.
 */

#ifndef KOSMBUS_WDK_STUB_VHF_H
#define KOSMBUS_WDK_STUB_VHF_H

#include <ntddk.h>

typedef PVOID VHFHANDLE, *PVHFHANDLE;
typedef PVOID VHFOPERATIONHANDLE;

typedef struct _HID_XFER_PACKET {
	PUCHAR reportBuffer;
	ULONG  reportBufferLen;
	UCHAR  reportId;
} HID_XFER_PACKET, *PHID_XFER_PACKET;

typedef VOID (NTAPI *PFN_VHF_CLEANUP)(PVOID VhfClientContext);
typedef VOID (NTAPI *PFN_VHF_ASYNC_OPERATION)(
	PVOID VhfClientContext,
	VHFOPERATIONHANDLE VhfOperationHandle,
	PVOID VhfOperationContext,
	PHID_XFER_PACKET HidTransferPacket);

typedef struct _VHF_CONFIG {
	ULONG Size;
	PVOID VhfClientContext;
	ULONG OperationContextSize;
	PDEVICE_OBJECT FileHandle;
	PDEVICE_OBJECT DeviceObject;
	USHORT VendorID;
	USHORT ProductID;
	USHORT VersionNumber;
	GUID ContainerID;
	USHORT InstanceIDLength;
	PWSTR InstanceID;
	USHORT ReportDescriptorLength;
	PUCHAR ReportDescriptor;
	PFN_VHF_CLEANUP EvtVhfCleanup;
	PFN_VHF_ASYNC_OPERATION EvtVhfReadyForNextReadReport;
	PFN_VHF_ASYNC_OPERATION EvtVhfAsyncOperationGetFeature;
	PFN_VHF_ASYNC_OPERATION EvtVhfAsyncOperationSetFeature;
	PFN_VHF_ASYNC_OPERATION EvtVhfAsyncOperationWriteReport;
	PFN_VHF_ASYNC_OPERATION EvtVhfAsyncOperationGetInputReport;
	USHORT HardwareIDsLength;
	PWSTR HardwareIDs;
} VHF_CONFIG, *PVHF_CONFIG;

static inline VOID VHF_CONFIG_INIT(
	PVHF_CONFIG Config,
	PDEVICE_OBJECT DeviceObject,
	USHORT ReportDescriptorLength,
	PUCHAR ReportDescriptor)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->DeviceObject = DeviceObject;
	Config->ReportDescriptorLength = ReportDescriptorLength;
	Config->ReportDescriptor = ReportDescriptor;
}

extern NTSTATUS NTAPI VhfCreate(PVHF_CONFIG VhfConfig, PVHFHANDLE VhfHandle);
extern NTSTATUS NTAPI VhfStart(VHFHANDLE VhfHandle);
extern NTSTATUS NTAPI VhfReadReportSubmit(VHFHANDLE VhfHandle,
					  PHID_XFER_PACKET HidTransferPacket);
extern NTSTATUS NTAPI VhfAsyncOperationComplete(VHFOPERATIONHANDLE VhfOperationHandle,
						NTSTATUS CompletionStatus);
extern VOID NTAPI VhfDelete(VHFHANDLE VhfHandle, BOOLEAN Wait);

#endif /* KOSMBUS_WDK_STUB_VHF_H */
