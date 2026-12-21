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

/* Track looked-up (parent_id, child_name) pairs per pinned Node slot so
 * handle_inval() only emits FUSE_NOTIFY_INVAL_ENTRY with a filename when
 * either the entry exists and passes allowed(), or the guest already looked
 * up that exact child under parent. */
typedef struct {
    uint64_t node_id;
    uint64_t parent_id;
    uint64_t name_hash;
    uint16_t namelen;
    char *name;
} TrackedChild;

static TrackedChild tracked_children[MAX_NODES];
static uint32_t child_table[INO_HASH_SIZE];
static uint32_t tracked_high_water = 1;

static uint64_t hash_child_key(uint64_t parent_id, const char *name, size_t namelen)
{
    uint64_t h = 14695981039346656037ULL ^ (parent_id * 0x9e3779b97f4a7c15ULL);
    for (size_t i = 0; i < namelen; i++) {
        h ^= (uint8_t)name[i];
        h *= 1099511628211ULL;
    }
    h ^= h >> 33;
    h *= 0xff51afd7ed558ccdULL;
    h ^= h >> 33;
    return h;
}

static void child_table_insert(uint32_t slot, uint64_t h)
{
    uint32_t idx = (uint32_t)h & INO_HASH_MASK;
    while (child_table[idx]) {
        idx = (idx + 1) & INO_HASH_MASK;
    }
    child_table[idx] = slot;
}

static void child_table_remove(uint32_t slot, uint64_t h)
{
    uint32_t idx = (uint32_t)h & INO_HASH_MASK;
    while (child_table[idx] && child_table[idx] != slot) {
        idx = (idx + 1) & INO_HASH_MASK;
    }
    if (!child_table[idx]) {
        return;
    }
    uint32_t hole = idx;
    for (;;) {
        idx = (idx + 1) & INO_HASH_MASK;
        uint32_t next_slot = child_table[idx];
        if (!next_slot) {
            child_table[hole] = 0;
            return;
        }
        uint32_t natural = (uint32_t)tracked_children[next_slot].name_hash & INO_HASH_MASK;
        if (((hole - natural) & INO_HASH_MASK) < ((idx - natural) & INO_HASH_MASK)) {
            child_table[hole] = next_slot;
            hole = idx;
        }
    }
}

static void tracked_child_clear_slot(uint32_t slot)
{
    if (slot == 0 || slot >= MAX_NODES) {
        return;
    }
    TrackedChild *tc = &tracked_children[slot];
    if (tc->node_id) {
        child_table_remove(slot, tc->name_hash);
        free(tc->name);
        *tc = (TrackedChild){0};
    }
}

static void tracked_child_reset(void)
{
    for (uint32_t i = 1; i < tracked_high_water; i++) {
        if (tracked_children[i].node_id) {
            free(tracked_children[i].name);
            tracked_children[i] = (TrackedChild){0};
        }
    }
    memset(child_table, 0, sizeof(child_table));
    tracked_high_water = 1;
}

static void tracked_child_record(Node *child, uint64_t parent_id,
                                 const char *name, size_t namelen)
{
    if (!child || child == nodes || !parent_id || !namelen || namelen > MAX_NAME_BYTES) {
        return;
    }
    uint32_t slot = (uint32_t)(child - nodes);
    if (slot == 0 || slot >= MAX_NODES) {
        return;
    }
    TrackedChild *tc = &tracked_children[slot];
    if (tc->node_id == child->id && tc->parent_id == parent_id &&
        tc->namelen == namelen && tc->name && memcmp(tc->name, name, namelen) == 0) {
        return;
    }
    tracked_child_clear_slot(slot);
    char *copy = malloc(namelen + 1);
    if (!copy) {
        return;
    }
    memcpy(copy, name, namelen);
    copy[namelen] = '\0';
    uint64_t h = hash_child_key(parent_id, name, namelen);
    *tc = (TrackedChild){
        .node_id = child->id,
        .parent_id = parent_id,
        .name_hash = h,
        .namelen = (uint16_t)namelen,
        .name = copy,
    };
    child_table_insert(slot, h);
    if (slot + 1 > tracked_high_water) {
        tracked_high_water = slot + 1;
    }
}

static Node *tracked_child_find(uint64_t parent_id, const char *name, size_t namelen)
{
    if (!parent_id || !namelen || namelen > MAX_NAME_BYTES) {
        return NULL;
    }
    uint64_t h = hash_child_key(parent_id, name, namelen);
    uint32_t idx = (uint32_t)h & INO_HASH_MASK;
    while (child_table[idx]) {
        uint32_t slot = child_table[idx];
        TrackedChild *tc = &tracked_children[slot];
        if (tc->node_id && nodes[slot].id == tc->node_id &&
            tc->parent_id == parent_id && tc->name_hash == h &&
            tc->namelen == namelen && tc->name &&
            memcmp(tc->name, name, namelen) == 0) {
            return &nodes[slot];
        }
        idx = (idx + 1) & INO_HASH_MASK;
    }
    return NULL;
}

static void tracked_child_rename(uint64_t old_parent_id, const char *src, size_t src_len,
                                 uint64_t new_parent_id, const char *dst, size_t dst_len)
{
    Node *overwritten = tracked_child_find(new_parent_id, dst, dst_len);
    if (overwritten) {
        tracked_child_clear_slot((uint32_t)(overwritten - nodes));
    }
    Node *moved = tracked_child_find(old_parent_id, src, src_len);
    if (moved) {
        tracked_child_record(moved, new_parent_id, dst, dst_len);
    }
}

static void forget_tracked(Node *n, uint64_t count)
{
    if (!n || n == nodes) {
        return;
    }
    uint32_t slot = (uint32_t)(n - nodes);
    forget(n, count);
    if (n->id == 0) {
        tracked_child_clear_slot(slot);
    }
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
     * intermediate symlinks are never traversed. Track the deepest ancestor
     * known to the guest so non-allowed or unknown paths fall back to parent
     * inode invalidation without ever disclosing hidden/disallowed filenames. */
    int cur_fd = nodes[0].fd;
    Node *parent = &nodes[0];
    Node *deepest_tracked = &nodes[0];
    char *p = rel;
    for (;;) {
        char *slash = strchr(p, '/');
        if (!slash) {
            break;
        }
        *slash = '\0';
        size_t comp_len = (size_t)(slash - p);
        int next_fd = openat(cur_fd, p, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (next_fd < 0) {
            global_dirty_epoch++;
            if (errno == ENOENT && parent && tracked_child_find(parent->id, p, comp_len)) {
                parent->data_dirty = true;
                emit_inval_entry(parent->id, p, comp_len);
            } else {
                deepest_tracked->data_dirty = true;
                emit_inval_inode(deepest_tracked->id, -1, 0);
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
            global_dirty_epoch++;
            deepest_tracked->data_dirty = true;
            emit_inval_inode(deepest_tracked->id, -1, 0);
            return;
        }
        if (cur_fd != nodes[0].fd) {
            close(cur_fd);
        }
        cur_fd = next_fd;
        parent = ino_table_find(pst.st_ino);
        if (parent) {
            deepest_tracked = parent;
        }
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

    Node *tracked_by_name = parent ? tracked_child_find(parent->id, base, base_len) : NULL;

    if (stat_rc == 0) {
        bool entry_allowed = allowed(&st);
        Node *n = entry_allowed ? ino_table_find(st.st_ino) : NULL;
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
        } else if (entry_allowed) {
            if (removed) {
                /* Atomic host rename over an older pinned inode. */
                global_dirty_epoch++;
            }
            if (parent && visible(base)) {
                parent->data_dirty = true;
                emit_inval_entry(parent->id, base, base_len);
            } else {
                deepest_tracked->data_dirty = true;
                emit_inval_inode(deepest_tracked->id, -1, 0);
            }
        } else {
            /* Disallowed entry (symlink, hardlink, foreign owner, special file):
             * never emit its filename unless the guest previously looked up this
             * exact (parent, base) child. */
            if (removed) {
                global_dirty_epoch++;
            }
            if (parent && tracked_by_name && visible(base)) {
                tracked_by_name->has_self_stat = false;
                tracked_by_name->data_dirty = true;
                emit_inval_inode(tracked_by_name->id, tracked_by_name->dir ? -1 : 0, 0);
                parent->data_dirty = true;
                emit_inval_entry(parent->id, base, base_len);
            } else {
                Node *pinned = (st.st_dev == device) ? ino_table_find(st.st_ino) : NULL;
                if (pinned) {
                    pinned->has_self_stat = false;
                    pinned->data_dirty = true;
                    emit_inval_inode(pinned->id, pinned->dir ? -1 : 0, 0);
                }
                deepest_tracked->data_dirty = true;
                emit_inval_inode(deepest_tracked->id, -1, 0);
            }
        }
    } else {
        /* Host deleted or renamed the path away: only name the child if the
         * guest previously looked it up under parent; otherwise invalidate
         * only the deepest tracked ancestor inode. */
        global_dirty_epoch++;
        if (parent && tracked_by_name && visible(base)) {
            tracked_by_name->has_self_stat = false;
            tracked_by_name->data_dirty = true;
            parent->data_dirty = true;
            emit_inval_entry(parent->id, base, base_len);
        } else {
            deepest_tracked->data_dirty = true;
            emit_inval_inode(deepest_tracked->id, -1, 0);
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
        tracked_child_reset();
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
        tracked_child_reset();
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
            forget_tracked(find_node(list[i].nodeid), list[i].nlookup);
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
        forget_tracked(node, in->nlookup);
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
        tracked_child_record(child, node->id, arg, len - 1);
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
        forget_tracked(node, 0);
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
    case FUSE_MKDIR: {
        if (!writable) {
            return -30;
        }
        bool is_dir = h->opcode == FUSE_MKDIR;
        int ret = create_entry(node, arg, len, is_dir, out_data);
        if (ret >= (int)sizeof(struct fuse_entry_out)) {
            struct fuse_entry_out entry;
            memcpy(&entry, out_data, sizeof(entry));
            Node *child = find_node(entry.nodeid);
            size_t prefix = is_dir ? sizeof(struct fuse_mkdir_in) : sizeof(struct fuse_create_in);
            if (child && len > prefix + 1) {
                tracked_child_record(child, node->id, (const char *)arg + prefix, len - prefix - 1);
            }
        }
        return ret;
    }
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
    case FUSE_RENAME2: {
        if (!writable) {
            return -30;
        }
        bool extended = h->opcode == FUSE_RENAME2;
        int ret = rename_entry(node, arg, len, extended);
        if (ret == 0) {
            uint64_t newdir = extended
                              ? ((const struct fuse_rename2_in *)arg)->newdir
                              : ((const struct fuse_rename_in *)arg)->newdir;
            size_t prefix = extended ? sizeof(struct fuse_rename2_in) : sizeof(struct fuse_rename_in);
            const char *src = (const char *)arg + prefix;
            size_t names = len - prefix;
            size_t first = strnlen(src, names) + 1;
            const char *dst = src + first;
            size_t dst_len = names - first - 1;
            tracked_child_rename(node->id, src, first - 1, newdir, dst, dst_len);
        }
        return ret;
    }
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
