/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Minimal Windows PortCls / WaveRT / KS Audio header stub for host C11
 * syntax-checking of kosm_audio_wave.c.
 */

#ifndef KOSMBUS_WDK_STUB_PORTCLS_H
#define KOSMBUS_WDK_STUB_PORTCLS_H

#include <ntddk.h>

/* Kernel Streaming states & audio structures */
typedef enum _KSSTATE {
	KSSTATE_STOP = 0,
	KSSTATE_ACQUIRE = 1,
	KSSTATE_PAUSE = 2,
	KSSTATE_RUN = 3
} KSSTATE, *PKSSTATE;

typedef struct _KSAUDIO_POSITION {
	ULONGLONG PlayOffset;
	ULONGLONG WriteOffset;
} KSAUDIO_POSITION, *PKSAUDIO_POSITION;

#define WAVE_FORMAT_PCM        0x0001u
#define WAVE_FORMAT_IEEE_FLOAT 0x0003u
#define WAVE_FORMAT_EXTENSIBLE 0xFFFEu

#define SPEAKER_FRONT_LEFT     0x00000001u
#define SPEAKER_FRONT_RIGHT    0x00000002u
#define KSAUDIO_SPEAKER_STEREO (SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT)

typedef struct _WAVEFORMATEX {
	USHORT wFormatTag;
	USHORT nChannels;
	ULONG  nSamplesPerSec;
	ULONG  nAvgBytesPerSec;
	USHORT nBlockAlign;
	USHORT wBitsPerSample;
	USHORT cbSize;
} WAVEFORMATEX, *PWAVEFORMATEX;

typedef struct _WAVEFORMATEXTENSIBLE {
	WAVEFORMATEX Format;
	union {
		USHORT wValidBitsPerSample;
		USHORT wSamplesPerBlock;
		USHORT wReserved;
	} Samples;
	ULONG dwChannelMask;
	GUID  SubFormat;
} WAVEFORMATEXTENSIBLE, *PWAVEFORMATEXTENSIBLE;

typedef struct _KSDATAFORMAT {
	ULONG  FormatSize;
	ULONG  Flags;
	ULONG  SampleSize;
	ULONG  Reserved;
	GUID   MajorFormat;
	GUID   SubFormat;
	GUID   Specifier;
} KSDATAFORMAT, *PKSDATAFORMAT;

typedef struct _KSDATARANGE_AUDIO {
	KSDATAFORMAT DataRange;
	ULONG MaximumChannels;
	ULONG MinimumBitsPerSample;
	ULONG MaximumBitsPerSample;
	ULONG MinimumSampleFrequency;
	ULONG MaximumSampleFrequency;
} KSDATARANGE_AUDIO, *PKSDATARANGE_AUDIO;

/* KS Audio topology property identifiers */
#define KSPROPERTY_AUDIO_VOLUMELEVEL   1u
#define KSPROPERTY_AUDIO_MUTE          2u
#define KSPROPERTY_TYPE_GET            0x00000001u
#define KSPROPERTY_TYPE_SET            0x00000002u
#define KSPROPERTY_TYPE_BASICSUPPORT   0x00000200u

typedef struct _KSIDENTIFIER {
	GUID  Set;
	ULONG Id;
	ULONG Flags;
} KSIDENTIFIER, KSPROPERTY, *PKSPROPERTY;

typedef struct _KSPROPERTY_STEPPING_LONG {
	ULONG SteppingDelta;
	ULONG Reserved;
	struct {
		LONG SignedMinimum;
		LONG SignedMaximum;
	} Bounds;
} KSPROPERTY_STEPPING_LONG, *PKSPROPERTY_STEPPING_LONG;

/* PortCls adapter entry points */
typedef NTSTATUS (NTAPI *PCPFNSTARTDEVICE)(
	PDEVICE_OBJECT DeviceObject,
	PIRP Irp,
	PVOID ResourceList);

typedef NTSTATUS (NTAPI *PDRIVER_ADD_DEVICE)(
	PDRIVER_OBJECT DriverObject,
	PDEVICE_OBJECT PhysicalDeviceObject);

extern NTSTATUS NTAPI PcInitializeAdapterDriver(
	PDRIVER_OBJECT DriverObject,
	PUNICODE_STRING RegistryPathName,
	PDRIVER_ADD_DEVICE AddDevice);

extern NTSTATUS NTAPI PcAddAdapterDevice(
	PDRIVER_OBJECT DriverObject,
	PDEVICE_OBJECT PhysicalDeviceObject,
	PCPFNSTARTDEVICE StartDevice,
	ULONG MaxObjects,
	ULONG DeviceExtensionSize);

extern NTSTATUS NTAPI PcRegisterSubdevice(
	PDEVICE_OBJECT DeviceObject,
	PCWSTR Name,
	PVOID Unknown);

extern NTSTATUS NTAPI PcRegisterPhysicalConnection(
	PDEVICE_OBJECT DeviceObject,
	PVOID FromUnknown,
	ULONG FromPin,
	PVOID ToUnknown,
	ULONG ToPin);

#endif /* KOSMBUS_WDK_STUB_PORTCLS_H */
