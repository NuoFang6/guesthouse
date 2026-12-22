// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Minimal Linux FUSE 7.35 ABI fallback header used by `security_tests` only
//! when a QEMU source tree (`standard-headers/linux/fuse.h`) is not present
//! alongside the checkout (e.g. standalone CI runners).

use std::path::{Path, PathBuf};

const FALLBACK_FUSE_H: &str = r#"#pragma once
#include <stddef.h>
#include <stdint.h>

#define FUSE_ROOT_ID 1

#define FATTR_MODE         (1 << 0)
#define FATTR_UID          (1 << 1)
#define FATTR_GID          (1 << 2)
#define FATTR_SIZE         (1 << 3)
#define FATTR_ATIME        (1 << 4)
#define FATTR_MTIME        (1 << 5)
#define FATTR_FH           (1 << 6)
#define FATTR_ATIME_NOW    (1 << 7)
#define FATTR_MTIME_NOW    (1 << 8)
#define FATTR_LOCKOWNER    (1 << 9)
#define FATTR_CTIME        (1 << 10)
#define FATTR_KILL_SUIDGID (1 << 11)

#define FOPEN_DIRECT_IO  (1 << 0)
#define FOPEN_KEEP_CACHE (1 << 1)
#define FOPEN_NOFLUSH    (1 << 5)

#define FUSE_ASYNC_READ      (1 << 0)
#define FUSE_ATOMIC_O_TRUNC  (1 << 3)
#define FUSE_BIG_WRITES      (1 << 5)
#define FUSE_AUTO_INVAL_DATA (1 << 12)
#define FUSE_WRITEBACK_CACHE (1 << 16)
#define FUSE_PARALLEL_DIROPS (1 << 18)
#define FUSE_MAX_PAGES       (1 << 22)

#define FUSE_GETATTR_FH (1 << 0)

enum fuse_opcode {
    FUSE_LOOKUP = 1,
    FUSE_FORGET = 2,
    FUSE_GETATTR = 3,
    FUSE_SETATTR = 4,
    FUSE_SYMLINK = 6,
    FUSE_MKNOD = 8,
    FUSE_MKDIR = 9,
    FUSE_UNLINK = 10,
    FUSE_RMDIR = 11,
    FUSE_RENAME = 12,
    FUSE_LINK = 13,
    FUSE_OPEN = 14,
    FUSE_READ = 15,
    FUSE_WRITE = 16,
    FUSE_STATFS = 17,
    FUSE_RELEASE = 18,
    FUSE_FSYNC = 20,
    FUSE_SETXATTR = 21,
    FUSE_REMOVEXATTR = 24,
    FUSE_FLUSH = 25,
    FUSE_INIT = 26,
    FUSE_OPENDIR = 27,
    FUSE_READDIR = 28,
    FUSE_RELEASEDIR = 29,
    FUSE_FSYNCDIR = 30,
    FUSE_CREATE = 35,
    FUSE_DESTROY = 38,
    FUSE_BATCH_FORGET = 42,
    FUSE_FALLOCATE = 43,
    FUSE_RENAME2 = 45,
    FUSE_COPY_FILE_RANGE = 47,
};

enum fuse_notify_code {
    FUSE_NOTIFY_POLL = 1,
    FUSE_NOTIFY_INVAL_INODE = 2,
    FUSE_NOTIFY_INVAL_ENTRY = 3,
};

struct fuse_attr {
    uint64_t ino, size, blocks, atime, mtime, ctime;
    uint32_t atimensec, mtimensec, ctimensec, mode, nlink, uid, gid, rdev, blksize, flags;
};

struct fuse_kstatfs {
    uint64_t blocks, bfree, bavail, files, ffree;
    uint32_t bsize, namelen, frsize, padding, spare[6];
};

struct fuse_entry_out {
    uint64_t nodeid, generation, entry_valid, attr_valid;
    uint32_t entry_valid_nsec, attr_valid_nsec;
    struct fuse_attr attr;
};

struct fuse_forget_in { uint64_t nlookup; };
struct fuse_forget_one { uint64_t nodeid, nlookup; };
struct fuse_batch_forget_in { uint32_t count, dummy; };
struct fuse_getattr_in { uint32_t getattr_flags, dummy; uint64_t fh; };
struct fuse_attr_out { uint64_t attr_valid; uint32_t attr_valid_nsec, dummy; struct fuse_attr attr; };
struct fuse_mkdir_in { uint32_t mode, umask; };
struct fuse_rename_in { uint64_t newdir; };
struct fuse_rename2_in { uint64_t newdir; uint32_t flags, padding; };

struct fuse_setattr_in {
    uint32_t valid, padding;
    uint64_t fh, size, lock_owner, atime, mtime, ctime;
    uint32_t atimensec, mtimensec, ctimensec, mode, unused4, uid, gid, unused5;
};

struct fuse_open_in { uint32_t flags, open_flags; };
struct fuse_create_in { uint32_t flags, mode, umask, open_flags; };
struct fuse_open_out { uint64_t fh; uint32_t open_flags; int32_t backing_id; };
struct fuse_release_in { uint64_t fh; uint32_t flags, release_flags; uint64_t lock_owner; };
struct fuse_flush_in { uint64_t fh; uint32_t unused, padding; uint64_t lock_owner; };
struct fuse_read_in { uint64_t fh, offset; uint32_t size, read_flags; uint64_t lock_owner; uint32_t flags, padding; };
struct fuse_write_in { uint64_t fh, offset; uint32_t size, write_flags; uint64_t lock_owner; uint32_t flags, padding; };
struct fuse_write_out { uint32_t size, padding; };
struct fuse_statfs_out { struct fuse_kstatfs st; };
struct fuse_fsync_in { uint64_t fh; uint32_t fsync_flags, padding; };
struct fuse_init_in { uint32_t major, minor, max_readahead, flags, flags2, unused[11]; };

struct fuse_init_out {
    uint32_t major, minor, max_readahead, flags;
    uint16_t max_background, congestion_threshold;
    uint32_t max_write, time_gran;
    uint16_t max_pages, map_alignment;
    uint32_t flags2, max_stack_depth;
    uint16_t request_timeout, unused[11];
};

struct fuse_in_header {
    uint32_t len, opcode;
    uint64_t unique, nodeid;
    uint32_t uid, gid, pid;
    uint16_t total_extlen, padding;
};

struct fuse_out_header { uint32_t len; int32_t error; uint64_t unique; };
struct fuse_dirent { uint64_t ino, off; uint32_t namelen, type; char name[]; };

#define FUSE_REC_ALIGN(x) (((x) + sizeof(uint64_t) - 1) & ~(sizeof(uint64_t) - 1))
#define FUSE_NAME_OFFSET offsetof(struct fuse_dirent, name)
#define FUSE_DIRENT_ALIGN(x) FUSE_REC_ALIGN(x)

struct fuse_notify_inval_inode_out { uint64_t ino; int64_t off, len; };
struct fuse_notify_inval_entry_out { uint64_t parent; uint32_t namelen, flags; };
"#;

pub(super) fn materialize_fallback_include(out_dir: &Path) -> PathBuf {
    let inc = out_dir.join("fallback-inc");
    let dir = inc.join("standard-headers/linux");
    std::fs::create_dir_all(&dir).expect("create fallback fuse include dir");
    std::fs::write(dir.join("fuse.h"), FALLBACK_FUSE_H).expect("write fallback fuse.h");
    inc
}
