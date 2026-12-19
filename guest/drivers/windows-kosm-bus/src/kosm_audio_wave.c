/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Kosm-Bus v1.0 Windows 11 ARM64 WaveRT / PortCls audio driver
 * (kosmaudio.sys, binding to child PDO KOSMBUS\AUDIO).
 *
 * Bridges Windows WaveRT 48 kHz 16-bit stereo (and optional 32-bit float) PCM
 * playback/capture directly to the Normal Write-Back BAR 4 Audio slice
 * (KOSM_BUS_BAR4_AUDIO_OFFSET, 2 MiB):
 *   - Page 0 (+0x00000): struct kosm_audio_header (capabilities, format,
 *     atomic mixer_volume 0..255, atomic mixer_muted 0|1, playback/capture active)
 *   - +0x10000: Playback 512 KiB SPSC PCM ring (Doorbell 0, MSI-X 24)
 *   - +0xA0000: Capture  512 KiB SPSC PCM ring (Doorbell 1, MSI-X 25)
 *
 * Exposes standard PortCls COM subdevices:
 *   - KosmWaveRT   (IPortWaveRT + IMiniportWaveRT + IMiniportWaveRTStreamNotification)
 *   - KosmTopology (IPortTopology + IMiniportTopology with Volume & Mute nodes)
 *
 * On-demand stream lifecycle matches mac/kosm-bus-host/src/audio.rs:
 *   - Playback and capture remain inactive at boot (0 idle wakeups/s).
 *   - A 500 ms silence/idle auto-stop timer clears playback_active and notifies
 *     the host doorbell so CoreAudio's AudioUnit stops cleanly during silence,
 *     resuming on-demand when active PCM frames arrive.
 */

#define KOSMBUS_NO_WDF 1

#include <initguid.h>
#include "kosmbus.h"
#include <portcls.h>

#define KOSM_AUDIO_WAVERT_BUF_BYTES     (64u * 1024u)
#define KOSM_AUDIO_MIN_INFLIGHT_FRAMES  1024u
#define KOSM_AUDIO_IDLE_STOP_MS         500u  /* matches host audio.rs SILENCE_TIMEOUT_NS */
#define KOSM_AUDIO_IDLE_POLL_MS         100u

/* Windows KSPROPERTY_AUDIO_VOLUMELEVEL fixed-point 16.16 dB range (-96 dB .. 0 dB) */
#define KOSM_AUDIO_DB_MIN               (-96 * 65536)
#define KOSM_AUDIO_DB_MAX               0
#define KOSM_AUDIO_DB_STEP              (65536 / 2) /* 0.5 dB step */

/* WaveRT filter pin IDs */
#define KOSM_WAVE_PIN_RENDER_HOST       0u
#define KOSM_WAVE_PIN_RENDER_BRIDGE     1u
#define KOSM_WAVE_PIN_CAPTURE_BRIDGE    2u
#define KOSM_WAVE_PIN_CAPTURE_HOST      3u

/* Topology filter pin IDs */
#define KOSM_TOPO_PIN_RENDER_BRIDGE     0u
#define KOSM_TOPO_PIN_SPEAKER           1u
#define KOSM_TOPO_PIN_MIC               2u
#define KOSM_TOPO_PIN_CAPTURE_BRIDGE    3u

/* Topology node IDs */
#define KOSM_TOPO_NODE_VOLUME           0u
#define KOSM_TOPO_NODE_MUTE             1u

typedef struct _KOSM_AUDIO_STREAM {
	KSPIN_LOCK Lock;
	BOOLEAN    IsCapture;
	KSSTATE    State;
	BOOLEAN    HostActive;
	BOOLEAN    PortAllocated;

	/* WaveRT cyclic DMA buffer exposed to WASAPI */
	UCHAR     *CyclicBuf;
	PMDL       CyclicMdl;
	ULONG      BufferBytes;
	ULONG      FrameBytes;
	ULONG      PeriodFrames;
	ULONG      MaxInflightFrames;
	uint16_t   WireFormat;
	uint16_t   Channels;
	uint32_t   SampleRate;

	/* Position & silence tracking */
	uint64_t   HwBaseFrames;
	uint64_t   PushedTotalFrames;
	ULONG      CyclicCursorBytes;
	ULONGLONG  LastAudioTick100ns;
	PKEVENT    NotifyEvent;
} KOSM_AUDIO_STREAM, *PKOSM_AUDIO_STREAM;

typedef struct _KOSM_AUDIO_ADAPTER {
	volatile LONG              RefCount;
	PDEVICE_OBJECT             DeviceObject;
	KOSMBUS_INTERFACE_STANDARD BusIf;
	BOOLEAN                    BusIfAcquired;
	struct kosm_svc_desc       SvcDesc;

	UCHAR                    *SliceVa;
	ULONG64                   SliceLen;
	struct kosm_audio_header *Hdr;
	uint32_t                  Capabilities;
	BOOLEAN                   HasCapture;
	volatile LONG             Removing;
	volatile LONG             Epoch;

	/* BAR 4 Playback & Capture rings */
	struct kosm_ring_hdr *PbRing;
	UCHAR                *PbData;
	uint32_t              PbCap;
	uint32_t              PbMask;
	ULONG                 PbMsix;
	BOOLEAN               PbMsixRegistered;

	struct kosm_ring_hdr *CapRing;
	UCHAR                *CapData;
	uint32_t              CapCap;
	uint32_t              CapMask;
	ULONG                 CapMsix;
	BOOLEAN               CapMsixRegistered;
	BOOLEAN               EpochRegistered;

	/* On-demand 500 ms idle auto-stop watchdog timer */
	KTIMER  IdleTimer;
	KDPC    IdleDpc;
	BOOLEAN IdleTimerArmed;

	KOSM_AUDIO_STREAM Playback;
	KOSM_AUDIO_STREAM Capture;
} KOSM_AUDIO_ADAPTER, *PKOSM_AUDIO_ADAPTER;

typedef struct _KOSM_WAVERT_STREAM {
	IMiniportWaveRTStreamNotification Iface;
	volatile LONG                     RefCount;
	PKOSM_AUDIO_ADAPTER               Adapter;
	PKOSM_AUDIO_STREAM                Stream;
	PPORTWAVERTSTREAM                 PortStream;
} KOSM_WAVERT_STREAM, *PKOSM_WAVERT_STREAM;

typedef struct _KOSM_WAVERT_MINIPORT {
	IMiniportWaveRT     Iface;
	volatile LONG       RefCount;
	PKOSM_AUDIO_ADAPTER Adapter;
	PPORTWAVERT         Port;
} KOSM_WAVERT_MINIPORT, *PKOSM_WAVERT_MINIPORT;

typedef struct _KOSM_TOPO_MINIPORT {
	IMiniportTopology   Iface;
	volatile LONG       RefCount;
	PKOSM_AUDIO_ADAPTER Adapter;
	PPORTTOPOLOGY       Port;
} KOSM_TOPO_MINIPORT, *PKOSM_TOPO_MINIPORT;

#define KOSM_GUID_INIT_11(l, w1, w2, b0, b1, b2, b3, b4, b5, b6, b7) \
	{ (l), (w1), (w2), { (b0), (b1), (b2), (b3), (b4), (b5), (b6), (b7) } }
#define KOSM_GUID_INIT(static_guid) KOSM_GUID_INIT_11(static_guid)

/*
 * In C mode, WDK portcls.h leaves INTERFACE at wdm.h's struct _INTERFACE
 * typedef when expanding DECLARE_INTERFACE_(...), so COM vtable methods
 * take PINTERFACE as their 'This' pointer (ABI-identical pointer in x0).
 */
typedef PINTERFACE KOSM_COM_THIS;

/* Static KS / KSMEDIA GUID constants for filter, pin, node, and property tables */
static const GUID KosmGuidDataFormatAudio = KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO);
static const GUID KosmGuidSubFormatPcm = KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_PCM);
static const GUID KosmGuidSubFormatFloat = KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
static const GUID KosmGuidSpecifierWaveFormatEx = KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX);
static const GUID KosmGuidCategoryAudio = KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO);
static const GUID KosmGuidNodeDac = KOSM_GUID_INIT(STATIC_KSNODETYPE_DAC);
static const GUID KosmGuidNodeAdc = KOSM_GUID_INIT(STATIC_KSNODETYPE_ADC);
static const GUID KosmGuidNodeVolume = KOSM_GUID_INIT(STATIC_KSNODETYPE_VOLUME);
static const GUID KosmGuidNodeMute = KOSM_GUID_INIT(STATIC_KSNODETYPE_MUTE);
static const GUID KosmGuidNodeSpeaker = KOSM_GUID_INIT(STATIC_KSNODETYPE_SPEAKER);
static const GUID KosmGuidNodeMicrophone = KOSM_GUID_INIT(STATIC_KSNODETYPE_MICROPHONE);
static const GUID KosmGuidPropSetAudio = KOSM_GUID_INIT(STATIC_KSPROPSETID_Audio);
static const GUID KosmGuidPropTypeGeneral = KOSM_GUID_INIT(STATIC_KSPROPTYPESETID_General);

/* Forward declarations */
NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath);

static NTSTATUS NTAPI KosmAudioAddDevice(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PDEVICE_OBJECT PhysicalDeviceObject);

static NTSTATUS NTAPI KosmAudioStartDevice(
	_In_ PDEVICE_OBJECT DeviceObject,
	_In_ PIRP Irp,
	_In_ PRESOURCELIST ResourceList);

VOID KosmAudioCleanupAdapter(_In_ PKOSM_AUDIO_ADAPTER Adapter);

static VOID KosmAudioAdapterAddRef(_In_ PKOSM_AUDIO_ADAPTER Adapter)
{
	InterlockedIncrement(&Adapter->RefCount);
}

static VOID KosmAudioAdapterRelease(_In_ PKOSM_AUDIO_ADAPTER Adapter)
{
	if (InterlockedDecrement(&Adapter->RefCount) == 0)
		KosmAudioCleanupAdapter(Adapter);
}

/* ------------------------------------------------------------------------
 * Query Parent Bus Interface via IRP_MN_QUERY_INTERFACE (PortCls WDM)
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmAudioIrpSyncCompletion(
	_In_ PDEVICE_OBJECT DeviceObject,
	_In_ PIRP Irp,
	_In_opt_ PVOID Context)
{
	UNREFERENCED_PARAMETER(DeviceObject);
	UNREFERENCED_PARAMETER(Irp);

	if (Context)
		KeSetEvent((PKEVENT)Context, IO_NO_INCREMENT, FALSE);
	return STATUS_MORE_PROCESSING_REQUIRED;
}

static NTSTATUS KosmAudioQueryBusInterface(PDEVICE_OBJECT DeviceObject,
					   PKOSMBUS_INTERFACE_STANDARD OutIf)
{
	PDEVICE_OBJECT topDev = IoGetAttachedDeviceReference(DeviceObject);
	KEVENT event;
	PIRP irp;
	PIO_STACK_LOCATION irpSp;
	NTSTATUS status;

	if (!topDev)
		return STATUS_NO_SUCH_DEVICE;

	KeInitializeEvent(&event, NotificationEvent, FALSE);
	RtlZeroMemory(OutIf, sizeof(*OutIf));

	irp = IoAllocateIrp(topDev->StackSize, FALSE);
	if (!irp) {
		ObDereferenceObject(topDev);
		return STATUS_INSUFFICIENT_RESOURCES;
	}

	irp->IoStatus.Status = STATUS_NOT_SUPPORTED;
	irp->IoStatus.Information = 0;

	irpSp = IoGetNextIrpStackLocation(irp);
	irpSp->MajorFunction = IRP_MJ_PNP;
	irpSp->MinorFunction = IRP_MN_QUERY_INTERFACE;
	irpSp->Parameters.QueryInterface.InterfaceType = &GUID_KOSMBUS_INTERFACE_STANDARD;
	irpSp->Parameters.QueryInterface.Size = sizeof(*OutIf);
	irpSp->Parameters.QueryInterface.Version = KOSMBUS_INTERFACE_VERSION;
	irpSp->Parameters.QueryInterface.Interface = (PINTERFACE)OutIf;
	irpSp->Parameters.QueryInterface.InterfaceSpecificData = NULL;

	IoSetCompletionRoutine(irp, KosmAudioIrpSyncCompletion, &event, TRUE, TRUE, TRUE);

	status = IoCallDriver(topDev, irp);
	if (status == STATUS_PENDING) {
		(void)KeWaitForSingleObject(&event, Executive, KernelMode, FALSE, NULL);
		status = irp->IoStatus.Status;
	}

	IoFreeIrp(irp);
	ObDereferenceObject(topDev);
	return status;
}

/* ------------------------------------------------------------------------
 * BAR 4 Ring Binding & Atomic Mixer Synchronization
 * ------------------------------------------------------------------------ */

static NTSTATUS KosmAudioBindRing(UCHAR *SliceBase,
				  ULONG64 SliceLen,
				  uint32_t RingOff,
				  uint32_t RingCap,
				  struct kosm_ring_hdr **OutHdr,
				  UCHAR **OutData,
				  uint32_t *OutCap,
				  uint32_t *OutMask)
{
	struct kosm_ring_hdr *ring;
	uint32_t dataOff = KOSM_AUDIO_RING_DATA_OFF;
	uint32_t magic;

	if (RingCap == 0u || !KosmIsPowerOfTwo(RingCap) ||
	    RingCap < KOSM_BUS_PAGE_SIZE ||
	    (RingOff & (KOSM_BUS_PAGE_SIZE - 1u)) != 0u) {
		return STATUS_DEVICE_DATA_ERROR;
	}

	if ((ULONG64)RingOff + (ULONG64)dataOff + (ULONG64)RingCap > SliceLen)
		return STATUS_DEVICE_DATA_ERROR;

	ring = (struct kosm_ring_hdr *)(SliceBase + RingOff);
	magic = KosmLoadAcquire32(&ring->magic);
	if (magic == KOSM_BUS_RING_MAGIC) {
		uint32_t hdrDataOff = KosmReadOnce32(&ring->data_offset);
		uint32_t hdrDataSize = KosmReadOnce32(&ring->data_size);

		if (hdrDataOff < sizeof(struct kosm_ring_hdr) ||
		    hdrDataSize != RingCap ||
		    (ULONG64)RingOff + (ULONG64)hdrDataOff + (ULONG64)hdrDataSize > SliceLen) {
			return STATUS_DEVICE_DATA_ERROR;
		}
		dataOff = hdrDataOff;
	} else if (magic != 0u) {
		return STATUS_DEVICE_DATA_ERROR;
	}

	*OutHdr = ring;
	*OutData = (UCHAR *)ring + dataOff;
	*OutCap = RingCap;
	*OutMask = RingCap - 1u;
	return STATUS_SUCCESS;
}

static LONG KosmAudioVolumeWireToDb(uint32_t WireVol)
{
	if (WireVol >= KOSM_AUDIO_MAX_VOLUME)
		return KOSM_AUDIO_DB_MAX;
	if (WireVol == 0u)
		return KOSM_AUDIO_DB_MIN;

	/* Linear map [0..255] -> [-96 dB .. 0 dB] in 16.16 fixed-point dB */
	return KOSM_AUDIO_DB_MIN +
	       (LONG)(((LONGLONG)WireVol * (LONGLONG)(-KOSM_AUDIO_DB_MIN)) /
		      (LONGLONG)KOSM_AUDIO_MAX_VOLUME);
}

static uint32_t KosmAudioVolumeDbToWire(LONG DbValue)
{
	LONGLONG scaled;

	if (DbValue >= KOSM_AUDIO_DB_MAX)
		return KOSM_AUDIO_MAX_VOLUME;
	if (DbValue <= KOSM_AUDIO_DB_MIN)
		return 0u;

	scaled = ((LONGLONG)(DbValue - KOSM_AUDIO_DB_MIN) *
		  (LONGLONG)KOSM_AUDIO_MAX_VOLUME) /
		 (LONGLONG)(-KOSM_AUDIO_DB_MIN);
	if (scaled < 0)
		return 0u;
	if (scaled > (LONGLONG)KOSM_AUDIO_MAX_VOLUME)
		return KOSM_AUDIO_MAX_VOLUME;
	return (uint32_t)scaled;
}

/* Lock-free Topology Property Handler for KSPROPERTY_AUDIO_VOLUMELEVEL / MUTE */
NTSTATUS KosmAudioMixerPropertyHandler(
	_In_ PKOSM_AUDIO_ADAPTER Adapter,
	_In_ const KSPROPERTY *Property,
	_Inout_ PVOID ValueBuffer,
	_Inout_ PULONG ValueSize)
{
	if (!Adapter || !Adapter->Hdr || !Property || !ValueBuffer || !ValueSize)
		return STATUS_INVALID_PARAMETER;
	if (InterlockedCompareExchange(&Adapter->Removing, 0, 0) != 0)
		return STATUS_DEVICE_REMOVED;

	if (Property->Id == KSPROPERTY_AUDIO_VOLUMELEVEL) {
		if (*ValueSize < sizeof(LONG))
			return STATUS_BUFFER_TOO_SMALL;

		if ((Property->Flags & KSPROPERTY_TYPE_GET) != 0u) {
			uint32_t vol = KosmLoadAcquire32(&Adapter->Hdr->mixer_volume);

			*(PLONG)ValueBuffer = KosmAudioVolumeWireToDb(vol);
			*ValueSize = sizeof(LONG);
			return STATUS_SUCCESS;
		}
		if ((Property->Flags & KSPROPERTY_TYPE_SET) != 0u) {
			uint32_t wireVol = KosmAudioVolumeDbToWire(*(const LONG *)ValueBuffer);

			KosmStoreRelease32(&Adapter->Hdr->mixer_volume, wireVol);
			return STATUS_SUCCESS;
		}
		return STATUS_NOT_SUPPORTED;
	}

	if (Property->Id == KSPROPERTY_AUDIO_MUTE) {
		if (*ValueSize < sizeof(BOOL))
			return STATUS_BUFFER_TOO_SMALL;

		if ((Property->Flags & KSPROPERTY_TYPE_GET) != 0u) {
			uint32_t muted = KosmLoadAcquire32(&Adapter->Hdr->mixer_muted);

			*(BOOL *)ValueBuffer = (muted != 0u) ? 1u : 0u;
			*ValueSize = sizeof(BOOL);
			return STATUS_SUCCESS;
		}
		if ((Property->Flags & KSPROPERTY_TYPE_SET) != 0u) {
			uint32_t newMuted = (*(const BOOL *)ValueBuffer != 0u) ? 1u : 0u;

			KosmStoreRelease32(&Adapter->Hdr->mixer_muted, newMuted);
			return STATUS_SUCCESS;
		}
		return STATUS_NOT_SUPPORTED;
	}

	return STATUS_NOT_SUPPORTED;
}

/* ------------------------------------------------------------------------
 * Playback & Capture BAR 4 PCM Streaming (with 500 ms Idle Auto-Stop)
 * ------------------------------------------------------------------------ */

static BOOLEAN KosmAudioBufferIsSilent(const UCHAR *Buf, ULONG Bytes)
{
	ULONG i;

	for (i = 0; i < Bytes; i++) {
		if (Buf[i] != 0u)
			return FALSE;
	}
	return TRUE;
}

static VOID KosmAudioRingDoorbell(PKOSM_AUDIO_ADAPTER Adapter,
				  uint32_t QueueId,
				  ULONG Value)
{
	if (Adapter->BusIfAcquired) {
		Adapter->BusIf.RingDoorbell(Adapter->BusIf.InterfaceHeader.Context,
					    KOSM_BUS_SVC_AUDIO, QueueId, Value);
	}
}

static VOID KosmAudioPbFeedLocked(PKOSM_AUDIO_ADAPTER Adapter,
				  BOOLEAN ForceDoorbell)
{
	PKOSM_AUDIO_STREAM pb = &Adapter->Playback;
	uint64_t head;
	uint64_t tail;
	uint64_t usedBytes;
	uint64_t freeBytes;
	uint32_t freeFrames;
	uint32_t inflightFrames;
	uint32_t budgetFrames;
	ULONG copyBytes;
	ULONG firstBytes;
	ULONG secondBytes;
	BOOLEAN hasAudio = FALSE;

	if (pb->State != KSSTATE_RUN || !pb->CyclicBuf ||
	    pb->FrameBytes == 0u || pb->BufferBytes == 0u) {
		if (ForceDoorbell)
			KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
		return;
	}

	head = KosmReadOnce64(&Adapter->PbRing->head);
	tail = KosmLoadAcquire64(&Adapter->PbRing->tail);
	usedBytes = head - tail;
	if (usedBytes > (uint64_t)Adapter->PbCap)
		return;

	freeBytes = (uint64_t)Adapter->PbCap - usedBytes;
	freeFrames = (uint32_t)(freeBytes / pb->FrameBytes);
	inflightFrames = (uint32_t)(usedBytes / pb->FrameBytes);

	if (inflightFrames >= pb->MaxInflightFrames || freeFrames == 0u) {
		if (ForceDoorbell ||
		    KosmReadOnce32(&Adapter->Hdr->host_playback_running) == 0u ||
		    KosmReadOnce32(&Adapter->PbRing->cons_sleeping) != 0u) {
			KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
		}
		return;
	}

	budgetFrames = pb->MaxInflightFrames - inflightFrames;
	if (budgetFrames > freeFrames)
		budgetFrames = freeFrames;
	if (budgetFrames > pb->PeriodFrames * 2u)
		budgetFrames = pb->PeriodFrames * 2u;

	copyBytes = budgetFrames * pb->FrameBytes;
	if (copyBytes > pb->BufferBytes)
		copyBytes = pb->BufferBytes;

	firstBytes = pb->BufferBytes - pb->CyclicCursorBytes;
	if (firstBytes > copyBytes)
		firstBytes = copyBytes;
	secondBytes = copyBytes - firstBytes;

	if (!KosmAudioBufferIsSilent(pb->CyclicBuf + pb->CyclicCursorBytes, firstBytes))
		hasAudio = TRUE;
	if (secondBytes > 0u && !KosmAudioBufferIsSilent(pb->CyclicBuf, secondBytes))
		hasAudio = TRUE;

	if (hasAudio) {
		pb->LastAudioTick100ns = KeQueryInterruptTime();
		if (!pb->HostActive) {
			pb->HostActive = TRUE;
			KosmStoreRelease32(&Adapter->Hdr->playback_active, 1u);
			ForceDoorbell = TRUE;
		}
	}

	if (!pb->HostActive)
		return;

	KosmRingByteWrite(Adapter->PbData, Adapter->PbCap, Adapter->PbMask,
			  &head, pb->CyclicBuf + pb->CyclicCursorBytes, firstBytes);
	if (secondBytes > 0u) {
		KosmRingByteWrite(Adapter->PbData, Adapter->PbCap, Adapter->PbMask,
				  &head, pb->CyclicBuf, secondBytes);
	}

	KosmStoreRelease64(&Adapter->PbRing->head, head);

	pb->CyclicCursorBytes = (pb->CyclicCursorBytes + copyBytes) % pb->BufferBytes;
	pb->PushedTotalFrames += (uint64_t)(copyBytes / pb->FrameBytes);

	KosmMb();
	if (ForceDoorbell ||
	    KosmReadOnce32(&Adapter->Hdr->host_playback_running) == 0u ||
	    KosmReadOnce32(&Adapter->PbRing->cons_sleeping) != 0u) {
		KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
	}
}

static VOID KosmAudioCapDrainLocked(PKOSM_AUDIO_ADAPTER Adapter)
{
	PKOSM_AUDIO_STREAM cap = &Adapter->Capture;
	uint64_t head;
	uint64_t tail;
	uint64_t availBytes;
	ULONG copyBytes;
	ULONG firstBytes;
	ULONG secondBytes;

	if (cap->State != KSSTATE_RUN || !cap->CyclicBuf ||
	    cap->FrameBytes == 0u || cap->BufferBytes == 0u) {
		return;
	}

	head = KosmLoadAcquire64(&Adapter->CapRing->head);
	tail = KosmReadOnce64(&Adapter->CapRing->tail);
	availBytes = head - tail;
	if (availBytes > (uint64_t)Adapter->CapCap) {
		KosmStoreRelease64(&Adapter->CapRing->tail, head);
		return;
	}

	availBytes -= (availBytes % cap->FrameBytes);
	if (availBytes == 0ULL)
		return;

	copyBytes = (availBytes > (uint64_t)cap->BufferBytes)
			    ? cap->BufferBytes : (ULONG)availBytes;
	if (availBytes > (uint64_t)copyBytes)
		tail += (availBytes - (uint64_t)copyBytes);

	firstBytes = cap->BufferBytes - cap->CyclicCursorBytes;
	if (firstBytes > copyBytes)
		firstBytes = copyBytes;
	secondBytes = copyBytes - firstBytes;

	KosmRingByteRead(Adapter->CapData, Adapter->CapCap, Adapter->CapMask,
			 &tail, cap->CyclicBuf + cap->CyclicCursorBytes, firstBytes);
	if (secondBytes > 0u) {
		KosmRingByteRead(Adapter->CapData, Adapter->CapCap, Adapter->CapMask,
				 &tail, cap->CyclicBuf, secondBytes);
	}

	KosmStoreRelease64(&Adapter->CapRing->tail, tail);
	cap->CyclicCursorBytes = (cap->CyclicCursorBytes + copyBytes) % cap->BufferBytes;
}

/*
 * 500 ms idle auto-stop DPC matching mac/kosm-bus-host/src/audio.rs.
 * Parks CoreAudio cleanly when guest playback outputs continuous silence.
 */
static VOID NTAPI KosmAudioIdleTimerDpc(
	_In_ PKDPC Dpc,
	_In_opt_ PVOID DeferredContext,
	_In_opt_ PVOID SystemArgument1,
	_In_opt_ PVOID SystemArgument2)
{
	PKOSM_AUDIO_ADAPTER adapter = (PKOSM_AUDIO_ADAPTER)DeferredContext;
	PKOSM_AUDIO_STREAM pb;
	KIRQL irql;
	ULONGLONG now100ns;
	ULONGLONG idleMs;

	UNREFERENCED_PARAMETER(Dpc);
	UNREFERENCED_PARAMETER(SystemArgument1);
	UNREFERENCED_PARAMETER(SystemArgument2);

	if (!adapter || InterlockedCompareExchange(&adapter->Removing, 0, 0) != 0)
		return;

	pb = &adapter->Playback;
	now100ns = KeQueryInterruptTime();

	KeAcquireSpinLock(&pb->Lock, &irql);
	if (pb->State == KSSTATE_RUN) {
		if (pb->HostActive) {
			idleMs = (now100ns >= pb->LastAudioTick100ns)
					 ? ((now100ns - pb->LastAudioTick100ns) / 10000ULL)
					 : 0ULL;
			if (idleMs >= KOSM_AUDIO_IDLE_STOP_MS) {
				pb->HostActive = FALSE;
				KosmStoreRelease32(&adapter->Hdr->playback_active, 0u);
				KosmAudioRingDoorbell(adapter, KOSM_AUDIO_QUEUE_PLAYBACK, 0u);
			}
		} else if (pb->CyclicBuf && pb->BufferBytes > 0u &&
			   !KosmAudioBufferIsSilent(pb->CyclicBuf, pb->BufferBytes)) {
			/* On-demand resume when WASAPI writes fresh non-silent audio */
			KosmAudioPbFeedLocked(adapter, TRUE);
		}
	}
	KeReleaseSpinLock(&pb->Lock, irql);
}

/* ------------------------------------------------------------------------
 * WaveRT Stream Allocation, Format Configuration, State & Position
 * ------------------------------------------------------------------------ */

NTSTATUS KosmAudioAllocateWaveRtBuffer(
	_In_ PKOSM_AUDIO_STREAM Stream,
	_In_ ULONG RequestedBytes,
	_Out_ PMDL *OutMdl)
{
	PHYSICAL_ADDRESS highest;
	ULONG allocBytes;
	UCHAR *buf;
	PMDL mdl;

	if (!Stream || !OutMdl)
		return STATUS_INVALID_PARAMETER;

	allocBytes = (RequestedBytes >= PAGE_SIZE && RequestedBytes <= (128u * 1024u))
			     ? RequestedBytes : KOSM_AUDIO_WAVERT_BUF_BYTES;
	allocBytes = KosmAlignUp32(allocBytes, PAGE_SIZE);

	highest.QuadPart = (LONGLONG)0xFFFFFFFFFFFFFFFFULL;
	buf = (UCHAR *)MmAllocateContiguousMemory(allocBytes, highest);
	if (!buf)
		return STATUS_INSUFFICIENT_RESOURCES;
	RtlZeroMemory(buf, allocBytes);

	mdl = IoAllocateMdl(buf, allocBytes, FALSE, FALSE, NULL);
	if (!mdl) {
		MmFreeContiguousMemory(buf);
		return STATUS_INSUFFICIENT_RESOURCES;
	}
	MmBuildMdlForNonPagedPool(mdl);

	Stream->CyclicBuf = buf;
	Stream->CyclicMdl = mdl;
	Stream->BufferBytes = allocBytes;
	Stream->PortAllocated = FALSE;
	*OutMdl = mdl;
	return STATUS_SUCCESS;
}

VOID KosmAudioFreeWaveRtBuffer(_In_ PKOSM_AUDIO_STREAM Stream)
{
	if (!Stream || Stream->PortAllocated)
		return;
	if (Stream->CyclicMdl) {
		IoFreeMdl(Stream->CyclicMdl);
		Stream->CyclicMdl = NULL;
	}
	if (Stream->CyclicBuf) {
		MmFreeContiguousMemory(Stream->CyclicBuf);
		Stream->CyclicBuf = NULL;
	}
	Stream->BufferBytes = 0u;
}

static NTSTATUS KosmAudioExtractWaveFormat(
	_In_ PKSDATAFORMAT DataFormat,
	_Out_ WAVEFORMATEX *OutFmt)
{
	const KSDATAFORMAT_WAVEFORMATEX *wf;

	if (!DataFormat || !OutFmt)
		return STATUS_INVALID_PARAMETER;
	if (DataFormat->FormatSize < sizeof(KSDATAFORMAT_WAVEFORMATEX))
		return STATUS_INVALID_PARAMETER;

	wf = (const KSDATAFORMAT_WAVEFORMATEX *)DataFormat;
	*OutFmt = wf->WaveFormatEx;

	if (OutFmt->wFormatTag == WAVE_FORMAT_EXTENSIBLE) {
		const KSDATAFORMAT_WAVEFORMATEXTENSIBLE *wfe;

		if (DataFormat->FormatSize < sizeof(KSDATAFORMAT_WAVEFORMATEXTENSIBLE))
			return STATUS_INVALID_PARAMETER;
		wfe = (const KSDATAFORMAT_WAVEFORMATEXTENSIBLE *)DataFormat;
		if (IsEqualGUID(&wfe->WaveFormatExt.SubFormat, &KosmGuidSubFormatPcm))
			OutFmt->wFormatTag = WAVE_FORMAT_PCM;
		else if (IsEqualGUID(&wfe->WaveFormatExt.SubFormat, &KosmGuidSubFormatFloat))
			OutFmt->wFormatTag = WAVE_FORMAT_IEEE_FLOAT;
		else
			return STATUS_NOT_SUPPORTED;
	}

	return STATUS_SUCCESS;
}

NTSTATUS KosmAudioConfigureFormat(
	_In_ PKOSM_AUDIO_ADAPTER Adapter,
	_In_ PKOSM_AUDIO_STREAM Stream,
	_In_ const WAVEFORMATEX *Fmt)
{
	uint16_t wireFmt;
	ULONG frameBytes;
	KIRQL irql;

	if (!Adapter || !Stream || !Fmt)
		return STATUS_INVALID_PARAMETER;

	if (Fmt->nSamplesPerSec != KOSM_AUDIO_DEFAULT_RATE ||
	    Fmt->nChannels != KOSM_AUDIO_DEFAULT_CHANNELS) {
		return STATUS_NOT_SUPPORTED;
	}

	if (Fmt->wFormatTag == WAVE_FORMAT_PCM && Fmt->wBitsPerSample == 16u) {
		wireFmt = KOSM_AUDIO_FMT_S16_LE;
		frameBytes = 4u;
	} else if (Fmt->wFormatTag == WAVE_FORMAT_IEEE_FLOAT &&
		   Fmt->wBitsPerSample == 32u &&
		   (Adapter->Capabilities & KOSM_AUDIO_CAP_FMT_F32_LE) != 0u) {
		wireFmt = KOSM_AUDIO_FMT_F32_LE;
		frameBytes = 8u;
	} else {
		return STATUS_NOT_SUPPORTED;
	}

	KeAcquireSpinLock(&Stream->Lock, &irql);
	Stream->SampleRate = Fmt->nSamplesPerSec;
	Stream->Channels = Fmt->nChannels;
	Stream->WireFormat = wireFmt;
	Stream->FrameBytes = frameBytes;
	Stream->PeriodFrames = KOSM_AUDIO_DEFAULT_PERIOD_FRAMES;
	Stream->MaxInflightFrames = KOSM_AUDIO_MIN_INFLIGHT_FRAMES;

	if (!Stream->IsCapture) {
		KosmWriteOnce32(&Adapter->Hdr->playback_rate, Stream->SampleRate);
		Adapter->Hdr->playback_channels = Stream->Channels;
		Adapter->Hdr->playback_format = wireFmt;
		KosmWriteOnce32(&Adapter->Hdr->playback_period_frames, Stream->PeriodFrames);
	} else {
		KosmWriteOnce32(&Adapter->Hdr->capture_rate, Stream->SampleRate);
		Adapter->Hdr->capture_channels = Stream->Channels;
		Adapter->Hdr->capture_format = wireFmt;
		KosmWriteOnce32(&Adapter->Hdr->capture_period_frames, Stream->PeriodFrames);
	}
	KosmMb();
	KeReleaseSpinLock(&Stream->Lock, irql);

	return STATUS_SUCCESS;
}

NTSTATUS KosmAudioSetStreamState(
	_In_ PKOSM_AUDIO_ADAPTER Adapter,
	_In_ PKOSM_AUDIO_STREAM Stream,
	_In_ KSSTATE NewState)
{
	KIRQL irql;
	LARGE_INTEGER due;

	if (!Adapter || !Stream || !Adapter->Hdr)
		return STATUS_INVALID_PARAMETER;
	if (InterlockedCompareExchange(&Adapter->Removing, 0, 0) != 0)
		return STATUS_DEVICE_REMOVED;

	KeAcquireSpinLock(&Stream->Lock, &irql);

	if (NewState == KSSTATE_RUN) {
		if (!Stream->IsCapture) {
			uint64_t head = KosmReadOnce64(&Adapter->PbRing->head);
			uint64_t tail = KosmLoadAcquire64(&Adapter->PbRing->tail);
			uint64_t used = head - tail;
			uint64_t leftover = (Stream->FrameBytes > 0u && used <= (uint64_t)Adapter->PbCap)
						    ? (used / Stream->FrameBytes) : 0ULL;

			if (Stream->State == KSSTATE_STOP || Stream->State == KSSTATE_ACQUIRE) {
				Stream->HwBaseFrames =
					KosmLoadAcquire64(&Adapter->Hdr->playback_frames_consumed) +
					leftover;
				Stream->PushedTotalFrames = 0ULL;
				Stream->CyclicCursorBytes = 0u;
			}
			Stream->State = KSSTATE_RUN;
			Stream->HostActive = TRUE;
			Stream->LastAudioTick100ns = KeQueryInterruptTime();

			KosmStoreRelease32(&Adapter->PbRing->irq_state, KOSM_IRQ_ARMED);
			KosmStoreRelease32(&Adapter->Hdr->playback_active, 1u);
			KosmAudioPbFeedLocked(Adapter, TRUE);

			due.QuadPart = -(LONGLONG)KOSM_AUDIO_IDLE_POLL_MS * 10000LL;
			KeSetTimerEx(&Adapter->IdleTimer, due,
				     (LONG)KOSM_AUDIO_IDLE_POLL_MS, &Adapter->IdleDpc);
			Adapter->IdleTimerArmed = TRUE;
		} else if (Adapter->HasCapture && Adapter->CapRing) {
			if (Stream->State == KSSTATE_STOP || Stream->State == KSSTATE_ACQUIRE) {
				uint64_t head = KosmLoadAcquire64(&Adapter->CapRing->head);
				KosmStoreRelease64(&Adapter->CapRing->tail, head);
				Stream->CyclicCursorBytes = 0u;
			}
			Stream->State = KSSTATE_RUN;
			Stream->HostActive = TRUE;
			KosmStoreRelease32(&Adapter->CapRing->irq_state, KOSM_IRQ_ARMED);
			KosmStoreRelease32(&Adapter->Hdr->capture_active, 1u);
			KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_CAPTURE, 1u);
		}
	} else {
		Stream->State = NewState;
		Stream->HostActive = FALSE;
		if (!Stream->IsCapture) {
			KosmStoreRelease32(&Adapter->Hdr->playback_active, 0u);
			KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_PLAYBACK, 0u);
			if (Adapter->IdleTimerArmed) {
				KeCancelTimer(&Adapter->IdleTimer);
				Adapter->IdleTimerArmed = FALSE;
			}
		} else if (Adapter->HasCapture) {
			KosmStoreRelease32(&Adapter->Hdr->capture_active, 0u);
			KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_CAPTURE, 0u);
		}
	}

	KeReleaseSpinLock(&Stream->Lock, irql);
	return STATUS_SUCCESS;
}

NTSTATUS KosmAudioGetStreamPosition(
	_In_ PKOSM_AUDIO_ADAPTER Adapter,
	_In_ PKOSM_AUDIO_STREAM Stream,
	_Out_ PKSAUDIO_POSITION Position)
{
	KIRQL irql;

	if (!Adapter || !Stream || !Position || Stream->BufferBytes == 0u)
		return STATUS_INVALID_PARAMETER;

	KeAcquireSpinLock(&Stream->Lock, &irql);
	if (!Stream->IsCapture) {
		uint64_t consumed;
		uint64_t delta;

		if (Stream->State == KSSTATE_RUN && !Stream->HostActive &&
		    Stream->CyclicBuf &&
		    !KosmAudioBufferIsSilent(Stream->CyclicBuf, Stream->BufferBytes)) {
			KosmAudioPbFeedLocked(Adapter, TRUE);
		}
		consumed = KosmLoadAcquire64(&Adapter->Hdr->playback_frames_consumed);
		delta = (consumed > Stream->HwBaseFrames)
				? (consumed - Stream->HwBaseFrames) : 0ULL;

		if (delta > Stream->PushedTotalFrames)
			delta = Stream->PushedTotalFrames;

		Position->PlayOffset =
			(delta * (uint64_t)Stream->FrameBytes) % (uint64_t)Stream->BufferBytes;
		Position->WriteOffset = (ULONGLONG)Stream->CyclicCursorBytes;
	} else {
		if (Stream->State == KSSTATE_RUN)
			KosmAudioCapDrainLocked(Adapter);
		Position->PlayOffset = (ULONGLONG)Stream->CyclicCursorBytes;
		Position->WriteOffset = (ULONGLONG)Stream->CyclicCursorBytes;
	}
	KeReleaseSpinLock(&Stream->Lock, irql);

	return STATUS_SUCCESS;
}

/* ------------------------------------------------------------------------
 * MSI-X 24/25 DPCs & Host Epoch Reset Handler
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmAudioPbMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_AUDIO_ADAPTER adapter = (PKOSM_AUDIO_ADAPTER)Context;
	PKEVENT notifyEv = NULL;
	KIRQL irql;

	UNREFERENCED_PARAMETER(Vector);

	KeAcquireSpinLock(&adapter->Playback.Lock, &irql);
	if (adapter->Playback.State == KSSTATE_RUN) {
		KosmAudioPbFeedLocked(adapter, FALSE);
		KosmStoreRelease32(&adapter->PbRing->irq_state, KOSM_IRQ_ARMED);
		KosmMb();
		notifyEv = adapter->Playback.NotifyEvent;
	}
	KeReleaseSpinLock(&adapter->Playback.Lock, irql);

	if (notifyEv)
		KeSetEvent(notifyEv, IO_NO_INCREMENT, FALSE);
}

static VOID NTAPI KosmAudioCapMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_AUDIO_ADAPTER adapter = (PKOSM_AUDIO_ADAPTER)Context;
	PKEVENT notifyEv = NULL;
	KIRQL irql;

	UNREFERENCED_PARAMETER(Vector);

	KeAcquireSpinLock(&adapter->Capture.Lock, &irql);
	if (adapter->Capture.State == KSSTATE_RUN) {
		KosmAudioCapDrainLocked(adapter);
		KosmStoreRelease32(&adapter->CapRing->irq_state, KOSM_IRQ_ARMED);
		KosmMb();
		notifyEv = adapter->Capture.NotifyEvent;
	}
	KeReleaseSpinLock(&adapter->Capture.Lock, irql);

	if (notifyEv)
		KeSetEvent(notifyEv, IO_NO_INCREMENT, FALSE);
}

static VOID NTAPI KosmAudioOnEpoch(_In_ PVOID Context, _In_ ULONG NewEpoch)
{
	PKOSM_AUDIO_ADAPTER adapter = (PKOSM_AUDIO_ADAPTER)Context;

	InterlockedExchange(&adapter->Epoch, (LONG)NewEpoch);
	if (InterlockedCompareExchange(&adapter->Removing, 0, 0) != 0)
		return;

	(void)KosmAudioSetStreamState(adapter, &adapter->Playback, KSSTATE_STOP);
	if (adapter->HasCapture)
		(void)KosmAudioSetStreamState(adapter, &adapter->Capture, KSSTATE_STOP);
}

VOID KosmAudioCleanupAdapter(_In_ PKOSM_AUDIO_ADAPTER Adapter)
{
	if (!Adapter)
		return;

	InterlockedExchange(&Adapter->Removing, 1);

	if (Adapter->IdleTimerArmed) {
		KeCancelTimer(&Adapter->IdleTimer);
		Adapter->IdleTimerArmed = FALSE;
	}

	if (Adapter->Hdr) {
		KosmStoreRelease32(&Adapter->Hdr->playback_active, 0u);
		KosmStoreRelease32(&Adapter->Hdr->capture_active, 0u);
	}
	if (Adapter->PbRing)
		KosmWriteOnce32(&Adapter->PbRing->irq_state, KOSM_IRQ_FIRED);
	if (Adapter->CapRing)
		KosmWriteOnce32(&Adapter->CapRing->irq_state, KOSM_IRQ_FIRED);
	KosmMb();

	KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_PLAYBACK, 0u);
	if (Adapter->HasCapture)
		KosmAudioRingDoorbell(Adapter, KOSM_AUDIO_QUEUE_CAPTURE, 0u);

	if (Adapter->BusIfAcquired) {
		if (Adapter->EpochRegistered) {
			Adapter->BusIf.UnregisterEpochCallback(
				Adapter->BusIf.InterfaceHeader.Context,
				KOSM_BUS_SVC_AUDIO);
			Adapter->EpochRegistered = FALSE;
		}
		if (Adapter->CapMsixRegistered) {
			Adapter->BusIf.UnregisterMsixHandler(
				Adapter->BusIf.InterfaceHeader.Context,
				Adapter->CapMsix);
			Adapter->CapMsixRegistered = FALSE;
		}
		if (Adapter->PbMsixRegistered) {
			Adapter->BusIf.UnregisterMsixHandler(
				Adapter->BusIf.InterfaceHeader.Context,
				Adapter->PbMsix);
			Adapter->PbMsixRegistered = FALSE;
		}
		KeFlushQueuedDpcs();

		Adapter->BusIf.InterfaceHeader.InterfaceDereference(
			Adapter->BusIf.InterfaceHeader.Context);
		Adapter->BusIfAcquired = FALSE;
	}

	KosmAudioFreeWaveRtBuffer(&Adapter->Playback);
	KosmAudioFreeWaveRtBuffer(&Adapter->Capture);
	ExFreePoolWithTag(Adapter, KOSMBUS_POOL_TAG_AUDIO);
}

/* ------------------------------------------------------------------------
 * COM IMiniportWaveRTStreamNotification Implementation
 * ------------------------------------------------------------------------ */

static VOID KosmWaveStreamReleaseBuffer(PKOSM_WAVERT_STREAM Ws,
					PMDL AudioBufferMdl)
{
	PKOSM_AUDIO_STREAM stream = Ws->Stream;
	UCHAR *buf = NULL;
	PMDL mdl = NULL;
	BOOLEAN portAlloc = FALSE;
	KIRQL irql;

	KeAcquireSpinLock(&stream->Lock, &irql);
	buf = stream->CyclicBuf;
	mdl = stream->CyclicMdl;
	portAlloc = stream->PortAllocated;
	stream->CyclicBuf = NULL;
	stream->CyclicMdl = NULL;
	stream->BufferBytes = 0u;
	stream->PortAllocated = FALSE;
	KeReleaseSpinLock(&stream->Lock, irql);

	if (!mdl)
		mdl = AudioBufferMdl;

	if (portAlloc && Ws->PortStream) {
		if (buf && mdl) {
			Ws->PortStream->lpVtbl->UnmapAllocatedPages(
				(KOSM_COM_THIS)Ws->PortStream, buf, mdl);
		}
		if (mdl) {
			Ws->PortStream->lpVtbl->FreePagesFromMdl(
				(KOSM_COM_THIS)Ws->PortStream, mdl);
		}
	} else {
		if (mdl)
			IoFreeMdl(mdl);
		if (buf)
			MmFreeContiguousMemory(buf);
	}
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_QueryInterface(
	_In_ KOSM_COM_THIS This,
	_In_ REFIID InterfaceId,
	_COM_Outptr_ PVOID *Object)
{
	IMiniportWaveRTStreamNotification *iface =
		(IMiniportWaveRTStreamNotification *)This;

	if (!Object)
		return STATUS_INVALID_PARAMETER;

	if (IsEqualGUID(InterfaceId, &IID_IUnknown) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniportWaveRTStream) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniportWaveRTStreamNotification)) {
		iface->lpVtbl->AddRef(This);
		*Object = iface;
		return STATUS_SUCCESS;
	}

	*Object = NULL;
	return STATUS_INVALID_PARAMETER;
}

static ULONG STDMETHODCALLTYPE KosmWaveStream_AddRef(_In_ KOSM_COM_THIS This)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);

	return (ULONG)InterlockedIncrement(&ws->RefCount);
}

static ULONG STDMETHODCALLTYPE KosmWaveStream_Release(_In_ KOSM_COM_THIS This)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);
	LONG count = InterlockedDecrement(&ws->RefCount);

	if (count == 0) {
		KIRQL irql;

		if (ws->Adapter && ws->Stream) {
			(void)KosmAudioSetStreamState(ws->Adapter, ws->Stream, KSSTATE_STOP);
			KeAcquireSpinLock(&ws->Stream->Lock, &irql);
			ws->Stream->NotifyEvent = NULL;
			KeReleaseSpinLock(&ws->Stream->Lock, irql);
			KosmWaveStreamReleaseBuffer(ws, NULL);
		}
		if (ws->PortStream) {
			ws->PortStream->lpVtbl->Release((KOSM_COM_THIS)ws->PortStream);
			ws->PortStream = NULL;
		}
		if (ws->Adapter) {
			KosmAudioAdapterRelease(ws->Adapter);
			ws->Adapter = NULL;
		}
		ExFreePoolWithTag(ws, KOSMBUS_POOL_TAG_AUDIO);
	}
	return (ULONG)count;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_SetFormat(
	_In_ KOSM_COM_THIS This,
	_In_ PKSDATAFORMAT DataFormat)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);
	WAVEFORMATEX fmt;
	NTSTATUS status;

	status = KosmAudioExtractWaveFormat(DataFormat, &fmt);
	if (!NT_SUCCESS(status))
		return status;
	return KosmAudioConfigureFormat(ws->Adapter, ws->Stream, &fmt);
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_SetState(
	_In_ KOSM_COM_THIS This,
	_In_ KSSTATE State)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);

	return KosmAudioSetStreamState(ws->Adapter, ws->Stream, State);
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_GetPosition(
	_In_ KOSM_COM_THIS This,
	_Out_ PKSAUDIO_POSITION Position)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);

	return KosmAudioGetStreamPosition(ws->Adapter, ws->Stream, Position);
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_AllocateAudioBuffer(
	_In_ KOSM_COM_THIS This,
	_In_ ULONG RequestedSize,
	_Out_ PMDL *AudioBufferMdl,
	_Out_ ULONG *ActualSize,
	_Out_ ULONG *OffsetFromFirstPage,
	_Out_ MEMORY_CACHING_TYPE *CacheType)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);
	PKOSM_AUDIO_STREAM stream = ws->Stream;
	PHYSICAL_ADDRESS highest;
	ULONG allocBytes;
	PMDL mdl = NULL;
	UCHAR *buf = NULL;
	KIRQL irql;

	if (!AudioBufferMdl || !ActualSize || !OffsetFromFirstPage || !CacheType)
		return STATUS_INVALID_PARAMETER;

	KosmWaveStreamReleaseBuffer(ws, NULL);

	allocBytes = (RequestedSize >= PAGE_SIZE && RequestedSize <= (128u * 1024u))
			     ? RequestedSize : KOSM_AUDIO_WAVERT_BUF_BYTES;
	allocBytes = KosmAlignUp32(allocBytes, PAGE_SIZE);

	if (ws->PortStream) {
		highest.QuadPart = (LONGLONG)0xFFFFFFFFFFFFFFFFULL;
		mdl = ws->PortStream->lpVtbl->AllocatePagesForMdl(
			(KOSM_COM_THIS)ws->PortStream, highest, allocBytes);
		if (!mdl)
			return STATUS_INSUFFICIENT_RESOURCES;

		buf = (UCHAR *)ws->PortStream->lpVtbl->MapAllocatedPages(
			(KOSM_COM_THIS)ws->PortStream, mdl, MmCached);
		if (!buf) {
			ws->PortStream->lpVtbl->FreePagesFromMdl(
				(KOSM_COM_THIS)ws->PortStream, mdl);
			return STATUS_INSUFFICIENT_RESOURCES;
		}
		RtlZeroMemory(buf, allocBytes);

		KeAcquireSpinLock(&stream->Lock, &irql);
		stream->CyclicBuf = buf;
		stream->CyclicMdl = mdl;
		stream->BufferBytes = allocBytes;
		stream->PortAllocated = TRUE;
		KeReleaseSpinLock(&stream->Lock, irql);
	} else {
		NTSTATUS status = KosmAudioAllocateWaveRtBuffer(stream, allocBytes, &mdl);

		if (!NT_SUCCESS(status))
			return status;
	}

	*AudioBufferMdl = mdl;
	*ActualSize = allocBytes;
	*OffsetFromFirstPage = 0u;
	*CacheType = MmCached;
	return STATUS_SUCCESS;
}

static VOID STDMETHODCALLTYPE KosmWaveStream_FreeAudioBuffer(
	_In_ KOSM_COM_THIS This,
	_In_opt_ PMDL AudioBufferMdl,
	_In_ ULONG BufferSize)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);

	UNREFERENCED_PARAMETER(BufferSize);
	KosmWaveStreamReleaseBuffer(ws, AudioBufferMdl);
}

static VOID STDMETHODCALLTYPE KosmWaveStream_GetHWLatency(
	_In_ KOSM_COM_THIS This,
	_Out_ KSRTAUDIO_HWLATENCY *HwLatency)
{
	UNREFERENCED_PARAMETER(This);

	if (HwLatency) {
		HwLatency->FifoSize = 0u;
		HwLatency->ChipsetDelay = 0u;
		HwLatency->CodecDelay = 0u;
	}
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_GetPositionRegister(
	_In_ KOSM_COM_THIS This,
	_Out_ KSRTAUDIO_HWREGISTER *Register)
{
	UNREFERENCED_PARAMETER(This);
	UNREFERENCED_PARAMETER(Register);

	return STATUS_NOT_SUPPORTED;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_GetClockRegister(
	_In_ KOSM_COM_THIS This,
	_Out_ KSRTAUDIO_HWREGISTER *Register)
{
	UNREFERENCED_PARAMETER(This);
	UNREFERENCED_PARAMETER(Register);

	return STATUS_NOT_SUPPORTED;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_AllocateBufferWithNotification(
	_In_ KOSM_COM_THIS This,
	_In_ ULONG NotificationCount,
	_In_ ULONG RequestedSize,
	_Out_ PMDL *AudioBufferMdl,
	_Out_ ULONG *ActualSize,
	_Out_ ULONG *OffsetFromFirstPage,
	_Out_ MEMORY_CACHING_TYPE *CacheType)
{
	if (NotificationCount == 0u || NotificationCount > 4u)
		return STATUS_INVALID_PARAMETER;

	return KosmWaveStream_AllocateAudioBuffer(
		This, RequestedSize, AudioBufferMdl, ActualSize,
		OffsetFromFirstPage, CacheType);
}

static VOID STDMETHODCALLTYPE KosmWaveStream_FreeBufferWithNotification(
	_In_ KOSM_COM_THIS This,
	_In_ PMDL AudioBufferMdl,
	_In_ ULONG BufferSize)
{
	KosmWaveStream_FreeAudioBuffer(This, AudioBufferMdl, BufferSize);
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_RegisterNotificationEvent(
	_In_ KOSM_COM_THIS This,
	_In_ PKEVENT NotificationEvent)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);
	KIRQL irql;

	if (!NotificationEvent)
		return STATUS_INVALID_PARAMETER;

	KeAcquireSpinLock(&ws->Stream->Lock, &irql);
	ws->Stream->NotifyEvent = NotificationEvent;
	KeReleaseSpinLock(&ws->Stream->Lock, irql);
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveStream_UnregisterNotificationEvent(
	_In_ KOSM_COM_THIS This,
	_In_ PKEVENT NotificationEvent)
{
	PKOSM_WAVERT_STREAM ws = CONTAINING_RECORD(This, KOSM_WAVERT_STREAM, Iface);
	KIRQL irql;

	KeAcquireSpinLock(&ws->Stream->Lock, &irql);
	if (ws->Stream->NotifyEvent == NotificationEvent)
		ws->Stream->NotifyEvent = NULL;
	KeReleaseSpinLock(&ws->Stream->Lock, irql);
	return STATUS_SUCCESS;
}

static IMiniportWaveRTStreamNotificationVtbl KosmWaveStreamVtbl = {
	KosmWaveStream_QueryInterface,
	KosmWaveStream_AddRef,
	KosmWaveStream_Release,
	KosmWaveStream_SetFormat,
	KosmWaveStream_SetState,
	KosmWaveStream_GetPosition,
	KosmWaveStream_AllocateAudioBuffer,
	KosmWaveStream_FreeAudioBuffer,
	KosmWaveStream_GetHWLatency,
	KosmWaveStream_GetPositionRegister,
	KosmWaveStream_GetClockRegister,
	KosmWaveStream_AllocateBufferWithNotification,
	KosmWaveStream_FreeBufferWithNotification,
	KosmWaveStream_RegisterNotificationEvent,
	KosmWaveStream_UnregisterNotificationEvent,
};

/* ------------------------------------------------------------------------
 * WaveRT Filter Descriptor Tables & COM IMiniportWaveRT Implementation
 * ------------------------------------------------------------------------ */

static KSDATARANGE_AUDIO KosmWavePcmDataRange = {
	{
		{
			sizeof(KSDATARANGE_AUDIO),
			0u,
			0u,
			0u,
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_PCM),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
		}
	},
	KOSM_AUDIO_DEFAULT_CHANNELS,
	16u,
	16u,
	KOSM_AUDIO_DEFAULT_RATE,
	KOSM_AUDIO_DEFAULT_RATE
};

static KSDATARANGE_AUDIO KosmWaveFloatDataRange = {
	{
		{
			sizeof(KSDATARANGE_AUDIO),
			0u,
			0u,
			0u,
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
		}
	},
	KOSM_AUDIO_DEFAULT_CHANNELS,
	32u,
	32u,
	KOSM_AUDIO_DEFAULT_RATE,
	KOSM_AUDIO_DEFAULT_RATE
};

static KSDATARANGE KosmWaveBridgeDataRange = {
	{
		sizeof(KSDATARANGE),
		0u,
		0u,
		0u,
		KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO),
		KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_ANALOG),
		KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_NONE)
	}
};

static PKSDATARANGE KosmWaveHostRanges[] = {
	(PKSDATARANGE)&KosmWavePcmDataRange,
	(PKSDATARANGE)&KosmWaveFloatDataRange,
};

static PKSDATARANGE KosmWavePcmOnlyRanges[] = {
	(PKSDATARANGE)&KosmWavePcmDataRange,
};

static PKSDATARANGE KosmWaveBridgeRanges[] = {
	&KosmWaveBridgeDataRange,
};

static const PCPIN_DESCRIPTOR KosmWavePinsFull[] = {
	/* Pin 0: Render host sink */
	{
		1u, 1u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveHostRanges), KosmWaveHostRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_SINK,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 1: Render bridge output -> Topology */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 2: Capture bridge input <- Topology */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 3: Capture host source */
	{
		1u, 1u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWavePcmOnlyRanges), KosmWavePcmOnlyRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_SINK,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
};

static const PCNODE_DESCRIPTOR KosmWaveNodesFull[] = {
	{ 0u, NULL, &KosmGuidNodeDac, NULL },
	{ 0u, NULL, &KosmGuidNodeAdc, NULL },
};

static const PCCONNECTION_DESCRIPTOR KosmWaveConnsFull[] = {
	{ PCFILTER_NODE, KOSM_WAVE_PIN_RENDER_HOST,   0u, 1u },
	{ 0u,            0u,                          PCFILTER_NODE, KOSM_WAVE_PIN_RENDER_BRIDGE },
	{ PCFILTER_NODE, KOSM_WAVE_PIN_CAPTURE_BRIDGE, 1u, 1u },
	{ 1u,            0u,                          PCFILTER_NODE, KOSM_WAVE_PIN_CAPTURE_HOST },
};

static const GUID KosmWaveCategoriesRenderOnly[] = {
	KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_RENDER),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_REALTIME),
};

static const GUID KosmWaveCategoriesFull[] = {
	KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_RENDER),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_CAPTURE),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_REALTIME),
};

static PCFILTER_DESCRIPTOR KosmWaveFilterDescRenderOnly = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	2u,
	KosmWavePinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	1u,
	KosmWaveNodesFull,
	2u,
	KosmWaveConnsFull,
	ARRAYSIZE(KosmWaveCategoriesRenderOnly),
	KosmWaveCategoriesRenderOnly
};

static PCFILTER_DESCRIPTOR KosmWaveFilterDescFull = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	ARRAYSIZE(KosmWavePinsFull),
	KosmWavePinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	ARRAYSIZE(KosmWaveNodesFull),
	KosmWaveNodesFull,
	ARRAYSIZE(KosmWaveConnsFull),
	KosmWaveConnsFull,
	ARRAYSIZE(KosmWaveCategoriesFull),
	KosmWaveCategoriesFull
};

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_QueryInterface(
	_In_ KOSM_COM_THIS This,
	_In_ REFIID InterfaceId,
	_COM_Outptr_ PVOID *Object)
{
	IMiniportWaveRT *iface = (IMiniportWaveRT *)This;

	if (!Object)
		return STATUS_INVALID_PARAMETER;

	if (IsEqualGUID(InterfaceId, &IID_IUnknown) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniport) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniportWaveRT)) {
		iface->lpVtbl->AddRef(This);
		*Object = iface;
		return STATUS_SUCCESS;
	}

	*Object = NULL;
	return STATUS_INVALID_PARAMETER;
}

static ULONG STDMETHODCALLTYPE KosmWaveMiniport_AddRef(_In_ KOSM_COM_THIS This)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);

	return (ULONG)InterlockedIncrement(&mp->RefCount);
}

static ULONG STDMETHODCALLTYPE KosmWaveMiniport_Release(_In_ KOSM_COM_THIS This)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);
	LONG count = InterlockedDecrement(&mp->RefCount);

	if (count == 0) {
		if (mp->Port) {
			mp->Port->lpVtbl->Release((KOSM_COM_THIS)mp->Port);
			mp->Port = NULL;
		}
		if (mp->Adapter) {
			KosmAudioAdapterRelease(mp->Adapter);
			mp->Adapter = NULL;
		}
		ExFreePoolWithTag(mp, KOSMBUS_POOL_TAG_AUDIO);
	}
	return (ULONG)count;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_GetDescription(
	_In_ KOSM_COM_THIS This,
	_Out_ PPCFILTER_DESCRIPTOR *Description)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);

	if (!Description)
		return STATUS_INVALID_PARAMETER;

	*Description = mp->Adapter->HasCapture
			       ? &KosmWaveFilterDescFull
			       : &KosmWaveFilterDescRenderOnly;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_DataRangeIntersection(
	_In_ KOSM_COM_THIS This,
	_In_ ULONG PinId,
	_In_ PKSDATARANGE DataRange,
	_In_ PKSDATARANGE MatchingDataRange,
	_In_ ULONG OutputBufferLength,
	_Out_writes_bytes_to_opt_(OutputBufferLength, *ResultantFormatLength) PVOID ResultantFormat,
	_Out_ PULONG ResultantFormatLength)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);
	const KSDATARANGE_AUDIO *req;
	PKSDATAFORMAT_WAVEFORMATEX outFmt;
	BOOLEAN wantFloat = FALSE;
	USHORT bits;

	UNREFERENCED_PARAMETER(MatchingDataRange);

	if (!DataRange || !ResultantFormatLength)
		return STATUS_INVALID_PARAMETER;
	if (PinId != KOSM_WAVE_PIN_RENDER_HOST && PinId != KOSM_WAVE_PIN_CAPTURE_HOST)
		return STATUS_NO_MATCH;
	if (DataRange->FormatSize < sizeof(KSDATARANGE_AUDIO))
		return STATUS_NO_MATCH;

	req = (const KSDATARANGE_AUDIO *)DataRange;
	if (!IsEqualGUID(&req->DataRange.MajorFormat, &KosmGuidDataFormatAudio))
		return STATUS_NO_MATCH;
	if (req->MaximumChannels < KOSM_AUDIO_DEFAULT_CHANNELS ||
	    req->MinimumSampleFrequency > KOSM_AUDIO_DEFAULT_RATE ||
	    req->MaximumSampleFrequency < KOSM_AUDIO_DEFAULT_RATE) {
		return STATUS_NO_MATCH;
	}

	if (IsEqualGUID(&req->DataRange.SubFormat, &KosmGuidSubFormatFloat)) {
		if (PinId != KOSM_WAVE_PIN_RENDER_HOST ||
		    (mp->Adapter->Capabilities & KOSM_AUDIO_CAP_FMT_F32_LE) == 0u ||
		    req->MinimumBitsPerSample > 32u || req->MaximumBitsPerSample < 32u) {
			return STATUS_NO_MATCH;
		}
		wantFloat = TRUE;
	} else if (IsEqualGUID(&req->DataRange.SubFormat, &KosmGuidSubFormatPcm)) {
		if (req->MinimumBitsPerSample > 16u || req->MaximumBitsPerSample < 16u)
			return STATUS_NO_MATCH;
	} else {
		return STATUS_NO_MATCH;
	}

	*ResultantFormatLength = sizeof(KSDATAFORMAT_WAVEFORMATEX);
	if (OutputBufferLength == 0u)
		return STATUS_BUFFER_OVERFLOW;
	if (OutputBufferLength < sizeof(KSDATAFORMAT_WAVEFORMATEX) || !ResultantFormat)
		return STATUS_BUFFER_TOO_SMALL;

	bits = wantFloat ? 32u : 16u;
	outFmt = (PKSDATAFORMAT_WAVEFORMATEX)ResultantFormat;
	RtlZeroMemory(outFmt, sizeof(*outFmt));
	outFmt->DataFormat.FormatSize = sizeof(KSDATAFORMAT_WAVEFORMATEX);
	outFmt->DataFormat.SampleSize = (ULONG)(KOSM_AUDIO_DEFAULT_CHANNELS * (bits / 8u));
	outFmt->DataFormat.MajorFormat = KosmGuidDataFormatAudio;
	outFmt->DataFormat.SubFormat = wantFloat ? KosmGuidSubFormatFloat : KosmGuidSubFormatPcm;
	outFmt->DataFormat.Specifier = KosmGuidSpecifierWaveFormatEx;

	outFmt->WaveFormatEx.wFormatTag = wantFloat ? WAVE_FORMAT_IEEE_FLOAT : WAVE_FORMAT_PCM;
	outFmt->WaveFormatEx.nChannels = KOSM_AUDIO_DEFAULT_CHANNELS;
	outFmt->WaveFormatEx.nSamplesPerSec = KOSM_AUDIO_DEFAULT_RATE;
	outFmt->WaveFormatEx.wBitsPerSample = bits;
	outFmt->WaveFormatEx.nBlockAlign = (USHORT)(KOSM_AUDIO_DEFAULT_CHANNELS * (bits / 8u));
	outFmt->WaveFormatEx.nAvgBytesPerSec =
		KOSM_AUDIO_DEFAULT_RATE * outFmt->WaveFormatEx.nBlockAlign;
	outFmt->WaveFormatEx.cbSize = 0u;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_Init(
	_In_ KOSM_COM_THIS This,
	_In_ PUNKNOWN UnknownAdapter,
	_In_ PRESOURCELIST ResourceList,
	_In_ PPORTWAVERT Port)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);

	UNREFERENCED_PARAMETER(UnknownAdapter);
	UNREFERENCED_PARAMETER(ResourceList);

	if (!Port)
		return STATUS_INVALID_PARAMETER;

	Port->lpVtbl->AddRef((KOSM_COM_THIS)Port);
	mp->Port = Port;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_NewStream(
	_In_ KOSM_COM_THIS This,
	_Out_ PMINIPORTWAVERTSTREAM *Stream,
	_In_ PPORTWAVERTSTREAM PortStream,
	_In_ ULONG Pin,
	_In_ BOOLEAN Capture,
	_In_ PKSDATAFORMAT DataFormat)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);
	PKOSM_WAVERT_STREAM ws;
	PKOSM_AUDIO_STREAM audioStream;
	WAVEFORMATEX fmt;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Pin);

	if (!Stream || !PortStream || !DataFormat)
		return STATUS_INVALID_PARAMETER;
	if (Capture && !mp->Adapter->HasCapture)
		return STATUS_NOT_SUPPORTED;

	status = KosmAudioExtractWaveFormat(DataFormat, &fmt);
	if (!NT_SUCCESS(status))
		return status;

	audioStream = Capture ? &mp->Adapter->Capture : &mp->Adapter->Playback;
	status = KosmAudioConfigureFormat(mp->Adapter, audioStream, &fmt);
	if (!NT_SUCCESS(status))
		return status;

	ws = (PKOSM_WAVERT_STREAM)ExAllocatePool2(
		POOL_FLAG_NON_PAGED, sizeof(*ws), KOSMBUS_POOL_TAG_AUDIO);
	if (!ws)
		return STATUS_INSUFFICIENT_RESOURCES;

	RtlZeroMemory(ws, sizeof(*ws));
	ws->Iface.lpVtbl = &KosmWaveStreamVtbl;
	ws->RefCount = 1;
	ws->Adapter = mp->Adapter;
	KosmAudioAdapterAddRef(ws->Adapter);
	ws->Stream = audioStream;
	ws->PortStream = PortStream;
	PortStream->lpVtbl->AddRef((KOSM_COM_THIS)PortStream);

	*Stream = (PMINIPORTWAVERTSTREAM)&ws->Iface;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_GetDeviceDescription(
	_In_ KOSM_COM_THIS This,
	_Out_ PDEVICE_DESCRIPTION DeviceDescription)
{
	UNREFERENCED_PARAMETER(This);

	if (!DeviceDescription)
		return STATUS_INVALID_PARAMETER;

	RtlZeroMemory(DeviceDescription, sizeof(*DeviceDescription));
	DeviceDescription->Version = DEVICE_DESCRIPTION_VERSION;
	DeviceDescription->Master = TRUE;
	DeviceDescription->ScatterGather = TRUE;
	DeviceDescription->Dma32BitAddresses = TRUE;
	DeviceDescription->Dma64BitAddresses = TRUE;
	DeviceDescription->InterfaceType = Internal;
	DeviceDescription->MaximumLength = 128u * 1024u;
	return STATUS_SUCCESS;
}

static IMiniportWaveRTVtbl KosmWaveMiniportVtbl = {
	KosmWaveMiniport_QueryInterface,
	KosmWaveMiniport_AddRef,
	KosmWaveMiniport_Release,
	KosmWaveMiniport_GetDescription,
	KosmWaveMiniport_DataRangeIntersection,
	KosmWaveMiniport_Init,
	KosmWaveMiniport_NewStream,
	KosmWaveMiniport_GetDeviceDescription,
};

/* ------------------------------------------------------------------------
 * Topology Filter Descriptor Tables & COM IMiniportTopology Implementation
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmTopoVolumePropertyHandler(
	_In_ PPCPROPERTY_REQUEST PropertyRequest)
{
	PKOSM_TOPO_MINIPORT mp;
	KSPROPERTY prop;

	if (!PropertyRequest || !PropertyRequest->MajorTarget)
		return STATUS_INVALID_PARAMETER;

	mp = CONTAINING_RECORD(PropertyRequest->MajorTarget, KOSM_TOPO_MINIPORT, Iface);

	if ((PropertyRequest->Verb & KSPROPERTY_TYPE_BASICSUPPORT) != 0u) {
		typedef struct _KOSM_VOL_SUPPORT {
			KSPROPERTY_DESCRIPTION   Desc;
			KSPROPERTY_MEMBERSHEADER MembersHeader;
			KSPROPERTY_STEPPING_LONG Stepping;
		} KOSM_VOL_SUPPORT;

		if (PropertyRequest->ValueSize == 0u) {
			PropertyRequest->ValueSize = sizeof(KOSM_VOL_SUPPORT);
			return STATUS_BUFFER_OVERFLOW;
		}
		if (PropertyRequest->ValueSize >= sizeof(KOSM_VOL_SUPPORT) &&
		    PropertyRequest->Value) {
			KOSM_VOL_SUPPORT *sup = (KOSM_VOL_SUPPORT *)PropertyRequest->Value;

			RtlZeroMemory(sup, sizeof(*sup));
			sup->Desc.AccessFlags = KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
						KSPROPERTY_TYPE_BASICSUPPORT;
			sup->Desc.DescriptionSize = sizeof(KOSM_VOL_SUPPORT);
			sup->Desc.PropTypeSet.Set = KosmGuidPropTypeGeneral;
			sup->Desc.PropTypeSet.Id = VT_I4;
			sup->Desc.MembersListCount = 1u;

			sup->MembersHeader.MembersFlags = KSPROPERTY_MEMBER_STEPPEDRANGES;
			sup->MembersHeader.MembersSize = sizeof(KSPROPERTY_STEPPING_LONG);
			sup->MembersHeader.MembersCount = 1u;
			sup->MembersHeader.Flags = KSPROPERTY_MEMBER_FLAG_BASICSUPPORT_UNIFORM;

			sup->Stepping.SteppingDelta = KOSM_AUDIO_DB_STEP;
			sup->Stepping.Bounds.SignedMinimum = KOSM_AUDIO_DB_MIN;
			sup->Stepping.Bounds.SignedMaximum = KOSM_AUDIO_DB_MAX;
			PropertyRequest->ValueSize = sizeof(KOSM_VOL_SUPPORT);
			return STATUS_SUCCESS;
		}
		if (PropertyRequest->ValueSize >= sizeof(ULONG) && PropertyRequest->Value) {
			*(PULONG)PropertyRequest->Value =
				KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
				KSPROPERTY_TYPE_BASICSUPPORT;
			PropertyRequest->ValueSize = sizeof(ULONG);
			return STATUS_SUCCESS;
		}
		return STATUS_BUFFER_TOO_SMALL;
	}

	RtlZeroMemory(&prop, sizeof(prop));
	prop.Set = KosmGuidPropSetAudio;
	prop.Id = KSPROPERTY_AUDIO_VOLUMELEVEL;
	prop.Flags = PropertyRequest->Verb;
	return KosmAudioMixerPropertyHandler(mp->Adapter, &prop,
					     PropertyRequest->Value,
					     &PropertyRequest->ValueSize);
}

static NTSTATUS NTAPI KosmTopoMutePropertyHandler(
	_In_ PPCPROPERTY_REQUEST PropertyRequest)
{
	PKOSM_TOPO_MINIPORT mp;
	KSPROPERTY prop;

	if (!PropertyRequest || !PropertyRequest->MajorTarget)
		return STATUS_INVALID_PARAMETER;

	mp = CONTAINING_RECORD(PropertyRequest->MajorTarget, KOSM_TOPO_MINIPORT, Iface);

	if ((PropertyRequest->Verb & KSPROPERTY_TYPE_BASICSUPPORT) != 0u) {
		if (PropertyRequest->ValueSize == 0u) {
			PropertyRequest->ValueSize = sizeof(KSPROPERTY_DESCRIPTION);
			return STATUS_BUFFER_OVERFLOW;
		}
		if (PropertyRequest->ValueSize >= sizeof(KSPROPERTY_DESCRIPTION) &&
		    PropertyRequest->Value) {
			PKSPROPERTY_DESCRIPTION desc =
				(PKSPROPERTY_DESCRIPTION)PropertyRequest->Value;

			RtlZeroMemory(desc, sizeof(*desc));
			desc->AccessFlags = KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
					    KSPROPERTY_TYPE_BASICSUPPORT;
			desc->DescriptionSize = sizeof(KSPROPERTY_DESCRIPTION);
			desc->PropTypeSet.Set = KosmGuidPropTypeGeneral;
			desc->PropTypeSet.Id = VT_BOOL;
			desc->MembersListCount = 0u;
			PropertyRequest->ValueSize = sizeof(KSPROPERTY_DESCRIPTION);
			return STATUS_SUCCESS;
		}
		if (PropertyRequest->ValueSize >= sizeof(ULONG) && PropertyRequest->Value) {
			*(PULONG)PropertyRequest->Value =
				KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
				KSPROPERTY_TYPE_BASICSUPPORT;
			PropertyRequest->ValueSize = sizeof(ULONG);
			return STATUS_SUCCESS;
		}
		return STATUS_BUFFER_TOO_SMALL;
	}

	RtlZeroMemory(&prop, sizeof(prop));
	prop.Set = KosmGuidPropSetAudio;
	prop.Id = KSPROPERTY_AUDIO_MUTE;
	prop.Flags = PropertyRequest->Verb;
	return KosmAudioMixerPropertyHandler(mp->Adapter, &prop,
					     PropertyRequest->Value,
					     &PropertyRequest->ValueSize);
}

static const PCPROPERTY_ITEM KosmTopoVolumeProps[] = {
	{
		&KosmGuidPropSetAudio,
		KSPROPERTY_AUDIO_VOLUMELEVEL,
		PCPROPERTY_ITEM_FLAG_GET | PCPROPERTY_ITEM_FLAG_SET |
			PCPROPERTY_ITEM_FLAG_BASICSUPPORT,
		KosmTopoVolumePropertyHandler
	}
};

static const PCPROPERTY_ITEM KosmTopoMuteProps[] = {
	{
		&KosmGuidPropSetAudio,
		KSPROPERTY_AUDIO_MUTE,
		PCPROPERTY_ITEM_FLAG_GET | PCPROPERTY_ITEM_FLAG_SET |
			PCPROPERTY_ITEM_FLAG_BASICSUPPORT,
		KosmTopoMutePropertyHandler
	}
};

static const PCAUTOMATION_TABLE KosmTopoVolumeAutomation = {
	sizeof(PCPROPERTY_ITEM), ARRAYSIZE(KosmTopoVolumeProps), KosmTopoVolumeProps,
	0u, 0u, NULL,
	0u, 0u, NULL,
	0u
};

static const PCAUTOMATION_TABLE KosmTopoMuteAutomation = {
	sizeof(PCPROPERTY_ITEM), ARRAYSIZE(KosmTopoMuteProps), KosmTopoMuteProps,
	0u, 0u, NULL,
	0u, 0u, NULL,
	0u
};

static const PCPIN_DESCRIPTOR KosmTopoPinsFull[] = {
	/* Pin 0: Render bridge input <- WaveRT */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 1: Speaker physical output */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidNodeSpeaker,
			NULL,
			{ 0 }
		}
	},
	/* Pin 2: Microphone physical input */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidNodeMicrophone,
			NULL,
			{ 0 }
		}
	},
	/* Pin 3: Capture bridge output -> WaveRT */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
};

static const PCNODE_DESCRIPTOR KosmTopoNodes[] = {
	{ 0u, &KosmTopoVolumeAutomation, &KosmGuidNodeVolume, NULL },
	{ 0u, &KosmTopoMuteAutomation,   &KosmGuidNodeMute,   NULL },
};

static const PCCONNECTION_DESCRIPTOR KosmTopoConnsFull[] = {
	{ PCFILTER_NODE,        KOSM_TOPO_PIN_RENDER_BRIDGE, KOSM_TOPO_NODE_VOLUME, 1u },
	{ KOSM_TOPO_NODE_VOLUME, 0u,                         KOSM_TOPO_NODE_MUTE,   1u },
	{ KOSM_TOPO_NODE_MUTE,   0u,                         PCFILTER_NODE, KOSM_TOPO_PIN_SPEAKER },
	{ PCFILTER_NODE,        KOSM_TOPO_PIN_MIC,           PCFILTER_NODE, KOSM_TOPO_PIN_CAPTURE_BRIDGE },
};

static const GUID KosmTopoCategories[] = {
	KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_TOPOLOGY),
};

static PCFILTER_DESCRIPTOR KosmTopoFilterDescRenderOnly = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	2u,
	KosmTopoPinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	ARRAYSIZE(KosmTopoNodes),
	KosmTopoNodes,
	3u,
	KosmTopoConnsFull,
	ARRAYSIZE(KosmTopoCategories),
	KosmTopoCategories
};

static PCFILTER_DESCRIPTOR KosmTopoFilterDescFull = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	ARRAYSIZE(KosmTopoPinsFull),
	KosmTopoPinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	ARRAYSIZE(KosmTopoNodes),
	KosmTopoNodes,
	ARRAYSIZE(KosmTopoConnsFull),
	KosmTopoConnsFull,
	ARRAYSIZE(KosmTopoCategories),
	KosmTopoCategories
};

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_QueryInterface(
	_In_ KOSM_COM_THIS This,
	_In_ REFIID InterfaceId,
	_COM_Outptr_ PVOID *Object)
{
	IMiniportTopology *iface = (IMiniportTopology *)This;

	if (!Object)
		return STATUS_INVALID_PARAMETER;

	if (IsEqualGUID(InterfaceId, &IID_IUnknown) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniport) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniportTopology)) {
		iface->lpVtbl->AddRef(This);
		*Object = iface;
		return STATUS_SUCCESS;
	}

	*Object = NULL;
	return STATUS_INVALID_PARAMETER;
}

static ULONG STDMETHODCALLTYPE KosmTopoMiniport_AddRef(_In_ KOSM_COM_THIS This)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);

	return (ULONG)InterlockedIncrement(&mp->RefCount);
}

static ULONG STDMETHODCALLTYPE KosmTopoMiniport_Release(_In_ KOSM_COM_THIS This)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);
	LONG count = InterlockedDecrement(&mp->RefCount);

	if (count == 0) {
		if (mp->Port) {
			mp->Port->lpVtbl->Release((KOSM_COM_THIS)mp->Port);
			mp->Port = NULL;
		}
		if (mp->Adapter) {
			KosmAudioAdapterRelease(mp->Adapter);
			mp->Adapter = NULL;
		}
		ExFreePoolWithTag(mp, KOSMBUS_POOL_TAG_AUDIO);
	}
	return (ULONG)count;
}

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_GetDescription(
	_In_ KOSM_COM_THIS This,
	_Out_ PPCFILTER_DESCRIPTOR *Description)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);

	if (!Description)
		return STATUS_INVALID_PARAMETER;

	*Description = mp->Adapter->HasCapture
			       ? &KosmTopoFilterDescFull
			       : &KosmTopoFilterDescRenderOnly;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_DataRangeIntersection(
	_In_ KOSM_COM_THIS This,
	_In_ ULONG PinId,
	_In_ PKSDATARANGE DataRange,
	_In_ PKSDATARANGE MatchingDataRange,
	_In_ ULONG OutputBufferLength,
	_Out_writes_bytes_to_opt_(OutputBufferLength, *ResultantFormatLength) PVOID ResultantFormat,
	_Out_ PULONG ResultantFormatLength)
{
	UNREFERENCED_PARAMETER(This);
	UNREFERENCED_PARAMETER(PinId);
	UNREFERENCED_PARAMETER(DataRange);
	UNREFERENCED_PARAMETER(MatchingDataRange);
	UNREFERENCED_PARAMETER(OutputBufferLength);
	UNREFERENCED_PARAMETER(ResultantFormat);
	UNREFERENCED_PARAMETER(ResultantFormatLength);

	return STATUS_NOT_IMPLEMENTED;
}

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_Init(
	_In_ KOSM_COM_THIS This,
	_In_ PUNKNOWN UnknownAdapter,
	_In_ PRESOURCELIST ResourceList,
	_In_ PPORTTOPOLOGY Port)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);

	UNREFERENCED_PARAMETER(UnknownAdapter);
	UNREFERENCED_PARAMETER(ResourceList);

	if (!Port)
		return STATUS_INVALID_PARAMETER;

	Port->lpVtbl->AddRef((KOSM_COM_THIS)Port);
	mp->Port = Port;
	return STATUS_SUCCESS;
}

static IMiniportTopologyVtbl KosmTopoMiniportVtbl = {
	KosmTopoMiniport_QueryInterface,
	KosmTopoMiniport_AddRef,
	KosmTopoMiniport_Release,
	KosmTopoMiniport_GetDescription,
	KosmTopoMiniport_DataRangeIntersection,
	KosmTopoMiniport_Init,
};

/* ------------------------------------------------------------------------
 * PortCls Adapter Lifecycle (DriverEntry / AddDevice / StartDevice)
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmAudioStartDevice(
	_In_ PDEVICE_OBJECT DeviceObject,
	_In_ PIRP Irp,
	_In_ PRESOURCELIST ResourceList)
{
	PKOSM_AUDIO_ADAPTER adapter;
	PKOSM_WAVERT_MINIPORT waveMp = NULL;
	PKOSM_TOPO_MINIPORT topoMp = NULL;
	PPORT wavePort = NULL;
	PPORT topoPort = NULL;
	ULONG64 sliceOff;
	ULONG64 sliceLen;
	uint32_t magic;
	uint32_t version;
	uint32_t pbOff;
	uint32_t pbCap;
	NTSTATUS status;

	adapter = (PKOSM_AUDIO_ADAPTER)ExAllocatePool2(
		POOL_FLAG_NON_PAGED, sizeof(*adapter), KOSMBUS_POOL_TAG_AUDIO);
	if (!adapter)
		return STATUS_INSUFFICIENT_RESOURCES;

	RtlZeroMemory(adapter, sizeof(*adapter));
	adapter->RefCount = 1;
	adapter->DeviceObject = DeviceObject;
	KeInitializeSpinLock(&adapter->Playback.Lock);
	KeInitializeSpinLock(&adapter->Capture.Lock);
	adapter->Playback.IsCapture = FALSE;
	adapter->Capture.IsCapture = TRUE;
	KeInitializeTimer(&adapter->IdleTimer);
	KeInitializeDpc(&adapter->IdleDpc, KosmAudioIdleTimerDpc, adapter);

	status = KosmAudioQueryBusInterface(DeviceObject, &adapter->BusIf);
	if (!NT_SUCCESS(status))
		goto err_release;
	adapter->BusIfAcquired = TRUE;

	status = adapter->BusIf.GetServiceDesc(adapter->BusIf.InterfaceHeader.Context,
					       KOSM_BUS_SVC_AUDIO, &adapter->SvcDesc);
	if (!NT_SUCCESS(status))
		goto err_release;

	sliceOff = (adapter->SvcDesc.shm_size >= KOSM_BUS_BAR4_AUDIO_SIZE)
			   ? adapter->SvcDesc.shm_offset : KOSM_BUS_BAR4_AUDIO_OFFSET;
	sliceLen = (adapter->SvcDesc.shm_size >= KOSM_BUS_BAR4_AUDIO_SIZE)
			   ? adapter->SvcDesc.shm_size : KOSM_BUS_BAR4_AUDIO_SIZE;

	adapter->SliceVa = (UCHAR *)adapter->BusIf.GetBar4Va(
		adapter->BusIf.InterfaceHeader.Context, sliceOff, sliceLen);
	if (!adapter->SliceVa) {
		status = STATUS_NO_SUCH_DEVICE;
		goto err_release;
	}
	adapter->SliceLen = sliceLen;
	adapter->Hdr = (struct kosm_audio_header *)adapter->SliceVa;

	magic = KosmLoadAcquire32(&adapter->Hdr->magic);
	version = KosmReadOnce32(&adapter->Hdr->version);
	if (magic != KOSM_AUDIO_MAGIC || version != KOSM_AUDIO_VERSION) {
		status = STATUS_DEVICE_DATA_ERROR;
		goto err_release;
	}

	adapter->Capabilities = KosmReadOnce32(&adapter->Hdr->capabilities);
	adapter->HasCapture = ((adapter->Capabilities & KOSM_AUDIO_CAP_CAPTURE) != 0u)
				      ? TRUE : FALSE;

	pbOff = KosmReadOnce32(&adapter->Hdr->playback_ring_off);
	pbCap = KosmReadOnce32(&adapter->Hdr->playback_ring_cap);
	status = KosmAudioBindRing(adapter->SliceVa, sliceLen, pbOff, pbCap,
				   &adapter->PbRing, &adapter->PbData,
				   &adapter->PbCap, &adapter->PbMask);
	if (!NT_SUCCESS(status))
		goto err_release;

	if (adapter->HasCapture) {
		uint32_t capOff = KosmReadOnce32(&adapter->Hdr->capture_ring_off);
		uint32_t capCap = KosmReadOnce32(&adapter->Hdr->capture_ring_cap);

		if (!NT_SUCCESS(KosmAudioBindRing(adapter->SliceVa, sliceLen,
						  capOff, capCap,
						  &adapter->CapRing, &adapter->CapData,
						  &adapter->CapCap, &adapter->CapMask))) {
			adapter->HasCapture = FALSE;
		}
	}

	adapter->PbMsix = (adapter->SvcDesc.msix_count >= 1u)
				  ? (ULONG)adapter->SvcDesc.msix_base
				  : KOSM_BUS_MSIX_AUDIO_PLAYBACK;
	status = adapter->BusIf.RegisterMsixHandler(
		adapter->BusIf.InterfaceHeader.Context,
		adapter->PbMsix, NULL, KosmAudioPbMsixDpc, adapter);
	if (!NT_SUCCESS(status))
		goto err_release;
	adapter->PbMsixRegistered = TRUE;

	if (adapter->HasCapture) {
		adapter->CapMsix = (adapter->SvcDesc.msix_count >= 2u)
					   ? ((ULONG)adapter->SvcDesc.msix_base + 1u)
					   : KOSM_BUS_MSIX_AUDIO_CAPTURE;
		status = adapter->BusIf.RegisterMsixHandler(
			adapter->BusIf.InterfaceHeader.Context,
			adapter->CapMsix, NULL, KosmAudioCapMsixDpc, adapter);
		if (!NT_SUCCESS(status))
			goto err_release;
		adapter->CapMsixRegistered = TRUE;
	}

	status = adapter->BusIf.RegisterEpochCallback(
		adapter->BusIf.InterfaceHeader.Context,
		KOSM_BUS_SVC_AUDIO, KosmAudioOnEpoch, adapter);
	if (!NT_SUCCESS(status))
		goto err_release;
	adapter->EpochRegistered = TRUE;

	/* Create WaveRT port + miniport COM pair */
	waveMp = (PKOSM_WAVERT_MINIPORT)ExAllocatePool2(
		POOL_FLAG_NON_PAGED, sizeof(*waveMp), KOSMBUS_POOL_TAG_AUDIO);
	if (!waveMp) {
		status = STATUS_INSUFFICIENT_RESOURCES;
		goto err_release;
	}
	RtlZeroMemory(waveMp, sizeof(*waveMp));
	waveMp->Iface.lpVtbl = &KosmWaveMiniportVtbl;
	waveMp->RefCount = 1;
	waveMp->Adapter = adapter;
	KosmAudioAdapterAddRef(adapter);

	status = PcNewPort(&wavePort, &CLSID_PortWaveRT);
	if (!NT_SUCCESS(status))
		goto err_release;

	status = wavePort->lpVtbl->Init(
		(KOSM_COM_THIS)wavePort, DeviceObject, Irp, (PUNKNOWN)&waveMp->Iface,
		NULL, ResourceList);
	if (!NT_SUCCESS(status))
		goto err_release;

	/* Create Topology port + miniport COM pair */
	topoMp = (PKOSM_TOPO_MINIPORT)ExAllocatePool2(
		POOL_FLAG_NON_PAGED, sizeof(*topoMp), KOSMBUS_POOL_TAG_AUDIO);
	if (!topoMp) {
		status = STATUS_INSUFFICIENT_RESOURCES;
		goto err_release;
	}
	RtlZeroMemory(topoMp, sizeof(*topoMp));
	topoMp->Iface.lpVtbl = &KosmTopoMiniportVtbl;
	topoMp->RefCount = 1;
	topoMp->Adapter = adapter;
	KosmAudioAdapterAddRef(adapter);

	status = PcNewPort(&topoPort, &CLSID_PortTopology);
	if (!NT_SUCCESS(status))
		goto err_release;

	status = topoPort->lpVtbl->Init(
		(KOSM_COM_THIS)topoPort, DeviceObject, Irp, (PUNKNOWN)&topoMp->Iface,
		NULL, ResourceList);
	if (!NT_SUCCESS(status))
		goto err_release;

	/* Register WaveRT & Topology subdevices and physical bridge connections */
	status = PcRegisterSubdevice(DeviceObject, L"KosmWaveRT", (PUNKNOWN)wavePort);
	if (!NT_SUCCESS(status))
		goto err_release;

	status = PcRegisterSubdevice(DeviceObject, L"KosmTopology", (PUNKNOWN)topoPort);
	if (!NT_SUCCESS(status))
		goto err_release;

	status = PcRegisterPhysicalConnection(
		DeviceObject,
		(PUNKNOWN)wavePort, KOSM_WAVE_PIN_RENDER_BRIDGE,
		(PUNKNOWN)topoPort, KOSM_TOPO_PIN_RENDER_BRIDGE);
	if (!NT_SUCCESS(status))
		goto err_release;

	if (adapter->HasCapture) {
		status = PcRegisterPhysicalConnection(
			DeviceObject,
			(PUNKNOWN)topoPort, KOSM_TOPO_PIN_CAPTURE_BRIDGE,
			(PUNKNOWN)wavePort, KOSM_WAVE_PIN_CAPTURE_BRIDGE);
		if (!NT_SUCCESS(status))
			goto err_release;
	}

	DbgPrint("kosmaudio: ready (%u Hz %uch, pb_ring=%uK, capture=%s, msix=%u, idle_stop=%ums)\n",
		 (unsigned int)KosmReadOnce32(&adapter->Hdr->playback_rate),
		 (unsigned int)adapter->Hdr->playback_channels,
		 (unsigned int)(adapter->PbCap >> 10),
		 adapter->HasCapture ? "on" : "off",
		 (unsigned int)adapter->PbMsix,
		 (unsigned int)KOSM_AUDIO_IDLE_STOP_MS);

	/* Drop local refs; PortCls holds live refs until IRP_MN_REMOVE_DEVICE */
	topoPort->lpVtbl->Release((KOSM_COM_THIS)topoPort);
	wavePort->lpVtbl->Release((KOSM_COM_THIS)wavePort);
	topoMp->Iface.lpVtbl->Release((KOSM_COM_THIS)&topoMp->Iface);
	waveMp->Iface.lpVtbl->Release((KOSM_COM_THIS)&waveMp->Iface);
	KosmAudioAdapterRelease(adapter);
	return STATUS_SUCCESS;

err_release:
	if (topoPort)
		topoPort->lpVtbl->Release((KOSM_COM_THIS)topoPort);
	if (wavePort)
		wavePort->lpVtbl->Release((KOSM_COM_THIS)wavePort);
	if (topoMp)
		topoMp->Iface.lpVtbl->Release((KOSM_COM_THIS)&topoMp->Iface);
	if (waveMp)
		waveMp->Iface.lpVtbl->Release((KOSM_COM_THIS)&waveMp->Iface);
	KosmAudioAdapterRelease(adapter);
	return status;
}

static NTSTATUS NTAPI KosmAudioAddDevice(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PDEVICE_OBJECT PhysicalDeviceObject)
{
	return PcAddAdapterDevice(DriverObject,
				  PhysicalDeviceObject,
				  KosmAudioStartDevice,
				  2u, /* WaveRT + Topology subdevices */
				  0u);
}

NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath)
{
	return PcInitializeAdapterDriver(DriverObject,
					 RegistryPath,
					 KosmAudioAddDevice);
}
