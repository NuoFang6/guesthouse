// SPDX-License-Identifier: GPL-2.0
/* The virtual connector changes its preferred mode when the host window changes size. */

#include <drm/drm_drv.h>
#include <drm/drm_modes.h>
#include <drm/drm_print.h>
#include <drm/drm_probe_helper.h>

#include "pvg.h"

/* Weston 14 retains its output until the connector disappears. Give the
 * compositor a connected mode update first. Only pulse the connector if it
 * still displays a different mode after the grace period. */
static bool replug = true;
module_param(replug, bool, 0644);
MODULE_PARM_DESC(replug, "Reconnect a display that did not adopt the preferred mode (default: on)");

#define PVG_MODE_GRACE_MS	1000
/* After a probe has seen the connector gone, and if nobody probes. */
#define PVG_BACK_AFTER_PROBE_MS	100
#define PVG_BACK_AT_LATEST_MS	1000

/* Called with the connector being probed. Only a disconnect observed by the
 * compositor can lead to its removing the output. */
enum drm_connector_status pvg_hotplug_detect(struct drm_connector *connector, bool force)
{
	struct pvg_device *pvg = to_pvg(connector->dev);
	struct pvg_scanout *scanout = &pvg->scanout;
	bool gone;

	mutex_lock(&scanout->modes_lock);
	gone = pvg->gone;
	if (gone && !pvg->gone_seen) {
		pvg->gone_seen = true;
		mutex_lock(&pvg->blank_lock);
		pvg->replug_hold = true;
		mod_delayed_work(PVG_SYSTEM_WQ, &pvg->blank_work,
				 msecs_to_jiffies(PVG_BACK_AFTER_PROBE_MS + PVG_MODE_GRACE_MS));
		mutex_unlock(&pvg->blank_lock);
		mod_delayed_work(PVG_SYSTEM_WQ, &pvg->back_work,
				 msecs_to_jiffies(PVG_BACK_AFTER_PROBE_MS));
	}
	mutex_unlock(&scanout->modes_lock);
	return gone ? connector_status_disconnected : connector_status_connected;
}

static void pvg_connector_back(struct work_struct *work)
{
	struct pvg_device *pvg = container_of(to_delayed_work(work), struct pvg_device, back_work);
	struct pvg_scanout *scanout = &pvg->scanout;
	struct pvg_mode mode;
	bool was_gone;

	mutex_lock(&scanout->modes_lock);
	was_gone = pvg->gone;
	WRITE_ONCE(pvg->gone, false);
	mode = pvg->preferred;
	mutex_unlock(&scanout->modes_lock);
	if (!was_gone || !READ_ONCE(pvg->kms))
		return;
	drm_info(&pvg->drm, "the connector is back, %ux%u preferred\n", mode.width, mode.height);
	drm_kms_helper_hotplug_event(&pvg->drm);
}

/*
 * A mode list is taken once it has stayed the same for pvg.settle_ms: the
 * host's window may pass through sizes, and a compositor that made its output
 * again for each would lose what it was doing for nothing. QEMU's Cocoa
 * window once told 5120x2880 for about a second and then its old size again,
 * so the wait is longer than that. A list that ends as the one taken before
 * is not told at all.
 */
static unsigned int settle_ms = 1500;
module_param(settle_ms, uint, 0644);
MODULE_PARM_DESC(settle_ms, "How long a new mode list from the host has to stay before it is taken, in ms (default: 1500)");

/* The device has handed over a new mode list. */
void pvg_kms_modes_changed(struct pvg_device *pvg)
{
	if (!READ_ONCE(pvg->kms))
		return;
	mod_delayed_work(PVG_SYSTEM_WQ, &pvg->settle_work, msecs_to_jiffies(READ_ONCE(settle_ms)));
}

static bool same_mode(const struct pvg_mode *a, const struct pvg_mode *b)
{
	return a->width == b->width && a->height == b->height &&
	       (a->refresh ?: 60) == (b->refresh ?: 60);
}

static void pvg_kms_settled(struct work_struct *work)
{
	struct pvg_device *pvg = container_of(to_delayed_work(work), struct pvg_device, settle_work);
	struct pvg_scanout *scanout = &pvg->scanout;
	bool changed;

	mutex_lock(&scanout->modes_lock);
	changed = scanout->mode_count != pvg->settled_count ||
		  memcmp(scanout->modes, pvg->settled, scanout->mode_count * sizeof(scanout->modes[0]));
	if (READ_ONCE(pvg->kms) && changed && scanout->mode_count) {
		if (!same_mode(&pvg->preferred, &scanout->modes[0]) && READ_ONCE(replug)) {
			unsigned long grace = msecs_to_jiffies(PVG_MODE_GRACE_MS);

			pvg->replug_after = jiffies + grace;
			mod_delayed_work(PVG_SYSTEM_WQ, &pvg->replug_work, grace);
		}
		pvg->preferred = scanout->modes[0];
	}
	memcpy(pvg->settled, scanout->modes, sizeof(pvg->settled));
	pvg->settled_count = scanout->mode_count;
	mutex_unlock(&scanout->modes_lock);
	if (changed && READ_ONCE(pvg->kms))
		drm_kms_helper_hotplug_event(&pvg->drm);
}

/* Check the current host request and the committed CRTC state together. A
 * queued modeset already accepted by the compositor needs no disconnect. */
static void pvg_replug(struct work_struct *work)
{
	struct pvg_device *pvg = container_of(to_delayed_work(work), struct pvg_device, replug_work);
	struct pvg_scanout *scanout = &pvg->scanout;
	const struct drm_crtc_state *state;
	bool pulse = false;

	drm_modeset_lock(&pvg->crtc.mutex, NULL);
	state = pvg->crtc.state;
	mutex_lock(&scanout->modes_lock);
	if (!READ_ONCE(pvg->kms) || !READ_ONCE(replug) || !READ_ONCE(pvg->drm.master) ||
	    pvg->gone || !scanout->mode_count || time_before(jiffies, pvg->replug_after) ||
	    !state || !state->active)
		goto out;
	if (!same_mode(&pvg->preferred, &scanout->modes[0])) {
		/* If the intermediate request returns to the settled one before
		 * settle_work runs, that work has no change to announce. */
		mod_delayed_work(PVG_SYSTEM_WQ, &pvg->replug_work,
				 msecs_to_jiffies(READ_ONCE(settle_ms)) + msecs_to_jiffies(PVG_MODE_GRACE_MS));
	} else {
		const struct pvg_mode active = {
			.width = state->mode.hdisplay,
			.height = state->mode.vdisplay,
			.refresh = drm_mode_vrefresh(&state->mode),
		};

		if (!same_mode(&pvg->preferred, &active)) {
			WRITE_ONCE(pvg->gone, true);
			pvg->gone_seen = false;
			pulse = true;
			mod_delayed_work(PVG_SYSTEM_WQ, &pvg->back_work,
					 msecs_to_jiffies(PVG_BACK_AT_LATEST_MS));
		}
	}
out:
	mutex_unlock(&scanout->modes_lock);
	drm_modeset_unlock(&pvg->crtc.mutex);
	if (pulse)
		drm_kms_helper_hotplug_event(&pvg->drm);
}

/* A compositor removing a connector detaches the CRTC altogether. DPMS
 * leaves it enabled but inactive and must blank immediately. */
bool pvg_hotplug_defer_blank(struct pvg_device *pvg, bool enabled)
{
	bool defer;

	mutex_lock(&pvg->blank_lock);
	defer = !enabled && pvg->replug_hold && READ_ONCE(pvg->kms);
	if (enabled)
		pvg->replug_hold = false;
	pvg->blank_pending = defer;
	mutex_unlock(&pvg->blank_lock);
	return defer;
}

int pvg_hotplug_enable(struct pvg_device *pvg, const struct pvg_mode *mode)
{
	int ret;

	mutex_lock(&pvg->blank_lock);
	ret = pvg->scanout.ops->enable(pvg, mode);
	if (!ret) {
		pvg->blank_pending = false;
		/* While a probe still sees the synthetic disconnect, another
		 * commit might enable just before that output gets detached. */
		if (!READ_ONCE(pvg->gone))
			pvg->replug_hold = false;
	}
	mutex_unlock(&pvg->blank_lock);
	return ret;
}

/* A compositor that leaves the output disabled must still get a black
 * picture. Serialize the delayed blank with the next CRTC enable. */
static void pvg_end_replug(struct work_struct *work)
{
	struct pvg_device *pvg = container_of(to_delayed_work(work), struct pvg_device, blank_work);
	int idx;

	mutex_lock(&pvg->blank_lock);
	if (delayed_work_pending(&pvg->blank_work))
		goto out;
	pvg->replug_hold = false;
	if (pvg->blank_pending && drm_dev_enter(&pvg->drm, &idx)) {
		pvg->scanout.ops->disable(pvg);
		drm_dev_exit(idx);
	}
	pvg->blank_pending = false;
out:
	mutex_unlock(&pvg->blank_lock);
}

void pvg_hotplug_init(struct pvg_device *pvg)
{
	mutex_init(&pvg->blank_lock);
	INIT_DELAYED_WORK(&pvg->settle_work, pvg_kms_settled);
	INIT_DELAYED_WORK(&pvg->replug_work, pvg_replug);
	INIT_DELAYED_WORK(&pvg->back_work, pvg_connector_back);
	INIT_DELAYED_WORK(&pvg->blank_work, pvg_end_replug);
}

void pvg_hotplug_fini(struct pvg_device *pvg)
{
	disable_delayed_work_sync(&pvg->settle_work);
	disable_delayed_work_sync(&pvg->replug_work);
	disable_delayed_work_sync(&pvg->back_work);
	disable_delayed_work_sync(&pvg->blank_work);
}
