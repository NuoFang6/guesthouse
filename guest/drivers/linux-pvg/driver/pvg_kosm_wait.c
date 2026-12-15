// SPDX-License-Identifier: GPL-2.0
/*
 * Kosmodrom, the way to the Mac's GPU (pvg_kosm.c): who waits, and
 * for what. BYPASS_WAIT sleeps until the helper has done something,
 * BYPASS_FENCE turns a queue's commit into a sync_file, BYPASS_GATE turns a
 * sync_file into an event slot the helper waits on. ctx_wait[] in the kernel
 * block tells the helper whom to wake with vector 2.
 */

#include <linux/dma-fence.h>
#include <linux/file.h>
#include <linux/hrtimer.h>
#include <linux/sched/signal.h>
#include <linux/slab.h>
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
		list_del(&fence->link);
		ctx->fence_count--;
		dma_fence_signal(&fence->base);
		dma_fence_put(&fence->base);
	}
	if (ctx->fence_count != before)
		kosm_ctx_wait_bits(ctx);
}

void kosm_ctx_wake(struct pvg_kosm_ctx *ctx, int error)
{
	unsigned long flags;

	spin_lock_irqsave(&ctx->wait_lock, flags);
	if (ctx->fence_count)
		kosm_ctx_signal_locked(ctx, error);
	spin_unlock_irqrestore(&ctx->wait_lock, flags);
	wake_up_all(&ctx->wq);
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
	fence->queue = args->queue;
	fence->made = jiffies;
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

	/* The list's reference; commit numbers of a queue come in order. */
	dma_fence_get(&fence->base);
	spin_lock_irqsave(&ctx->wait_lock, flags);
	first = list_empty(&ctx->fences);
	list_add_tail(&fence->link, &ctx->fences);
	ctx->fence_count++;
	kosm_ctx_wait_bits(ctx);
	spin_unlock_irqrestore(&ctx->wait_lock, flags);
	smp_mb();
	kosm_ctx_wake(ctx, kosm_ctx_gone(ctx) ? -ENODEV : 0);
	if (first)
		mod_delayed_work(PVG_SYSTEM_WQ, &ctx->kosm->fence_work, msecs_to_jiffies(1000));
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

/*
 * The sync_file signalled: the slot gets its value, the helper is rung, and
 * the slot is free again at once. Its values only grow, so a later gate on
 * the same slot never undoes an earlier one's QUEUE_WAIT_GATE. Runs under
 * the fence's lock, and for a BYPASS_FENCE fence inside some context's
 * wait_lock, maybe this one's: so it takes gate_lock only.
 */
static void kosm_gate_open(struct pvg_kosm_gate *gate)
{
	struct pvg_kosm_ctx *ctx = gate->ctx;
	u64 *slot = (u64 *)((u8 *)ctx->hdr + ctx->events_offset + 8 * gate->slot);
	unsigned long flags;

	smp_store_release(slot, gate->value);
	spin_lock_irqsave(&ctx->gate_lock, flags);
	list_del_init(&gate->link);
	clear_bit(gate->slot - (ctx->events_count - KOSM_GATES), ctx->gates_used);
	spin_unlock_irqrestore(&ctx->gate_lock, flags);
	if (!kosm_ctx_gone(ctx))
		kosm_ring_doorbell(ctx->kosm);
	schedule_work(&gate->put);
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
		if (gate)
			list_del_init(&gate->link);
		spin_unlock_irqrestore(&ctx->gate_lock, flags);
		if (!gate)
			return;
		/* If the callback runs meanwhile, it frees the gate itself. */
		if (dma_fence_remove_callback(gate->fence, &gate->cb))
			schedule_work(&gate->put);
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
	list_add_tail(&gate->link, &ctx->gates);
	spin_unlock_irqrestore(&ctx->gate_lock, flags);

	args->event = gate->slot;
	args->value = gate->value;
	ret = dma_fence_add_callback(gate->fence, &gate->cb, kosm_gate_signalled);
	if (ret == -ENOENT)
		kosm_gate_open(gate);	/* signalled already */
	else if (ret)
		return ret;
	return 0;
}
