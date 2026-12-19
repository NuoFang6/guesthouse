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
 * On-demand stream lifecycle matches mac/kosm-bus-host/src/audio.rs:
 *   - Playback and capture remain inactive at boot (0 idle wakeups/s).
 *   - A 500 ms silence/idle auto-stop timer clears playback_active and notifies
 *     the host doorbell so CoreAudio's AudioUnit stops cleanly during silence,
 *     resuming on-demand when active PCM frames arrive.
 */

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

typedef struct _KOSM_AUDIO_STREAM {
	KSPIN_LOCK Lock;
	BOOLEAN    IsCapture;
	KSSTATE    State;
	BOOLEAN    HostActive;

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
	PDEVICE_OBJECT             DeviceObject;
	PDEVICE_OBJECT             Pdo;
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
	KTIMER IdleTimer;
	KDPC   IdleDpc;
	BOOLEAN IdleTimerArmed;

	KOSM_AUDIO_STREAM Playback;
	KOSM_AUDIO_STREAM Capture;
} KOSM_AUDIO_ADAPTER, *PKOSM_AUDIO_ADAPTER;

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
	_In_ PVOID ResourceList);

/* ------------------------------------------------------------------------
 * Query Parent Bus Interface via IRP_MN_QUERY_INTERFACE (PortCls WDM)
 * ------------------------------------------------------------------------ */

static NTSTATUS KosmAudioQueryBusInterface(PDEVICE_OBJECT TargetPdo,
					   PKOSMBUS_INTERFACE_STANDARD OutIf)
{
	PDEVICE_OBJECT topDev = IoGetAttachedDeviceReference(TargetPdo);
	KEVENT event;
	IO_STATUS_BLOCK ioStatus;
	PIRP irp;
	PIO_STACK_LOCATION irpSp;
	NTSTATUS status;

	if (!topDev)
		return STATUS_NO_SUCH_DEVICE;

	KeInitializeEvent(&event, NotificationEvent, FALSE);
	RtlZeroMemory(&ioStatus, sizeof(ioStatus));
	RtlZeroMemory(OutIf, sizeof(*OutIf));

	irp = IoBuildSynchronousFsdRequest(IRP_MJ_PNP, topDev, NULL, 0u,
					   NULL, &event, &ioStatus);
	if (!irp) {
		ObDereferenceObject(topDev);
		return STATUS_INSUFFICIENT_RESOURCES;
	}

	irp->IoStatus.u.Status = STATUS_NOT_SUPPORTED;
	irpSp = IoGetNextIrpStackLocation(irp);
	irpSp->MajorFunction = IRP_MJ_PNP;
	irpSp->MinorFunction = IRP_MN_QUERY_INTERFACE;
	irpSp->Parameters.QueryInterface.InterfaceType = &GUID_KOSMBUS_INTERFACE_STANDARD;
	irpSp->Parameters.QueryInterface.Size = sizeof(*OutIf);
	irpSp->Parameters.QueryInterface.Version = KOSMBUS_INTERFACE_VERSION;
	irpSp->Parameters.QueryInterface.Interface = (PINTERFACE)OutIf;
	irpSp->Parameters.QueryInterface.InterfaceSpecificData = NULL;

	status = IoCallDriver(topDev, irp);
	if (status == STATUS_PENDING) {
		(void)KeWaitForSingleObject(&event, Executive, KernelMode, FALSE, NULL);
		status = ioStatus.u.Status;
	}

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
 * WaveRT Stream Allocation, State Transitions, and Position Reporting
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

	highest.QuadPart = 0xFFFFFFFFFFFFFFFFLL;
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
	*OutMdl = mdl;
	return STATUS_SUCCESS;
}

VOID KosmAudioFreeWaveRtBuffer(_In_ PKOSM_AUDIO_STREAM Stream)
{
	if (!Stream)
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
		Adapter->BusIf.InterfaceHeader.InterfaceDereference(
			Adapter->BusIf.InterfaceHeader.Context);
		Adapter->BusIfAcquired = FALSE;
	}

	KosmAudioFreeWaveRtBuffer(&Adapter->Playback);
	KosmAudioFreeWaveRtBuffer(&Adapter->Capture);
	ExFreePoolWithTag(Adapter, KOSMBUS_POOL_TAG_AUDIO);
}

/* ------------------------------------------------------------------------
 * PortCls Adapter Lifecycle (DriverEntry / AddDevice / StartDevice)
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmAudioStartDevice(
	_In_ PDEVICE_OBJECT DeviceObject,
	_In_ PIRP Irp,
	_In_ PVOID ResourceList)
{
	PKOSM_AUDIO_ADAPTER adapter;
	ULONG64 sliceOff;
	ULONG64 sliceLen;
	uint32_t magic;
	uint32_t version;
	uint32_t pbOff;
	uint32_t pbCap;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Irp);
	UNREFERENCED_PARAMETER(ResourceList);

	adapter = (PKOSM_AUDIO_ADAPTER)ExAllocatePool2(
		POOL_FLAG_NON_PAGED, sizeof(*adapter), KOSMBUS_POOL_TAG_AUDIO);
	if (!adapter)
		return STATUS_INSUFFICIENT_RESOURCES;

	RtlZeroMemory(adapter, sizeof(*adapter));
	adapter->DeviceObject = DeviceObject;
	adapter->Pdo = DeviceObject;
	KeInitializeSpinLock(&adapter->Playback.Lock);
	KeInitializeSpinLock(&adapter->Capture.Lock);
	adapter->Playback.IsCapture = FALSE;
	adapter->Capture.IsCapture = TRUE;
	KeInitializeTimer(&adapter->IdleTimer);
	KeInitializeDpc(&adapter->IdleDpc, KosmAudioIdleTimerDpc, adapter);

	status = KosmAudioQueryBusInterface(DeviceObject, &adapter->BusIf);
	if (!NT_SUCCESS(status))
		goto err_free;
	adapter->BusIfAcquired = TRUE;

	status = adapter->BusIf.GetServiceDesc(adapter->BusIf.InterfaceHeader.Context,
					       KOSM_BUS_SVC_AUDIO, &adapter->SvcDesc);
	if (!NT_SUCCESS(status))
		goto err_deref;

	sliceOff = (adapter->SvcDesc.shm_size >= KOSM_BUS_BAR4_AUDIO_SIZE)
			   ? adapter->SvcDesc.shm_offset : KOSM_BUS_BAR4_AUDIO_OFFSET;
	sliceLen = (adapter->SvcDesc.shm_size >= KOSM_BUS_BAR4_AUDIO_SIZE)
			   ? adapter->SvcDesc.shm_size : KOSM_BUS_BAR4_AUDIO_SIZE;

	adapter->SliceVa = (UCHAR *)adapter->BusIf.GetBar4Va(
		adapter->BusIf.InterfaceHeader.Context, sliceOff, sliceLen);
	if (!adapter->SliceVa) {
		status = STATUS_NO_SUCH_DEVICE;
		goto err_deref;
	}
	adapter->SliceLen = sliceLen;
	adapter->Hdr = (struct kosm_audio_header *)adapter->SliceVa;

	magic = KosmLoadAcquire32(&adapter->Hdr->magic);
	version = KosmReadOnce32(&adapter->Hdr->version);
	if (magic != KOSM_AUDIO_MAGIC || version != KOSM_AUDIO_VERSION) {
		status = STATUS_DEVICE_DATA_ERROR;
		goto err_deref;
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
		goto err_deref;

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
		goto err_deref;
	adapter->PbMsixRegistered = TRUE;

	if (adapter->HasCapture) {
		adapter->CapMsix = (adapter->SvcDesc.msix_count >= 2u)
					   ? ((ULONG)adapter->SvcDesc.msix_base + 1u)
					   : KOSM_BUS_MSIX_AUDIO_CAPTURE;
		status = adapter->BusIf.RegisterMsixHandler(
			adapter->BusIf.InterfaceHeader.Context,
			adapter->CapMsix, NULL, KosmAudioCapMsixDpc, adapter);
		if (!NT_SUCCESS(status))
			goto err_pb_msix;
		adapter->CapMsixRegistered = TRUE;
	}

	status = adapter->BusIf.RegisterEpochCallback(
		adapter->BusIf.InterfaceHeader.Context,
		KOSM_BUS_SVC_AUDIO, KosmAudioOnEpoch, adapter);
	if (!NT_SUCCESS(status))
		goto err_cap_msix;
	adapter->EpochRegistered = TRUE;

	/* Register WaveRT & Topology subdevices with PortCls */
	status = PcRegisterSubdevice(DeviceObject, L"KosmWaveRT", adapter);
	if (!NT_SUCCESS(status))
		goto err_epoch;

	status = PcRegisterSubdevice(DeviceObject, L"KosmTopology", adapter);
	if (!NT_SUCCESS(status))
		goto err_epoch;

	status = PcRegisterPhysicalConnection(DeviceObject, adapter, 0u, adapter, 0u);
	if (!NT_SUCCESS(status))
		goto err_epoch;

	DbgPrint("kosmaudio: ready (%u Hz %uch, pb_ring=%uK, capture=%s, msix=%u, idle_stop=%ums)\n",
		 (unsigned int)KosmReadOnce32(&adapter->Hdr->playback_rate),
		 (unsigned int)adapter->Hdr->playback_channels,
		 (unsigned int)(adapter->PbCap >> 10),
		 adapter->HasCapture ? "on" : "off",
		 (unsigned int)adapter->PbMsix,
		 (unsigned int)KOSM_AUDIO_IDLE_STOP_MS);
	return STATUS_SUCCESS;

err_epoch:
	if (adapter->EpochRegistered) {
		adapter->BusIf.UnregisterEpochCallback(
			adapter->BusIf.InterfaceHeader.Context,
			KOSM_BUS_SVC_AUDIO);
	}
err_cap_msix:
	if (adapter->CapMsixRegistered) {
		adapter->BusIf.UnregisterMsixHandler(
			adapter->BusIf.InterfaceHeader.Context,
			adapter->CapMsix);
	}
err_pb_msix:
	if (adapter->PbMsixRegistered) {
		adapter->BusIf.UnregisterMsixHandler(
			adapter->BusIf.InterfaceHeader.Context,
			adapter->PbMsix);
	}
err_deref:
	if (adapter->BusIfAcquired) {
		adapter->BusIf.InterfaceHeader.InterfaceDereference(
			adapter->BusIf.InterfaceHeader.Context);
	}
err_free:
	ExFreePoolWithTag(adapter, KOSMBUS_POOL_TAG_AUDIO);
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
