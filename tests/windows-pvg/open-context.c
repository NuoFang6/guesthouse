// SPDX-License-Identifier: MIT
// Exercise the real OPEN policy with the graphics kernel replaced by one callback.
#include <assert.h>
#include <stdbool.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include "kosm_protocol.h"

typedef int32_t LONG;
typedef uint32_t ULONG;
typedef uint64_t ULONG64;
#include "ruxnwddm_escape.h"

enum outcome { SUCCESS, RETRY_OK, OTHER_ERROR, NO_REPLY, NO_SIZE, RETRY_FAILED };
static enum outcome outcome;
static unsigned calls, reports;

static void wm_umd_line(const char *line)
{
	assert(strstr(line, "KOSM_OPEN failed"));
	reports++;
}

static void pvg_log(const char *format, ...)
{
	(void)format;
}

static bool pvg_kmt_kosm_escape(unsigned command, void *data, unsigned size, LONG *status)
{
	struct ruxnwddm_escape_kosm_open *request = data;

	calls++;
	assert(command == RUXNWDDM_ESCAPE_KOSM_OPEN && size == sizeof(*request));
	assert(!request->block_size && !request->header.status && !request->block_va);
	assert(request->version == KOSM_VERSION && request->queues == 1);
	assert(request->compl_count == 256 && request->events_count == 2048);
#ifdef _WIN64
	assert(calls <= 2 && request->ring_size == 262144);
	assert(request->values_count == (calls == 1 ? 262144 : KOSM_VALUES_DEFAULT));
#else
	assert(calls == 1 && request->ring_size == 131072);
	assert(request->values_count == KOSM_VALUES_DEFAULT);
#endif
	if (outcome == SUCCESS || (outcome == RETRY_OK && calls == 2))
		return true;
	*status = (LONG)(outcome == OTHER_ERROR ? 0xc000009eu : 0xc000009au);
	request->header.status = outcome == NO_REPLY ? 0 : (ULONG)*status;
	request->block_size = outcome == NO_SIZE ? 0 : 4554752;
	request->version = 0;
	return false;
}

#include "wm_kosm_open.h"

int main(void)
{
	for (outcome = SUCCESS; outcome <= RETRY_FAILED; outcome++) {
		struct ruxnwddm_escape_kosm_open request;
		bool ok;

		calls = reports = 0;
		ok = wm_open_context(&request);
#ifdef _WIN64
		assert(ok == (outcome == SUCCESS || outcome == RETRY_OK));
		assert(calls == ((outcome == RETRY_OK || outcome == RETRY_FAILED) ? 2u : 1u));
#else
		assert(ok == (outcome == SUCCESS) && calls == 1);
#endif
		assert(reports == calls - (unsigned)ok);
	}
	return 0;
}
