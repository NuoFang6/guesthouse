/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Host FSEvents invalidation / FUSE_NOTIFY emission and FUSE request dispatch. */
#pragma once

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
    uint64_t consumed = __atomic_load_n(&ctrl_shm->hdr.notify_consumed, __ATOMIC_ACQUIRE);
    if (notify_prod - consumed >= GHFS_NOTIFY_RING) {
        __atomic_fetch_add(&ctrl_shm->hdr.notify_dropped, 1, __ATOMIC_RELAXED);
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
    __atomic_fetch_add(&ctrl_shm->hdr.notify_emitted, 1, __ATOMIC_RELEASE);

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
        if (clen == 0 || clen > MAX_NAME_BYTES || !visible_n(p, clen)) {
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
    bool full_inval = (db->flags & GHFS_DB_FLAG_FULL_INVAL) != 0;

    if (db->len > 0) {
        if (db->slot >= GHFS_INVAL_RING || db->len >= GHFS_INVAL_PATH_MAX) {
            full_inval = true;
            rel[0] = '\0';
        } else {
            rel_len = db->len;
            __atomic_thread_fence(__ATOMIC_ACQUIRE);
            memcpy(rel, ctrl_shm->inval_paths[db->slot], rel_len);
            rel[rel_len] = '\0';
            __atomic_fetch_add(&ctrl_shm->hdr.inval_consumed, 1, __ATOMIC_RELEASE);
        }
    } else {
        rel[0] = '\0';
    }

    if (db->token > processed_host_epoch) {
        processed_host_epoch = db->token;
        __atomic_store_n(&ctrl_shm->hdr.fsd_epoch, processed_host_epoch, __ATOMIC_RELEASE);
    }

    if (full_inval || rel_len == 0) {
        global_dirty_epoch++;
        nodes[0].data_dirty = true;
        emit_inval_inode(FUSE_ROOT_ID, -1, 0);
        return;
    }

    if (!safe_rel_path(rel)) {
        return;
    }

    /* Walk intermediate directories component-by-component with O_NOFOLLOW so
     * intermediate symlinks are never traversed. */
    int cur_fd = nodes[0].fd;
    Node *parent = &nodes[0];
    char *p = rel;
    for (;;) {
        char *slash = strchr(p, '/');
        if (!slash) {
            break;
        }
        *slash = '\0';
        int next_fd = openat(cur_fd, p, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (next_fd < 0) {
            if (errno == ENOENT) {
                global_dirty_epoch++;
                if (parent) {
                    parent->data_dirty = true;
                    emit_inval_entry(parent->id, p, (size_t)(slash - p));
                }
            }
            if (cur_fd != nodes[0].fd) {
                close(cur_fd);
            }
            return;
        }
        struct stat pst;
        char dir_path[PATH_MAX];
        if (fstat(next_fd, &pst) != 0 || !allowed(&pst) || !S_ISDIR(pst.st_mode) ||
            !fd_current_path(next_fd, false, dir_path)) {
            close(next_fd);
            if (cur_fd != nodes[0].fd) {
                close(cur_fd);
            }
            return;
        }
        if (cur_fd != nodes[0].fd) {
            close(cur_fd);
        }
        cur_fd = next_fd;
        parent = ino_table_find(pst.st_ino);
        p = slash + 1;
    }

    const char *base = p;
    size_t base_len = strlen(base);

    struct stat st;
    bool removed = (db->flags & GHFS_DB_FLAG_REMOVED) != 0;
    int stat_rc = fstatat(cur_fd, base, &st, AT_SYMLINK_NOFOLLOW);
    if (cur_fd != nodes[0].fd) {
        close(cur_fd);
    }

    if (stat_rc == 0) {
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
        if (len < sizeof(*in)) {
            return -22;
        }
        uint32_t count = in->count;
        if (count > (len - sizeof(*in)) / sizeof(*list)) {
            return -22;
        }
        for (size_t i = 0; i < count; i++) {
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
