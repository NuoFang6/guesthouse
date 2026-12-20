/* SPDX-License-Identifier: GPL-2.0 */
#pragma once

/* ------------------------------------------------------------------------
 * MSI-X 6 (REP Ring), MSI-X 8 (NOTIFY Ring / FSEvents), and Epoch Recovery
 * ------------------------------------------------------------------------ */

static irqreturn_t kosm_fs_rep_irq(int irq, void *data)
{
	struct kosm_fs_dev *fs = data;
	struct kosm_ring_hdr *rep_hdr = fs->rep_hdr;
	unsigned long flags;
	bool need_reconnect = false;
	u32 pass;

	spin_lock_irqsave(&fs->rep_lock, flags);
	if (unlikely(READ_ONCE(fs->removing))) {
		spin_unlock_irqrestore(&fs->rep_lock, flags);
		return IRQ_HANDLED;
	}

	for (pass = 0; pass < 16u; pass++) {
		u64 head = smp_load_acquire(&rep_hdr->head);
		u64 avail = head - fs->rep_tail;
		u32 batch = 0;

		if (unlikely(avail > KOSM_FS_RING_CAPACITY)) {
			fs->rep_tail = head;
			smp_store_release(&rep_hdr->tail, fs->rep_tail);
			avail = 0;
		}

		while (avail > 0) {
			u32 ridx = (u32)(fs->rep_tail & (KOSM_FS_RING_CAPACITY - 1u));
			struct kosm_fs_rep_desc desc;

			memcpy(&desc, &fs->rep_descs[ridx], sizeof(desc));
			fs->rep_tail++;
			avail--;
			batch++;

			if (desc.error == -ECONNRESET)
				need_reconnect = true;

			if (desc.slot < KOSM_FS_DEPTH) {
				struct kosm_fs_slot *slot = &fs->slots[desc.slot];

				if (READ_ONCE(slot->token) == desc.token &&
				    desc.token != 0) {
					slot->rep_error = desc.error;
					slot->rep_len = desc.len;
					slot->rep_flags = desc.flags;
					smp_wmb();

					if (slot->async_ra)
						queue_work(fs->io_wq, &slot->ra_work);
					else
						complete(&slot->done);
				}
			}
		}

		if (batch > 0) {
			smp_store_release(&rep_hdr->tail, fs->rep_tail);
			WRITE_ONCE(rep_hdr->cons_batches,
				   READ_ONCE(rep_hdr->cons_batches) + 1);
		}

		smp_store_release(&rep_hdr->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
		if (smp_load_acquire(&rep_hdr->head) == fs->rep_tail)
			break;
	}
	spin_unlock_irqrestore(&fs->rep_lock, flags);

	if (unlikely(need_reconnect ||
		     smp_load_acquire(&fs->ctrl->fsd_epoch) != READ_ONCE(fs->fsd_epoch)))
		queue_work(fs->ctrl_wq, &fs->reconnect_work);

	return IRQ_HANDLED;
}

static irqreturn_t kosm_fs_notify_irq(int irq, void *data)
{
	struct kosm_fs_dev *fs = data;

	if (likely(!READ_ONCE(fs->removing)))
		queue_work(fs->ctrl_wq, &fs->notify_work);
	return IRQ_HANDLED;
}

static void kosm_fs_on_epoch(void *ctx, u32 new_epoch)
{
	struct kosm_fs_dev *fs = ctx;

	(void)new_epoch;
	if (!READ_ONCE(fs->removing))
		queue_work(fs->ctrl_wq, &fs->reconnect_work);
}

struct kosm_fs_ino_key {
	u64 nodeid;
	u64 fsd_epoch;
};

static int kosm_fs_ino_test(struct inode *inode, void *data)
{
	const struct kosm_fs_ino_key *k = data;
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);

	if (k->nodeid == FUSE_ROOT_ID)
		return ki->nodeid == FUSE_ROOT_ID;
	return ki->nodeid == k->nodeid && ki->fsd_epoch == k->fsd_epoch;
}

static int kosm_fs_ino_set(struct inode *inode, void *data)
{
	const struct kosm_fs_ino_key *k = data;
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);

	ki->nodeid = k->nodeid;
	ki->fsd_epoch = k->fsd_epoch;
	return 0;
}

static void kosm_fs_handle_inval_inode(struct kosm_fs_dev *fs,
				       struct super_block *sb,
				       const struct fuse_notify_inval_inode_out *out)
{
	struct kosm_fs_ino_key key = {
		.nodeid = out->ino,
		.fsd_epoch = READ_ONCE(fs->fsd_epoch),
	};
	struct inode *inode;

	if (key.nodeid == FUSE_ROOT_ID) {
		atomic64_inc(&fs->inval_gen);
		if (sb->s_root)
			shrink_dcache_sb(sb);
	}

	inode = ilookup5(sb, (unsigned long)key.nodeid, kosm_fs_ino_test, &key);
	if (!inode)
		return;

	WRITE_ONCE(kosm_fs_inode(inode)->attr_valid_until, 0);

	if (out->off >= 0 && S_ISREG(inode->i_mode)) {
		pgoff_t start = (pgoff_t)((u64)out->off >> PAGE_SHIFT);
		pgoff_t end;

		if (out->len <= 0) {
			end = (pgoff_t)-1;
		} else {
			u64 last = (u64)out->off + (u64)out->len - 1ULL;

			end = (pgoff_t)(last >> PAGE_SHIFT);
		}
		invalidate_inode_pages2_range(inode->i_mapping, start, end);
	}

	iput(inode);
}

static void kosm_fs_handle_inval_entry(struct kosm_fs_dev *fs,
				       struct super_block *sb,
				       const struct fuse_notify_inval_entry_out *out,
				       const char *name)
{
	struct kosm_fs_ino_key key = {
		.nodeid = out->parent,
		.fsd_epoch = READ_ONCE(fs->fsd_epoch),
	};
	struct inode *parent;
	struct dentry *parent_d, *child;
	struct qstr qname;

	if (!out->namelen || out->namelen > NAME_MAX)
		return;

	parent = ilookup5(sb, (unsigned long)key.nodeid, kosm_fs_ino_test, &key);
	if (!parent)
		return;

	WRITE_ONCE(kosm_fs_inode(parent)->attr_valid_until, 0);

	parent_d = d_find_any_alias(parent);
	if (!parent_d) {
		iput(parent);
		return;
	}

	qname = (struct qstr)QSTR_INIT((const unsigned char *)name, out->namelen);
	qname.hash = full_name_hash(parent_d, name, out->namelen);
	child = d_lookup(parent_d, &qname);
	if (child) {
		struct kosm_fs_dentry *kd = READ_ONCE(child->d_fsdata);

		if (kd)
			WRITE_ONCE(kd->valid_until, 0);
		if (d_really_is_positive(child)) {
			struct inode *cinode = d_inode(child);

			WRITE_ONCE(kosm_fs_inode(cinode)->attr_valid_until, 0);
			if (S_ISREG(cinode->i_mode))
				invalidate_inode_pages2(cinode->i_mapping);
		}
		d_invalidate(child);
		dput(child);
	}

	dput(parent_d);
	iput(parent);
}

static void kosm_fs_process_notify_desc(struct kosm_fs_dev *fs,
					const struct kosm_fs_notify_desc *desc)
{
	u8 frame[KOSM_FS_NOTIFY_BYTES];
	struct super_block *sb;
	u32 body_len;

	if (desc->slot >= KOSM_FS_NOTIFY_RING ||
	    desc->len < sizeof(struct fuse_out_header) ||
	    desc->len > KOSM_FS_NOTIFY_BYTES)
		return;

	smp_rmb();
	memcpy(frame, kosm_fs_notify_va(fs, desc->slot), desc->len);
	body_len = desc->len - sizeof(struct fuse_out_header);

	down_read(&fs->sb_sem);
	sb = fs->sb;
	if (!sb) {
		up_read(&fs->sb_sem);
		return;
	}

	switch (desc->notify_code) {
	case FUSE_NOTIFY_INVAL_INODE:
		if (body_len >= sizeof(struct fuse_notify_inval_inode_out)) {
			struct fuse_notify_inval_inode_out out;

			memcpy(&out, frame + sizeof(struct fuse_out_header), sizeof(out));
			kosm_fs_handle_inval_inode(fs, sb, &out);
		}
		break;

	case FUSE_NOTIFY_INVAL_ENTRY:
		if (body_len > sizeof(struct fuse_notify_inval_entry_out)) {
			struct fuse_notify_inval_entry_out out;
			const char *name;
			u32 name_avail = body_len - sizeof(out);

			memcpy(&out, frame + sizeof(struct fuse_out_header), sizeof(out));
			if (out.namelen > 0 && out.namelen <= name_avail &&
			    out.namelen <= NAME_MAX) {
				name = (const char *)(frame + sizeof(struct fuse_out_header) +
						      sizeof(out));
				kosm_fs_handle_inval_entry(fs, sb, &out, name);
			}
		}
		break;

	default:
		break;
	}

	up_read(&fs->sb_sem);
}

static void kosm_fs_notify_work_fn(struct work_struct *work)
{
	struct kosm_fs_dev *fs =
		container_of(work, struct kosm_fs_dev, notify_work);
	struct kosm_ring_hdr *notify_hdr = fs->notify_hdr;
	u32 pass;

	for (pass = 0; pass < 16u; pass++) {
		u64 head, avail;
		u32 batch = 0;

		if (READ_ONCE(fs->removing))
			return;

		head = smp_load_acquire(&notify_hdr->head);
		avail = head - fs->notify_tail;
		if (unlikely(avail > KOSM_FS_RING_CAPACITY)) {
			fs->notify_tail = head;
			smp_store_release(&notify_hdr->tail, fs->notify_tail);
			avail = 0;
		}

		while (avail > 0) {
			u32 nidx = (u32)(fs->notify_tail & (KOSM_FS_RING_CAPACITY - 1u));
			struct kosm_fs_notify_desc desc;

			memcpy(&desc, &fs->notify_descs[nidx], sizeof(desc));
			kosm_fs_process_notify_desc(fs, &desc);

			fs->notify_tail++;
			avail--;
			batch++;
		}

		if (batch > 0) {
			smp_store_release(&notify_hdr->tail, fs->notify_tail);
			WRITE_ONCE(notify_hdr->cons_batches,
				   READ_ONCE(notify_hdr->cons_batches) + 1);
			kosm_bus_ring_doorbell(fs->bus, KOSM_BUS_SVC_FS,
					       KOSM_FS_QUEUE_NOTIFY,
					       (u32)fs->notify_tail);
		}

		smp_store_release(&notify_hdr->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
		if (smp_load_acquire(&notify_hdr->head) == fs->notify_tail)
			break;
	}
}

/* ------------------------------------------------------------------------
 * FUSE_INIT & Automatic guesthouse-fsd Crash Recovery
 * ------------------------------------------------------------------------ */

static int kosm_fs_do_fuse_init(struct kosm_fs_dev *fs)
{
	struct fuse_init_in in;
	struct fuse_init_out out;
	u32 actual = 0;
	u32 want_flags = FUSE_ASYNC_READ | FUSE_BIG_WRITES | FUSE_MAX_PAGES |
			 FUSE_PARALLEL_DIROPS | FUSE_AUTO_INVAL_DATA;
	int ret;

	if (fs->ctrl_flags & KOSM_FS_F_WRITABLE)
		want_flags |= FUSE_ATOMIC_O_TRUNC;

	memset(&in, 0, sizeof(in));
	in.major = KOSM_FS_FUSE_MAJOR;
	in.minor = KOSM_FS_FUSE_MINOR;
	in.max_readahead = KOSM_FS_SLOT_MAX_READ;
	in.flags = want_flags;

	memset(&out, 0, sizeof(out));
	ret = kosm_fs_rpc_simple(fs, FUSE_INIT, 0, &in, sizeof(in), NULL, 0,
				 &out, sizeof(out), &actual, 0);
	if (ret)
		return ret;
	if (actual < FUSE_COMPAT_22_INIT_OUT_SIZE || out.major != KOSM_FS_FUSE_MAJOR)
		return -EPROTO;

	fs->fuse_flags = out.flags;
	fs->max_read = KOSM_FS_SLOT_MAX_READ;
	if (out.max_write)
		fs->max_write = min_t(u32, out.max_write, KOSM_FS_MAX_WRITE);
	else
		fs->max_write = KOSM_FS_MAX_WRITE;
	return 0;
}

static void kosm_fs_reconnect_work_fn(struct work_struct *work)
{
	struct kosm_fs_dev *fs =
		container_of(work, struct kosm_fs_dev, reconnect_work);
	u64 target_epoch, restarts;
	u32 attempt;
	int ret = -ECONNRESET;

	mutex_lock(&fs->reconnect_lock);
	if (READ_ONCE(fs->removing)) {
		mutex_unlock(&fs->reconnect_lock);
		return;
	}

	target_epoch = smp_load_acquire(&fs->ctrl->fsd_epoch);
	if (target_epoch == READ_ONCE(fs->fsd_epoch)) {
		mutex_unlock(&fs->reconnect_lock);
		return;
	}

	for (attempt = 0; attempt < KOSM_FS_RECONNECT_TRIES; attempt++) {
		if (READ_ONCE(fs->removing))
			break;
		target_epoch = smp_load_acquire(&fs->ctrl->fsd_epoch);
		ret = kosm_fs_do_fuse_init(fs);
		if (ret == 0)
			break;
		msleep(KOSM_FS_RECONNECT_STEP_MS);
	}

	if (ret == 0) {
		WRITE_ONCE(fs->fsd_epoch, target_epoch);
		atomic64_inc(&fs->inval_gen);

		down_read(&fs->sb_sem);
		if (fs->sb && fs->sb->s_root) {
			struct inode *root = d_inode(fs->sb->s_root);

			if (root) {
				struct kosm_fs_inode *rki = kosm_fs_inode(root);

				WRITE_ONCE(rki->fsd_epoch, target_epoch);
				WRITE_ONCE(rki->attr_valid_until, 0);
			}
			shrink_dcache_sb(fs->sb);
		}
		up_read(&fs->sb_sem);

		restarts = smp_load_acquire(&fs->ctrl->host_restarts);
		dev_info(fs->dev,
			 "reconnected to guesthouse-fsd at epoch %llu (restarts=%llu)\n",
			 target_epoch, restarts);
	} else {
		dev_warn(fs->dev,
			 "failed to reconnect to guesthouse-fsd (epoch=%llu err=%d)\n",
			 target_epoch, ret);
	}

	mutex_unlock(&fs->reconnect_lock);
}

/* ------------------------------------------------------------------------
 * Inode & Dentry Cache Management
 * ------------------------------------------------------------------------ */

static void kosm_fs_set_dentry_valid(struct kosm_fs_dev *fs,
				     struct dentry *dentry,
				     u64 sec, u32 nsec)
{
	struct kosm_fs_dentry *kd = READ_ONCE(dentry->d_fsdata);

	if (!kd)
		return;
	WRITE_ONCE(kd->fsd_epoch, READ_ONCE(fs->fsd_epoch));
	WRITE_ONCE(kd->inval_gen, (u64)atomic64_read(&fs->inval_gen));
	WRITE_ONCE(kd->valid_until, kosm_fs_timeout_to_jiffies(sec, nsec));
}

static void kosm_fs_apply_attr(struct kosm_fs_dev *fs, struct inode *inode,
			       const struct fuse_attr *attr,
			       u64 attr_valid, u32 attr_valid_nsec,
			       bool check_inval)
{
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	bool data_changed = false;

	if (check_inval && S_ISREG(inode->i_mode)) {
		struct timespec64 old_mt = inode_get_mtime(inode);

		if (i_size_read(inode) != (loff_t)attr->size ||
		    old_mt.tv_sec != (time64_t)attr->mtime ||
		    old_mt.tv_nsec != (long)attr->mtimensec)
			data_changed = true;
	}

	inode->i_ino = attr->ino ? attr->ino : ki->nodeid;
	inode->i_mode = (inode->i_mode & S_IFMT) | (attr->mode & 07777);
	set_nlink(inode, attr->nlink ? attr->nlink : 1u);
	inode->i_uid = make_kuid(&init_user_ns, attr->uid);
	inode->i_gid = make_kgid(&init_user_ns, attr->gid);
	inode->i_blocks = attr->blocks;
	inode->i_rdev = new_decode_dev(attr->rdev);
	i_size_write(inode, (loff_t)attr->size);

	inode_set_atime(inode, (time64_t)attr->atime, attr->atimensec);
	inode_set_mtime(inode, (time64_t)attr->mtime, attr->mtimensec);
	inode_set_ctime(inode, (time64_t)attr->ctime, attr->ctimensec);

	WRITE_ONCE(ki->fsd_epoch, READ_ONCE(fs->fsd_epoch));
	WRITE_ONCE(ki->inval_gen, (u64)atomic64_read(&fs->inval_gen));
	WRITE_ONCE(ki->attr_valid_until,
		   kosm_fs_timeout_to_jiffies(attr_valid, attr_valid_nsec));

	if (data_changed)
		invalidate_inode_pages2(inode->i_mapping);
}

static struct inode *kosm_fs_iget(struct super_block *sb, u64 nodeid,
				  u64 generation, const struct fuse_attr *attr,
				  u64 attr_valid, u32 attr_valid_nsec,
				  bool inc_nlookup)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(sb);
	struct kosm_fs_ino_key key = {
		.nodeid = nodeid,
		.fsd_epoch = READ_ONCE(fs->fsd_epoch),
	};
	struct inode *inode;
	struct kosm_fs_inode *ki;

	inode = iget5_locked(sb, (unsigned long)nodeid,
			     kosm_fs_ino_test, kosm_fs_ino_set, &key);
	if (!inode)
		return ERR_PTR(-ENOMEM);

	ki = kosm_fs_inode(inode);
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 19, 0)
	if (inode_state_read_once(inode) & I_NEW) {
#else
	if (inode->i_state & I_NEW) {
#endif
		inode->i_mode = attr->mode & S_IFMT;
		ki->nodeid = nodeid;
		ki->generation = generation;
		ki->fsd_epoch = key.fsd_epoch;
		ki->nlookup = inc_nlookup ? 1 : 0;

		switch (inode->i_mode & S_IFMT) {
		case S_IFDIR:
			inode->i_op = &kosm_fs_dir_iops;
			inode->i_fop = &kosm_fs_dir_fops;
			break;
		case S_IFREG:
			inode->i_op = &kosm_fs_reg_iops;
			inode->i_fop = &kosm_fs_reg_fops;
			inode->i_data.a_ops = &kosm_fs_aops;
			break;
		case S_IFLNK:
			inode->i_op = &kosm_fs_symlink_iops;
			break;
		default:
			init_special_inode(inode, attr->mode,
					   new_decode_dev(attr->rdev));
			break;
		}

		kosm_fs_apply_attr(fs, inode, attr, attr_valid, attr_valid_nsec,
				   false);
		unlock_new_inode(inode);
		return inode;
	}

	if (unlikely((inode->i_mode & S_IFMT) != (attr->mode & S_IFMT) ||
		     ki->generation != generation)) {
		iput(inode);
		return ERR_PTR(-ESTALE);
	}

	if (inc_nlookup) {
		unsigned long flags;

		spin_lock_irqsave(&ki->lock, flags);
		ki->nlookup++;
		spin_unlock_irqrestore(&ki->lock, flags);
	}
	kosm_fs_apply_attr(fs, inode, attr, attr_valid, attr_valid_nsec, true);
	return inode;
}

/* ------------------------------------------------------------------------
 * Dentry Operations (Fast RCU-Walk Revalidate)
 * ------------------------------------------------------------------------ */

static int kosm_fs_d_init(struct dentry *dentry)
{
	struct kosm_fs_dentry *kd;

	kd = kmem_cache_zalloc(kosm_fs_dentry_cache, GFP_KERNEL);
	if (!kd)
		return -ENOMEM;
	dentry->d_fsdata = kd;
	return 0;
}

static void kosm_fs_d_release(struct dentry *dentry)
{
	struct kosm_fs_dentry *kd = dentry->d_fsdata;

	if (kd) {
		dentry->d_fsdata = NULL;
		kmem_cache_free(kosm_fs_dentry_cache, kd);
	}
}

#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 14, 0)
static int kosm_fs_d_revalidate(struct inode *dir, const struct qstr *name,
				struct dentry *dentry, unsigned int flags)
#else
static int kosm_fs_d_revalidate(struct dentry *dentry, unsigned int flags)
#endif
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dentry->d_sb);
	struct kosm_fs_dentry *kd = READ_ONCE(dentry->d_fsdata);
	u64 cur_epoch = READ_ONCE(fs->fsd_epoch);
	u64 cur_gen = (u64)atomic64_read(&fs->inval_gen);
	unsigned long valid_until;
	struct fuse_entry_out out;
	struct inode *inode;
	int ret;

	/* Fast path: valid cache hit in both RCU-walk and ref-walk (0 RPCs). */
	if (kd) {
		valid_until = READ_ONCE(kd->valid_until);
		if (valid_until != 0 &&
		    READ_ONCE(kd->fsd_epoch) == cur_epoch &&
		    READ_ONCE(kd->inval_gen) == cur_gen &&
		    time_before(jiffies, valid_until))
			return 1;
	}

	if (flags & LOOKUP_RCU)
		return -ECHILD;

	/* Negative dentries are never kept cached so new host files appear immediately. */
	inode = d_inode(dentry);
	if (!inode)
		return 0;

	/* Wait for pending reconnect if fsd restarted. */
	if (unlikely(smp_load_acquire(&fs->ctrl->fsd_epoch) != cur_epoch))
		flush_work(&fs->reconnect_work);

#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 14, 0)
	{
		struct kosm_fs_inode *p_ki = kosm_fs_inode(dir);

		if (p_ki->nodeid != FUSE_ROOT_ID &&
		    READ_ONCE(p_ki->fsd_epoch) != READ_ONCE(fs->fsd_epoch))
			return 0;

		ret = kosm_fs_rpc_simple(fs, FUSE_LOOKUP, p_ki->nodeid,
					 name->name, name->len + 1u, NULL, 0,
					 &out, sizeof(out), NULL, 0);
	}
#else
	{
		struct dentry *parent = dget_parent(dentry);
		struct kosm_fs_inode *p_ki = kosm_fs_inode(d_inode(parent));
		struct name_snapshot snap;

		if (p_ki->nodeid != FUSE_ROOT_ID &&
		    READ_ONCE(p_ki->fsd_epoch) != READ_ONCE(fs->fsd_epoch)) {
			dput(parent);
			return 0;
		}
		take_dentry_name_snapshot(&snap, dentry);
		ret = kosm_fs_rpc_simple(fs, FUSE_LOOKUP, p_ki->nodeid,
					 snap.name.name, snap.name.len + 1u,
					 NULL, 0, &out, sizeof(out), NULL, 0);
		release_dentry_name_snapshot(&snap);
		dput(parent);
	}
#endif

	if (ret == -ENOENT)
		return 0;
	if (ret)
		return ret;

	{
		struct kosm_fs_inode *ki = kosm_fs_inode(inode);

		if (out.nodeid == ki->nodeid &&
		    out.generation == ki->generation &&
		    (out.attr.mode & S_IFMT) == (inode->i_mode & S_IFMT)) {
			unsigned long irq_flags;

			spin_lock_irqsave(&ki->lock, irq_flags);
			ki->nlookup++;
			spin_unlock_irqrestore(&ki->lock, irq_flags);

			kosm_fs_apply_attr(fs, inode, &out.attr,
					   out.attr_valid, out.attr_valid_nsec,
					   true);
			kosm_fs_set_dentry_valid(fs, dentry,
						 out.entry_valid,
						 out.entry_valid_nsec);
			return 1;
		}

		/* Entry now refers to a different host object; drop extra lookup ref. */
		kosm_fs_send_forget(fs, out.nodeid, 1);
		return 0;
	}
}

static const struct dentry_operations kosm_fs_dentry_ops = {
	.d_init       = kosm_fs_d_init,
	.d_release    = kosm_fs_d_release,
	.d_revalidate = kosm_fs_d_revalidate,
};
