// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
// Keep the graphics host's Mach receiver alive until the test closes stdin.
#include <stdio.h>
#include "vdec_import.h"

int main(int argc, char **argv)
{
	char err[256] = {0};
	if (argc != 2) return 2;
	pvg_vdec_import *srv = pvg_vdec_import_open(argv[1], NULL, NULL, NULL, err, sizeof(err));
	if (!srv) {
		fprintf(stderr, "%s\n", err);
		return 1;
	}
	putchar(1);
	fflush(stdout);
	getchar();
	pvg_vdec_import_close(srv);
	return 0;
}
