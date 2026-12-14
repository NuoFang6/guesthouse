// SPDX-License-Identifier: MIT

#ifndef PROBE_ARCH_H
#define PROBE_ARCH_H

// The UMD loads its companions from its own directory. Check what is
// already mapped, without loading a missing DLL on behalf of the driver.
static int probe_arch(const char *test, const WCHAR *umd, const WCHAR *dxmt, const WCHAR *metal)
{
#if defined(__aarch64__)
	const char *arch = "arm64";
	const USHORT expected = IMAGE_FILE_MACHINE_ARM64;
#elif defined(__x86_64__)
	const char *arch = "x64";
	const USHORT expected = IMAGE_FILE_MACHINE_AMD64;
#else
	const char *arch = "x86";
	const USHORT expected = IMAGE_FILE_MACHINE_I386;
#endif
	const WCHAR *const names[] = { umd, dxmt, metal };
	WCHAR directory[MAX_PATH], path[MAX_PATH];
	PROCESS_MACHINE_INFORMATION machine;
	USHORT guest, native;
	UINT i;

	if (!IsWow64Process2(GetCurrentProcess(), &guest, &native) ||
	    !GetProcessInformation(GetCurrentProcess(), ProcessMachineTypeInfo, &machine, sizeof(machine))) {
		printf("probe: process architecture error %lu\n", GetLastError());
		return 1;
	}
	if (native != IMAGE_FILE_MACHINE_ARM64 || machine.ProcessMachine != expected) {
		printf("probe: expected %s on ARM64, process=%04x guest=%04x native=%04x\n",
		       arch, machine.ProcessMachine, guest, native);
		return 1;
	}
	for (i = 0; i < ARRAYSIZE(names); i++) {
		HMODULE module = GetModuleHandleW(names[i]);
		DWORD n = module ? GetModuleFileNameW(module, path, MAX_PATH) : 0;
		WCHAR *slash;

		if (!n || n >= MAX_PATH || !(slash = wcsrchr(path, L'\\'))) {
			printf("probe: missing module path for %ls\n", names[i]);
			return 1;
		}
		*slash = 0;
		if (!i)
			wcscpy(directory, path);
		else if (_wcsicmp(directory, path)) {
			printf("probe: %ls loaded outside the UMD directory, from %ls\n", names[i], path);
			return 1;
		}
	}
	printf("%s: arch process=%s native=arm64 pci=1af4:10f1 umd=%ls dxmt=%ls metal=%ls\n",
	       test, arch, umd, dxmt, metal);
	return 0;
}

#endif
