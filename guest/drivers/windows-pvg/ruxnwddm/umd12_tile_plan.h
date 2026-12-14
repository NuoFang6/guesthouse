// SPDX-License-Identifier: MIT
// One contiguous range of an identity mapping on a single heap. Slots
// contain tile index + 1. Build the whole plan before recording any work.
#ifndef RUXNWDDM_UMD12_TILE_PLAN_H
#define RUXNWDDM_UMD12_TILE_PLAN_H

#define UMD12_TILE_SLOTS 16

struct tile_plan {
	UINT slots[UMD12_TILE_SLOTS];
	UINT first, count, saved, restored, cleared;
	BOOL initial;
};

static BOOL plan_tiles(struct tile_plan *out, const UINT *old, UINT cols, UINT rows, BOOL initial,
		       const D3D12DDI_TILED_RESOURCE_COORDINATE *start, const D3D12DDI_TILE_REGION_SIZE *size,
		       D3D12DDI_TILE_RANGE_FLAGS mode, UINT offset, const UINT *counts)
{
	UINT i, j, first = 0, total, count;

	if (!cols || !rows || rows > 0xffffffffu / cols)
		return FALSE;
	total = cols * rows;
	if (start) {
		if (start->Subresource || start->Z || start->X >= cols || start->Y >= rows)
			return FALSE;
		first = start->Y * cols + start->X;
	}
	count = size ? size->NumTiles : start ? 1 : total;
	if (!count || count > total - first || (counts && *counts != count))
		return FALSE;
	if (size && size->UseBox &&
	    (!size->Width || !size->Height || size->Depth != 1 ||
	     size->Width > cols - first % cols || size->Height > rows - first / cols ||
	     (size->Height != 1 && size->Width != cols) || size->Width * size->Height != count))
		return FALSE;
	if (mode != D3D12DDI_TILE_RANGE_FLAG_NULL && (mode != D3D12DDI_TILE_RANGE_FLAG_NONE || offset != first))
		return FALSE;
	if (initial && (first || count != total || mode != D3D12DDI_TILE_RANGE_FLAG_NONE))
		return FALSE;

	out->first = first;
	out->count = count;
	out->initial = initial;
	out->saved = out->restored = out->cleared = 0;
	for (j = 0; j < UMD12_TILE_SLOTS; j++)
		out->slots[j] = old[j];
	if (mode == D3D12DDI_TILE_RANGE_FLAG_NONE) {
		for (j = 0; j < UMD12_TILE_SLOTS; j++)
			if (old[j] && old[j] - 1 - first < count) {
				out->slots[j] = 0;
				out->restored++;
			}
		return TRUE;
	}
	if (count > UMD12_TILE_SLOTS)
		return FALSE;
	for (i = first; i < first + count; i++) {
		UINT free_slot = UMD12_TILE_SLOTS;

		for (j = 0; j < UMD12_TILE_SLOTS; j++) {
			if (old[j] == i + 1)
				break;
			if (!out->slots[j] && free_slot == UMD12_TILE_SLOTS)
				free_slot = j;
		}
		if (j == UMD12_TILE_SLOTS) {
			if (free_slot == UMD12_TILE_SLOTS)
				return FALSE;
			out->slots[free_slot] = i + 1;
			out->saved++;
		}
		out->cleared++;
	}
	return TRUE;
}
#endif
