/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * The host's bytes and their interrupt arrive just while kosmstream.sys parks
 * a read or a write, after its last look at the ring. The request must not
 * stay parked. Built and run by build.sh --syntax-check.
 */
#define _DEFAULT_SOURCE	/* usleep with -std=c11 on Linux */
#include "../src/kosm_stream_win.c"

#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define RING 4096u

static struct kosm_ring_hdr tx, rx;
static UCHAR tx_data[RING], rx_data[RING], buffer[64];
static KOSM_STREAM_CHANNEL ch;
static KOSM_STREAM_SPEC spec = { .ChannelId = KOSM_STREAM_CH_VDEC };
static pthread_mutex_t io_lock = PTHREAD_MUTEX_INITIALIZER, queue_lock = PTHREAD_MUTEX_INITIALIZER;
static WDFREQUEST parked[2];	/* the reads' queue, the writes' queue */
static volatile int completed;
static ULONG_PTR completed_bytes;
static pthread_t dpc;
static volatile int host_ready;
static int is_write;

#define REQUEST ((WDFREQUEST)(uintptr_t)0x10)

VOID NTAPI WdfSpinLockAcquire(WDFSPINLOCK l) { (void)l; pthread_mutex_lock(&io_lock); }
VOID NTAPI WdfSpinLockRelease(WDFSPINLOCK l) { (void)l; pthread_mutex_unlock(&io_lock); }

static void *interrupt(void *arg)
{
	(void)arg;
	KosmStreamMsixDpc(&ch, 13);
	return NULL;
}

NTSTATUS NTAPI WdfRequestForwardToIoQueue(WDFREQUEST request, WDFQUEUE queue)
{
	int i = queue == ch.PendingWriteQueue;

	if (host_ready) {
		host_ready = 0;
		if (is_write)
			KosmStoreRelease64(&tx.tail, KosmReadOnce64(&tx.head));
		else
			KosmStoreRelease64(&rx.head, KosmReadOnce64(&rx.head) + 32u);
		pthread_create(&dpc, NULL, interrupt, NULL);
		usleep(50000);	/* it has run, or waits for the lock held here */
	}
	pthread_mutex_lock(&queue_lock);
	parked[i] = request;
	pthread_mutex_unlock(&queue_lock);
	return STATUS_SUCCESS;
}

NTSTATUS NTAPI WdfIoQueueRetrieveNextRequest(WDFQUEUE queue, WDFREQUEST *out)
{
	int i = queue == ch.PendingWriteQueue;

	pthread_mutex_lock(&queue_lock);
	*out = parked[i];
	parked[i] = NULL;
	pthread_mutex_unlock(&queue_lock);
	return *out ? STATUS_SUCCESS : STATUS_NO_MORE_ENTRIES;
}

VOID NTAPI WdfRequestCompleteWithInformation(WDFREQUEST request, NTSTATUS status, ULONG_PTR info)
{
	(void)request;
	completed += NT_SUCCESS(status) ? 1 : 100;
	completed_bytes = info;
}
VOID NTAPI WdfRequestComplete(WDFREQUEST request, NTSTATUS status) { WdfRequestCompleteWithInformation(request, status, 0); }

NTSTATUS NTAPI WdfRequestRetrieveOutputBuffer(WDFREQUEST r, SIZE_T min, PVOID *buf, SIZE_T *len)
{
	(void)r; (void)min;
	*buf = buffer;
	*len = sizeof(buffer);
	return STATUS_SUCCESS;
}
NTSTATUS NTAPI WdfRequestRetrieveInputBuffer(WDFREQUEST r, SIZE_T min, PVOID *buf, SIZE_T *len)
{
	return WdfRequestRetrieveOutputBuffer(r, min, buf, len);
}

static int check(int write)
{
	int ok;

	memset(&tx, 0, sizeof(tx));
	memset(&rx, 0, sizeof(rx));
	memset(parked, 0, sizeof(parked));
	completed = 0;
	is_write = write;
	if (write)
		tx.head = RING;	/* full */
	KosmStoreRelease32(KosmRingSvcStateU32(&tx, KOSM_STREAM_STATE_HOST_CONN_OFF), 1u);
	KosmStoreRelease32(KosmRingSvcStateU32(&rx, KOSM_STREAM_STATE_HOST_CONN_OFF), 1u);
	host_ready = 1;
	if (write)
		KosmStreamProcessWriteRequest(&ch, REQUEST, sizeof(buffer), TRUE);
	else
		KosmStreamProcessReadRequest(&ch, REQUEST, sizeof(buffer), TRUE);
	pthread_join(dpc, NULL);
	ok = completed == 1 && !parked[write] && completed_bytes == (write ? sizeof(buffer) : 32u);
	printf("%s: a %s parked while the host answers is woken\n", ok ? "ok" : "FAIL", write ? "write" : "read");
	return ok;
}

int main(void)
{
	int ok;

	ch.Spec = &spec;
	ch.IoLock = (WDFSPINLOCK)(uintptr_t)0x40;
	ch.TxHdr = &tx;
	ch.RxHdr = &rx;
	ch.TxData = tx_data;
	ch.RxData = rx_data;
	ch.TxSize = ch.RxSize = RING;
	ch.TxMask = ch.RxMask = RING - 1u;
	ch.PendingReadQueue = (WDFQUEUE)(uintptr_t)0x20;
	ch.PendingWriteQueue = (WDFQUEUE)(uintptr_t)0x30;
	ok = check(0);
	ok &= check(1);
	return !ok;
}
