/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Overlapped BAR 4 byte-stream ring I/O, MSI-X DPCs, and KMDF file/queue
 * callbacks for kosmstream.sys (included by kosm_stream_win.c).
 */

#pragma once

/* ------------------------------------------------------------------------
 * Non-Blocking Ring Read / Write Execution & Pending Request Drainage
 * ------------------------------------------------------------------------ */

static BOOLEAN KosmStreamProcessReadRequest(PKOSM_STREAM_CHANNEL Ch,
					    WDFREQUEST Request,
					    SIZE_T Length,
					    BOOLEAN AllowPark)
{
	PVOID outBuf = NULL;
	SIZE_T outLen = 0;
	NTSTATUS status;
	ULONG_PTR info = 0;
	BOOLEAN completeNow = FALSE;
	BOOLEAN parkNow = FALSE;

	if (Length == 0) {
		WdfRequestCompleteWithInformation(Request, STATUS_SUCCESS, 0);
		return TRUE;
	}

	status = WdfRequestRetrieveOutputBuffer(Request, 1, &outBuf, &outLen);
	if (!NT_SUCCESS(status)) {
		WdfRequestComplete(Request, status);
		return TRUE;
	}
	if (outLen > Length)
		outLen = Length;

	WdfSpinLockAcquire(Ch->IoLock);

	if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) != 0 ||
	    !Ch->RxHdr || !Ch->TxHdr) {
		status = STATUS_DEVICE_REMOVED;
		completeNow = TRUE;
	} else {
		struct kosm_ring_hdr *rxHdr = Ch->RxHdr;
		uint64_t head = KosmLoadAcquire64(&rxHdr->head);
		uint64_t tail = KosmReadOnce64(&rxHdr->tail);
		uint64_t avail = KosmRingAvailable(head, tail);

		if (avail > (uint64_t)Ch->RxSize) {
			KosmStoreRelease64(&rxHdr->tail, head);
			status = STATUS_IO_DEVICE_ERROR;
			completeNow = TRUE;
		} else if (avail > 0ULL) {
			SIZE_T toRead = outLen;

			if ((uint64_t)toRead > avail)
				toRead = (SIZE_T)avail;
			if (toRead > KOSM_STREAM_MAX_CHUNK)
				toRead = KOSM_STREAM_MAX_CHUNK;

			KosmRingByteRead(Ch->RxData, Ch->RxSize, Ch->RxMask,
					 &tail, (UCHAR *)outBuf, toRead);
			KosmWriteOnce32(&rxHdr->cons_sleeping, 0u);
			KosmStoreRelease64(&rxHdr->tail, tail);
			KosmMb();

			if (KosmReadOnce32(&rxHdr->prod_sleeping) != 0u)
				KosmStreamRingDoorbell(Ch, Ch->Spec->RxDbQueue);

			status = STATUS_SUCCESS;
			info = (ULONG_PTR)toRead;
			completeNow = TRUE;
		} else if (!KosmStreamHostConnected(Ch)) {
			KosmMb();
			if (KosmLoadAcquire64(&rxHdr->head) == tail) {
				status = STATUS_SUCCESS;
				info = 0; /* Clean EOF on host disconnect */
				completeNow = TRUE;
			}
		} else if (AllowPark) {
			KosmWriteOnce32(&rxHdr->cons_sleeping, 1u);
			KosmStoreRelease32(&rxHdr->irq_state, KOSM_IRQ_ARMED);
			KosmMb();

			if (KosmLoadAcquire64(&rxHdr->head) != tail ||
			    !KosmStreamHostConnected(Ch)) {
				KosmWriteOnce32(&rxHdr->cons_sleeping, 0u);
			} else {
				status = WdfRequestForwardToIoQueue(Request,
								    Ch->PendingReadQueue);
				if (NT_SUCCESS(status)) {
					parkNow = TRUE;
				} else {
					KosmWriteOnce32(&rxHdr->cons_sleeping, 0u);
					completeNow = TRUE;
				}
			}
		}
	}

	WdfSpinLockRelease(Ch->IoLock);

	if (completeNow) {
		WdfRequestCompleteWithInformation(Request, status, info);
		return TRUE;
	}
	return parkNow;
}

static BOOLEAN KosmStreamProcessWriteRequest(PKOSM_STREAM_CHANNEL Ch,
					     WDFREQUEST Request,
					     SIZE_T Length,
					     BOOLEAN AllowPark)
{
	PVOID inBuf = NULL;
	SIZE_T inLen = 0;
	NTSTATUS status;
	ULONG_PTR info = 0;
	BOOLEAN completeNow = FALSE;
	BOOLEAN parkNow = FALSE;

	if (Length == 0) {
		WdfRequestCompleteWithInformation(Request, STATUS_SUCCESS, 0);
		return TRUE;
	}

	status = WdfRequestRetrieveInputBuffer(Request, 1, &inBuf, &inLen);
	if (!NT_SUCCESS(status)) {
		WdfRequestComplete(Request, status);
		return TRUE;
	}
	if (inLen > Length)
		inLen = Length;

	WdfSpinLockAcquire(Ch->IoLock);

	if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) != 0 ||
	    !Ch->TxHdr || !Ch->RxHdr) {
		status = STATUS_DEVICE_REMOVED;
		completeNow = TRUE;
	} else if (!KosmStreamHostConnected(Ch)) {
		/* STATUS_PIPE_BROKEN (109) is swallowed as success by .NET async FileStream;
		 * STATUS_PIPE_DISCONNECTED (233) surfaces as IOException for all Win32/.NET callers. */
		status = STATUS_PIPE_DISCONNECTED;
		completeNow = TRUE;
	} else {
		struct kosm_ring_hdr *txHdr = Ch->TxHdr;
		uint64_t head = KosmReadOnce64(&txHdr->head);
		uint64_t tail = KosmLoadAcquire64(&txHdr->tail);
		uint64_t used = head - tail;

		if (used > (uint64_t)Ch->TxSize) {
			status = STATUS_IO_DEVICE_ERROR;
			completeNow = TRUE;
		} else {
			uint64_t freeBytes = (uint64_t)Ch->TxSize - used;

			if (freeBytes > 0ULL) {
				SIZE_T chunk = inLen;

				if ((uint64_t)chunk > freeBytes)
					chunk = (SIZE_T)freeBytes;
				if (chunk > KOSM_STREAM_MAX_CHUNK)
					chunk = KOSM_STREAM_MAX_CHUNK;

				KosmRingByteWrite(Ch->TxData, Ch->TxSize, Ch->TxMask,
						  &head, (const UCHAR *)inBuf, chunk);

				if (KosmReadOnce32(&txHdr->prod_sleeping) != 0u)
					KosmWriteOnce32(&txHdr->prod_sleeping, 0u);

				KosmStoreRelease64(&txHdr->head, head);
				KosmMb();

				if (KosmReadOnce32(&txHdr->cons_sleeping) != 0u) {
					KosmStreamRingDoorbell(Ch, Ch->Spec->TxDbQueue);
					KosmWriteOnce64(&txHdr->prod_kicks,
							KosmReadOnce64(&txHdr->prod_kicks) + 1ULL);
				}

				status = STATUS_SUCCESS;
				info = (ULONG_PTR)chunk;
				completeNow = TRUE;
			} else if (AllowPark) {
				KosmWriteOnce64(&txHdr->prod_full,
						KosmReadOnce64(&txHdr->prod_full) + 1ULL);
				KosmWriteOnce32(&txHdr->prod_sleeping, 1u);
				KosmStoreRelease32(&txHdr->irq_state, KOSM_IRQ_ARMED);
				KosmMb();

				if ((head - KosmLoadAcquire64(&txHdr->tail)) < (uint64_t)Ch->TxSize ||
				    !KosmStreamHostConnected(Ch)) {
					KosmWriteOnce32(&txHdr->prod_sleeping, 0u);
				} else {
					if (KosmReadOnce32(&txHdr->cons_sleeping) != 0u)
						KosmStreamRingDoorbell(Ch, Ch->Spec->TxDbQueue);

					status = WdfRequestForwardToIoQueue(
						Request, Ch->PendingWriteQueue);
					if (NT_SUCCESS(status)) {
						parkNow = TRUE;
					} else {
						KosmWriteOnce32(&txHdr->prod_sleeping, 0u);
						completeNow = TRUE;
					}
				}
			}
		}
	}

	WdfSpinLockRelease(Ch->IoLock);

	if (completeNow) {
		WdfRequestCompleteWithInformation(Request, status, info);
		return TRUE;
	}
	return parkNow;
}

/*
 * A request is parked under IoLock, after a last look at the ring. Taken
 * without the lock, the queue can still be empty between the two, and the
 * interrupt for the host's last bytes would wake nobody.
 */
static NTSTATUS KosmStreamTakeParked(PKOSM_STREAM_CHANNEL Ch, WDFQUEUE Queue, WDFREQUEST *Request)
{
	NTSTATUS status;

	WdfSpinLockAcquire(Ch->IoLock);
	status = WdfIoQueueRetrieveNextRequest(Queue, Request);
	WdfSpinLockRelease(Ch->IoLock);
	return status;
}

static VOID KosmStreamDrainPendingQueues(PKOSM_STREAM_CHANNEL Ch)
{
	WDFREQUEST req;
	NTSTATUS status;

	/* An epoch can come while the channel's device is made. This queue is the last part of it. */
	if (!Ch->PendingWriteQueue)
		return;

	/* Drain parked overlapped read requests while RX ring has bytes or host closed */
	for (;;) {
		PVOID buf = NULL;
		SIZE_T len = 0;

		if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) == 0 &&
		    Ch->RxHdr && Ch->TxHdr &&
		    KosmLoadAcquire64(&Ch->RxHdr->head) == KosmReadOnce64(&Ch->RxHdr->tail) &&
		    KosmStreamHostConnected(Ch)) {
			break;
		}

		status = KosmStreamTakeParked(Ch, Ch->PendingReadQueue, &req);
		if (!NT_SUCCESS(status))
			break;

		status = WdfRequestRetrieveOutputBuffer(req, 1, &buf, &len);
		if (!NT_SUCCESS(status)) {
			WdfRequestComplete(req, status);
			continue;
		}

		if (!KosmStreamProcessReadRequest(Ch, req, len, TRUE)) {
			if (!KosmStreamProcessReadRequest(Ch, req, len, TRUE)) {
				WdfRequestCompleteWithInformation(req, STATUS_DEVICE_BUSY, 0);
				break;
			}
		}
	}

	/* Drain parked overlapped write requests while TX ring has space or host closed */
	for (;;) {
		PVOID buf = NULL;
		SIZE_T len = 0;

		if (InterlockedCompareExchange(&Ch->Disconnected, 0, 0) == 0 &&
		    Ch->TxHdr && Ch->RxHdr &&
		    (KosmReadOnce64(&Ch->TxHdr->head) - KosmLoadAcquire64(&Ch->TxHdr->tail)) >=
			    (uint64_t)Ch->TxSize &&
		    KosmStreamHostConnected(Ch)) {
			break;
		}

		status = KosmStreamTakeParked(Ch, Ch->PendingWriteQueue, &req);
		if (!NT_SUCCESS(status))
			break;

		status = WdfRequestRetrieveInputBuffer(req, 1, &buf, &len);
		if (!NT_SUCCESS(status)) {
			WdfRequestComplete(req, status);
			continue;
		}

		if (!KosmStreamProcessWriteRequest(Ch, req, len, TRUE)) {
			if (!KosmStreamProcessWriteRequest(Ch, req, len, TRUE)) {
				WdfRequestCompleteWithInformation(req, STATUS_DEVICE_BUSY, 0);
				break;
			}
		}
	}
}

/* ------------------------------------------------------------------------
 * MSI-X Vector 10..14 DPC & Host Epoch Callbacks
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmStreamMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_STREAM_CHANNEL ch = (PKOSM_STREAM_CHANNEL)Context;

	UNREFERENCED_PARAMETER(Vector);

	if (ch->RxHdr)
		KosmStoreRelease32(&ch->RxHdr->irq_state, KOSM_IRQ_ARMED);
	if (ch->TxHdr)
		KosmStoreRelease32(&ch->TxHdr->irq_state, KOSM_IRQ_ARMED);
	KosmMb();

	KosmStreamDrainPendingQueues(ch);
}

static VOID NTAPI KosmStreamOnEpoch(_In_ PVOID Context, _In_ ULONG NewEpoch)
{
	PKOSM_STREAM_DEVICE_CONTEXT devCtx = (PKOSM_STREAM_DEVICE_CONTEXT)Context;
	ULONG i;

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		PKOSM_STREAM_CHANNEL ch = &devCtx->Channels[i];

		InterlockedExchange(&ch->Epoch, (LONG)NewEpoch);
		KosmStreamDrainPendingQueues(ch);
	}
}

/* ------------------------------------------------------------------------
 * KMDF File & Overlapped I/O Queue Callbacks
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmStreamEvtFileCreate(
	_In_ WDFDEVICE Device,
	_In_ WDFREQUEST Request,
	_In_ WDFFILEOBJECT FileObject)
{
	PKOSM_STREAM_CTRL_CONTEXT ctrlCtx = KosmStreamGetCtrlContext(Device);
	PKOSM_STREAM_CHANNEL ch = ctrlCtx->Channel;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(FileObject);

	if (InterlockedCompareExchange(&ch->Opened, 1, 0) != 0) {
		WdfRequestComplete(Request, STATUS_DEVICE_BUSY);
		return;
	}

	WdfSpinLockAcquire(ch->IoLock);
	if (InterlockedCompareExchange(&ch->Disconnected, 0, 0) != 0 ||
	    !ch->TxHdr || !ch->RxHdr) {
		status = STATUS_NO_SUCH_DEVICE;
	} else {
		status = KosmStreamCheckRings(ch);
		if (NT_SUCCESS(status)) {
			KosmStreamSetGuestConnected(ch, 1u);
			KosmWriteOnce32(&ch->TxHdr->prod_sleeping, 0u);
			KosmWriteOnce32(&ch->RxHdr->cons_sleeping, 0u);
			KosmStoreRelease32(&ch->RxHdr->irq_state, KOSM_IRQ_ARMED);
			KosmStoreRelease32(&ch->TxHdr->irq_state, KOSM_IRQ_ARMED);
			KosmMb();
			KosmStreamRingDoorbell(ch, ch->Spec->TxDbQueue);
		}
	}
	WdfSpinLockRelease(ch->IoLock);

	if (!NT_SUCCESS(status))
		InterlockedExchange(&ch->Opened, 0);

	WdfRequestComplete(Request, status);
}

static VOID NTAPI KosmStreamEvtFileClose(_In_ WDFFILEOBJECT FileObject)
{
	WDFDEVICE device = WdfFileObjectGetDevice(FileObject);
	PKOSM_STREAM_CTRL_CONTEXT ctrlCtx = KosmStreamGetCtrlContext(device);
	PKOSM_STREAM_CHANNEL ch = ctrlCtx->Channel;

	WdfSpinLockAcquire(ch->IoLock);
	if (InterlockedCompareExchange(&ch->Disconnected, 0, 0) == 0 &&
	    ch->TxHdr && ch->RxHdr) {
		KosmWriteOnce32(&ch->TxHdr->prod_sleeping, 0u);
		KosmWriteOnce32(&ch->RxHdr->cons_sleeping, 0u);
		KosmStreamSetGuestConnected(ch, 0u);
		KosmMb();
		KosmStreamRingDoorbell(ch, ch->Spec->TxDbQueue);
	}
	WdfSpinLockRelease(ch->IoLock);

	InterlockedExchange(&ch->Opened, 0);
}

static VOID NTAPI KosmStreamEvtIoRead(
	_In_ WDFQUEUE Queue,
	_In_ WDFREQUEST Request,
	_In_ SIZE_T Length)
{
	WDFDEVICE device = WdfIoQueueGetDevice(Queue);
	PKOSM_STREAM_CHANNEL ch = KosmStreamGetCtrlContext(device)->Channel;
	ULONG attempt;

	for (attempt = 0; attempt < 2u; attempt++) {
		if (KosmStreamProcessReadRequest(ch, Request, Length, TRUE))
			return;
	}
	WdfRequestCompleteWithInformation(Request, STATUS_DEVICE_BUSY, 0);
}

static VOID NTAPI KosmStreamEvtIoWrite(
	_In_ WDFQUEUE Queue,
	_In_ WDFREQUEST Request,
	_In_ SIZE_T Length)
{
	WDFDEVICE device = WdfIoQueueGetDevice(Queue);
	PKOSM_STREAM_CHANNEL ch = KosmStreamGetCtrlContext(device)->Channel;
	ULONG attempt;

	for (attempt = 0; attempt < 2u; attempt++) {
		if (KosmStreamProcessWriteRequest(ch, Request, Length, TRUE))
			return;
	}
	WdfRequestCompleteWithInformation(Request, STATUS_DEVICE_BUSY, 0);
}

static VOID NTAPI KosmStreamEvtIoDeviceControl(
	_In_ WDFQUEUE Queue,
	_In_ WDFREQUEST Request,
	_In_ SIZE_T OutputBufferLength,
	_In_ SIZE_T InputBufferLength,
	_In_ ULONG IoControlCode)
{
	WDFDEVICE device = WdfIoQueueGetDevice(Queue);
	PKOSM_STREAM_CHANNEL ch = KosmStreamGetCtrlContext(device)->Channel;
	PKOSM_STREAM_CHANNEL_INFO infoOut = NULL;
	SIZE_T outLen = 0;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(InputBufferLength);

	if (IoControlCode != IOCTL_KOSM_STREAM_GET_INFO) {
		WdfRequestComplete(Request, STATUS_INVALID_DEVICE_REQUEST);
		return;
	}
	if (OutputBufferLength < sizeof(KOSM_STREAM_CHANNEL_INFO)) {
		WdfRequestComplete(Request, STATUS_BUFFER_TOO_SMALL);
		return;
	}

	status = WdfRequestRetrieveOutputBuffer(Request,
						sizeof(KOSM_STREAM_CHANNEL_INFO),
						(PVOID *)&infoOut, &outLen);
	if (!NT_SUCCESS(status)) {
		WdfRequestComplete(Request, status);
		return;
	}

	WdfSpinLockAcquire(ch->IoLock);
	RtlZeroMemory(infoOut, sizeof(*infoOut));
	infoOut->ChannelId = ch->Spec->ChannelId;
	infoOut->TxRingSize = ch->TxSize;
	infoOut->RxRingSize = ch->RxSize;
	infoOut->Epoch = (uint32_t)InterlockedCompareExchange(&ch->Epoch, 0, 0);
	if (ch->TxHdr && ch->RxHdr) {
		infoOut->HostConnected = KosmStreamHostConnected(ch) ? 1u : 0u;
		infoOut->DirectShm = KosmReadOnce32(
			KosmRingSvcStateU32(ch->RxHdr, KOSM_STREAM_STATE_DIRECT_SHM_OFF));
		infoOut->TxPendingBytes =
			KosmReadOnce64(&ch->TxHdr->head) -
			KosmLoadAcquire64(&ch->TxHdr->tail);
		infoOut->RxAvailableBytes =
			KosmLoadAcquire64(&ch->RxHdr->head) -
			KosmReadOnce64(&ch->RxHdr->tail);
	}
	WdfSpinLockRelease(ch->IoLock);

	WdfRequestCompleteWithInformation(Request, STATUS_SUCCESS,
					  sizeof(KOSM_STREAM_CHANNEL_INFO));
}
