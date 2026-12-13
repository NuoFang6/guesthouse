// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Clients, and the escape that carries the surface controls to them.
//
// The adapter has no handle of its own to open, so a program reaches its
// surfaces through D3DKMTEscape on a kernel device it made on our adapter:
// the escape's private data is a header, the control's code and its input,
// and the driver writes the control's output back into the same buffer
// (ruxnpvg_ioctl.h has the controls and their structures).
//
// Escapes come at PASSIVE_LEVEL in the caller's thread, so a surface is
// mapped into the process that asked. A client belongs to the process that
// made its kernel device, and only that process may use it. The device's
// end, which the graphics kernel brings about when the program closes it or
// exits, is the client's end: its surfaces are let go, and the maker's are
// unmapped.
//
// Any process may make surfaces: this is what a GPU driver offers every
// program. What is drawn into them and when they are shown goes through
// Kosmodrom (pvg_kosm_ctx.c) and the graphics kernel's flips (flip.c).

#include "pvg.h"

#define POOL_TAG_CLIENT		'lxur'
#define POOL_TAG_ESCAPE		'exur'

// The longest input a control takes.
#define MAX_INPUT		sizeof(struct ruxnpvg_bo_create)

void pvg_init(RUXNWDDM_PVG *pvg, RUXNWDDM_ADAPTER *a)
{
	pvg->adapter = a;
	InitializeListHead(&pvg->clients);
	ruxnwddm_lock_init(&pvg->clients_lock);
	InitializeListHead(&pvg->exported);
	ruxnwddm_lock_init(&pvg->surfaces_lock);
	pvg->powered = 0;
	pvg_cursor_init(pvg);
}

// At adapter start: the display's client is made.
NTSTATUS pvg_start(RUXNWDDM_PVG *pvg)
{
	if (!pvg->cursor.staging)
		return STATUS_INSUFFICIENT_RESOURCES;
	if (!pvg->display_client)
		pvg->display_client = pvg_client_create(pvg, FALSE);
	if (!pvg->display_client)
		return STATUS_INSUFFICIENT_RESOURCES;
	pvg_power_up(pvg);
	return STATUS_SUCCESS;
}

void pvg_power_up(RUXNWDDM_PVG *pvg)
{
	InterlockedIncrement64(&pvg->power_ups);
	InterlockedExchange(&pvg->powered, 1);
}

// The clients only own locked memory and export tokens. Their handles stay
// usable when the helper registers the surfaces anew.
void pvg_power_down(RUXNWDDM_PVG *pvg)
{
	InterlockedExchange(&pvg->powered, 0);
	InterlockedIncrement64(&pvg->power_downs);
}

ULONG64 pvg_open_clients(RUXNWDDM_PVG *pvg)
{
	PLIST_ENTRY link;
	ULONG64 count = 0;

	ruxnwddm_lock(&pvg->clients_lock);
	for (link = pvg->clients.Flink; link != &pvg->clients; link = link->Flink)
		count++;
	ruxnwddm_unlock(&pvg->clients_lock);
	return count;
}

// In the maker's context, for a program's client; with own_process FALSE
// for the display's, which belongs to no process.
RUXNWDDM_CLIENT *pvg_client_create(RUXNWDDM_PVG *pvg, BOOLEAN own_process)
{
	RUXNWDDM_CLIENT *client;

	client = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*client), POOL_TAG_CLIENT);
	if (!client)
		return NULL;
	client->pvg = pvg;
	ruxnwddm_lock_init(&client->lock);
	if (own_process) {
		client->process = PsGetCurrentProcess();
		ObReferenceObject(client->process);
	}
	ruxnwddm_lock(&pvg->clients_lock);
	InsertTailList(&pvg->clients, &client->link);
	client->listed = TRUE;
	ruxnwddm_unlock(&pvg->clients_lock);
	return client;
}

// The client's end: its surfaces are let go. Mappings are undone only in
// the maker's process; outside it the memory is left allocated (counted as
// kept) rather than freed under a live mapping.
void pvg_client_close(RUXNWDDM_CLIENT *client)
{
	RUXNWDDM_PVG *pvg = client->pvg;
	ULONG i;

	if (client->listed) {
		ruxnwddm_lock(&pvg->clients_lock);
		RemoveEntryList(&client->link);
		client->listed = FALSE;
		ruxnwddm_unlock(&pvg->clients_lock);
	}

	ruxnwddm_lock(&client->lock);
	for (i = 0; i < client->surface_count; i++) {
		if (client->surfaces[i])
			pvg_surface_release(client, client->surfaces[i]);
		client->surfaces[i] = NULL;
	}
	client->surface_count = 0;
	ruxnwddm_unlock(&client->lock);

	if (client->process)
		ObDereferenceObject(client->process);
	ExFreePoolWithTag(client, POOL_TAG_CLIENT);
}

static NTSTATUS get_param(struct ruxnpvg_get_param *args)
{
	if (args->pad)
		return STATUS_INVALID_PARAMETER;
	switch (args->param) {
	case RUXNPVG_PARAM_UAPI_VERSION:
		args->value = RUXNPVG_UAPI_VERSION;
		break;
	case RUXNPVG_PARAM_PITCH_ALIGN:
		args->value = 16;
		break;
	default:
		return STATUS_INVALID_PARAMETER;
	}
	return STATUS_SUCCESS;
}

static struct pvg_surface *client_surface(RUXNWDDM_CLIENT *client, ULONG handle)
{
	if (!handle || handle > client->surface_count)
		return NULL;
	return client->surfaces[handle - 1];
}

// The first free surface handle of the client: a hole a destroyed surface
// left, or the next one at the end; 0 if all are taken. A program that
// makes and drops surfaces all day, as the compositor does, would
// otherwise run out (runs rn53, rn55: dwm's imports failed with
// STATUS_INSUFFICIENT_RESOURCES and windows lost their pictures).
static ULONG free_surface_handle(RUXNWDDM_CLIENT *client)
{
	ULONG i;

	for (i = 0; i < client->surface_count; i++)
		if (!client->surfaces[i])
			return i + 1;
	return client->surface_count < RUXNPVG_MAX_SURFACES ? client->surface_count + 1 : 0;
}

static void put_surface(RUXNWDDM_CLIENT *client, ULONG handle, struct pvg_surface *surface)
{
	client->surfaces[handle - 1] = surface;
	if (handle > client->surface_count)
		client->surface_count = handle;
}

// Makes a surface and maps it into the caller, unless the caller asks that
// only the GPU reach it. In the caller's context.
static NTSTATUS surface_create(RUXNWDDM_CLIENT *client, struct ruxnpvg_bo_create *args)
{
	RUXNWDDM_PVG *pvg = client->pvg;
	struct pvg_surface *surface;
	ULONG storage = args->flags & (RUXNPVG_BO_RGBA16F | RUXNPVG_BO_RGB10A2 | RUXNPVG_BO_BGR10A2);
	ULONG format = PVG_FORMAT_BGRA;
	ULONG handle;
	NTSTATUS status;

	if (args->pad || (args->flags & ~(RUXNPVG_BO_SURFACE | RUXNPVG_BO_NO_CPU | RUXNPVG_BO_RGBA16F |
					  RUXNPVG_BO_RGB10A2 | RUXNPVG_BO_BGR10A2)))
		return STATUS_INVALID_PARAMETER;
	// Only surfaces are made here; other memory a program shares with the
	// device is a Kosmodrom region (pvg_kosm_ctx.c).
	if (!(args->flags & RUXNPVG_BO_SURFACE))
		return STATUS_NOT_SUPPORTED;
	switch (storage) {
	case 0: break;
	case RUXNPVG_BO_RGBA16F: format = PVG_FORMAT_RGHA; break;
	case RUXNPVG_BO_RGB10A2: format = PVG_FORMAT_RGB10; break;
	case RUXNPVG_BO_BGR10A2: format = PVG_FORMAT_BGR10; break;
	default: return STATUS_INVALID_PARAMETER;
	}

	if (!pvg->powered)
		return STATUS_DEVICE_NOT_READY;
	handle = free_surface_handle(client);
	if (!handle)
		return STATUS_INSUFFICIENT_RESOURCES;
	status = pvg_surface_create(client, args->width, args->height,
				    format, format == PVG_FORMAT_RGHA ? 8u : 4u, &surface);
	if (!NT_SUCCESS(status))
		return status;
	if (!(args->flags & RUXNPVG_BO_NO_CPU)) {
		status = pvg_surface_map_user(surface);
		if (!NT_SUCCESS(status)) {
			pvg_surface_release(client, surface);
			return status;
		}
	}
	put_surface(client, handle, surface);

	args->handle = handle;
	args->size = surface->bytes;
	args->pitch = surface->pitch;
	args->address = 0;
	args->user_address = (ULONG64)(ULONG_PTR)surface->user;
	return STATUS_SUCCESS;
}

// A control's input is its structure exactly; one that answers writes the
// same structure back.
static NTSTATUS dispatch(RUXNWDDM_CLIENT *client, ULONG code, UCHAR *in, SIZE_T in_length,
			 PVOID out, SIZE_T out_length, ULONG_PTR *returned)
{
	switch (code) {
	case RUXNPVG_IOCTL_GET_PARAM: {
		struct ruxnpvg_get_param *args = (PVOID)in;
		NTSTATUS status;

		if (in_length != sizeof(*args) || out_length < sizeof(*args))
			return STATUS_INVALID_PARAMETER;
		status = get_param(args);
		if (NT_SUCCESS(status)) {
			RtlCopyMemory(out, args, sizeof(*args));
			*returned = sizeof(*args);
		}
		return status;
	}
	case RUXNPVG_IOCTL_BO_CREATE: {
		struct ruxnpvg_bo_create *args = (PVOID)in;
		NTSTATUS status;

		if (in_length != sizeof(*args) || out_length < sizeof(*args))
			return STATUS_INVALID_PARAMETER;
		status = surface_create(client, args);
		if (NT_SUCCESS(status)) {
			RtlCopyMemory(out, args, sizeof(*args));
			*returned = sizeof(*args);
		}
		return status;
	}
	case RUXNPVG_IOCTL_SURFACE_DESTROY: {
		struct ruxnpvg_surface_handle *args = (PVOID)in;
		struct pvg_surface *surface;

		if (in_length != sizeof(*args) || args->pad)
			return STATUS_INVALID_PARAMETER;
		surface = client_surface(client, args->handle);
		if (!surface)
			return STATUS_NOT_FOUND;
		client->surfaces[args->handle - 1] = NULL;
		pvg_surface_release(client, surface);
		return STATUS_SUCCESS;
	}
	case RUXNPVG_IOCTL_SURFACE_EXPORT: {
		struct ruxnpvg_surface_export *args = (PVOID)in;
		struct pvg_surface *surface;
		NTSTATUS status;

		if (in_length != sizeof(*args) || out_length < sizeof(*args) || args->pad)
			return STATUS_INVALID_PARAMETER;
		surface = client_surface(client, args->handle);
		if (!surface)
			return STATUS_NOT_FOUND;
		status = pvg_surface_export(client, surface, &args->token);
		if (NT_SUCCESS(status)) {
			RtlCopyMemory(out, args, sizeof(*args));
			*returned = sizeof(*args);
		}
		return status;
	}
	case RUXNPVG_IOCTL_SURFACE_IMPORT: {
		struct ruxnpvg_surface_import *args = (PVOID)in;
		struct pvg_surface *surface;
		NTSTATUS status;
		ULONG handle;

		if (in_length != sizeof(*args) || out_length < sizeof(*args))
			return STATUS_INVALID_PARAMETER;
		if (!client->pvg->powered)
			return STATUS_DEVICE_NOT_READY;
		handle = free_surface_handle(client);
		if (!handle)
			return STATUS_INSUFFICIENT_RESOURCES;
		status = pvg_surface_import(client, args->token, &surface);
		if (!NT_SUCCESS(status))
			return status;
		put_surface(client, handle, surface);
		args->handle = handle;
		args->width = surface->width;
		args->height = surface->height;
		args->pitch = surface->pitch;
		args->size = surface->bytes;
		RtlCopyMemory(out, args, sizeof(*args));
		*returned = sizeof(*args);
		return STATUS_SUCCESS;
	}
	default:
		return STATUS_NOT_SUPPORTED;
	}
}

// A surface control in an escape on a kernel device. *client_slot is the
// device's client, made here the first time. The header has been checked
// by escape.c; the rest is checked here before anything is read.
NTSTATUS pvg_escape(RUXNWDDM_PVG *pvg, RUXNWDDM_CLIENT **client_slot, void *data, UINT size)
{
	struct ruxnwddm_escape_pvg *esc = data;
	RUXNWDDM_CLIENT *client;
	ULONG_PTR returned = 0;
	UCHAR *in;
	NTSTATUS status;
	// Each of these is read once, and what is checked is what is used.
	ULONG in_length, capacity, code;

	if (size < sizeof(*esc))
		return STATUS_INVALID_PARAMETER;
	in_length = esc->in_length;
	capacity = esc->capacity;
	code = esc->code;
	if (capacity != size - sizeof(*esc) || in_length > capacity || in_length > MAX_INPUT)
		return STATUS_INVALID_PARAMETER;
	esc->out_length = 0;
	if (!client_slot)
		return STATUS_INVALID_DEVICE_REQUEST;	// a client needs a kernel device

	client = *client_slot;
	if (!client) {
		client = pvg_client_create(pvg, TRUE);
		if (!client)
			return STATUS_INSUFFICIENT_RESOURCES;
		// Two threads of one program may race here; the loser's goes.
		if (InterlockedCompareExchangePointer((PVOID volatile *)client_slot, client, NULL)) {
			pvg_client_close(client);
			client = *client_slot;
		}
	}
	// Memory is mapped into the maker only, and undone there.
	if (PsGetCurrentProcess() != client->process)
		return STATUS_ACCESS_DENIED;

	// The input is copied before anything is written: the output goes
	// into the same buffer.
	in = ExAllocatePool2(POOL_FLAG_NON_PAGED, in_length ? in_length : 1,
			     POOL_TAG_ESCAPE);
	if (!in)
		return STATUS_INSUFFICIENT_RESOURCES;
	RtlCopyMemory(in, esc->data, in_length);
	ruxnwddm_lock(&client->lock);
	status = dispatch(client, code, in, in_length, esc->data, capacity, &returned);
	ruxnwddm_unlock(&client->lock);
	ExFreePoolWithTag(in, POOL_TAG_ESCAPE);
	esc->out_length = (unsigned int)returned;
	return status;
}
