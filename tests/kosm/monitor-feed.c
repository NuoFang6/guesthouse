// SPDX-License-Identifier: MIT
// Writes a monitor record with the drivers' own writer, for check-monitor-feed.sh: three pictures
// 10 and 30 ms apart and two notes, one of them seen twice.
#define KOSM_FEED_WRITER
#include "kosm_monitor_feed.h"

#include <string.h>

int main(void)
{
	struct kosm_feed *feed = kosm_feed_open(KOSM_FEED_API_VULKAN, "check 1.2.3", "Vulkan 1.4"), *other;

	if (!feed)
		return 1;
	kosm_feed_shown(feed, 1280, 720, 3);
	kosm_feed_shown(feed, 1280, 720, 3);
	kosm_feed_shown(feed, 1280, 720, 3);
	// The clock's times are no test's: the same three every run.
	feed->ring[0] = 1000000000ull;
	feed->ring[1] = 1010000000ull;
	feed->ring[2] = 1040000000ull;
	kosm_feed_note(feed, KOSM_FEED_NOTE_UNIMPLEMENTED, "CreateSamplerFeedback");
	kosm_feed_note(feed, KOSM_FEED_NOTE_REFUSED, "D3D12_FEATURE_OPTIONS7");
	kosm_feed_note(feed, KOSM_FEED_NOTE_UNIMPLEMENTED, "CreateSamplerFeedback");
	// A second open in the same process goes on with the same record.
	other = kosm_feed_open(KOSM_FEED_API_VULKAN, "another", "");
	if (!other || other->frames != 3 || strcmp(other->driver, "check 1.2.3"))
		return 2;
	printf("%u\n", (unsigned)getpid());
	return 0;
}
