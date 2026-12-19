/* SPDX-License-Identifier: GPL-2.0 */
#pragma once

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
	struct file *file = iocb->ki_filp;
	struct inode *inode = file_inode(file);
	struct kosm_fs_inode *ki = kosm_fs_inode(inode);
	struct kosm_fs_file *kf = file->private_data;

	if (!kf)
		return -EBADF;
	if ((kf->open_flags & FOPEN_DIRECT_IO) || (iocb->ki_flags & IOCB_DIRECT))
		return kosm_fs_direct_read_iter(iocb, to);

	if (READ_ONCE(ki->attr_valid_until) == 0 ||
	    !time_before(jiffies, READ_ONCE(ki->attr_valid_until))) {
		struct fuse_getattr_in gin = {
			.getattr_flags = FUSE_GETATTR_FH,
			.fh = kf->fh,
		};
		struct fuse_attr_out gout;

		if (kosm_fs_rpc_simple(kf->fs, FUSE_GETATTR, kf->nodeid,
				       &gin, sizeof(gin), NULL, 0,
				       &gout, sizeof(gout), NULL, 0) == 0)
			kosm_fs_apply_attr(kf->fs, inode, &gout.attr,
					   gout.attr_valid,
					   gout.attr_valid_nsec, true);
	}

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
