// SPDX-License-Identifier: GPL-2.0
/*
 * Kosmodrom, the way to the Mac's GPU (pvg_kosm.c): who waits, and
 * for what. BYPASS_WAIT sleeps until the helper has done something,
 * BYPASS_FENCE turns a queue's commit into a sync_file, BYPASS_GATE turns a
 * sync_file into an event slot the helper waits on. ctx_wait[] in the kernel
 * block tells the helper whom to wake with vector 2.
 */

#include <linux/dma-fence.h>
#include <linux/dma-fence-unwrap.h>
#include <linux/file.h>
#include <linux/hrtimer.h>
#include <linux/sched/signal.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/sync_file.h>

#include "pvg_kosm.h"

/* The kinds of BYPASS_WAIT, in the order of ctx->waiters[]. */
static const u32 kosm_wait_kinds[] = {
	KOSM_WAIT_QUEUE, KOSM_WAIT_EVENT, KOSM_WAIT_COMPL, KOSM_WAIT_VALUE, KOSM_WAIT_CONSUMED,
};
static_assert(ARRAY_SIZE(kosm_wait_kinds) == KOSM_WAIT_KINDS);

/* ------------------------------------------------------------------------ */
/* Who waits: ctx_wait[] is what the helper reads before it raises vector 2. */

void kosm_ctx_wait_bits(struct pvg_kosm_ctx *ctx)
{
	u32 bits = ctx->fence_count ? KOSM_WAIT_QUEUE : 0;
	unsigned int i;

	lockdep_assert_held(&ctx->wait_lock);
	for (i = 0; i < KOSM_WAIT_KINDS; i++)
		if (ctx->waiters[i])
			bits |= kosm_wait_kinds[i];
	if (ctx->reaping)
		bits |= KOSM_WAIT_CLOSE;
	/* The line is another helper's now: it knows nothing of this context. */
	if (ctx->epoch != READ_ONCE(ctx->kosm->helper_epoch))
		return;
	WRITE_ONCE(ctx->kosm->kb->ctx_wait[ctx->index], bits);
}

static const char *kosm_fence_driver(struct dma_fence *fence)
{
	return "pvg";
}

static const char *kosm_fence_timeline(struct dma_fence *fence)
{
	return "kosm";
}

static const struct dma_fence_ops kosm_fence_ops = {
	.get_driver_name = kosm_fence_driver,
	.get_timeline_name = kosm_fence_timeline,
};

enum kosm_fence_extract_result {
	KOSM_FENCE_NONE = 0,	/* foreign, wrong epoch, or multiple producer queues */
	KOSM_FENCE_SIGNALED,	/* all component fences are already signaled */
	KOSM_FENCE_CTX_WAIT,	/* single unsignaled (ctx, serial, epoch, queue) + max commit_no */
};

/*
 * Unwrap dma_fence_chain / dma_fence_array containers and extract a single
 * unsignaled Kosmodrom producer queue commit from the current helper epoch.
 * Runs the iterator to completion so cursor reference handling stays balanced
 * across all kernel versions.
 */
static enum kosm_fence_extract_result
kosm_fence_extract_raw(struct pvg_kosm *kosm, struct dma_fence *fence,
		       struct pvg_show_wait *out)
{
	struct dma_fence_unwrap iter;
	struct dma_fence *cur;
	struct pvg_show_wait found = {};
	bool have = false;
	bool fallback = false;
	u32 epoch;

	if (!kosm || !fence)
		return KOSM_FENCE_NONE;
	if (dma_fence_is_signaled(fence))
		return KOSM_FENCE_SIGNALED;
	if (kosm_helper_gone(kosm))
		return KOSM_FENCE_NONE;
	epoch = READ_ONCE(kosm->helper_epoch);

	dma_fence_unwrap_for_each(cur, &iter, fence) {
		struct pvg_kosm_fence *f;

		if (fallback || dma_fence_is_signaled(cur))
			continue;
		if (cur->ops != &kosm_fence_ops) {
			fallback = true;
			continue;
		}
		f = container_of(cur, struct pvg_kosm_fence, base);
		if (f->epoch != epoch || !f->base.seqno) {
			fallback = true;
			continue;
		}
		if (!have) {
			found.ctx_index = f->ctx_index;
			found.open_serial = f->open_serial;
			found.epoch = f->epoch;
			found.queue = f->queue;
			found.commit_no = f->base.seqno;
			have = true;
		} else if (f->ctx_index == found.ctx_index &&
			   f->open_serial == found.open_serial &&
			   f->epoch == found.epoch &&
			   f->queue == found.queue) {
			if (f->base.seqno > found.commit_no)
				found.commit_no = f->base.seqno;
		} else {
			fallback = true;
		}
	}

	if (fallback)
		return KOSM_FENCE_NONE;
	if (!have)
		return KOSM_FENCE_SIGNALED;
	*out = found;
	return KOSM_FENCE_CTX_WAIT;
}

/*
 * If fence (or its unwrapped components) reduces to a single unsignaled
 * BYPASS_FENCE producer queue from the current helper epoch and the helper
 * advertises KOSM_FEATURE_SHOW_WAIT, extract the producer queue commit so
 * K_SHOW can order the display read on the Mac GPU instead of stalling the
 * guest CPU on the completion IRQ.
 */
bool pvg_kosm_fence_extract(struct pvg_device *pvg, struct dma_fence *fence,
			    struct pvg_show_wait *out)
{
	struct pvg_kosm *kosm = pvg->kosm;

	if (!kosm || !READ_ONCE(kosm->show_wait))
		return false;
	return kosm_fence_extract_raw(kosm, fence, out) == KOSM_FENCE_CTX_WAIT;
}

/*
 * Signals the context's fences the helper has completed, or all of them
 * with an error. Called with wait_lock held, which guards the list; each
 * fence is signalled under its own lock inside it. Closing the file calls
 * this with an error, so no fence is left pending once its context goes.
 */
void kosm_ctx_signal_locked(struct pvg_kosm_ctx *ctx, int error)
{
	struct pvg_kosm_fence *fence, *next;
	unsigned int before = ctx->fence_count;

	list_for_each_entry_safe(fence, next, &ctx->fences, link) {
		u64 done = READ_ONCE(ctx->kctx->completed[fence->queue]);

		if (!error && fence->base.seqno > done)
			continue;
		if (error && fence->base.seqno > done)
			dma_fence_set_error(&fence->base, error);
		list_del_init(&fence->link);
		ctx->fence_count--;
		dma_fence_signal(&fence->base);
		dma_fence_put(&fence->base);
	}
	if (ctx->fence_count != before)
		kosm_ctx_wait_bits(ctx);
}

bool kosm_ctx_wake(struct pvg_kosm_ctx *ctx, int error, bool force)
{
	unsigned long flags;
	bool changed = force || error != 0;
	bool wake_waiters = false;
	unsigned int i;
	u64 v;
	u32 st;

	spin_lock_irqsave(&ctx->wait_lock, flags);
	for (i = 0; i < ctx->queues; i++) {
		v = READ_ONCE(ctx->kctx->completed[i]);
		if (v != ctx->last_completed[i]) {
			ctx->last_completed[i] = v;
			changed = true;
		}
	}
	v = smp_load_acquire(&ctx->kctx->events_seq);
	if (v != ctx->last_events_seq) {
		ctx->last_events_seq = v;
		changed = true;
	}
	v = READ_ONCE(ctx->kctx->values_seq);
	if (v != ctx->last_values_seq) {
		ctx->last_values_seq = v;
		changed = true;
	}
	v = READ_ONCE(ctx->kctx->consumed);
	if (v != ctx->last_consumed) {
		ctx->last_consumed = v;
		changed = true;
	}
	v = READ_ONCE(ctx->hdr->compl_head);
	if (v != ctx->last_compl_head) {
		ctx->last_compl_head = v;
		changed = true;
	}
	st = READ_ONCE(ctx->kctx->state);
	if (st != ctx->last_state) {
		ctx->last_state = st;
		changed = true;
	}
	if (changed && ctx->fence_count)
		kosm_ctx_signal_locked(ctx, error);
	if (changed) {
		if (force || error) {
			wake_waiters = true;
		} else {
			for (i = 0; i < KOSM_WAIT_KINDS; i++) {
				if (ctx->waiters[i]) {
					wake_waiters = true;
					break;
				}
			}
		}
	}
	spin_unlock_irqrestore(&ctx->wait_lock, flags);
	if (wake_waiters)
		wake_up_all(&ctx->wq);
	return changed;
}

/* ------------------------------------------------------------------------ */
/* Waits and fences. */

/* 1: it is so; 0: not yet; < 0: never (the context or the helper is gone). */
static int kosm_wait_check(struct pvg_kosm_ctx *ctx, const struct drm_pvg_bypass_wait *w, u64 *seen)
{
	u32 state = READ_ONCE(ctx->kctx->state);

	if (kosm_ctx_gone(ctx))
		return -ENODEV;
	if (state == KOSM_STATE_REFUSED || state == KOSM_STATE_LOST ||
	    READ_ONCE(ctx->hdr->state) == KOSM_STATE_LOST)
		return -EIO;
	switch (w->what) {
	case KOSM_WAIT_QUEUE:
		*seen = READ_ONCE(ctx->kctx->completed[w->index]);
		return *seen >= w->value;
	case KOSM_WAIT_EVENT:
		/* The slot is the process's to read; events_seq only wakes. */
		*seen = READ_ONCE(*(u64 *)((u8 *)ctx->hdr + ctx->events_offset + 8 * w->index));
		return *seen >= w->value;
	case KOSM_WAIT_VALUE:
		*seen = READ_ONCE(ctx->kctx->values_seq);
		return *seen > w->value;
	case KOSM_WAIT_CONSUMED:
		*seen = READ_ONCE(ctx->kctx->consumed);
		return *seen >= w->value;
	default:
		/* compl_head lives in the process's header only (since 1.1). */
		*seen = READ_ONCE(ctx->hdr->compl_head);
		return *seen > w->value;
	}
}

int pvg_kosm_wait_ioctl(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_pvg_bypass_wait *args = data;
	struct pvg_kosm_ctx *ctx = kosm_file_ctx(file);
	struct pvg_kosm *kosm;
	unsigned long flags;
	unsigned int slot;
	u64 seen = 0;
	int ret;

	if (!ctx)
		return -ENODEV;
	kosm = ctx->kosm;
	for (slot = 0; slot < KOSM_WAIT_KINDS && kosm_wait_kinds[slot] != args->what; slot++)
		;
	if (slot == KOSM_WAIT_KINDS ||
	    (args->what == KOSM_WAIT_QUEUE && args->index >= ctx->queues) ||
	    (args->what == KOSM_WAIT_EVENT && args->index >= ctx->events_count))
		return -EINVAL;
	kosm_count(kosm, &kosm->counts.waits, 1);
	ret = kosm_wait_check(ctx, args, &seen);
	if (ret || args->timeout_ns <= 0)
		goto out;

	spin_lock_irqsave(&ctx->wait_lock, flags);
	ctx->waiters[slot]++;
	kosm_ctx_wait_bits(ctx);
	spin_unlock_irqrestore(&ctx->wait_lock, flags);
	/* The helper writes, fences, reads ctx_wait; this writes, fences, reads. */
	smp_mb();
	kosm_count(kosm, &kosm->counts.slept, 1);
	ret = wait_event_interruptible_hrtimeout(ctx->wq,
						 kosm_wait_check(ctx, args, &seen) != 0,
						 ns_to_ktime(args->timeout_ns));
	spin_lock_irqsave(&ctx->wait_lock, flags);
	ctx->waiters[slot]--;
	kosm_ctx_wait_bits(ctx);
	spin_unlock_irqrestore(&ctx->wait_lock, flags);
	if (!ret)
		ret = kosm_wait_check(ctx, args, &seen);
out:
	args->seen = seen;
	if (ret == 1)
		return 0;
	if (ret == 0 || ret == -ETIME) {
		kosm_count(kosm, &kosm->counts.timeouts, 1);
		return -ETIME;
	}
	return ret;
}

int pvg_kosm_fence_ioctl(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_pvg_bypass_fence *args = data;
	struct pvg_kosm_ctx *ctx = kosm_file_ctx(file);
	struct pvg_kosm_fence *fence;
	struct sync_file *sync;
	unsigned long flags;
	bool first;
	int fd;

	if (!ctx)
		return -ENODEV;
	if (args->flags || args->queue >= ctx->queues || !args->commit_no)
		return -EINVAL;
	fence = kzalloc(sizeof(*fence), GFP_KERNEL);
	if (!fence)
		return -ENOMEM;
	fence->ctx_index = ctx->index;
	fence->open_serial = ctx->open_serial;
	fence->epoch = ctx->epoch;
	fence->queue = args->queue;
	fence->made = jiffies;
	INIT_LIST_HEAD(&fence->link);
	spin_lock_init(&fence->lock);
	dma_fence_init(&fence->base, &kosm_fence_ops, &fence->lock,
		       ctx->fence_context + args->queue, args->commit_no);
	sync = sync_file_create(&fence->base);
	if (!sync) {
		dma_fence_put(&fence->base);
		return -ENOMEM;
	}
	fd = get_unused_fd_flags(O_CLOEXEC);
	if (fd < 0) {
		fput(sync->file);
		dma_fence_put(&fence->base);
		return fd;
	}

	if (READ_ONCE(ctx->kctx->completed[args->queue]) >= args->commit_no) {
		dma_fence_signal(&fence->base);
	} else if (kosm_ctx_gone(ctx)) {
		dma_fence_set_error(&fence->base, -ENODEV);
		dma_fence_signal(&fence->base);
	} else {
		bool pending = true;

		/* The list's reference; commit numbers of a queue come in order. */
		dma_fence_get(&fence->base);
		spin_lock_irqsave(&ctx->wait_lock, flags);
		first = list_empty(&ctx->fences);
		list_add_tail(&fence->link, &ctx->fences);
		ctx->fence_count++;
		kosm_ctx_wait_bits(ctx);
		spin_unlock_irqrestore(&ctx->wait_lock, flags);
		/*
		 * The helper writes completed[], fences, reads ctx_wait; this
		 * writes ctx_wait, fences, and re-checks completed[] for this
		 * fence alone without waking unrelated waiters.
		 */
		smp_mb();
		if (READ_ONCE(ctx->kctx->completed[args->queue]) >= args->commit_no ||
		    kosm_ctx_gone(ctx)) {
			spin_lock_irqsave(&ctx->wait_lock, flags);
			if (!list_empty(&fence->link)) {
				u64 done = READ_ONCE(ctx->kctx->completed[args->queue]);

				if (args->commit_no > done)
					dma_fence_set_error(&fence->base, -ENODEV);
				list_del_init(&fence->link);
				ctx->fence_count--;
				kosm_ctx_wait_bits(ctx);
				dma_fence_signal(&fence->base);
				dma_fence_put(&fence->base);
			}
			pending = !list_empty(&ctx->fences);
			spin_unlock_irqrestore(&ctx->wait_lock, flags);
		}
		if (first && pending)
			queue_delayed_work(PVG_SYSTEM_WQ, &ctx->kosm->fence_work,
					   msecs_to_jiffies(1000));
	}
	kosm_count(ctx->kosm, &ctx->kosm->counts.fences, 1);

	dma_fence_put(&fence->base);
	fd_install(fd, sync->file);
	args->fd = fd;
	return 0;
}

/* The gate's fence and context are let go of outside the fence's lock. */
static void kosm_gate_put(struct work_struct *work)
{
	struct pvg_kosm_gate *gate = container_of(work, struct pvg_kosm_gate, put);

	dma_fence_put(gate->fence);
	kref_put(&gate->ctx->ref, kosm_ctx_free);
	kfree(gate);
}

static void kosm_gate_release(struct kref *ref)
{
	struct pvg_kosm_gate *gate = container_of(ref, struct pvg_kosm_gate, ref);

	schedule_work(&gate->put);
}

/*
 * The sync_file signalled: the slot gets its value, the slot is free again at
 * once, and if the helper sleeps a deferred work item rings the doorbell
 * outside hardirq and spinlocks. Its values only grow, so a later gate on the
 * same slot never undoes an earlier one's QUEUE_WAIT_GATE. Runs under the
 * fence's lock, and for a BYPASS_FENCE fence inside some context's wait_lock,
 * maybe this one's: so it takes gate_lock only.
 */
static void kosm_gate_open(struct pvg_kosm_gate *gate)
{
	struct pvg_kosm_ctx *ctx = gate->ctx;
	struct pvg_kosm *kosm = ctx->kosm;
	u64 *slot = (u64 *)((u8 *)ctx->hdr + ctx->events_offset + 8 * gate->slot);
	unsigned long flags;

	smp_store_release(slot, gate->value);
	spin_lock_irqsave(&ctx->gate_lock, flags);
	list_del_init(&gate->link);
	clear_bit(gate->slot - (ctx->events_count - KOSM_GATES), ctx->gates_used);
	spin_unlock_irqrestore(&ctx->gate_lock, flags);
	if (!kosm_ctx_gone(ctx) && !READ_ONCE(kosm->leaving)) {
		smp_mb();
		if (READ_ONCE(kosm->kb->ctx_wait[ctx->index]) & KOSM_WAIT_EVENT)
			wake_up_all(&ctx->wq);
		if (READ_ONCE(kosm->dev->helper_sleeping))
			schedule_work(&kosm->doorbell_work);
	}
	kref_put(&gate->ref, kosm_gate_release);
}

static void kosm_gate_signalled(struct dma_fence *fence, struct dma_fence_cb *cb)
{
	kosm_gate_open(container_of(cb, struct pvg_kosm_gate, cb));
}

/* At close: gates still pending are dropped. */
void kosm_ctx_drop_gates(struct pvg_kosm_ctx *ctx)
{
	struct pvg_kosm_gate *gate;
	unsigned long flags;

	for (;;) {
		spin_lock_irqsave(&ctx->gate_lock, flags);
		gate = list_first_entry_or_null(&ctx->gates, struct pvg_kosm_gate, link);
		if (gate) {
			/* Hold a temporary reference so a racing fence callback
			 * cannot free the gate before dma_fence_remove_callback(). */
			kref_get(&gate->ref);
			list_del_init(&gate->link);
		}
		spin_unlock_irqrestore(&ctx->gate_lock, flags);
		if (!gate)
			return;
		if (dma_fence_remove_callback(gate->fence, &gate->cb))
			kref_put(&gate->ref, kosm_gate_release);
		kref_put(&gate->ref, kosm_gate_release);
	}
}

int pvg_kosm_gate_ioctl(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_pvg_bypass_gate *args = data;
	struct pvg_kosm_ctx *ctx = kosm_file_ctx(file);
	struct pvg_kosm_gate *gate;
	unsigned long flags;
	unsigned int bit;
	int ret;

	if (!ctx)
		return -ENODEV;
	if (args->pad)
		return -EINVAL;
	gate = kzalloc(sizeof(*gate), GFP_KERNEL);
	if (!gate)
		return -ENOMEM;
	gate->fence = sync_file_get_fence(args->fd);
	if (!gate->fence) {
		kfree(gate);
		return -EINVAL;
	}
	kref_init(&gate->ref);
	INIT_LIST_HEAD(&gate->link);
	INIT_WORK(&gate->put, kosm_gate_put);
	gate->ctx = ctx;
	kref_get(&ctx->ref);

	spin_lock_irqsave(&ctx->gate_lock, flags);
	bit = find_first_zero_bit(ctx->gates_used, KOSM_GATES);
	if (bit >= KOSM_GATES || ctx->closed) {
		spin_unlock_irqrestore(&ctx->gate_lock, flags);
		kosm_gate_put(&gate->put);
		return -EBUSY;
	}
	set_bit(bit, ctx->gates_used);
	gate->slot = ctx->events_count - KOSM_GATES + bit;
	gate->value = ++ctx->gate_values[bit];
	/* Hold an extra ref across dma_fence_add_callback() so a concurrent
	 * kosm_ctx_drop_gates() cannot free the gate before we observe ret. */
	kref_get(&gate->ref);
	list_add_tail(&gate->link, &ctx->gates);
	spin_unlock_irqrestore(&ctx->gate_lock, flags);

	args->event = gate->slot;
	args->value = gate->value;
	ret = dma_fence_add_callback(gate->fence, &gate->cb, kosm_gate_signalled);
	if (ret == -ENOENT) {
		/*
		 * Signalled already: publish the gate value directly without
		 * ringing the doorbell (user space has not queued
		 * QUEUE_WAIT_GATE yet and will publish/ring on submit).
		 */
		u64 *slot = (u64 *)((u8 *)ctx->hdr + ctx->events_offset + 8 * gate->slot);

		smp_store_release(slot, gate->value);
		spin_lock_irqsave(&ctx->gate_lock, flags);
		list_del_init(&gate->link);
		clear_bit(bit, ctx->gates_used);
		spin_unlock_irqrestore(&ctx->gate_lock, flags);
		if (!kosm_ctx_gone(ctx) &&
		    (READ_ONCE(ctx->kosm->kb->ctx_wait[ctx->index]) & KOSM_WAIT_EVENT))
			wake_up_all(&ctx->wq);
		/* Drop both the callback's initial ref and our temporary ref. */
		kref_put(&gate->ref, kosm_gate_release);
		kref_put(&gate->ref, kosm_gate_release);
		return 0;
	}
	if (ret) {
		spin_lock_irqsave(&ctx->gate_lock, flags);
		list_del_init(&gate->link);
		clear_bit(bit, ctx->gates_used);
		spin_unlock_irqrestore(&ctx->gate_lock, flags);
		kref_put(&gate->ref, kosm_gate_release);
		kref_put(&gate->ref, kosm_gate_release);
		return ret;
	}
	/* Callback registered: release our temporary ref. */
	kref_put(&gate->ref, kosm_gate_release);
	return 0;
}

int pvg_kosm_fence_info_ioctl(struct drm_device *drm, void *data, struct drm_file *file)
{
	struct drm_pvg_kosm_fence_info *args = data;
	struct pvg_kosm_ctx *ctx = kosm_file_ctx(file);
	struct pvg_kosm *kosm;
	struct dma_fence *fence;
	struct pvg_show_wait wait = {};
	enum kosm_fence_extract_result res;
	s32 fd = args->fd;

	if (!ctx)
		return -ENODEV;
	if (args->flags || args->pad)
		return -EINVAL;
	kosm = ctx->kosm;
	fence = sync_file_get_fence(fd);
	if (!fence)
		return -EINVAL;

	memset(args, 0, sizeof(*args));
	args->fd = fd;

	res = kosm_fence_extract_raw(kosm, fence, &wait);
	dma_fence_put(fence);

	if (res == KOSM_FENCE_SIGNALED) {
		args->flags = PVG_KOSM_FENCE_SIGNALED;
	} else if (res == KOSM_FENCE_CTX_WAIT &&
		   !kosm_ctx_gone(ctx) &&
		   wait.epoch == ctx->epoch &&
		   READ_ONCE(kosm->queue_wait_ctx)) {
		args->flags = PVG_KOSM_FENCE_CTX_WAIT;
		args->ctx_index = wait.ctx_index;
		args->queue = wait.queue;
		args->open_serial = wait.open_serial;
		args->commit_no = wait.commit_no;
		kosm_count(kosm, &kosm->counts.ctx_waits, 1);
	}
	return 0;
}
