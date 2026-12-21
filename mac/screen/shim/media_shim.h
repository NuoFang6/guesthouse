/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
#ifndef GH_SCREEN_MEDIA_SHIM_H
#define GH_SCREEN_MEDIA_SHIM_H
#include <stdbool.h>

// AVFoundation and the USB capture link share a serial queue for each peripheral.
void *gh_capture_create(const char *machine_id, bool camera);
void gh_capture_toggle(void *capture);
bool gh_capture_state(void *capture, bool *enabled, bool *busy, char **notice);
void gh_capture_destroy(void *capture);

// Only called by the playback worker. Returned messages are freed with free().
void *gh_output_tap_open(const char *pid_file, char **error);
bool gh_output_tap_current(void *tap);
char *gh_output_tap_update(void *tap, int requested_level, int requested_mute, int *level, bool *muted);
void gh_output_tap_close(void *tap);
#endif
