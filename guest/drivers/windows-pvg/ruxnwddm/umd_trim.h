// SPDX-License-Identifier: MIT

#ifndef RUXNWDDM_UMD_TRIM_H
#define RUXNWDDM_UMD_TRIM_H

// DXGI 1.3 ends just before this entry. Later tables keep its position.
static inline void umd_install_trim(void *table, SIZE_T bytes,
				    HRESULT (APIENTRY *trim)(DXGI_DDI_ARG_TRIMRESIDENCYSET *))
{
	if (bytes >= RTL_SIZEOF_THROUGH_FIELD(DXGI1_4_DDI_BASE_FUNCTIONS, pfnTrimResidencySet))
		((DXGI1_4_DDI_BASE_FUNCTIONS *)table)->pfnTrimResidencySet = trim;
}

// Only cached imports belong to the copier. The underlying WDDM allocations
// belong to live resources (including the compositor's), not to the cache.
// Dropping the last local reference may not free the shared backing, so for
// a nonzero budget request release all imports and claim no byte savings.
// At periodic boundaries remember each import's last use. Restart establishes
// a new baseline without evicting anything on account of its age.
static inline BOOL umd_trim_import(const DXGI_DDI_ARG_TRIMRESIDENCYSET *args, ULONG last_used, ULONG *previous)
{
	BOOL idle = args->TrimFlags.PeriodicTrim && *previous == last_used;

	if (args->TrimFlags.PeriodicTrim || args->TrimFlags.RestartPeriodicTrim)
		*previous = last_used;
	return idle || (args->TrimFlags.TrimToBudget && args->NumBytesToTrim);
}

#endif
