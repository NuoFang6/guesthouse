// SPDX-License-Identifier: MIT
//
// winemetal's handle table and Foundation's part (retain, release,
// autorelease pools, arrays, strings).

#include "wm_internal.h"

struct object objects[MOST_OBJECTS];
unsigned object_count = 1;   // handle 0 is no object

// Handles given back by objects whose last reference went (release_object),
// used again before new ones.
static obj_handle_t free_handles[MOST_OBJECTS];
static unsigned free_handle_count;
// The innermost autorelease pool of this thread, as Foundation keeps them.
static _Thread_local obj_handle_t current_pool;

// What a program keeps: made by a create it can be told has failed.
static bool kept_kind(enum kind kind)
{
	switch (kind) {
	case K_BUFFER: case K_TEXTURE: case K_LIBRARY: case K_FUNCTION:
	case K_RENDER_PIPELINE: case K_COMPUTE_PIPELINE: case K_DEPTH_STENCIL:
	case K_SAMPLER: case K_HEAP: case K_RESIDENCY_SET:
		return true;
	default:
		return false;
	}
}

obj_handle_t new_object(enum kind kind)
{
	obj_handle_t h;

	if (kept_kind(kind) && object_count - free_handle_count >= MOST_OBJECTS - HANDLES_KEPT_FOR_WORK) {
		pvg_log("FAILED: out of object handles for kept objects (%u in use)",
			object_count - free_handle_count);
		return 0;
	}
	if (free_handle_count) {
		h = free_handles[--free_handle_count];
	} else if (object_count == MOST_OBJECTS) {
		pvg_log("FAILED: out of object handles");
		return 0;
	} else {
		h = object_count++;
	}
	memset(&objects[h], 0, sizeof(objects[h]));
	objects[h].kind = kind;
	objects[h].references = 1;
	return h;
}

struct object *get(obj_handle_t handle, enum kind kind)
{
	if (!handle || handle >= object_count || objects[handle].kind != kind)
		return NULL;
	return &objects[handle];
}


obj_handle_t new_string(const char *text)
{
	obj_handle_t h = new_object(K_STRING);
	size_t n = strlen(text);

	if (!h)
		return 0;
	autorelease(h);
	objects[h].u.string.text = malloc(n + 1);
	if (objects[h].u.string.text)
		memcpy(objects[h].u.string.text, text, n + 1);
	return h;
}

static obj_handle_t new_error(const char *text)
{
	obj_handle_t h = new_string(text);

	if (h)
		objects[h].kind = K_ERROR;
	pvg_log("FAILED: %s", text);
	return h;
}

void set_error(obj_handle_t *out, const char *text)
{
	obj_handle_t h = new_error(text);

	if (out)
		*out = h;
}

// ---------------------------------------------------------------------
// Foundation's part.

void NSObject_retain(obj_handle_t obj)
{
	CALLED();
	if (obj && obj < object_count)
		InterlockedIncrement(&objects[obj].references);
}

static void release_locked(obj_handle_t h);

// An object's last reference has gone: what it holds goes, and its handle
// is used again. What Kosmodrom made leaves the device (wm_kosm_state.c).
static void destroy_object(obj_handle_t h)
{
	struct object *o = &objects[h];
	unsigned i;

	if (o->kind == K_COMMAND_BUFFER || o->kind == K_ENCODER ||
	    ((o->kind == K_BUFFER || o->kind == K_TEXTURE || o->kind == K_HEAP ||
	      o->kind == K_SAMPLER || o->kind == K_DEPTH_STENCIL ||
	      o->kind == K_LIBRARY || o->kind == K_FUNCTION ||
	      o->kind == K_COMPUTE_PIPELINE || o->kind == K_RENDER_PIPELINE ||
	      o->kind == K_EVENT || o->kind == K_FENCE) &&
	     o->u.kosm.subkind != WK_NONE)) {
		obj_handle_t over = wm_kosm_destroy_object(h);

		if (over)
			release_locked(over);
		o->kind = K_FREE;
		free_handles[free_handle_count++] = h;
		return;
	}

	switch (o->kind) {
	case K_STRING:
	case K_ERROR:
		free(o->u.string.text);
		break;
	case K_POOL:
		if (current_pool == h)
			current_pool = o->u.pool.outer;
		for (i = 0; i < o->u.pool.count; i++)
			release_locked(o->u.pool.held[i]);
		free(o->u.pool.held);
		break;
	case K_DEVICE:
	case K_ARRAY:
	case K_QUEUE:
		return;		// the one device, its array and its queues stay
	default:
		break;
	}
	o->kind = K_FREE;
	free_handles[free_handle_count++] = h;
}

static void release_locked(obj_handle_t h)
{
	if (!h || h >= object_count || objects[h].kind == K_FREE)
		return;
	if (--objects[h].references == 0)
		destroy_object(h);
}

void NSObject_release(obj_handle_t obj)
{
	CALLED();
	EnterCriticalSection(&lock);
	release_locked(obj);
	LeaveCriticalSection(&lock);
}

// What Metal hands back autoreleased (command buffers, encoders, strings)
// belongs to the thread's innermost pool, and goes when the pool does.
// With no pool it is kept for good, as Foundation would leak it.
void autorelease(obj_handle_t h)
{
	struct object *p;
	obj_handle_t *held;

	if (!h || !current_pool)
		return;
	p = &objects[current_pool];
	if (p->kind != K_POOL)
		return;
	if (p->u.pool.count == p->u.pool.room) {
		unsigned room = p->u.pool.room ? 2 * p->u.pool.room : 64;

		held = realloc(p->u.pool.held, room * sizeof(*held));
		if (!held)
			return;
		p->u.pool.held = held;
		p->u.pool.room = room;
	}
	p->u.pool.held[p->u.pool.count++] = h;
}

obj_handle_t NSArray_object(obj_handle_t array, uint64_t index)
{
	struct object *a;

	CALLED();
	a = get(array, K_ARRAY);
	return a && index < a->u.array.count ? a->u.array.first + index : 0;
}

uint64_t NSArray_count(obj_handle_t array)
{
	struct object *a;

	CALLED();
	a = get(array, K_ARRAY);
	return a ? a->u.array.count : 0;
}

obj_handle_t NSAutoreleasePool_alloc_init(void)
{
	obj_handle_t h;

	CALLED();
	EnterCriticalSection(&lock);
	h = new_object(K_POOL);
	if (h) {
		objects[h].u.pool.outer = current_pool;
		current_pool = h;
	}
	LeaveCriticalSection(&lock);
	return h;
}

static const char *text_of(obj_handle_t str)
{
	if (!str || str >= object_count)
		return NULL;
	if (objects[str].kind != K_STRING && objects[str].kind != K_ERROR)
		return NULL;
	return objects[str].u.string.text;
}

uint32_t NSString_getCString(obj_handle_t str, char *buffer, uint64_t maxLength, enum WMTStringEncoding encoding)
{
	const char *text = text_of(str);
	size_t n;

	CALLED();
	(void)encoding;
	if (!text || !maxLength)
		return 0;
	n = strlen(text);
	if (n + 1 > maxLength)
		return 0;
	memcpy(buffer, text, n + 1);
	return 1;
}

uint64_t NSString_lengthOfBytesUsingEncoding(obj_handle_t str, enum WMTStringEncoding encoding)
{
	const char *text = text_of(str);

	CALLED();
	(void)encoding;
	return text ? strlen(text) : 0;
}

obj_handle_t NSString_string(const char *data, enum WMTStringEncoding encoding)
{
	obj_handle_t h;

	CALLED();
	(void)encoding;
	EnterCriticalSection(&lock);
	h = new_string(data ? data : "");
	LeaveCriticalSection(&lock);
	return h;
}

obj_handle_t NSString_alloc_init(const char *data, enum WMTStringEncoding encoding)
{
	CALLED();
	return NSString_string(data, encoding);
}

obj_handle_t NSObject_description(obj_handle_t obj)
{
	obj_handle_t h;
	const char *text = text_of(obj);

	CALLED();
	EnterCriticalSection(&lock);
	h = new_string(text ? text : "(an object of winemetal)");
	LeaveCriticalSection(&lock);
	return h;
}
