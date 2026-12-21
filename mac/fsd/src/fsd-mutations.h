/* SPDX-License-Identifier: GPL-2.0-or-later */
#pragma once

static bool component(const char *name, size_t len)
{
    return len >= 2 && len <= 256 && !memchr(name, '/', len) &&
           memchr(name, 0, len) == name + len - 1 && visible(name);
}

static int create_entry(Node *parent, const void *arg, size_t len, bool dir,
                        uint8_t *out_data)
{
    const struct fuse_create_in *in = arg;
    const struct fuse_mkdir_in *mkdir_in = arg;
    size_t prefix = dir ? sizeof(*mkdir_in) : sizeof(*in);
    if (len <= prefix || !inside(parent)) {
        return -22;
    }
    const char *name = (const char *)arg + prefix;
    unsigned access = dir ? 0 : (in->flags & 3);
    if (!component(name, len - prefix) || (!dir && access == 3)) {
        return -22;
    }
    /* Git creates immutable objects with mode 0444, keeping the creating
     * descriptor writable. Only owner bits are ever granted on the Mac. */
    unsigned mode = dir ? mkdir_in->mode : in->mode;
    unsigned required = project ? (dir ? 0500 : 0400) : (dir ? 0700 : 0600);
    if ((mode & (07000 | required)) != required) {
        return -95;
    }
    unsigned host_mode = dir ? 0700 : 0600;
    Node *child = free_node();
    Handle *f = dir ? NULL : free_handle();
    if (!child || (!dir && !f)) {
        return -24;
    }
    int fd;
    if (dir) {
        if (mkdirat(parent->fd, name, host_mode)) {
            return file_error();
        }
        fd = openat(parent->fd, name, O_DIRECTORY | O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    } else {
        fd = openat(parent->fd, name, O_CREAT | O_EXCL | O_RDWR | O_NOFOLLOW | O_CLOEXEC, host_mode);
    }
    if (fd < 0) {
        return file_error();
    }
    struct stat st;
    char path[PATH_MAX];
    if (fstat(fd, &st) || !allowed(&st) || !inside(parent) ||
        !fd_current_path(fd, false, path)) {
        close(fd);
        return -5;
    }
    if ((!dir && mark_guest_file(fd)) || (project && set_project_mode(fd, mode))) {
        int err = file_error();
        close(fd);
        return err;
    }
    pin_node(child, fd, &st);
    if (!dir) {
        record_guest_write(child, fd);
    }
    struct fuse_entry_out entry = entry_for(child, &st);
    if (dir) {
        memcpy(out_data, &entry, sizeof(entry));
        return sizeof(entry);
    }
    struct fuse_open_out opened = {0};
    bind_handle(f, child, access, fd, false, &opened);
    memcpy(out_data, &entry, sizeof(entry));
    memcpy(out_data + sizeof(entry), &opened, sizeof(opened));
    return sizeof(entry) + sizeof(opened);
}

static int check_name(Node *parent, const char *name, size_t len, bool allow_missing)
{
    struct stat st;
    if (!component(name, len) || !inside(parent)) {
        return -22;
    }
    if (fstatat(parent->fd, name, &st, AT_SYMLINK_NOFOLLOW)) {
        return allow_missing && errno == ENOENT ? 0 : file_error();
    }
    if (!allowed(&st)) {
        return -2;
    }
    /* Open the existing entry without following symlinks and verify its real
     * canonical path (F_GETPATH) and inode metadata before unlink/rmdir/rename. */
    int fd = openat(parent->fd, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0 && errno == EACCES) {
        fd = openat(parent->fd, name, O_EVTONLY | O_NOFOLLOW | O_CLOEXEC);
    }
    if (fd < 0) {
        if (allow_missing && errno == ENOENT) {
            return 0;
        }
        return errno == ELOOP ? -2 : file_error();
    }
    char path[PATH_MAX];
    struct stat fd_st;
    bool ok = !fstat(fd, &fd_st) && fd_st.st_ino == st.st_ino &&
              allowed(&fd_st) && fd_current_path(fd, false, path);
    close(fd);
    return ok ? 0 : -2;
}

static int rename_entry(Node *parent, const void *arg, size_t len, bool extended)
{
    const struct fuse_rename2_in *in = arg;
    size_t prefix = extended ? sizeof(*in) : sizeof(struct fuse_rename_in);
    if (len <= prefix || (extended && in->flags > 1)) {
        return -22;
    }
    const char *src = (const char *)arg + prefix;
    size_t names = len - prefix;
    size_t first = strnlen(src, names) + 1;
    if (first >= names) {
        return -22;
    }
    Node *target = find_node(in->newdir);
    int err = check_name(parent, src, first, false);
    if (!err) {
        err = check_name(target, src + first, names - first, true);
    }
    if (err) {
        return err;
    }
    /* Linux RENAME_NOREPLACE maps to Darwin RENAME_EXCL. */
    unsigned flags = extended && in->flags ? RENAME_EXCL : 0;
    return renameatx_np(parent->fd, src, target->fd, src + first, flags) ? file_error() : 0;
}

static int write_file(Node *node, const struct fuse_write_in *in, size_t len,
                      uint8_t *out_data)
{
    if (len < sizeof(*in)) {
        return -22;
    }
    uint32_t write_size = in->size;
    uint64_t write_off = in->offset;
    uint64_t fh = in->fh;
    if (write_size > GHFS_MAX_WRITE || write_size != len - sizeof(*in)) {
        return -22;
    }
    Handle *f = handle(node, fh);
    if (!f || !f->access) {
        return -9;
    }
    if (write_off > (uint64_t)INT64_MAX - write_size) {
        return -27;
    }
    char path[PATH_MAX];
    int fd = handle_fd(node, f);
    if (!current_path(node, path) || !same_file(node, fd)) {
        return -13;
    }
    const uint8_t *data = (const void *)(in + 1);
    struct fuse_write_out out = {0};
    while (out.size < write_size) {
        ssize_t n = pwrite(fd, data + out.size, write_size - out.size,
                           (off_t)(write_off + out.size));
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n <= 0) {
            if (!out.size) {
                return n ? file_error() : -5;
            }
            break;
        }
        out.size += (uint32_t)n;
    }
    record_guest_write(node, fd);
    memcpy(out_data, &out, sizeof(out));
    return sizeof(out);
}

/* SETATTR carries either a truncate, a chmod or a timestamp update.
 * Validate the complete request before changing any host state. */
static int set_attributes(Node *node, const struct fuse_setattr_in *in)
{
    uint32_t mask = in->valid & ~FATTR_FH;
    Handle *f = NULL;
    if (in->valid & FATTR_FH) {
        f = handle(node, in->fh);
        if (node->dir ? !listing(node, in->fh) : !f) {
            return -9;
        }
    }
    if (mask & FATTR_SIZE) {
        if (node->dir || (mask & ~(FATTR_SIZE | FATTR_LOCKOWNER | FATTR_KILL_SUIDGID))) {
            return -95;
        }
        if (f && !f->access) {
            return -9;
        }
        int fd = f ? handle_fd(node, f) : open_writer(node);
        if (fd < 0) {
            return fd;
        }
        int err = resize_file(node, fd, in->size);
        if (!err) {
            record_guest_write(node, fd);
        }
        if (!f) {
            close(fd);
        }
        return err;
    }
    if (!project || node == nodes) {
        return -95;
    }
    char path[PATH_MAX];
    if (node->dir ? !inside(node) :
        (!current_path(node, path) || !same_file(node, node->fd))) {
        return -13;
    }
    if (mask == FATTR_MODE) {
        /* Retain enough access to reopen the pinned entry. Never grant
         * special, group or other bits, even for an existing host file. */
        mode_t required = node->dir ? 0500 : 0400;
        if ((in->mode & (07000 | required)) != required) {
            return -95;
        }
        return set_project_mode(node->fd, in->mode) ? file_error() : 0;
    }
    if (!(mask & (FATTR_ATIME | FATTR_MTIME)) ||
        (mask & ~(FATTR_ATIME | FATTR_MTIME | FATTR_ATIME_NOW | FATTR_MTIME_NOW))) {
        return -95;
    }
    struct timespec times[2] = {
        { .tv_sec = (int64_t)in->atime, .tv_nsec = in->atimensec },
        { .tv_sec = (int64_t)in->mtime, .tv_nsec = in->mtimensec },
    };
    for (unsigned i = 0; i < 2; i++) {
        bool set = mask & (i ? FATTR_MTIME : FATTR_ATIME);
        bool now = mask & (i ? FATTR_MTIME_NOW : FATTR_ATIME_NOW);
        if ((!set && now) || (set && !now && times[i].tv_nsec >= 1000000000)) {
            return -22;
        }
        if (!set || now) {
            times[i].tv_nsec = now ? UTIME_NOW : UTIME_OMIT;
        }
    }
    int err = futimens(node->fd, times) ? file_error() : 0;
    if (!err && !node->dir) {
        record_guest_write(node, node->fd);
    }
    return err;
}
