/* SPDX-License-Identifier: GPL-2.0 */
#pragma once

struct kosm_fs_dev;
struct kosm_fs_file;

struct kosm_fs_dentry {
	unsigned long valid_until;
	u64 fsd_epoch;
	u64 inval_gen;
};

struct kosm_fs_inode {
	struct inode vfs_inode;
	u64 nodeid;
	u64 generation;
	u64 nlookup;
	u64 fsd_epoch;
	u64 inval_gen;
	unsigned long attr_valid_until;
	spinlock_t lock;
	struct list_head write_files;
	struct list_head read_files;
};

struct kosm_fs_file {
	struct kosm_fs_dev *fs;
	struct inode *inode;
	u64 nodeid;
	u64 fh;
	u64 fsd_epoch;
	u32 open_flags;
	bool is_dir;
	bool writable;
	refcount_t ref;
	struct list_head list_node;
};

struct kosm_fs_slot {
	struct kosm_fs_dev *fs;
	u16 idx;
	u64 token;
	bool async_ra;

	s32 rep_error;
	u32 rep_len;
	u16 rep_flags;

	struct completion done;

	/* Async readahead state (zero per-RPC heap allocation). */
	struct work_struct ra_work;
	struct kosm_fs_file *ra_kf;
	u32 ra_nr_folios;
	u32 ra_req_len;
	struct folio *ra_folios[KOSM_FS_MAX_RA_FOLIOS];
};

struct kosm_fs_dev {
	struct kref kref;
	struct list_head list;
	struct device *dev;
	struct kosm_bus_dev *bus;

	u8 *bar4_base;
	struct kosm_fs_ctrl_header *ctrl;
	struct kosm_ring_hdr *req_hdr;
	struct kosm_fs_req_desc *req_descs;
	struct kosm_ring_hdr *rep_hdr;
	struct kosm_fs_rep_desc *rep_descs;
	struct kosm_ring_hdr *notify_hdr;
	struct kosm_fs_notify_desc *notify_descs;

	u32 slots_off;
	u32 notify_bufs_off;
	u32 ctrl_flags;
	u32 cache_ms;
	u32 max_read;
	u32 max_write;
	u32 fuse_flags;
	char tag[KOSM_FS_TAG_LEN];

	u64 fsd_epoch;
	atomic64_t inval_gen;
	atomic64_t next_token;

	int rep_irq;
	int notify_irq;
	bool rep_irq_requested;
	bool notify_irq_requested;
	bool removing;

	spinlock_t slot_lock;
	u32 free_mask;
	u32 async_ra_in_use;
	wait_queue_head_t slot_wq;
	struct kosm_fs_slot slots[KOSM_FS_DEPTH];

	spinlock_t req_lock;
	spinlock_t rep_lock;
	u64 rep_tail;
	u64 notify_tail;

	struct rw_semaphore sb_sem;
	struct super_block *sb;
	bool mounting;

	struct workqueue_struct *io_wq;
	struct workqueue_struct *ctrl_wq;
	struct work_struct notify_work;
	struct work_struct reconnect_work;
	struct mutex reconnect_lock;
};

static DEFINE_MUTEX(kosm_fs_list_lock);
static LIST_HEAD(kosm_fs_devs);
static struct kmem_cache *kosm_fs_inode_cache;
static struct kmem_cache *kosm_fs_dentry_cache;

static const struct inode_operations kosm_fs_dir_iops;
static const struct inode_operations kosm_fs_reg_iops;
static const struct inode_operations kosm_fs_symlink_iops;
static const struct file_operations kosm_fs_dir_fops;
static const struct file_operations kosm_fs_reg_fops;
static const struct address_space_operations kosm_fs_aops;
static const struct dentry_operations kosm_fs_dentry_ops;
static const struct super_operations kosm_fs_super_ops;

static inline struct kosm_fs_inode *kosm_fs_inode(struct inode *inode)
{
	return container_of(inode, struct kosm_fs_inode, vfs_inode);
}

static inline struct kosm_fs_dev *kosm_fs_sb(struct super_block *sb)
{
	return sb->s_fs_info;
}

static inline u8 *kosm_fs_slot_va(struct kosm_fs_dev *fs, u16 slot)
{
	return fs->bar4_base + fs->slots_off + (size_t)slot * KOSM_FS_SLOT_BYTES;
}

static inline u8 *kosm_fs_notify_va(struct kosm_fs_dev *fs, u16 slot)
{
	return fs->bar4_base + fs->notify_bufs_off + (size_t)slot * KOSM_FS_NOTIFY_BYTES;
}

static unsigned long kosm_fs_timeout_to_jiffies(u64 sec, u32 nsec)
{
	u64 ms;

	if (!sec && !nsec)
		return 0;
	if (sec > 3600)
		sec = 3600;
	ms = sec * 1000ULL + (u64)(nsec / 1000000u);
	if (!ms)
		return 0;
	{
		unsigned long until = jiffies + msecs_to_jiffies((unsigned int)ms);

		return until ? until : 1UL;
	}
}

static void kosm_fs_dev_free(struct kref *kref)
{
	struct kosm_fs_dev *fs = container_of(kref, struct kosm_fs_dev, kref);

	if (fs->ctrl_wq)
		destroy_workqueue(fs->ctrl_wq);
	if (fs->io_wq)
		destroy_workqueue(fs->io_wq);
	kfree(fs);
}

/* ------------------------------------------------------------------------
 * Slot Pool & Zero-Copy BAR 4 FUSE Transport
 * ------------------------------------------------------------------------ */

static struct kosm_fs_slot *kosm_fs_alloc_slot(struct kosm_fs_dev *fs,
					       bool async_ra, bool nonblock)
{
	unsigned long flags;
	struct kosm_fs_slot *slot = NULL;

	for (;;) {
		spin_lock_irqsave(&fs->slot_lock, flags);
		if (unlikely(READ_ONCE(fs->removing))) {
			spin_unlock_irqrestore(&fs->slot_lock, flags);
			return ERR_PTR(-ENODEV);
		}
		if (fs->free_mask &&
		    (!async_ra || fs->async_ra_in_use < KOSM_FS_ASYNC_RA_MAX)) {
			u32 bit = __ffs(fs->free_mask);

			fs->free_mask &= ~(1u << bit);
			if (async_ra)
				fs->async_ra_in_use++;
			slot = &fs->slots[bit];
			slot->async_ra = async_ra;
			slot->token = (u64)atomic64_inc_return(&fs->next_token);
			slot->rep_error = 0;
			slot->rep_len = 0;
			slot->rep_flags = 0;
			reinit_completion(&slot->done);
			spin_unlock_irqrestore(&fs->slot_lock, flags);
			return slot;
		}
		spin_unlock_irqrestore(&fs->slot_lock, flags);

		if (nonblock)
			return ERR_PTR(-EAGAIN);

		wait_event(fs->slot_wq,
			   READ_ONCE(fs->removing) ||
			   (READ_ONCE(fs->free_mask) != 0 &&
			    (!async_ra ||
			     READ_ONCE(fs->async_ra_in_use) < KOSM_FS_ASYNC_RA_MAX)));
	}
}

static void kosm_fs_free_slot(struct kosm_fs_dev *fs, struct kosm_fs_slot *slot)
{
	unsigned long flags;
	bool was_ra;

	spin_lock_irqsave(&fs->slot_lock, flags);
	was_ra = slot->async_ra;
	slot->async_ra = false;
	slot->token = 0;
	if (was_ra && fs->async_ra_in_use > 0)
		fs->async_ra_in_use--;
	fs->free_mask |= (1u << slot->idx);
	spin_unlock_irqrestore(&fs->slot_lock, flags);

	wake_up(&fs->slot_wq);
}

static int kosm_fs_submit_slot(struct kosm_fs_dev *fs, struct kosm_fs_slot *slot,
			       u32 req_len, u32 rep_cap, u16 req_flags)
{
	struct kosm_ring_hdr *req_hdr = fs->req_hdr;
	unsigned long flags;
	u64 head, tail;
	u32 idx;

	if (unlikely(READ_ONCE(fs->removing)))
		return -ENODEV;

	/* Make slot payload visible in BAR 4 WB memory before publishing descriptor. */
	smp_wmb();

	spin_lock_irqsave(&fs->req_lock, flags);
	head = READ_ONCE(req_hdr->head);
	tail = smp_load_acquire(&req_hdr->tail);
	if (unlikely(head - tail >= KOSM_FS_RING_CAPACITY)) {
		spin_unlock_irqrestore(&fs->req_lock, flags);
		return -EAGAIN;
	}

	idx = (u32)(head & (KOSM_FS_RING_CAPACITY - 1u));
	fs->req_descs[idx] = (struct kosm_fs_req_desc) {
		.token = slot->token,
		.len = req_len,
		.aux = rep_cap,
		.slot = slot->idx,
		.flags = req_flags,
		.pad = 0,
		.reserved = 0,
	};

	head++;
	smp_store_release(&req_hdr->head, head);
	smp_mb();

	if (READ_ONCE(req_hdr->cons_sleeping) ||
	    READ_ONCE(req_hdr->irq_state) != KOSM_IRQ_FIRED) {
		kosm_bus_ring_doorbell(fs->bus, KOSM_BUS_SVC_FS,
				       KOSM_FS_QUEUE_REQ, (u32)head);
		WRITE_ONCE(req_hdr->prod_kicks,
			   READ_ONCE(req_hdr->prod_kicks) + 1);
	}
	spin_unlock_irqrestore(&fs->req_lock, flags);
	return 0;
}

static int kosm_fs_wait_slot(struct kosm_fs_dev *fs, struct kosm_fs_slot *slot)
{
	unsigned long timeout = msecs_to_jiffies(KOSM_FS_RPC_POLL_MS);

	for (;;) {
		if (wait_for_completion_io_timeout(&slot->done, timeout))
			break;
		if (READ_ONCE(fs->removing))
			return -ENODEV;
		/* Re-kick doorbell in case of transient host stall. */
		kosm_bus_ring_doorbell(fs->bus, KOSM_BUS_SVC_FS,
				       KOSM_FS_QUEUE_REQ, slot->idx);
	}
	smp_rmb();
	if (slot->rep_error == -ECONNRESET)
		queue_work(fs->ctrl_wq, &fs->reconnect_work);
	return slot->rep_error;
}

/*
 * Helper for standard metadata/control RPCs that copy modest request/reply
 * structs directly into/out of a BAR 4 slot with zero intermediate VMM copy.
 */
static int kosm_fs_rpc_simple(struct kosm_fs_dev *fs, u32 opcode, u64 nodeid,
			      const void *in1, u32 in1_len,
			      const void *in2, u32 in2_len,
			      void *out, u32 out_len, u32 *out_actual,
			      u16 req_flags)
{
	struct kosm_fs_slot *slot;
	struct fuse_in_header ih;
	u8 *slot_va;
	u32 total_in = sizeof(ih) + in1_len + in2_len;
	u32 rep_cap = sizeof(struct fuse_out_header) + out_len;
	int ret;

	if (total_in > KOSM_FS_SLOT_BYTES || rep_cap > KOSM_FS_SLOT_BYTES)
		return -EINVAL;

	slot = kosm_fs_alloc_slot(fs, false, false);
	if (IS_ERR(slot))
		return PTR_ERR(slot);

	slot_va = kosm_fs_slot_va(fs, slot->idx);
	ih = (struct fuse_in_header) {
		.len = total_in,
		.opcode = opcode,
		.unique = slot->token,
		.nodeid = nodeid,
		.uid = from_kuid(&init_user_ns, current_fsuid()),
		.gid = from_kgid(&init_user_ns, current_fsgid()),
		.pid = task_pid_nr(current),
	};
	memcpy(slot_va, &ih, sizeof(ih));
	if (in1_len)
		memcpy(slot_va + sizeof(ih), in1, in1_len);
	if (in2_len)
		memcpy(slot_va + sizeof(ih) + in1_len, in2, in2_len);

	ret = kosm_fs_submit_slot(fs, slot, total_in, rep_cap, req_flags);
	if (ret)
		goto out_free;

	ret = kosm_fs_wait_slot(fs, slot);
	if (ret)
		goto out_free;

	if (slot->rep_len < sizeof(struct fuse_out_header)) {
		ret = -EIO;
		goto out_free;
	}

	{
		u32 body_len = slot->rep_len - sizeof(struct fuse_out_header);

		if (out && out_len) {
			if (!out_actual && body_len < out_len) {
				ret = -EIO;
				goto out_free;
			}
			memcpy(out, slot_va + sizeof(struct fuse_out_header),
			       min(body_len, out_len));
		}
		if (out_actual)
			*out_actual = body_len;
	}

out_free:
	kosm_fs_free_slot(fs, slot);
	return ret;
}

static void kosm_fs_send_forget(struct kosm_fs_dev *fs, u64 nodeid, u64 nlookup)
{
	struct fuse_forget_in in = { .nlookup = nlookup };

	if (!nodeid || nodeid == FUSE_ROOT_ID || !nlookup || READ_ONCE(fs->removing))
		return;
	(void)kosm_fs_rpc_simple(fs, FUSE_FORGET, nodeid, &in, sizeof(in),
				 NULL, 0, NULL, 0, NULL, KOSM_FS_REQ_F_FORGET);
}

/* ------------------------------------------------------------------------
 * File Handle Refcounting & Release
 * ------------------------------------------------------------------------ */

static void kosm_fs_file_put(struct kosm_fs_file *kf)
{
	struct kosm_fs_dev *fs;
	struct fuse_release_in in;
	u32 opcode;

	if (!kf || !refcount_dec_and_test(&kf->ref))
		return;

	fs = kf->fs;
	if (!READ_ONCE(fs->removing) &&
	    kf->fsd_epoch == READ_ONCE(fs->fsd_epoch)) {
		memset(&in, 0, sizeof(in));
		in.fh = kf->fh;
		opcode = kf->is_dir ? FUSE_RELEASEDIR : FUSE_RELEASE;
		(void)kosm_fs_rpc_simple(fs, opcode, kf->nodeid,
					 &in, sizeof(in), NULL, 0,
					 NULL, 0, NULL, 0);
	}
	kfree(kf);
}

static struct kosm_fs_file *kosm_fs_get_open_file(struct kosm_fs_inode *ki,
						  bool need_write)
{
	struct kosm_fs_file *kf, *found = NULL;
	unsigned long flags;

	spin_lock_irqsave(&ki->lock, flags);
	list_for_each_entry(kf, &ki->write_files, list_node) {
		if (refcount_inc_not_zero(&kf->ref)) {
			found = kf;
			break;
		}
	}
	if (!found && !need_write) {
		list_for_each_entry(kf, &ki->read_files, list_node) {
			if (refcount_inc_not_zero(&kf->ref)) {
				found = kf;
				break;
			}
		}
	}
	spin_unlock_irqrestore(&ki->lock, flags);
	return found;
}

/* ------------------------------------------------------------------------
 * Async Readahead Completion (Runs on High-Priority io_wq)
 * ------------------------------------------------------------------------ */

static void kosm_fs_ra_complete_work(struct work_struct *work)
{
	struct kosm_fs_slot *slot =
		container_of(work, struct kosm_fs_slot, ra_work);
	struct kosm_fs_dev *fs = slot->fs;
	struct kosm_fs_file *kf = slot->ra_kf;
	u8 *src = kosm_fs_slot_va(fs, slot->idx) + sizeof(struct fuse_out_header);
	u32 nr = slot->ra_nr_folios;
	u32 avail = 0;
	u32 copied = 0;
	bool ok = (slot->rep_error == 0 &&
		   slot->rep_len >= sizeof(struct fuse_out_header));
	u32 i;

	smp_rmb();
	if (ok)
		avail = min(slot->rep_len - (u32)sizeof(struct fuse_out_header),
			    slot->ra_req_len);

	for (i = 0; i < nr; i++) {
		struct folio *folio = slot->ra_folios[i];
		size_t fsize = folio_size(folio);

		slot->ra_folios[i] = NULL;
		if (ok) {
			size_t chunk = min_t(size_t, fsize, avail - copied);

			if (chunk)
				memcpy_to_folio(folio, 0, src + copied, chunk);
			if (chunk < fsize)
				folio_zero_range(folio, chunk, fsize - chunk);
			copied += (u32)chunk;
			folio_end_read(folio, true);
		} else {
			folio_end_read(folio, false);
		}
		folio_put(folio);
	}

	slot->ra_kf = NULL;
	slot->ra_nr_folios = 0;
	slot->ra_req_len = 0;
	kosm_fs_free_slot(fs, slot);

	/* Drop file reference after freeing slot (may send FUSE_RELEASE). */
	kosm_fs_file_put(kf);
}
