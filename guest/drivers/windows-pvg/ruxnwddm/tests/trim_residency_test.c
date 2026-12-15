// SPDX-License-Identifier: MIT
// From ruxnwddm, run cc -std=c11 tests/trim_residency_test.c -o /tmp/trim-test && /tmp/trim-test

#include <assert.h>
#include <stddef.h>
#include <stdint.h>

// Stand in for the SDK types used by the shared D3D11 and D3D12 helpers.
typedef int BOOL, HRESULT;
typedef uint32_t ULONG;
typedef size_t SIZE_T;
#define APIENTRY
#define RTL_SIZEOF_THROUGH_FIELD(t, f) (offsetof(t, f) + sizeof(((t *)0)->f))
typedef struct {
	struct {
		BOOL PeriodicTrim, RestartPeriodicTrim, TrimToBudget;
	} TrimFlags;
	uint64_t NumBytesToTrim;
} DXGI_DDI_ARG_TRIMRESIDENCYSET;
typedef struct {
	void (*earlier[18])(void);
	HRESULT (*pfnTrimResidencySet)(DXGI_DDI_ARG_TRIMRESIDENCYSET *);
	void (*later)(void);
} DXGI1_4_DDI_BASE_FUNCTIONS;

#include "../umd_trim.h"

static HRESULT callback(DXGI_DDI_ARG_TRIMRESIDENCYSET *args)
{
	return args != NULL;
}

int main(void)
{
	DXGI1_4_DDI_BASE_FUNCTIONS table = {0};
	SIZE_T bytes = RTL_SIZEOF_THROUGH_FIELD(DXGI1_4_DDI_BASE_FUNCTIONS, pfnTrimResidencySet);
	DXGI_DDI_ARG_TRIMRESIDENCYSET args = {0};
	ULONG previous = 0;

	umd_install_trim(&table, sizeof(table.earlier), callback);
	assert(!table.pfnTrimResidencySet);
	umd_install_trim(&table, bytes - 1, callback);
	assert(!table.pfnTrimResidencySet);
	umd_install_trim(&table, bytes, callback);
	assert(table.pfnTrimResidencySet == callback && !table.later);

	args.TrimFlags.PeriodicTrim = 1;
	assert(!umd_trim_import(&args, 7, &previous) && previous == 7);
	assert(!umd_trim_import(&args, 8, &previous) && previous == 8);
	assert(umd_trim_import(&args, 8, &previous));

	args.TrimFlags.PeriodicTrim = 0;
	args.TrimFlags.RestartPeriodicTrim = 1;
	assert(!umd_trim_import(&args, 9, &previous) && previous == 9);
	assert(!umd_trim_import(&args, 9, &previous));

	args.TrimFlags.RestartPeriodicTrim = 0;
	args.NumBytesToTrim = UINT64_C(1) << 34;
	assert(!umd_trim_import(&args, 10, &previous) && previous == 9);
	args.TrimFlags.TrimToBudget = 1;
	assert(umd_trim_import(&args, 10, &previous) && previous == 9);
	args.NumBytesToTrim = 0;
	assert(!umd_trim_import(&args, 10, &previous));
	return 0;
}
