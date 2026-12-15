/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Native-endian FUSE frames on two private pipes. QEMU supplies its own
 * correlation token in unique. Only the pipe acknowledges FORGET. */
#pragma once
#include "standard-headers/linux/fuse.h"

#define FS_DEPTH 4
/* FUSE negotiates pages, not bytes. Support up to 64 KiB guest pages. */
#define GHFS_MAX_PAGES 128
#define MAX_READ (GHFS_MAX_PAGES * 64 * 1024)
#define GHFS_MAX_WRITE (256 * 1024)
struct ghfs_request {
    struct fuse_in_header h;
    uint64_t args[(sizeof(struct fuse_write_in) + GHFS_MAX_WRITE) / sizeof(uint64_t)];
};
struct ghfs_reply {
    struct fuse_out_header h;
    uint8_t data[MAX_READ];
};
