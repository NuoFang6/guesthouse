// SPDX-License-Identifier: MIT
/*
 * libvulkan_route.so: the Vulkan driver the loader finds for the Mac's GPU.
 * pvg-mesa's driver file in the loader's folders
 * (/usr/share/vulkan/icd.d/pvg_kosmickrisp_icd.aarch64.json) names this, not a
 * driver. At a program's first call it loads Kosmodrom's driver
 * (/opt/kosm-mesa) and hands the loader that driver's own entry points;
 * nothing of this stays between the program and its driver after that. A
 * program sees one GPU, so Zink and everything that takes "the first GPU"
 * takes that one.
 *
 * The choice is /etc/guesthouse/graphics.conf's (graphics.conf in this folder
 * says how), read anew by every program at its start, so a new program
 * follows a changed file at once. It holds for every program the loader
 * serves, those with capabilities too: KWin has cap_sys_nice, and the
 * loader ignores VK_DRIVER_FILES and the like for it, but not the driver
 * files in its own folders. An x86-64 program under FEX draws through FEX's
 * Vulkan thunk with this system's loader in the same process, which runs as
 * /usr/bin/FEX (or FEXInterpreter); the program is then the one
 * FEX runs (argv[1] as binfmt_misc starts it). A Steam game runs so in
 * Steam's container (pressure-vessel), whose /etc is the runtime's; it shows
 * this system's /etc at /run/interpreter-host/etc, where the file is read
 * when /etc has none.
 *
 * Kosmodrom is taken only when it is up (the pvg function's sysfs file kosm
 * says "up") and its driver is installed and loads. Otherwise, and for a
 * program the file sends to "software", this library gives the loader no
 * driver: the program finds no GPU of ours and draws in software (with a
 * software Vulkan driver of the system's own, if one is installed, or
 * without Vulkan), and one line in the journal says so for a program that
 * was to go to Kosmodrom. GUESTHOUSE_GRAPHICS=kosm or =software in a
 * program's environment overrides the file for that program (not for one
 * with capabilities: secure_getenv). GUESTHOUSE_GRAPHICS_DEBUG=1 says on
 * stderr what was chosen and why. The word pvg, which older files and the
 * Mac app's entry may still say, means kosm.
 *
 * Built by vm-rpms.sh and vm-debs.sh with the system's compiler, without
 * Vulkan's headers: the three entry points need only these types. Linked
 * with -z nodelete: the loader opens and closes a driver several times in
 * one program, and the choice, with its line in the journal, is made once.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fnmatch.h>
#include <glob.h>
#include <limits.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <syslog.h>
#include <unistd.h>

#ifndef KOSM_DRIVER
#define KOSM_DRIVER "/opt/kosm-mesa/lib/libvulkan_kosmickrisp.so"
#endif
#ifndef GRAPHICS_CONF
#define GRAPHICS_CONF "/etc/guesthouse/graphics.conf"
#endif
#define KOSM_STATE "/sys/bus/pci/drivers/pvg/*/kosm"

typedef int VkResult;
typedef void (*PFN_vkVoidFunction)(void);
typedef struct VkInstance_T *VkInstance;
typedef VkResult (*negotiate_fn)(unsigned int *version);
typedef PFN_vkVoidFunction (*proc_addr_fn)(VkInstance instance, const char *name);
#define VK_ERROR_INCOMPATIBLE_DRIVER (-9)
#define EXPORT __attribute__((visibility("default")))

enum route { ROUTE_NONE = -1, ROUTE_KOSM, ROUTE_SOFTWARE };
static const char *const route_names[] = { "kosm", "software" };

static pthread_once_t once = PTHREAD_ONCE_INIT;
static negotiate_fn driver_negotiate;
static proc_addr_fn driver_instance_proc_addr;
static proc_addr_fn driver_physical_device_proc_addr;

static const char *base_name(const char *path)
{
	const char *slash = strrchr(path, '/');

	return slash ? slash + 1 : path;
}

static int is_fex(const char *path)
{
	const char *name = base_name(path);

	return !strcmp(name, "FEX") || !strcmp(name, "FEXInterpreter") || !strcmp(name, "FEXLoader");
}

/*
 * The program's path: /proc/self/exe, or under FEX the first of argv[0] and
 * argv[1] that is not FEX itself nor one of its options.
 */
static void program_path(char *path, size_t size)
{
	ssize_t len = readlink("/proc/self/exe", path, size - 1);
	char args[2 * PATH_MAX];
	size_t got, at = 0;
	FILE *f;

	path[len > 0 ? len : 0] = '\0';
	if (!is_fex(path))
		return;
	f = fopen("/proc/self/cmdline", "re");
	if (!f)
		return;
	got = fread(args, 1, sizeof(args) - 1, f);
	fclose(f);
	args[got] = '\0';
	for (int i = 0; i < 2 && at < got; i++) {
		const char *arg = args + at;

		if (*arg && *arg != '-' && !is_fex(arg)) {
			snprintf(path, size, "%s", arg);
			return;
		}
		at += strlen(arg) + 1;
	}
}

static enum route route_of(const char *word)
{
	for (int r = ROUTE_KOSM; r <= ROUTE_SOFTWARE; r++)
		if (!strcmp(word, route_names[r]))
			return r;
	/* An older file's word for the Mac's GPU. */
	return strcmp(word, "pvg") ? ROUTE_NONE : ROUTE_KOSM;
}

static char *trim(char *s)
{
	char *end;

	while (*s == ' ' || *s == '\t')
		s++;
	end = s + strlen(s);
	while (end > s && strchr(" \t\r\n", end[-1]))
		end--;
	*end = '\0';
	return s;
}

/*
 * graphics.conf: "default = kosm|software", and "NAME = kosm|software" lines for single
 * programs. A NAME with a slash is a path (a shell pattern on the whole path),
 * one without a name (a pattern on the file's name). The first line that names
 * the program wins over the default; a line that cannot be read is passed over.
 * In Steam's container the system's file is under /run/interpreter-host.
 */
static enum route chosen_route(const char *path, char *why, size_t why_size)
{
	static const char *const confs[] = { GRAPHICS_CONF,
					     "/run/interpreter-host" GRAPHICS_CONF };
	const char *env = secure_getenv("GUESTHOUSE_GRAPHICS"), *conf = NULL;
	enum route def = ROUTE_KOSM, own = ROUTE_NONE;
	char line[1024];
	int number = 0;
	FILE *f = NULL;

	if (env && route_of(env) != ROUTE_NONE) {
		snprintf(why, why_size, "GUESTHOUSE_GRAPHICS");
		return route_of(env);
	}
	for (size_t i = 0; !f && i < sizeof(confs) / sizeof(*confs); i++)
		f = fopen(conf = confs[i], "re");
	snprintf(why, why_size, "no %s", GRAPHICS_CONF);
	if (!f)
		return def;
	snprintf(why, why_size, "%s's default", conf);
	while (fgets(line, sizeof(line), f)) {
		char *hash = strchr(line, '#'), *eq, *key;
		enum route r;

		number++;
		if (hash)
			*hash = '\0';
		eq = strchr(line, '=');
		if (!eq)
			continue;
		*eq = '\0';
		key = trim(line);
		r = route_of(trim(eq + 1));
		if (r == ROUTE_NONE || !*key)
			continue;
		if (!strcmp(key, "default")) {
			def = r;
		} else if (own == ROUTE_NONE &&
			   !fnmatch(key, strchr(key, '/') ? path : base_name(path), 0)) {
			own = r;
			snprintf(why, why_size, "%s line %d", conf, number);
		}
	}
	fclose(f);
	return own != ROUTE_NONE ? own : def;
}

static int kosm_up(void)
{
	glob_t found;
	int up = 0;

	if (glob(KOSM_STATE, 0, NULL, &found))
		return 0;
	for (size_t i = 0; i < found.gl_pathc && !up; i++) {
		char state[16] = "";
		FILE *f = fopen(found.gl_pathv[i], "re");

		if (!f)
			continue;
		if (fgets(state, sizeof(state), f))
			up = !strcmp(trim(state), "up");
		fclose(f);
	}
	globfree(&found);
	return up;
}

static int load_driver(const char *file)
{
	void *driver = dlopen(file, RTLD_NOW | RTLD_LOCAL);
	negotiate_fn negotiate;
	proc_addr_fn instance_proc_addr;

	if (!driver)
		return 0;
	negotiate = (negotiate_fn)dlsym(driver, "vk_icdNegotiateLoaderICDInterfaceVersion");
	instance_proc_addr = (proc_addr_fn)dlsym(driver, "vk_icdGetInstanceProcAddr");
	if (!negotiate || !instance_proc_addr) {
		dlclose(driver);
		return 0;
	}
	driver_physical_device_proc_addr =
		(proc_addr_fn)dlsym(driver, "vk_icdGetPhysicalDeviceProcAddr");
	driver_instance_proc_addr = instance_proc_addr;
	driver_negotiate = negotiate;
	return 1;
}

static void route(void)
{
	char path[PATH_MAX], why[PATH_MAX + 64];
	enum route want, got = ROUTE_NONE;
	const char *debug = secure_getenv("GUESTHOUSE_GRAPHICS_DEBUG");
	const char *note = "";

	program_path(path, sizeof(path));
	want = chosen_route(path, why, sizeof(why));
	if (want == ROUTE_KOSM) {
		if (!kosm_up())
			note = ", Kosmodrom is not up";
		else if (!load_driver(KOSM_DRIVER))
			note = ", Kosmodrom's driver did not load";
		else
			got = ROUTE_KOSM;
		/* No way back to the device: the program has no GPU, and the journal says why. */
		if (got == ROUTE_NONE)
			syslog(LOG_USER | LOG_WARNING,
			       "guesthouse graphics: %s has no GPU%s: it draws in software", path,
			       note);
	}
	if (debug && *debug && strcmp(debug, "0"))
		fprintf(stderr, "guesthouse graphics: %s: %s (%s%s)\n", path,
			got == ROUTE_NONE ? "software, no driver" : route_names[got], why, note);
}

EXPORT VkResult vk_icdNegotiateLoaderICDInterfaceVersion(unsigned int *version)
{
	pthread_once(&once, route);
	return driver_negotiate ? driver_negotiate(version) : VK_ERROR_INCOMPATIBLE_DRIVER;
}

EXPORT PFN_vkVoidFunction vk_icdGetInstanceProcAddr(VkInstance instance, const char *name)
{
	pthread_once(&once, route);
	return driver_instance_proc_addr ? driver_instance_proc_addr(instance, name) : NULL;
}

EXPORT PFN_vkVoidFunction vk_icdGetPhysicalDeviceProcAddr(VkInstance instance, const char *name)
{
	pthread_once(&once, route);
	return driver_physical_device_proc_addr ? driver_physical_device_proc_addr(instance, name) :
						  NULL;
}
