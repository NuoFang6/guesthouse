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

#include "kosm_fs_rpc.h"
#include "kosm_fs_cache.h"
#include "kosm_fs_file.h"
#include "kosm_fs_aops.h"
#include "kosm_fs_inode.h"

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
