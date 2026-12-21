/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Host-side macOS FSEvents watcher for VirtIO-FS cache invalidation. */
#include "guesthouse-fs-watch.h"

#include <CoreServices/CoreServices.h>
#include <dispatch/dispatch.h>
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

struct GhfsWatch {
    FSEventStreamRef stream;
    dispatch_queue_t queue;
    GhfsWatchCallback cb;
    void *opaque;
    char root[PATH_MAX];
    size_t root_len;
};

static void ghfs_watch_cb(ConstFSEventStreamRef stream, void *info,
                          size_t num_events, void *event_paths,
                          const FSEventStreamEventFlags event_flags[],
                          const FSEventStreamEventId event_ids[])
{
    (void)stream;
    (void)event_ids;
    GhfsWatch *w = info;
    char **paths = (char **)event_paths;

    for (size_t i = 0; i < num_events; i++) {
        FSEventStreamEventFlags f = event_flags[i];
        uint32_t wflags = 0;

        if (f & (kFSEventStreamEventFlagMustScanSubDirs |
                 kFSEventStreamEventFlagUserDropped |
                 kFSEventStreamEventFlagKernelDropped |
                 kFSEventStreamEventFlagEventIdsWrapped |
                 kFSEventStreamEventFlagRootChanged)) {
            wflags |= GHFS_WATCH_FULL;
        }
        if (f & (kFSEventStreamEventFlagItemRemoved |
                 kFSEventStreamEventFlagItemRenamed)) {
            wflags |= GHFS_WATCH_REMOVED;
        }
        if (f & (kFSEventStreamEventFlagItemCreated |
                 kFSEventStreamEventFlagItemModified |
                 kFSEventStreamEventFlagItemInodeMetaMod |
                 kFSEventStreamEventFlagItemXattrMod |
                 kFSEventStreamEventFlagItemChangeOwner)) {
            wflags |= GHFS_WATCH_MODIFIED;
        }
        if (!wflags) {
            continue;
        }

        const char *p = paths[i];
        const char *rel = "";
        size_t rel_len = 0;
        if (p && strncmp(p, w->root, w->root_len) == 0) {
            if (p[w->root_len] == '\0') {
                wflags |= GHFS_WATCH_FULL;
            } else if (p[w->root_len] == '/') {
                rel = p + w->root_len + 1;
                rel_len = strlen(rel);
                while (rel_len > 0 && rel[rel_len - 1] == '/') {
                    rel_len--;
                }
            } else {
                continue;
            }
        } else if (!(wflags & GHFS_WATCH_FULL)) {
            continue;
        }

        w->cb(w->opaque, rel, rel_len, wflags);
    }
}

static void ghfs_watch_drain_noop(void *unused)
{
    (void)unused;
}

GhfsWatch *ghfs_watch_start(const char *path, GhfsWatchCallback cb, void *opaque)
{
    if (!path || !cb || path[0] != '/') {
        return NULL;
    }

    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (fd < 0) {
        return NULL;
    }

    GhfsWatch *w = calloc(1, sizeof(*w));
    if (!w) {
        close(fd);
        return NULL;
    }
    if (fcntl(fd, F_GETPATH, w->root) != 0) {
        close(fd);
        free(w);
        return NULL;
    }
    close(fd);

    w->root_len = strlen(w->root);
    while (w->root_len > 1 && w->root[w->root_len - 1] == '/') {
        w->root[--w->root_len] = '\0';
    }
    w->cb = cb;
    w->opaque = opaque;

    CFStringRef cf_root = CFStringCreateWithCString(NULL, w->root, kCFStringEncodingUTF8);
    if (!cf_root) {
        free(w);
        return NULL;
    }
    CFArrayRef paths = CFArrayCreate(NULL, (const void **)&cf_root, 1, &kCFTypeArrayCallBacks);
    CFRelease(cf_root);
    if (!paths) {
        free(w);
        return NULL;
    }

    FSEventStreamContext ctx = {
        .version = 0,
        .info = w,
    };
    /* NoDefer delivers the first change immediately; 5 ms latency coalesces bursts. */
    w->stream = FSEventStreamCreate(
        NULL, ghfs_watch_cb, &ctx, paths, kFSEventStreamEventIdSinceNow, 0.005,
        kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer);
    CFRelease(paths);
    if (!w->stream) {
        free(w);
        return NULL;
    }

    w->queue = dispatch_queue_create("guesthouse-fs.watch", DISPATCH_QUEUE_SERIAL);
    if (!w->queue) {
        FSEventStreamRelease(w->stream);
        free(w);
        return NULL;
    }

    FSEventStreamSetDispatchQueue(w->stream, w->queue);
    if (!FSEventStreamStart(w->stream)) {
        FSEventStreamInvalidate(w->stream);
        FSEventStreamRelease(w->stream);
        dispatch_sync_f(w->queue, NULL, ghfs_watch_drain_noop);
        dispatch_release(w->queue);
        free(w);
        return NULL;
    }

    return w;
}

void ghfs_watch_stop(GhfsWatch *w)
{
    if (!w) {
        return;
    }
    FSEventStreamStop(w->stream);
    FSEventStreamInvalidate(w->stream);
    FSEventStreamRelease(w->stream);
    dispatch_sync_f(w->queue, NULL, ghfs_watch_drain_noop);
    dispatch_release(w->queue);
    free(w);
}
