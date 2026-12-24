// SPDX-License-Identifier: MIT
// Sample vertical blanks on the primary display without changing timer resolution.
// aarch64-w64-mingw32-clang -O2 vblank.c -lgdi32 -luser32 -o vblank.exe
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>

// 64-bit D3DKMT structures for the three gdi32 entry points.
struct open_adapter { HDC dc; UINT adapter; LUID luid; UINT source; };
struct wait_for_vblank { UINT adapter, device, source; };
typedef LONG (WINAPI *thunk)(void *);

static int compare(const void *p, const void *q)
{
	double x = *(const double *)p, y = *(const double *)q;
	return (x > y) - (x < y);
}

int main(void)
{
	HMODULE gdi = LoadLibraryW(L"gdi32.dll");
	thunk open = (thunk)GetProcAddress(gdi, "D3DKMTOpenAdapterFromHdc");
	thunk wait = (thunk)GetProcAddress(gdi, "D3DKMTWaitForVerticalBlankEvent");
	thunk close = (thunk)GetProcAddress(gdi, "D3DKMTCloseAdapter");
	thunk resolution = (thunk)GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtQueryTimerResolution");
	DEVMODEW mode = {.dmSize = sizeof(mode)};
	LARGE_INTEGER freq, prev = {0}, now;
	double times[1500], sum = 0;
	ULONG min, max, tick = 0;
	typedef LONG (WINAPI *query_tick)(ULONG *, ULONG *, ULONG *);
	if (!open || !wait || !close || !EnumDisplaySettingsW(NULL, ENUM_CURRENT_SETTINGS, &mode))
		return 1;
	if (resolution) ((query_tick)resolution)(&min, &max, &tick);
	struct open_adapter a = {.dc = CreateDCW(L"DISPLAY", mode.dmDeviceName, NULL, NULL)};
	if (!a.dc) return 1;
	LONG status = open(&a);
	DeleteDC(a.dc);
	if (status) { printf("open 0x%08lx\n", status); return 1; }
	struct wait_for_vblank vb = {a.adapter, 0, a.source};
	QueryPerformanceFrequency(&freq);
	UINT n = 5 * mode.dmDisplayFrequency;
	if (!n || n > ARRAYSIZE(times)) n = 300;
	for (int i = -10; i < (int)n; i++) {
		status = wait(&vb);
		QueryPerformanceCounter(&now);
		if (status) break;
		if (i >= 0)
			sum += times[i] = 1000. * (now.QuadPart - prev.QuadPart) / freq.QuadPart;
		prev = now;
	}
	close(&a.adapter);
	if (status) { printf("wait 0x%08lx\n", status); return 1; }
	qsort(times, n, sizeof(double), compare);
	printf("%lux%lu@%lu tick %.4f ms n %u measured %.3f Hz mean %.3f ms min/p05/p50/p95/max %.3f %.3f %.3f %.3f %.3f\n",
	       mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency, tick / 10000., n, n * 1000 / sum,
	       sum / n, times[0], times[n/20], times[n/2], times[19*n/20], times[n-1]);
	return 0;
}
