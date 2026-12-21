/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Host-side macOS FSEvents watcher for VirtIO-FS cache invalidation.
 * Runs in QEMU outside guesthouse-fsd's (deny default) Seatbelt sandbox. */
#pragma once

#include <stddef.h>
#include <stdint.h>

typedef struct GhfsWatch GhfsWatch;

#define GHFS_WATCH_MODIFIED (1u << 0)
#define GHFS_WATCH_REMOVED  (1u << 1)
#define GHFS_WATCH_FULL     (1u << 2)

typedef void (*GhfsWatchCallback)(void *opaque, const char *rel_path,
                                  size_t rel_len, uint32_t flags);

GhfsWatch *ghfs_watch_start(const char *path, GhfsWatchCallback cb, void *opaque);
void ghfs_watch_stop(GhfsWatch *watch);
