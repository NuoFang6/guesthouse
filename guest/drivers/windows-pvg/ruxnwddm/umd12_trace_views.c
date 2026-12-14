// SPDX-License-Identifier: MIT
//
// The frame trace's knowledge of descriptors: for every descriptor heap a
// shadow with one UMD12_VIEW per descriptor, written where a view is made
// and copied where descriptors are copied, so that a target set or a
// descriptor table can be said as the resources it names. Only with
// RUXNUMD_TRACE_FRAME or RUXNUMD_FRAME_STATS (umd12_views_on); a shadow
// costs 24 bytes a descriptor (48 MiB for a heap of two million).
//
// A view keeps the inner resource it was made over as well as the driver's
// resource: a swap chain's buffers trade their inner resources when DXGI
// rotates them (umd12_present.c), and DXMT draws into the inner resource
// the view was made over, whichever driver resource has it now.

#include "umd12_trace_internal.h"

#define MOST_HEAPS	4096

struct shadow {
	SIZE_T cpu_start;
	UINT64 gpu_start;	// 0 for a heap shaders do not see
	UINT count, increment;
	UMD12_VIEW *views;
};

BOOL umd12_views_on;
static struct shadow heaps[MOST_HEAPS];
static UINT heap_count;
static SRWLOCK lock = SRWLOCK_INIT;
static volatile LONG full_said;

void umd12_views_init(void)
{
	char value[16];

	umd12_trace_on = GetEnvironmentVariableA("RUXNUMD_TRACE_FRAME", value, sizeof(value)) > 0 && value[0] != '0';
	umd12_views_on = umd12_trace_on || (umd12_stats_on && !umd12_profile_on);
}

void umd12_views_heap_made(const UMD12_DESCRIPTOR_HEAP *dh, UINT count, BOOL shader_visible)
{
	UMD12_VIEW *views;

	if (!umd12_views_on || !dh || !count || !dh->increment)
		return;
	views = VirtualAlloc(NULL, (SIZE_T)count * sizeof(*views), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
	if (!views) {
		umd_logf("umd12 trace: no memory to follow a heap of %u descriptors", (ULONG64)count);
		return;
	}
	AcquireSRWLockExclusive(&lock);
	if (heap_count < MOST_HEAPS) {
		heaps[heap_count].cpu_start = (SIZE_T)dh->cpu_start.ptr;
		heaps[heap_count].gpu_start = shader_visible ? dh->gpu_start.ptr : 0;
		heaps[heap_count].count = count;
		heaps[heap_count].increment = dh->increment;
		heaps[heap_count].views = views;
		heap_count++;
		views = NULL;
	}
	ReleaseSRWLockExclusive(&lock);
	if (views) {
		VirtualFree(views, 0, MEM_RELEASE);
		if (!InterlockedExchange(&full_said, 1))
			umd_logf("umd12 trace: more than %u descriptor heaps, the rest not followed", (ULONG64)MOST_HEAPS);
	}
}

void umd12_views_heap_gone(const UMD12_DESCRIPTOR_HEAP *dh)
{
	UMD12_VIEW *views = NULL;
	UINT i;

	if (!umd12_views_on || !dh)
		return;
	AcquireSRWLockExclusive(&lock);
	for (i = 0; i < heap_count; i++) {
		if (heaps[i].cpu_start == (SIZE_T)dh->cpu_start.ptr) {
			views = heaps[i].views;
			heaps[i] = heaps[--heap_count];
			break;
		}
	}
	ReleaseSRWLockExclusive(&lock);
	if (views)
		VirtualFree(views, 0, MEM_RELEASE);
}

// The heap holding a CPU descriptor and its index there; under the lock.
static struct shadow *at_cpu(SIZE_T cpu, UINT *index)
{
	UINT i;

	for (i = 0; i < heap_count; i++) {
		struct shadow *s = &heaps[i];

		if (cpu >= s->cpu_start && cpu - s->cpu_start < (SIZE_T)s->count * s->increment) {
			*index = (UINT)(cpu - s->cpu_start) / s->increment;
			return s;
		}
	}
	return NULL;
}

void umd12_views_set(SIZE_T cpu, UINT kind, UMD12_RESOURCE *r, UINT format, UINT mip, UINT slice)
{
	struct shadow *s;
	UINT index;

	if (!umd12_views_on)
		return;
	AcquireSRWLockShared(&lock);
	s = at_cpu(cpu, &index);
	if (s) {
		UMD12_VIEW *v = &s->views[index];

		// Writes to one descriptor from two threads at once are the
		// application's race; each field is written whole.
		v->r = r;
		v->inner = r ? r->inner : NULL;
		v->format = (USHORT)format;
		v->kind = (UCHAR)kind;
		v->mip = (UCHAR)mip;
		v->slice = slice;
	}
	ReleaseSRWLockShared(&lock);
}

// `count` descriptors from `src_index` places after `src` to `dst_index`
// places after `dst`.
void umd12_views_copy(SIZE_T dst, UINT dst_index, SIZE_T src, UINT src_index, UINT count)
{
	struct shadow *d, *s;
	UINT di, si, n;

	if (!umd12_views_on || !count)
		return;
	AcquireSRWLockShared(&lock);
	d = at_cpu(dst, &di);
	s = at_cpu(src, &si);
	di += dst_index;
	si += src_index;
	if (d && di >= d->count)
		d = NULL;
	if (s && si >= s->count)
		s = NULL;
	if (d && s) {
		n = count;
		if (n > d->count - di)
			n = d->count - di;
		if (n > s->count - si)
			n = s->count - si;
		// Ranges of one heap may overlap: copied in the direction that
		// keeps the source.
		if (d == s && di > si) {
			while (n--)
				d->views[di + n] = s->views[si + n];
		} else {
			UINT k;

			for (k = 0; k < n; k++)
				d->views[di + k] = s->views[si + k];
		}
	} else if (d) {
		// A source we do not follow: the destination is unknown now.
		for (n = 0; n < count && di + n < d->count; n++)
			umd_zero(&d->views[di + n], sizeof(d->views[0]));
	}
	ReleaseSRWLockShared(&lock);
}

// CopyDescriptors' ranges followed: the destination and source ranges walked together, a piece at a time.
void umd12_views_copy_ranges(UINT num_dst, const D3D12DDI_CPU_DESCRIPTOR_HANDLE *dst_starts, const UINT *dst_sizes,
			  UINT num_src, const D3D12DDI_CPU_DESCRIPTOR_HANDLE *src_starts, const UINT *src_sizes)
{
	UINT di = 0, si = 0, d_done = 0, s_done = 0;

	while (di < num_dst && si < num_src) {
		UINT d_size = dst_sizes ? dst_sizes[di] : 1, s_size = src_sizes ? src_sizes[si] : 1;
		UINT n = d_size - d_done < s_size - s_done ? d_size - d_done : s_size - s_done;

		if (n)
			umd12_views_copy((SIZE_T)dst_starts[di].ptr, d_done, (SIZE_T)src_starts[si].ptr, s_done, n);
		d_done += n;
		s_done += n;
		if (d_done >= d_size) {
			di++;
			d_done = 0;
		}
		if (s_done >= s_size) {
			si++;
			s_done = 0;
		}
	}
}

BOOL umd12_views_at_cpu(SIZE_T cpu, UINT index, UMD12_VIEW *out)
{
	struct shadow *s;
	UINT at;
	BOOL ok = FALSE;

	umd_zero(out, sizeof(*out));
	if (!umd12_views_on)
		return FALSE;
	AcquireSRWLockShared(&lock);
	s = at_cpu(cpu, &at);
	if (s && at + index < s->count) {
		*out = s->views[at + index];
		ok = TRUE;
	}
	ReleaseSRWLockShared(&lock);
	return ok;
}

// A shader-visible descriptor `index` places after a table's start.
BOOL umd12_views_at_gpu(UINT64 gpu, UINT index, UMD12_VIEW *out, UINT *heap_index)
{
	BOOL ok = FALSE;
	UINT i;

	umd_zero(out, sizeof(*out));
	*heap_index = 0;
	if (!umd12_views_on || !gpu)
		return FALSE;
	AcquireSRWLockShared(&lock);
	for (i = 0; i < heap_count; i++) {
		struct shadow *s = &heaps[i];
		UINT64 span = (UINT64)s->count * s->increment;

		// No 64-bit division (the 32-bit build has no helper for it):
		// the offset fits 32 bits once it is inside the heap.
		if (s->gpu_start && gpu >= s->gpu_start && gpu - s->gpu_start < span) {
			UINT at = (UINT)(gpu - s->gpu_start) / s->increment + index;

			if (at < s->count) {
				*out = s->views[at];
				*heap_index = at;
				ok = TRUE;
			}
			break;
		}
	}
	ReleaseSRWLockShared(&lock);
	return ok;
}
