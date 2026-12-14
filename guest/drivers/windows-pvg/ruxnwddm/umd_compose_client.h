// SPDX-License-Identifier: MIT
#ifndef UMD_COMPOSE_CLIENT_H
#define UMD_COMPOSE_CLIENT_H

// Window size, swap chain dimensions and aligned surface pitch are
// independent. Scale only the visual if the application keeps its old
// backbuffer during a resize. A new backbuffer starts a new visual.
static HRESULT fit_client(umd_compose *c, IDCompositionVisual *visual, IDCompositionDevice *compositor,
			  RECT *last)
{
	RECT client;
	POINT origin = {};
	DWORD owner = 0;
	if (!GetWindowThreadProcessId(c->hwnd, &owner) || owner != GetCurrentProcessId() ||
	    !GetClientRect(c->hwnd, &client) || !ClientToScreen(c->hwnd, &origin))
		return E_HANDLE;
	if (!client.right || !client.bottom || IsIconic(c->hwnd))
		return S_FALSE;
	if (client.right == last->right && client.bottom == last->bottom &&
	    origin.x == last->left && origin.y == last->top)
		return S_OK;
	if (client.right != last->right || client.bottom != last->bottom) {
		D2D_MATRIX_3X2_F scale = {};
		scale._11 = (float)client.right / c->width;
		scale._22 = (float)client.bottom / c->height;
		HRESULT hr = visual->SetTransform(scale);
		if (SUCCEEDED(hr))
			hr = compositor->Commit();
		if (FAILED(hr))
			return hr;
	}
	MONITORINFO info = {};
	info.cbSize = sizeof(info);
	const RECT &m = info.rcMonitor;
	BOOL covers = GetMonitorInfoW(MonitorFromWindow(c->hwnd, MONITOR_DEFAULTTONEAREST), &info) &&
		      origin.x == m.left && origin.y == m.top && origin.x + client.right == m.right &&
		      origin.y + client.bottom == m.bottom && !(GetWindowLongW(c->hwnd, GWL_STYLE) & WS_CAPTION);
	umd_log("compose: client x,y,width,height", (ULONG64)(USHORT)origin.x << 48 |
		(ULONG64)(USHORT)origin.y << 32 | (ULONG64)client.right << 16 | (USHORT)client.bottom);
	umd_log("compose: monitor coverage", covers);
	*last = { origin.x, origin.y, client.right, client.bottom };
	return S_OK;
}

#endif
