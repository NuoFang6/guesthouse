// SPDX-License-Identifier: GPL-2.0
/*
 * When a page flip ends: the commit's event, held until the device says it
 * has shown the frame, or left to the vblank timer (pvg_kms.c's flush hands
 * it here). The scanout calls pvg_kms_frame_kicked() as it tells the
 * device of a frame and pvg_kms_frame_shown() when the device says so.
 * Adaptive sync, where the compositor asks for it, is here too.
 */

#include <linux/hrtimer.h>
#include <linux/jiffies.h>
#include <linux/ktime.h>
#include <linux/minmax.h>
#include <linux/moduleparam.h>
#include <linux/spinlock.h>
#include <linux/time64.h>
#include <linux/timer.h>

#include <drm/drm_connector.h>
#include <drm/drm_crtc.h>
#include <drm/drm_file.h>
#include <drm/drm_vblank.h>

#include "pvg.h"

/*
 * What ends a page flip. The device has no vblank: it shows a frame when it
 * is told of one and says so at once. Taken alone that word lets user space
 * flip as fast as the device answers, so the default holds the flip's event
 * until the vblank timer's next tick, which is the pace a program that flips
 * in a loop expects. The frame counts as taken at the first tick after the
 * device was told of it, as a display latches a commit at the next vblank: a
 * word that comes after that tick ends the flip at once, stamped with it,
 * instead of waiting a whole period more. A compositor commits a moment
 * before the tick it aims at, and the word takes about half a millisecond,
 * so at 240 Hz a third of the flips would otherwise slip a tick. With
 * adaptive sync on (vrr below) none of this applies: there is no tick a late
 * word could belong to.
 */
enum {
	PVG_FLIP_TIMER,		/* the vblank timer, as if the device said nothing */
	PVG_FLIP_SHOWN,		/* the device's word that it has shown the frame */
	PVG_FLIP_SHOWN_PACED,	/* that word, and then the timer's next tick */
};

static unsigned int flip = PVG_FLIP_SHOWN_PACED;
module_param(flip, uint, 0644);
MODULE_PARM_DESC(flip,
		 "What ends a page flip: 0 the vblank timer, 1 the device's word that the frame is shown, 2 that word and then the timer's next tick (default)");

/*
 * With flip=2, a kick this soon after a tick that no flip has used counts as
 * taken at that tick. A compositor aims its commit a millisecond before the
 * tick (KWin's least margin; the modes have no blanking) and now and then
 * lands just after it. A display would have missed it; this one has no
 * scanout, so it need not.
 */
static unsigned int flip_grace_us = 1500;
module_param(flip_grace_us, uint, 0644);
MODULE_PARM_DESC(flip_grace_us,
		 "With flip=2, a kick at most this many microseconds (and a quarter period) after an unused tick is taken at that tick; 0 off");

/*
 * Adaptive sync. With it on the connector says it can (vrr_capable), and
 * while the compositor has VRR_ENABLED set on the CRTC a flip ends at the
 * device's word, not at the timer's next tick: a frame shows as soon as it is
 * there. It never ends sooner than one frame time of the mode after the last
 * one did; one that would is held (vrr_floor below says to when), so that a
 * program that flips faster than the mode does not flood the host. Only where
 * the device reports its frames. The connector's property is made at probe,
 * so this is read once, at load: pvg.vrr=0 on the kernel's command line, or
 * "options pvg vrr=0" in /etc/modprobe.d before the initramfs is made.
 */
static bool vrr = true;
module_param(vrr, bool, 0444);
MODULE_PARM_DESC(vrr,
		 "Offer adaptive sync (VRR): flips end at the device's word while the compositor enables it, no faster than the mode's rate (default on)");

/*
 * How adaptive sync holds a flip whose word comes sooner than one frame time
 * after the last flip ended, and what time its event carries. 1 (default):
 * held to that time itself, by a timer of its own, and every such flip's
 * event is stamped with the time it ends. 0: held to the vblank timer's next
 * tick, and stamped as the vblank timer stamps, which for a flip that ends at
 * the word is the tick before it.
 *
 * A compositor takes the stamp for the frame's presentation: KWin's commit
 * thread commits the next frame one frame time after it, at once if that is
 * past. This device shows a frame when it is kicked, not at the stamp. With
 * 0 a flip that ends at the word carries a stamp up to a frame time old, so
 * the next frame is committed, and shown, a few milliseconds later; that one
 * is held to the next tick, and the frame after waits a frame time after
 * that tick: 3 then 28 ms at 60 Hz where 16.7 were meant. With 1 a held flip
 * ends exactly one frame time after the last, and the stamps say so: frames
 * are committed and shown at the mode's pace or the program's.
 */
static unsigned int vrr_floor = 1;
module_param(vrr_floor, uint, 0644);
MODULE_PARM_DESC(vrr_floor,
		 "With adaptive sync, a flip sooner than one frame time after the last is held: 1 to that time, its event stamped with the time it ends (default), 0 to the vblank timer's next tick");

/* How long the device's word is waited for before the flip ends without it. */
#define PVG_FLIP_TIMEOUT	msecs_to_jiffies(100)

static bool pvg_vrr_now(struct pvg_device *pvg, const struct drm_crtc_state *crtc_state)
{
	return vrr && crtc_state->vrr_enabled;
}

/*
 * Ends the page flip that is waiting, if one is. With hold the event is left
 * to the vblank timer's next tick, else it goes out now. The caller holds
 * the event lock.
 */
static void pvg_flip_end(struct pvg_device *pvg, bool hold)
{
	struct drm_pending_vblank_event *event = pvg->flip_event;

	lockdep_assert_held(&pvg->drm.event_lock);
	if (!event)
		return;
	pvg->flip_event = NULL;
	pvg->flip_kicked = false;
	pvg->flip_async = false;
	pvg->vrr_holding = false;
	pvg->flip_end_seq = drm_crtc_accurate_vblank_count(&pvg->crtc) + (hold ? 1 : 0);
	/* The vblank reference was taken when the flip was set to wait. */
	if (hold) {
		drm_crtc_arm_vblank_event(&pvg->crtc, event);
	} else {
		drm_crtc_send_vblank_event(&pvg->crtc, event);
		drm_crtc_vblank_put(&pvg->crtc);
	}
}

/*
 * Ends the waiting flip now, its event stamped with when: with adaptive sync
 * that is when the frame counts as shown, not the vblank timer's last tick.
 * The caller holds the event lock.
 */
static void pvg_flip_end_at(struct pvg_device *pvg, ktime_t when)
{
	struct drm_pending_vblank_event *event = pvg->flip_event;
	struct timespec64 tv;

	lockdep_assert_held(&pvg->drm.event_lock);
	if (!event)
		return;
	if (event->event.base.type != DRM_EVENT_FLIP_COMPLETE &&
	    event->event.base.type != DRM_EVENT_VBLANK) {
		pvg_flip_end(pvg, false);
		return;
	}
	pvg->flip_event = NULL;
	pvg->flip_kicked = false;
	pvg->flip_async = false;
	pvg->vrr_holding = false;
	pvg->flip_end_seq = drm_crtc_vblank_count(&pvg->crtc);
	tv = ktime_to_timespec64(when);
	event->pipe = drm_crtc_index(&pvg->crtc);
	event->event.vbl.sequence = lower_32_bits(pvg->flip_end_seq);
	event->event.vbl.tv_sec = tv.tv_sec;
	event->event.vbl.tv_usec = tv.tv_nsec / NSEC_PER_USEC;
	drm_send_event_timestamp_locked(&pvg->drm, &event->base, when);
	/* The vblank reference was taken when the flip was set to wait. */
	drm_crtc_vblank_put(&pvg->crtc);
}

/* A held adaptive-sync flip's time has come: it ends, stamped with that time. */
static enum hrtimer_restart pvg_vrr_timer_fn(struct hrtimer *timer)
{
	struct pvg_device *pvg = container_of(timer, struct pvg_device, vrr_timer);
	unsigned long flags;

	spin_lock_irqsave(&pvg->drm.event_lock, flags);
	if (pvg->vrr_holding)
		pvg_flip_end_at(pvg, hrtimer_get_expires(timer));
	spin_unlock_irqrestore(&pvg->drm.event_lock, flags);
	return HRTIMER_NORESTART;
}

/*
 * The device's word for an adaptive-sync flip, with vrr_floor=1: it ends now,
 * stamped now, or, sooner than one frame time after the last flip ended, at
 * that time. Until then later words are not this flip's. The caller holds the
 * event lock.
 */
static void pvg_vrr_shown(struct pvg_device *pvg)
{
	ktime_t now = ktime_get();
	ktime_t floor = ktime_add_ns(pvg->vrr_last_end, pvg->vrr_period_ns);

	if (ktime_before(now, floor)) {
		pvg->vrr_last_end = floor;
		pvg->vrr_holding = true;
		pvg->flip_kicked = false;
		pvg->flips.vrr_held++;
		pvg->flips.vrr_floor++;
		hrtimer_start(&pvg->vrr_timer, floor, HRTIMER_MODE_ABS);
	} else {
		pvg->vrr_last_end = now;
		pvg->flips.vrr++;
		pvg_flip_end_at(pvg, now);
	}
}

/*
 * Called by the scanout right before it tells the device of a frame,
 * after it has cleared away what the device said of earlier frames.
 */
void pvg_kms_frame_kicked(struct pvg_device *pvg)
{
	unsigned long flags;

	spin_lock_irqsave(&pvg->drm.event_lock, flags);
	/* A frame with no event of its own (a cursor's commit) leaves a held flip held. */
	if (pvg->flip_event && !pvg->vrr_holding) {
		struct drm_vblank_crtc *vblank = drm_crtc_vblank_crtc(&pvg->crtc);
		ktime_t tick;
		u64 seq = drm_crtc_vblank_count_and_time(&pvg->crtc, &tick);
		s64 since = ktime_us_delta(ktime_get(), tick);

		pvg->flip_kicked = true;
		pvg->flip_kick_seq = drm_crtc_accurate_vblank_count(&pvg->crtc);
		/*
		 * Just after a tick no flip has used: taken there. The word then
		 * finds the count past the kick's and ends the flip at once,
		 * stamped with that tick.
		 */
		if (flip == PVG_FLIP_SHOWN_PACED && !pvg->flip_vrr && !pvg->flip_async &&
		    flip_grace_us && pvg->flip_kick_seq == seq && seq > pvg->flip_end_seq &&
		    since >= 0 && since <= min_t(s64, flip_grace_us, vblank->framedur_ns / 4000)) {
			pvg->flip_kick_seq = seq - 1;
			pvg->flips.late_kick++;
		}
		mod_timer(&pvg->flip_timer, jiffies + PVG_FLIP_TIMEOUT);
	}
	spin_unlock_irqrestore(&pvg->drm.event_lock, flags);
}

/* Called when the device has said that it has shown a frame. */
void pvg_kms_frame_shown(struct pvg_device *pvg)
{
	unsigned long flags;

	spin_lock_irqsave(&pvg->drm.event_lock, flags);
	if (pvg->flip_event && pvg->flip_kicked) {
		bool hold = flip == PVG_FLIP_SHOWN_PACED;

		pvg->flips.by_irq++;
		if (pvg->flip_async) {
			pvg_flip_end(pvg, false);
			spin_unlock_irqrestore(&pvg->drm.event_lock, flags);
			return;
		}
		if (pvg->flip_vrr && vrr_floor) {
			pvg_vrr_shown(pvg);
			spin_unlock_irqrestore(&pvg->drm.event_lock, flags);
			return;
		}
		if (pvg->flip_vrr) {
			/*
			 * Adaptive sync has no tick to latch to: the flip ends at
			 * the word, unless that is sooner than one frame time
			 * after the last one.
			 */
			ktime_t now = ktime_get();

			hold = ktime_before(now, ktime_add_ns(pvg->vrr_last_end,
							      pvg->vrr_period_ns));
			if (hold) {
				ktime_t tick;

				/* It goes out at the next tick: one frame time after the last. */
				drm_crtc_vblank_count_and_time(&pvg->crtc, &tick);
				pvg->vrr_last_end = ktime_add_ns(tick, pvg->vrr_period_ns);
				pvg->flips.vrr_held++;
			} else {
				pvg->vrr_last_end = now;
				pvg->flips.vrr++;
			}
		} else if (hold &&
			   drm_crtc_accurate_vblank_count(&pvg->crtc) != pvg->flip_kick_seq) {
			/* A tick since the kick: the frame was taken there. */
			pvg->flips.word_after_tick++;
			hold = false;
		}
		pvg_flip_end(pvg, hold);
	}
	spin_unlock_irqrestore(&pvg->drm.event_lock, flags);
}

static void pvg_flip_timeout(struct timer_list *timer)
{
	struct pvg_device *pvg = timer_container_of(pvg, timer, flip_timer);
	unsigned long flags;

	spin_lock_irqsave(&pvg->drm.event_lock, flags);
	if (pvg->flip_event) {
		pvg->flips.timed_out++;
		pvg_flip_end(pvg, false);
	}
	spin_unlock_irqrestore(&pvg->drm.event_lock, flags);
}

/*
 * Takes the commit's event to end with the device's word for its frame,
 * where flip or adaptive sync asks for that word. An event left in the state goes to the vblank timer.
 */
void pvg_flip_take(struct pvg_device *pvg, struct drm_crtc_state *state)
{
	bool vrr_now = pvg_vrr_now(pvg, state);
	bool async_now = state->async_flip;

	if (flip == PVG_FLIP_TIMER && !vrr_now && !async_now)
		return;
	spin_lock_irq(&pvg->drm.event_lock);
	if (state->event && !pvg->flip_event && !drm_crtc_vblank_get(&pvg->crtc)) {
		pvg->flip_event = state->event;
		pvg->flip_kicked = false;
		pvg->flip_vrr = vrr_now && !async_now;
		pvg->flip_async = async_now;
		if (pvg->flip_vrr)
			pvg->vrr_period_ns = drm_crtc_vblank_crtc(&pvg->crtc)->framedur_ns;
		state->event = NULL;
	}
	spin_unlock_irq(&pvg->drm.event_lock);
}

/* Ends the waiting flip now, as when no frame went out for it. */
void pvg_flip_cancel(struct pvg_device *pvg)
{
	spin_lock_irq(&pvg->drm.event_lock);
	pvg_flip_end(pvg, false);
	spin_unlock_irq(&pvg->drm.event_lock);
}

/*
 * Whether a commit waits for its flip to end rather than for the vblank
 * timer's next tick: where flips end by the device's word alone, or
 * adaptive sync is on.
 */
bool pvg_flip_commit_waits(struct pvg_device *pvg, const struct drm_crtc_state *state)
{
	return flip == PVG_FLIP_SHOWN || pvg_vrr_now(pvg, state) || state->async_flip;
}

/* With vrr on, the connector says it can do adaptive sync. Before the device is registered. */
int pvg_flip_offer_vrr(struct pvg_device *pvg)
{
	int ret;

	if (!vrr)
		return 0;
	ret = drm_connector_attach_vrr_capable_property(&pvg->connector);
	if (ret)
		return ret;
	drm_connector_set_vrr_capable_property(&pvg->connector, true);
	return 0;
}

void pvg_flip_init(struct pvg_device *pvg)
{
	timer_setup(&pvg->flip_timer, pvg_flip_timeout, 0);
	hrtimer_setup(&pvg->vrr_timer, pvg_vrr_timer_fn, CLOCK_MONOTONIC, HRTIMER_MODE_ABS);
}

void pvg_flip_exit(struct pvg_device *pvg)
{
	timer_delete_sync(&pvg->flip_timer);
	hrtimer_cancel(&pvg->vrr_timer);
	pvg_flip_cancel(pvg);
}
