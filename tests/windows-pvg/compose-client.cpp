// SPDX-License-Identifier: MIT
// Run with tests/windows-pvg/check-driver-sources.sh.
// Exercise the presentation thread's client transform on a host without the Windows SDK.
#ifdef NDEBUG
#error Enable assertions for this test
#endif
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstring>
using HRESULT = int;
using DWORD = unsigned;
using BOOL = int;
using ULONG64 = uint64_t;
using USHORT = uint16_t;
using UINT = unsigned;
struct RECT {
	int left, top, right, bottom;
};
struct POINT {
	int x, y;
};
struct MONITORINFO {
	unsigned cbSize;
	RECT rcMonitor;
};
struct D2D_MATRIX_3X2_F {
	float _11, _12, _21, _22, _31, _32;
};
constexpr int S_OK = 0, S_FALSE = 1, E_HANDLE = -1, GWL_STYLE = 1, WS_CAPTION = 2,
	      MONITOR_DEFAULTTONEAREST = 1;
static bool FAILED(int hr)
{
	return hr < 0;
}
static bool SUCCEEDED(int hr)
{
	return hr >= 0;
}
struct umd_compose {
	int hwnd;
	unsigned width, height;
};
static unsigned owner = 9;
static int style = WS_CAPTION;
static bool iconic = false;
static POINT pos = {458, 184};
static RECT rect = {0, 0, 1003, 711};
static int GetWindowThreadProcessId(int, DWORD *o)
{
	*o = owner;
	return 1;
}
static DWORD GetCurrentProcessId()
{
	return 9;
}
static bool GetClientRect(int, RECT *out)
{
	*out = rect;
	return true;
}
static bool ClientToScreen(int, POINT *out)
{
	*out = pos;
	return true;
}
static bool IsIconic(int)
{
	return iconic;
}
static int MonitorFromWindow(int, int)
{
	return 1;
}
static int GetWindowLongW(int, int)
{
	return style;
}
static bool GetMonitorInfoW(int, MONITORINFO *m)
{
	m->rcMonitor = {0, 0, 1920, 1080};
	return true;
}
static int coverage;
static void umd_log(const char *msg, uint64_t value)
{
	if (strstr(msg, "monitor coverage"))
		coverage = value;
}
struct IDCompositionVisual {
	D2D_MATRIX_3X2_F matrix;
	int result = 0;
	int transforms = 0;
	int SetTransform(D2D_MATRIX_3X2_F in)
	{
		transforms++;
		matrix = in;
		return result;
	}
};
struct IDCompositionDevice {
	int commits = 0, result = 0;
	int Commit()
	{
		commits++;
		return result;
	}
};
#include "umd_compose_client.h"

int main()
{
	umd_compose src = {1, 1003, 711};
	IDCompositionVisual v = {};
	IDCompositionDevice d = {};
	RECT last = {};

	// A non-aligned width must not stretch the image on first use.
	auto fit = [&]() { return fit_client(&src, &v, &d, &last); };
	assert(fit() == S_OK && !coverage && v.matrix._11 == 1 && v.matrix._22 == 1 && d.commits == 1);
	assert(fit() == S_OK && d.commits == 1 && v.transforms == 1);

	// Borderless fullscreen covers the enclosing monitor.
	pos = {0, 0};
	rect = {0, 0, 1920, 1080};
	style = 0;
	assert(fit() == S_OK && coverage && v.matrix._11 == 1920.f / 1003 && v.matrix._22 == 1080.f / 711 &&
	       d.commits == 2);
	iconic = true;
	assert(fit() == S_FALSE && d.commits == 2);
	iconic = false;
	rect.right = 0;
	assert(fit() == S_FALSE && d.commits == 2);
	owner = 11;
	assert(fit() == E_HANDLE);

	// The next frame retries a failed transform or commit.
	owner = 9;
	rect.right = 841;
	rect.bottom = 769;
	v.result = -4;
	assert(fit() == -4 && d.commits == 2 && last.right == 1920);
	v.result = 0;
	d.result = -5;
	assert(fit() == -5 && last.right == 1920);
	d.result = 0;
	assert(fit() == S_OK && !coverage && last.right == 841 && last.bottom == 769);

	// Moving an otherwise unchanged window must not recommit its transform.
	const int calls = d.commits;
	pos = {-841, 20};
	assert(fit() == S_OK && !coverage && last.left == -841 && last.top == 20 && d.commits == calls);
	rect = {0, 0, 320, 240};
	assert(fit() == S_OK && v.matrix._11 == 320.f / 1003 && v.matrix._22 == 240.f / 711 &&
	       d.commits == calls + 1);
	rect = {0, 0, 1003, 711};
	assert(fit() == S_OK && v.matrix._11 == 1 && v.matrix._22 == 1 && d.commits == calls + 2);
	puts("DirectComposition client tests passed");
}
