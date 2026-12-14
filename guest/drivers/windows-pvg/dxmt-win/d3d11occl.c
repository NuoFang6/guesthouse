// SPDX-License-Identifier: MIT
//
// d3d11tri's occlusion queries, with the state of its triangle draw (no
// depth test, so every covered pixel passes; the triangle covers `lit`
// pixels, counted from the picture):
//   one query, one draw                    lit, exactly
//   one query, a draw, a copy (which ends the render pass), a draw
//                                          2 * lit, exactly (DXMT gives each
//                                          draw its own result and adds them)
//   33000 queries of one draw each in one frame, past the 32768 results
//   the device writes of one visibility buffer
//                                          lit for those inside it; the
//                                          others lit or "visible" (2^24),
//                                          never less
// Those counts are checked under RUXNUMD_OCCLUSION=real only (the counting
// path); by default the driver answers every query visible, and
// the test checks that every answer is non-zero.

#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>
#include <stdio.h>
#include <string.h>

#include "d3d11occl.h"

#define MANY_QUERIES 33000
#define WINDOW 32768
#define VISIBLE (1ull << 24)

static ID3D11Query *new_query(ID3D11Device *device)
{
	D3D11_QUERY_DESC desc = { D3D11_QUERY_OCCLUSION, 0 };
	ID3D11Query *q = NULL;

	if (FAILED(ID3D11Device_CreateQuery(device, &desc, &q)))
		return NULL;
	return q;
}

// Poll readiness without consuming the answer, then require two identical
// reads. Use different initial bytes so unwritten results cannot pass.
static int visibility_read(ID3D11DeviceContext *context, ID3D11Asynchronous *query, DWORD start,
			   void *answer, UINT size)
{
	const UINT flags = D3D11_ASYNC_GETDATA_DONOTFLUSH;
	UINT64 again = ~0ull;
	HRESULT hr;

	ID3D11DeviceContext_Flush(context);
	while ((hr = ID3D11DeviceContext_GetData(context, query, NULL, 0, flags)) == S_FALSE) {
		if (GetTickCount() - start >= 5000) {
			printf("d3d11tri: visibility readiness timeout\n");
			return 1;
		}
		Sleep(1);
	}
	memset(answer, 0xa5, size);
	if (hr != S_OK || ID3D11DeviceContext_GetData(context, query, answer, size, flags) != S_OK ||
	    ID3D11DeviceContext_GetData(context, query, &again, size, flags) != S_OK ||
	    memcmp(answer, &again, size)) {
		printf("d3d11tri: visibility poll or repeated read failed\n");
		return 1;
	}
	return 0;
}

// The short system probe reuses one count and one predicate. An empty
// query separates positive results so a stale cached answer is observable.
int d3d11_visibility(ID3D11Device *device, ID3D11DeviceContext *context, ID3D11Resource *target,
		     ID3D11Resource *staging, ULONG lit, ULONG clear)
{
	D3D11_QUERY_DESC desc = { D3D11_QUERY_OCCLUSION_PREDICATE, 0 };
	ID3D11Query *count = NULL;
	ID3D11Predicate *pred = NULL;
	char value[8];
	BOOL counted = GetEnvironmentVariableA("RUXNUMD_OCCLUSION", value, sizeof(value)) == 4 &&
		       !lstrcmpiA(value, "real");
	UINT64 samples[3];
	BOOL visible[3];
	DWORD start = GetTickCount();
	UINT i;
	int failed = 1;

	printf("d3d11tri: visibility v=1 mode=%s pixels=%lu lit=%lu clear=%lu\n",
	       counted ? "counted" : "standin", lit + clear, lit, clear);
	if (!lit || !clear)
		goto done;
	count = new_query(device);
	if (!count || FAILED(ID3D11Device_CreatePredicate(device, &desc, &pred)))
		goto done;
	for (i = 0; i < 3; i++) {
		ID3D11DeviceContext_Begin(context, (ID3D11Asynchronous *)count);
		if (i != 1)
			ID3D11DeviceContext_Draw(context, 3, 0);
		if (i == 2) {
			ID3D11DeviceContext_CopyResource(context, staging, target);
			ID3D11DeviceContext_Draw(context, 3, 0);
		}
		ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)count);
		if (visibility_read(context, (ID3D11Asynchronous *)count, start, &samples[i], sizeof(samples[i])))
			goto done;
		ID3D11DeviceContext_Begin(context, (ID3D11Asynchronous *)pred);
		if (i != 1)
			ID3D11DeviceContext_Draw(context, 3, 0);
		ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)pred);
		if (visibility_read(context, (ID3D11Asynchronous *)pred, start, &visible[i], sizeof(visible[i])))
			goto done;
	}
	printf("d3d11tri: visibility one=%llu empty=%llu across=%llu pred_visible=%d pred_empty=%d pred_reuse=%d polls=6 reads=12\n",
	       (unsigned long long)samples[0], (unsigned long long)samples[1], (unsigned long long)samples[2],
	       visible[0], visible[1], visible[2]);
	failed = samples[0] != (counted ? lit : 65536u) || samples[1] != (counted ? 0u : 65536u) ||
		 samples[2] != (counted ? 2 * lit : 65536u) || visible[0] != TRUE ||
		 visible[1] != (counted ? FALSE : TRUE) || visible[2] != TRUE ||
		 FAILED(ID3D11Device_GetDeviceRemovedReason(device));
done:
	if (pred)
		ID3D11Predicate_Release(pred);
	if (count)
		ID3D11Query_Release(count);
	printf("d3d11tri: visibility %s\n", failed ? "FAIL" : "PASS");
	return failed;
}

static UINT64 result(ID3D11DeviceContext *context, ID3D11Query *q)
{
	UINT64 samples = 0;
	HRESULT hr;
	DWORD start = GetTickCount();

	while ((hr = ID3D11DeviceContext_GetData(context, (ID3D11Asynchronous *)q, &samples, sizeof(samples), 0)) == S_FALSE) {
		if (GetTickCount() - start > 10000)
			return ~0ull;
		SwitchToThread();
	}
	return SUCCEEDED(hr) ? samples : ~0ull;
}

int d3d11_occlusion(ID3D11Device *device, ID3D11DeviceContext *context, ID3D11Resource *target,
		    ID3D11Resource *staging, unsigned long lit)
{
	static ID3D11Query *many[MANY_QUERIES];
	ID3D11Query *one = new_query(device), *across = new_query(device);
	UINT64 got_one, got_across, inside_first, inside_last, past_first, past_last;
	int i, failed;

	if (!one || !across) {
		printf("d3d11tri occlusion: CreateQuery failed\n");
		return 1;
	}
	ID3D11DeviceContext_Begin(context, (ID3D11Asynchronous *)one);
	ID3D11DeviceContext_Draw(context, 3, 0);
	ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)one);

	ID3D11DeviceContext_Begin(context, (ID3D11Asynchronous *)across);
	ID3D11DeviceContext_Draw(context, 3, 0);
	ID3D11DeviceContext_CopyResource(context, staging, target);
	ID3D11DeviceContext_Draw(context, 3, 0);
	ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)across);

	for (i = 0; i < MANY_QUERIES; i++) {
		many[i] = new_query(device);
		if (!many[i]) {
			printf("d3d11tri occlusion: CreateQuery %d failed\n", i);
			return 1;
		}
		ID3D11DeviceContext_Begin(context, (ID3D11Asynchronous *)many[i]);
		ID3D11DeviceContext_Draw(context, 3, 0);
		ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)many[i]);
	}
	ID3D11DeviceContext_Flush(context);

	got_one = result(context, one);
	got_across = result(context, across);
	inside_first = result(context, many[0]);
	inside_last = result(context, many[WINDOW - 3]);
	past_first = result(context, many[WINDOW]);
	past_last = result(context, many[MANY_QUERIES - 1]);
	printf("d3d11tri occlusion: one draw %llu (want %lu), over two passes %llu (want %lu), of %d queries: "
	       "#0 %llu #%d %llu, past the window #%d %llu #%d %llu (want %lu or at least %llu)\n",
	       (unsigned long long)got_one, lit, (unsigned long long)got_across, 2 * lit, MANY_QUERIES,
	       (unsigned long long)inside_first, WINDOW - 3, (unsigned long long)inside_last, WINDOW,
	       (unsigned long long)past_first, MANY_QUERIES - 1, (unsigned long long)past_last, lit,
	       (unsigned long long)VISIBLE);
	{
		char value[8];
		DWORD n = GetEnvironmentVariableA("RUXNUMD_OCCLUSION", value, sizeof(value));
		BOOL counted = n == 4 && !lstrcmpiA(value, "real");

		if (!counted) {
			failed = !got_one || got_one == ~0ull || !got_across || !inside_first || !inside_last ||
				 !past_first || !past_last;
			printf("d3d11tri occlusion: the stand-in, every answer visible: %s\n", failed ? "NO" : "yes");
			goto done;
		}
	}
	{
		failed = got_one != lit || got_across != 2 * (UINT64)lit || inside_first != lit || inside_last != lit ||
			 (past_first != lit && (past_first < VISIBLE || past_first == ~0ull)) ||
			 (past_last != lit && (past_last < VISIBLE || past_last == ~0ull));
	}
done:
	for (i = 0; i < MANY_QUERIES; i++)
		ID3D11Query_Release(many[i]);
	ID3D11Query_Release(one);
	ID3D11Query_Release(across);
	return failed;
}

// Which formats take a typed UAV, as the runtime exposes them (an answer,
// not a pass or fail: B8G8R8A8_UNORM is what Unreal's D3D11 renderer needs
// and the runtime refused at feature level 11_0).
void d3d11_uav_formats(ID3D11Device *device)
{
	static const DXGI_FORMAT formats[] = {
		DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
		DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R11G11B10_FLOAT,
		DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8_UNORM,
	};
	unsigned i;

	printf("d3d11tri typed UAVs (format: support, view hr):");
	for (i = 0; i < sizeof(formats) / sizeof(formats[0]); i++) {
		D3D11_TEXTURE2D_DESC desc = { 4, 4, 1, 1, formats[i], { 1, 0 }, D3D11_USAGE_DEFAULT,
					      D3D11_BIND_UNORDERED_ACCESS, 0, 0 };
		D3D11_UNORDERED_ACCESS_VIEW_DESC uav;
		ID3D11Texture2D *tex = NULL;
		ID3D11UnorderedAccessView *view = NULL;
		UINT support = 0;
		HRESULT hr;

		ID3D11Device_CheckFormatSupport(device, formats[i], &support);
		hr = ID3D11Device_CreateTexture2D(device, &desc, NULL, &tex);
		if (SUCCEEDED(hr)) {
			ZeroMemory(&uav, sizeof(uav));
			uav.Format = formats[i];
			uav.ViewDimension = D3D11_UAV_DIMENSION_TEXTURE2D;
			hr = ID3D11Device_CreateUnorderedAccessView(device, (ID3D11Resource *)tex, &uav, &view);
		}
		printf(" %d:%d,%08lx", formats[i], !!(support & D3D11_FORMAT_SUPPORT_TYPED_UNORDERED_ACCESS_VIEW),
		       (unsigned long)hr);
		if (view)
			ID3D11UnorderedAccessView_Release(view);
		if (tex)
			ID3D11Texture2D_Release(tex);
	}
	printf("\n");
}
