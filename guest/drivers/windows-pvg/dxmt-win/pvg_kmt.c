// SPDX-License-Identifier: MIT
//
// The way to ruxnwddm, the WDDM driver: its escapes (ruxnwddm_escape.h),
// carried by D3DKMTEscape on a kernel device this library makes on our
// adapter. The kernel device is the process's handle on the driver: its
// Kosmodrom context and its surfaces go when the device is destroyed, or
// when the process ends.
//
// Our adapter answers ruxnwddm's KOSM_INFO. The few kernel-thunk structures
// needed are declared here from their published layouts, since llvm-mingw
// has no d3dkmthk.h; the functions are gdi32's.

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ruxnwddm_escape.h"
#include "pvg_kmt.h"

typedef LONG NTSTATUS;
typedef UINT D3DKMT_HANDLE;

#define MOST_ADAPTERS		16
#define ESCAPE_DRIVER_PRIVATE	0	// D3DKMT_ESCAPE_DRIVERPRIVATE
#define STATUS_NOT_SUPPORTED_CODE	0xC00000BBu	// the driver keeps no log

typedef struct {
	D3DKMT_HANDLE hAdapter;
	LUID AdapterLuid;
	ULONG NumOfSources;
	BOOL bPrecisePresentRegionsPreferred;
} KMT_ADAPTERINFO;

typedef struct {
	ULONG NumAdapters;
	KMT_ADAPTERINFO *pAdapters;
} KMT_ENUMADAPTERS2;

typedef struct {
	D3DKMT_HANDLE hAdapter;
} KMT_CLOSEADAPTER;

typedef struct {
	union {
		D3DKMT_HANDLE hAdapter;
		VOID *pAdapter;
	};
	UINT Flags;
	D3DKMT_HANDLE hDevice;			// out
	VOID *pCommandBuffer;
	UINT CommandBufferSize;
	VOID *pAllocationList;
	UINT AllocationListSize;
	VOID *pPatchLocationList;
	UINT PatchLocationListSize;
} KMT_CREATEDEVICE;

typedef struct {
	D3DKMT_HANDLE hAdapter;
	D3DKMT_HANDLE hDevice;
	UINT Type;
	UINT Flags;
	VOID *pPrivateDriverData;
	UINT PrivateDriverDataSize;
	D3DKMT_HANDLE hContext;
} KMT_ESCAPE;

typedef NTSTATUS(APIENTRY *ENUMADAPTERS2)(KMT_ENUMADAPTERS2 *);
typedef NTSTATUS(APIENTRY *CLOSEADAPTER)(const KMT_CLOSEADAPTER *);
typedef NTSTATUS(APIENTRY *CREATEDEVICE)(KMT_CREATEDEVICE *);
typedef NTSTATUS(APIENTRY *ESCAPE)(const KMT_ESCAPE *);

static ESCAPE escape_fn;
static D3DKMT_HANDLE adapter, device;
static LUID adapter_luid;

static void fill_header(struct ruxnwddm_escape_header *h, unsigned int command)
{
	h->magic = RUXNWDDM_ESCAPE_MAGIC;
	h->version = RUXNWDDM_ESCAPE_VERSION;
	h->command = command;
	h->status = 0;
}

static BOOL send_escape(D3DKMT_HANDLE on_adapter, D3DKMT_HANDLE on_device, void *data, UINT size,
			NTSTATUS *out_status)
{
	KMT_ESCAPE e;
	NTSTATUS st;

	memset(&e, 0, sizeof(e));
	e.hAdapter = on_adapter;
	e.hDevice = on_device;
	e.Type = ESCAPE_DRIVER_PRIVATE;
	e.pPrivateDriverData = data;
	e.PrivateDriverDataSize = size;
	st = escape_fn(&e);
	if (out_status)
		*out_status = st;
	return st >= 0;
}

// Whether ruxnwddm answers on this adapter.
static BOOL is_ours(D3DKMT_HANDLE candidate, pvg_kmt_log_fn log)
{
	struct ruxnwddm_escape_kosm_info kosm = {0};
	NTSTATUS st;
	char line[128];

	fill_header(&kosm.header, RUXNWDDM_ESCAPE_KOSM_INFO);
	kosm.header.status = STATUS_NOT_SUPPORTED_CODE;
	if (send_escape(candidate, 0, &kosm, sizeof(kosm), &st) && kosm.header.status == 0 &&
	    kosm.header.magic == RUXNWDDM_ESCAPE_MAGIC)
		return TRUE;
	snprintf(line, sizeof(line), "KMT skip adapter %u: KOSM_INFO nt=0x%08lx header=0x%08x",
		 candidate, (ULONG)st, kosm.header.status);
	log(line);
	return FALSE;
}

LUID pvg_kmt_adapter_luid(void)
{
	return adapter_luid;
}

bool pvg_kmt_open(pvg_kmt_log_fn log)
{
	HMODULE gdi;
	ENUMADAPTERS2 enum_fn;
	CLOSEADAPTER close_fn;
	CREATEDEVICE create_fn;
	KMT_ADAPTERINFO adapters[MOST_ADAPTERS];
	KMT_ENUMADAPTERS2 en;
	KMT_CREATEDEVICE create;
	KMT_ADAPTERINFO selected = {0};
	ULONG i;
	NTSTATUS st;
	char line[128];

	if (device)
		return true;
	gdi = LoadLibraryW(L"gdi32.dll");
	if (!gdi) {
		snprintf(line, sizeof(line), "FAILED: LoadLibrary gdi32 error=%lu", GetLastError());
		log(line);
		return false;
	}
	enum_fn = (ENUMADAPTERS2)(void *)GetProcAddress(gdi, "D3DKMTEnumAdapters2");
	close_fn = (CLOSEADAPTER)(void *)GetProcAddress(gdi, "D3DKMTCloseAdapter");
	create_fn = (CREATEDEVICE)(void *)GetProcAddress(gdi, "D3DKMTCreateDevice");
	escape_fn = (ESCAPE)(void *)GetProcAddress(gdi, "D3DKMTEscape");
	if (!enum_fn || !close_fn || !create_fn || !escape_fn) {
		log("FAILED: gdi32 has no kernel thunks");
		goto fail;
	}

	memset(&en, 0, sizeof(en));
	en.NumAdapters = MOST_ADAPTERS;
	en.pAdapters = adapters;
	st = enum_fn(&en);
	if (st < 0 || en.NumAdapters > MOST_ADAPTERS) {
		snprintf(line, sizeof(line), "FAILED: D3DKMTEnumAdapters2 nt=0x%08lx count=%lu",
			 (ULONG)st, en.NumAdapters);
		log(line);
		goto fail;
	}
	for (i = 0; i < en.NumAdapters; i++) {
		if (!selected.hAdapter && is_ours(adapters[i].hAdapter, log)) {
			selected = adapters[i];
			continue;
		}
		KMT_CLOSEADAPTER close = { adapters[i].hAdapter };
		close_fn(&close);
	}
	if (!selected.hAdapter) {
		log("FAILED: no adapter answers ruxnwddm's escapes");
		goto fail;
	}
	memset(&create, 0, sizeof(create));
	create.hAdapter = selected.hAdapter;
	st = create_fn(&create);
	if (st < 0 || !create.hDevice) {
		KMT_CLOSEADAPTER close = { selected.hAdapter };
		close_fn(&close);
		snprintf(line, sizeof(line), "FAILED: D3DKMTCreateDevice adapter=%u nt=0x%08lx device=%u",
			 selected.hAdapter, (ULONG)st, create.hDevice);
		log(line);
		goto fail;
	}
	// The adapter, the device and gdi32 stay for as long as the process does.
	adapter = selected.hAdapter;
	adapter_luid = selected.AdapterLuid;
	device = create.hDevice;
	return true;
fail:
	escape_fn = NULL;
	FreeLibrary(gdi);
	return false;
}

bool pvg_kmt_control(DWORD code, const void *in, DWORD in_size, void *out, DWORD out_size,
		     LONG *status)
{
	DWORD capacity = in_size > out_size ? in_size : out_size;
	struct ruxnwddm_escape_pvg *esc;
	UINT size = (UINT)(sizeof(*esc) + capacity);
	bool ok;

	NTSTATUS kmt_status = 0;

	*status = 0;
	esc = calloc(1, size);
	if (!esc)
		return false;
	fill_header(&esc->header, RUXNWDDM_ESCAPE_PVG);
	esc->code = code;
	esc->in_length = in_size;
	esc->capacity = capacity;
	if (in_size)
		memcpy(esc->data, in, in_size);
	ok = send_escape(adapter, device, esc, size, &kmt_status);
	// The driver's own status, or the graphics kernel's if the escape
	// never reached the driver.
	*status = ok ? (LONG)esc->header.status : (LONG)kmt_status;
	ok = ok && esc->header.status == 0;
	if (ok && out_size)
		memcpy(out, esc->data, esc->out_length < out_size ? esc->out_length : out_size);
	free(esc);
	return ok;
}

bool pvg_kmt_log(const char *text, unsigned length)
{
	struct ruxnwddm_escape_log line;

	// Lines before the adapter is found are dropped, and the sending goes on.
	if (!adapter)
		return true;
	memset(&line, 0, sizeof(line));
	fill_header(&line.header, RUXNWDDM_ESCAPE_LOG);
	if (length > sizeof(line.text))
		length = sizeof(line.text);
	memcpy(line.text, text, length);
	line.length = length;
	if (!send_escape(adapter, 0, &line, sizeof(line), NULL))
		return false;
	return line.header.status != (unsigned int)STATUS_NOT_SUPPORTED_CODE;
}

bool pvg_kmt_kosm_escape(unsigned command, void *buf, unsigned size, LONG *status)
{
	struct ruxnwddm_escape_header *hdr = buf;
	NTSTATUS kmt_status = 0;
	bool ok;

	if (status)
		*status = 0;
	if (!device || !buf || size < sizeof(*hdr))
		return false;
	fill_header(hdr, command);
	ok = send_escape(adapter, device, buf, size, &kmt_status);
	if (status)
		*status = ok ? (LONG)hdr->status : (LONG)kmt_status;
	return ok && hdr->status == 0;
}
