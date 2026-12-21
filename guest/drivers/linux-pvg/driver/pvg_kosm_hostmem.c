// SPDX-License-Identifier: GPL-2.0
/*
 * Kosmodrom: host-memory PCI BAR 2 window (KOSM_FEATURE_HOSTMEM_BAR).
 *
 * Regions of 2 MiB and above are backed by 2 MiB slabs carved from PCI BAR 2
 * (QEMU RAMBlock mapped Normal WB Cacheable via MEMREMAP_WB), avoiding Linux
 * guest RAM pressure and CMA reservations. Fresh slabs stay untouched so host
 * RAM is not faulted until written; reused slabs are zeroed outside the lock
 * before returning to userspace. After all guest VMAs close and the host
 * retires the region, BAR 4 page 1 discard registers (DISCARD_OFF/DISCARD_LEN)
 * release host physical pages before the chunks return to the free bitmap.
 */

#include <linux/bitmap.h>
#include <linux/bitops.h>
#include <linux/err.h>
#include <linux/io.h>
#include <linux/ioport.h>
#include <linux/kernel.h>
#include <linux/limits.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/sched.h>
#include <linux/sizes.h>
#include <linux/string.h>

#include "pvg_kosm.h"

static bool kosm_hostmem = true;
module_param(kosm_hostmem, bool, 0644);
MODULE_PARM_DESC(kosm_hostmem,
		 "Back >=2 MiB Kosmodrom regions from PCI BAR 2 host memory (default on)");

bool pvg_kosm_hostmem_enabled(struct pvg_kosm *kosm)
{
	return READ_ONCE(kosm->hostmem_on) && READ_ONCE(kosm_hostmem);
}

void pvg_kosm_hostmem_refresh(struct pvg_kosm *kosm, u32 features)
{
	WRITE_ONCE(kosm->hostmem_on,
		   kosm->hostmem_size && (features & KOSM_FEATURE_HOSTMEM_BAR));
}

void pvg_kosm_hostmem_init(struct pvg_kosm *kosm)
{
	struct pci_dev *pdev = kosm->pvg->pdev;
	struct device *dev = &pdev->dev;
	resource_size_t bar_len;
	phys_addr_t bar_phys;
	u64 reg_size, chunks64;
	u32 chunks, features;

	spin_lock_init(&kosm->hostmem_lock);
	mutex_init(&kosm->discard_lock);

	bar_len = pci_resource_len(pdev, KOSM_HOSTMEM_BAR);
	bar_phys = pci_resource_start(pdev, KOSM_HOSTMEM_BAR);
	if (bar_len < KOSM_HOSTMEM_CHUNK || !bar_phys ||
	    !(pci_resource_flags(pdev, KOSM_HOSTMEM_BAR) & IORESOURCE_MEM))
		return;

	reg_size = readq(kosm->bar + KOSM_REG_HOSTMEM_SIZE);
	if (reg_size < KOSM_HOSTMEM_CHUNK || reg_size > (u64)bar_len ||
	    (reg_size & (KOSM_HOSTMEM_CHUNK - 1))) {
		dev_warn(dev,
			 "kosm: BAR %d len %pa mismatches HOSTMEM_SIZE %#llx: hostmem off\n",
			 KOSM_HOSTMEM_BAR, &bar_len, reg_size);
		return;
	}
	chunks64 = reg_size >> KOSM_HOSTMEM_SHIFT;
	if (!chunks64 || chunks64 > U32_MAX)
		return;
	chunks = (u32)chunks64;

	if (!devm_request_mem_region(dev, bar_phys, reg_size, "pvg-kosm-hostmem")) {
		dev_warn(dev, "kosm: failed to request BAR %d hostmem region\n",
			 KOSM_HOSTMEM_BAR);
		return;
	}
	kosm->hostmem_va = devm_memremap(dev, bar_phys, reg_size, MEMREMAP_WB);
	if (IS_ERR(kosm->hostmem_va)) {
		dev_warn(dev, "kosm: devm_memremap(MEMREMAP_WB) BAR %d failed: %ld\n",
			 KOSM_HOSTMEM_BAR, PTR_ERR(kosm->hostmem_va));
		kosm->hostmem_va = NULL;
		devm_release_mem_region(dev, bar_phys, reg_size);
		return;
	}
	kosm->hostmem_used = devm_bitmap_zalloc(dev, chunks, GFP_KERNEL);
	kosm->hostmem_dirty = devm_bitmap_zalloc(dev, chunks, GFP_KERNEL);
	if (!kosm->hostmem_used || !kosm->hostmem_dirty) {
		if (kosm->hostmem_used)
			devm_kfree(dev, kosm->hostmem_used);
		if (kosm->hostmem_dirty)
			devm_kfree(dev, kosm->hostmem_dirty);
		kosm->hostmem_used = NULL;
		kosm->hostmem_dirty = NULL;
		devm_memunmap(dev, kosm->hostmem_va);
		kosm->hostmem_va = NULL;
		devm_release_mem_region(dev, bar_phys, reg_size);
		return;
	}

	kosm->hostmem_phys = bar_phys;
	kosm->hostmem_size = reg_size;
	kosm->hostmem_total_chunks = chunks;
	features = READ_ONCE(kosm->dev->caps.features);
	pvg_kosm_hostmem_refresh(kosm, features);
	dev_info(dev, "kosm: BAR %d hostmem %llu MiB (%u x 2 MiB chunks), %s\n",
		 KOSM_HOSTMEM_BAR, reg_size >> 20, chunks,
		 READ_ONCE(kosm->hostmem_on) ? "active" : "standby (helper lacks feature)");
}

int pvg_kosm_hostmem_alloc(struct pvg_kosm *kosm, u64 size,
			   u32 *chunk_out, u32 *chunks_out)
{
	u32 chunks = (u32)((size + KOSM_HOSTMEM_CHUNK - 1) >> KOSM_HOSTMEM_SHIFT);
	unsigned long flags, start;
	u32 i;

	if (!chunks || !kosm->hostmem_used || chunks > kosm->hostmem_total_chunks)
		return -ENOSPC;

	spin_lock_irqsave(&kosm->hostmem_lock, flags);
	start = bitmap_find_next_zero_area(kosm->hostmem_used,
					   kosm->hostmem_total_chunks,
					   0, chunks, 0);
	if (start >= kosm->hostmem_total_chunks) {
		spin_unlock_irqrestore(&kosm->hostmem_lock, flags);
		return -ENOSPC;
	}
	bitmap_set(kosm->hostmem_used, start, chunks);
	spin_unlock_irqrestore(&kosm->hostmem_lock, flags);

	/*
	 * Zero only chunks previously written by another region. Fresh chunks
	 * remain untouched so no host RAM is faulted until the guest writes.
	 * Setting the bits in hostmem_used grants exclusive ownership of
	 * [start, start + chunks); test_and_set_bit is atomic against other
	 * allocations touching disjoint bits in the same word.
	 */
	for (i = 0; i < chunks; i++) {
		if (test_and_set_bit(start + i, kosm->hostmem_dirty)) {
			memset((u8 *)kosm->hostmem_va +
			       ((u64)(start + i) << KOSM_HOSTMEM_SHIFT),
			       0, KOSM_HOSTMEM_CHUNK);
			cond_resched();
		}
	}

	kosm_count(kosm, &kosm->counts.hostmem_chunks, chunks);
	kosm_count(kosm, &kosm->counts.hostmem_bytes,
		   (u64)chunks << KOSM_HOSTMEM_SHIFT);
	*chunk_out = (u32)start;
	*chunks_out = chunks;
	return 0;
}

static void kosm_hostmem_discard(struct pvg_kosm *kosm, u32 chunk, u32 chunks)
{
	u64 off = (u64)chunk << KOSM_HOSTMEM_SHIFT;
	u64 rem = (u64)chunks << KOSM_HOSTMEM_SHIFT;

	if (!kosm->bar || READ_ONCE(kosm->leaving))
		return;
	while (rem) {
		u64 step = min_t(u64, rem, KOSM_HOSTMEM_DISCARD_MAX);

		mutex_lock(&kosm->discard_lock);
		writeq(off, kosm->bar + KOSM_REG_DISCARD_OFF);
		writeq(step, kosm->bar + KOSM_REG_DISCARD_LEN);
		mutex_unlock(&kosm->discard_lock);
		off += step;
		rem -= step;
	}
}

void pvg_kosm_hostmem_free(struct pvg_kosm *kosm, u32 chunk, u32 chunks,
			   bool discard)
{
	unsigned long flags;

	if (!chunks || !kosm->hostmem_used)
		return;
	if (discard)
		kosm_hostmem_discard(kosm, chunk, chunks);
	/* Keep hostmem_dirty bits set so the next reuse zeroes for isolation. */
	spin_lock_irqsave(&kosm->hostmem_lock, flags);
	bitmap_clear(kosm->hostmem_used, chunk, chunks);
	spin_unlock_irqrestore(&kosm->hostmem_lock, flags);
	kosm_count(kosm, &kosm->counts.hostmem_chunks, -(s64)chunks);
	kosm_count(kosm, &kosm->counts.hostmem_bytes,
		   -(s64)((u64)chunks << KOSM_HOSTMEM_SHIFT));
}

int pvg_kosm_hostmem_mmap(struct pvg_kosm *kosm,
			  const struct pvg_kosm_region *region,
			  struct vm_area_struct *vma,
			  unsigned long bytes)
{
	phys_addr_t phys = kosm->hostmem_phys +
			   ((u64)region->hostmem_chunk << KOSM_HOSTMEM_SHIFT);

	/* Map Normal WB Cacheable (vma->vm_page_prot); never ioremap/WC. */
	return remap_pfn_range(vma, vma->vm_start, PHYS_PFN(phys),
			       bytes, vma->vm_page_prot);
}
