/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * BAR 4 ring binding, atomic mixer synchronization, and PCM streaming helpers
 * for kosmaudio.sys (included by kosm_audio_wave.c).
 */

#pragma once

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
	ULONG i = 0u;

	while (i + sizeof(uint64_t) <= Bytes) {
		uint64_t word = 0ULL;

		RtlCopyMemory(&word, Buf + i, sizeof(word));
		if (word != 0ULL)
			return FALSE;
		i += (ULONG)sizeof(uint64_t);
	}
	for (; i < Bytes; i++) {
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

	copyBytes = budgetFrames * pb->FrameBytes;
	if (pb->BufferBytes >= pb->FrameBytes * 2u && copyBytes > pb->BufferBytes / 2u)
		copyBytes = (pb->BufferBytes / 2u) - ((pb->BufferBytes / 2u) % pb->FrameBytes);
	if (copyBytes == 0u)
		return;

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
	cap->PushedTotalFrames += (uint64_t)(copyBytes / cap->FrameBytes);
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
