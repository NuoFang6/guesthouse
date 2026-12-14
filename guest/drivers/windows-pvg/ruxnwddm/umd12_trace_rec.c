// SPDX-License-Identifier: MIT
//
// The frame trace's recording: each command list call, written as a line
// into the list's record while the list belongs to the traced frame (it was
// reset after the trace window opened), and the state it sets followed
// always (under umd12_views_on) so that a draw knows its targets: the
// frame statistics count draws per target from it.
//
// A list is recorded by one thread at a time (Direct3D 12's rule), so its
// record needs no lock; the frame's sets are merged at execution
// (umd12_trace.c).

#include <stddef.h>
#include "umd12_trace_internal.h"

static struct umd12_tr_list *list_of(UMD12_COMMAND_LIST *cl)
{
	if (!cl)
		return NULL;
	if (!cl->trace)
		cl->trace = umd_alloc(sizeof(*cl->trace));
	return cl->trace;
}

BOOL umd12_tr_recording(const struct umd12_tr_list *t)
{
	return t && t->window && t->window == umd12_trace_window;
}

void umd12_tr_put(struct umd12_tr_list *t, const char *format, const ULONG64 *args)
{
	char line[1024];
	UINT n;

	if (!umd12_tr_recording(t) || t->overflow)
		return;
	n = umd_sformat_args(line + 4, sizeof(line) - 6, format, args) + 4;
	line[0] = line[1] = line[2] = line[3] = ' ';
	line[n++] = '\r';
	line[n++] = '\n';
	if (t->used + n > t->room) {
		UINT room = t->room ? t->room * 2 : 64 * 1024;
		char *more;

		if (room > TR_TEXT_MOST) {
			t->overflow = TRUE;
			return;
		}
		more = t->text ? HeapReAlloc(GetProcessHeap(), 0, t->text, room) : umd_alloc(room);
		if (!more) {
			t->overflow = TRUE;
			return;
		}
		t->text = more;
		t->room = room;
	}
	umd_copy(t->text + t->used, line, n);
	t->used += n;
	t->calls++;
}

const char *umd12_tr_milli(char *buf, FLOAT f)
{
	INT whole, frac;
	BOOL negative = f < 0;

	if (negative)
		f = -f;
	if (f > 2000000.0f) {
		umd_sformat(buf, 16, negative ? "-big" : "big");
		return buf;
	}
	whole = (INT)f;
	frac = (INT)((f - (FLOAT)whole) * 1000.0f + 0.5f);
	if (frac >= 1000) {
		whole++;
		frac -= 1000;
	}
	umd_sformat(buf, 16, "%s%u.%s%u", UMD_S(negative ? "-" : ""), (ULONG64)whole,
		    UMD_S(frac < 10 ? "00" : frac < 100 ? "0" : ""), (ULONG64)frac);
	return buf;
}

void umd12_tr_say_resource(char *out, UINT size, const UMD12_RESOURCE *r)
{
	if (!r) {
		umd_sformat(out, size, "res none");
		return;
	}
	umd_sformat(out, size, "res %X inner %X %u x %u x %u fmt %u dim %u samples %u flags %x",
		    (ULONG64)(ULONG_PTR)r, (ULONG64)(ULONG_PTR)r->inner, r->desc.Width, (ULONG64)r->desc.Height,
		    (ULONG64)r->desc.DepthOrArraySize, (ULONG64)r->desc.Format, (ULONG64)r->desc.Dimension,
		    (ULONG64)r->desc.SampleDesc.Count, (ULONG64)r->desc.Flags);
}

void umd12_tr_say_view(char *out, UINT size, const UMD12_VIEW *v)
{
	UINT n;

	if (!v->r) {
		umd_sformat(out, size, "(no view known here)");
		return;
	}
	umd12_tr_say_resource(out, size, v->r);
	for (n = 0; out[n]; n++)
		;
	n += umd_sformat(out + n, size - n, "; view kind %u fmt %u mip %u slice %u over inner %X",
			 (ULONG64)v->kind, (ULONG64)v->format, (ULONG64)v->mip, (ULONG64)v->slice,
			 (ULONG64)(ULONG_PTR)v->inner);
	if (v->inner != v->r->inner)
		umd_sformat(out + n, size - n, " (NOT the resource's inner now: identities rotated?)");
}

UMD12_TR_TARGET *umd12_tr_target_add(UMD12_TR_TARGET *set, UINT *count, UINT room, UMD12_RESOURCE *r,
				     ID3D12Resource *inner, UINT why)
{
	UMD12_TR_TARGET *t;
	UINT i;

	if (!inner)
		return NULL;
	for (i = 0; i < *count; i++)
		if (set[i].inner == inner) {
			set[i].why |= (UCHAR)why;
			return &set[i];
		}
	if (*count >= room)
		return NULL;
	t = &set[(*count)++];
	umd_zero(t, sizeof(*t));
	t->r = r;
	t->inner = inner;
	t->why = (UCHAR)why;
	if (r) {
		t->width = (UINT)r->desc.Width;
		t->height = r->desc.Height;
		t->array = r->desc.DepthOrArraySize;
		t->format = (USHORT)r->desc.Format;
		t->dimension = (UCHAR)r->desc.Dimension;
		t->samples = (UCHAR)r->desc.SampleDesc.Count;
		t->depth = (r->desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) != 0;
	}
	return t;
}

void umd12_tr_reset(UMD12_COMMAND_LIST *cl)
{
	LONG window = umd12_trace_window;
	struct umd12_tr_list *t;

	// Outside a trace, allocate only once a call needs target tracking.
	if (!cl || (!window && !cl->trace))
		return;
	t = list_of(cl);
	if (!t)
		return;
	// A trace can grow to 8 MiB per list. Reuse it for consecutive traced
	// recordings, then release it at the first reset outside the window.
	if (!window && (t->text || t->drawn)) {
		umd12_tr_list_gone(cl);
		return;
	}
	umd_zero(t, offsetof(struct umd12_tr_list, targets));
	t->window = window;
}

void umd12_tr_list_gone(UMD12_COMMAND_LIST *cl)
{
	if (cl && cl->trace) {
		if (cl->trace->text)
			umd_free(cl->trace->text);
		umd_free(cl->trace->drawn);
		umd_free(cl->trace);
		cl->trace = NULL;
	}
}

void umd12_tr_targets(UMD12_COMMAND_LIST *cl, UINT count, const D3D12DDI_CPU_DESCRIPTOR_HANDLE *rtvs, BOOL single,
		      const D3D12DDI_CPU_DESCRIPTOR_HANDLE *dsv)
{
	struct umd12_tr_list *t = list_of(cl);
	char text[400];
	UINT i;

	if (!t)
		return;
	t->rt_count = count > 8 ? 8 : count;
	for (i = 0; i < t->rt_count; i++) {
		if (rtvs && single)
			umd12_views_at_cpu((SIZE_T)rtvs[0].ptr, i, &t->rt[i]);
		else if (rtvs)
			umd12_views_at_cpu((SIZE_T)rtvs[i].ptr, 0, &t->rt[i]);
		else
			umd_zero(&t->rt[i], sizeof(t->rt[i]));
	}
	if (dsv)
		umd12_views_at_cpu((SIZE_T)dsv->ptr, 0, &t->ds);
	else
		umd_zero(&t->ds, sizeof(t->ds));
	if (!umd12_tr_recording(t))
		return;
	TR(t, "OMSetRenderTargets %u target(s)%s", (ULONG64)count,
	   UMD_S(dsv ? " and a depth target" : ", no depth target"));
	for (i = 0; i < t->rt_count; i++) {
		umd12_tr_say_view(text, sizeof(text), &t->rt[i]);
		TR(t, "  rt%u: %s", (ULONG64)i, UMD_S(text));
	}
	if (dsv) {
		umd12_tr_say_view(text, sizeof(text), &t->ds);
		TR(t, "  depth: %s", UMD_S(text));
	}
}

// The textures a pipeline's pixel stage names through its tables, at its
// first draw in this list.
static void list_textures(struct umd12_tr_list *t, UMD12_TR_DRAWN *d)
{
	const struct umd12_tr_rs *rs = t->rs[0] ? t->rs[0]->trace : NULL;
	UINT p, k, i;

	if (!rs)
		return;
	for (p = 0; p < rs->params; p++) {
		const struct umd12_tr_param *param = &rs->param[p];
		UINT running = 0;

		if (param->type != D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE || !t->table[0][p] ||
		    (param->visibility != D3D12_SHADER_VISIBILITY_ALL &&
		     param->visibility != D3D12_SHADER_VISIBILITY_PIXEL))
			continue;
		for (k = 0; k < param->ranges; k++) {
			const struct umd12_tr_range *r = &rs->range[param->first_range + k];
			UINT start = r->offset == D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND ? running : r->offset;
			UINT count = r->count;

			if (count == 0xffffffffu) {
				d->unbounded = TRUE;
				count = 4;	// the first few only
			}
			running = start + count;
			if (r->type != D3D12_DESCRIPTOR_RANGE_TYPE_SRV)
				continue;
			for (i = 0; i < count && d->textures < TR_TEXTURES; i++) {
				UMD12_VIEW v;
				UINT at;

				if (!umd12_views_at_gpu(t->table[0][p], start + i, &v, &at) || v.kind != UMD12_VIEW_SRV ||
				    !v.r || v.r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
					continue;
				umd12_tr_target_add(d->texture, &d->textures, TR_TEXTURES, v.r, v.inner, TR_SAMPLED);
			}
		}
	}
}

void umd12_tr_draw(UMD12_COMMAND_LIST *cl, BOOL indexed, UINT count, UINT instances, UINT start, INT base,
		   UINT first_instance)
{
	struct umd12_tr_list *t = list_of(cl);
	UINT i;

	if (!t)
		return;
	for (i = 0; i < t->rt_count; i++) {
		UMD12_TR_TARGET *target = umd12_tr_target_add(t->targets, &t->target_count, TR_TARGETS, t->rt[i].r,
							      t->rt[i].inner, TR_DRAWN);

		if (target)
			target->draws++;
	}
	if (t->ds.inner)
		umd12_tr_target_add(t->targets, &t->target_count, TR_TARGETS, t->ds.r, t->ds.inner, TR_DRAWN);
	if (!umd12_tr_recording(t))
		return;
	if (indexed)
		TR(t, "DrawIndexedInstanced indices %u instances %u start %u base %d first instance %u (pipeline %X)",
		   (ULONG64)count, (ULONG64)instances, (ULONG64)start, (ULONG64)(LONG64)base, (ULONG64)first_instance,
		   (ULONG64)(ULONG_PTR)t->pso);
	else
		TR(t, "DrawInstanced vertices %u instances %u start %u first instance %u (pipeline %X)", (ULONG64)count,
		   (ULONG64)instances, (ULONG64)start, (ULONG64)first_instance, (ULONG64)(ULONG_PTR)t->pso);
	for (i = 0; i < t->drawn_count; i++)
		if (t->drawn[i].pso == t->pso)
			return;
	if (!t->drawn) {
		t->drawn = umd_alloc(TR_PIPELINES * sizeof(*t->drawn));
		if (!t->drawn)
			return;
	}
	if (t->drawn_count < TR_PIPELINES) {
		UMD12_TR_DRAWN *d = &t->drawn[t->drawn_count++];
		const struct umd12_tr_pso *p = t->pso ? t->pso->trace : NULL;

		umd_zero(d, sizeof(*d));
		d->pso = t->pso;
		d->vs = p ? p->vs : 0;
		d->ps = p ? p->ps : 0;
		list_textures(t, d);
	}
}

void umd12_tr_indirect(UMD12_COMMAND_LIST *cl, UINT max_count)
{
	struct umd12_tr_list *t = list_of(cl);
	UINT i;

	if (!t)
		return;
	// Its draws are counted as one: their number is on the GPU.
	for (i = 0; i < t->rt_count; i++) {
		UMD12_TR_TARGET *target = umd12_tr_target_add(t->targets, &t->target_count, TR_TARGETS, t->rt[i].r,
							      t->rt[i].inner, TR_DRAWN);

		if (target)
			target->draws++;
	}
	TR(t, "ExecuteIndirect at most %u (pipeline %X)", (ULONG64)max_count, (ULONG64)(ULONG_PTR)t->pso);
}

void umd12_tr_dispatch(UMD12_COMMAND_LIST *cl, UINT x, UINT y, UINT z)
{
	struct umd12_tr_list *t = list_of(cl);
	const struct umd12_tr_pso *p = t && t->pso ? t->pso->trace : NULL;

	if (t)
		TR(t, "Dispatch %u %u %u (cs %X)", (ULONG64)x, (ULONG64)y, (ULONG64)z, p ? p->cs : 0);
}

void umd12_tr_pso_set(UMD12_COMMAND_LIST *cl, UMD12_PIPELINE_STATE *pso)
{
	struct umd12_tr_list *t = list_of(cl);
	char text[900];

	if (!t)
		return;
	t->pso = pso;
	if (!umd12_tr_recording(t))
		return;
	umd12_tr_say_pso(text, sizeof(text), pso ? pso->trace : NULL);
	TR(t, "SetPipelineState %X: %s", (ULONG64)(ULONG_PTR)pso, UMD_S(text));
}

void umd12_tr_root_sig(UMD12_COMMAND_LIST *cl, BOOL compute, UMD12_ROOT_SIGNATURE *rs)
{
	struct umd12_tr_list *t = list_of(cl);

	if (!t)
		return;
	t->rs[compute ? 1 : 0] = rs;
	umd_zero(t->table[compute ? 1 : 0], sizeof(t->table[0]));
	TR(t, "Set%sRootSignature %X (hash %X, %u parameters)", UMD_S(compute ? "Compute" : "Graphics"),
	   (ULONG64)(ULONG_PTR)rs, rs ? rs->hash : 0, (ULONG64)(rs && rs->trace ? rs->trace->params : 0));
}

void umd12_tr_table(UMD12_COMMAND_LIST *cl, BOOL compute, UINT index, UINT64 gpu)
{
	struct umd12_tr_list *t = list_of(cl);
	UMD12_VIEW v;
	UINT at = 0;

	if (!t)
		return;
	if (index < TR_TABLES)
		t->table[compute ? 1 : 0][index] = gpu;
	if (!umd12_tr_recording(t))
		return;
	umd12_views_at_gpu(gpu, 0, &v, &at);
	TR(t, "Set%sRootDescriptorTable [%u] = gpu %X (descriptor %u of its heap, first is kind %u res %X)",
	   UMD_S(compute ? "Compute" : "Graphics"), (ULONG64)index, gpu, (ULONG64)at, (ULONG64)v.kind,
	   (ULONG64)(ULONG_PTR)v.r);
}

void umd12_tr_heaps(UMD12_COMMAND_LIST *cl, UINT count, const D3D12DDI_HDESCRIPTORHEAP *heaps)
{
	struct umd12_tr_list *t = list_of(cl);
	UINT i;

	for (i = 0; t && heaps && i < count; i++) {
		const UMD12_DESCRIPTOR_HEAP *dh = heaps[i].pDrvPrivate;

		TR(t, "SetDescriptorHeaps [%u] type %u gpu start %X", (ULONG64)i, (ULONG64)(dh ? dh->type : 0),
		   (ULONG64)(dh ? dh->gpu_start.ptr : 0));
	}
}

void umd12_tr_viewports(UMD12_COMMAND_LIST *cl, UINT count, const D3D12_VIEWPORT *vps)
{
	struct umd12_tr_list *t = list_of(cl);
	char a[16], b[16], c[16], d[16], e[16], f[16];
	UINT i;

	for (i = 0; t && vps && i < count && umd12_tr_recording(t); i++)
		TR(t, "RSSetViewports [%u] x %s y %s w %s h %s depth %s..%s", (ULONG64)i,
		   UMD_S(umd12_tr_milli(a, vps[i].TopLeftX)), UMD_S(umd12_tr_milli(b, vps[i].TopLeftY)),
		   UMD_S(umd12_tr_milli(c, vps[i].Width)), UMD_S(umd12_tr_milli(d, vps[i].Height)),
		   UMD_S(umd12_tr_milli(e, vps[i].MinDepth)), UMD_S(umd12_tr_milli(f, vps[i].MaxDepth)));
}

void umd12_tr_scissors(UMD12_COMMAND_LIST *cl, UINT count, const D3D12_RECT *rects)
{
	struct umd12_tr_list *t = list_of(cl);
	UINT i;

	for (i = 0; t && rects && i < count; i++)
		TR(t, "RSSetScissorRects [%u] %d %d .. %d %d", (ULONG64)i, (ULONG64)(LONG64)rects[i].left,
		   (ULONG64)(LONG64)rects[i].top, (ULONG64)(LONG64)rects[i].right, (ULONG64)(LONG64)rects[i].bottom);
}

void umd12_tr_topology(UMD12_COMMAND_LIST *cl, UINT topology)
{
	struct umd12_tr_list *t = list_of(cl);

	if (t)
		TR(t, "IASetPrimitiveTopology %u", (ULONG64)topology);
}

void umd12_tr_clear_rtv(UMD12_COMMAND_LIST *cl, SIZE_T cpu, const FLOAT color[4], UINT rects)
{
	struct umd12_tr_list *t = list_of(cl);
	char a[16], b[16], c[16], d[16], text[400];
	UMD12_VIEW v;

	if (!t || !umd12_tr_recording(t))
		return;
	umd12_views_at_cpu(cpu, 0, &v);
	umd12_tr_say_view(text, sizeof(text), &v);
	TR(t, "ClearRenderTargetView %s %s %s %s, %u rects: %s", UMD_S(umd12_tr_milli(a, color[0])),
	   UMD_S(umd12_tr_milli(b, color[1])), UMD_S(umd12_tr_milli(c, color[2])), UMD_S(umd12_tr_milli(d, color[3])),
	   (ULONG64)rects, UMD_S(text));
}

void umd12_tr_clear_dsv(UMD12_COMMAND_LIST *cl, SIZE_T cpu, UINT flags, FLOAT depth, UINT stencil, UINT rects)
{
	struct umd12_tr_list *t = list_of(cl);
	char a[16], text[400];
	UMD12_VIEW v;

	if (!t || !umd12_tr_recording(t))
		return;
	umd12_views_at_cpu(cpu, 0, &v);
	umd12_tr_say_view(text, sizeof(text), &v);
	TR(t, "ClearDepthStencilView flags %u depth %s stencil %u, %u rects: %s", (ULONG64)flags,
	   UMD_S(umd12_tr_milli(a, depth)), (ULONG64)stencil, (ULONG64)rects, UMD_S(text));
}

static void say_location(char *out, UINT size, const D3D12_TEXTURE_COPY_LOCATION *l, const UMD12_RESOURCE *r)
{
	char res[300];
	UINT n;

	umd12_tr_say_resource(res, sizeof(res), r);
	n = umd_sformat(out, size, "%s", UMD_S(res));
	if (l->Type == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX)
		umd_sformat(out + n, size - n, " subresource %u", (ULONG64)l->SubresourceIndex);
	else
		umd_sformat(out + n, size - n, " footprint at %X fmt %u %u x %u x %u pitch %u", l->PlacedFootprint.Offset,
			    (ULONG64)l->PlacedFootprint.Footprint.Format, (ULONG64)l->PlacedFootprint.Footprint.Width,
			    (ULONG64)l->PlacedFootprint.Footprint.Height, (ULONG64)l->PlacedFootprint.Footprint.Depth,
			    (ULONG64)l->PlacedFootprint.Footprint.RowPitch);
}

void umd12_tr_copy_texture(UMD12_COMMAND_LIST *cl, const D3D12_TEXTURE_COPY_LOCATION *dst,
			   const D3D12_TEXTURE_COPY_LOCATION *src, UMD12_RESOURCE *dr, UMD12_RESOURCE *sr, UINT x,
			   UINT y, UINT z, const D3D12_BOX *box)
{
	struct umd12_tr_list *t = list_of(cl);
	char to[400], from[400];

	if (!t)
		return;
	if (dr && dr->desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER)
		umd12_tr_target_add(t->targets, &t->target_count, TR_TARGETS, dr, dr->inner, TR_COPIED);
	if (!umd12_tr_recording(t))
		return;
	say_location(to, sizeof(to), dst, dr);
	say_location(from, sizeof(from), src, sr);
	if (box)
		TR(t, "CopyTextureRegion to %s at %u %u %u from %s box %u %u %u .. %u %u %u", UMD_S(to), (ULONG64)x,
		   (ULONG64)y, (ULONG64)z, UMD_S(from), (ULONG64)box->left, (ULONG64)box->top, (ULONG64)box->front,
		   (ULONG64)box->right, (ULONG64)box->bottom, (ULONG64)box->back);
	else
		TR(t, "CopyTextureRegion to %s at %u %u %u from %s whole", UMD_S(to), (ULONG64)x, (ULONG64)y, (ULONG64)z,
		   UMD_S(from));
}

void umd12_tr_copy_resource(UMD12_COMMAND_LIST *cl, const char *what, UMD12_RESOURCE *dst, UINT dst_sub,
			    UMD12_RESOURCE *src, UINT src_sub, UINT format)
{
	struct umd12_tr_list *t = list_of(cl);
	char to[300], from[300];

	if (!t)
		return;
	if (dst && dst->desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER)
		umd12_tr_target_add(t->targets, &t->target_count, TR_TARGETS, dst, dst->inner, TR_COPIED);
	if (!umd12_tr_recording(t))
		return;
	umd12_tr_say_resource(to, sizeof(to), dst);
	umd12_tr_say_resource(from, sizeof(from), src);
	TR(t, "%s to %s subresource %u from %s subresource %u format %u", UMD_S(what), UMD_S(to), (ULONG64)dst_sub,
	   UMD_S(from), (ULONG64)src_sub, (ULONG64)format);
}

void umd12_tr_copy_buffer(UMD12_COMMAND_LIST *cl, UMD12_RESOURCE *dst, UINT64 dst_offset, UMD12_RESOURCE *src,
			  UINT64 src_offset, UINT64 bytes)
{
	struct umd12_tr_list *t = cl ? cl->trace : NULL;

	if (umd12_tr_recording(t))
		TR(t, "CopyBufferRegion %u bytes to res %X inner %X at %X from res %X inner %X at %X", bytes,
		   (ULONG64)(ULONG_PTR)dst, (ULONG64)(ULONG_PTR)(dst ? dst->inner : NULL), dst_offset,
		   (ULONG64)(ULONG_PTR)src, (ULONG64)(ULONG_PTR)(src ? src->inner : NULL), src_offset);
}

// Transitions of resources that can be targets (and the swap chain's), the
// rest counted on one line.
void umd12_tr_barriers(UMD12_COMMAND_LIST *cl, UINT count, const D3D12DDIARG_RESOURCE_BARRIER_0022 *barriers)
{
	struct umd12_tr_list *t = cl ? cl->trace : NULL;
	UINT i, others = 0;

	if (!t || !umd12_tr_recording(t) || !barriers)
		return;
	for (i = 0; i < count; i++) {
		const D3D12DDIARG_RESOURCE_BARRIER_0022 *b = &barriers[i];
		const UMD12_RESOURCE *r = b->Type == D3D12DDI_RESOURCE_BARRIER_TYPE_TRANSITION
						  ? b->Transition.hResource.pDrvPrivate
						  : NULL;

		if (r && (r->primary || (r->desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET |
							   D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL))))
			TR(t, "ResourceBarrier transition res %X inner %X subresource %x %x -> %x flags %x",
			   (ULONG64)(ULONG_PTR)r, (ULONG64)(ULONG_PTR)r->inner, (ULONG64)b->Transition.Subresource,
			   (ULONG64)b->Transition.StateBefore, (ULONG64)b->Transition.StateAfter, (ULONG64)b->Flags);
		else
			others++;
	}
	if (others)
		TR(t, "ResourceBarrier: %u more (buffers, other textures, UAV and aliasing)", (ULONG64)others);
}

void umd12_tr_note(UMD12_COMMAND_LIST *cl, const char *what)
{
	struct umd12_tr_list *t = cl ? cl->trace : NULL;

	if (t)
		TR(t, "%s", UMD_S(what));
}

void umd12_tr_present_line(UMD12_COMMAND_LIST *cl, UMD12_RESOURCE *src, UMD12_RESOURCE *dst)
{
	struct umd12_tr_list *t = list_of(cl);
	char from[300], to[300];

	if (!t)
		return;
	// Marked even when the list's calls were not recorded: the window
	// closes once this list has run.
	t->has_present = TRUE;
	if (!umd12_tr_recording(t))
		return;
	umd12_tr_say_resource(from, sizeof(from), src);
	umd12_tr_say_resource(to, sizeof(to), dst);
	TR(t, "Present: source %s; copied to %s", UMD_S(from), UMD_S(to));
}
