// SPDX-License-Identifier: MIT
//
// d3d9tri: Direct3D 9 triangle and present test routed through Windows
// D3D9On12 onto ruxnwddm's D3D12 driver (OpenAdapter12).

#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d9.h>
#include <stdio.h>
#include <string.h>

#include "../probe_pci_ids.h"

#define W 256
#define H 256
#define CLEAR 64

struct vertex9 {
	float x, y, z, rhw;
	DWORD color;
};

static LRESULT CALLBACK wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
	return DefWindowProcW(hwnd, msg, wp, lp);
}

static void pump_messages(void)
{
	MSG msg;

	while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
		TranslateMessage(&msg);
		DispatchMessageW(&msg);
	}
}

static HRESULT create_device9(IDirect3D9 *d3d, UINT adapter, HWND hwnd,
			      D3DFORMAT fmt, IDirect3DDevice9 **out)
{
	D3DPRESENT_PARAMETERS pp;
	DWORD flags[2] = {
		D3DCREATE_HARDWARE_VERTEXPROCESSING,
		D3DCREATE_SOFTWARE_VERTEXPROCESSING
	};
	HRESULT hr = E_FAIL;
	UINT i;

	for (i = 0; i < 2; i++) {
		memset(&pp, 0, sizeof(pp));
		pp.BackBufferWidth = W;
		pp.BackBufferHeight = H;
		pp.BackBufferFormat = fmt;
		pp.BackBufferCount = 1;
		pp.SwapEffect = D3DSWAPEFFECT_DISCARD;
		pp.hDeviceWindow = hwnd;
		pp.Windowed = TRUE;
		hr = IDirect3D9_CreateDevice(d3d, adapter, D3DDEVTYPE_HAL, hwnd,
					     flags[i], &pp, out);
		if (SUCCEEDED(hr))
			return hr;
	}
	return hr;
}

static int draw_triangle(IDirect3DDevice9 *dev)
{
	static const struct vertex9 verts[3] = {
		{ 128.0f,  32.0f, 0.5f, 1.0f, 0xffff0000u },
		{ 224.0f, 224.0f, 0.5f, 1.0f, 0xff00ff00u },
		{  32.0f, 224.0f, 0.5f, 1.0f, 0xff0000ffu },
	};
	HRESULT hr;

	hr = IDirect3DDevice9_Clear(dev, 0, NULL, D3DCLEAR_TARGET,
				    D3DCOLOR_XRGB(CLEAR, CLEAR, CLEAR), 1.0f, 0);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: Clear failed: 0x%08lx\n", (unsigned long)hr);
		return 1;
	}
	hr = IDirect3DDevice9_BeginScene(dev);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: BeginScene failed: 0x%08lx\n", (unsigned long)hr);
		return 1;
	}
	IDirect3DDevice9_SetRenderState(dev, D3DRS_LIGHTING, FALSE);
	IDirect3DDevice9_SetRenderState(dev, D3DRS_CULLMODE, D3DCULL_NONE);
	IDirect3DDevice9_SetRenderState(dev, D3DRS_ZENABLE, FALSE);
	IDirect3DDevice9_SetFVF(dev, D3DFVF_XYZRHW | D3DFVF_DIFFUSE);
	hr = IDirect3DDevice9_DrawPrimitiveUP(dev, D3DPT_TRIANGLELIST, 1,
					      verts, sizeof(verts[0]));
	IDirect3DDevice9_EndScene(dev);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: DrawPrimitiveUP failed: 0x%08lx\n", (unsigned long)hr);
		return 1;
	}
	return 0;
}

static int verify_backbuffer(IDirect3DDevice9 *dev, D3DFORMAT fmt)
{
	IDirect3DSurface9 *bb = NULL;
	IDirect3DSurface9 *sys = NULL;
	D3DLOCKED_RECT lr;
	HRESULT hr;
	UINT x, y, tri = 0, clr = 0;
	BYTE c0[3] = { 0 }, mid[3] = { 0 };
	int rc = 1;

	hr = IDirect3DDevice9_GetBackBuffer(dev, 0, 0, D3DBACKBUFFER_TYPE_MONO, &bb);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: GetBackBuffer failed: 0x%08lx\n", (unsigned long)hr);
		return 1;
	}
	hr = IDirect3DDevice9_CreateOffscreenPlainSurface(dev, W, H, fmt,
							  D3DPOOL_SYSTEMMEM, &sys, NULL);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: CreateOffscreenPlainSurface failed: 0x%08lx\n",
			(unsigned long)hr);
		goto out;
	}
	hr = IDirect3DDevice9_GetRenderTargetData(dev, bb, sys);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: GetRenderTargetData failed: 0x%08lx\n",
			(unsigned long)hr);
		goto out;
	}
	hr = IDirect3DSurface9_LockRect(sys, &lr, NULL, D3DLOCK_READONLY);
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: LockRect failed: 0x%08lx\n", (unsigned long)hr);
		goto out;
	}
	for (y = 0; y < H; y++) {
		const BYTE *row = (const BYTE *)lr.pBits + (size_t)y * (size_t)lr.Pitch;

		for (x = 0; x < W; x++) {
			const BYTE *px = row + x * 4;

			if (x == 0 && y == 0) {
				c0[0] = px[0];
				c0[1] = px[1];
				c0[2] = px[2];
			}
			if (x == W / 2 && y == H / 2) {
				mid[0] = px[0];
				mid[1] = px[1];
				mid[2] = px[2];
			}
			if (px[0] == CLEAR && px[1] == CLEAR && px[2] == CLEAR)
				clr++;
			else
				tri++;
		}
	}
	IDirect3DSurface9_UnlockRect(sys);
	printf("d3d9tri samples: corner=(%u,%u,%u) center=(%u,%u,%u)\n",
	       c0[2], c0[1], c0[0], mid[2], mid[1], mid[0]);
	printf("d3d9tri pixels: %u triangle, %u clear\n", tri, clr);
	if (c0[0] == CLEAR && c0[1] == CLEAR && c0[2] == CLEAR &&
	    !(mid[0] == CLEAR && mid[1] == CLEAR && mid[2] == CLEAR) &&
	    tri > 10000 && clr > 40000)
		rc = 0;
	else
		fprintf(stderr, "d3d9tri: unexpected pixels\n");
out:
	if (sys)
		IDirect3DSurface9_Release(sys);
	if (bb)
		IDirect3DSurface9_Release(bb);
	return rc;
}

int main(void)
{
	WNDCLASSW wc;
	HWND hwnd = NULL;
	IDirect3D9 *d3d = NULL;
	IDirect3DDevice9 *dev = NULL;
	D3DADAPTER_IDENTIFIER9 aid;
	HMODULE on12;
	WCHAR path[MAX_PATH];
	UINT count, i, chosen = UINT_MAX;
	D3DFORMAT fmt = D3DFMT_X8R8G8B8;
	HRESULT hr;
	int rc = 1;

	memset(&wc, 0, sizeof(wc));
	wc.lpfnWndProc = wndproc;
	wc.hInstance = GetModuleHandleW(NULL);
	wc.lpszClassName = L"d3d9triWnd";
	RegisterClassW(&wc);
	hwnd = CreateWindowExW(0, wc.lpszClassName, L"d3d9tri",
			       WS_OVERLAPPEDWINDOW | WS_VISIBLE,
			       64, 64, W, H, NULL, NULL, wc.hInstance, NULL);
	if (!hwnd) {
		fprintf(stderr, "d3d9tri: CreateWindowExW failed\n");
		return 1;
	}

	d3d = Direct3DCreate9(D3D_SDK_VERSION);
	if (!d3d) {
		fprintf(stderr, "d3d9tri: Direct3DCreate9 failed\n");
		goto out;
	}
	count = IDirect3D9_GetAdapterCount(d3d);
	for (i = 0; i < count; i++) {
		memset(&aid, 0, sizeof(aid));
		if (SUCCEEDED(IDirect3D9_GetAdapterIdentifier(d3d, i, 0, &aid))) {
			printf("d3d9tri adapter %u: ven=0x%04lx dev=0x%04lx %s\n",
			       i, (unsigned long)aid.VendorId, (unsigned long)aid.DeviceId,
			       aid.Description);
			if (chosen == UINT_MAX && ruxn_probe_pci_match(aid.VendorId, aid.DeviceId))
				chosen = i;
		}
	}
	if (chosen == UINT_MAX) {
		fprintf(stderr, "d3d9tri: ruxnwddm adapter (1af4:10f1) not found\n");
		goto out;
	}

	hr = create_device9(d3d, chosen, hwnd, fmt, &dev);
	if (FAILED(hr)) {
		fmt = D3DFMT_A8R8G8B8;
		hr = create_device9(d3d, chosen, hwnd, fmt, &dev);
	}
	if (FAILED(hr)) {
		fprintf(stderr, "d3d9tri: CreateDevice failed: 0x%08lx\n", (unsigned long)hr);
		goto out;
	}

	on12 = GetModuleHandleW(L"d3d9on12.dll");
	if (!on12 || !GetModuleFileNameW(on12, path, MAX_PATH)) {
		fprintf(stderr, "d3d9tri: d3d9on12.dll is not loaded\n");
		goto out;
	}
	printf("d3d9tri: d3d9on12 from %ls\n", path);

	if (draw_triangle(dev))
		goto out;
	if (verify_backbuffer(dev, fmt))
		goto out;

	for (i = 0; i < 10; i++) {
		pump_messages();
		if (draw_triangle(dev))
			goto out;
		hr = IDirect3DDevice9_Present(dev, NULL, NULL, NULL, NULL);
		if (FAILED(hr)) {
			fprintf(stderr, "d3d9tri: Present %u failed: 0x%08lx\n",
				i, (unsigned long)hr);
			goto out;
		}
		Sleep(16);
	}
	printf("d3d9tri: 10 frames presented\n");
	rc = 0;
out:
	if (dev)
		IDirect3DDevice9_Release(dev);
	if (d3d)
		IDirect3D9_Release(d3d);
	if (hwnd)
		DestroyWindow(hwnd);
	return rc;
}
