/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Minimal Windows 11 NetAdapterCx 2.x / NDIS 6.80 header stub for host C11
 * syntax-checking of kosm_net_ndis.c.
 */

#ifndef KOSMBUS_WDK_STUB_NETADAPTERCX_H
#define KOSMBUS_WDK_STUB_NETADAPTERCX_H

#include <wdf.h>

typedef struct _NETADAPTER__ *NETADAPTER;
typedef struct _NETADAPTER_INIT NETADAPTER_INIT, *PNETADAPTER_INIT;
typedef struct _NETPACKETQUEUE__ *NETPACKETQUEUE;
typedef struct _NETTXQUEUE_INIT NETTXQUEUE_INIT, *PNETTXQUEUE_INIT;
typedef struct _NETRXQUEUE_INIT NETRXQUEUE_INIT, *PNETRXQUEUE_INIT;
typedef struct _NETOFFLOAD__ *NETOFFLOAD;

#define NET_ADAPTER_FRAGMENT_DEFAULT_ALIGNMENT 1u

#define NDIS_MAX_PHYS_ADDRESS_LENGTH 32u

typedef enum _NET_IF_MEDIA_CONNECT_STATE {
	MediaConnectStateUnknown = 0,
	MediaConnectStateConnected = 1,
	MediaConnectStateDisconnected = 2
} NET_IF_MEDIA_CONNECT_STATE;

typedef enum _NET_IF_MEDIA_DUPLEX_STATE {
	MediaDuplexStateUnknown = 0,
	MediaDuplexStateHalf = 1,
	MediaDuplexStateFull = 2
} NET_IF_MEDIA_DUPLEX_STATE;

typedef enum _NET_ADAPTER_PAUSE_FUNCTION_TYPE {
	NetAdapterPauseFunctionTypeUnsupported = 0,
	NetAdapterPauseFunctionTypeSendOnly = 1,
	NetAdapterPauseFunctionTypeReceiveOnly = 2,
	NetAdapterPauseFunctionTypeSendAndReceive = 3,
	NetAdapterPauseFunctionTypeUnknown = 4
} NET_ADAPTER_PAUSE_FUNCTION_TYPE;

typedef enum _NET_ADAPTER_AUTO_NEGOTIATION_FLAGS {
	NetAdapterAutoNegotiationFlagNone = 0x0,
	NetAdapterAutoNegotiationFlagXmitLinkSpeedAutoNegotiated = 0x1,
	NetAdapterAutoNegotiationFlagRcvLinkSpeedAutoNegotiated = 0x2,
	NetAdapterAutoNegotiationFlagDuplexAutoNegotiated = 0x4,
	NetAdapterAutoNegotiationFlagPauseFunctionsAutoNegotiated = 0x8
} NET_ADAPTER_AUTO_NEGOTIATION_FLAGS;

typedef struct _NET_ADAPTER_LINK_LAYER_ADDRESS {
	USHORT Length;
	UCHAR  Address[NDIS_MAX_PHYS_ADDRESS_LENGTH];
} NET_ADAPTER_LINK_LAYER_ADDRESS, *PNET_ADAPTER_LINK_LAYER_ADDRESS;

static inline VOID NET_ADAPTER_LINK_LAYER_ADDRESS_INIT(
	PNET_ADAPTER_LINK_LAYER_ADDRESS LinkLayerAddress,
	USHORT Length,
	const UCHAR *AddressBuffer)
{
	RtlZeroMemory(LinkLayerAddress, sizeof(*LinkLayerAddress));
	LinkLayerAddress->Length = Length;
	if (AddressBuffer && Length <= NDIS_MAX_PHYS_ADDRESS_LENGTH)
		RtlCopyMemory(LinkLayerAddress->Address, AddressBuffer, Length);
}

typedef struct _NET_ADAPTER_LINK_LAYER_CAPABILITIES {
	ULONG Size;
	ULONG64 MaxTxLinkSpeed;
	ULONG64 MaxRxLinkSpeed;
} NET_ADAPTER_LINK_LAYER_CAPABILITIES, *PNET_ADAPTER_LINK_LAYER_CAPABILITIES;

static inline VOID NET_ADAPTER_LINK_LAYER_CAPABILITIES_INIT(
	PNET_ADAPTER_LINK_LAYER_CAPABILITIES Caps,
	ULONG64 MaxTxLinkSpeed,
	ULONG64 MaxRxLinkSpeed)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->MaxTxLinkSpeed = MaxTxLinkSpeed;
	Caps->MaxRxLinkSpeed = MaxRxLinkSpeed;
}

typedef struct _NET_ADAPTER_LINK_STATE {
	ULONG Size;
	ULONG64 TxLinkSpeed;
	ULONG64 RxLinkSpeed;
	NET_IF_MEDIA_CONNECT_STATE MediaConnectState;
	NET_IF_MEDIA_DUPLEX_STATE MediaDuplexState;
	NET_ADAPTER_PAUSE_FUNCTION_TYPE SupportedPauseFunctions;
	NET_ADAPTER_AUTO_NEGOTIATION_FLAGS AutoNegotiationFlags;
} NET_ADAPTER_LINK_STATE, *PNET_ADAPTER_LINK_STATE;

static inline VOID NET_ADAPTER_LINK_STATE_INIT(
	PNET_ADAPTER_LINK_STATE State,
	ULONG64 LinkSpeed,
	NET_IF_MEDIA_CONNECT_STATE MediaConnectState,
	NET_IF_MEDIA_DUPLEX_STATE MediaDuplexState,
	NET_ADAPTER_PAUSE_FUNCTION_TYPE PauseFunctions,
	NET_ADAPTER_AUTO_NEGOTIATION_FLAGS AutoNegotiationFlags)
{
	RtlZeroMemory(State, sizeof(*State));
	State->Size = sizeof(*State);
	State->TxLinkSpeed = LinkSpeed;
	State->RxLinkSpeed = LinkSpeed;
	State->MediaConnectState = MediaConnectState;
	State->MediaDuplexState = MediaDuplexState;
	State->SupportedPauseFunctions = PauseFunctions;
	State->AutoNegotiationFlags = AutoNegotiationFlags;
}

typedef struct _NET_ADAPTER_TX_CAPABILITIES {
	ULONG Size;
	SIZE_T MaximumNumberOfQueues;
	SIZE_T MaximumNumberOfFragments;
	SIZE_T FragmentBufferAlignment;
	ULONG FragmentRingNumberOfElementsHint;
} NET_ADAPTER_TX_CAPABILITIES, *PNET_ADAPTER_TX_CAPABILITIES;

typedef struct _NET_ADAPTER_RX_CAPABILITIES {
	ULONG Size;
	SIZE_T MaximumNumberOfQueues;
	SIZE_T MaximumFrameSize;
	SIZE_T FragmentBufferAlignment;
	ULONG FragmentRingNumberOfElementsHint;
} NET_ADAPTER_RX_CAPABILITIES, *PNET_ADAPTER_RX_CAPABILITIES;

static inline VOID NET_ADAPTER_TX_CAPABILITIES_INIT(
	PNET_ADAPTER_TX_CAPABILITIES Caps,
	SIZE_T MaximumNumberOfQueues)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->FragmentBufferAlignment = NET_ADAPTER_FRAGMENT_DEFAULT_ALIGNMENT;
	Caps->MaximumNumberOfQueues = MaximumNumberOfQueues;
}

static inline VOID NET_ADAPTER_RX_CAPABILITIES_INIT_SYSTEM_MANAGED(
	PNET_ADAPTER_RX_CAPABILITIES Caps,
	SIZE_T MaximumFrameSize,
	SIZE_T MaximumNumberOfQueues)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->FragmentBufferAlignment = NET_ADAPTER_FRAGMENT_DEFAULT_ALIGNMENT;
	Caps->MaximumFrameSize = MaximumFrameSize;
	Caps->MaximumNumberOfQueues = MaximumNumberOfQueues;
}

/* Offload capabilities (NetAdapterCx 2.3) */
typedef enum _NET_ADAPTER_OFFLOAD_LAYER3_FLAGS {
	NetAdapterOffloadLayer3FlagIPv4NoOptions = 0x01,
	NetAdapterOffloadLayer3FlagIPv4WithOptions = 0x02,
	NetAdapterOffloadLayer3FlagIPv6NoExtensions = 0x04,
	NetAdapterOffloadLayer3FlagIPv6WithExtensions = 0x08
} NET_ADAPTER_OFFLOAD_LAYER3_FLAGS;

typedef enum _NET_ADAPTER_OFFLOAD_LAYER4_FLAGS {
	NetAdapterOffloadLayer4FlagTcpNoOptions = 0x01,
	NetAdapterOffloadLayer4FlagTcpWithOptions = 0x02,
	NetAdapterOffloadLayer4FlagUdp = 0x04
} NET_ADAPTER_OFFLOAD_LAYER4_FLAGS;

typedef VOID (NTAPI *PFN_NET_ADAPTER_OFFLOAD_SET_TX_CHECKSUM)(
	NETADAPTER Adapter, NETOFFLOAD Offload);
typedef VOID (NTAPI *PFN_NET_ADAPTER_OFFLOAD_SET_RX_CHECKSUM)(
	NETADAPTER Adapter, NETOFFLOAD Offload);
typedef VOID (NTAPI *PFN_NET_ADAPTER_OFFLOAD_SET_GSO)(
	NETADAPTER Adapter, NETOFFLOAD Offload);

typedef struct _NET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES {
	ULONG Size;
	NET_ADAPTER_OFFLOAD_LAYER3_FLAGS Layer3Flags;
	NET_ADAPTER_OFFLOAD_LAYER4_FLAGS Layer4Flags;
	USHORT Layer3HeaderOffsetLimit;
	USHORT Layer4HeaderOffsetLimit;
	PFN_NET_ADAPTER_OFFLOAD_SET_TX_CHECKSUM EvtAdapterOffloadSetTxChecksum;
} NET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES, *PNET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES;

typedef struct _NET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES {
	ULONG Size;
	PFN_NET_ADAPTER_OFFLOAD_SET_RX_CHECKSUM EvtAdapterOffloadSetRxChecksum;
} NET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES, *PNET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES;

typedef struct _NET_ADAPTER_OFFLOAD_GSO_CAPABILITIES {
	ULONG Size;
	NET_ADAPTER_OFFLOAD_LAYER3_FLAGS Layer3Flags;
	NET_ADAPTER_OFFLOAD_LAYER4_FLAGS Layer4Flags;
	USHORT Layer4HeaderOffsetLimit;
	SIZE_T MaximumOffloadSize;
	SIZE_T MinimumSegmentCount;
	PFN_NET_ADAPTER_OFFLOAD_SET_GSO EvtAdapterOffloadSetGso;
} NET_ADAPTER_OFFLOAD_GSO_CAPABILITIES, *PNET_ADAPTER_OFFLOAD_GSO_CAPABILITIES;

static inline VOID NET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES_INIT(
	PNET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES Caps,
	NET_ADAPTER_OFFLOAD_LAYER3_FLAGS Layer3Flags,
	PFN_NET_ADAPTER_OFFLOAD_SET_TX_CHECKSUM EvtSetTxChecksum)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->Layer3Flags = Layer3Flags;
	Caps->EvtAdapterOffloadSetTxChecksum = EvtSetTxChecksum;
}

static inline VOID NET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES_INIT(
	PNET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES Caps,
	PFN_NET_ADAPTER_OFFLOAD_SET_RX_CHECKSUM EvtSetRxChecksum)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->EvtAdapterOffloadSetRxChecksum = EvtSetRxChecksum;
}

static inline VOID NET_ADAPTER_OFFLOAD_GSO_CAPABILITIES_INIT(
	PNET_ADAPTER_OFFLOAD_GSO_CAPABILITIES Caps,
	NET_ADAPTER_OFFLOAD_LAYER3_FLAGS Layer3Flags,
	NET_ADAPTER_OFFLOAD_LAYER4_FLAGS Layer4Flags,
	SIZE_T MaximumOffloadSize,
	SIZE_T MinimumSegmentCount,
	PFN_NET_ADAPTER_OFFLOAD_SET_GSO EvtSetGso)
{
	RtlZeroMemory(Caps, sizeof(*Caps));
	Caps->Size = sizeof(*Caps);
	Caps->Layer3Flags = Layer3Flags;
	Caps->Layer4Flags = Layer4Flags;
	Caps->MaximumOffloadSize = MaximumOffloadSize;
	Caps->MinimumSegmentCount = MinimumSegmentCount;
	Caps->EvtAdapterOffloadSetGso = EvtSetGso;
}

extern BOOLEAN NTAPI NetOffloadIsTxChecksumIPv4Enabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsTxChecksumTcpEnabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsTxChecksumUdpEnabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsRxChecksumIPv4Enabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsRxChecksumTcpEnabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsRxChecksumUdpEnabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsLsoIPv4Enabled(NETOFFLOAD Offload);
extern BOOLEAN NTAPI NetOffloadIsLsoIPv6Enabled(NETOFFLOAD Offload);

/* Packet & Fragment Ring structures (NetAdapterCx 2.3) */
typedef enum _NET_RING_TYPE {
	NetRingTypePacket = 0,
	NetRingTypeFragment = 1,
	NetRingTypeDataBuffer = 2
} NET_RING_TYPE;

typedef enum _NET_EXTENSION_TYPE {
	NetExtensionTypePacket = 1,
	NetExtensionTypeFragment = 2,
	NetExtensionTypeBuffer = 3
} NET_EXTENSION_TYPE;

typedef struct _NET_RING {
	USHORT OSReserved1;
	USHORT ElementStride;
	ULONG  NumberOfElements;
	ULONG  ElementIndexMask;
	ULONG  EndIndex;
	ULONG  BeginIndex;
	ULONG  NextIndex;
	PVOID  Scratch;
	UCHAR  Buffer[1];
} NET_RING, *PNET_RING;

typedef struct _NET_RING_COLLECTION {
	NET_RING *Rings[3];
} NET_RING_COLLECTION, *PNET_RING_COLLECTION;

typedef struct _NET_PACKET_LAYOUT {
	UCHAR Layer2HeaderLength;
	UCHAR Layer3HeaderLength;
	UCHAR Layer4HeaderLength;
	UCHAR Layer2Type;
	UCHAR Layer3Type;
	UCHAR Layer4Type;
} NET_PACKET_LAYOUT, *PNET_PACKET_LAYOUT;

#define NetPacketLayer2TypeEthernet               2u
#define NetPacketLayer3TypeIPv4UnspecifiedOptions 1u
#define NetPacketLayer3TypeIPv4WithOptions        2u
#define NetPacketLayer3TypeIPv4NoOptions          3u
#define NetPacketLayer3TypeIPv6UnspecifiedExtensions 4u
#define NetPacketLayer3TypeIPv6WithExtensions     5u
#define NetPacketLayer3TypeIPv6NoExtensions       6u
#define NetPacketLayer4TypeTcp                    1u
#define NetPacketLayer4TypeUdp                    2u

typedef struct _NET_PACKET {
	ULONG FragmentIndex;
	USHORT FragmentCount;
	NET_PACKET_LAYOUT Layout;
	UCHAR Ignore;
	UCHAR Scratch;
} NET_PACKET, *PNET_PACKET;

typedef struct _NET_FRAGMENT {
	ULONG64 ValidLength;
	ULONG64 Capacity;
	ULONG64 Offset;
} NET_FRAGMENT, *PNET_FRAGMENT;

typedef struct _NET_FRAGMENT_VIRTUAL_ADDRESS {
	PVOID VirtualAddress;
} NET_FRAGMENT_VIRTUAL_ADDRESS, *PNET_FRAGMENT_VIRTUAL_ADDRESS;

#define NET_FRAGMENT_EXTENSION_VIRTUAL_ADDRESS_NAME      L"ms_fragment_virtualaddress"
#define NET_FRAGMENT_EXTENSION_VIRTUAL_ADDRESS_VERSION_1 1u

#define NetPacketTxChecksumActionPassthrough 0u
#define NetPacketTxChecksumActionRequired    2u
#define NetPacketRxChecksumEvaluationValid   1u

typedef struct _NET_PACKET_CHECKSUM {
	UCHAR Layer2;
	UCHAR Layer3;
	UCHAR Layer4;
} NET_PACKET_CHECKSUM, *PNET_PACKET_CHECKSUM;

typedef struct _NET_PACKET_GSO {
	union {
		struct {
			ULONG Mss;
		} TCP;
		struct {
			ULONG Mss;
		} UDP;
	};
} NET_PACKET_GSO, *PNET_PACKET_GSO;

typedef struct _NET_EXTENSION {
	PVOID Reserved[4];
	union {
		BOOLEAN Enabled;
		PVOID   Reserved1;
	};
} NET_EXTENSION, *PNET_EXTENSION;

typedef struct _NET_EXTENSION_QUERY {
	ULONG Size;
	PCWSTR Name;
	ULONG Version;
	NET_EXTENSION_TYPE Type;
} NET_EXTENSION_QUERY, *PNET_EXTENSION_QUERY;

#define NET_PACKET_EXTENSION_CHECKSUM_NAME    L"ms_packet_checksum"
#define NET_PACKET_EXTENSION_CHECKSUM_VERSION_1 1u
#define NET_PACKET_EXTENSION_GSO_NAME         L"ms_packet_gso"
#define NET_PACKET_EXTENSION_GSO_VERSION_1    1u

static inline VOID NET_EXTENSION_QUERY_INIT(
	PNET_EXTENSION_QUERY Query,
	PCWSTR Name,
	ULONG Version,
	NET_EXTENSION_TYPE Type)
{
	RtlZeroMemory(Query, sizeof(*Query));
	Query->Size = sizeof(*Query);
	Query->Name = Name;
	Query->Version = Version;
	Query->Type = Type;
}

static inline NET_RING *NetRingCollectionGetPacketRing(
	const NET_RING_COLLECTION *Rings)
{
	return Rings->Rings[NetRingTypePacket];
}

static inline NET_RING *NetRingCollectionGetFragmentRing(
	const NET_RING_COLLECTION *Rings)
{
	return Rings->Rings[NetRingTypeFragment];
}

static inline NET_PACKET *NetRingGetPacketAtIndex(NET_RING *Ring, ULONG Index)
{
	return (NET_PACKET *)(Ring->Buffer + (SIZE_T)(Index & Ring->ElementIndexMask) * Ring->ElementStride);
}

static inline NET_FRAGMENT *NetRingGetFragmentAtIndex(NET_RING *Ring, ULONG Index)
{
	return (NET_FRAGMENT *)(Ring->Buffer + (SIZE_T)(Index & Ring->ElementIndexMask) * Ring->ElementStride);
}

static inline ULONG NetRingIncrementIndex(const NET_RING *Ring, ULONG Index)
{
	return (Index + 1u) & Ring->ElementIndexMask;
}

static inline NET_PACKET_CHECKSUM *NetExtensionGetPacketChecksum(
	const NET_EXTENSION *Extension, ULONG Index)
{
	return (NET_PACKET_CHECKSUM *)((UCHAR *)Extension->Reserved[0] +
				       (SIZE_T)Index * (SIZE_T)(ULONG_PTR)Extension->Reserved[1]);
}

static inline NET_PACKET_GSO *NetExtensionGetPacketGso(
	const NET_EXTENSION *Extension, ULONG Index)
{
	return (NET_PACKET_GSO *)((UCHAR *)Extension->Reserved[0] +
				  (SIZE_T)Index * (SIZE_T)(ULONG_PTR)Extension->Reserved[1]);
}

static inline NET_FRAGMENT_VIRTUAL_ADDRESS *NetExtensionGetFragmentVirtualAddress(
	const NET_EXTENSION *Extension, ULONG Index)
{
	return (NET_FRAGMENT_VIRTUAL_ADDRESS *)((UCHAR *)Extension->Reserved[0] +
						(SIZE_T)Index * (SIZE_T)(ULONG_PTR)Extension->Reserved[1]);
}

/* Queue callbacks */
typedef VOID (NTAPI *PFN_PACKET_QUEUE_ADVANCE)(NETPACKETQUEUE PacketQueue);
typedef VOID (NTAPI *PFN_PACKET_QUEUE_SET_NOTIFICATION_ENABLED)(
	NETPACKETQUEUE PacketQueue, BOOLEAN NotificationEnabled);
typedef VOID (NTAPI *PFN_PACKET_QUEUE_CANCEL)(NETPACKETQUEUE PacketQueue);
typedef VOID (NTAPI *PFN_PACKET_QUEUE_START)(NETPACKETQUEUE PacketQueue);
typedef VOID (NTAPI *PFN_PACKET_QUEUE_STOP)(NETPACKETQUEUE PacketQueue);

typedef struct _NET_PACKET_QUEUE_CONFIG {
	ULONG Size;
	PFN_PACKET_QUEUE_ADVANCE EvtAdvance;
	PFN_PACKET_QUEUE_SET_NOTIFICATION_ENABLED EvtSetNotificationEnabled;
	PFN_PACKET_QUEUE_CANCEL EvtCancel;
	PFN_PACKET_QUEUE_START EvtStart;
	PFN_PACKET_QUEUE_STOP EvtStop;
} NET_PACKET_QUEUE_CONFIG, *PNET_PACKET_QUEUE_CONFIG;

static inline VOID NET_PACKET_QUEUE_CONFIG_INIT(
	PNET_PACKET_QUEUE_CONFIG Config,
	PFN_PACKET_QUEUE_ADVANCE EvtAdvance,
	PFN_PACKET_QUEUE_SET_NOTIFICATION_ENABLED EvtSetNotificationEnabled,
	PFN_PACKET_QUEUE_CANCEL EvtCancel)
{
	RtlZeroMemory(Config, sizeof(*Config));
	Config->Size = sizeof(*Config);
	Config->EvtAdvance = EvtAdvance;
	Config->EvtSetNotificationEnabled = EvtSetNotificationEnabled;
	Config->EvtCancel = EvtCancel;
}

typedef NTSTATUS (NTAPI *PFN_NET_ADAPTER_CREATE_TXQUEUE)(
	NETADAPTER Adapter, PNETTXQUEUE_INIT TxQueueInit);
typedef NTSTATUS (NTAPI *PFN_NET_ADAPTER_CREATE_RXQUEUE)(
	NETADAPTER Adapter, PNETRXQUEUE_INIT RxQueueInit);

typedef struct _NET_ADAPTER_DATAPATH_CALLBACKS {
	ULONG Size;
	PFN_NET_ADAPTER_CREATE_TXQUEUE EvtAdapterCreateTxQueue;
	PFN_NET_ADAPTER_CREATE_RXQUEUE EvtAdapterCreateRxQueue;
} NET_ADAPTER_DATAPATH_CALLBACKS, *PNET_ADAPTER_DATAPATH_CALLBACKS;

static inline VOID NET_ADAPTER_DATAPATH_CALLBACKS_INIT(
	PNET_ADAPTER_DATAPATH_CALLBACKS Callbacks,
	PFN_NET_ADAPTER_CREATE_TXQUEUE EvtCreateTx,
	PFN_NET_ADAPTER_CREATE_RXQUEUE EvtCreateRx)
{
	RtlZeroMemory(Callbacks, sizeof(*Callbacks));
	Callbacks->Size = sizeof(*Callbacks);
	Callbacks->EvtAdapterCreateTxQueue = EvtCreateTx;
	Callbacks->EvtAdapterCreateRxQueue = EvtCreateRx;
}

/* NetAdapterCx API declarations */
extern NTSTATUS NTAPI NetDeviceInitConfig(PWDFDEVICE_INIT DeviceInit);
extern PNETADAPTER_INIT NTAPI NetAdapterInitAllocate(WDFDEVICE Device);
extern VOID NTAPI NetAdapterInitFree(PNETADAPTER_INIT AdapterInit);
extern VOID NTAPI NetAdapterInitSetDatapathCallbacks(
	PNETADAPTER_INIT AdapterInit,
	PNET_ADAPTER_DATAPATH_CALLBACKS DatapathCallbacks);
extern NTSTATUS NTAPI NetAdapterCreate(PNETADAPTER_INIT AdapterInit,
				       PWDF_OBJECT_ATTRIBUTES AdapterAttributes,
				       NETADAPTER *Adapter);
extern VOID NTAPI NetAdapterSetLinkLayerCapabilities(
	NETADAPTER Adapter, PNET_ADAPTER_LINK_LAYER_CAPABILITIES Caps);
extern VOID NTAPI NetAdapterSetLinkLayerMtuSize(NETADAPTER Adapter, ULONG MtuSize);
extern VOID NTAPI NetAdapterSetPermanentLinkLayerAddress(
	NETADAPTER Adapter, PNET_ADAPTER_LINK_LAYER_ADDRESS Address);
extern VOID NTAPI NetAdapterSetCurrentLinkLayerAddress(
	NETADAPTER Adapter, PNET_ADAPTER_LINK_LAYER_ADDRESS Address);
extern VOID NTAPI NetAdapterSetDataPathCapabilities(
	NETADAPTER Adapter,
	PNET_ADAPTER_TX_CAPABILITIES TxCaps,
	PNET_ADAPTER_RX_CAPABILITIES RxCaps);
extern VOID NTAPI NetAdapterOffloadSetTxChecksumCapabilities(
	NETADAPTER Adapter,
	const NET_ADAPTER_OFFLOAD_TX_CHECKSUM_CAPABILITIES *Caps);
extern VOID NTAPI NetAdapterOffloadSetRxChecksumCapabilities(
	NETADAPTER Adapter,
	const NET_ADAPTER_OFFLOAD_RX_CHECKSUM_CAPABILITIES *Caps);
extern VOID NTAPI NetAdapterOffloadSetGsoCapabilities(
	NETADAPTER Adapter,
	const NET_ADAPTER_OFFLOAD_GSO_CAPABILITIES *Caps);
extern VOID NTAPI NetAdapterSetLinkState(NETADAPTER Adapter,
					 PNET_ADAPTER_LINK_STATE State);
extern NTSTATUS NTAPI NetAdapterStart(NETADAPTER Adapter);
extern VOID NTAPI NetAdapterStop(NETADAPTER Adapter);

extern ULONG NTAPI NetTxQueueInitGetQueueId(PNETTXQUEUE_INIT TxQueueInit);
extern NTSTATUS NTAPI NetTxQueueCreate(PNETTXQUEUE_INIT TxQueueInit,
				       PWDF_OBJECT_ATTRIBUTES TxQueueAttributes,
				       PNET_PACKET_QUEUE_CONFIG Config,
				       NETPACKETQUEUE *PacketQueue);
extern const NET_RING_COLLECTION *NTAPI NetTxQueueGetRingCollection(
	NETPACKETQUEUE PacketQueue);
extern VOID NTAPI NetTxQueueGetExtension(NETPACKETQUEUE PacketQueue,
					 const NET_EXTENSION_QUERY *Query,
					 PNET_EXTENSION Extension);
extern VOID NTAPI NetTxQueueNotifyMoreCompletedPacketsAvailable(
	NETPACKETQUEUE PacketQueue);

extern ULONG NTAPI NetRxQueueInitGetQueueId(PNETRXQUEUE_INIT RxQueueInit);
extern NTSTATUS NTAPI NetRxQueueCreate(PNETRXQUEUE_INIT RxQueueInit,
				       PWDF_OBJECT_ATTRIBUTES RxQueueAttributes,
				       PNET_PACKET_QUEUE_CONFIG Config,
				       NETPACKETQUEUE *PacketQueue);
extern const NET_RING_COLLECTION *NTAPI NetRxQueueGetRingCollection(
	NETPACKETQUEUE PacketQueue);
extern VOID NTAPI NetRxQueueGetExtension(NETPACKETQUEUE PacketQueue,
					 const NET_EXTENSION_QUERY *Query,
					 PNET_EXTENSION Extension);
extern VOID NTAPI NetRxQueueNotifyMoreReceivedPacketsAvailable(
	NETPACKETQUEUE PacketQueue);

#endif /* KOSMBUS_WDK_STUB_NETADAPTERCX_H */
