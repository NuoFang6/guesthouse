// SPDX-License-Identifier: MIT
//
// winemetal.dll over Kosmodrom: the library DXMT's Direct3D side calls for
// Metal (winemetal.h), answered with Kosmodrom's records (wm_kosm*.c)
// instead of Wine's calls into macOS. This file has the log, the device and
// what DXMT asks of it; a function of winemetal.h that no file here answers
// is a stub (stubs.c, made by gen_stubs.py) that logs its name and fails.
//
// Shaders: DXMT's airconv, built for Windows and linked in, turns DXBC into
// libraries for the device inside the guest (wm_shader.c). The process
// reaches ruxnwddm, the WDDM driver, by escapes (pvg_kmt.c).
//
// Every function logs its name the first time it is called, to
// winemetal-pvg.log beside the DLL, so a run shows what DXMT really calls.

#include "wm_internal.h"

CRITICAL_SECTION lock;

// ---------------------------------------------------------------------
// The log.

static HANDLE log_file = INVALID_HANDLE_VALUE;
static bool to_stderr = true;	// the test programs' own console
// Inside the user-mode driver with no log file (a sandboxed process, such as
// Edge's GPU process, may not write C:\ruxnlog): each line goes to the
// kernel driver, which keeps it while Parameters\SandboxLog is 1 (klog.c).
static bool to_kernel;

// Failures said on this thread since the user-mode driver last asked
// (RuxnTakeFailures): a create in DXMT that winemetal could not make (out
// of object numbers or memory, a refused placement) must fail to the
// program, not hand it a resource with nothing behind it (run rn80: past
// 1,024 objects the program got a target that drew nowhere).
static _Thread_local unsigned failures;

__declspec(dllexport) unsigned WINAPI RuxnTakeFailures(void)
{
	unsigned n = failures;

	failures = 0;
	return n;
}

// Work lost for a reason of winemetal's own (no handle, no number, no
// memory, a command buffer it could not build): a FAILED line of those
// kinds (lost_work_lines) said while no create is under way
// (RuxnCreating), so no program call can return it. The user-mode driver asks RuxnWorkLost at each present, flush and
// map and then reports the device removed, so the program stops or makes
// its device again instead of showing pictures that were never drawn (run
// rn83: the handle table full, frames drew nothing, a wrong colour read
// back). A submit the device refused (STATUS_DEVICE_DATA_ERROR) is not
// counted here: it has its own handling.
static _Thread_local bool creating;
static volatile LONG work_lost;

// The FAILED lines that mean work is lost: a table ran out, or a command
// buffer could not be built or sent. Not an answer such as a view format
// the device does not take (run rn87: Edge's view of format 860420, made
// by DXMT at a draw, was counted, and the device it reported removed left
// Edge's WebGL white).
static const char *const lost_work_lines[] = {
	"out of object", "no buffer object", "control bo_create", "control object_create",
	"commandBuffer", "encoder", "command buffer", "segments", "too many events", "too big",
	"commit with",
};

static bool means_lost_work(const char *line)
{
	unsigned i;

	for (i = 0; i < sizeof(lost_work_lines) / sizeof(lost_work_lines[0]); i++) {
		if (strstr(line, lost_work_lines[i]))
			return true;
	}
	return false;
}

__declspec(dllexport) void WINAPI RuxnCreating(BOOL on)
{
	creating = on != FALSE;
}

__declspec(dllexport) unsigned WINAPI RuxnWorkLost(void)
{
	return (unsigned)work_lost;
}

void pvg_log(const char *format, ...)
{
	char line[512];
	va_list args;
	DWORD written;
	int n;

	bool lost = false;

	va_start(args, format);
	n = vsnprintf(line, sizeof(line) - 2, format, args);
	va_end(args);
	if (n < 0)
		return;
	if (!strncmp(format, "FAILED", 6)) {
		failures++;
		lost = !creating && means_lost_work(line) && !strstr(line, "status 0xc000009c") &&
		       InterlockedIncrement(&work_lost) == 1;
	}
	if (n > (int)sizeof(line) - 3)
		n = sizeof(line) - 3;
	// A failure goes to the user-mode driver's log too, which runs collect
	// (inside a game this log goes to the kernel): the first 256, then
	// every 256th.
	if (!strncmp(format, "FAILED", 6) && wm_tracing()) {
		line[n] = 0;
		wm_trace_say("failed", line);
	} else if (!strncmp(format, "FAILED", 6)) {
		static volatile LONG said;
		LONG count = InterlockedIncrement(&said);

		if (count <= 256 || !(count % 256)) {
			line[n] = 0;
			wm_umd_line(line);
		}
	}
	line[n++] = '\r';
	line[n++] = '\n';
	if (log_file != INVALID_HANDLE_VALUE)
		WriteFile(log_file, line, (DWORD)n, &written, NULL);
	if (to_stderr)
		WriteFile(GetStdHandle(STD_ERROR_HANDLE), line, (DWORD)n, &written, NULL);
	if (to_kernel && log_file == INVALID_HANDLE_VALUE && !pvg_kmt_log(line, (unsigned)n - 2))
		to_kernel = false;
	if (lost)
		pvg_log("work lost: the first in this process (the line above); the device is reported removed");
}

// Beside the DLL, or, when it is loaded from the driver store (inside
// ruxnwddm's user-mode driver, where nothing can be written beside it), in
// the lab's folder C:\ruxnlog as wm-PID.log, if that folder exists.
static void open_log(HINSTANCE self)
{
	WCHAR path[MAX_PATH];
	DWORD n = GetModuleFileNameW(self, path, MAX_PATH - 20);
	WCHAR *slash;

	if (!n || n >= MAX_PATH - 20)
		return;
	// Inside the user-mode driver the program's console is not ours to
	// write to (run rn16: spin's window filled with our lines).
	if (wcsstr(path, L"DriverStore")) {
		to_stderr = false;
		to_kernel = true;
#ifdef RUXN_LAB_LOG
		if (GetFileAttributesW(L"C:\\ruxnlog") == INVALID_FILE_ATTRIBUTES)
			return;
		swprintf(path, MAX_PATH, L"C:\\ruxnlog\\wm-%lu.log", GetCurrentProcessId());
		// Written through, so that a guest ended at once after a GPU
		// fault still has the lines on its disk (run rn79 lost them).
		// Added to, not begun again: a process that makes its device
		// again loads winemetal again, and the lines of its first
		// device were lost (rn119, Wine's tests).
		log_file = CreateFileW(path, FILE_APPEND_DATA, FILE_SHARE_READ, NULL, OPEN_ALWAYS,
				       FILE_ATTRIBUTE_NORMAL | FILE_FLAG_WRITE_THROUGH, NULL);
#endif
		return;
	}
	slash = wcsrchr(path, L'\\');
	if (!slash)
		return;
	wcscpy(slash + 1, L"winemetal-pvg.log");
	log_file = CreateFileW(path, GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_ALWAYS,
			       FILE_ATTRIBUTE_NORMAL, NULL);
}

// A line for the user-mode driver's log (RUXNUMD_LOG) as well: inside a
// game winemetal's own log goes to the kernel, which no run collects.
void wm_umd_line(const char *line)
{
	static void(WINAPI *umd_line)(const char *);
	static bool looked;

	if (!looked) {
		HMODULE umd = GetModuleHandleW(L"ruxnumd.dll");

		if (!umd)
			umd = GetModuleHandleW(L"ruxnumd32.dll");
		if (umd)
			umd_line = (void(WINAPI *)(const char *))(void *)GetProcAddress(umd, "RuxnUmdLogLine");
		// The 32-bit driver exports it with its stdcall decoration.
		if (umd && !umd_line)
			umd_line = (void(WINAPI *)(const char *))(void *)GetProcAddress(umd, "_RuxnUmdLogLine@4");
		looked = true;
	}
	if (umd_line)
		umd_line(line);
}

// Whether the process is ending: ntdll says so from the moment ExitProcess
// starts letting DLLs go, before DXMT's own (loaded after this one, so let
// go of first) releases what it holds.
bool wm_process_ending(void)
{
	static BOOLEAN(NTAPI *shutting)(void);

	if (!shutting)
		shutting = (BOOLEAN(NTAPI *)(void))(void *)GetProcAddress(GetModuleHandleW(L"ntdll.dll"),
									  "RtlDllShutdownInProgress");
	return shutting && shutting();
}

BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved)
{
	(void)reserved;
	if (reason == DLL_PROCESS_ATTACH) {
		DisableThreadLibraryCalls(instance);
		InitializeCriticalSection(&lock);
		wm_gaps_start();
		open_log(instance);
		pvg_log("winemetal over Kosmodrom: loaded");
	} else if (reason == DLL_PROCESS_DETACH) {
		pvg_log("winemetal over Kosmodrom: unloaded");
	}
	return TRUE;
}

// ---------------------------------------------------------------------
// The driver's controls and the kernel device.

// The kernel's answer for a handle whose task went with a power-down
// (STATUS_DEVICE_NOT_READY): the device this process drew on is gone, and
// nothing it draws reaches the screen again (run rn23b: after a resume from
// fast startup). Said once, plainly, in the log.
#define TASK_GONE ((LONG)0xC00000A3L)
#define GRAPHICS_KERNEL_REFUSED ((LONG)0xC0000001L)	// STATUS_UNSUCCESSFUL from D3DKMTEscape
static volatile LONG device_lost, kernel_gone;

BOOL wm_control(const char *what, DWORD code, const void *in, DWORD in_size, void *out, DWORD out_size)
{
	LONG status;

	if (kernel_gone)
		return FALSE;
	if (!pvg_kmt_control(code, in, in_size, out, out_size, &status)) {
		// At exit nothing more reaches the driver, and nothing needs to.
		if (wm_process_ending())
			return FALSE;
		// An escape the graphics kernel itself turned away (the driver
		// sets its own status in the escape): the process's kernel
		// objects are being taken down, as when a program is ended from
		// outside (runs rn55, rn56: every later control failed the same
		// way, hundreds of lines). Said once; nothing more is sent.
		if (status == GRAPHICS_KERNEL_REFUSED) {
			kernel_gone = 1;
			pvg_log("the graphics kernel takes no more escapes from this process (%s): it is being ended",
				what);
			return FALSE;
		}
		if (status == TASK_GONE && !InterlockedExchange(&device_lost, 1))
			pvg_log("the task is gone (a power-down): the device is lost");
		pvg_log("FAILED: control %s: status 0x%08lx", what, (unsigned long)status);
		return FALSE;
	}
	return TRUE;
}

static void log_line(const char *line)
{
	// Before adapter selection the kernel log has nowhere to send this.
	wm_umd_line(line);
	pvg_log("%s", line);
}

// This process's kernel device on ruxnwddm's adapter (pvg_kmt.c) and its
// Kosmodrom context on it, made at the first call. Without the context
// there is no device.
bool wm_open_device(void)
{
	static bool opened, connected;

	if (opened)
		return connected;
	if (!pvg_kmt_open(log_line))
		return false;
	opened = true;
	connected = wm_kosm_try_open();
	return connected;
}

// ---------------------------------------------------------------------
// The device.

static obj_handle_t the_device, the_array;

obj_handle_t WMTCopyAllDevices(void)
{
	CALLED();
	EnterCriticalSection(&lock);
	if (!the_array && wm_open_device()) {
		the_device = new_object(K_DEVICE);
		the_array = new_object(K_ARRAY);
		objects[the_array].u.array.first = the_device;
		objects[the_array].u.array.count = 1;
	}
	LeaveCriticalSection(&lock);
	return the_array;
}

uint64_t MTLDevice_recommendedMaxWorkingSetSize(obj_handle_t dev)
{
	CALLED();
	(void)dev;
	return wm_kosm_working_set();
}

uint64_t MTLDevice_currentAllocatedSize(obj_handle_t dev)
{
	CALLED();
	(void)dev;
	return wm_kosm_allocated_bytes();
}

obj_handle_t MTLDevice_name(obj_handle_t dev)
{
	obj_handle_t h;

	CALLED();
	(void)dev;
	EnterCriticalSection(&lock);
	h = new_string("ruxnpvg paravirtual GPU");
	LeaveCriticalSection(&lock);
	return h;
}

uint64_t MTLDevice_registryID(obj_handle_t dev)
{
	LUID luid = pvg_kmt_adapter_luid();
	uint64_t bits = ((uint64_t)(uint32_t)luid.HighPart << 32) | luid.LowPart;

	CALLED();
	// DXMT decodes a Metal registry ID in big-endian order for both
	// GetDesc and D3DKMTOpenAdapterFromLuid.
	return dev && dev == the_device ? __builtin_bswap64(bits) : 0;
}

bool MTLDevice_hasUnifiedMemory(obj_handle_t dev)
{
	CALLED();
	(void)dev;
	return true;
}

// The host is an M4: GPU family 9, Metal 3.
bool MTLDevice_supportsFamily(obj_handle_t dev, enum WMTGPUFamily family)
{
	CALLED();
	(void)dev;
	return (family >= WMTGPUFamilyApple1 && family <= WMTGPUFamilyApple9) || family == WMTGPUFamilyMac2 ||
	       (family >= WMTGPUFamilyCommon1 && family <= WMTGPUFamilyCommon3) || family == WMTGPUFamilyMetal3;
}

// Every BC format was drawn through the helper as Metal on the Mac draws the
// same bytes (harness/kinds.sh); levels smaller than a block are left out.
bool MTLDevice_supportsBCTextureCompression(obj_handle_t dev)
{
	CALLED();
	(void)dev;
	return true;
}

bool MTLDevice_supportsTextureSampleCount(obj_handle_t dev, uint8_t count)
{
	CALLED();
	(void)dev;
	return count == 1 || count == 2 || count == 4;
}

uint64_t MTLDevice_minimumLinearTextureAlignmentForPixelFormat(obj_handle_t dev, enum WMTPixelFormat format)
{
	CALLED();
	(void)dev;
	(void)format;
	return 16;
}

void MTLDevice_setShouldMaximizeConcurrentCompilation(obj_handle_t dev, bool value)
{
	CALLED();
	(void)dev;
	(void)value;
}

// The host's macOS, 27.2.1.
void WMTGetOSVersion(uint64_t *major, uint64_t *minor, uint64_t *patch)
{
	CALLED();
	if (major)
		*major = 27;
	if (minor)
		*minor = 2;
	if (patch)
		*patch = 1;
}

bool WMTSetMetalShaderCachePath(const char *path)
{
	CALLED();
	return path != NULL && path[0] != '\0';
}
