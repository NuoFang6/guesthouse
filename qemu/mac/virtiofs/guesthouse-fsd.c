/* SPDX-License-Identifier: GPL-2.0-or-later */
/* VirtIO-FS for a directory selected on the Mac. The dispatcher
 * owns all mutations and handle state. Workers read from duplicated descriptors. */
#include <dirent.h>
#include <dispatch/dispatch.h>
#include <errno.h>
#include <pthread.h>
#include <fcntl.h>
#include <limits.h>
#include <libproc.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>
#include "fsd-sandbox.h"
#include "wire.h"

#define MAX_NODES 2048
#define MAX_DIRS 32
#define MAX_HANDLES 1024
#define MAX_ENTRIES 8192
#define MAX_NAME_BYTES 255
#define MAX_LISTING_BYTES (MAX_ENTRIES * FUSE_DIRENT_ALIGN(FUSE_NAME_OFFSET + MAX_NAME_BYTES))

typedef struct Node {
    uint64_t id, refs, opens;
    ino_t ino;
    struct Node *next;
    int fd;
    bool dir;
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

static bool writable, project, noflush, quarantine;
static char export_path[PATH_MAX];
static Handle handles[MAX_HANDLES];
static size_t first_handle;
static Node nodes[MAX_NODES];
static Node *by_ino[MAX_NODES];
static size_t first_free = 1;
static Listing dirs[MAX_DIRS];
static dev_t device;
static uid_t owner;
static uint64_t serial = FUSE_ROOT_ID;
static dispatch_group_t group;
static dispatch_queue_t workers[FS_DEPTH];
static pthread_mutex_t output = PTHREAD_MUTEX_INITIALIZER;
static struct ghfs_reply buffers[FS_DEPTH];
static struct ghfs_reply reply;

static Node *find_node(uint64_t id)
{
    /* A reused slot must never accept its previous ID. */
    Node *n = id == FUSE_ROOT_ID ? nodes : &nodes[id % MAX_NODES];
    return id && n->id == id ? n : NULL;
}

/* All pinned children are on the export device. Only identity is indexed,
 * never names or attributes, which can change between requests. */
static void pin_node(Node *n, int fd, const struct stat *st)
{
    Node **head = &by_ino[st->st_ino % MAX_NODES];
    *n = (Node){ .id = ++serial * MAX_NODES + (n - nodes), .ino = st->st_ino,
                 .fd = fd, .dir = S_ISDIR(st->st_mode), .next = *head };
    *head = n;
}

static void forget(Node *n, uint64_t count)
{
    if (!n || n == nodes) {
        return;
    }
    n->refs = count < n->refs ? n->refs - count : 0;
    if (!n->refs && !n->opens) {
        Node **link = &by_ino[n->ino % MAX_NODES];
        while (*link != n) {
            link = &(*link)->next;
        }
        *link = n->next;
        close(n->fd);
        n->id = 0;
        size_t slot = n - nodes;
        if (slot < first_free) {
            first_free = slot;
        }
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
    for (size_t i = 1; i < MAX_NODES; i++) {
        if (nodes[i].id) {
            close(nodes[i].fd);
            nodes[i].id = 0;
        }
    }
    memset(by_ino, 0, sizeof(by_ino));
    first_free = 1;
    first_handle = 0;
    nodes[0].opens = 0;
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

static Node *free_node(void)
{
    while (first_free < MAX_NODES && nodes[first_free].id) {
        first_free++;
    }
    return first_free < MAX_NODES ? &nodes[first_free] : NULL;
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
    for (Node *n = by_ino[ino % MAX_NODES]; n; n = n->next) {
        if (n->ino == ino) {
            *result = n;
            return 0;
        }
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

static int list_dir(Node *n, const struct fuse_read_in *in)
{
    Listing *s = listing(n, in->fh);
    if (!s || in->offset > s->count) {
        return -22;
    }
    if (in->offset == s->count) {
        return 0;
    }
    uint32_t start = s->offsets[in->offset];
    size_t end = in->offset;
    while (end < s->count && s->offsets[end + 1] - start <= in->size) {
        end++;
    }
    size_t size = s->offsets[end] - start;
    memcpy(reply.data, s->data + start, size);
    return size;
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
                        struct fuse_open_out *out)
{
    *f = (Handle){ .fh = next_handle(f - handles), .node = node->id, .access = access,
                   .writer = fd == node->fd ? -1 : fd };
    out->fh = f->fh;
    out->open_flags = writable ? FOPEN_DIRECT_IO : 0;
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
    }
    bind_handle(f, node, access, fd, out);
    return 0;
}

#include "fsd-mutations.h"

/* Linux wire errors. Darwin's ENOSYS and Linux's ENOSYS differ. */
static int request(const struct fuse_in_header *h, const void *arg,
                   size_t len)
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
        struct fuse_init_out init = {
            .major = 7, .minor = noflush ? 35 : 31, .max_readahead = in->max_readahead,
            .flags = in->flags & (FUSE_ASYNC_READ | FUSE_BIG_WRITES | FUSE_MAX_PAGES |
                                  FUSE_PARALLEL_DIROPS |
                                  (writable ? FUSE_ATOMIC_O_TRUNC : 0)),
            .max_write = writable ? GHFS_MAX_WRITE : 8192,
            .max_pages = GHFS_MAX_PAGES, .time_gran = 1,
            .max_background = 16, .congestion_threshold = 12,
        };
        memcpy(reply.data, &init, sizeof(init));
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
        memcpy(reply.data, &out, sizeof(out));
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
            return err;
        }
        struct fuse_entry_out out = { .nodeid = child->id, .generation = 1 };
        fill_attributes(child, &st, &out.attr);
        child->refs++;
        memcpy(reply.data, &out, sizeof(out));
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
        fill_attributes(node, &st, &out.attr);
        memcpy(reply.data, &out, sizeof(out));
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
        memcpy(reply.data, &out, sizeof(out));
        return sizeof(out);
    }
    case FUSE_READDIR: {
        const struct fuse_read_in *in = arg;
        if (len < sizeof(*in) || !node->dir || !node->opens || in->size > MAX_READ) {
            return -22;
        }
        return list_dir(node, in);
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
        return writable ? write_file(node, arg, len) : -30;
    case FUSE_CREATE:
    case FUSE_MKDIR:
        return writable ? create_entry(node, arg, len, h->opcode == FUSE_MKDIR) : -30;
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
        memcpy(reply.data, &out, sizeof(out));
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
    uint64_t token;
    struct fuse_read_in in;
} Job;

static void respond(struct ghfs_reply *buf, uint64_t token, int ret)
{
    buf->h = (struct fuse_out_header){
        .len = sizeof(buf->h) + (ret > 0 ? ret : 0),
        .error = ret < 0 ? ret : 0, .unique = token,
    };
    pthread_mutex_lock(&output);
    if (!transfer(true, buf, buf->h.len)) {
        _exit(1);
    }
    pthread_mutex_unlock(&output);
}

static int perform(Job *job, struct ghfs_reply *buf)
{
    const struct fuse_read_in *in = &job->in;
    size_t done = 0;
    while (done < in->size) {
        ssize_t n = pread(job->fd, buf->data + done, in->size - done,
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
        done += n;
    }
    return done;
}

static void run_job(void *opaque)
{
    Job *job = opaque;
    struct ghfs_reply *buf = &buffers[job->token % FS_DEPTH];
    int ret = perform(job, buf);
    close(job->fd);
    respond(buf, job->token, ret);
    free(job);
}

static void submit(const struct ghfs_request *r)
{
    const struct fuse_in_header *h = &r->h;
    size_t len = h->len - sizeof(*h);
    if (h->opcode == FUSE_INIT || h->opcode == FUSE_DESTROY) {
        dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
    }
    if (h->opcode != FUSE_READ) {
        respond(&reply, h->unique, request(h, r->args, len));
        return;
    }
    Node *node = find_node(h->nodeid);
    if (!node) {
        respond(&reply, h->unique, -2);
        return;
    }
    Job job = { .token = h->unique };
    if (len < sizeof(job.in) || node->dir || !node->opens) {
        respond(&reply, h->unique, -22);
        return;
    }
    memcpy(&job.in, r->args, sizeof(job.in));
    Handle *f = handle(node, job.in.fh);
    if (!f || f->access == 1) {
        respond(&reply, h->unique, -9);
        return;
    }
    if (job.in.size > MAX_READ || job.in.offset > INT64_MAX - job.in.size) {
        respond(&reply, h->unique, -22);
        return;
    }
    job.fd = handle_fd(node, f);
    /* A small read can borrow the handle and dispatcher buffer until
     * submit returns. Only workers can outlive a subsequent RELEASE. */
    if (job.in.size <= 64 * 1024) {
        respond(&reply, h->unique, perform(&job, &reply));
        return;
    }
    Job *copy = malloc(sizeof(job));
    if (!copy) {
        respond(&reply, h->unique, -12);
        return;
    }
    *copy = job;
    copy->fd = dup(job.fd);
    if (copy->fd < 0) {
        free(copy);
        respond(&reply, h->unique, -24);
        return;
    }
    dispatch_group_async_f(group, workers[h->unique % FS_DEPTH], copy, run_job);
}

/* Before opening the export, require only the two anonymous pipes and
 * stderr for startup diagnostics. Check one extra slot to catch overflow. */
static bool service_pipes(void)
{
    struct proc_fdinfo fds[4];
    int bytes = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, fds, sizeof(fds));
    if (bytes != 3 * sizeof(*fds)) {
        return false;
    }
    for (unsigned i = 0; i < 3; i++) {
        if (fds[i].proc_fd != STDERR_FILENO &&
            (fds[i].proc_fdtype != PROX_FDTYPE_PIPE ||
             (fds[i].proc_fd != STDIN_FILENO && fds[i].proc_fd != STDOUT_FILENO))) {
            return false;
        }
    }
    return true;
}

int main(int argc, char **argv)
{
    if (argc != 3 || argv[2][0] != '/' || !argv[2][1] || !service_pipes()) {
        return 1;
    }
    umask(0077);
    quarantine = !strcmp(argv[1], "--sandbox-quarantine-rw") ||
                 !strcmp(argv[1], "--sandbox-project-quarantine-rw");
    project = !strcmp(argv[1], "--sandbox-project") || !strcmp(argv[1], "--sandbox-project-rw") ||
              !strcmp(argv[1], "--sandbox-project-quarantine-rw");
    writable = quarantine || !strcmp(argv[1], "--sandbox-rw") || !strcmp(argv[1], "--sandbox-project-rw");
    if (!project && !writable && strcmp(argv[1], "--sandbox")) {
        return 1;
    }
    /* GUI launches can inherit a 256-FD soft limit. One live lookup pins
     * one descriptor, even when the file is closed in the guest. */
    struct rlimit limit;
    if (!getrlimit(RLIMIT_NOFILE, &limit) && limit.rlim_cur < 4096) {
        limit.rlim_cur = limit.rlim_max < 4096 ? limit.rlim_max : 4096;
        setrlimit(RLIMIT_NOFILE, &limit);
    }
    signal(SIGPIPE, SIG_IGN);
    struct stat st;
    int fd = open(argv[2], O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC);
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
    for (unsigned i = 0; i < FS_DEPTH; i++) {
        workers[i] = dispatch_queue_create("guesthouse-fsd.io", DISPATCH_QUEUE_SERIAL);
    }
    /* A single pipe read usually contains the entire request. Keep any
     * following frames aligned and only read the missing tail of a large
     * write. submit() never retains pointers into the request. */
    static struct ghfs_request r;
    uint8_t *bytes = (uint8_t *)&r;
    size_t used = 0;
    for (;;) {
        while (used < sizeof(r.h)) {
            ssize_t n = read(STDIN_FILENO, bytes + used, 8192 - used);
            if (n < 0 && errno == EINTR) {
                continue;
            }
            if (n <= 0) {
                return n == 0 && !used ? 0 : 1;
            }
            used += n;
        }
        size_t len = r.h.len;
        if (len < sizeof(r.h) || len > sizeof(r)) {
            return 1;
        }
        if (used < len) {
            if (!transfer(false, bytes + used, len - used)) {
                return 1;
            }
            used = len;
        }
        submit(&r);
        used -= len;
        if (used) {
            memmove(bytes, bytes + len, used);
        }
    }
}
