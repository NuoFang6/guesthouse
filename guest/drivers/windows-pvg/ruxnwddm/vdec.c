// SPDX-License-Identifier: GPL-2.0-only OR MIT
// Dxgkrnl captures the private escape bytes. Never follow a user pointer
// or pass a caller's buffer, thread handle or host session id to KosmVdec.
#include "pvg_kosm.h"
#include <bcrypt.h>
#include "vdec_mux.h"

#define VIDEO_TAG 'vwxR'
#define VIDEO_MS 10000LL

struct video_io {
	LONG refs;
	PFILE_OBJECT object;
	UCHAR bytes[65536];
};

struct video_port {
	struct video_mux mux;
	HANDLE file;
	PDEVICE_OBJECT display;
	struct video_io *io;
	ULONGLONG deadline, sequence, retry_probe, retry_idle;
	RUXNWDDM_KOSM *kosm;
	int protection;
};

#include "vdec_import.h"

static void *video_alloc(uint32_t size)
{
	return ExAllocatePool2(POOL_FLAG_PAGED, size, VIDEO_TAG);
}

static void video_release(void *data)
{
	ExFreePoolWithTag(data, VIDEO_TAG);
}

// A late completion owns only the operation and its nonpaged buffer.
// The two references keep the IRP alive across a racing IoCancelIrp.
struct video_operation {
	LONG refs;
	KEVENT done;
	struct video_io *io;
	PIRP irp;
};

static void io_put(struct video_io *io, BOOLEAN closing)
{
	if (!InterlockedDecrement(&io->refs)) {
		if (io->object) {
			if (closing) ObDereferenceObject(io->object);
			else ObDereferenceObjectDeferDelete(io->object);
		}
		video_release(io);
	}
}

static void operation_put(struct video_operation *op)
{
	if (!InterlockedDecrement(&op->refs)) {
		IoFreeIrp(op->irp);
		video_release(op);
	}
}

static IO_COMPLETION_ROUTINE video_complete;
static NTSTATUS video_complete(PDEVICE_OBJECT device, PIRP irp, PVOID context)
{
	struct video_operation *op = context;

	UNREFERENCED_PARAMETER(device);
	UNREFERENCED_PARAMETER(irp);
	// The released waiter may immediately close and reopen the exclusive port.
	io_put(op->io, FALSE);
	KeSetEvent(&op->done, IO_NO_INCREMENT, FALSE);
	operation_put(op);
	return STATUS_MORE_PROCESSING_REQUIRED;
}

enum { TRY_OK, TRY_CANCELLED, TRY_FAILED };

// How long a request may sleep before it is asked again.
#define VIDEO_TRY (250 * VIDEO_MS)

static int try_exchange(struct video_port *p, int write, UCHAR *ptr, uint32_t len, uint32_t *moved)
{
	struct video_io *io = p->io;
	PDEVICE_OBJECT target = IoGetRelatedDeviceObject(io->object);
	ULONG take = min(len, sizeof(io->bytes)), transferred = 0;
	struct video_operation *op;
	PIO_STACK_LOCATION stack;
	PIRP irp;
	LARGE_INTEGER left;
	LONGLONG remaining;
	int result = TRY_FAILED;

	if (KeQueryInterruptTime() >= p->deadline || !(target->Flags & DO_BUFFERED_IO)) return TRY_FAILED;
	op = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*op), VIDEO_TAG);
	if (!op) return TRY_FAILED;
	irp = IoAllocateIrp(target->StackSize, FALSE);
	if (!irp) {
		video_release(op);
		return TRY_FAILED;
	}
	op->refs = 1;
	op->io = io;
	op->irp = irp;
	KeInitializeEvent(&op->done, NotificationEvent, FALSE);
	if (write) RtlCopyMemory(io->bytes, ptr, take);
	irp->RequestorMode = KernelMode;
	irp->AssociatedIrp.SystemBuffer = io->bytes;
	irp->Flags = IRP_BUFFERED_IO | (write ? IRP_WRITE_OPERATION : IRP_READ_OPERATION);
	stack = IoGetNextIrpStackLocation(irp);
	RtlZeroMemory(stack, sizeof(*stack));
	stack->FileObject = io->object;
	stack->MajorFunction = write ? IRP_MJ_WRITE : IRP_MJ_READ;
	if (write) stack->Parameters.Write.Length = take;
	else stack->Parameters.Read.Length = take;
	if (!NT_SUCCESS(IoSetCompletionRoutineEx(p->display, irp, video_complete, op, TRUE, TRUE, TRUE))) {
		operation_put(op);
		return TRY_FAILED;
	}
	InterlockedIncrement(&io->refs);
	InterlockedIncrement(&op->refs);
	IoCallDriver(target, irp);
	remaining = (LONGLONG)(p->deadline - KeQueryInterruptTime());
	left.QuadPart = remaining > 0 ? -min(remaining, VIDEO_TRY) : 0;
	NTSTATUS wait = KeWaitForSingleObject(&op->done, Executive, KernelMode, FALSE, &left);
	if (wait != STATUS_SUCCESS) {
		IoCancelIrp(irp);
		// The buffer is free again only once the bus driver let go of it.
		left.QuadPart = -100 * VIDEO_MS;
		wait = KeWaitForSingleObject(&op->done, Executive, KernelMode, FALSE, &left);
	}
	if (wait == STATUS_SUCCESS) {
		if (NT_SUCCESS(irp->IoStatus.Status) && irp->IoStatus.Information <= take) {
			transferred = (ULONG)irp->IoStatus.Information;
			if (transferred) result = TRY_OK;
		} else if (irp->IoStatus.Status == STATUS_CANCELLED && !irp->IoStatus.Information) {
			result = TRY_CANCELLED;
		}
		if (result == TRY_FAILED)
			ruxnwddm_klog_event("video port", write, take, irp->IoStatus.Information, irp->IoStatus.Status);
	} else {
		ruxnwddm_klog_event("video port: not cancelled", write, take, 0, wait);
	}
	operation_put(op);
	*moved = transferred;
	return result;
}

// A bus driver before the fix in kosm_stream_win_io.h can leave a request
// asleep with its bytes in the ring. Asked again it finds them.
static uint32_t exchange(struct video_port *p, int write, UCHAR *ptr, uint32_t len)
{
	uint32_t moved = 0;
	for (ULONG n = 1;; ++n) {
		ULONGLONG start = KeQueryInterruptTime();
		int result = try_exchange(p, write, ptr, len, &moved);
		if (n > 1 && result != TRY_CANCELLED)
			ruxnwddm_klog_event("video port: asked again (write, times, us)", write, n,
					    (KeQueryInterruptTime() - start) / 10, result);
		if (result != TRY_CANCELLED) return result == TRY_OK ? moved : 0;
		if (KeQueryInterruptTime() >= p->deadline) {
			ruxnwddm_klog_event("video port: no answer (write, wanted, times)", write, len, n, 0);
			return 0;
		}
	}
}

static uint32_t receive(void *ctx, const uint8_t **data)
{
	struct video_port *p = ctx;
	*data = p->io->bytes;
	return exchange(p, 0, NULL, sizeof(p->io->bytes));
}

static int transfer(void *ctx, int write, void *data, uint32_t len)
{
	struct video_port *p = ctx;
	UCHAR *ptr = data;

	while (len) {
		uint32_t take = exchange(p, write, ptr, len);
		if (!take) return 0;
		if (ptr) {
			if (!write) RtlCopyMemory(ptr, p->io->bytes, take);
			ptr += take;
		}
		len -= take;
	}
	return 1;
}

static void release_port(struct video_port *p)
{
	if (p->file) ZwClose(p->file);
	if (p->io) io_put(p->io, TRUE);
	if (p->display) ObDereferenceObject(p->display);
	p->protection = 0;
	p->file = NULL;
	p->io = NULL;
	p->display = NULL;
}

static void disconnect(struct video_port *p)
{
	video_reset(&p->mux);
	release_port(p);
}

static NTSTATUS connect_port(struct video_port *p, RUXNWDDM_ADAPTER *a)
{
	UNICODE_STRING path = RTL_CONSTANT_STRING(L"\\Device\\KosmVdec");
	OBJECT_ATTRIBUTES attrs;
	IO_STATUS_BLOCK iosb;
	NTSTATUS status;

	if (!NT_SUCCESS(BCryptGenRandom(NULL, (PUCHAR)&p->mux.stamp, sizeof(p->mux.stamp),
				       BCRYPT_USE_SYSTEM_PREFERRED_RNG)))
		return STATUS_UNSUCCESSFUL;
	InitializeObjectAttributes(&attrs, &path, OBJ_KERNEL_HANDLE | OBJ_CASE_INSENSITIVE, NULL, NULL);
	status = ZwCreateFile(&p->file, GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE, &attrs, &iosb,
			      NULL, 0, 0, FILE_OPEN, FILE_NON_DIRECTORY_FILE, NULL, 0);
	if (!NT_SUCCESS(status)) {
		p->file = NULL;
		return status;
	}
	p->io = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*p->io), VIDEO_TAG);
	if (p->io) p->io->refs = 1;
	p->display = ruxnwddm_reference_display(a);
	if (!p->io || !p->display) {
		disconnect(p);
		return STATUS_INSUFFICIENT_RESOURCES;
	}
	status = ObReferenceObjectByHandle(p->file, SYNCHRONIZE, *IoFileObjectType, KernelMode,
					   (void **)&p->io->object, NULL);
	if (!NT_SUCCESS(status) || video_probe(&p->mux) != VIDEO_OK) {
		disconnect(p);
		return STATUS_DEVICE_NOT_READY;
	}
	return STATUS_SUCCESS;
}

static struct video_port *make_port(void)
{
	struct video_port *p = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*p), VIDEO_TAG);
	if (!p) return NULL;
	p->mux.io = p;
	p->mux.transfer = transfer;
	p->mux.receive = receive;
	p->mux.protected_import = video_protected_import;
	p->mux.copy = video_import;
	p->mux.alloc = video_alloc;
	p->mux.release = video_release;
	return p;
}

static NTSTATUS perform(RUXNWDDM_ADAPTER *a, RUXNWDDM_DEVICE *dev, struct video_request *q,
			UCHAR *bytes, UINT n)
{
	struct video_port *p = a->video;
	enum video_result rc;
	NTSTATUS status;

	if (!a->video_online) return STATUS_DEVICE_NOT_READY;
	// A failed PUT may already have disconnected the stream. The kernel
	// ring can still confirm that its staging writes have finished.
	if (q->op == VIDEO_IDLE) {
		if (!p || n || !dev->video_used) return STATUS_INVALID_PARAMETER;
		p->kosm = a->kosm;
		p->deadline = KeQueryInterruptTime() + 500 * VIDEO_MS;
		return video_idle_check(p);
	}
	if (!p || !p->file) {
		if (n || (q->op != VIDEO_PROBE && q->op != VIDEO_OPEN)) return STATUS_INVALID_PARAMETER;
		if (!p) {
			a->video = p = make_port();
			if (!p) return STATUS_NO_MEMORY;
		}
		p->deadline = KeQueryInterruptTime() + 500 * VIDEO_MS;
		status = connect_port(p, a);
		if (!NT_SUCCESS(status)) return status;
	} else if (q->op == VIDEO_PROBE && !n) {
		p->deadline = KeQueryInterruptTime() + 500 * VIDEO_MS;
		rc = video_probe(&p->mux);
		if (rc == VIDEO_BUSY) return STATUS_DEVICE_BUSY;
		if (rc != VIDEO_OK) {
			disconnect(p);
			return STATUS_DEVICE_NOT_READY;
		}
	}
	ULONG ms = q->op == VIDEO_PUT ? 5000 : q->op == VIDEO_OPEN && q->offset == VIDEO_GPU ? 2500 : 500;
	p->deadline = KeQueryInterruptTime() + ms * VIDEO_MS;
	p->kosm = a->kosm;
	rc = video_call(&p->mux, dev, PsGetCurrentProcess(), q, bytes, n);
	if (rc == VIDEO_OK && q->op == VIDEO_OPEN) dev->video_used = TRUE;
	// A probe does not keep the exclusive port away from ruxnmft.
	if (rc != VIDEO_OK)
		ruxnwddm_klog_event("video request failed (op, offset, total)", q->op, q->offset, q->total, rc);
	if (rc == VIDEO_LOST) disconnect(p);
	else if (!video_active(&p->mux)) release_port(p);
	switch (rc) {
	case VIDEO_OK: return STATUS_SUCCESS;
	case VIDEO_BUSY: return STATUS_DEVICE_BUSY;
	case VIDEO_REJECTED: return STATUS_DATA_ERROR;
	case VIDEO_LOST: return STATUS_DEVICE_NOT_READY;
	default: return STATUS_INVALID_PARAMETER;
	}
}

NTSTATUS ruxnwddm_video_escape(RUXNWDDM_ADAPTER *a, RUXNWDDM_DEVICE *dev,
			       struct ruxnwddm_escape_header *header, UINT size)
{
	struct video_request q;
	UINT base = sizeof(*header) + sizeof(q);
	LARGE_INTEGER timeout;
	NTSTATUS status;

	if (!dev || dev->adapter != a || size < base || size - base > VIDEO_CHUNK ||
	    KeGetCurrentIrql() != PASSIVE_LEVEL || KeAreAllApcsDisabled()) return STATUS_INVALID_PARAMETER;
	if (!a->video_online) return STATUS_DEVICE_NOT_READY;
	RtlCopyMemory(&q, header + 1, sizeof(q));
	if (q.op == VIDEO_OPEN) {
		uint32_t codec = q.codec & VIDEO_CODEC_MASK;
		uint32_t flags = q.codec & ~VIDEO_CODEC_MASK;
		if (!video_size(q.width, q.height) || codec < VDEC_CODEC_H264 || codec > VDEC_CODEC_AV1 ||
		    (flags & ~VIDEO_CODEC_10BIT) || ((flags & VIDEO_CODEC_10BIT) && codec == VDEC_CODEC_H264) ||
		    size != base)
			return STATUS_INVALID_PARAMETER;
	}
	timeout.QuadPart = -5000 * VIDEO_MS;
	if (KeWaitForSingleObject(&a->video_gate, Executive, KernelMode, FALSE, &timeout) != STATUS_SUCCESS) {
		ruxnwddm_klog_event("video gate held for 5 s (op)", q.op, 0, 0, STATUS_IO_TIMEOUT);
		return STATUS_IO_TIMEOUT;
	}
	status = perform(a, dev, &q, (UCHAR *)header + base, size - base);
	KeSetEvent(&a->video_gate, IO_NO_INCREMENT, FALSE);
	RtlCopyMemory(header + 1, &q, sizeof(q));
	return status;
}

// Dxgkrnl also destroys devices of a process killed during a frame.
void ruxnwddm_video_exit(RUXNWDDM_DEVICE *dev)
{
	RUXNWDDM_ADAPTER *a = dev->adapter;
	struct video_port *p;

	if (!dev->video_used) return;
	KeWaitForSingleObject(&a->video_gate, Executive, KernelMode, FALSE, NULL);
	p = a->video;
	if (p && p->file) {
		p->deadline = KeQueryInterruptTime() + 500 * VIDEO_MS;
		if (video_exit(&p->mux, dev) == VIDEO_LOST) disconnect(p);
		else if (!video_active(&p->mux)) release_port(p);
	}
	KeSetEvent(&a->video_gate, IO_NO_INCREMENT, FALSE);
}

void ruxnwddm_video_stop(RUXNWDDM_ADAPTER *a, BOOLEAN removing)
{
	struct video_port *p;

	a->video_online = FALSE;
	KeWaitForSingleObject(&a->video_gate, Executive, KernelMode, FALSE, NULL);
	p = a->video;
	if (p) {
		p->deadline = KeQueryInterruptTime() + 500 * VIDEO_MS;
		if (p->file) {
			for (int i = 0; i < VIDEO_SESSIONS; i++) {
				struct video_session *s = &p->mux.sessions[i];
				if (s->device && video_drop(&p->mux, s) != VIDEO_OK) break;
			}
		}
		disconnect(p);
		if (removing) {
			video_release(p);
			a->video = NULL;
		}
	}
	KeSetEvent(&a->video_gate, IO_NO_INCREMENT, FALSE);
}
