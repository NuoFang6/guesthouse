/* SPDX-License-Identifier: GPL-2.0-or-later */
/* VirtIO-FS for a directory selected on the Mac. The dispatcher
 * owns all mutations and handle state. Workers read from duplicated descriptors. */
#include <dirent.h>
#include <dispatch/dispatch.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>
#include "fsd-sandbox.h"
#include "wire.h"

#define MAX_NODES 32768
/* Keep a quarter of node slots for uncached lookups even when the guest
 * retains old dentries. The helper cannot release an inode before FORGET. */
#define CACHE_NODE_LIMIT (MAX_NODES * 3 / 4)
/* Open-addressing hash table at <= 50% load factor for O(1) inode lookup. */
#define INO_HASH_SIZE (MAX_NODES * 2)
#define INO_HASH_MASK (INO_HASH_SIZE - 1)
#define MAX_DIRS 32
#define MAX_HANDLES 1024
#define MAX_ENTRIES 32768
#define MAX_NAME_BYTES 255
#define MAX_LISTING_BYTES (MAX_ENTRIES * FUSE_DIRENT_ALIGN(FUSE_NAME_OFFSET + MAX_NAME_BYTES))
#define GHFS_NOFILE_RESERVE (MAX_HANDLES + MAX_DIRS + 256)
#define GHFS_NOFILE_TARGET (MAX_NODES + GHFS_NOFILE_RESERVE)

_Static_assert((MAX_NODES & (MAX_NODES - 1)) == 0, "MAX_NODES must be a power of two");
_Static_assert((INO_HASH_SIZE & (INO_HASH_SIZE - 1)) == 0, "INO_HASH_SIZE must be a power of two");
_Static_assert(sizeof(struct fuse_out_header) + sizeof(struct fuse_notify_inval_inode_out) <= GHFS_NOTIFY_BYTES,
               "inval inode notify must fit");
_Static_assert(sizeof(struct fuse_out_header) + sizeof(struct fuse_notify_inval_entry_out) +
               MAX_NAME_BYTES + 1 <= GHFS_NOTIFY_BYTES,
               "inval entry notify must fit");

typedef struct Node {
    uint64_t id, refs, opens;
    ino_t ino;
    uint32_t next_free;
    int fd;
    bool dir;
    bool data_dirty;      /* Host edit observed via FSEvents; drop FOPEN_KEEP_CACHE on next OPEN */
    bool has_self_stat;   /* Last guest mutation stat for FSEvents self-echo suppression */
    uint64_t clean_epoch; /* global_dirty_epoch when node cache was last validated */
    off_t self_size;
    struct timespec self_mtime;
} Node;

typedef struct {
    uint64_t fh, node;
    size_t count;
    uint32_t *offsets; /* Byte position of each cookie, including EOF. */
    uint8_t *data;     /* Complete, aligned fuse_dirent records. */
} Listing;

typedef struct {
    uint64_t fh, node;
    unsigned access;
    int writer; /* -1 borrows the pinned node FD, kept alive by opens. */
} Handle;

static bool writable, project, noflush, quarantine, shm_mode;
static unsigned cache_ms;
static size_t cache_node_limit = CACHE_NODE_LIMIT;
static char export_path[PATH_MAX];
static Handle handles[MAX_HANDLES];
static size_t first_handle;
static Node nodes[MAX_NODES];
static uint32_t ino_table[INO_HASH_SIZE];
static uint32_t free_head;
static uint32_t next_virgin = 1;
static size_t live_nodes;
static Listing dirs[MAX_DIRS];
static dev_t device;
static uid_t owner;
static uint64_t serial = FUSE_ROOT_ID;
static dispatch_group_t group;
static dispatch_queue_t workers[GHFS_WORKERS];
static pthread_mutex_t output = PTHREAD_MUTEX_INITIALIZER;

/* Shared-memory transfer slab (mapped in --shm mode) and invalidation state. */
static struct ghfs_shm *shm;
static uint64_t processed_host_epoch;
static uint64_t global_dirty_epoch;
static uint64_t notify_prod;

/* Legacy pipe-mode reply buffers (allocated only when !shm_mode). */
static struct ghfs_reply *pipe_reply;
static struct ghfs_reply *pipe_worker_bufs[GHFS_WORKERS];

static bool transfer(bool send, void *buf, size_t len);

static inline uint32_t hash_ino(ino_t ino)
{
    uint64_t x = (uint64_t)ino;
    x ^= x >> 30;
    x *= 0xbf58476d1ce4e5b9ULL;
    x ^= x >> 27;
    x *= 0x94d049bb133111ebULL;
    x ^= x >> 31;
    return (uint32_t)x;
}

static Node *ino_table_find(ino_t ino)
{
    uint32_t idx = hash_ino(ino) & INO_HASH_MASK;
    while (ino_table[idx]) {
        Node *n = &nodes[ino_table[idx]];
        if (n->ino == ino) {
            return n;
        }
        idx = (idx + 1) & INO_HASH_MASK;
    }
    return NULL;
}

static void ino_table_insert(uint32_t slot, ino_t ino)
{
    uint32_t idx = hash_ino(ino) & INO_HASH_MASK;
    while (ino_table[idx]) {
        idx = (idx + 1) & INO_HASH_MASK;
    }
    ino_table[idx] = slot;
}

/* Tombstone-free backward-shift deletion keeps probe chains short under churn. */
static void ino_table_remove(uint32_t slot, ino_t ino)
{
    uint32_t idx = hash_ino(ino) & INO_HASH_MASK;
    while (ino_table[idx] && ino_table[idx] != slot) {
        idx = (idx + 1) & INO_HASH_MASK;
    }
    if (!ino_table[idx]) {
        return;
    }
    uint32_t hole = idx;
    for (;;) {
        idx = (idx + 1) & INO_HASH_MASK;
        uint32_t next_slot = ino_table[idx];
        if (!next_slot) {
            ino_table[hole] = 0;
            return;
        }
        uint32_t natural = hash_ino(nodes[next_slot].ino) & INO_HASH_MASK;
        if (((hole - natural) & INO_HASH_MASK) < ((idx - natural) & INO_HASH_MASK)) {
            ino_table[hole] = next_slot;
            hole = idx;
        }
    }
}

static Node *find_node(uint64_t id)
{
    /* A reused slot must never accept its previous ID. */
    Node *n = id == FUSE_ROOT_ID ? nodes : &nodes[id & (MAX_NODES - 1)];
    return id && n->id == id ? n : NULL;
}

/* All pinned children are on the export device. Only identity is indexed,
 * never names or attributes, which can change between requests. */
static void pin_node(Node *n, int fd, const struct stat *st)
{
    uint32_t slot = (uint32_t)(n - nodes);
    if (free_head == slot) {
        free_head = n->next_free;
    } else if (next_virgin == slot) {
        next_virgin++;
    }
    *n = (Node){
        .id = ++serial * MAX_NODES + slot,
        .ino = st->st_ino,
        .fd = fd,
        .dir = S_ISDIR(st->st_mode),
        .clean_epoch = global_dirty_epoch,
    };
    ino_table_insert(slot, st->st_ino);
    live_nodes++;
}

static void forget(Node *n, uint64_t count)
{
    if (!n || n == nodes) {
        return;
    }
    n->refs = count < n->refs ? n->refs - count : 0;
    if (!n->refs && !n->opens) {
        uint32_t slot = (uint32_t)(n - nodes);
        ino_table_remove(slot, n->ino);
        close(n->fd);
        n->id = 0;
        n->next_free = free_head;
        free_head = slot;
        live_nodes--;
    }
}

static void clear_listing(Listing *s)
{
    free(s->data);
    free(s->offsets);
    *s = (Listing){0};
}

static void reset_nodes(void)
{
    for (size_t i = 0; i < MAX_HANDLES; i++) {
        if (handles[i].fh) {
            if (handles[i].writer >= 0) {
                close(handles[i].writer);
            }
            handles[i].fh = 0;
        }
    }
    for (size_t i = 0; i < MAX_DIRS; i++) {
        clear_listing(&dirs[i]);
    }
    for (uint32_t i = 1; i < next_virgin; i++) {
        if (nodes[i].id) {
            close(nodes[i].fd);
            nodes[i].id = 0;
        }
    }
    if (live_nodes) {
        memset(ino_table, 0, sizeof(ino_table));
        live_nodes = 0;
    }
    free_head = 0;
    next_virgin = 1;
    first_handle = 0;
    nodes[0].opens = 0;
    nodes[0].data_dirty = false;
    nodes[0].has_self_stat = false;
    nodes[0].clean_epoch = global_dirty_epoch;
}

static void record_guest_write(Node *node, int fd)
{
    if (!shm_mode || !cache_ms || !node) {
        return;
    }
    struct stat st;
    if (!fstat(fd, &st)) {
        node->self_size = st.st_size;
        node->self_mtime = st.st_mtimespec;
        node->has_self_stat = true;
    }
}

/* A descriptor may outlive a move, even across the sandbox boundary.
 * Only accept visible descendants of the original, still pinned root. */
static bool current_path(Node *n, char path[PATH_MAX])
{
    char root[PATH_MAX];
    if (fcntl(n->fd, F_GETPATH, path)) {
        return false;
    }
    if (n == nodes) {
        return !strcmp(path, export_path);
    }
    size_t len = strlen(export_path);
    return !strncmp(path, export_path, len) && path[len] == '/' &&
           (project || !strstr(path + len, "/.")) && !fcntl(nodes->fd, F_GETPATH, root) &&
           !strcmp(root, export_path);
}

static bool inside(Node *parent)
{
    char path[PATH_MAX];
    struct stat st;
    return parent && parent->dir && current_path(parent, path) &&
           !fstat(parent->fd, &st) && st.st_uid == owner && st.st_dev == device;
}

static bool allowed(const struct stat *st)
{
    return st->st_dev == device && st->st_uid == owner &&
        (S_ISDIR(st->st_mode) || (S_ISREG(st->st_mode) && st->st_nlink == 1));
}

/* Peek the next free node slot in O(1); pin_node() consumes it on success. */
static Node *free_node(void)
{
    if (free_head) {
        return &nodes[free_head];
    }
    return next_virgin < MAX_NODES ? &nodes[next_virgin] : NULL;
}

/* The project option exposes dot names, never relative traversal. */
static bool visible(const char *name)
{
    return *name && (name[0] != '.' ||
                     (project && strcmp(name, ".") && strcmp(name, "..")));
}

static int lookup(Node *parent, const char *name, Node **result, struct stat *st)
{
    if (!visible(name) || strchr(name, '/') || !inside(parent) ||
        fstatat(parent->fd, name, st, AT_SYMLINK_NOFOLLOW) || !allowed(st)) {
        return -2;
    }
    ino_t ino = st->st_ino;
    Node *existing = ino_table_find(ino);
    if (existing) {
        *result = existing;
        return 0;
    }
    Node *slot = free_node();
    if (!slot) {
        return -24;
    }
    int fd = openat(parent->fd, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) {
        return errno == EMFILE ? -24 : -2;
    }
    if (fstat(fd, st) || st->st_ino != ino || !allowed(st) || !inside(parent)) {
        close(fd);
        return -2;
    }
    pin_node(slot, fd, st);
    *result = slot;
    return 0;
}

static int set_project_mode(int fd, unsigned mode)
{
    uint8_t owner_bits = (mode >> 6) & 7;
    return fsetxattr(fd, GHFS_MODE, &owner_bits, sizeof(owner_bits), 0, 0);
}

static void fill_attributes(Node *n, const struct stat *st, struct fuse_attr *a)
{
    /* Existing Mac files keep presenting their owner bits until the guest
     * chooses a mode. Guest chmod never changes the real Mac permissions. */
    unsigned mode = project ? st->st_mode & 0700 : n->dir ? 0777 : 0666;
    uint8_t bits;
    if (project && n != nodes && fgetxattr(n->fd, GHFS_MODE, &bits, 1, 0, 0) == 1 &&
        bits <= 7 && (bits & 4) && (!n->dir || (bits & 1))) {
        mode = (unsigned)bits << 6;
    }
    if (!writable) {
        mode &= ~0222u;
    }
    *a = (struct fuse_attr) {
        .ino = n->ino, .size = st->st_size, .blocks = st->st_blocks,
        .mode = (n->dir ? S_IFDIR : S_IFREG) | mode,
        .uid = project ? 1000 : 0, .gid = project ? 1000 : 0,
        .nlink = n->dir ? 2 : 1, .blksize = 4096,
        .atime = st->st_atimespec.tv_sec, .atimensec = st->st_atimespec.tv_nsec,
        .mtime = st->st_mtimespec.tv_sec, .mtimensec = st->st_mtimespec.tv_nsec,
        .ctime = st->st_ctimespec.tv_sec, .ctimensec = st->st_ctimespec.tv_nsec,
    };
}

static bool attributes(Node *n, struct fuse_attr *a)
{
    struct stat st;
    if (fstat(n->fd, &st)) {
        return false;
    }
    fill_attributes(n, &st, a);
    return true;
}

static void attr_timeout(Node *n, uint64_t *sec, uint32_t *nsec)
{
    unsigned ms = (n == nodes || live_nodes < cache_node_limit) ? cache_ms : 0;
    *sec = ms / 1000;
    *nsec = (ms % 1000) * 1000000;
}

static struct fuse_entry_out entry_for(Node *n, const struct stat *st)
{
    struct fuse_entry_out out = { .nodeid = n->id, .generation = 1 };
    attr_timeout(n, &out.attr_valid, &out.attr_valid_nsec);
    out.entry_valid = out.attr_valid;
    out.entry_valid_nsec = out.attr_valid_nsec;
    fill_attributes(n, st, &out.attr);
    n->refs++;
    return out;
}

/* Directory and file handles share a sequence, each with a slot index.
 * The full ID and the owning node are checked on every use. */
static uint64_t next_handle(size_t slot)
{
    _Static_assert(MAX_DIRS <= MAX_HANDLES, "directory index must fit");
    return ++serial * MAX_HANDLES + slot;
}

static Listing *listing(Node *n, uint64_t fh)
{
    size_t i = fh % MAX_HANDLES;
    return fh && i < MAX_DIRS && dirs[i].fh == fh && dirs[i].node == n->id
           ? &dirs[i] : NULL;
}

/* Freeze the order for this one open stream. Cookies are entry indices. */
static int snapshot(Node *n, uint64_t *fh)
{
    size_t i = 0;
    while (i < MAX_DIRS && dirs[i].fh) {
        i++;
    }
    if (i == MAX_DIRS || !inside(n)) {
        return i == MAX_DIRS ? -24 : -2;
    }
    int fd = openat(n->fd, ".", O_DIRECTORY | O_RDONLY | O_CLOEXEC);
    DIR *dir = fd < 0 ? NULL : fdopendir(fd);
    if (!dir) {
        if (fd >= 0) {
            close(fd);
        }
        return -5;
    }
    Listing s = {0};
    size_t cap = 0, bytes = 0, used = 0;
    _Static_assert(MAX_LISTING_BYTES <= UINT32_MAX, "snapshot offsets must fit");
    int error = 0;
    for (;;) {
        errno = 0;
        struct dirent *d = readdir(dir);
        if (!d) {
            error = errno ? -5 : 0;
            break;
        }
        const char *name = d->d_name;
        struct stat st;
        bool dot = !strcmp(name, ".") || !strcmp(name, "..");
        if (d->d_namlen > MAX_NAME_BYTES || (!dot && !visible(name))) {
            continue;
        }
        if (!dot && (fstatat(n->fd, name, &st, AT_SYMLINK_NOFOLLOW) || !allowed(&st))) {
            continue;
        }
        if (s.count == MAX_ENTRIES) {
            error = -75;
            break;
        }
        if (s.count == cap) {
            cap = cap ? cap * 2 : 32;
            uint32_t *grown = realloc(s.offsets, (cap + 1) * sizeof(*grown));
            if (!grown) {
                error = -12;
                break;
            }
            s.offsets = grown;
            s.offsets[0] = 0;
        }
        size_t size = FUSE_DIRENT_ALIGN(FUSE_NAME_OFFSET + d->d_namlen);
        if (used + size > bytes) {
            bytes = bytes ? bytes * 2 : 1024;
            if (bytes < used + size) {
                bytes = used + size;
            }
            if (bytes > MAX_LISTING_BYTES) {
                bytes = MAX_LISTING_BYTES;
            }
            uint8_t *grown = realloc(s.data, bytes);
            if (!grown) {
                error = -12;
                break;
            }
            s.data = grown;
        }
        struct fuse_dirent *entry = (void *)(s.data + used);
        memset(entry, 0, size);
        entry->ino = dot ? (!strcmp(name, ".") ? n->ino : 0) : st.st_ino;
        entry->off = ++s.count;
        entry->type = dot || S_ISDIR(st.st_mode) ? DT_DIR : DT_REG;
        entry->namelen = d->d_namlen;
        memcpy(entry->name, name, d->d_namlen);
        used += size;
        s.offsets[s.count] = used;
    }
    closedir(dir);
    if (!error && !inside(n)) {
        error = -2;
    }
    if (error) {
        clear_listing(&s);
        return error;
    }
    s.fh = next_handle(i);
    *fh = s.fh;
    s.node = n->id;
    dirs[i] = s;
    return 0;
}

static int list_dir(Node *n, const struct fuse_read_in *in, uint8_t *out_data,
                    size_t max_data)
{
    uint64_t fh = in->fh;
    uint64_t offset = in->offset;
    uint32_t req_size = in->size;
    if (req_size > max_data) {
        return -22;
    }
    Listing *s = listing(n, fh);
    if (!s || offset > s->count) {
        return -22;
    }
    if (offset == s->count) {
        return 0;
    }
    uint32_t start = s->offsets[offset];
    size_t end = offset;
    while (end < s->count && s->offsets[end + 1] - start <= req_size) {
        end++;
    }
    size_t size = s->offsets[end] - start;
    memcpy(out_data, s->data + start, size);
    return (int)size;
}

/* Translate Darwin errors to Linux wire values. */
static int file_error(void)
{
    switch (errno) {
    case ENOENT: return -2;
    case EACCES: case EPERM: return -13;
    case EEXIST: return -17;
    case ENOTDIR: return -20;
    case EISDIR: return -21;
    case EINVAL: return -22;
    case EMFILE: return -24;
    case EFBIG: return -27;
    case ENOSPC: return -28;
    case EROFS: return -30;
    case ENAMETOOLONG: return -36;
    case ENOTEMPTY: return -39;
    default: return -5;
    }
}

static Handle *handle(Node *node, uint64_t fh)
{
    Handle *f = &handles[fh % MAX_HANDLES];
    return fh && f->fh == fh && f->node == node->id ? f : NULL;
}

static int handle_fd(Node *node, Handle *f)
{
    return f->writer >= 0 ? f->writer : node->fd;
}

static Handle *free_handle(void)
{
    while (first_handle < MAX_HANDLES && handles[first_handle].fh) {
        first_handle++;
    }
    return first_handle < MAX_HANDLES ? &handles[first_handle] : NULL;
}

static bool same_file(Node *n, int fd)
{
    struct stat st;
    return !fstat(fd, &st) && S_ISREG(st.st_mode) && allowed(&st) && st.st_ino == n->ino;
}

static bool valid_stat(Node *n, const struct stat *st)
{
    char path[PATH_MAX];
    if (!current_path(n, path) || st->st_dev != device ||
        st->st_uid != owner || st->st_ino != n->ino) {
        return false;
    }
    return n->dir ? S_ISDIR(st->st_mode) : (S_ISREG(st->st_mode) && st->st_nlink == 1);
}

static int open_reader(Node *n)
{
    char path[PATH_MAX];
    if (!current_path(n, path) || !same_file(n, n->fd)) {
        return -2;
    }
    return n->fd;
}

static int mark_guest_file(int fd)
{
    if (!quarantine) {
        return 0;
    }
    char mark[64];
    int len = snprintf(mark, sizeof(mark), "0083;%08llx;Guesthouse;", (unsigned long long)time(NULL));
    return fsetxattr(fd, GHFS_QUARANTINE, mark, len, 0, 0);
}

/* Never truncate on open(2). Reopen the current path without symlinks,
 * then match the pinned inode before modifying any data. */
static int open_writer(Node *n)
{
    char path[PATH_MAX];
    if (!current_path(n, path) || !same_file(n, n->fd)) {
        return -13;
    }
    int fd = open(path, O_RDWR | O_NOFOLLOW_ANY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) {
        return file_error();
    }
    if (!same_file(n, fd) || mark_guest_file(fd)) {
        close(fd);
        return -13;
    }
    return fd;
}

static int resize_file(Node *node, int fd, uint64_t size)
{
    char path[PATH_MAX];
    if (size > INT64_MAX) {
        return -27;
    }
    if (!current_path(node, path) || !same_file(node, fd)) {
        return -13;
    }
    return ftruncate(fd, size) ? file_error() : 0;
}

static void bind_handle(Handle *f, Node *node, unsigned access, int fd,
                        bool truncated, struct fuse_open_out *out)
{
    *f = (Handle){ .fh = next_handle(f - handles), .node = node->id, .access = access,
                   .writer = fd == node->fd ? -1 : fd };
    out->fh = f->fh;
    if (shm_mode && cache_ms > 0) {
        /* Host FSEvents invalidation is active: drop FOPEN_DIRECT_IO so Linux
         * serves warm reads from the guest page cache while writes remain
         * write-through (FUSE_WRITEBACK_CACHE is not set). Keep cached pages
         * only when the node is clean and no host FSEvent is pending. */
        uint64_t host_epoch = __atomic_load_n(&shm->hdr.host_epoch, __ATOMIC_ACQUIRE);
        bool clean = !truncated && !node->data_dirty &&
                     node->clean_epoch == global_dirty_epoch &&
                     host_epoch == processed_host_epoch;
        out->open_flags = clean ? FOPEN_KEEP_CACHE : 0;
        if (!clean && host_epoch == processed_host_epoch) {
            node->data_dirty = false;
            node->clean_epoch = global_dirty_epoch;
        }
    } else {
        out->open_flags = writable ? FOPEN_DIRECT_IO : 0;
    }
    /* Writes complete synchronously. Explicit fsync still reaches the host. */
    if (noflush) {
        out->open_flags |= FOPEN_NOFLUSH;
    }
    node->opens++;
}

/* Guest flags have Linux values. All file I/O is positioned. */
static int open_file(Node *node, unsigned flags, struct fuse_open_out *out)
{
    unsigned access = flags & 3;
    bool truncate = flags & 01000;
    if (!writable && (access || truncate)) {
        return -30;
    }
    if (access == 3 || (!access && truncate)) {
        return -22;
    }
    Handle *f = free_handle();
    if (!f) {
        return -24;
    }
    int fd = access ? open_writer(node) : open_reader(node);
    if (fd < 0) {
        return fd;
    }
    if (truncate) {
        int err = resize_file(node, fd, 0);
        if (err) {
            close(fd);
            return err;
        }
        record_guest_write(node, fd);
    }
    bind_handle(f, node, access, fd, truncate, out);
    return 0;
}

#include "fsd-mutations.h"

/* Emit a standard Linux FUSE_NOTIFY_* frame over the shm notify ring. */
static void emit_notify(int32_t code, const void *payload, size_t payload_len)
{
    if (!shm_mode) {
        return;
    }
    size_t total = sizeof(struct fuse_out_header) + payload_len;
    if (total > GHFS_NOTIFY_BYTES) {
        return;
    }
    uint64_t consumed = __atomic_load_n(&shm->hdr.notify_consumed, __ATOMIC_ACQUIRE);
    if (notify_prod - consumed >= GHFS_NOTIFY_RING) {
        __atomic_fetch_add(&shm->hdr.notify_dropped, 1, __ATOMIC_RELAXED);
        return;
    }
    uint16_t slot = (uint16_t)(notify_prod % GHFS_NOTIFY_RING);
    uint8_t *dst = shm->notify_bufs[slot];
    struct fuse_out_header hdr = {
        .len = (uint32_t)total,
        .error = code,
        .unique = 0,
    };
    memcpy(dst, &hdr, sizeof(hdr));
    if (payload_len) {
        memcpy(dst + sizeof(hdr), payload, payload_len);
    }
    __atomic_thread_fence(__ATOMIC_RELEASE);
    uint64_t seq = ++notify_prod;
    __atomic_fetch_add(&shm->hdr.notify_emitted, 1, __ATOMIC_RELEASE);

    struct ghfs_doorbell db = {
        .token = seq,
        .len = (uint32_t)total,
        .error = code,
        .slot = slot,
        .kind = GHFS_DB_NOTIFY,
        .flags = 0,
    };
    pthread_mutex_lock(&output);
    if (!transfer(true, &db, sizeof(db))) {
        _exit(1);
    }
    pthread_mutex_unlock(&output);
}

static void emit_inval_inode(uint64_t nodeid, int64_t off, int64_t len)
{
    struct fuse_notify_inval_inode_out out = {
        .ino = nodeid,
        .off = off,
        .len = len,
    };
    emit_notify(FUSE_NOTIFY_INVAL_INODE, &out, sizeof(out));
}

static void emit_inval_entry(uint64_t parent_id, const char *name, size_t namelen)
{
    if (!namelen || namelen > MAX_NAME_BYTES) {
        return;
    }
    uint8_t buf[sizeof(struct fuse_notify_inval_entry_out) + MAX_NAME_BYTES + 1];
    struct fuse_notify_inval_entry_out out = {
        .parent = parent_id,
        .namelen = (uint32_t)namelen,
        .flags = 0,
    };
    memcpy(buf, &out, sizeof(out));
    memcpy(buf + sizeof(out), name, namelen);
    buf[sizeof(out) + namelen] = '\0';
    emit_notify(FUSE_NOTIFY_INVAL_ENTRY, buf, sizeof(out) + namelen + 1);
}

static bool safe_rel_path(const char *rel)
{
    if (!rel[0] || rel[0] == '/') {
        return false;
    }
    const char *p = rel;
    while (*p) {
        const char *slash = strchr(p, '/');
        size_t clen = slash ? (size_t)(slash - p) : strlen(p);
        if (clen == 0 || (clen == 1 && p[0] == '.') ||
            (clen == 2 && p[0] == '.' && p[1] == '.')) {
            return false;
        }
        if (!slash) {
            break;
        }
        p = slash + 1;
    }
    return true;
}

static void handle_inval(const struct ghfs_doorbell *db)
{
    char rel[GHFS_INVAL_PATH_MAX];
    size_t rel_len = 0;

    if (db->len > 0) {
        if (db->slot >= GHFS_INVAL_RING || db->len >= GHFS_INVAL_PATH_MAX) {
            _exit(1);
        }
        rel_len = db->len;
        __atomic_thread_fence(__ATOMIC_ACQUIRE);
        memcpy(rel, shm->inval_paths[db->slot], rel_len);
        rel[rel_len] = '\0';
        __atomic_fetch_add(&shm->hdr.inval_consumed, 1, __ATOMIC_RELEASE);
    } else {
        rel[0] = '\0';
    }

    if (db->token > processed_host_epoch) {
        processed_host_epoch = db->token;
        __atomic_store_n(&shm->hdr.fsd_epoch, processed_host_epoch, __ATOMIC_RELEASE);
    }

    if ((db->flags & GHFS_DB_FLAG_FULL_INVAL) || rel_len == 0) {
        global_dirty_epoch++;
        nodes[0].data_dirty = true;
        emit_inval_inode(FUSE_ROOT_ID, -1, 0);
        return;
    }

    if (!safe_rel_path(rel)) {
        return;
    }

    /* Resolve parent directory (O(1) via ino_table) and basename. */
    Node *parent = &nodes[0];
    const char *base = rel;
    char *slash = strrchr(rel, '/');
    if (slash) {
        *slash = '\0';
        base = slash + 1;
        struct stat pst;
        if (fstatat(nodes[0].fd, rel, &pst, AT_SYMLINK_NOFOLLOW) == 0 &&
            allowed(&pst) && S_ISDIR(pst.st_mode)) {
            parent = ino_table_find(pst.st_ino);
        } else {
            parent = NULL;
        }
        *slash = '/';
    }
    size_t base_len = strlen(base);

    struct stat st;
    bool removed = (db->flags & GHFS_DB_FLAG_REMOVED) != 0;
    if (fstatat(nodes[0].fd, rel, &st, AT_SYMLINK_NOFOLLOW) == 0) {
        Node *n = allowed(&st) ? ino_table_find(st.st_ino) : NULL;
        if (n) {
            if (!removed && !n->dir && n->has_self_stat &&
                st.st_size == n->self_size &&
                st.st_mtimespec.tv_sec == n->self_mtime.tv_sec &&
                st.st_mtimespec.tv_nsec == n->self_mtime.tv_nsec) {
                /* Echo of the guest's own write; keep guest page cache warm. */
                return;
            }
            n->has_self_stat = false;
            n->data_dirty = true;
            emit_inval_inode(n->id, n->dir ? -1 : 0, 0);
            if (parent && visible(base)) {
                emit_inval_entry(parent->id, base, base_len);
            }
        } else {
            if (removed) {
                /* Atomic host rename over an older pinned inode. */
                global_dirty_epoch++;
            }
            if (parent && visible(base)) {
                parent->data_dirty = true;
                emit_inval_entry(parent->id, base, base_len);
            }
        }
    } else {
        /* Host deleted or renamed the path away. */
        global_dirty_epoch++;
        if (parent && visible(base)) {
            parent->data_dirty = true;
            emit_inval_entry(parent->id, base, base_len);
        }
    }
}

/* Linux wire errors. Darwin's ENOSYS and Linux's ENOSYS differ. */
static int request(const struct fuse_in_header *h, const void *arg,
                   size_t len, uint8_t *out_data, size_t max_out)
{
    uint64_t id = h->nodeid;
    if (h->opcode == FUSE_INIT) {
        const struct fuse_init_in *in = arg;
        if (len < 16 || in->major != 7 || in->minor < 31) {
            return -22;
        }
        reset_nodes();
        noflush = in->minor >= 35;
        /* The guest can queue concurrent lookups and directory reads.
         * The dispatcher still serializes all node and listing changes. */
        uint32_t offered = FUSE_ASYNC_READ | FUSE_BIG_WRITES | FUSE_MAX_PAGES |
                           FUSE_PARALLEL_DIROPS | FUSE_AUTO_INVAL_DATA |
                           (writable ? FUSE_ATOMIC_O_TRUNC : 0);
        struct fuse_init_out init = {
            .major = 7, .minor = noflush ? 35 : 31, .max_readahead = in->max_readahead,
            .flags = in->flags & offered,
            .max_write = writable ? GHFS_MAX_WRITE : 8192,
            .max_pages = GHFS_MAX_PAGES, .time_gran = 1,
            .max_background = FS_DEPTH, .congestion_threshold = (FS_DEPTH * 3) / 4,
        };
        memcpy(out_data, &init, sizeof(init));
        return sizeof(init);
    }
    if (h->opcode == FUSE_DESTROY) {
        reset_nodes();
        return 0;
    }
    if (h->opcode == FUSE_BATCH_FORGET) {
        const struct fuse_batch_forget_in *in = arg;
        const struct fuse_forget_one *list = (const void *)(in + 1);
        if (len < sizeof(*in) || in->count > (len - sizeof(*in)) / sizeof(*list)) {
            return -22;
        }
        for (size_t i = 0; i < in->count; i++) {
            forget(find_node(list[i].nodeid), list[i].nlookup);
        }
        return 0;
    }
    Node *node = find_node(id);
    if (!node) {
        return -2;
    }
    switch (h->opcode) {
    case FUSE_STATFS: {
        struct statvfs stats;
        if (fstatvfs(nodes[0].fd, &stats)) {
            return -5;
        }
        struct fuse_statfs_out out = { .st = {
            .blocks = stats.f_blocks, .bfree = stats.f_bfree, .bavail = stats.f_bavail,
            .files = stats.f_files, .ffree = stats.f_ffree,
            .bsize = stats.f_bsize, .frsize = stats.f_frsize, .namelen = 255,
        } };
        memcpy(out_data, &out, sizeof(out));
        return sizeof(out);
    }
    case FUSE_FORGET: {
        const struct fuse_forget_in *in = arg;
        if (len < sizeof(*in)) {
            return -22;
        }
        forget(node, in->nlookup);
        return 0;
    }
    case FUSE_LOOKUP: {
        if (!len || len > 256 || memchr(arg, 0, len) != (const char *)arg + len - 1) {
            return -22;
        }
        Node *child;
        struct stat st;
        int err = lookup(node, arg, &child, &st);
        if (err) {
            /* Leave negative lookups uncached so new host files appear at once. */
            return err;
        }
        struct fuse_entry_out out = entry_for(child, &st);
        memcpy(out_data, &out, sizeof(out));
        return sizeof(out);
    }
    case FUSE_GETATTR: {
        const struct fuse_getattr_in *in = arg;
        if (len < sizeof(*in)) {
            return -22;
        }
        if ((in->getattr_flags & FUSE_GETATTR_FH) &&
            (node->dir ? !listing(node, in->fh) : !handle(node, in->fh))) {
            return -9;
        }
        struct stat st;
        if (fstat(node->fd, &st)) {
            return -5;
        }
        bool open_unlinked = node->opens && !node->dir && !st.st_nlink &&
                             S_ISREG(st.st_mode) && st.st_dev == device &&
                             st.st_uid == owner && st.st_ino == node->ino;
        if (!valid_stat(node, &st) && !open_unlinked) {
            return -2;
        }
        struct fuse_attr_out out = {0};
        attr_timeout(node, &out.attr_valid, &out.attr_valid_nsec);
        fill_attributes(node, &st, &out.attr);
        memcpy(out_data, &out, sizeof(out));
        return sizeof(out);
    }
    case FUSE_OPEN:
    case FUSE_OPENDIR: {
        const struct fuse_open_in *in = arg;
        if (len < sizeof(*in) || node->dir != (h->opcode == FUSE_OPENDIR)) {
            return -22;
        }
        if (node->dir && (in->flags & (3 | 01000))) {
            return writable ? -21 : -30;
        }
        struct fuse_open_out out = {0};
        int err = node->dir ? snapshot(node, &out.fh) : open_file(node, in->flags, &out);
        if (err) {
            return err;
        }
        if (node->dir) {
            node->opens++;
        }
        memcpy(out_data, &out, sizeof(out));
        return sizeof(out);
    }
    case FUSE_READDIR: {
        const struct fuse_read_in *in = arg;
        if (len < sizeof(*in) || !node->dir || !node->opens || in->size > MAX_READ) {
            return -22;
        }
        return list_dir(node, in, out_data, max_out);
    }
    case FUSE_RELEASE:
    case FUSE_RELEASEDIR: {
        const struct fuse_release_in *in = arg;
        if (len < sizeof(*in) || !node->opens || node->dir != (h->opcode == FUSE_RELEASEDIR)) {
            return -22;
        }
        if (node->dir) {
            Listing *s = listing(node, in->fh);
            if (!s) {
                return -9;
            }
            clear_listing(s);
        } else {
            Handle *f = handle(node, in->fh);
            if (!f) {
                return -9;
            }
            if (f->writer >= 0) {
                close(f->writer);
            }
            f->fh = 0;
            size_t slot = f - handles;
            if (slot < first_handle) {
                first_handle = slot;
            }
        }
        node->opens--;
        forget(node, 0);
        return 0;
    }
    case FUSE_FLUSH: {
        const struct fuse_flush_in *in = arg;
        return len >= sizeof(*in) && handle(node, in->fh) ? 0 : -9;
    }
    case FUSE_FSYNC:
    case FUSE_FSYNCDIR: {
        const struct fuse_fsync_in *in = arg;
        if (len < sizeof(*in) || node->dir != (h->opcode == FUSE_FSYNCDIR)) {
            return -22;
        }
        Handle *f = handle(node, in->fh);
        if (node->dir ? !listing(node, in->fh) : !f) {
            return -9;
        }
        if (!writable) {
            return 0;
        }
        int ret;
        do {
            ret = fsync(node->dir ? node->fd : handle_fd(node, f));
        } while (ret && errno == EINTR);
        return ret ? file_error() : 0;
    }
    case FUSE_WRITE:
        return writable ? write_file(node, arg, len, out_data) : -30;
    case FUSE_CREATE:
    case FUSE_MKDIR:
        return writable ? create_entry(node, arg, len, h->opcode == FUSE_MKDIR, out_data) : -30;
    case FUSE_SETATTR: {
        const struct fuse_setattr_in *in = arg;
        if (!writable) {
            return -30;
        }
        if (len < sizeof(*in)) {
            return -22;
        }
        int err = set_attributes(node, in);
        if (err) {
            return err;
        }
        struct fuse_attr_out out = {0};
        if (!attributes(node, &out.attr)) {
            return -5;
        }
        attr_timeout(node, &out.attr_valid, &out.attr_valid_nsec);
        memcpy(out_data, &out, sizeof(out));
        return sizeof(out);
    }
    case FUSE_UNLINK:
    case FUSE_RMDIR: {
        if (!writable) {
            return -30;
        }
        int err = check_name(node, arg, len, false);
        if (err) {
            return err;
        }
        int flags = h->opcode == FUSE_RMDIR ? AT_REMOVEDIR : 0;
        return unlinkat(node->fd, arg, flags) ? file_error() : 0;
    }
    case FUSE_RENAME:
    case FUSE_RENAME2:
        return writable ? rename_entry(node, arg, len, h->opcode == FUSE_RENAME2) : -30;
    case FUSE_SETXATTR:
    case FUSE_REMOVEXATTR:
    case FUSE_FALLOCATE:
    case FUSE_COPY_FILE_RANGE:
    case FUSE_MKNOD:
    case FUSE_LINK:
    case FUSE_SYMLINK:
        return writable ? -95 : -30;
    default:
        return -38;
    }
}

static bool transfer(bool send, void *buf, size_t len)
{
    uint8_t *p = buf;
    while (len) {
        ssize_t n = send ? write(STDOUT_FILENO, p, len) : read(STDIN_FILENO, p, len);
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n <= 0) {
            return false;
        }
        p += n;
        len -= n;
    }
    return true;
}

/* Only the dispatcher touches nodes and listings. A worker owns an FD
 * and immutable arguments, even if a later RELEASE drops the last ref. */
typedef struct {
    int fd;
    uint16_t slot;
    uint8_t worker_idx;
    bool jumbo;
    uint64_t token;
    uint8_t *rep_base;
    struct fuse_read_in in;
} Job;

static void respond_pipe(struct ghfs_reply *buf, uint64_t token, int ret)
{
    buf->h = (struct fuse_out_header){
        .len = sizeof(buf->h) + (ret > 0 ? (uint32_t)ret : 0),
        .error = ret < 0 ? ret : 0, .unique = token,
    };
    pthread_mutex_lock(&output);
    if (!transfer(true, buf, buf->h.len)) {
        _exit(1);
    }
    pthread_mutex_unlock(&output);
}

static void respond_shm(uint8_t *rep_base, uint16_t slot, uint64_t token,
                        int ret, bool jumbo)
{
    struct fuse_out_header hdr = {
        .len = sizeof(hdr) + (ret > 0 ? (uint32_t)ret : 0),
        .error = ret < 0 ? ret : 0,
        .unique = token,
    };
    memcpy(rep_base, &hdr, sizeof(hdr));
    __atomic_thread_fence(__ATOMIC_RELEASE);
    struct ghfs_doorbell db = {
        .token = token,
        .len = hdr.len,
        .error = hdr.error,
        .slot = slot,
        .kind = GHFS_DB_REP,
        .flags = jumbo ? GHFS_DB_FLAG_JUMBO : 0,
    };
    pthread_mutex_lock(&output);
    if (!transfer(true, &db, sizeof(db))) {
        _exit(1);
    }
    pthread_mutex_unlock(&output);
}

static int perform(const Job *job, uint8_t *out_data)
{
    const struct fuse_read_in *in = &job->in;
    size_t done = 0;
    while (done < in->size) {
        ssize_t n = pread(job->fd, out_data + done, in->size - done,
                          in->offset + done);
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0) {
            return -5;
        }
        if (n == 0) {
            break;
        }
        done += (size_t)n;
    }
    return (int)done;
}

static void respond_pipe_err(uint64_t token, int err)
{
    struct fuse_out_header h = {
        .len = sizeof(h),
        .error = err,
        .unique = token,
    };
    pthread_mutex_lock(&output);
    if (!transfer(true, &h, sizeof(h))) {
        _exit(1);
    }
    pthread_mutex_unlock(&output);
}

static void run_job_pipe(void *opaque)
{
    Job *job = opaque;
    struct ghfs_reply *buf = pipe_worker_bufs[job->worker_idx];
    if (!buf) {
        buf = malloc(sizeof(*buf));
        if (!buf) {
            close(job->fd);
            respond_pipe_err(job->token, -12);
            free(job);
            return;
        }
        pipe_worker_bufs[job->worker_idx] = buf;
    }
    int ret = perform(job, buf->data);
    close(job->fd);
    respond_pipe(buf, job->token, ret);
    free(job);
}

static void run_job_shm(void *opaque)
{
    Job *job = opaque;
    int ret = perform(job, job->rep_base + sizeof(struct fuse_out_header));
    close(job->fd);
    respond_shm(job->rep_base, job->slot, job->token, ret, job->jumbo);
    free(job);
}

static void submit_pipe(const struct ghfs_request *r)
{
    const struct fuse_in_header *h = &r->h;
    size_t len = h->len - sizeof(*h);
    if (h->opcode == FUSE_INIT || h->opcode == FUSE_DESTROY) {
        dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
    }
    if (h->opcode != FUSE_READ) {
        respond_pipe(pipe_reply, h->unique,
                     request(h, r->args, len, pipe_reply->data, MAX_READ));
        return;
    }
    Node *node = find_node(h->nodeid);
    if (!node) {
        respond_pipe(pipe_reply, h->unique, -2);
        return;
    }
    Job job = { .token = h->unique, .worker_idx = (uint8_t)(h->unique % GHFS_WORKERS) };
    if (len < sizeof(job.in) || node->dir || !node->opens) {
        respond_pipe(pipe_reply, h->unique, -22);
        return;
    }
    memcpy(&job.in, r->args, sizeof(job.in));
    Handle *f = handle(node, job.in.fh);
    if (!f || f->access == 1) {
        respond_pipe(pipe_reply, h->unique, -9);
        return;
    }
    if (job.in.size > MAX_READ || job.in.offset > INT64_MAX - job.in.size) {
        respond_pipe(pipe_reply, h->unique, -22);
        return;
    }
    job.fd = handle_fd(node, f);
    if (job.in.size <= 64 * 1024) {
        respond_pipe(pipe_reply, h->unique, perform(&job, pipe_reply->data));
        return;
    }
    Job *copy = malloc(sizeof(job));
    if (!copy) {
        respond_pipe(pipe_reply, h->unique, -12);
        return;
    }
    *copy = job;
    copy->fd = dup(job.fd);
    if (copy->fd < 0) {
        free(copy);
        respond_pipe(pipe_reply, h->unique, -24);
        return;
    }
    dispatch_group_async_f(group, workers[copy->worker_idx], copy, run_job_pipe);
}

static void submit_shm(const struct ghfs_doorbell *db)
{
    if (db->slot >= FS_DEPTH || db->len < sizeof(struct fuse_in_header) ||
        db->len > sizeof(struct ghfs_request)) {
        _exit(1);
    }
    uint16_t slot = db->slot;
    bool jumbo = (db->flags & GHFS_DB_FLAG_JUMBO) != 0;
    uint8_t *slot_base = shm->slots[slot].data;
    uint8_t *rep_base = jumbo ? shm->jumbo : slot_base;
    size_t rep_max_data = jumbo ? MAX_READ : GHFS_SLOT_MAX_READ;

    __atomic_thread_fence(__ATOMIC_ACQUIRE);
    struct fuse_in_header h;
    memcpy(&h, slot_base, sizeof(h));
    if (h.len != db->len) {
        _exit(1);
    }
    size_t len = h.len - sizeof(h);
    const void *arg = slot_base + sizeof(h);

    if (h.opcode == FUSE_INIT || h.opcode == FUSE_DESTROY) {
        dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
    }
    if (h.opcode != FUSE_READ) {
        int ret = request(&h, arg, len, rep_base + sizeof(struct fuse_out_header), rep_max_data);
        respond_shm(rep_base, slot, db->token, ret, jumbo);
        return;
    }
    Node *node = find_node(h.nodeid);
    if (!node) {
        respond_shm(rep_base, slot, db->token, -2, jumbo);
        return;
    }
    Job job = {
        .slot = slot,
        .worker_idx = (uint8_t)(slot % GHFS_WORKERS),
        .jumbo = jumbo,
        .token = db->token,
        .rep_base = rep_base,
    };
    if (len < sizeof(job.in) || node->dir || !node->opens) {
        respond_shm(rep_base, slot, db->token, -22, jumbo);
        return;
    }
    memcpy(&job.in, arg, sizeof(job.in));
    Handle *f = handle(node, job.in.fh);
    if (!f || f->access == 1) {
        respond_shm(rep_base, slot, db->token, -9, jumbo);
        return;
    }
    if (job.in.size > rep_max_data || job.in.size > MAX_READ ||
        job.in.offset > INT64_MAX - job.in.size) {
        respond_shm(rep_base, slot, db->token, -22, jumbo);
        return;
    }
    job.fd = handle_fd(node, f);
    if (job.in.size <= 64 * 1024) {
        int ret = perform(&job, rep_base + sizeof(struct fuse_out_header));
        respond_shm(rep_base, slot, db->token, ret, jumbo);
        return;
    }
    Job *copy = malloc(sizeof(job));
    if (!copy) {
        respond_shm(rep_base, slot, db->token, -12, jumbo);
        return;
    }
    *copy = job;
    copy->fd = dup(job.fd);
    if (copy->fd < 0) {
        free(copy);
        respond_shm(rep_base, slot, db->token, -24, jumbo);
        return;
    }
    dispatch_group_async_f(group, workers[copy->worker_idx], copy, run_job_shm);
}

/* Before opening the export, require only the two anonymous pipes, stderr for
 * startup diagnostics, and (in --shm mode) the inherited POSIX shm fd on slot 3.
 * Check one extra slot to catch overflow. */
static bool service_pipes(bool expect_shm)
{
    struct proc_fdinfo fds[5];
    int expected = expect_shm ? 4 : 3;
    int bytes = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, fds, sizeof(fds));
    if (bytes != expected * (int)sizeof(*fds)) {
        return false;
    }
    bool saw_in = false, saw_out = false, saw_err = false, saw_shm = false;
    for (int i = 0; i < expected; i++) {
        int fd = fds[i].proc_fd;
        uint32_t type = fds[i].proc_fdtype;
        if (fd == STDIN_FILENO && type == PROX_FDTYPE_PIPE) {
            saw_in = true;
        } else if (fd == STDOUT_FILENO && type == PROX_FDTYPE_PIPE) {
            saw_out = true;
        } else if (fd == STDERR_FILENO) {
            saw_err = true;
        } else if (expect_shm && fd == GHFS_SHM_FD && type == PROX_FDTYPE_PSHM) {
            saw_shm = true;
        } else {
            return false;
        }
    }
    return saw_in && saw_out && saw_err && (!expect_shm || saw_shm);
}

static int run_pipe_loop(void)
{
    pipe_reply = malloc(sizeof(*pipe_reply));
    struct ghfs_request *r = malloc(sizeof(*r));
    if (!pipe_reply || !r) {
        return 1;
    }
    uint8_t *bytes = (uint8_t *)r;
    size_t used = 0;
    for (;;) {
        while (used < sizeof(r->h)) {
            ssize_t n = read(STDIN_FILENO, bytes + used, 8192 - used);
            if (n < 0 && errno == EINTR) {
                continue;
            }
            if (n <= 0) {
                dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
                return n == 0 && !used ? 0 : 1;
            }
            used += (size_t)n;
        }
        size_t len = r->h.len;
        if (len < sizeof(r->h) || len > sizeof(*r)) {
            return 1;
        }
        if (used < len) {
            if (!transfer(false, bytes + used, len - used)) {
                return 1;
            }
            used = len;
        }
        submit_pipe(r);
        used -= len;
        if (used) {
            memmove(bytes, bytes + len, used);
        }
    }
}

static int run_shm_loop(void)
{
    uint8_t buf[FS_DEPTH * 2 * sizeof(struct ghfs_doorbell)];
    size_t used = 0;
    for (;;) {
        while (used < sizeof(struct ghfs_doorbell)) {
            ssize_t n = read(STDIN_FILENO, buf + used, sizeof(buf) - used);
            if (n < 0 && errno == EINTR) {
                continue;
            }
            if (n <= 0) {
                dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
                return n == 0 && !used ? 0 : 1;
            }
            used += (size_t)n;
        }
        size_t pos = 0;
        while (used - pos >= sizeof(struct ghfs_doorbell)) {
            struct ghfs_doorbell db;
            memcpy(&db, buf + pos, sizeof(db));
            pos += sizeof(db);
            if (db.kind == GHFS_DB_REQ) {
                submit_shm(&db);
            } else if (db.kind == GHFS_DB_INVAL) {
                handle_inval(&db);
            } else {
                return 1;
            }
        }
        used -= pos;
        if (used) {
            memmove(buf, buf + pos, used);
        }
    }
}

int main(int argc, char **argv)
{
    int argi = 1;
    if (argc > 1 && !strcmp(argv[1], "--shm")) {
        shm_mode = true;
        argi = 2;
    }
    int rem = argc - argi;
    if ((rem != 2 && rem != 3) || argv[argi + 1][0] != '/' || !argv[argi + 1][1] ||
        !service_pipes(shm_mode)) {
        return 1;
    }
    const char *mode_arg = argv[argi];
    const char *path_arg = argv[argi + 1];
    if (rem == 3) {
        const char *cache_arg = argv[argi + 2];
        if (!cache_arg[0] || cache_arg[strspn(cache_arg, "0123456789")]) {
            return 1;
        }
        errno = 0;
        unsigned long ms = strtoul(cache_arg, NULL, 10);
        if (errno || ms > GHFS_MAX_CACHE_MS) {
            return 1;
        }
        cache_ms = (unsigned)ms;
    }
    umask(0077);
    quarantine = !strcmp(mode_arg, "--sandbox-quarantine-rw") ||
                 !strcmp(mode_arg, "--sandbox-project-quarantine-rw");
    project = !strcmp(mode_arg, "--sandbox-project") || !strcmp(mode_arg, "--sandbox-project-rw") ||
              !strcmp(mode_arg, "--sandbox-project-quarantine-rw");
    writable = quarantine || !strcmp(mode_arg, "--sandbox-rw") || !strcmp(mode_arg, "--sandbox-project-rw");
    if (!project && !writable && strcmp(mode_arg, "--sandbox")) {
        return 1;
    }

    /* Map the bounded POSIX shm transfer slab and close its descriptor BEFORE
     * entering the Seatbelt sandbox. The helper never maps guest RAM. */
    if (shm_mode) {
        struct stat shm_st;
        if (fstat(GHFS_SHM_FD, &shm_st) != 0 || shm_st.st_size != (off_t)sizeof(struct ghfs_shm)) {
            return 1;
        }
        void *mapped = mmap(NULL, sizeof(struct ghfs_shm), PROT_READ | PROT_WRITE,
                            MAP_SHARED, GHFS_SHM_FD, 0);
        if (mapped == MAP_FAILED) {
            return 1;
        }
        if (close(GHFS_SHM_FD) != 0) {
            return 1;
        }
        shm = mapped;
        if (shm->hdr.magic != GHFS_SHM_MAGIC || shm->hdr.version != GHFS_SHM_VERSION ||
            shm->hdr.depth != FS_DEPTH || shm->hdr.slot_bytes != GHFS_SLOT_BYTES ||
            shm->hdr.jumbo_bytes != GHFS_JUMBO_BYTES) {
            return 1;
        }
    }

    /* GUI launches can inherit a 256-FD soft limit. One live lookup pins
     * one descriptor, even when the file is closed in the guest. Raise the
     * limit to cover MAX_NODES plus handles and bound the cache limit if the
     * OS enforces a lower ceiling. */
    struct rlimit limit;
    if (!getrlimit(RLIMIT_NOFILE, &limit)) {
        if (limit.rlim_cur < GHFS_NOFILE_TARGET) {
            static const rlim_t tries[] = { GHFS_NOFILE_TARGET, 16384, 10240, 4096 };
            for (size_t i = 0; i < sizeof(tries) / sizeof(*tries); i++) {
                rlim_t target = limit.rlim_max < tries[i] ? limit.rlim_max : tries[i];
                if (target <= limit.rlim_cur) {
                    break;
                }
                struct rlimit next = { .rlim_cur = target, .rlim_max = limit.rlim_max };
                if (!setrlimit(RLIMIT_NOFILE, &next)) {
                    limit = next;
                    break;
                }
            }
        }
        if (limit.rlim_cur < GHFS_NOFILE_TARGET) {
            size_t avail = limit.rlim_cur > GHFS_NOFILE_RESERVE
                           ? (size_t)(limit.rlim_cur - GHFS_NOFILE_RESERVE) : 0;
            size_t bounded = avail * 3 / 4;
            if (bounded < cache_node_limit) {
                cache_node_limit = bounded;
            }
        }
    }
    signal(SIGPIPE, SIG_IGN);
    struct stat st;
    int fd = open(path_arg, O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC);
    if (fd < 0 || fstat(fd, &st) || st.st_uid != getuid()) {
        return 1;
    }
    int devnull = open("/dev/null", O_WRONLY | O_CLOEXEC);
    if (devnull < 0) {
        return 1;
    }
    if (!sandbox_export(fd, writable, project, quarantine, export_path)) {
        fprintf(stderr, "guesthouse-fsd: cannot sandbox the shared folder\n");
        return 1;
    }
    if (dup2(devnull, STDERR_FILENO) < 0 || close(devnull)) {
        return 1;
    }
    nodes[0] = (Node){ .id = FUSE_ROOT_ID, .ino = st.st_ino, .fd = fd, .dir = true };
    device = st.st_dev;
    /* The helper never changes credentials. Compare each fresh stat
     * against the owner verified at startup. */
    owner = st.st_uid;
    group = dispatch_group_create();
    for (unsigned i = 0; i < GHFS_WORKERS; i++) {
        workers[i] = dispatch_queue_create("guesthouse-fsd.io", DISPATCH_QUEUE_SERIAL);
    }
    return shm_mode ? run_shm_loop() : run_pipe_loop();
}
