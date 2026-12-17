// SPDX-License-Identifier: MIT
//
// Kosmodrom object IDs and serial numbers for the process context.
// Reserve the low IDs for objects that need a slot in the value table.

#include "wm_internal.h"
#include "wm_kosm.h"

static uint32_t values_count;
static uint32_t next_low_id = 1, next_high_id;
static uint32_t *free_low_ids, *free_high_ids;
static unsigned free_low_count, free_low_cap, free_high_count, free_high_cap;
static uint32_t next_serial = 1;

void wm_kosm_ids_init(uint32_t value_slots)
{
	values_count = value_slots;
	next_high_id = value_slots;
}

uint32_t wm_kosm_next_serial(void)
{
	uint32_t s = next_serial++;

	if (!next_serial)
		next_serial = 1;
	return s;
}

uint32_t wm_kosm_alloc_id(bool need_value_slot)
{
	if (need_value_slot) {
		if (free_low_count)
			return free_low_ids[--free_low_count];
		if (next_low_id < values_count)
			return next_low_id++;
		return wm_kosm_placed_reclaim();
	}
	if (free_high_count)
		return free_high_ids[--free_high_count];
	if (next_high_id <= KOSM_ID_MAX)
		return next_high_id++;
	if (free_low_count)
		return free_low_ids[--free_low_count];
	if (next_low_id < values_count)
		return next_low_id++;
	return wm_kosm_placed_reclaim();
}

void wm_kosm_free_id(uint32_t id)
{
	if (!id || id > KOSM_ID_MAX)
		return;
	if (id < values_count) {
		if (free_low_count == free_low_cap) {
			unsigned cap = free_low_cap ? free_low_cap * 2 : 1024;
			uint32_t *m = realloc(free_low_ids, cap * sizeof(*m));

			if (!m)
				return;
			free_low_ids = m;
			free_low_cap = cap;
		}
		free_low_ids[free_low_count++] = id;
	} else {
		if (free_high_count == free_high_cap) {
			unsigned cap = free_high_cap ? free_high_cap * 2 : 1024;
			uint32_t *m = realloc(free_high_ids, cap * sizeof(*m));

			if (!m)
				return;
			free_high_ids = m;
			free_high_cap = cap;
		}
		free_high_ids[free_high_count++] = id;
	}
}
