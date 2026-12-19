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

typedef union _KSDATAFORMAT {
	struct {
		ULONG  FormatSize;
		ULONG  Flags;
		ULONG  SampleSize;
		ULONG  Reserved;
		GUID   MajorFormat;
		GUID   SubFormat;
		GUID   Specifier;
	};
	LONGLONG Alignment;
} KSDATAFORMAT, *PKSDATAFORMAT, KSDATARANGE, *PKSDATARANGE;

typedef struct _KSDATAFORMAT_WAVEFORMATEX {
	KSDATAFORMAT DataFormat;
	WAVEFORMATEX WaveFormatEx;
} KSDATAFORMAT_WAVEFORMATEX, *PKSDATAFORMAT_WAVEFORMATEX;

typedef struct _KSDATAFORMAT_WAVEFORMATEXTENSIBLE {
	KSDATAFORMAT         DataFormat;
	WAVEFORMATEXTENSIBLE WaveFormatExt;
} KSDATAFORMAT_WAVEFORMATEXTENSIBLE, *PKSDATAFORMAT_WAVEFORMATEXTENSIBLE;

typedef struct _KSDATARANGE_AUDIO {
	KSDATARANGE DataRange;
	ULONG MaximumChannels;
	ULONG MinimumBitsPerSample;
	ULONG MaximumBitsPerSample;
	ULONG MinimumSampleFrequency;
	ULONG MaximumSampleFrequency;
} KSDATARANGE_AUDIO, *PKSDATARANGE_AUDIO;

typedef struct _KSRTAUDIO_HWLATENCY {
	ULONG FifoSize;
	ULONG ChipsetDelay;
	ULONG CodecDelay;
} KSRTAUDIO_HWLATENCY, *PKSRTAUDIO_HWLATENCY;

typedef struct _KSRTAUDIO_HWREGISTER {
	PVOID     Register;
	ULONG     Width;
	ULONGLONG Numerator;
	ULONGLONG Denominator;
	ULONG     Accuracy;
} KSRTAUDIO_HWREGISTER, *PKSRTAUDIO_HWREGISTER;

/* KS Audio topology property identifiers */
#define KSPROPERTY_AUDIO_VOLUMELEVEL   1u
#define KSPROPERTY_AUDIO_MUTE          2u
#define KSPROPERTY_TYPE_GET            0x00000001u
#define KSPROPERTY_TYPE_SET            0x00000002u
#define KSPROPERTY_TYPE_BASICSUPPORT   0x00000200u

#define PCPROPERTY_ITEM_FLAG_GET          KSPROPERTY_TYPE_GET
#define PCPROPERTY_ITEM_FLAG_SET          KSPROPERTY_TYPE_SET
#define PCPROPERTY_ITEM_FLAG_BASICSUPPORT KSPROPERTY_TYPE_BASICSUPPORT

#define KSPROPERTY_MEMBER_STEPPEDRANGES            0x00000002u
#define KSPROPERTY_MEMBER_FLAG_BASICSUPPORT_UNIFORM 0x00000004u

#define VT_I4   3u
#define VT_BOOL 11u

typedef struct _KSIDENTIFIER {
	GUID  Set;
	ULONG Id;
	ULONG Flags;
} KSIDENTIFIER, KSPROPERTY, *PKSPROPERTY, KSPIN_INTERFACE, KSPIN_MEDIUM;

typedef struct _KSPROPERTY_DESCRIPTION {
	ULONG        AccessFlags;
	ULONG        DescriptionSize;
	KSIDENTIFIER PropTypeSet;
	ULONG        MembersListCount;
	ULONG        Reserved;
} KSPROPERTY_DESCRIPTION, *PKSPROPERTY_DESCRIPTION;

typedef struct _KSPROPERTY_MEMBERSHEADER {
	ULONG MembersFlags;
	ULONG MembersSize;
	ULONG MembersCount;
	ULONG Flags;
} KSPROPERTY_MEMBERSHEADER, *PKSPROPERTY_MEMBERSHEADER;

typedef struct _KSPROPERTY_STEPPING_LONG {
	ULONG SteppingDelta;
	ULONG Reserved;
	struct {
		LONG SignedMinimum;
		LONG SignedMaximum;
	} Bounds;
} KSPROPERTY_STEPPING_LONG, *PKSPROPERTY_STEPPING_LONG;

typedef enum _KSPIN_DATAFLOW {
	KSPIN_DATAFLOW_IN = 1,
	KSPIN_DATAFLOW_OUT = 2
} KSPIN_DATAFLOW;

typedef enum _KSPIN_COMMUNICATION {
	KSPIN_COMMUNICATION_NONE = 0,
	KSPIN_COMMUNICATION_SINK = 1,
	KSPIN_COMMUNICATION_SOURCE = 2,
	KSPIN_COMMUNICATION_BOTH = 3,
	KSPIN_COMMUNICATION_BRIDGE = 4
} KSPIN_COMMUNICATION;

typedef struct _KSPIN_DESCRIPTOR {
	ULONG                  InterfacesCount;
	const KSPIN_INTERFACE *Interfaces;
	ULONG                  MediumsCount;
	const KSPIN_MEDIUM    *Mediums;
	ULONG                  DataRangesCount;
	const PKSDATARANGE    *DataRanges;
	KSPIN_DATAFLOW         DataFlow;
	KSPIN_COMMUNICATION    Communication;
	const GUID            *Category;
	const GUID            *Name;
	union {
		LONGLONG Reserved;
	};
} KSPIN_DESCRIPTOR, *PKSPIN_DESCRIPTOR;

typedef struct _KSTOPOLOGY_CONNECTION {
	ULONG FromNode;
	ULONG FromNodePin;
	ULONG ToNode;
	ULONG ToNodePin;
} KSTOPOLOGY_CONNECTION, PCCONNECTION_DESCRIPTOR, *PPCCONNECTION_DESCRIPTOR;

#define PCFILTER_NODE ((ULONG)-1)

/* Static KS / KSMEDIA GUID initializers (11 flat values matching ks.h/ksmedia.h) */
#define STATIC_KSDATAFORMAT_TYPE_AUDIO \
	0x73647561u, 0x0000u, 0x0010u, 0x80u, 0x00u, 0x00u, 0xaau, 0x00u, 0x38u, 0x9bu, 0x71u
#define STATIC_KSDATAFORMAT_SUBTYPE_PCM \
	0x00000001u, 0x0000u, 0x0010u, 0x80u, 0x00u, 0x00u, 0xaau, 0x00u, 0x38u, 0x9bu, 0x71u
#define STATIC_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT \
	0x00000003u, 0x0000u, 0x0010u, 0x80u, 0x00u, 0x00u, 0xaau, 0x00u, 0x38u, 0x9bu, 0x71u
#define STATIC_KSDATAFORMAT_SUBTYPE_ANALOG \
	0x6dba3190u, 0x67bdu, 0x11cfu, 0xa0u, 0xf7u, 0x00u, 0x20u, 0xafu, 0xd1u, 0x56u, 0xe4u
#define STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX \
	0x05589f81u, 0xc356u, 0x11ceu, 0xbfu, 0x01u, 0x00u, 0xaau, 0x00u, 0x55u, 0x59u, 0x5au
#define STATIC_KSDATAFORMAT_SPECIFIER_NONE \
	0x0F6417D6u, 0xC318u, 0x11D0u, 0xA4u, 0x3Fu, 0x00u, 0xA0u, 0xC9u, 0x22u, 0x31u, 0x96u
#define STATIC_KSCATEGORY_AUDIO \
	0x6994AD04u, 0x93EFu, 0x11D0u, 0xA3u, 0xCCu, 0x00u, 0xA0u, 0xC9u, 0x22u, 0x31u, 0x96u
#define STATIC_KSCATEGORY_RENDER \
	0x65E8773Eu, 0x8F56u, 0x11D0u, 0xA3u, 0xB9u, 0x00u, 0xA0u, 0xC9u, 0x22u, 0x31u, 0x96u
#define STATIC_KSCATEGORY_CAPTURE \
	0x65E8773Du, 0x8F56u, 0x11D0u, 0xA3u, 0xB9u, 0x00u, 0xA0u, 0xC9u, 0x22u, 0x31u, 0x96u
#define STATIC_KSCATEGORY_TOPOLOGY \
	0xDDA54A40u, 0x1E4Cu, 0x11D1u, 0xA0u, 0x50u, 0x40u, 0x57u, 0x05u, 0xC1u, 0x00u, 0x00u
#define STATIC_KSCATEGORY_REALTIME \
	0xEB115FFCu, 0x10C8u, 0x4964u, 0x83u, 0x1Du, 0x6Du, 0xCBu, 0x02u, 0xE6u, 0xF2u, 0x3Fu
#define STATIC_KSNODETYPE_DAC \
	0x507AE360u, 0xC554u, 0x11D0u, 0x8Au, 0x2Bu, 0x00u, 0xA0u, 0xC9u, 0x25u, 0x5Au, 0xC1u
#define STATIC_KSNODETYPE_ADC \
	0x4D837FE0u, 0xC555u, 0x11D0u, 0x8Au, 0x2Bu, 0x00u, 0xA0u, 0xC9u, 0x25u, 0x5Au, 0xC1u
#define STATIC_KSNODETYPE_VOLUME \
	0x3A5ACC00u, 0xC557u, 0x11D0u, 0x8Au, 0x2Bu, 0x00u, 0xA0u, 0xC9u, 0x25u, 0x5Au, 0xC1u
#define STATIC_KSNODETYPE_MUTE \
	0x02B223C0u, 0xC557u, 0x11D0u, 0x8Au, 0x2Bu, 0x00u, 0xA0u, 0xC9u, 0x25u, 0x5Au, 0xC1u
#define STATIC_KSNODETYPE_SPEAKER \
	0xDFF21CE1u, 0xF70Fu, 0x11D0u, 0xB9u, 0x17u, 0x00u, 0xA0u, 0xC9u, 0x22u, 0x31u, 0x96u
#define STATIC_KSNODETYPE_MICROPHONE \
	0xDFF21BE1u, 0xF70Fu, 0x11D0u, 0xB9u, 0x17u, 0x00u, 0xA0u, 0xC9u, 0x22u, 0x31u, 0x96u
#define STATIC_KSPROPSETID_Audio \
	0x45FFAAA0u, 0x6E1Bu, 0x11D0u, 0xBCu, 0xF2u, 0x44u, 0x45u, 0x53u, 0x54u, 0x00u, 0x00u
#define STATIC_KSPROPTYPESETID_General \
	0x97E99BA0u, 0xBDEAu, 0x11CFu, 0xA5u, 0xD6u, 0x28u, 0xDBu, 0x04u, 0xC1u, 0x00u, 0x00u

/* PortCls COM interface GUIDs */
DEFINE_GUID(IID_IUnknown,
	0x00000000u, 0x0000u, 0x0000u, 0xC0u, 0x00u, 0x00u, 0x00u, 0x00u, 0x00u, 0x00u, 0x46u);
DEFINE_GUID(IID_IMiniport,
	0xb4c90a24u, 0x5791u, 0x11d0u, 0x86u, 0xf9u, 0x00u, 0xa0u, 0xc9u, 0x11u, 0xb5u, 0x44u);
DEFINE_GUID(IID_IMiniportTopology,
	0xb4c90a31u, 0x5791u, 0x11d0u, 0x86u, 0xf9u, 0x00u, 0xa0u, 0xc9u, 0x11u, 0xb5u, 0x44u);
DEFINE_GUID(IID_IMiniportWaveRT,
	0x0f9fc4d6u, 0x6061u, 0x4f3cu, 0xb1u, 0xfcu, 0x07u, 0x5eu, 0x35u, 0xf7u, 0x96u, 0x0au);
DEFINE_GUID(IID_IMiniportWaveRTStream,
	0x000ac9abu, 0xfaabu, 0x4f3du, 0x94u, 0x55u, 0x6fu, 0xf8u, 0x30u, 0x6au, 0x74u, 0xa0u);
DEFINE_GUID(IID_IMiniportWaveRTStreamNotification,
	0x23759128u, 0x96f1u, 0x423bu, 0xabu, 0x4du, 0x81u, 0x63u, 0x5bu, 0xcfu, 0x8cu, 0xa1u);
DEFINE_GUID(CLSID_PortTopology,
	0xb4c90a32u, 0x5791u, 0x11d0u, 0x86u, 0xf9u, 0x00u, 0xa0u, 0xc9u, 0x11u, 0xb5u, 0x44u);
DEFINE_GUID(CLSID_PortWaveRT,
	0xcc9be57au, 0xeb9eu, 0x42b4u, 0x94u, 0xfcu, 0x0cu, 0xadu, 0x3du, 0xbcu, 0xe7u, 0xfau);

/* Forward COM interface declarations */
typedef struct IUnknown IUnknown, *PUNKNOWN;
typedef struct IResourceList IResourceList, *PRESOURCELIST;
typedef struct IPort IPort, *PPORT;
typedef struct IPortWaveRT IPortWaveRT, *PPORTWAVERT;
typedef struct IPortWaveRTStream IPortWaveRTStream, *PPORTWAVERTSTREAM;
typedef struct IPortTopology IPortTopology, *PPORTTOPOLOGY;
typedef struct IMiniportWaveRT IMiniportWaveRT, *PMINIPORTWAVERT;
typedef struct IMiniportWaveRTStream IMiniportWaveRTStream, *PMINIPORTWAVERTSTREAM;
typedef struct IMiniportWaveRTStreamNotification
	IMiniportWaveRTStreamNotification, *PMINIPORTWAVERTSTREAMNOTIFICATION;
typedef struct IMiniportTopology IMiniportTopology, *PMINIPORTTOPOLOGY;

struct IUnknownVtbl {
	NTSTATUS (STDMETHODCALLTYPE *QueryInterface)(PINTERFACE This, REFIID riid, PVOID *ppv);
	ULONG (STDMETHODCALLTYPE *AddRef)(PINTERFACE This);
	ULONG (STDMETHODCALLTYPE *Release)(PINTERFACE This);
};
struct IUnknown { struct IUnknownVtbl *lpVtbl; };

/* PortCls property / descriptor tables */
typedef struct _PCPROPERTY_REQUEST PCPROPERTY_REQUEST, *PPCPROPERTY_REQUEST;
typedef NTSTATUS (NTAPI *PCPFNPROPERTY_HANDLER)(PPCPROPERTY_REQUEST PropertyRequest);

typedef struct _PCPROPERTY_ITEM {
	const GUID           *Set;
	ULONG                 Id;
	ULONG                 Flags;
	PCPFNPROPERTY_HANDLER Handler;
} PCPROPERTY_ITEM, *PPCPROPERTY_ITEM;

struct _PCPROPERTY_REQUEST {
	PUNKNOWN               MajorTarget;
	PUNKNOWN               MinorTarget;
	ULONG                  Node;
	const PCPROPERTY_ITEM *PropertyItem;
	ULONG                  Verb;
	ULONG                  InstanceSize;
	PVOID                  Instance;
	ULONG                  ValueSize;
	PVOID                  Value;
	PIRP                   Irp;
};

typedef struct _PCAUTOMATION_TABLE {
	ULONG                  PropertyItemSize;
	ULONG                  PropertyCount;
	const PCPROPERTY_ITEM *Properties;
	ULONG                  MethodItemSize;
	ULONG                  MethodCount;
	const void            *Methods;
	ULONG                  EventItemSize;
	ULONG                  EventCount;
	const void            *Events;
	ULONG                  Reserved;
} PCAUTOMATION_TABLE, *PPCAUTOMATION_TABLE;

typedef struct _PCPIN_DESCRIPTOR {
	ULONG                     MaxGlobalInstanceCount;
	ULONG                     MaxFilterInstanceCount;
	ULONG                     MinFilterInstanceCount;
	const PCAUTOMATION_TABLE *AutomationTable;
	KSPIN_DESCRIPTOR          KsPinDescriptor;
} PCPIN_DESCRIPTOR, *PPCPIN_DESCRIPTOR;

typedef struct _PCNODE_DESCRIPTOR {
	ULONG                     Flags;
	const PCAUTOMATION_TABLE *AutomationTable;
	const GUID               *Type;
	const GUID               *Name;
} PCNODE_DESCRIPTOR, *PPCNODE_DESCRIPTOR;

typedef struct _PCFILTER_DESCRIPTOR {
	ULONG                          Version;
	const PCAUTOMATION_TABLE      *AutomationTable;
	ULONG                          PinSize;
	ULONG                          PinCount;
	const PCPIN_DESCRIPTOR        *Pins;
	ULONG                          NodeSize;
	ULONG                          NodeCount;
	const PCNODE_DESCRIPTOR       *Nodes;
	ULONG                          ConnectionCount;
	const PCCONNECTION_DESCRIPTOR *Connections;
	ULONG                          CategoryCount;
	const GUID                    *Categories;
} PCFILTER_DESCRIPTOR, *PPCFILTER_DESCRIPTOR;

/* Port & Miniport COM vtables (matching WDK portcls.h C expansion) */
typedef struct IPortVtbl {
	NTSTATUS (STDMETHODCALLTYPE *QueryInterface)(PINTERFACE This, REFIID riid, PVOID *ppv);
	ULONG (STDMETHODCALLTYPE *AddRef)(PINTERFACE This);
	ULONG (STDMETHODCALLTYPE *Release)(PINTERFACE This);
	NTSTATUS (STDMETHODCALLTYPE *Init)(PINTERFACE This, PVOID DeviceObject, PVOID Irp,
					   PUNKNOWN UnknownMiniport, PUNKNOWN UnknownAdapter,
					   PRESOURCELIST ResourceList);
	NTSTATUS (STDMETHODCALLTYPE *GetDeviceProperty)(PINTERFACE This, ULONG Prop, ULONG Len,
							PVOID Buf, PULONG ResLen);
	NTSTATUS (STDMETHODCALLTYPE *NewRegistryKey)(PINTERFACE This, PVOID *OutKey,
						     PUNKNOWN Outer, ULONG Type,
						     ACCESS_MASK Access, PVOID Attrs,
						     ULONG Opts, PULONG Disp);
} IPortVtbl, IPortWaveRTVtbl, IPortTopologyVtbl;

struct IPort { IPortVtbl *lpVtbl; };
struct IPortWaveRT { IPortWaveRTVtbl *lpVtbl; };
struct IPortTopology { IPortTopologyVtbl *lpVtbl; };

typedef struct IPortWaveRTStreamVtbl {
	NTSTATUS (STDMETHODCALLTYPE *QueryInterface)(PINTERFACE This, REFIID riid, PVOID *ppv);
	ULONG (STDMETHODCALLTYPE *AddRef)(PINTERFACE This);
	ULONG (STDMETHODCALLTYPE *Release)(PINTERFACE This);
	PMDL (STDMETHODCALLTYPE *AllocatePagesForMdl)(PINTERFACE This, PHYSICAL_ADDRESS High,
						      SIZE_T TotalBytes);
	PMDL (STDMETHODCALLTYPE *AllocateContiguousPagesForMdl)(PINTERFACE This,
								PHYSICAL_ADDRESS Low,
								PHYSICAL_ADDRESS High,
								SIZE_T TotalBytes);
	PVOID (STDMETHODCALLTYPE *MapAllocatedPages)(PINTERFACE This, PMDL Mdl,
						     MEMORY_CACHING_TYPE CacheType);
	VOID (STDMETHODCALLTYPE *UnmapAllocatedPages)(PINTERFACE This, PVOID Base, PMDL Mdl);
	VOID (STDMETHODCALLTYPE *FreePagesFromMdl)(PINTERFACE This, PMDL Mdl);
	ULONG (STDMETHODCALLTYPE *GetPhysicalPagesCount)(PINTERFACE This, PMDL Mdl);
	PHYSICAL_ADDRESS (STDMETHODCALLTYPE *GetPhysicalPageAddress)(PINTERFACE This, PMDL Mdl,
								     ULONG Index);
} IPortWaveRTStreamVtbl;

struct IPortWaveRTStream { IPortWaveRTStreamVtbl *lpVtbl; };

typedef struct IMiniportWaveRTStreamNotificationVtbl {
	NTSTATUS (STDMETHODCALLTYPE *QueryInterface)(PINTERFACE This, REFIID riid, PVOID *ppv);
	ULONG (STDMETHODCALLTYPE *AddRef)(PINTERFACE This);
	ULONG (STDMETHODCALLTYPE *Release)(PINTERFACE This);
	NTSTATUS (STDMETHODCALLTYPE *SetFormat)(PINTERFACE This, PKSDATAFORMAT DataFormat);
	NTSTATUS (STDMETHODCALLTYPE *SetState)(PINTERFACE This, KSSTATE State);
	NTSTATUS (STDMETHODCALLTYPE *GetPosition)(PINTERFACE This, PKSAUDIO_POSITION Position);
	NTSTATUS (STDMETHODCALLTYPE *AllocateAudioBuffer)(PINTERFACE This, ULONG ReqSize,
							  PMDL *Mdl, ULONG *ActualSize,
							  ULONG *Offset,
							  MEMORY_CACHING_TYPE *CacheType);
	VOID (STDMETHODCALLTYPE *FreeAudioBuffer)(PINTERFACE This, PMDL Mdl, ULONG Size);
	VOID (STDMETHODCALLTYPE *GetHWLatency)(PINTERFACE This, KSRTAUDIO_HWLATENCY *Latency);
	NTSTATUS (STDMETHODCALLTYPE *GetPositionRegister)(PINTERFACE This,
							  KSRTAUDIO_HWREGISTER *Reg);
	NTSTATUS (STDMETHODCALLTYPE *GetClockRegister)(PINTERFACE This,
						       KSRTAUDIO_HWREGISTER *Reg);
	NTSTATUS (STDMETHODCALLTYPE *AllocateBufferWithNotification)(
		PINTERFACE This, ULONG NotifyCount, ULONG ReqSize, PMDL *Mdl,
		ULONG *ActualSize, ULONG *Offset, MEMORY_CACHING_TYPE *CacheType);
	VOID (STDMETHODCALLTYPE *FreeBufferWithNotification)(PINTERFACE This, PMDL Mdl,
							     ULONG Size);
	NTSTATUS (STDMETHODCALLTYPE *RegisterNotificationEvent)(PINTERFACE This, PKEVENT Ev);
	NTSTATUS (STDMETHODCALLTYPE *UnregisterNotificationEvent)(PINTERFACE This, PKEVENT Ev);
} IMiniportWaveRTStreamNotificationVtbl;

struct IMiniportWaveRTStreamNotification {
	IMiniportWaveRTStreamNotificationVtbl *lpVtbl;
};

typedef struct IMiniportWaveRTVtbl {
	NTSTATUS (STDMETHODCALLTYPE *QueryInterface)(PINTERFACE This, REFIID riid, PVOID *ppv);
	ULONG (STDMETHODCALLTYPE *AddRef)(PINTERFACE This);
	ULONG (STDMETHODCALLTYPE *Release)(PINTERFACE This);
	NTSTATUS (STDMETHODCALLTYPE *GetDescription)(PINTERFACE This,
						     PPCFILTER_DESCRIPTOR *Description);
	NTSTATUS (STDMETHODCALLTYPE *DataRangeIntersection)(PINTERFACE This, ULONG PinId,
							    PKSDATARANGE DataRange,
							    PKSDATARANGE MatchingDataRange,
							    ULONG OutputBufferLength,
							    PVOID ResultantFormat,
							    PULONG ResultantFormatLength);
	NTSTATUS (STDMETHODCALLTYPE *Init)(PINTERFACE This, PUNKNOWN UnknownAdapter,
					   PRESOURCELIST ResourceList, PPORTWAVERT Port);
	NTSTATUS (STDMETHODCALLTYPE *NewStream)(PINTERFACE This, PMINIPORTWAVERTSTREAM *Stream,
						PPORTWAVERTSTREAM PortStream, ULONG Pin,
						BOOLEAN Capture, PKSDATAFORMAT DataFormat);
	NTSTATUS (STDMETHODCALLTYPE *GetDeviceDescription)(PINTERFACE This,
							   PDEVICE_DESCRIPTION DeviceDesc);
} IMiniportWaveRTVtbl;

struct IMiniportWaveRT { IMiniportWaveRTVtbl *lpVtbl; };

typedef struct IMiniportTopologyVtbl {
	NTSTATUS (STDMETHODCALLTYPE *QueryInterface)(PINTERFACE This, REFIID riid, PVOID *ppv);
	ULONG (STDMETHODCALLTYPE *AddRef)(PINTERFACE This);
	ULONG (STDMETHODCALLTYPE *Release)(PINTERFACE This);
	NTSTATUS (STDMETHODCALLTYPE *GetDescription)(PINTERFACE This,
						     PPCFILTER_DESCRIPTOR *Description);
	NTSTATUS (STDMETHODCALLTYPE *DataRangeIntersection)(PINTERFACE This, ULONG PinId,
							    PKSDATARANGE DataRange,
							    PKSDATARANGE MatchingDataRange,
							    ULONG OutputBufferLength,
							    PVOID ResultantFormat,
							    PULONG ResultantFormatLength);
	NTSTATUS (STDMETHODCALLTYPE *Init)(PINTERFACE This, PUNKNOWN UnknownAdapter,
					   PRESOURCELIST ResourceList, PPORTTOPOLOGY Port);
} IMiniportTopologyVtbl;

struct IMiniportTopology { IMiniportTopologyVtbl *lpVtbl; };

/* PortCls adapter entry points */
typedef NTSTATUS (NTAPI *PCPFNSTARTDEVICE)(
	PDEVICE_OBJECT DeviceObject,
	PIRP Irp,
	PRESOURCELIST ResourceList);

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

extern NTSTATUS NTAPI PcNewPort(
	PPORT *OutPort,
	REFCLSID ClassID);

extern NTSTATUS NTAPI PcRegisterSubdevice(
	PDEVICE_OBJECT DeviceObject,
	PWSTR Name,
	PUNKNOWN Unknown);

extern NTSTATUS NTAPI PcRegisterPhysicalConnection(
	PDEVICE_OBJECT DeviceObject,
	PUNKNOWN FromUnknown,
	ULONG FromPin,
	PUNKNOWN ToUnknown,
	ULONG ToPin);

#endif /* KOSMBUS_WDK_STUB_PORTCLS_H */
