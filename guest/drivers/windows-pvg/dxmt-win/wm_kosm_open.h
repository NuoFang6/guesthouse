// SPDX-License-Identifier: MIT
// Context negotiation shared with the host-side test of the retry policy.
#ifndef WM_KOSM_OPEN_H
#define WM_KOSM_OPEN_H

#define WM_STATUS_INSUFFICIENT_RESOURCES 0xc000009au

// Mirror startup diagnostics even when no adapter is exposed to DXMT.
// These messages must not change the lost-work or resource failure counters.
static void wm_open_log_line(const char *format, ...)
{
	char line[256];
	va_list args;

	va_start(args, format);
	vsnprintf(line, sizeof(line), format, args);
	va_end(args);
	wm_umd_line(line);
	pvg_log("%s", line);
}

static bool wm_open_context(struct ruxnwddm_escape_kosm_open *esc)
{
	struct ruxnwddm_escape_kosm_open request = {
		.version = KOSM_VERSION, .queues = 1,
#ifdef _WIN64
		.ring_size = 262144u, .values_count = 262144u,
#else
		.ring_size = 131072u, .values_count = KOSM_VALUES_DEFAULT,
#endif
		.events_count = 2048u, .compl_count = 256u,
	};
	LONG st;

	for (;;) {
		*esc = request;
		if (pvg_kmt_kosm_escape(RUXNWDDM_ESCAPE_KOSM_OPEN, esc, sizeof(*esc), &st))
			return true;
		wm_open_log_line("KOSM_OPEN failed values=%u status=0x%08x header=0x%08x block=%u",
			         request.values_count, (unsigned)st, esc->header.status, esc->block_size);
		// Only the miniport's contiguous allocation failure reports a size.
		// No context has been registered or mapped yet. Try the protocol
		// default once, keeping the ring and the other tables unchanged.
		if (request.values_count <= KOSM_VALUES_DEFAULT || (ULONG)st != WM_STATUS_INSUFFICIENT_RESOURCES ||
		    esc->header.status != (ULONG)st || !esc->block_size)
			return false;
		request.values_count = KOSM_VALUES_DEFAULT;
	}
}

#endif
