// SPDX-License-Identifier: GPL-2.0
/*
 * Kosm-Bus v1.0 paravirtual filesystem driver (kosm_fs.ko, fstype "kosmfs").
 *
 * Speaks standard Linux FUSE (uapi/linux/fuse.h) directly over the 26 MiB
 * Normal Write-Back cacheable BAR 4 FS slice (offset 0x0001_0000):
 *   [0x0000_0000 .. 0x018a_0000): struct ghfs_shm (mapped by guesthouse-fsd)
 *     - +0x0001_4000: 64 x 512 B FUSE_NOTIFY_* buffers
 *     - +0x0001_c000: 32 x 528 KiB FUSE request/reply payload slots (zero VMM copy)
 *     - +0x0109_c000: 8 MiB + 16 KiB lazy jumbo buffer
 *   [0x0190_0000 .. 0x0190_4000): struct kosm_fs_ctrl_header
 *   [0x0190_4000 .. 0x0190_8000): REQ descriptor ring    (64 x 32 B)
 *   [0x0190_8000 .. 0x0190_c000): REP descriptor ring    (64 x 32 B, MSI-X 6)
 *   [0x0190_c000 .. 0x0191_0000): NOTIFY descriptor ring (64 x 32 B, MSI-X 8)
 *
 * Mount usage:
 *   mount -t kosmfs <tag> <mountpoint>
 */

#include <linux/atomic.h>
#include <linux/auxiliary_bus.h>
#include <linux/backing-dev.h>
#include <linux/bitops.h>
#include <linux/compiler.h>
#include <linux/completion.h>
#include <linux/dcache.h>
#include <linux/delay.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/falloc.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/highmem.h>
#include <linux/init.h>
#include <linux/interrupt.h>
#include <linux/jiffies.h>
#include <linux/kernel.h>
#include <linux/kref.h>
#include <linux/list.h>
#include <linux/log2.h>
#include <linux/minmax.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/mount.h>
#include <linux/mutex.h>
#include <linux/namei.h>
#include <linux/pagemap.h>
#include <linux/refcount.h>
#include <linux/rwsem.h>
#include <linux/sched.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/statfs.h>
#include <linux/string.h>
#include <linux/time64.h>
#include <linux/types.h>
#include <linux/uio.h>
#include <linux/version.h>
#include <linux/wait.h>
#include <linux/workqueue.h>
#include <linux/writeback.h>
#include <uapi/linux/fuse.h>
#include <asm/barrier.h>

#include "kosm_bus.h"

#define KOSM_FS_FUSE_MAJOR        7u
#define KOSM_FS_FUSE_MINOR        35u
#define KOSM_FS_ASYNC_RA_MAX      24u
#define KOSM_FS_DIRECT_PIPE_SLOTS 4u
#define KOSM_FS_MAX_RA_FOLIOS     (KOSM_FS_SLOT_MAX_READ / PAGE_SIZE)
#define KOSM_FS_READDIR_CHUNK     (64u * 1024u)
#define KOSM_FS_RPC_POLL_MS       30000u
#define KOSM_FS_RECONNECT_TRIES   40u
#define KOSM_FS_RECONNECT_STEP_MS 50u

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

/* ------------------------------------------------------------------------
 * File Operations (Regular Files & Directories)
 * ------------------------------------------------------------------------ */

static u32 kosm_fs_sanitize_open_flags(unsigned int f_flags, bool allow_trunc)
{
	u32 acc = f_flags & O_ACCMODE;
	u32 out;

	if (acc == 3u)
		acc = O_RDONLY;
	out = acc;
	if (f_flags & O_APPEND)
		out |= O_APPEND;
	if (f_flags & O_NONBLOCK)
		out |= O_NONBLOCK;
	if (allow_trunc && acc != O_RDONLY && (f_flags & O_TRUNC))
		out |= O_TRUNC;
	return out;
}

static struct kosm_fs_file *kosm_fs_attach_file(struct kosm_fs_dev *fs,
						struct inode *inode,
						u64 fh, u32 open_flags,
						bool is_dir, bool writable)
{
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_file *kf;
	unsigned long flags;

	kf = kzalloc(sizeof(*kf), GFP_KERNEL);
	if (!kf)
		return NULL;

	kf->fs = fs;
	kf->inode = inode;
	kf->nodeid = ki->nodeid;
	kf->fh = fh;
	kf->fsd_epoch = READ_ONCE(fs->fsd_epoch);
	kf->open_flags = open_flags;
	kf->is_dir = is_dir;
	kf->writable = writable;
	refcount_set(&kf->ref, 1);
	INIT_LIST_HEAD(&kf->list_node);

	if (!is_dir) {
		spin_lock_irqsave(&ki->lock, flags);
		if (writable)
			list_add(&kf->list_node, &ki->write_files);
		else
			list_add(&kf->list_node, &ki->read_files);
		spin_unlock_irqrestore(&ki->lock, flags);
	}
	return kf;
}

static int kosm_fs_open_common(struct inode *inode, struct file *file,
			       bool is_dir)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct fuse_open_in in;
	struct fuse_open_out out;
	struct kosm_fs_file *kf;
	bool writable = !is_dir && ((file->f_flags & O_ACCMODE) != O_RDONLY);
	int ret;

	if (ki->nodeid != FUSE_ROOT_ID &&
	    READ_ONCE(ki->fsd_epoch) != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	memset(&in, 0, sizeof(in));
	in.flags = is_dir ? O_RDONLY : kosm_fs_sanitize_open_flags(file->f_flags, false);

	ret = kosm_fs_rpc_simple(fs, is_dir ? FUSE_OPENDIR : FUSE_OPEN,
				 ki->nodeid, &in, sizeof(in), NULL, 0,
				 &out, sizeof(out), NULL, 0);
	if (ret)
		return ret;

	kf = kosm_fs_attach_file(fs, inode, out.fh, out.open_flags,
				 is_dir, writable);
	if (!kf) {
		struct fuse_release_in rin = { .fh = out.fh };

		(void)kosm_fs_rpc_simple(fs,
					 is_dir ? FUSE_RELEASEDIR : FUSE_RELEASE,
					 ki->nodeid, &rin, sizeof(rin),
					 NULL, 0, NULL, 0, NULL, 0);
		return -ENOMEM;
	}

	if (!is_dir) {
		file->f_ra.ra_pages = KOSM_FS_SLOT_MAX_READ / PAGE_SIZE;
		if (!(out.open_flags & FOPEN_KEEP_CACHE))
			invalidate_inode_pages2(inode->i_mapping);
	}

	file->private_data = kf;
	return 0;
}

static int kosm_fs_open(struct inode *inode, struct file *file)
{
	return kosm_fs_open_common(inode, file, false);
}

static int kosm_fs_opendir(struct inode *inode, struct file *file)
{
	return kosm_fs_open_common(inode, file, true);
}

static int kosm_fs_release(struct inode *inode, struct file *file)
{
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_file *kf = file->private_data;
	unsigned long flags;

	if (!kf)
		return 0;

	file->private_data = NULL;
	if (!kf->is_dir) {
		spin_lock_irqsave(&ki->lock, flags);
		list_del_init(&kf->list_node);
		spin_unlock_irqrestore(&ki->lock, flags);
	}
	kosm_fs_file_put(kf);
	return 0;
}

static int kosm_fs_flush(struct file *file, fl_owner_t id)
{
	struct kosm_fs_file *kf = file->private_data;
	struct kosm_fs_dev *fs;
	struct fuse_flush_in in;

	if (!kf || kf->is_dir)
		return 0;
	if (kf->open_flags & FOPEN_NOFLUSH)
		return 0;

	fs = kf->fs;
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch))
		return 0;

	memset(&in, 0, sizeof(in));
	in.fh = kf->fh;
	return kosm_fs_rpc_simple(fs, FUSE_FLUSH, kf->nodeid,
				  &in, sizeof(in), NULL, 0,
				  NULL, 0, NULL, 0);
}

static int kosm_fs_fsync_common(struct file *file, loff_t start, loff_t end,
				int datasync, bool is_dir)
{
	struct kosm_fs_file *kf = file->private_data;
	struct kosm_fs_dev *fs;
	struct fuse_fsync_in in;
	int ret;

	if (!kf)
		return -EBADF;
	fs = kf->fs;
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	if (!is_dir) {
		ret = file_write_and_wait_range(file, start, end);
		if (ret)
			return ret;
	}

	memset(&in, 0, sizeof(in));
	in.fh = kf->fh;
	in.fsync_flags = datasync ? FUSE_FSYNC_FDATASYNC : 0;
	return kosm_fs_rpc_simple(fs, is_dir ? FUSE_FSYNCDIR : FUSE_FSYNC,
				  kf->nodeid, &in, sizeof(in), NULL, 0,
				  NULL, 0, NULL, 0);
}

static int kosm_fs_fsync(struct file *file, loff_t start, loff_t end,
			 int datasync)
{
	return kosm_fs_fsync_common(file, start, end, datasync, false);
}

static int kosm_fs_fsyncdir(struct file *file, loff_t start, loff_t end,
			    int datasync)
{
	return kosm_fs_fsync_common(file, start, end, datasync, true);
}

/*
 * Direct BAR 4 -> iov_iter read path (used for O_DIRECT and FOPEN_DIRECT_IO).
 * Pipelines up to KOSM_FS_DIRECT_PIPE_SLOTS x 512 KiB = 2 MiB in flight across
 * guesthouse-fsd's GCD worker pool for multi-GiB/s throughput.
 */
static ssize_t kosm_fs_direct_read_iter(struct kiocb *iocb,
					struct iov_iter *to)
{
	struct file *file = iocb->ki_filp;
	struct kosm_fs_file *kf = file->private_data;
	struct kosm_fs_dev *fs = kf->fs;
	struct kosm_fs_slot *pipe[KOSM_FS_DIRECT_PIPE_SLOTS];
	u32 pipe_req[KOSM_FS_DIRECT_PIPE_SLOTS];
	loff_t pos = iocb->ki_pos;
	size_t rem = iov_iter_count(to);
	ssize_t total = 0;
	int err = 0;

	if (!rem)
		return 0;
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	while (rem > 0 && !err) {
		u32 inflight = 0;
		u32 i;
		loff_t sub_pos = pos;
		size_t sub_rem = rem;

		while (inflight < KOSM_FS_DIRECT_PIPE_SLOTS && sub_rem > 0) {
			u32 chunk = (u32)min_t(size_t, sub_rem, fs->max_read);
			struct kosm_fs_slot *slot;
			struct fuse_in_header ih;
			struct fuse_read_in ri;
			u8 *slot_va;

			slot = kosm_fs_alloc_slot(fs, false, inflight > 0);
			if (IS_ERR(slot)) {
				if (inflight > 0)
					break;
				err = PTR_ERR(slot);
				break;
			}

			slot_va = kosm_fs_slot_va(fs, slot->idx);
			ih = (struct fuse_in_header) {
				.len = sizeof(ih) + sizeof(ri),
				.opcode = FUSE_READ,
				.unique = slot->token,
				.nodeid = kf->nodeid,
				.uid = from_kuid(&init_user_ns, current_fsuid()),
				.gid = from_kgid(&init_user_ns, current_fsgid()),
				.pid = task_pid_nr(current),
			};
			memset(&ri, 0, sizeof(ri));
			ri.fh = kf->fh;
			ri.offset = (u64)sub_pos;
			ri.size = chunk;
			ri.flags = file->f_flags;

			memcpy(slot_va, &ih, sizeof(ih));
			memcpy(slot_va + sizeof(ih), &ri, sizeof(ri));

			err = kosm_fs_submit_slot(fs, slot,
						  sizeof(ih) + sizeof(ri),
						  sizeof(struct fuse_out_header) + chunk,
						  0);
			if (err) {
				kosm_fs_free_slot(fs, slot);
				break;
			}

			pipe[inflight] = slot;
			pipe_req[inflight] = chunk;
			inflight++;
			sub_pos += chunk;
			sub_rem -= chunk;
		}

		for (i = 0; i < inflight; i++) {
			struct kosm_fs_slot *slot = pipe[i];
			int werr = kosm_fs_wait_slot(fs, slot);

			if (!err && werr) {
				err = werr;
			} else if (!err) {
				u32 got = 0;

				if (slot->rep_len >= sizeof(struct fuse_out_header))
					got = min(slot->rep_len -
						  (u32)sizeof(struct fuse_out_header),
						  pipe_req[i]);
				if (got > 0) {
					u8 *src = kosm_fs_slot_va(fs, slot->idx) +
						  sizeof(struct fuse_out_header);
					size_t copied = copy_to_iter(src, got, to);

					total += copied;
					pos += copied;
					rem -= copied;
					if (copied < got)
						err = -EFAULT;
				}
				if (got < pipe_req[i])
					rem = 0; /* Short read / EOF */
			}
			kosm_fs_free_slot(fs, slot);
		}
	}

	iocb->ki_pos = pos;
	return total > 0 ? total : err;
}

static ssize_t kosm_fs_file_read_iter(struct kiocb *iocb, struct iov_iter *to)
{
	struct kosm_fs_file *kf = iocb->ki_filp->private_data;

	if (!kf)
		return -EBADF;
	if ((kf->open_flags & FOPEN_DIRECT_IO) || (iocb->ki_flags & IOCB_DIRECT))
		return kosm_fs_direct_read_iter(iocb, to);

	return filemap_read(iocb, to, 0);
}

static ssize_t kosm_fs_file_write_iter(struct kiocb *iocb,
				       struct iov_iter *from)
{
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_file *kf = file->private_data;
	struct kosm_fs_dev *fs;
	ssize_t written = 0;
	ssize_t ret;
	loff_t pos;

	if (!kf)
		return -EBADF;
	fs = kf->fs;
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	inode_lock(inode);
	if ((file->f_flags & O_APPEND) &&
	    (READ_ONCE(ki->attr_valid_until) == 0 ||
	     !time_before(jiffies, READ_ONCE(ki->attr_valid_until)))) {
		struct fuse_getattr_in gin = {
			.getattr_flags = FUSE_GETATTR_FH,
			.fh = kf->fh,
		};
		struct fuse_attr_out gout;

		if (kosm_fs_rpc_simple(fs, FUSE_GETATTR, kf->nodeid,
				       &gin, sizeof(gin), NULL, 0,
				       &gout, sizeof(gout), NULL, 0) == 0)
			kosm_fs_apply_attr(fs, inode, &gout.attr,
					   gout.attr_valid,
					   gout.attr_valid_nsec, true);
	}
	ret = generic_write_checks(iocb, from);
	if (ret <= 0)
		goto out_unlock;

	pos = iocb->ki_pos;
	while (iov_iter_count(from) > 0) {
		u32 chunk = (u32)min_t(size_t, iov_iter_count(from), fs->max_write);
		struct kosm_fs_slot *slot;
		struct fuse_in_header ih;
		struct fuse_write_in wi;
		struct fuse_write_out wo;
		u8 *slot_va;
		size_t copied;
		u32 header_bytes = sizeof(ih) + sizeof(wi);
		int err;

		slot = kosm_fs_alloc_slot(fs, false, false);
		if (IS_ERR(slot)) {
			ret = PTR_ERR(slot);
			break;
		}

		slot_va = kosm_fs_slot_va(fs, slot->idx);
		copied = copy_from_iter(slot_va + header_bytes, chunk, from);
		if (!copied) {
			kosm_fs_free_slot(fs, slot);
			ret = -EFAULT;
			break;
		}
		chunk = (u32)copied;

		ih = (struct fuse_in_header) {
			.len = header_bytes + chunk,
			.opcode = FUSE_WRITE,
			.unique = slot->token,
			.nodeid = kf->nodeid,
			.uid = from_kuid(&init_user_ns, current_fsuid()),
			.gid = from_kgid(&init_user_ns, current_fsgid()),
			.pid = task_pid_nr(current),
		};
		memset(&wi, 0, sizeof(wi));
		wi.fh = kf->fh;
		wi.offset = (u64)pos;
		wi.size = chunk;
		wi.flags = file->f_flags;

		memcpy(slot_va, &ih, sizeof(ih));
		memcpy(slot_va + sizeof(ih), &wi, sizeof(wi));

		err = kosm_fs_submit_slot(fs, slot, header_bytes + chunk,
					  sizeof(struct fuse_out_header) + sizeof(wo),
					  0);
		if (!err)
			err = kosm_fs_wait_slot(fs, slot);
		if (!err) {
			if (slot->rep_len < sizeof(struct fuse_out_header) + sizeof(wo)) {
				err = -EIO;
			} else {
				memcpy(&wo, slot_va + sizeof(struct fuse_out_header),
				       sizeof(wo));
				if (wo.size > chunk)
					wo.size = chunk;
			}
		}
		kosm_fs_free_slot(fs, slot);

		if (err) {
			iov_iter_revert(from, chunk);
			ret = err;
			break;
		}
		if (wo.size < chunk)
			iov_iter_revert(from, chunk - wo.size);
		if (wo.size > 0) {
			pgoff_t start_pg = (pgoff_t)((u64)pos >> PAGE_SHIFT);
			pgoff_t end_pg = (pgoff_t)(((u64)pos + wo.size - 1ULL) >> PAGE_SHIFT);

			invalidate_inode_pages2_range(inode->i_mapping,
						      start_pg, end_pg);
			pos += wo.size;
			written += wo.size;
			if (pos > i_size_read(inode))
				i_size_write(inode, pos);
		}
		if (wo.size < chunk)
			break;
	}

	if (written > 0) {
		iocb->ki_pos = pos;
		WRITE_ONCE(ki->attr_valid_until, 0);
		ret = written;
	}

out_unlock:
	inode_unlock(inode);
	return ret;
}

static long kosm_fs_fallocate(struct file *file, int mode, loff_t offset,
			      loff_t len)
{
	struct inode *inode = file_inode(file);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_file *kf = file->private_data;
	struct kosm_fs_dev *fs;
	struct fuse_fallocate_in in;
	int ret;

	if (!kf)
		return -EBADF;
	fs = kf->fs;
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	memset(&in, 0, sizeof(in));
	in.fh = kf->fh;
	in.offset = (u64)offset;
	in.length = (u64)len;
	in.mode = (u32)mode;

	inode_lock(inode);
	ret = kosm_fs_rpc_simple(fs, FUSE_FALLOCATE, kf->nodeid,
				 &in, sizeof(in), NULL, 0,
				 NULL, 0, NULL, 0);
	if (!ret) {
		WRITE_ONCE(ki->attr_valid_until, 0);
		if (!(mode & FALLOC_FL_KEEP_SIZE) &&
		    offset + len > i_size_read(inode))
			i_size_write(inode, offset + len);
		if (mode & (FALLOC_FL_PUNCH_HOLE | FALLOC_FL_ZERO_RANGE))
			invalidate_inode_pages2(inode->i_mapping);
	}
	inode_unlock(inode);
	return ret;
}

static int kosm_fs_iterate_shared(struct file *file, struct dir_context *ctx)
{
	struct inode *inode = file_inode(file);
	struct kosm_fs_file *kf = file->private_data;
	struct kosm_fs_dev *fs;
	struct kosm_fs_slot *slot;
	int ret = 0;

	if (!kf || !kf->is_dir)
		return -EBADF;
	fs = kf->fs;
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	for (;;) {
		struct fuse_in_header ih;
		struct fuse_read_in ri;
		u8 *slot_va;
		u32 data_len, off = 0;
		bool emitted = false;

		slot = kosm_fs_alloc_slot(fs, false, false);
		if (IS_ERR(slot))
			return PTR_ERR(slot);

		slot_va = kosm_fs_slot_va(fs, slot->idx);
		ih = (struct fuse_in_header) {
			.len = sizeof(ih) + sizeof(ri),
			.opcode = FUSE_READDIR,
			.unique = slot->token,
			.nodeid = kf->nodeid,
			.uid = from_kuid(&init_user_ns, current_fsuid()),
			.gid = from_kgid(&init_user_ns, current_fsgid()),
			.pid = task_pid_nr(current),
		};
		memset(&ri, 0, sizeof(ri));
		ri.fh = kf->fh;
		ri.offset = (u64)ctx->pos;
		ri.size = KOSM_FS_READDIR_CHUNK;

		memcpy(slot_va, &ih, sizeof(ih));
		memcpy(slot_va + sizeof(ih), &ri, sizeof(ri));

		ret = kosm_fs_submit_slot(fs, slot, sizeof(ih) + sizeof(ri),
					  sizeof(struct fuse_out_header) +
					  KOSM_FS_READDIR_CHUNK, 0);
		if (!ret)
			ret = kosm_fs_wait_slot(fs, slot);
		if (ret) {
			kosm_fs_free_slot(fs, slot);
			return ret;
		}
		if (slot->rep_len <= sizeof(struct fuse_out_header)) {
			kosm_fs_free_slot(fs, slot);
			return 0;
		}

		data_len = min(slot->rep_len - (u32)sizeof(struct fuse_out_header),
			       KOSM_FS_READDIR_CHUNK);

		while (off + FUSE_NAME_OFFSET <= data_len) {
			const struct fuse_dirent *de =
				(const struct fuse_dirent *)(slot_va +
							     sizeof(struct fuse_out_header) + off);
			u32 reclen;
			u64 ino;

			if (de->namelen == 0 || de->namelen > NAME_MAX) {
				ret = -EIO;
				break;
			}
			reclen = FUSE_DIRENT_SIZE(de);
			if (reclen < FUSE_NAME_OFFSET || off + reclen > data_len) {
				ret = -EIO;
				break;
			}
			ino = de->ino;
			if (!ino) {
				if (de->namelen == 2 &&
				    de->name[0] == '.' && de->name[1] == '.')
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 19, 0)
					ino = d_parent_ino(file->f_path.dentry);
#else
					ino = parent_ino(file->f_path.dentry);
#endif
				else
					ino = inode->i_ino;
			}
			if (!dir_emit(ctx, de->name, de->namelen, ino, de->type)) {
				kosm_fs_free_slot(fs, slot);
				return 0;
			}
			ctx->pos = (loff_t)de->off;
			off += reclen;
			emitted = true;
		}

		kosm_fs_free_slot(fs, slot);
		if (ret || !emitted)
			return ret;
	}
}

/* ------------------------------------------------------------------------
 * Address Space Operations (Async 512 KiB Readahead + Folio Read/Writeback)
 * ------------------------------------------------------------------------ */

static int kosm_fs_read_folio(struct file *file, struct folio *folio)
{
	struct inode *inode = folio->mapping->host;
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	struct kosm_fs_file *kf = NULL;
	bool put_kf = false;
	struct kosm_fs_slot *slot;
	struct fuse_in_header ih;
	struct fuse_read_in ri;
	u8 *slot_va;
	size_t fsize = folio_size(folio);
	u32 got = 0;
	int ret;

	if (file && file->private_data) {
		kf = file->private_data;
	} else {
		kf = kosm_fs_get_open_file(ki, false);
		put_kf = true;
	}
	if (!kf) {
		folio_end_read(folio, false);
		return -EBADF;
	}
	if (kf->fsd_epoch != READ_ONCE(fs->fsd_epoch)) {
		if (put_kf)
			kosm_fs_file_put(kf);
		folio_end_read(folio, false);
		return -ESTALE;
	}

	slot = kosm_fs_alloc_slot(fs, false, false);
	if (IS_ERR(slot)) {
		ret = PTR_ERR(slot);
		if (put_kf)
			kosm_fs_file_put(kf);
		folio_end_read(folio, false);
		return ret;
	}

	slot_va = kosm_fs_slot_va(fs, slot->idx);
	ih = (struct fuse_in_header) {
		.len = sizeof(ih) + sizeof(ri),
		.opcode = FUSE_READ,
		.unique = slot->token,
		.nodeid = kf->nodeid,
		.uid = from_kuid(&init_user_ns, current_fsuid()),
		.gid = from_kgid(&init_user_ns, current_fsgid()),
		.pid = task_pid_nr(current),
	};
	memset(&ri, 0, sizeof(ri));
	ri.fh = kf->fh;
	ri.offset = (u64)folio_pos(folio);
	ri.size = (u32)min_t(size_t, fsize, fs->max_read);

	memcpy(slot_va, &ih, sizeof(ih));
	memcpy(slot_va + sizeof(ih), &ri, sizeof(ri));

	ret = kosm_fs_submit_slot(fs, slot, sizeof(ih) + sizeof(ri),
				  sizeof(struct fuse_out_header) + ri.size, 0);
	if (!ret)
		ret = kosm_fs_wait_slot(fs, slot);

	if (!ret && slot->rep_len >= sizeof(struct fuse_out_header)) {
		got = min(slot->rep_len - (u32)sizeof(struct fuse_out_header),
			  (u32)fsize);
		if (got)
			memcpy_to_folio(folio, 0,
					slot_va + sizeof(struct fuse_out_header),
					got);
		if (got < fsize)
			folio_zero_range(folio, got, fsize - got);
		folio_end_read(folio, true);
	} else {
		folio_end_read(folio, false);
	}

	kosm_fs_free_slot(fs, slot);
	if (put_kf)
		kosm_fs_file_put(kf);
	return ret;
}

static void kosm_fs_readahead(struct readahead_control *ractl)
{
	struct inode *inode = ractl->mapping->host;
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	struct kosm_fs_file *kf = NULL;
	bool put_base_kf = false;
	u32 submitted_batches = 0;

	if (ractl->file && ractl->file->private_data) {
		kf = ractl->file->private_data;
	} else {
		kf = kosm_fs_get_open_file(ki, false);
		put_base_kf = true;
	}
	if (!kf || kf->fsd_epoch != READ_ONCE(fs->fsd_epoch) ||
	    READ_ONCE(fs->removing)) {
		if (put_base_kf)
			kosm_fs_file_put(kf);
		return;
	}

	while (readahead_count(ractl) > 0) {
		struct kosm_fs_slot *slot;
		struct folio *folio;
		struct fuse_in_header ih;
		struct fuse_read_in ri;
		u8 *slot_va;
		u64 start_off = 0;
		u32 total_bytes = 0;
		u32 nr = 0;
		int err;

		/* Block only on the first batch if async slots are busy; stop cleanly after. */
		slot = kosm_fs_alloc_slot(fs, true, submitted_batches > 0);
		if (IS_ERR(slot))
			break;

		while (nr < KOSM_FS_MAX_RA_FOLIOS &&
		       total_bytes + PAGE_SIZE <= fs->max_read) {
			folio = readahead_folio(ractl);
			if (!folio)
				break;
			if (nr == 0)
				start_off = (u64)folio_pos(folio);

			/* Hold strong ref across async completion on io_wq. */
			folio_get(folio);
			slot->ra_folios[nr++] = folio;
			total_bytes += (u32)folio_size(folio);

			if (total_bytes >= fs->max_read)
				break;
		}

		if (nr == 0) {
			kosm_fs_free_slot(fs, slot);
			break;
		}

		refcount_inc(&kf->ref);
		slot->ra_kf = kf;
		slot->ra_nr_folios = nr;
		slot->ra_req_len = min(total_bytes, fs->max_read);

		slot_va = kosm_fs_slot_va(fs, slot->idx);
		ih = (struct fuse_in_header) {
			.len = sizeof(ih) + sizeof(ri),
			.opcode = FUSE_READ,
			.unique = slot->token,
			.nodeid = kf->nodeid,
			.uid = from_kuid(&init_user_ns, current_fsuid()),
			.gid = from_kgid(&init_user_ns, current_fsgid()),
			.pid = task_pid_nr(current),
		};
		memset(&ri, 0, sizeof(ri));
		ri.fh = kf->fh;
		ri.offset = start_off;
		ri.size = slot->ra_req_len;

		memcpy(slot_va, &ih, sizeof(ih));
		memcpy(slot_va + sizeof(ih), &ri, sizeof(ri));

		err = kosm_fs_submit_slot(fs, slot, sizeof(ih) + sizeof(ri),
					  sizeof(struct fuse_out_header) +
					  slot->ra_req_len, 0);
		if (err) {
			u32 i;

			for (i = 0; i < nr; i++) {
				folio_end_read(slot->ra_folios[i], false);
				folio_put(slot->ra_folios[i]);
				slot->ra_folios[i] = NULL;
			}
			slot->ra_kf = NULL;
			slot->ra_nr_folios = 0;
			slot->ra_req_len = 0;
			kosm_fs_free_slot(fs, slot);
			kosm_fs_file_put(kf);
			break;
		}
		submitted_batches++;
	}

	if (put_base_kf)
		kosm_fs_file_put(kf);
}

static int kosm_fs_writepages(struct address_space *mapping,
			      struct writeback_control *wbc)
{
	struct inode *inode = mapping->host;
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	struct kosm_fs_file *kf;
	struct folio_batch fbatch;
	pgoff_t index;
	pgoff_t end;
	loff_t isize = i_size_read(inode);
	int ret = 0;

	if (READ_ONCE(fs->removing))
		return -ENODEV;

	kf = kosm_fs_get_open_file(ki, true);
	if (!kf)
		return 0;

	if (wbc->range_cyclic) {
		index = 0;
		end = (pgoff_t)-1;
	} else {
		index = (pgoff_t)(wbc->range_start >> PAGE_SHIFT);
		end = (pgoff_t)(wbc->range_end >> PAGE_SHIFT);
	}

	folio_batch_init(&fbatch);
	while (index <= end) {
		unsigned int nr, i;

		nr = filemap_get_folios_tag(mapping, &index, end,
					    PAGECACHE_TAG_DIRTY, &fbatch);
		if (!nr)
			break;

		for (i = 0; i < nr; i++) {
			struct folio *folio = fbatch.folios[i];
			loff_t fpos;
			size_t fsize, len;
			struct kosm_fs_slot *slot;
			struct fuse_in_header ih;
			struct fuse_write_in wi;
			u8 *slot_va;
			int err;

			folio_lock(folio);
			if (folio->mapping != mapping ||
			    !folio_test_dirty(folio)) {
				folio_unlock(folio);
				continue;
			}
			folio_wait_writeback(folio);
			if (!folio_clear_dirty_for_io(folio)) {
				folio_unlock(folio);
				continue;
			}
			folio_start_writeback(folio);
			folio_unlock(folio);

			fpos = folio_pos(folio);
			fsize = folio_size(folio);
			if (fpos >= isize) {
				folio_end_writeback(folio);
				continue;
			}
			len = min_t(size_t, fsize, (size_t)(isize - fpos));
			len = min_t(size_t, len, fs->max_write);

			slot = kosm_fs_alloc_slot(fs, false, false);
			if (IS_ERR(slot)) {
				ret = PTR_ERR(slot);
				folio_end_writeback(folio);
				continue;
			}

			slot_va = kosm_fs_slot_va(fs, slot->idx);
			ih = (struct fuse_in_header) {
				.len = sizeof(ih) + sizeof(wi) + (u32)len,
				.opcode = FUSE_WRITE,
				.unique = slot->token,
				.nodeid = kf->nodeid,
				.uid = from_kuid(&init_user_ns, current_fsuid()),
				.gid = from_kgid(&init_user_ns, current_fsgid()),
				.pid = task_pid_nr(current),
			};
			memset(&wi, 0, sizeof(wi));
			wi.fh = kf->fh;
			wi.offset = (u64)fpos;
			wi.size = (u32)len;

			memcpy(slot_va, &ih, sizeof(ih));
			memcpy(slot_va + sizeof(ih), &wi, sizeof(wi));
			memcpy_from_folio(slot_va + sizeof(ih) + sizeof(wi),
					  folio, 0, len);

			err = kosm_fs_submit_slot(fs, slot,
						  sizeof(ih) + sizeof(wi) + (u32)len,
						  sizeof(struct fuse_out_header) +
						  sizeof(struct fuse_write_out),
						  0);
			if (!err)
				err = kosm_fs_wait_slot(fs, slot);
			kosm_fs_free_slot(fs, slot);

			if (err && !ret)
				ret = err;
			folio_end_writeback(folio);
		}
		folio_batch_release(&fbatch);
	}

	kosm_fs_file_put(kf);
	return ret;
}

static const struct address_space_operations kosm_fs_aops = {
	.read_folio  = kosm_fs_read_folio,
	.readahead   = kosm_fs_readahead,
	.dirty_folio = filemap_dirty_folio,
	.writepages  = kosm_fs_writepages,
};

/* ------------------------------------------------------------------------
 * Inode Operations (Lookup, Create/Atomic Open, Mkdir, Unlink, Rename, etc.)
 * ------------------------------------------------------------------------ */

static struct dentry *kosm_fs_lookup(struct inode *dir, struct dentry *dentry,
				     unsigned int flags)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct kosm_fs_inode *dir_ki = kosm_fs_inode(dir);
	struct fuse_entry_out out;
	struct inode *inode;
	struct dentry *res;
	int ret;

	if (dentry->d_name.len > NAME_MAX)
		return ERR_PTR(-ENAMETOOLONG);

	if (unlikely(smp_load_acquire(&fs->ctrl->fsd_epoch) !=
		     READ_ONCE(fs->fsd_epoch)))
		flush_work(&fs->reconnect_work);

	if (dir_ki->nodeid != FUSE_ROOT_ID &&
	    READ_ONCE(dir_ki->fsd_epoch) != READ_ONCE(fs->fsd_epoch))
		return ERR_PTR(-ESTALE);

	ret = kosm_fs_rpc_simple(fs, FUSE_LOOKUP, dir_ki->nodeid,
				 dentry->d_name.name, dentry->d_name.len + 1u,
				 NULL, 0, &out, sizeof(out), NULL, 0);
	if (ret == -ENOENT) {
		/* Negative dentry kept uncached so new host files appear immediately. */
		return d_splice_alias(NULL, dentry);
	}
	if (ret)
		return ERR_PTR(ret);

	inode = kosm_fs_iget(dir->i_sb, out.nodeid, out.generation, &out.attr,
			     out.attr_valid, out.attr_valid_nsec, true);
	if (IS_ERR(inode)) {
		kosm_fs_send_forget(fs, out.nodeid, 1);
		return ERR_CAST(inode);
	}

	res = d_splice_alias(inode, dentry);
	if (!IS_ERR(res))
		kosm_fs_set_dentry_valid(fs, res ? res : dentry,
					 out.entry_valid, out.entry_valid_nsec);
	return res;
}

static int kosm_fs_finish_open(struct inode *inode, struct file *file)
{
	(void)inode;
	file->f_ra.ra_pages = KOSM_FS_SLOT_MAX_READ / PAGE_SIZE;
	return 0;
}

static int kosm_fs_do_create(struct inode *dir, struct dentry *dentry,
			     umode_t mode, unsigned int open_flags,
			     struct fuse_entry_out *entry_out,
			     struct fuse_open_out *open_out)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct kosm_fs_inode *dir_ki = kosm_fs_inode(dir);
	struct fuse_create_in in;
	u8 out_buf[sizeof(*entry_out) + sizeof(*open_out)];
	int ret;

	if (dentry->d_name.len > NAME_MAX)
		return -ENAMETOOLONG;

	memset(&in, 0, sizeof(in));
	in.flags = kosm_fs_sanitize_open_flags(open_flags, false);
	in.mode = S_IFREG | (mode & 07777);
	in.umask = current_umask();

	ret = kosm_fs_rpc_simple(fs, FUSE_CREATE, dir_ki->nodeid,
				 &in, sizeof(in),
				 dentry->d_name.name, dentry->d_name.len + 1u,
				 out_buf, sizeof(out_buf), NULL, 0);
	if (ret)
		return ret;

	memcpy(entry_out, out_buf, sizeof(*entry_out));
	memcpy(open_out, out_buf + sizeof(*entry_out), sizeof(*open_out));
	WRITE_ONCE(dir_ki->attr_valid_until, 0);
	return 0;
}

static int kosm_fs_atomic_open(struct inode *dir, struct dentry *dentry,
			       struct file *file, unsigned int open_flag,
			       umode_t create_mode)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct fuse_entry_out entry_out;
	struct fuse_open_out open_out;
	struct inode *inode;
	struct dentry *res = NULL;
	struct kosm_fs_file *kf;
	bool writable;
	int err;

	if (!(open_flag & O_CREAT)) {
		if (d_in_lookup(dentry))
			res = kosm_fs_lookup(dir, dentry, 0);
		return finish_no_open(file, res);
	}

	err = kosm_fs_do_create(dir, dentry, create_mode, open_flag,
				&entry_out, &open_out);
	if (err == -EEXIST && !(open_flag & O_EXCL)) {
		if (d_in_lookup(dentry))
			res = kosm_fs_lookup(dir, dentry, 0);
		return finish_no_open(file, res);
	}
	if (err)
		return err;

	inode = kosm_fs_iget(dir->i_sb, entry_out.nodeid, entry_out.generation,
			     &entry_out.attr, entry_out.attr_valid,
			     entry_out.attr_valid_nsec, true);
	if (IS_ERR(inode)) {
		struct fuse_release_in rin = { .fh = open_out.fh };

		(void)kosm_fs_rpc_simple(fs, FUSE_RELEASE, entry_out.nodeid,
					 &rin, sizeof(rin), NULL, 0,
					 NULL, 0, NULL, 0);
		kosm_fs_send_forget(fs, entry_out.nodeid, 1);
		return PTR_ERR(inode);
	}

	res = d_splice_alias(inode, dentry);
	if (IS_ERR(res)) {
		struct fuse_release_in rin = { .fh = open_out.fh };

		(void)kosm_fs_rpc_simple(fs, FUSE_RELEASE, entry_out.nodeid,
					 &rin, sizeof(rin), NULL, 0,
					 NULL, 0, NULL, 0);
		return PTR_ERR(res);
	}

	{
		struct dentry *target = res ? res : dentry;
		struct inode *target_inode = d_inode(target);

		kosm_fs_set_dentry_valid(fs, target,
					 entry_out.entry_valid,
					 entry_out.entry_valid_nsec);

		writable = ((open_flag & O_ACCMODE) != O_RDONLY);
		kf = kosm_fs_attach_file(fs, target_inode, open_out.fh,
					 open_out.open_flags, false, writable);
		if (!kf) {
			struct fuse_release_in rin = { .fh = open_out.fh };

			(void)kosm_fs_rpc_simple(fs, FUSE_RELEASE, entry_out.nodeid,
						 &rin, sizeof(rin), NULL, 0,
						 NULL, 0, NULL, 0);
			dput(res);
			return -ENOMEM;
		}

		file->private_data = kf;
		file->f_mode |= FMODE_CREATED;
		err = finish_open(file, target, kosm_fs_finish_open);
		if (err)
			kosm_fs_release(target_inode, file);
		dput(res);
		return err;
	}
}

#if LINUX_VERSION_CODE >= KERNEL_VERSION(7, 0, 0)
static int kosm_fs_create(struct mnt_idmap *idmap, struct inode *dir,
			  struct dentry *dentry, umode_t mode)
{
	bool excl = false;
#else
static int kosm_fs_create(struct mnt_idmap *idmap, struct inode *dir,
			  struct dentry *dentry, umode_t mode, bool excl)
{
#endif
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct fuse_entry_out entry_out;
	struct fuse_open_out open_out;
	struct fuse_release_in rin;
	struct inode *inode;
	int ret;

	ret = kosm_fs_do_create(dir, dentry, mode,
				O_RDWR | O_CREAT | (excl ? O_EXCL : 0),
				&entry_out, &open_out);
	if (ret)
		return ret;

	memset(&rin, 0, sizeof(rin));
	rin.fh = open_out.fh;
	(void)kosm_fs_rpc_simple(fs, FUSE_RELEASE, entry_out.nodeid,
				 &rin, sizeof(rin), NULL, 0,
				 NULL, 0, NULL, 0);

	inode = kosm_fs_iget(dir->i_sb, entry_out.nodeid, entry_out.generation,
			     &entry_out.attr, entry_out.attr_valid,
			     entry_out.attr_valid_nsec, true);
	if (IS_ERR(inode)) {
		kosm_fs_send_forget(fs, entry_out.nodeid, 1);
		return PTR_ERR(inode);
	}

	d_instantiate(dentry, inode);
	kosm_fs_set_dentry_valid(fs, dentry,
				 entry_out.entry_valid,
				 entry_out.entry_valid_nsec);
	return 0;
}

#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 15, 0)
static struct dentry *kosm_fs_mkdir(struct mnt_idmap *idmap, struct inode *dir,
				    struct dentry *dentry, umode_t mode)
#else
static int kosm_fs_mkdir(struct mnt_idmap *idmap, struct inode *dir,
			 struct dentry *dentry, umode_t mode)
#endif
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct kosm_fs_inode *dir_ki = kosm_fs_inode(dir);
	struct fuse_mkdir_in in;
	struct fuse_entry_out out;
	struct inode *inode;
	int ret;

	if (dentry->d_name.len > NAME_MAX) {
		ret = -ENAMETOOLONG;
		goto err_out;
	}

	memset(&in, 0, sizeof(in));
	in.mode = mode & 07777;
	in.umask = current_umask();

	ret = kosm_fs_rpc_simple(fs, FUSE_MKDIR, dir_ki->nodeid,
				 &in, sizeof(in),
				 dentry->d_name.name, dentry->d_name.len + 1u,
				 &out, sizeof(out), NULL, 0);
	if (ret)
		goto err_out;

	WRITE_ONCE(dir_ki->attr_valid_until, 0);
	inode = kosm_fs_iget(dir->i_sb, out.nodeid, out.generation, &out.attr,
			     out.attr_valid, out.attr_valid_nsec, true);
	if (IS_ERR(inode)) {
		kosm_fs_send_forget(fs, out.nodeid, 1);
		ret = PTR_ERR(inode);
		goto err_out;
	}

#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 15, 0)
	{
		struct dentry *res = d_splice_alias(inode, dentry);

		if (!IS_ERR(res))
			kosm_fs_set_dentry_valid(fs, res ? res : dentry,
						 out.entry_valid,
						 out.entry_valid_nsec);
		return res;
	}
err_out:
	return ERR_PTR(ret);
#else
	d_instantiate(dentry, inode);
	kosm_fs_set_dentry_valid(fs, dentry, out.entry_valid, out.entry_valid_nsec);
	return 0;
err_out:
	return ret;
#endif
}

static int kosm_fs_unlink_common(struct inode *dir, struct dentry *dentry,
				 u32 opcode)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct kosm_fs_inode *dir_ki = kosm_fs_inode(dir);
	struct kosm_fs_dentry *kd = READ_ONCE(dentry->d_fsdata);
	int ret;

	ret = kosm_fs_rpc_simple(fs, opcode, dir_ki->nodeid,
				 dentry->d_name.name, dentry->d_name.len + 1u,
				 NULL, 0, NULL, 0, NULL, 0);
	if (!ret) {
		WRITE_ONCE(dir_ki->attr_valid_until, 0);
		if (kd)
			WRITE_ONCE(kd->valid_until, 0);
		if (d_really_is_positive(dentry))
			drop_nlink(d_inode(dentry));
	}
	return ret;
}

static int kosm_fs_unlink(struct inode *dir, struct dentry *dentry)
{
	return kosm_fs_unlink_common(dir, dentry, FUSE_UNLINK);
}

static int kosm_fs_rmdir(struct inode *dir, struct dentry *dentry)
{
	return kosm_fs_unlink_common(dir, dentry, FUSE_RMDIR);
}

static int kosm_fs_rename(struct mnt_idmap *idmap,
			  struct inode *old_dir, struct dentry *old_dentry,
			  struct inode *new_dir, struct dentry *new_dentry,
			  unsigned int flags)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(old_dir->i_sb);
	struct kosm_fs_inode *old_ki = kosm_fs_inode(old_dir);
	struct kosm_fs_inode *new_ki = kosm_fs_inode(new_dir);
	struct fuse_rename2_in in2;
	u8 names[NAME_MAX * 2 + 4];
	u32 old_len = old_dentry->d_name.len + 1u;
	u32 new_len = new_dentry->d_name.len + 1u;
	int ret;

	if (old_dentry->d_name.len > NAME_MAX ||
	    new_dentry->d_name.len > NAME_MAX)
		return -ENAMETOOLONG;

	memcpy(names, old_dentry->d_name.name, old_len);
	memcpy(names + old_len, new_dentry->d_name.name, new_len);

	memset(&in2, 0, sizeof(in2));
	in2.newdir = new_ki->nodeid;
	in2.flags = flags;

	ret = kosm_fs_rpc_simple(fs, FUSE_RENAME2, old_ki->nodeid,
				 &in2, sizeof(in2),
				 names, old_len + new_len,
				 NULL, 0, NULL, 0);
	if (ret == -ENOSYS && flags == 0) {
		struct fuse_rename_in in1 = { .newdir = new_ki->nodeid };

		ret = kosm_fs_rpc_simple(fs, FUSE_RENAME, old_ki->nodeid,
					 &in1, sizeof(in1),
					 names, old_len + new_len,
					 NULL, 0, NULL, 0);
	}
	if (!ret) {
		struct kosm_fs_dentry *kd;

		WRITE_ONCE(old_ki->attr_valid_until, 0);
		WRITE_ONCE(new_ki->attr_valid_until, 0);
		kd = READ_ONCE(old_dentry->d_fsdata);
		if (kd)
			WRITE_ONCE(kd->valid_until, 0);
		kd = READ_ONCE(new_dentry->d_fsdata);
		if (kd)
			WRITE_ONCE(kd->valid_until, 0);
	}
	return ret;
}

static int kosm_fs_symlink(struct mnt_idmap *idmap, struct inode *dir,
			   struct dentry *dentry, const char *target)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dir->i_sb);
	struct kosm_fs_inode *dir_ki = kosm_fs_inode(dir);
	struct fuse_entry_out out;
	struct inode *inode;
	size_t target_len = strlen(target) + 1;
	int ret;

	if (dentry->d_name.len > NAME_MAX || target_len > PATH_MAX)
		return -ENAMETOOLONG;

	ret = kosm_fs_rpc_simple(fs, FUSE_SYMLINK, dir_ki->nodeid,
				 dentry->d_name.name, dentry->d_name.len + 1u,
				 target, (u32)target_len,
				 &out, sizeof(out), NULL, 0);
	if (ret)
		return ret;

	WRITE_ONCE(dir_ki->attr_valid_until, 0);
	inode = kosm_fs_iget(dir->i_sb, out.nodeid, out.generation, &out.attr,
			     out.attr_valid, out.attr_valid_nsec, true);
	if (IS_ERR(inode)) {
		kosm_fs_send_forget(fs, out.nodeid, 1);
		return PTR_ERR(inode);
	}
	d_instantiate(dentry, inode);
	kosm_fs_set_dentry_valid(fs, dentry, out.entry_valid, out.entry_valid_nsec);
	return 0;
}

static const char *kosm_fs_get_link(struct dentry *dentry, struct inode *inode,
				    struct delayed_call *done)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	char *buf;
	u32 actual = 0;
	int ret;

	if (!dentry)
		return ERR_PTR(-ECHILD);

	buf = kmalloc(PATH_MAX + 1, GFP_KERNEL);
	if (!buf)
		return ERR_PTR(-ENOMEM);

	ret = kosm_fs_rpc_simple(fs, FUSE_READLINK, ki->nodeid, NULL, 0,
				 NULL, 0, buf, PATH_MAX, &actual, 0);
	if (ret) {
		kfree(buf);
		return ERR_PTR(ret);
	}
	buf[min_t(u32, actual, PATH_MAX)] = '\0';
	set_delayed_call(done, kfree_link, buf);
	return buf;
}

static int kosm_fs_getattr(struct mnt_idmap *idmap, const struct path *path,
			   struct kstat *stat, u32 request_mask,
			   unsigned int query_flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	u64 cur_epoch = READ_ONCE(fs->fsd_epoch);
	u64 cur_gen = (u64)atomic64_read(&fs->inval_gen);
	unsigned long valid_until = READ_ONCE(ki->attr_valid_until);
	struct fuse_getattr_in in;
	struct fuse_attr_out out;
	struct kosm_fs_file *kf;
	int ret;

	/* Fast path: valid cached attributes -> zero RPCs (< 1 us warm stat). */
	if (!(query_flags & AT_STATX_FORCE_SYNC) &&
	    valid_until != 0 &&
	    READ_ONCE(ki->fsd_epoch) == cur_epoch &&
	    READ_ONCE(ki->inval_gen) == cur_gen &&
	    time_before(jiffies, valid_until)) {
		generic_fillattr(idmap, request_mask, inode, stat);
		return 0;
	}

	if (unlikely(smp_load_acquire(&fs->ctrl->fsd_epoch) != cur_epoch))
		flush_work(&fs->reconnect_work);

	if (ki->nodeid != FUSE_ROOT_ID &&
	    READ_ONCE(ki->fsd_epoch) != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	memset(&in, 0, sizeof(in));
	kf = kosm_fs_get_open_file(ki, false);
	if (kf && kf->fsd_epoch == READ_ONCE(fs->fsd_epoch)) {
		in.getattr_flags = FUSE_GETATTR_FH;
		in.fh = kf->fh;
	}

	ret = kosm_fs_rpc_simple(fs, FUSE_GETATTR, ki->nodeid,
				 &in, sizeof(in), NULL, 0,
				 &out, sizeof(out), NULL, 0);
	kosm_fs_file_put(kf);
	if (ret)
		return ret;

	kosm_fs_apply_attr(fs, inode, &out.attr,
			   out.attr_valid, out.attr_valid_nsec, true);
	generic_fillattr(idmap, request_mask, inode, stat);
	return 0;
}

static int kosm_fs_do_setattr_rpc(struct kosm_fs_dev *fs, struct inode *inode,
				  const struct fuse_setattr_in *in)
{
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct fuse_attr_out out;
	int ret;

	ret = kosm_fs_rpc_simple(fs, FUSE_SETATTR, ki->nodeid,
				 in, sizeof(*in), NULL, 0,
				 &out, sizeof(out), NULL, 0);
	if (!ret)
		kosm_fs_apply_attr(fs, inode, &out.attr,
				   out.attr_valid, out.attr_valid_nsec, false);
	return ret;
}

static int kosm_fs_setattr(struct mnt_idmap *idmap, struct dentry *dentry,
			   struct iattr *attr)
{
	struct inode *inode = d_inode(dentry);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);
	unsigned int valid = attr->ia_valid;
	int ret;

	ret = setattr_prepare(idmap, dentry, attr);
	if (ret)
		return ret;

	if (ki->nodeid != FUSE_ROOT_ID &&
	    READ_ONCE(ki->fsd_epoch) != READ_ONCE(fs->fsd_epoch))
		return -ESTALE;

	/*
	 * guesthouse-fsd validates FATTR_SIZE, FATTR_MODE, and FATTR_ATIME/MTIME
	 * as separate mutations; dispatch ATTR_SIZE independently first so
	 * truncate() never fails when VFS also passes ATTR_MTIME/ATTR_CTIME.
	 */
	if (valid & ATTR_SIZE) {
		struct fuse_setattr_in in;
		struct kosm_fs_file *kf = NULL;

		memset(&in, 0, sizeof(in));
		in.valid = FATTR_SIZE;
		in.size = (u64)attr->ia_size;
		if (valid & ATTR_FILE) {
			struct kosm_fs_file *f = attr->ia_file->private_data;

			if (f && f->fsd_epoch == READ_ONCE(fs->fsd_epoch)) {
				in.valid |= FATTR_FH;
				in.fh = f->fh;
			}
		} else {
			kf = kosm_fs_get_open_file(ki, true);
			if (kf && kf->fsd_epoch == READ_ONCE(fs->fsd_epoch)) {
				in.valid |= FATTR_FH;
				in.fh = kf->fh;
			}
		}

		ret = kosm_fs_do_setattr_rpc(fs, inode, &in);
		kosm_fs_file_put(kf);
		if (ret)
			return ret;

		truncate_setsize(inode, attr->ia_size);
		valid &= ~(ATTR_SIZE | ATTR_CTIME | ATTR_MTIME | ATTR_MTIME_SET);
	}

	if (valid & ATTR_MODE) {
		struct fuse_setattr_in in;

		memset(&in, 0, sizeof(in));
		in.valid = FATTR_MODE;
		in.mode = attr->ia_mode;
		ret = kosm_fs_do_setattr_rpc(fs, inode, &in);
		if (ret)
			return ret;
	}

	if (valid & (ATTR_ATIME | ATTR_MTIME)) {
		struct fuse_setattr_in in;

		memset(&in, 0, sizeof(in));
		if (valid & ATTR_ATIME) {
			in.valid |= FATTR_ATIME;
			if (!(valid & ATTR_ATIME_SET)) {
				in.valid |= FATTR_ATIME_NOW;
			} else {
				in.atime = (u64)attr->ia_atime.tv_sec;
				in.atimensec = (u32)attr->ia_atime.tv_nsec;
			}
		}
		if (valid & ATTR_MTIME) {
			in.valid |= FATTR_MTIME;
			if (!(valid & ATTR_MTIME_SET)) {
				in.valid |= FATTR_MTIME_NOW;
			} else {
				in.mtime = (u64)attr->ia_mtime.tv_sec;
				in.mtimensec = (u32)attr->ia_mtime.tv_nsec;
			}
		}
		ret = kosm_fs_do_setattr_rpc(fs, inode, &in);
		if (ret)
			return ret;
	}

	if (valid & (ATTR_UID | ATTR_GID)) {
		struct fuse_setattr_in in;

		memset(&in, 0, sizeof(in));
		if (valid & ATTR_UID) {
			in.valid |= FATTR_UID;
			in.uid = from_kuid(&init_user_ns, attr->ia_uid);
		}
		if (valid & ATTR_GID) {
			in.valid |= FATTR_GID;
			in.gid = from_kgid(&init_user_ns, attr->ia_gid);
		}
		ret = kosm_fs_do_setattr_rpc(fs, inode, &in);
		if (ret)
			return ret;
	}

	return 0;
}

static const struct inode_operations kosm_fs_dir_iops = {
	.lookup      = kosm_fs_lookup,
	.atomic_open = kosm_fs_atomic_open,
	.create      = kosm_fs_create,
	.mkdir       = kosm_fs_mkdir,
	.unlink      = kosm_fs_unlink,
	.rmdir       = kosm_fs_rmdir,
	.rename      = kosm_fs_rename,
	.symlink     = kosm_fs_symlink,
	.getattr     = kosm_fs_getattr,
	.setattr     = kosm_fs_setattr,
};

static const struct inode_operations kosm_fs_reg_iops = {
	.getattr = kosm_fs_getattr,
	.setattr = kosm_fs_setattr,
};

static const struct inode_operations kosm_fs_symlink_iops = {
	.get_link = kosm_fs_get_link,
	.getattr  = kosm_fs_getattr,
};

static const struct file_operations kosm_fs_dir_fops = {
	.llseek         = generic_file_llseek,
	.read           = generic_read_dir,
	.open           = kosm_fs_opendir,
	.release        = kosm_fs_release,
	.iterate_shared = kosm_fs_iterate_shared,
	.fsync          = kosm_fs_fsyncdir,
};

static const struct file_operations kosm_fs_reg_fops = {
	.llseek     = generic_file_llseek,
	.open       = kosm_fs_open,
	.release    = kosm_fs_release,
	.flush      = kosm_fs_flush,
	.read_iter  = kosm_fs_file_read_iter,
	.write_iter = kosm_fs_file_write_iter,
	.mmap       = generic_file_mmap,
	.fsync      = kosm_fs_fsync,
	.fallocate  = kosm_fs_fallocate,
	.splice_read = filemap_splice_read,
};

/* ------------------------------------------------------------------------
 * Superblock Operations & Mount / Unmount
 * ------------------------------------------------------------------------ */

static struct inode *kosm_fs_alloc_inode(struct super_block *sb)
{
	struct kosm_fs_inode *ki;

	ki = alloc_inode_sb(sb, kosm_fs_inode_cache, GFP_KERNEL);
	if (!ki)
		return NULL;

	ki->nodeid = 0;
	ki->generation = 0;
	ki->nlookup = 0;
	ki->fsd_epoch = 0;
	ki->inval_gen = 0;
	ki->attr_valid_until = 0;
	spin_lock_init(&ki->lock);
	INIT_LIST_HEAD(&ki->write_files);
	INIT_LIST_HEAD(&ki->read_files);
	return &ki->vfs_inode;
}

static void kosm_fs_free_inode(struct inode *inode)
{
	kmem_cache_free(kosm_fs_inode_cache, kosm_fs_inode(inode));
}

static void kosm_fs_evict_inode(struct inode *inode)
{
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_dev *fs = kosm_fs_sb(inode->i_sb);

	truncate_inode_pages_final(&inode->i_data);
	clear_inode(inode);

	if (fs && ki->nodeid != FUSE_ROOT_ID && ki->nlookup > 0 &&
	    READ_ONCE(ki->fsd_epoch) == READ_ONCE(fs->fsd_epoch) &&
	    !READ_ONCE(fs->removing)) {
		kosm_fs_send_forget(fs, ki->nodeid, ki->nlookup);
		ki->nlookup = 0;
	}
}

static int kosm_fs_statfs(struct dentry *dentry, struct kstatfs *buf)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(dentry->d_sb);
	struct fuse_statfs_out out;
	int ret;

	ret = kosm_fs_rpc_simple(fs, FUSE_STATFS, FUSE_ROOT_ID, NULL, 0,
				 NULL, 0, &out, sizeof(out), NULL, 0);
	if (ret)
		return ret;

	buf->f_type = KOSM_FS_CTRL_MAGIC;
	buf->f_bsize = out.st.bsize ? out.st.bsize : PAGE_SIZE;
	buf->f_frsize = out.st.frsize ? out.st.frsize : buf->f_bsize;
	buf->f_blocks = out.st.blocks;
	buf->f_bfree = out.st.bfree;
	buf->f_bavail = out.st.bavail;
	buf->f_files = out.st.files;
	buf->f_ffree = out.st.ffree;
	buf->f_namelen = out.st.namelen ? out.st.namelen : NAME_MAX;
	return 0;
}

static int kosm_fs_show_options(struct seq_file *m, struct dentry *root)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(root->d_sb);

	seq_printf(m, ",tag=%s,cache_ms=%u,fsd_epoch=%llu",
		   fs->tag, fs->cache_ms, READ_ONCE(fs->fsd_epoch));
	return 0;
}

static const struct super_operations kosm_fs_super_ops = {
	.alloc_inode  = kosm_fs_alloc_inode,
	.free_inode   = kosm_fs_free_inode,
	.evict_inode  = kosm_fs_evict_inode,
	.statfs       = kosm_fs_statfs,
	.show_options = kosm_fs_show_options,
};

static struct kosm_fs_dev *kosm_fs_find_dev_by_tag(const char *tag)
{
	struct kosm_fs_dev *fs, *single = NULL;
	unsigned int count = 0;

	mutex_lock(&kosm_fs_list_lock);
	list_for_each_entry(fs, &kosm_fs_devs, list) {
		if (READ_ONCE(fs->removing))
			continue;
		count++;
		single = fs;
		if (tag && tag[0] && strcmp(fs->tag, tag) == 0) {
			kref_get(&fs->kref);
			mutex_unlock(&kosm_fs_list_lock);
			return fs;
		}
	}
	if ((!tag || !tag[0] || strcmp(tag, "kosmfs") == 0) && count == 1 && single) {
		kref_get(&single->kref);
		mutex_unlock(&kosm_fs_list_lock);
		return single;
	}
	mutex_unlock(&kosm_fs_list_lock);
	return NULL;
}

static int kosm_fs_fill_super(struct super_block *sb, struct fs_context *fc)
{
	struct kosm_fs_dev *fs = fc->fs_private;
	struct fuse_getattr_in gin;
	struct fuse_attr_out gout;
	struct inode *root_inode;
	int ret;

	down_write(&fs->sb_sem);
	if (fs->sb || fs->mounting || READ_ONCE(fs->removing)) {
		up_write(&fs->sb_sem);
		return (fs->sb || fs->mounting) ? -EBUSY : -ENODEV;
	}
	fs->mounting = true;
	up_write(&fs->sb_sem);

	sb->s_fs_info = fs;
	sb->s_magic = KOSM_FS_CTRL_MAGIC;
	sb->s_blocksize = PAGE_SIZE;
	sb->s_blocksize_bits = PAGE_SHIFT;
	sb->s_maxbytes = MAX_LFS_FILESIZE;
	sb->s_time_gran = 1;
	sb->s_op = &kosm_fs_super_ops;
	set_default_d_op(sb, &kosm_fs_dentry_ops);

	if (!(fs->ctrl_flags & KOSM_FS_F_WRITABLE))
		sb->s_flags |= SB_RDONLY;

	ret = super_setup_bdi(sb);
	if (ret)
		goto err_mount;
	/* Set 512 KiB readahead window to saturate BAR 4 WB slots. */
	sb->s_bdi->ra_pages = KOSM_FS_SLOT_MAX_READ / PAGE_SIZE;

	WRITE_ONCE(fs->fsd_epoch, smp_load_acquire(&fs->ctrl->fsd_epoch));
	ret = kosm_fs_do_fuse_init(fs);
	if (ret) {
		dev_err(fs->dev, "FUSE_INIT failed: %d\n", ret);
		goto err_mount;
	}

	memset(&gin, 0, sizeof(gin));
	ret = kosm_fs_rpc_simple(fs, FUSE_GETATTR, FUSE_ROOT_ID,
				 &gin, sizeof(gin), NULL, 0,
				 &gout, sizeof(gout), NULL, 0);
	if (ret) {
		dev_err(fs->dev, "root FUSE_GETATTR failed: %d\n", ret);
		goto err_mount;
	}

	root_inode = kosm_fs_iget(sb, FUSE_ROOT_ID, 0, &gout.attr,
				  gout.attr_valid, gout.attr_valid_nsec, false);
	if (IS_ERR(root_inode)) {
		ret = PTR_ERR(root_inode);
		goto err_mount;
	}

	sb->s_root = d_make_root(root_inode);
	if (!sb->s_root) {
		ret = -ENOMEM;
		goto err_mount;
	}

	/* Transfer kref ownership from fs_context to superblock atomically. */
	down_write(&fs->sb_sem);
	if (READ_ONCE(fs->removing)) {
		fs->mounting = false;
		up_write(&fs->sb_sem);
		dput(sb->s_root);
		sb->s_root = NULL;
		ret = -ENODEV;
		goto err_clear_sfi;
	}
	fc->fs_private = NULL;
	fs->mounting = false;
	fs->sb = sb;
	up_write(&fs->sb_sem);

	pr_info("kosm_fs: mounted tag=\"%s\" cache_ms=%u writable=%u fsd_epoch=%llu max_read=%u max_write=%u\n",
		fs->tag, fs->cache_ms,
		!!(fs->ctrl_flags & KOSM_FS_F_WRITABLE),
		READ_ONCE(fs->fsd_epoch), fs->max_read, fs->max_write);
	return 0;

err_mount:
	down_write(&fs->sb_sem);
	fs->mounting = false;
	up_write(&fs->sb_sem);
err_clear_sfi:
	/* Leave kref on fc->fs_private for kosm_fs_free_fc(). */
	sb->s_fs_info = NULL;
	return ret;
}

static int kosm_fs_parse_param(struct fs_context *fc,
			       struct fs_parameter *param)
{
	if (strcmp(param->key, "source") == 0) {
		if (param->type != fs_value_is_string || !param->string)
			return -EINVAL;
		if (fc->source)
			return -EINVAL;
		fc->source = param->string;
		param->string = NULL;
		return 0;
	}
	return -ENOPARAM;
}

static int kosm_fs_get_tree(struct fs_context *fc)
{
	struct kosm_fs_dev *fs;

	fs = kosm_fs_find_dev_by_tag(fc->source);
	if (!fs) {
		pr_err("kosm_fs: no Kosm-Bus FS device matching tag \"%s\"\n",
		       fc->source ? fc->source : "");
		return -ENODEV;
	}
	fc->fs_private = fs;
	return get_tree_nodev(fc, kosm_fs_fill_super);
}

static void kosm_fs_free_fc(struct fs_context *fc)
{
	struct kosm_fs_dev *fs = fc->fs_private;

	if (fs) {
		fc->fs_private = NULL;
		kref_put(&fs->kref, kosm_fs_dev_free);
	}
}

static const struct fs_context_operations kosm_fs_fc_ops = {
	.parse_param = kosm_fs_parse_param,
	.get_tree    = kosm_fs_get_tree,
	.free        = kosm_fs_free_fc,
};

static int kosm_fs_init_fs_context(struct fs_context *fc)
{
	fc->ops = &kosm_fs_fc_ops;
	return 0;
}

static void kosm_fs_kill_sb(struct super_block *sb)
{
	struct kosm_fs_dev *fs = kosm_fs_sb(sb);

	if (fs) {
		down_write(&fs->sb_sem);
		if (fs->sb == sb)
			fs->sb = NULL;
		up_write(&fs->sb_sem);

		flush_workqueue(fs->io_wq);
		flush_workqueue(fs->ctrl_wq);
	}

	kill_anon_super(sb);

	if (fs) {
		if (!READ_ONCE(fs->removing))
			(void)kosm_fs_rpc_simple(fs, FUSE_DESTROY, 0,
						 NULL, 0, NULL, 0,
						 NULL, 0, NULL, 0);
		kref_put(&fs->kref, kosm_fs_dev_free);
	}
}

static struct file_system_type kosm_fs_type = {
	.owner           = THIS_MODULE,
	.name            = "kosmfs",
	.init_fs_context = kosm_fs_init_fs_context,
	.kill_sb         = kosm_fs_kill_sb,
};

/* ------------------------------------------------------------------------
 * Auxiliary Bus Probe & Remove ("kosm_bus.fs")
 * ------------------------------------------------------------------------ */

static int kosm_fs_validate_ring(const struct kosm_ring_hdr *hdr, u32 entry_size)
{
	if (smp_load_acquire(&hdr->magic) != KOSM_BUS_RING_MAGIC)
		return -EINVAL;
	if (READ_ONCE(hdr->version) != KOSM_BUS_RING_VERSION ||
	    READ_ONCE(hdr->service_id) != KOSM_BUS_SVC_FS ||
	    READ_ONCE(hdr->capacity) != KOSM_FS_RING_CAPACITY ||
	    READ_ONCE(hdr->entry_size) != entry_size ||
	    READ_ONCE(hdr->desc_offset) != KOSM_FS_RING_DESC_OFF)
		return -EINVAL;
	return 0;
}

static int kosm_fs_probe(struct auxiliary_device *auxdev,
			 const struct auxiliary_device_id *id)
{
	struct kosm_bus_aux_dev *kaux = to_kosm_bus_aux_dev(auxdev);
	struct kosm_bus_dev *bus = kaux->bus;
	struct device *dev = &auxdev->dev;
	struct kosm_fs_dev *fs;
	struct kosm_fs_ctrl_header *ctrl;
	u8 *bar4;
	u32 req_off, rep_off, notify_off, slots_off, notify_bufs_off;
	u32 rep_vec, notify_vec;
	u32 i;
	int ret;

	bar4 = kosm_bus_bar4_va(bus, KOSM_BUS_BAR4_FS_OFFSET,
				KOSM_BUS_BAR4_FS_SIZE);
	if (!bar4) {
		dev_err(dev, "BAR 4 FS slice (%#llx+%#llx) unavailable\n",
			KOSM_BUS_BAR4_FS_OFFSET, KOSM_BUS_BAR4_FS_SIZE);
		return -ENODEV;
	}

	ctrl = (struct kosm_fs_ctrl_header *)(bar4 + KOSM_FS_CTRL_OFF);
	if (smp_load_acquire(&ctrl->magic) != KOSM_FS_CTRL_MAGIC ||
	    READ_ONCE(ctrl->version) != KOSM_FS_CTRL_VERSION) {
		dev_err(dev, "invalid FS ctrl header (magic=%#x ver=%u)\n",
			READ_ONCE(ctrl->magic), READ_ONCE(ctrl->version));
		return -EINVAL;
	}

	req_off = READ_ONCE(ctrl->req_ring_off);
	rep_off = READ_ONCE(ctrl->rep_ring_off);
	notify_off = READ_ONCE(ctrl->notify_ring_off);
	slots_off = READ_ONCE(ctrl->slots_off);
	notify_bufs_off = READ_ONCE(ctrl->notify_bufs_off);

	if ((u64)req_off + KOSM_FS_RING_REGION_SIZE > KOSM_BUS_BAR4_FS_SIZE ||
	    (u64)rep_off + KOSM_FS_RING_REGION_SIZE > KOSM_BUS_BAR4_FS_SIZE ||
	    (u64)notify_off + KOSM_FS_RING_REGION_SIZE > KOSM_BUS_BAR4_FS_SIZE ||
	    (u64)slots_off + (u64)KOSM_FS_DEPTH * KOSM_FS_SLOT_BYTES > KOSM_BUS_BAR4_FS_SIZE ||
	    (u64)notify_bufs_off + (u64)KOSM_FS_NOTIFY_RING * KOSM_FS_NOTIFY_BYTES > KOSM_BUS_BAR4_FS_SIZE) {
		dev_err(dev, "FS BAR 4 sub-region offsets out of bounds\n");
		return -EINVAL;
	}

	fs = kzalloc(sizeof(*fs), GFP_KERNEL);
	if (!fs)
		return -ENOMEM;

	kref_init(&fs->kref);
	INIT_LIST_HEAD(&fs->list);
	fs->dev = dev;
	fs->bus = bus;
	fs->bar4_base = bar4;
	fs->ctrl = ctrl;
	fs->req_hdr = (struct kosm_ring_hdr *)(bar4 + req_off);
	fs->req_descs = (struct kosm_fs_req_desc *)(bar4 + req_off + KOSM_FS_RING_DESC_OFF);
	fs->rep_hdr = (struct kosm_ring_hdr *)(bar4 + rep_off);
	fs->rep_descs = (struct kosm_fs_rep_desc *)(bar4 + rep_off + KOSM_FS_RING_DESC_OFF);
	fs->notify_hdr = (struct kosm_ring_hdr *)(bar4 + notify_off);
	fs->notify_descs = (struct kosm_fs_notify_desc *)(bar4 + notify_off + KOSM_FS_RING_DESC_OFF);
	fs->slots_off = slots_off;
	fs->notify_bufs_off = notify_bufs_off;
	fs->ctrl_flags = READ_ONCE(ctrl->flags);
	fs->cache_ms = READ_ONCE(ctrl->cache_ms);
	fs->max_read = KOSM_FS_SLOT_MAX_READ;
	{
		u32 ctrl_mw = READ_ONCE(ctrl->max_write);

		fs->max_write = ctrl_mw ? min_t(u32, ctrl_mw, KOSM_FS_MAX_WRITE)
					: KOSM_FS_MAX_WRITE;
	}
	fs->fsd_epoch = smp_load_acquire(&ctrl->fsd_epoch);
	atomic64_set(&fs->inval_gen, 1);
	atomic64_set(&fs->next_token, 1);

	memcpy(fs->tag, ctrl->tag, KOSM_FS_TAG_LEN);
	fs->tag[KOSM_FS_TAG_LEN - 1] = '\0';
	if (!fs->tag[0])
		strscpy(fs->tag, "guesthouse", sizeof(fs->tag));

	ret = kosm_fs_validate_ring(fs->req_hdr, sizeof(struct kosm_fs_req_desc));
	if (!ret)
		ret = kosm_fs_validate_ring(fs->rep_hdr, sizeof(struct kosm_fs_rep_desc));
	if (!ret)
		ret = kosm_fs_validate_ring(fs->notify_hdr, sizeof(struct kosm_fs_notify_desc));
	if (ret) {
		dev_err(dev, "FS descriptor ring header validation failed: %d\n", ret);
		goto err_free;
	}

	spin_lock_init(&fs->slot_lock);
	spin_lock_init(&fs->req_lock);
	spin_lock_init(&fs->rep_lock);
	init_waitqueue_head(&fs->slot_wq);
	init_rwsem(&fs->sb_sem);
	mutex_init(&fs->reconnect_lock);
	fs->free_mask = ~0u;
	fs->rep_tail = READ_ONCE(fs->rep_hdr->tail);
	fs->notify_tail = READ_ONCE(fs->notify_hdr->tail);

	for (i = 0; i < KOSM_FS_DEPTH; i++) {
		fs->slots[i].fs = fs;
		fs->slots[i].idx = (u16)i;
		init_completion(&fs->slots[i].done);
		INIT_WORK(&fs->slots[i].ra_work, kosm_fs_ra_complete_work);
	}
	INIT_WORK(&fs->notify_work, kosm_fs_notify_work_fn);
	INIT_WORK(&fs->reconnect_work, kosm_fs_reconnect_work_fn);

	fs->io_wq = alloc_workqueue("kosm_fs_io", WQ_HIGHPRI | WQ_UNBOUND, 0);
	if (!fs->io_wq) {
		ret = -ENOMEM;
		goto err_free;
	}
	fs->ctrl_wq = alloc_workqueue("kosm_fs_ctrl", WQ_HIGHPRI | WQ_UNBOUND, 1);
	if (!fs->ctrl_wq) {
		ret = -ENOMEM;
		goto err_io_wq;
	}

	rep_vec = KOSM_BUS_MSIX_FS_REP;
	notify_vec = KOSM_BUS_MSIX_FS_NOTIFY;
	fs->rep_irq = kosm_bus_irq_vector(bus, rep_vec);
	fs->notify_irq = kosm_bus_irq_vector(bus, notify_vec);
	if (fs->rep_irq < 0 || fs->notify_irq < 0) {
		dev_err(dev, "failed to resolve MSI-X vectors %u/%u\n",
			rep_vec, notify_vec);
		ret = fs->rep_irq < 0 ? fs->rep_irq : fs->notify_irq;
		goto err_ctrl_wq;
	}

	ret = request_irq(fs->rep_irq, kosm_fs_rep_irq, 0, "kosm-fs-rep", fs);
	if (ret) {
		dev_err(dev, "request_irq(rep=%d) failed: %d\n", fs->rep_irq, ret);
		goto err_ctrl_wq;
	}
	fs->rep_irq_requested = true;

	ret = request_irq(fs->notify_irq, kosm_fs_notify_irq, 0,
			  "kosm-fs-notify", fs);
	if (ret) {
		dev_err(dev, "request_irq(notify=%d) failed: %d\n",
			fs->notify_irq, ret);
		goto err_rep_irq;
	}
	fs->notify_irq_requested = true;

	ret = kosm_bus_register_epoch_cb(bus, KOSM_BUS_SVC_FS,
					 kosm_fs_on_epoch, fs);
	if (ret) {
		dev_err(dev, "register epoch cb failed: %d\n", ret);
		goto err_notify_irq;
	}

	/* Arm MSI-X coalescing on REP and NOTIFY rings. */
	smp_store_release(&fs->rep_hdr->irq_state, KOSM_IRQ_ARMED);
	smp_store_release(&fs->notify_hdr->irq_state, KOSM_IRQ_ARMED);
	smp_mb();

	auxiliary_set_drvdata(auxdev, fs);
	mutex_lock(&kosm_fs_list_lock);
	list_add_tail(&fs->list, &kosm_fs_devs);
	mutex_unlock(&kosm_fs_list_lock);

	dev_info(dev,
		 "Kosm-Bus FS ready (tag=\"%s\", cache_ms=%u, writable=%u, rep_irq=%d, notify_irq=%d)\n",
		 fs->tag, fs->cache_ms,
		 !!(fs->ctrl_flags & KOSM_FS_F_WRITABLE),
		 fs->rep_irq, fs->notify_irq);
	return 0;

err_notify_irq:
	free_irq(fs->notify_irq, fs);
err_rep_irq:
	free_irq(fs->rep_irq, fs);
err_ctrl_wq:
err_io_wq:
err_free:
	kref_put(&fs->kref, kosm_fs_dev_free);
	return ret;
}

static void kosm_fs_remove(struct auxiliary_device *auxdev)
{
	struct kosm_fs_dev *fs = auxiliary_get_drvdata(auxdev);
	unsigned long flags;
	u32 i;

	if (!fs)
		return;

	mutex_lock(&kosm_fs_list_lock);
	list_del_init(&fs->list);
	mutex_unlock(&kosm_fs_list_lock);

	spin_lock_irqsave(&fs->slot_lock, flags);
	WRITE_ONCE(fs->removing, true);
	spin_unlock_irqrestore(&fs->slot_lock, flags);

	smp_store_release(&fs->rep_hdr->irq_state, KOSM_IRQ_FIRED);
	smp_store_release(&fs->notify_hdr->irq_state, KOSM_IRQ_FIRED);
	smp_mb();

	kosm_bus_unregister_epoch_cb(fs->bus, KOSM_BUS_SVC_FS);
	if (fs->notify_irq_requested) {
		free_irq(fs->notify_irq, fs);
		fs->notify_irq_requested = false;
	}
	if (fs->rep_irq_requested) {
		free_irq(fs->rep_irq, fs);
		fs->rep_irq_requested = false;
	}

	/* Unblock any in-flight sync waiters with -ENODEV. */
	wake_up_all(&fs->slot_wq);
	for (i = 0; i < KOSM_FS_DEPTH; i++) {
		struct kosm_fs_slot *slot = &fs->slots[i];

		if (READ_ONCE(slot->token) != 0) {
			slot->rep_error = -ENODEV;
			smp_wmb();
			if (slot->async_ra)
				queue_work(fs->io_wq, &slot->ra_work);
			else
				complete(&slot->done);
		}
	}

	cancel_work_sync(&fs->notify_work);
	cancel_work_sync(&fs->reconnect_work);
	flush_workqueue(fs->io_wq);
	flush_workqueue(fs->ctrl_wq);

	kref_put(&fs->kref, kosm_fs_dev_free);
}

static void kosm_fs_inode_init_once(void *obj)
{
	struct kosm_fs_inode *ki = obj;

	inode_init_once(&ki->vfs_inode);
}

static const struct auxiliary_device_id kosm_fs_id_table[] = {
	{ .name = "kosm_bus.fs" },
	{ }
};
MODULE_DEVICE_TABLE(auxiliary, kosm_fs_id_table);

static struct auxiliary_driver kosm_fs_driver = {
	.name     = "kosm_fs",
	.id_table = kosm_fs_id_table,
	.probe    = kosm_fs_probe,
	.remove   = kosm_fs_remove,
};

static int __init kosm_fs_init(void)
{
	int ret;

	kosm_fs_inode_cache = kmem_cache_create("kosm_fs_inode_cache",
						sizeof(struct kosm_fs_inode),
						0,
						SLAB_RECLAIM_ACCOUNT | SLAB_ACCOUNT,
						kosm_fs_inode_init_once);
	if (!kosm_fs_inode_cache)
		return -ENOMEM;

	kosm_fs_dentry_cache = kmem_cache_create("kosm_fs_dentry_cache",
						 sizeof(struct kosm_fs_dentry),
						 0,
						 SLAB_RECLAIM_ACCOUNT | SLAB_ACCOUNT,
						 NULL);
	if (!kosm_fs_dentry_cache) {
		ret = -ENOMEM;
		goto err_inode_cache;
	}

	ret = register_filesystem(&kosm_fs_type);
	if (ret)
		goto err_dentry_cache;

	ret = auxiliary_driver_register(&kosm_fs_driver);
	if (ret)
		goto err_fs;

	return 0;

err_fs:
	unregister_filesystem(&kosm_fs_type);
err_dentry_cache:
	kmem_cache_destroy(kosm_fs_dentry_cache);
	kosm_fs_dentry_cache = NULL;
err_inode_cache:
	kmem_cache_destroy(kosm_fs_inode_cache);
	kosm_fs_inode_cache = NULL;
	return ret;
}

static void __exit kosm_fs_exit(void)
{
	auxiliary_driver_unregister(&kosm_fs_driver);
	unregister_filesystem(&kosm_fs_type);
	rcu_barrier();
	kmem_cache_destroy(kosm_fs_dentry_cache);
	kmem_cache_destroy(kosm_fs_inode_cache);
}

module_init(kosm_fs_init);
module_exit(kosm_fs_exit);

MODULE_ALIAS("auxiliary:kosm_bus.fs");
MODULE_ALIAS_FS("kosmfs");
MODULE_DESCRIPTION("Kosm-Bus v1.0 zero-VMM-copy BAR 4 FUSE filesystem driver");
MODULE_LICENSE("GPL");
