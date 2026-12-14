// SPDX-License-Identifier: MIT
//
// The few helpers ruxnumd.dll needs, since it is built without a C runtime
// (as pvgtest is): memory from the process heap, zeroing and copying.

#include "umd.h"

void *umd_alloc(SIZE_T bytes)
{
	return HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, bytes);
}

void umd_free(void *p)
{
	if (p)
		HeapFree(GetProcessHeap(), 0, p);
}

// Only ordinary UMD data passes through here. Align before writing full
// words, and keep stores volatile so Clang cannot fold memset into itself.
typedef SIZE_T UMD_FILL_WORD __attribute__((may_alias));

void *memset(void *p, int c, size_t n)
{
	UCHAR value = (UCHAR)c;
	volatile UCHAR *b = p;
	SIZE_T pattern = ((SIZE_T)-1 / 255) * value;

#pragma clang loop unroll(disable)
	while (n && !__builtin_is_aligned(b, sizeof(UMD_FILL_WORD))) {
		*b++ = value;
		n--;
	}
	while (n >= sizeof(UMD_FILL_WORD)) {
		*(volatile UMD_FILL_WORD *)b = pattern;
		b += sizeof(UMD_FILL_WORD);
		n -= sizeof(UMD_FILL_WORD);
	}
	while (n--)
		*b++ = value;
	return p;
}

void umd_copy(void *to, const void *from, SIZE_T bytes)
{
	UCHAR *t = to;
	const UCHAR *f = from;

	while (bytes--)
		*t++ = *f++;
}

// Clang may also turn copies into calls to memcpy.
void *memcpy(void *to, const void *from, size_t n)
{
	umd_copy(to, from, n);
	return to;
}

#if defined(_M_IX86)
int _fltused = 0;
unsigned long long __cdecl __udivdi3(unsigned long long a, unsigned long long b);
unsigned long long __stdcall ruxn_aulldiv(unsigned long long a, unsigned long long b) __asm__("__aulldiv");
unsigned long long __stdcall ruxn_aulldiv(unsigned long long a, unsigned long long b)
{
	return __udivdi3(a, b);
}
#endif

BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved)
{
	UNREFERENCED_PARAMETER(instance);
	UNREFERENCED_PARAMETER(reason);
	UNREFERENCED_PARAMETER(reserved);
	return TRUE;
}
