// SPDX-License-Identifier: GPL-2.0
/*
 * Kosmodrom's display (PROTOCOL.md section 7, protocols 1.7 and 1.8): what
 * the display has to say goes to the Mac's helper as records in the kernel
 * ring. A record is a write into memory the helper reads, with the doorbell
 * only when the helper sleeps, and what comes back is a word in the kernel
 * block with vector 2.
 *
 * All of the display goes this way: every frame whatever its surface and
 * size (K_SHOW), the cursor (K_CURSOR) and the mode list, which is read from
 * the kernel block. The helper is told that the display is its own with
 * K_DISPLAY once the display is up. A frame the helper did not show, or
 * that found no room in the ring, is followed by the next as a record again.
 *
 * What the kernel reads of what the helper writes: shown_seq, compared for
 * equality with the last seq sent; show_refused, compared with the count
 * last seen; and the mode list, of which every number is checked before it
 * is used. None is an index or a size of the kernel's own memory.
 */

#include <linux/delay.h>
#include <linux/io.h>
#include <linux/mm.h>
#include <linux/mutex.h>
#include <linux/seq_file.h>
#include <linux/workqueue.h>

#include "pvg_kosm.h"
#include "kosm_cursor.h"

static_assert(PVG_CURSOR_MAX_SIDE == KOSM_CURSOR_MOST_SIDE);

/* Whether the helper is to be all of the display now. */
static bool kosm_display_wants_all(struct pvg_kosm *kosm)
{
	return kosm && kosm->display && kosm->display_all && !kosm_helper_gone(kosm);
}

/*
 * Whether the display is all Kosmodrom's: the helper can and has been told.
 * The cursor and the mode list ask.
 */
bool pvg_kosm_display_all(struct pvg_device *pvg)
{
	struct pvg_kosm *kosm = pvg->kosm;

	return kosm_display_wants_all(kosm) && READ_ONCE(kosm->taken);
}

/*
 * Tells the helper whether the display is its own, if that is not what it
 * was last told; a display that is going down (up false) is not. Taken, the
 * mode list is the kernel block's: it is read at once, since the helper may
 * have written it before anyone here looked. The caller holds display_lock.
 */
static void kosm_display_tell(struct pvg_device *pvg, bool up)
{
	struct pvg_kosm *kosm = pvg->kosm;
	struct kosm_k_display record = {
		.hdr = KOSM_HDR(KOSM_OP_K_DISPLAY, KOSM_WORDS(struct kosm_k_display), 0),
	};
	bool take;

	lockdep_assert_held(&kosm->display_lock);
	if (!kosm->display_all || kosm_helper_gone(kosm))
		return;
	take = up && kosm_display_wants_all(kosm);
	if (take == kosm->taken)
		return;
	record.take = take;
	if (kosm_kring_put(kosm, &record, sizeof(record), NULL))
		return;
	WRITE_ONCE(kosm->taken, take);
	dev_info(&pvg->pdev->dev, "kosm: the display is %s\n",
		 take ? "Kosmodrom's: frames, cursor and modes" : "let go of");
	if (take)
		schedule_work(&kosm->modes_work);
}

/* The display is up. */
void pvg_kosm_display_attach(struct pvg_device *pvg)
{
	struct pvg_kosm *kosm = pvg->kosm;

	if (!kosm)
		return;
	mutex_lock(&kosm->display_lock);
	kosm->display_up = true;
	kosm_display_tell(pvg, true);
	mutex_unlock(&kosm->display_lock);
}

void pvg_kosm_display_detach(struct pvg_device *pvg)
{
	struct pvg_kosm *kosm = pvg->kosm;

	if (!kosm)
		return;
	mutex_lock(&kosm->display_lock);
	if (kosm->display_up) {
		kosm_display_tell(pvg, false);
		kosm->display_up = false;
	}
	mutex_unlock(&kosm->display_lock);
}

/*
 * Tells the helper to show the surface, which has its id. Calls
 * pvg_kms_frame_kicked() first. An error means nothing was sent: the helper
 * cannot or has gone, or the ring had no room. A frame the helper did not
 * show is counted and followed by the next as a record again.
 */
int pvg_kosm_display_show(struct pvg_device *pvg, struct pvg_surface *surface,
			  const struct pvg_show_wait *wait)
{
	struct pvg_kosm *kosm = pvg->kosm;
	struct kosm_k_show_wait record = {
		.show = {
			.mapping_id = surface->id,
			.width = surface->width,
			.height = surface->height,
			.pitch = surface->pitch,
			.format = surface->format,
		},
	};
	bool use_wait;
	u32 bytes;
	u64 refused, seq;
	int ret;

	if (!kosm || !kosm->display)
		return -EOPNOTSUPP;
	if (kosm_helper_gone(kosm))
		return -ENODEV;
	refused = READ_ONCE(kosm->kb->show_refused);
	if (refused != kosm->show_refused) {
		kosm->show_refused = refused;
		kosm->shows_refused++;
	}

	use_wait = wait && wait->commit_no && READ_ONCE(kosm->show_wait) &&
		   wait->epoch == READ_ONCE(kosm->helper_epoch);
	seq = kosm->show_seq + 1;
	record.show.seq = kosm_u64_make(seq);
	if (use_wait) {
		record.show.hdr = KOSM_HDR(KOSM_OP_K_SHOW,
					   KOSM_WORDS(struct kosm_k_show_wait),
					   KOSM_SHOW_WAIT_COMMIT);
		record.wait_ctx = wait->ctx_index;
		record.wait_queue = wait->queue;
		record.wait_commit_no = kosm_u64_make(wait->commit_no);
		record.wait_open_serial = wait->open_serial;
		record.pad = 0;
		bytes = sizeof(record);
	} else {
		record.show.hdr = KOSM_HDR(KOSM_OP_K_SHOW,
					   KOSM_WORDS(struct kosm_k_show), 0);
		bytes = sizeof(record.show);
	}
	/* Before the record: the answer is compared with it. */
	WRITE_ONCE(kosm->show_seq, seq);
	pvg_kms_frame_kicked(pvg);
	if (use_wait) {
		ret = kosm_kring_put_for(kosm, wait->epoch, &record, bytes, NULL);
		if (ret == -ENODEV && !kosm_helper_gone(kosm)) {
			/* Helper restarted across our check: fall back to the
			 * base K_SHOW record so we never send SHOW_WAIT to a
			 * new helper that might not advertise it. */
			use_wait = false;
			record.show.hdr = KOSM_HDR(KOSM_OP_K_SHOW,
						   KOSM_WORDS(struct kosm_k_show), 0);
			ret = kosm_kring_put(kosm, &record.show,
					     sizeof(record.show), NULL);
		}
	} else {
		ret = kosm_kring_put(kosm, &record.show, sizeof(record.show), NULL);
	}
	if (ret) {
		kosm->shows_failed++;
		return ret;
	}
	kosm->shows++;
	if (use_wait)
		kosm->shows_wait++;
	return 0;
}

/*
 * The cursor, while the display is Kosmodrom's: where its hot spot is,
 * whether it shows, and with pixels its new picture, copied into the page
 * the helper reads it from. An error means the helper was not told.
 */
int pvg_kosm_display_cursor(struct pvg_device *pvg, bool shown, s32 x, s32 y,
			    const void *pixels, unsigned int pitch, u32 width,
			    u32 height, u32 hot_x, u32 hot_y)
{
	struct pvg_kosm *kosm = pvg->kosm;
	struct kosm_k_cursor record = kosm_cursor_record(shown, x, y);
	int ret;

	if (!pvg_kosm_display_all(pvg) || !kosm->cursor_page)
		return -EOPNOTSUPP;
	mutex_lock(&kosm->cursor_lock);
	if (pixels) {
		u8 *glyph = page_address(kosm->cursor_page);
		u32 stride = width * 4, i;

		if (!kosm_cursor_set_glyph(&record, width, height, hot_x, hot_y,
					   page_to_phys(kosm->cursor_page))) {
			mutex_unlock(&kosm->cursor_lock);
			return -EINVAL;
		}
		/* The rows lie one behind the other with no gap. */
		for (i = 0; i < height; i++)
			memcpy(glyph + i * stride, pixels + i * pitch, stride);
		kosm->cursor_glyphs++;
	}
	ret = kosm_kring_put(kosm, &record, sizeof(record), NULL);
	if (!ret)
		kosm->cursor_records++;
	mutex_unlock(&kosm->cursor_lock);
	return ret;
}

/*
 * The helper's mode list in the kernel block, while the display is
 * Kosmodrom's: read under its seq, every mode checked, and handed to the DRM
 * side. A list of no usable mode changes nothing.
 */
static void kosm_display_modes_work(struct work_struct *work)
{
	struct pvg_kosm *kosm = container_of(work, struct pvg_kosm, modes_work);
	struct pvg_device *pvg = kosm->pvg;
	struct pvg_scanout *scanout = &pvg->scanout;
	struct pvg_mode modes[KOSM_MODES_MOST];
	unsigned int tries, count, i, taken = 0;
	u32 seq;

	if (!pvg_kosm_display_all(pvg))
		return;
	for (tries = 0; ; tries++) {
		seq = smp_load_acquire(&kosm->kb->modes_seq);
		if (!seq || seq == kosm->modes_seq)
			return;
		count = min(READ_ONCE(kosm->kb->modes_count), KOSM_MODES_MOST);
		taken = 0;
		for (i = 0; i < count; i++) {
			u64 word = READ_ONCE(kosm->kb->modes[i]);
			struct pvg_mode mode = {
				.width = word & 0xffff,
				.height = word >> 16 & 0xffff,
				.refresh = word >> 32 & 0xffff,
			};

			if (!mode.width || !mode.height || mode.width > PVG_MAX_SIDE ||
			    mode.height > PVG_MAX_SIDE || mode.refresh > 1000)
				continue;
			modes[taken++] = mode;
		}
		if (!(seq & 1) && smp_load_acquire(&kosm->kb->modes_seq) == seq)
			break;
		/* Being written: the helper raises the vector when it is done. */
		if (tries >= 3)
			return;
		usleep_range(100, 200);
	}
	kosm->modes_seq = seq;
	if (!taken)
		return;
	mutex_lock(&scanout->modes_lock);
	memcpy(scanout->modes, modes, taken * sizeof(modes[0]));
	scanout->mode_count = taken;
	mutex_unlock(&scanout->modes_lock);
	kosm->mode_lists++;
	dev_info(&pvg->pdev->dev, "kosm: mode list %u has %u modes, the first %ux%u at %u Hz\n",
		 seq / 2, taken, modes[0].width, modes[0].height, modes[0].refresh);
	pvg_kms_modes_changed(pvg);
}

/*
 * Vector 2: the helper's answer to the last record ends the flip that waits
 * for it. An answer to an older record is
 * nobody's: its flip was ended by a later frame's kick or by the time limit.
 * A mode list that is not the one last read is read by the work.
 */
void pvg_kosm_display_irq(struct pvg_kosm *kosm)
{
	u64 shown;

	if (!kosm->display)
		return;
	if (kosm->display_all && READ_ONCE(kosm->taken) &&
	    READ_ONCE(kosm->kb->modes_seq) != READ_ONCE(kosm->modes_seq))
		schedule_work(&kosm->modes_work);
	shown = READ_ONCE(kosm->kb->shown_seq);
	if (shown == kosm->show_done || shown != READ_ONCE(kosm->show_seq))
		return;
	kosm->show_done = shown;
	kosm->shown++;
	pvg_kms_frame_shown(kosm->pvg);
}

/*
 * Another helper has taken the place of the one that had the display
 * (kosm_restart, which holds the kernel ring): it has been told and has
 * answered nothing yet.
 */
void pvg_kosm_display_reset(struct pvg_kosm *kosm)
{
	WRITE_ONCE(kosm->taken, false);
	WRITE_ONCE(kosm->show_seq, 0);
	kosm->show_done = 0;
	kosm->show_refused = 0;
	WRITE_ONCE(kosm->modes_seq, 0);
}

/*
 * And is told whose the display is, which brings its mode list, and shown
 * the frame that was shown last: the picture is there again before the
 * compositor draws its next.
 */
void pvg_kosm_display_again(struct pvg_kosm *kosm)
{
	struct pvg_device *pvg = kosm->pvg;

	mutex_lock(&kosm->display_lock);
	if (kosm->display_up)
		kosm_display_tell(pvg, true);
	mutex_unlock(&kosm->display_lock);
	pvg_kosm_scanout_again(pvg);
}

/* At probe, once the helper has said what it can. */
void pvg_kosm_display_init(struct pvg_kosm *kosm)
{
	u32 features = READ_ONCE(kosm->dev->caps.features);

	mutex_init(&kosm->display_lock);
	mutex_init(&kosm->cursor_lock);
	INIT_WORK(&kosm->modes_work, kosm_display_modes_work);
	kosm->display = features & KOSM_FEATURE_DISPLAY;
	kosm->display_all = kosm->display && (features & KOSM_FEATURE_DISPLAY_ALL);
	kosm->show_wait = kosm->display && (features & KOSM_FEATURE_SHOW_WAIT);
	kosm->show_refused = READ_ONCE(kosm->kb->show_refused);
	/* The largest picture of the cursor. Without the page there is no cursor. */
	if (kosm->display_all)
		kosm->cursor_page = pvg_alloc_pages(KOSM_CURSOR_MOST_SIDE *
						    KOSM_CURSOR_MOST_SIDE * 4);
}

void pvg_kosm_display_exit(struct pvg_kosm *kosm)
{
	cancel_work_sync(&kosm->modes_work);
	/* The helper may still read the cursor's page: it is kept, as the blocks are. */
}

/* debugfs' lines (the file kosm). */
void pvg_kosm_display_debug(struct seq_file *m, struct pvg_kosm *kosm)
{
	seq_printf(m, "kosm: display %s (the helper %s, show_wait %s), shows %llu (gpu-wait %llu) answered %llu, not sent %llu, refused by the helper %llu, seq %llu answered to %llu\n",
		   kosm->display ? "on" : "off",
		   kosm->display_all ? "can be all of it" : kosm->display ? "can" : "cannot",
		   READ_ONCE(kosm->show_wait) ? "on" : "off",
		   kosm->shows, kosm->shows_wait, kosm->shown, kosm->shows_failed,
		   kosm->shows_refused,
		   READ_ONCE(kosm->show_seq), READ_ONCE(kosm->kb->shown_seq));
	seq_printf(m, "kosm: display all %s: cursor records %llu with a picture %llu, mode lists read %llu (seq %u, the helper's %u)\n",
		   READ_ONCE(kosm->taken) ? "taken" : "not taken",
		   kosm->cursor_records, kosm->cursor_glyphs,
		   kosm->mode_lists, kosm->modes_seq, READ_ONCE(kosm->kb->modes_seq));
}
