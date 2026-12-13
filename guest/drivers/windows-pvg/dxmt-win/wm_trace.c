// SPDX-License-Identifier: MIT
//
// winemetal's part of the user-mode driver's frame trace
// (RUXNUMD_TRACE_FRAME, ruxnwddm's umd12_trace.c): while the driver says a
// frame is traced (RuxnTraceFrame(1)), every FAILED line goes to the
// driver's log each time, not only the first times of the run. The driver
// submits the traced frame's lists one at a time, so these lines follow the
// list they belong to. At most MOST_LINES lines a traced frame.

#include "wm_internal.h"

#define MOST_LINES 4000

static volatile LONG tracing, lines;

__declspec(dllexport) void __cdecl RuxnTraceFrame(unsigned on)
{
	InterlockedExchange(&lines, 0);
	InterlockedExchange(&tracing, on != 0);
}

bool wm_tracing(void)
{
	return tracing != 0;
}

void wm_trace_say(const char *kind, const char *what)
{
	char line[400];
	LONG n;

	if (!tracing)
		return;
	n = InterlockedIncrement(&lines);
	if (n > MOST_LINES) {
		if (n == MOST_LINES + 1)
			wm_umd_line("trace: no more winemetal lines for this frame");
		return;
	}
	snprintf(line, sizeof(line), "trace: %s: %s", kind, what);
	wm_umd_line(line);
}
