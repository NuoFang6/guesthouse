/* SPDX-License-Identifier: GPL-2.0 */
#pragma once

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
