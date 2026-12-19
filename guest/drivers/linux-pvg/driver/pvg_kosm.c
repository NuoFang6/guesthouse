// SPDX-License-Identifier: GPL-2.0
/*
 * Kosmodrom, the way to the Mac's GPU: a process's KosmicKrisp writes its
 * records into memory the Mac's helper reads in place (Mesa's
 * src/kosmickrisp/bridge/remote/PROTOCOL.md; the bytes are kosm_protocol.h
 * beside this file, a copy of Mesa's, protocol version 1.9). The guest
 * kernel's part is pvg_kosm*.c; this file is the device:
 *
 *  - at probe, BAR 4 of the PCI function (QEMU's pvg-fwd): the device page
 *    and the kernel block are allocated, their addresses written to the
 *    BAR's registers and SETUP sent; the helper fills the device page and
 *    writes magic last, which is waited for a bounded time once a boot (W0).
 *    Without an answer there is no Kosmodrom and the probe fails;
 *  - the kernel ring, which announces contexts and regions to the helper;
 *  - MSI vector 2: the helper raises it after completing commits when
 *    ctx_wait says that someone sleeps; QEMU raises it when the helper has
 *    gone and writes helper_state GONE into the device page first, and so
 *    does a helper that has taken the place of one that died;
 *  - another helper in the place of one that has gone (kosm_restart): the
 *    pages are set up anew, the contexts of before stay HELPER_GONE, and
 *    the display and the surfaces are told to the new one;
 *  - the reaper, the time limit of exported fences, sysfs' kosm and
 *    debugfs' lines.
 *
 * pvg_kosm_display.c has the display over the kernel ring: its flips, its
 * cursor and its mode list.
 *
 * pvg_kosm_file.c has the ioctls that open a context and make regions of
 * contiguous guest memory (CMA through the DMA interface), and mmap of the
 * context block, the regions, the device page and the doorbell page;
 * pvg_kosm_wait.c has waits, fences and gates.
 *
 * What the kernel reads of what the helper writes (PROTOCOL.md section 9,
 * since 1.1): kring_tail (checked against its own head and tail), in
 * kosm_kernel_ctx completed[], values_seq, consumed, state and the two
 * answers free_done and closed (compared, never an index or a size), and
 * the device page's magic, version, helper_state and helper_epoch, at probe
 * its caps' features for the display's bits, and for the display shown_seq
 * and show_refused of the kernel block (compared only) and its mode list
 * (each mode checked). Event
 * slots and compl_head are read from the process's own block, for that
 * process's waits only.
 */

#include <linux/delay.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/jiffies.h>
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/sysfs.h>
#include <linux/version.h>

#include "pvg_kosm.h"

/* ------------------------------------------------------------------------ */
/* The helper and the kernel ring. */

/* The helper's two answers (since 1.1): frees let go in order, and the close. */
static u64 kosm_kctx_free_done(struct pvg_kosm_ctx *ctx)
{
	return READ_ONCE(ctx->kctx->free_done);
}

static bool kosm_kctx_closed(struct pvg_kosm_ctx *ctx)
{
	return READ_ONCE(ctx->kctx->closed) == ctx->open_serial;
}

/* The helper has gone. Whoever finds it first asks for another to be looked for. */
static void kosm_set_gone(struct pvg_kosm *kosm)
{
	if (!xchg(&kosm->gone, true))
		schedule_work(&kosm->restart_work);
}

bool kosm_helper_gone(struct pvg_kosm *kosm)
{
	if (smp_load_acquire(&kosm->gone))
		return true;
	if (READ_ONCE(kosm->dev->helper_state) == KOSM_HELPER_GONE ||
	    READ_ONCE(kosm->dev->helper_epoch) != READ_ONCE(kosm->helper_epoch)) {
		kosm_set_gone(kosm);
		return true;
	}
	return false;
}

/* The doorbell, for the kernel ring: only when the helper says it sleeps. */
void kosm_ring_doorbell(struct pvg_kosm *kosm)
{
	smp_mb();
	if (READ_ONCE(kosm->dev->helper_sleeping)) {
		writel(1, kosm->bar);
		kosm_count(kosm, &kosm->counts.doorbells, 1);
	}
}

/* Deferred doorbell kick from hardirq/fence-signal context (gates). */
static void kosm_doorbell_work(struct work_struct *work)
{
	struct pvg_kosm *kosm = container_of(work, struct pvg_kosm, doorbell_work);

	if (!kosm_helper_gone(kosm))
		kosm_ring_doorbell(kosm);
}

/*
 * One record into the kernel ring, under kring_lock; *end is the ring
 * position after it. A record never wraps: a PAD of length 0 fills the rest.
 * Waits for room a bounded time. With setup the helper is one that is being
 * set up (kosm_restart): the ring is its, whatever gone still says.
 */
static int kosm_kring_put_at(struct pvg_kosm *kosm, const void *record, u32 bytes, u64 *end,
			     bool setup)
{
	struct kosm_kernel_block *kb = kosm->kb;
	unsigned long until = jiffies + msecs_to_jiffies(KOSM_ROOM_WAIT_MS);
	bool waited = false;
	u64 head, tail, need;
	u32 at;

	lockdep_assert_held(&kosm->kring_lock);
	head = kosm->kring_head;
	at = head & (KOSM_KRING_SIZE - 1);
	need = bytes + (at + bytes > KOSM_KRING_SIZE ? KOSM_KRING_SIZE - at : 0);
	for (;;) {
		if (!setup && kosm_helper_gone(kosm))
			return -ENODEV;
		tail = smp_load_acquire(&kb->kring_tail);
		if (tail < kosm->kring_tail || tail > head) {
			dev_warn_ratelimited(&kosm->pvg->pdev->dev,
					     "kosm: the helper's kring_tail %llu is outside %llu..%llu\n",
					     tail, kosm->kring_tail, head);
			if (setup)
				return -EIO;
			kosm_set_gone(kosm);
			continue;
		}
		kosm->kring_tail = tail;
		if (head - tail + need <= KOSM_KRING_SIZE)
			break;
		if (!waited) {
			kosm_count(kosm, &kosm->counts.kring_room_waits, 1);
			waited = true;
		}
		kosm_ring_doorbell(kosm);
		if (time_after(jiffies, until))
			return -EBUSY;
		usleep_range(50, 200);
	}
	if (at + bytes > KOSM_KRING_SIZE) {
		*(u32 *)(kosm->kring + at) = KOSM_HDR(KOSM_OP_PAD, 0, 0);
		head += KOSM_KRING_SIZE - at;
		at = 0;
	}
	memcpy(kosm->kring + at, record, bytes);
	head += bytes;
	kosm->kring_head = head;
	smp_store_release(&kb->kring_head, head);
	if (end)
		*end = head;
	kosm_count(kosm, &kosm->counts.kring_records, 1);
	return 0;
}

/*
 * One record into the kernel ring. epoch is the helper's that the record is
 * for, a context's: a record of a context whose helper has gone is not for
 * the one that took its place, and -ENODEV says so. 0 is a record of the
 * device's own, for whichever helper is there.
 */
int kosm_kring_put_for(struct pvg_kosm *kosm, u32 epoch, const void *record, u32 bytes,
		       u64 *end)
{
	int ret;

	if (WARN_ON(!bytes || bytes % 4 || bytes > KOSM_KRING_SIZE / 2))
		return -EINVAL;
	mutex_lock(&kosm->kring_lock);
	if (epoch && epoch != kosm->helper_epoch)
		ret = -ENODEV;
	else
		ret = kosm_kring_put_at(kosm, record, bytes, end, false);
	mutex_unlock(&kosm->kring_lock);
	if (!ret)
		kosm_ring_doorbell(kosm);
	return ret;
}

/* A record for a helper that is being set up: kosm_restart holds kring_lock. */
int kosm_kring_put_locked(struct pvg_kosm *kosm, const void *record, u32 bytes)
{
	int ret = kosm_kring_put_at(kosm, record, bytes, NULL, true);

	if (!ret)
		kosm_ring_doorbell(kosm);
	return ret;
}

/* ------------------------------------------------------------------------ */
/* Vector 2. */

static void kosm_mark_gone(struct pvg_kosm *kosm)
{
	unsigned long flags;
	unsigned int i;

	kosm_set_gone(kosm);
	spin_lock_irqsave(&kosm->ctx_lock, flags);
	for (i = 0; i < KOSM_MAX_CONTEXTS; i++) {
		struct pvg_kosm_ctx *ctx = kosm->ctx[i];

		if (!ctx)
			continue;
		WRITE_ONCE(ctx->hdr->state, KOSM_STATE_HELPER_GONE);
		kosm_ctx_wake(ctx, -ENODEV, true);
	}
	spin_unlock_irqrestore(&kosm->ctx_lock, flags);
	mod_delayed_work(PVG_SYSTEM_WQ, &kosm->reap_work, 0);
	if (kosm->surfaces && !list_empty(&kosm->surfaces_dying))
		mod_delayed_work(PVG_SYSTEM_WQ, &kosm->surfaces_work, 0);
}

/* Whether any region or closed context in the reap list has an answer now. */
static bool kosm_reap_ready(struct pvg_kosm *kosm)
{
	u32 epoch = READ_ONCE(kosm->helper_epoch);
	struct kosm_reap *entry;
	bool ready = false;

	if (list_empty(&kosm->reap))
		return false;
	spin_lock(&kosm->reap_lock);
	list_for_each_entry(entry, &kosm->reap, link) {
		if (entry->kind == KOSM_REAP_CONTEXT) {
			struct pvg_kosm_ctx *ctx =
				container_of(entry, struct pvg_kosm_ctx, reap);

			if (ctx->epoch != epoch || kosm_kctx_closed(ctx)) {
				ready = true;
				break;
			}
		} else {
			struct pvg_kosm_region *region =
				container_of(entry, struct pvg_kosm_region, reap);

			if (region->ctx->epoch != epoch ||
			    (region->free_seq != U32_MAX &&
			     kosm_kctx_free_done(region->ctx) >= region->free_seq) ||
			    kosm_kctx_closed(region->ctx)) {
				ready = true;
				break;
			}
		}
	}
	spin_unlock(&kosm->reap_lock);
	return ready;
}

/*
 * Vector 2. It carries no data: contexts with waiters or fences are checked
 * for progress and woken only when a host counter moved. QEMU raises it too
 * when the helper has gone, with helper_state GONE in the device page.
 */
static irqreturn_t pvg_kosm_irq(int irq, void *data)
{
	struct pvg_kosm *kosm = data;
	unsigned int i, woken = 0;

	if (kosm_helper_gone(kosm)) {
		kosm_count(kosm, &kosm->counts.irqs, 1);
		kosm_mark_gone(kosm);
		/* It may be the word of a helper that has taken its place. */
		schedule_work(&kosm->restart_work);
		return IRQ_HANDLED;
	}
	if (READ_ONCE(kosm->irq_armed)) {
		WRITE_ONCE(kosm->kb->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
	}
	pvg_kosm_display_irq(kosm);
	pvg_kosm_surfaces_irq(kosm);
	if (kosm_reap_ready(kosm))
		mod_delayed_work(PVG_SYSTEM_WQ, &kosm->reap_work, 0);
	spin_lock(&kosm->ctx_lock);
	for (i = 0; i < KOSM_MAX_CONTEXTS; i++) {
		struct pvg_kosm_ctx *ctx = kosm->ctx[i];

		if (!ctx || !(READ_ONCE(kosm->kb->ctx_wait[i]) & ~KOSM_WAIT_CLOSE))
			continue;
		if (kosm_ctx_wake(ctx, 0, false))
			woken++;
	}
	spin_unlock(&kosm->ctx_lock);
	atomic64_inc(&kosm->counts.irqs);
	if (woken)
		atomic64_add(woken, &kosm->counts.woken);
	return IRQ_HANDLED;
}

/* ------------------------------------------------------------------------ */
/* The reaper, and the time limit of exported fences. */

/* Retry K_CTX_CLOSE records whose initial ring write returned -EBUSY. */
static void kosm_retry_closes(struct pvg_kosm *kosm)
{
	LIST_HEAD(batch);
	LIST_HEAD(retry);
	struct pvg_kosm_ctx *ctx, *next;
	unsigned long flags;

	spin_lock_irqsave(&kosm->reap_lock, flags);
	list_splice_init(&kosm->pending_close, &batch);
	spin_unlock_irqrestore(&kosm->reap_lock, flags);

	list_for_each_entry_safe(ctx, next, &batch, close_link) {
		struct kosm_k_ctx_close record = {
			.hdr = KOSM_HDR(KOSM_OP_K_CTX_CLOSE, KOSM_WORDS(record), ctx->index),
			.open_serial = ctx->open_serial,
		};

		list_del_init(&ctx->close_link);
		if (kosm_ctx_gone(ctx)) {
			kosm_reap_add(kosm, &ctx->reap);
			continue;
		}
		WRITE_ONCE(kosm->kb->ctx_wait[ctx->index], KOSM_WAIT_CLOSE);
		if (!kosm_kring_put_for(kosm, ctx->epoch, &record, sizeof(record), NULL) ||
		    kosm_ctx_gone(ctx))
			kosm_reap_add(kosm, &ctx->reap);
		else
			list_add_tail(&ctx->close_link, &retry);
	}

	if (!list_empty(&retry)) {
		spin_lock_irqsave(&kosm->reap_lock, flags);
		list_splice_tail(&retry, &kosm->pending_close);
		spin_unlock_irqrestore(&kosm->reap_lock, flags);
	}
}

/*
 * The reaper: drops the helper's hold on regions and contexts it has let go
 * (its answers in kosm_kernel_ctx), or on everything once it has gone.
 */
static void kosm_reap(struct work_struct *work)
{
	struct pvg_kosm *kosm = container_of(to_delayed_work(work), struct pvg_kosm, reap_work);
	bool gone;
	LIST_HEAD(done);
	struct list_head *pos, *next;
	unsigned long flags;
	bool left;

	kosm_retry_closes(kosm);
	gone = kosm_helper_gone(kosm);

	spin_lock_irqsave(&kosm->reap_lock, flags);
	list_for_each_safe(pos, next, &kosm->reap) {
		struct kosm_reap *entry = list_entry(pos, struct kosm_reap, link);
		bool let_go = gone;

		/* What the helper of a context of before held went with it. */
		if (!let_go && entry->kind == KOSM_REAP_CONTEXT) {
			struct pvg_kosm_ctx *ctx = container_of(entry, struct pvg_kosm_ctx, reap);

			let_go = kosm_ctx_gone(ctx) || kosm_kctx_closed(ctx);
		} else if (!let_go) {
			struct pvg_kosm_region *region =
				container_of(entry, struct pvg_kosm_region, reap);

			/* A closed context's frees are all done: the helper answers
			 * closed only after it let every region go. */
			let_go = kosm_ctx_gone(region->ctx) ||
				 (region->free_seq != U32_MAX &&
				  kosm_kctx_free_done(region->ctx) >= region->free_seq) ||
				 kosm_kctx_closed(region->ctx);
		}
		if (let_go) {
			if (entry->kind == KOSM_REAP_REGION) {
				struct pvg_kosm_region *region =
					container_of(entry, struct pvg_kosm_region, reap);

				kosm_count(kosm, &kosm->counts.reaping_regions, -1);
				kosm_count(kosm, &kosm->counts.reaping_bytes, -(s64)region->size);
			}
			list_move_tail(pos, &done);
		}
	}
	left = !list_empty(&kosm->reap) || !list_empty(&kosm->pending_close);
	spin_unlock_irqrestore(&kosm->reap_lock, flags);

	list_for_each_safe(pos, next, &done) {
		struct kosm_reap *entry = list_entry(pos, struct kosm_reap, link);

		list_del_init(pos);
		if (entry->kind == KOSM_REAP_CONTEXT) {
			kref_put(&container_of(entry, struct pvg_kosm_ctx, reap)->ref, kosm_ctx_free);
		} else {
			struct pvg_kosm_region *region =
				container_of(entry, struct pvg_kosm_region, reap);
			struct pvg_kosm_ctx *ctx = region->ctx;
			unsigned long flags;

			spin_lock_irqsave(&ctx->wait_lock, flags);
			ctx->reaping--;
			if (!ctx->closed)
				kosm_ctx_wait_bits(ctx);
			spin_unlock_irqrestore(&ctx->wait_lock, flags);
			kref_put(&region->ref, kosm_region_free);
		}
	}
	if (left)
		schedule_delayed_work(&kosm->reap_work, msecs_to_jiffies(KOSM_REAP_MS));
}

void kosm_reap_add(struct pvg_kosm *kosm, struct kosm_reap *entry)
{
	unsigned long flags;

	spin_lock_irqsave(&kosm->reap_lock, flags);
	if (entry->kind == KOSM_REAP_REGION) {
		struct pvg_kosm_region *region =
			container_of(entry, struct pvg_kosm_region, reap);

		kosm_count(kosm, &kosm->counts.reaping_regions, 1);
		kosm_count(kosm, &kosm->counts.reaping_bytes, region->size);
	}
	list_add_tail(&entry->link, &kosm->reap);
	spin_unlock_irqrestore(&kosm->reap_lock, flags);
	schedule_delayed_work(&kosm->reap_work, msecs_to_jiffies(KOSM_REAP_MS));
}

void kosm_close_retry_add(struct pvg_kosm *kosm, struct pvg_kosm_ctx *ctx)
{
	unsigned long flags;

	spin_lock_irqsave(&kosm->reap_lock, flags);
	list_add_tail(&ctx->close_link, &kosm->pending_close);
	spin_unlock_irqrestore(&kosm->reap_lock, flags);
	schedule_delayed_work(&kosm->reap_work, msecs_to_jiffies(KOSM_REAP_MS));
}

/* Exported fences have a time limit (default 180 s so cold Metal shader
 * compiles after a macOS update or on a new map do not falsely trip DEVICE_LOST). */
static unsigned int kosm_fence_limit_ms = 180000;
module_param_named(fence_limit_ms, kosm_fence_limit_ms, uint, 0644);
MODULE_PARM_DESC(fence_limit_ms, "Exported fence timeout in ms (default 180000)");

static void kosm_fence_limit(struct work_struct *work)
{
	struct pvg_kosm *kosm = container_of(to_delayed_work(work), struct pvg_kosm, fence_work);
	unsigned int limit_ms = max(READ_ONCE(kosm_fence_limit_ms), 1000u);
	unsigned long flags, limit = msecs_to_jiffies(limit_ms);
	bool any = false;
	unsigned int i;

	spin_lock_irqsave(&kosm->ctx_lock, flags);
	for (i = 0; i < KOSM_MAX_CONTEXTS; i++) {
		struct pvg_kosm_ctx *ctx = kosm->ctx[i];
		struct pvg_kosm_fence *first;
		bool late;

		if (!ctx)
			continue;
		spin_lock(&ctx->wait_lock);
		first = list_first_entry_or_null(&ctx->fences, struct pvg_kosm_fence, link);
		late = first && time_after(jiffies, first->made + limit);
		any |= first != NULL;
		if (late) {
			WRITE_ONCE(ctx->hdr->error, KOSM_ERR_TIMEOUT);
			WRITE_ONCE(ctx->hdr->state, KOSM_STATE_LOST);
			atomic64_add(ctx->fence_count, &kosm->counts.fences_late);
			kosm_ctx_signal_locked(ctx, -ETIMEDOUT);
		}
		spin_unlock(&ctx->wait_lock);
		if (late)
			wake_up_all(&ctx->wq);
	}
	spin_unlock_irqrestore(&kosm->ctx_lock, flags);
	if (any)
		schedule_delayed_work(&kosm->fence_work, msecs_to_jiffies(1000));
}

/* ------------------------------------------------------------------------ */
/* Another helper in the place of one that has gone. */

/* Not more often than this in KOSM_RESTART_WINDOW_MS: a helper that keeps dying. */
#define KOSM_RESTARTS_MOST	5
#define KOSM_RESTART_WINDOW_MS	60000

static void kosm_blocks_init(struct pvg_kosm *kosm)
{
	WRITE_ONCE(kosm->irq_armed, false);
	memset(kosm->dev, 0, KOSM_HOST_PAGE);
	memset(kosm->kb, 0, KOSM_KBLOCK_BYTES);
	kosm->kb->magic = KOSM_MAGIC;
	kosm->kb->version = KOSM_VERSION;
	kosm->kb->kring_offset = KOSM_KRING_OFFSET;
	kosm->kb->kring_size = KOSM_KRING_SIZE;
}

/* Writes SETUP and waits for the helper's answer, the device page's magic (W0). */
static bool kosm_setup(struct pvg_kosm *kosm, unsigned int *ms)
{
	unsigned long start = jiffies, until = start + msecs_to_jiffies(KOSM_MAGIC_WAIT_MS);

	wmb();
	writeq(page_to_phys(kosm->kb_pages), kosm->bar + KOSM_REG_KBLOCK);
	writeq(KOSM_KBLOCK_BYTES, kosm->bar + KOSM_REG_KBLOCK_SIZE);
	writeq(page_to_phys(kosm->dev_pages), kosm->bar + KOSM_REG_DEVPAGE);
	writel(1, kosm->bar + KOSM_REG_SETUP);
	while (smp_load_acquire(&kosm->dev->magic) != KOSM_MAGIC) {
		if (time_after(jiffies, until))
			return false;
		usleep_range(500, 1000);
	}
	*ms = jiffies_to_msecs(jiffies - start);
	return true;
}

/*
 * The helper has gone. QEMU says whether its process is gone for good (its
 * connection closed: STATUS has the bit) or another process has taken its
 * place on the same connection and said so with helper_state GONE and
 * vector 2. For that one the two pages are made what they were at probe and
 * SETUP is written again; its answer has the next epoch. The contexts of
 * before stay HELPER_GONE until their programs close them, and none of
 * their records reaches the new helper (kosm_kring_put_for). What the device
 * itself had told the helper is told again before anyone else writes the
 * ring: the surfaces of the helper's keeping, under their ids, and whose the
 * display is; then the frame last shown is shown again, so that the picture
 * is back before the compositor has a device again. A helper that keeps
 * going is given up after KOSM_RESTARTS_MOST tries in a minute, and a helper
 * that cannot do what the one before could is left alone; the next vector 2
 * while gone tries again.
 */
static void kosm_restart(struct work_struct *work)
{
	struct pvg_kosm *kosm = container_of(work, struct pvg_kosm, restart_work);
	struct pvg_device *pvg = kosm->pvg;
	struct device *dev = &pvg->pdev->dev;
	char *envp[] = { "KOSM=restarted", NULL };
	u32 status, version, features;
	unsigned int ms = 0;
	int ret;

	if (!READ_ONCE(kosm->gone) || READ_ONCE(kosm->leaving))
		return;
	kosm_mark_gone(kosm);
	status = readl(kosm->bar + KOSM_REG_STATUS);
	if (!(status & KOSM_STATUS_READY) || (status & KOSM_STATUS_GONE)) {
		dev_warn(dev, "kosm: the helper has gone for good (status %#x): no Kosmodrom from here on\n",
			 status);
		return;
	}
	if (time_after(jiffies, kosm->restart_window + msecs_to_jiffies(KOSM_RESTART_WINDOW_MS))) {
		kosm->restart_window = jiffies;
		kosm->restart_tries = 0;
	}
	if (++kosm->restart_tries > KOSM_RESTARTS_MOST) {
		dev_warn(dev, "kosm: the helper has gone %u times in a minute: not set up again\n",
			 kosm->restart_tries);
		return;
	}

	/* Nobody writes the ring or reads the pages while gone says so. */
	mutex_lock(&kosm->kring_lock);
	kosm_blocks_init(kosm);
	kosm->kring_head = 0;
	kosm->kring_tail = 0;
	mutex_unlock(&kosm->kring_lock);
	if (!kosm_setup(kosm, &ms)) {
		dev_warn(dev, "kosm: the helper has gone, and none answered in %u ms\n",
			 KOSM_MAGIC_WAIT_MS);
		return;
	}
	version = READ_ONCE(kosm->dev->version);
	features = READ_ONCE(kosm->dev->caps.features);
	if (version >> 16 != KOSM_VERSION_MAJOR ||
	    (kosm->display && !(features & KOSM_FEATURE_DISPLAY)) ||
	    (kosm->display_all && !(features & KOSM_FEATURE_DISPLAY_ALL)) ||
	    (kosm->surfaces && !(features & KOSM_FEATURE_SURFACES)) ||
	    (kosm->fp16_align && !(features & KOSM_FEATURE_SURFACE_FP16))) {
		dev_warn(dev, "kosm: the helper that came speaks %u.%u with features %#x, less than the one before: not taken\n",
			 version >> 16, version & 0xffff, features);
		return;
	}
	/*
	 * From here the ring is the new helper's: the contexts of before are
	 * known by their epoch, and what the device tells comes first.
	 */
	mutex_lock(&kosm->surfaces_lock);
	mutex_lock(&kosm->kring_lock);
	kosm->helper_version = version;
	WRITE_ONCE(kosm->helper_epoch, READ_ONCE(kosm->dev->helper_epoch));
	ret = pvg_kosm_surfaces_again(kosm);
	if (!ret) {
		bool irq_armed = !!(features & KOSM_FEATURE_IRQ_ARMED);

		pvg_kosm_display_reset(kosm);
		WRITE_ONCE(kosm->show_wait, kosm->display && (features & KOSM_FEATURE_SHOW_WAIT));
		WRITE_ONCE(kosm->queue_wait_ctx, (features & KOSM_FEATURE_QUEUE_WAIT_CTX) != 0);
		pvg_kosm_hostmem_refresh(kosm, features);
		WRITE_ONCE(kosm->irq_armed, irq_armed);
		smp_store_release(&kosm->gone, false);
		if (irq_armed) {
			smp_store_release(&kosm->kb->irq_state, KOSM_IRQ_ARMED);
			smp_mb();
		}
	}
	mutex_unlock(&kosm->kring_lock);
	mutex_unlock(&kosm->surfaces_lock);
	if (ret) {
		dev_warn(dev, "kosm: the helper that came did not take the surfaces (%d): not taken\n",
			 ret);
		return;
	}
	kosm->restarts++;
	dev_info(dev, "kosm: up again, helper %u.%u, epoch %u, answered in %u ms; %llu surfaces told again\n",
		 version >> 16, version & 0xffff, kosm->helper_epoch, ms, kosm->surfaces_now);
	pvg_kosm_display_again(kosm);
	/* For whoever wants to start programs again: udev sees KOSM=restarted. */
	kobject_uevent_env(&dev->kobj, KOBJ_CHANGE, envp);
}

/* ------------------------------------------------------------------------ */
/* Probe. */

static void kosm_free_blocks(struct pvg_kosm *kosm)
{
	pvg_free_pages(kosm->kb_pages, KOSM_KBLOCK_BYTES);
	pvg_free_pages(kosm->dev_pages, KOSM_HOST_PAGE);
}

int pvg_kosm_probe(struct pvg_device *pvg)
{
	struct pci_dev *pdev = pvg->pdev;
	struct pvg_kosm *kosm;
	unsigned int ms = 0;
	u32 status;
	int ret;

	if (pci_resource_len(pdev, KOSM_BAR) < 2 * KOSM_BAR_PAGE)
		return 0;
	if (pvg->vectors <= KOSM_VECTOR) {
		dev_info(&pdev->dev, "kosm: BAR 4 but %u MSI vectors: no kosm\n", pvg->vectors);
		return 0;
	}
	kosm = devm_kzalloc(&pdev->dev, sizeof(*kosm), GFP_KERNEL);
	if (!kosm)
		return -ENOMEM;
	kosm->pvg = pvg;
	kosm->bar = pcim_iomap_region(pdev, KOSM_BAR, "pvg-kosm");
	if (IS_ERR(kosm->bar))
		return PTR_ERR(kosm->bar);
	kosm->doorbell_phys = pci_resource_start(pdev, KOSM_BAR);
	if (readl(kosm->bar + KOSM_REG_ID) != KOSM_ID_VALUE)
		return 0;
	status = readl(kosm->bar + KOSM_REG_STATUS);
	if (!(status & KOSM_STATUS_READY) || (status & KOSM_STATUS_GONE)) {
		dev_info(&pdev->dev, "kosm: the helper does not take it (status %#x)\n", status);
		return 0;
	}
	/* Regions come from CMA above 4 GiB as well. */
	ret = dma_set_mask_and_coherent(&pdev->dev, DMA_BIT_MASK(64));
	if (ret)
		return ret;

	kosm->dev_pages = pvg_alloc_pages(KOSM_HOST_PAGE);
	kosm->kb_pages = pvg_alloc_pages(KOSM_KBLOCK_BYTES);
	if (!kosm->dev_pages || !kosm->kb_pages) {
		kosm_free_blocks(kosm);
		return -ENOMEM;
	}
	kosm->dev = page_address(kosm->dev_pages);
	kosm->kb = page_address(kosm->kb_pages);
	kosm->kring = (u8 *)kosm->kb + KOSM_KRING_OFFSET;
	kosm_blocks_init(kosm);
	mutex_init(&kosm->kring_lock);
	mutex_init(&kosm->lock);
	spin_lock_init(&kosm->ctx_lock);
	spin_lock_init(&kosm->reap_lock);
	INIT_LIST_HEAD(&kosm->reap);
	INIT_LIST_HEAD(&kosm->pending_close);
	INIT_DELAYED_WORK(&kosm->reap_work, kosm_reap);
	INIT_DELAYED_WORK(&kosm->fence_work, kosm_fence_limit);
	INIT_WORK(&kosm->doorbell_work, kosm_doorbell_work);
	INIT_WORK(&kosm->restart_work, kosm_restart);

	kosm->irq = pci_irq_vector(pdev, KOSM_VECTOR);
	ret = request_irq(kosm->irq, pvg_kosm_irq, 0, "pvg-kosm", kosm);
	if (ret) {
		kosm_free_blocks(kosm);
		return ret;
	}

	/* The helper's answer: the device page's magic, written last (W0). */
	if (!kosm_setup(kosm, &ms)) {
		dev_warn(&pdev->dev, "kosm: no answer from the helper in %u ms: no kosm\n",
			 KOSM_MAGIC_WAIT_MS);
		goto none;
	}
	kosm->helper_version = READ_ONCE(kosm->dev->version);
	kosm->helper_epoch = READ_ONCE(kosm->dev->helper_epoch);
	if (kosm->helper_version >> 16 != KOSM_VERSION_MAJOR) {
		dev_warn(&pdev->dev, "kosm: the helper speaks %u.%u, this driver %u.%u: no kosm\n",
			 kosm->helper_version >> 16, kosm->helper_version & 0xffff,
			 KOSM_VERSION_MAJOR, KOSM_VERSION_MINOR);
		goto none;
	}
	kosm->queue_wait_ctx =
		(READ_ONCE(kosm->dev->caps.features) & KOSM_FEATURE_QUEUE_WAIT_CTX) != 0;
	pvg_kosm_display_init(kosm);
	pvg_kosm_surfaces_init(kosm);
	pvg_kosm_hostmem_init(kosm);
	if (READ_ONCE(kosm->dev->caps.features) & KOSM_FEATURE_IRQ_ARMED) {
		WRITE_ONCE(kosm->irq_armed, true);
		smp_store_release(&kosm->kb->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
	}
	pvg->kosm = kosm;
	dev_info(&pdev->dev, "kosm: up, helper %u.%u, epoch %u%s%s, answered in %u ms\n",
		 kosm->helper_version >> 16, kosm->helper_version & 0xffff, kosm->helper_epoch,
		 kosm->display_all ? (kosm->surfaces ? ", can be the whole display and keep surfaces" :
				      ", can be the whole display") :
		 kosm->display ? ", shows surfaces" : "",
		 kosm->irq_armed ? ", irq_armed" : "", ms);
	return 0;

none:
	/* The helper may still write the pages it was told of: they are kept. */
	free_irq(kosm->irq, kosm);
	cancel_work_sync(&kosm->restart_work);
	return 0;
}

/* The driver is on its way out: no helper is taken up from here on. */
void pvg_kosm_leave(struct pvg_device *pvg)
{
	struct pvg_kosm *kosm = pvg->kosm;

	if (!kosm)
		return;
	WRITE_ONCE(kosm->leaving, true);
	cancel_work_sync(&kosm->restart_work);
}

void pvg_kosm_remove(struct pvg_device *pvg)
{
	struct pvg_kosm *kosm = pvg->kosm;
	unsigned int i;

	if (!kosm)
		return;
	WRITE_ONCE(kosm->leaving, true);
	/* While vector 2 still comes: the helper's last answers. */
	pvg_kosm_surfaces_exit(kosm);
	free_irq(kosm->irq, kosm);
	cancel_work_sync(&kosm->restart_work);
	cancel_delayed_work_sync(&kosm->fence_work);
	cancel_delayed_work_sync(&kosm->reap_work);
	/* Quiesce any external fence gate callbacks still attached to open
	 * contexts before disabling doorbell_work and unmapping MMIO. */
	for (i = 0; i < KOSM_MAX_CONTEXTS; i++) {
		struct pvg_kosm_ctx *ctx;
		unsigned long flags;

		spin_lock_irqsave(&kosm->ctx_lock, flags);
		ctx = kosm->ctx[i];
		if (ctx && !kref_get_unless_zero(&ctx->ref))
			ctx = NULL;
		spin_unlock_irqrestore(&kosm->ctx_lock, flags);
		if (ctx) {
			kosm_ctx_drop_gates(ctx);
			kref_put(&ctx->ref, kosm_ctx_free);
		}
	}
	/* Final synchronous drain after IRQ, restart, reap, and gates are quiet. */
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 10, 0)
	disable_delayed_work_sync(&kosm->surfaces_work);
	disable_work_sync(&kosm->doorbell_work);
#else
	cancel_delayed_work_sync(&kosm->surfaces_work);
	cancel_work_sync(&kosm->doorbell_work);
#endif
	pvg_kosm_display_exit(kosm);
	/*
	 * Files are closed by now (DRM keeps the module while one is open).
	 * What the helper still held stays: it may write it.
	 */
	pvg->kosm = NULL;
}

/* ------------------------------------------------------------------------ */
/*
 * The function's sysfs file kosm, which anyone may read: "up" while a
 * program can open a context, "gone" once the helper has gone, "off" when
 * there is no Kosmodrom. A wrapper that starts a program on Kosmodrom reads
 * it, and starts the program as it would be without it unless it says "up".
 */

static ssize_t kosm_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct pvg_device *pvg = dev_get_drvdata(dev);
	struct pvg_kosm *kosm = pvg ? pvg->kosm : NULL;

	if (!kosm)
		return sysfs_emit(buf, "off\n");
	return sysfs_emit(buf, "%s\n", kosm_helper_gone(kosm) ? "gone" : "up");
}
static DEVICE_ATTR_RO(kosm);

static struct attribute *pvg_kosm_attrs[] = {
	&dev_attr_kosm.attr,
	NULL,
};

static const struct attribute_group pvg_kosm_group = {
	.attrs = pvg_kosm_attrs,
};

/* The driver core makes them after probe and takes them away before remove. */
const struct attribute_group *pvg_kosm_groups[] = {
	&pvg_kosm_group,
	NULL,
};

/* ------------------------------------------------------------------------ */
/* debugfs' lines (the file kosm). */

/* A context's regions by kind: what a program holds, and of what. */
static void kosm_show_ctx(struct seq_file *m, struct pvg_kosm *kosm, unsigned int index)
{
	u64 data = 0, streams = 0, pieces = 0, surfaces = 0;
	unsigned int count = 0, runs = 0, i;
	struct pvg_kosm_ctx *ctx;
	unsigned long flags;

	spin_lock_irqsave(&kosm->ctx_lock, flags);
	ctx = kosm->ctx[index];
	if (ctx)
		kref_get(&ctx->ref);
	spin_unlock_irqrestore(&kosm->ctx_lock, flags);
	if (!ctx)
		return;
	mutex_lock(&ctx->lock);
	for (i = 1; i < KOSM_REGIONS; i++) {
		struct pvg_kosm_region *region = ctx->regions[i];

		if (!region)
			continue;
		count++;
		if (region->obj) {
			surfaces += region->size;
			continue;
		}
		if (region->flags & KOSM_REGION_STREAMS)
			streams += region->size;
		else
			data += region->size;
		if (region->pieces.count) {
			pieces += region->size;
			runs += region->pieces.count;
		}
	}
	mutex_unlock(&ctx->lock);
	seq_printf(m, "kosm: context %u pid %d: %u regions, data %llu streams %llu surfaces %llu bytes; in pieces %llu bytes in %u runs; block %u bytes in %u runs\n",
		   index, ctx->pid, count, data, streams, surfaces, pieces, runs, ctx->size,
		   ctx->pieces.count);
	kref_put(&ctx->ref, kosm_ctx_free);
}

void pvg_kosm_show(struct seq_file *m, struct pvg_device *pvg)
{
	struct pvg_kosm *kosm = pvg->kosm;
	unsigned int open;

	if (!kosm) {
		seq_puts(m, "kosm: off\n");
		return;
	}
	mutex_lock(&kosm->lock);
	open = bitmap_weight(kosm->used, KOSM_MAX_CONTEXTS);
	mutex_unlock(&kosm->lock);
	seq_printf(m, "kosm: helper %u.%u epoch %u%s, irq_armed %s, contexts %u, kring head %llu tail %llu\n",
		   kosm->helper_version >> 16, kosm->helper_version & 0xffff, kosm->helper_epoch,
		   kosm_helper_gone(kosm) ? " GONE" : "",
		   READ_ONCE(kosm->irq_armed) ? "on" : "off", open,
		   kosm->kring_head, READ_ONCE(kosm->kb->kring_tail));

	seq_printf(m, "kosm: irqs %llu woken %llu, waits %llu slept %llu timeouts %llu, kernel doorbells %llu\n",
		   (u64)atomic64_read(&kosm->counts.irqs),
		   (u64)atomic64_read(&kosm->counts.woken),
		   (u64)atomic64_read(&kosm->counts.waits),
		   (u64)atomic64_read(&kosm->counts.slept),
		   (u64)atomic64_read(&kosm->counts.timeouts),
		   (u64)atomic64_read(&kosm->counts.doorbells));
	seq_printf(m, "kosm: regions %llu (%llu bytes now, %llu refused), kring records %llu room waits %llu, fences %llu late %llu, ctx_waits %llu\n",
		   (u64)atomic64_read(&kosm->counts.regions),
		   (u64)atomic64_read(&kosm->counts.region_bytes),
		   (u64)atomic64_read(&kosm->counts.region_fails),
		   (u64)atomic64_read(&kosm->counts.kring_records),
		   (u64)atomic64_read(&kosm->counts.kring_room_waits),
		   (u64)atomic64_read(&kosm->counts.fences),
		   (u64)atomic64_read(&kosm->counts.fences_late),
		   (u64)atomic64_read(&kosm->counts.ctx_waits));
	seq_printf(m, "kosm: allocations retried %llu won %llu, refused at once %llu, contexts ended with their owner %llu\n",
		   (u64)atomic64_read(&kosm->counts.alloc_retried),
		   (u64)atomic64_read(&kosm->counts.alloc_won),
		   (u64)atomic64_read(&kosm->counts.alloc_full),
		   (u64)atomic64_read(&kosm->counts.owner_ends));
	seq_printf(m, "kosm: in pieces %llu bytes now in %llu runs (%llu regions so far), pieces not had %llu\n",
		   (u64)atomic64_read(&kosm->counts.piece_bytes),
		   (u64)atomic64_read(&kosm->counts.pieces),
		   (u64)atomic64_read(&kosm->counts.piece_regions),
		   (u64)atomic64_read(&kosm->counts.piece_fails));
	seq_printf(m, "kosm: regions_now %llu reaping_regions %llu reaping_bytes %llu\n",
		   (u64)atomic64_read(&kosm->counts.regions_now),
		   (u64)atomic64_read(&kosm->counts.reaping_regions),
		   (u64)atomic64_read(&kosm->counts.reaping_bytes));
	seq_printf(m, "kosm: hostmem %s size %llu hostmem_bytes %llu hostmem_chunks %llu/%u hostmem_fallbacks %llu\n",
		   pvg_kosm_hostmem_enabled(kosm) ? "on" : "off",
		   kosm->hostmem_size,
		   (u64)atomic64_read(&kosm->counts.hostmem_bytes),
		   (u64)atomic64_read(&kosm->counts.hostmem_chunks),
		   kosm->hostmem_total_chunks,
		   (u64)atomic64_read(&kosm->counts.hostmem_fallbacks));
	seq_printf(m, "kosm: the Mac holds %llu bytes for all contexts, %llu of them private\n",
		   READ_ONCE(kosm->dev->allocated_bytes), READ_ONCE(kosm->dev->private_bytes));
	pvg_kosm_display_debug(m, kosm);
	pvg_kosm_surfaces_debug(m, kosm);
	seq_printf(m, "kosm: helpers taken up in the place of one that had gone: %llu\n",
		   kosm->restarts);
	for (open = 0; open < KOSM_MAX_CONTEXTS; open++)
		kosm_show_ctx(m, kosm, open);
}
