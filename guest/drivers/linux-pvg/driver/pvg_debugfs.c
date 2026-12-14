// SPDX-License-Identifier: GPL-2.0
/*
 * What the driver says of itself to the guest's shell.
 *
 * Under /sys/kernel/debug/pvg/<device>/:
 *
 *   counts    how flips ended and how frames reached the device
 *   kosm      Kosmodrom: the helper, its contexts, the display, the surfaces
 *   info      the module and the device, a name: value a line
 *   events    the last notable things, oldest first, codes as in pvg_events.h
 *             (the formats are in the README)
 */

#include <linux/debugfs.h>
#include <linux/seq_file.h>

#include "pvg.h"

static struct dentry *pvg_debugfs_root;

static int pvg_counts_show(struct seq_file *m, void *unused)
{
	struct pvg_device *pvg = m->private;

	seq_printf(m, "flips: by the interrupt %llu, timed out %llu, by the timer %llu, word after the tick %llu, kicked late %llu\n",
		   pvg->flips.by_irq, pvg->flips.timed_out, pvg->flips.by_timer,
		   pvg->flips.word_after_tick, pvg->flips.late_kick);
	/* The last two numbers stay the word's and the held ones, as scripts read them. */
	seq_printf(m, "flips.vrr: held to the floor, not a tick %llu; at the device's word %llu, held %llu\n",
		   pvg->flips.vrr_floor, pvg->flips.vrr, pvg->flips.vrr_held);
	seq_printf(m, "frames: copied %llu, shown from the buffer %llu, of them with a write not done %llu\n",
		   pvg->frames.copied, pvg->frames.direct, pvg->frames.undrawn);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(pvg_counts);

static int pvg_kosm_file_show(struct seq_file *m, void *unused)
{
	pvg_kosm_show(m, m->private);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(pvg_kosm_file);

static int pvg_info_show(struct seq_file *m, void *unused)
{
	struct pvg_device *pvg = m->private;
	struct pvg_mode preferred, shown = pvg->shown;
	unsigned int modes;
	bool gone;
	u64 events;

	seq_printf(m, "version: %s\n", PVG_VERSION);
	seq_printf(m, "source: %s\n", PVG_SOURCE);
	seq_printf(m, "uapi: %u\n", PVG_UAPI_VERSION);
	seq_printf(m, "events_kept: %u\n", PVG_EVENTS);
	spin_lock_irq(&pvg->events_lock);
	events = pvg->events_seq;
	spin_unlock_irq(&pvg->events_lock);
	seq_printf(m, "events: %llu\n", events);
	seq_printf(m, "vectors: %u\n", pvg->vectors);
	seq_printf(m, "kms: %u\n", pvg->kms);
	seq_printf(m, "firmware: %u\n", READ_ONCE(pvg->firmware));
	/* The modes' lock is there once the display is, see pvg_kms_init(). */
	modes = 0;
	preferred = (struct pvg_mode){};
	gone = false;
	if (READ_ONCE(pvg->kms)) {
		mutex_lock(&pvg->scanout.modes_lock);
		modes = pvg->scanout.mode_count;
		preferred = pvg->preferred;
		gone = pvg->gone;
		mutex_unlock(&pvg->scanout.modes_lock);
	}
	seq_printf(m, "modes: %u\n", modes);
	seq_printf(m, "preferred: %ux%u\n", preferred.width, preferred.height);
	seq_printf(m, "shown: %ux%u\n", shown.width, shown.height);
	seq_printf(m, "connector: %s\n", gone ? "gone" : "there");
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(pvg_info);

static int pvg_events_file_show(struct seq_file *m, void *unused)
{
	pvg_events_show(m, m->private);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(pvg_events_file);

void pvg_debugfs_init(struct pvg_device *pvg)
{
	pvg->debugfs = debugfs_create_dir(pci_name(pvg->pdev), pvg_debugfs_root);
	debugfs_create_file("counts", 0400, pvg->debugfs, pvg, &pvg_counts_fops);
	debugfs_create_file("kosm", 0400, pvg->debugfs, pvg, &pvg_kosm_file_fops);
	debugfs_create_file("info", 0400, pvg->debugfs, pvg, &pvg_info_fops);
	debugfs_create_file("events", 0400, pvg->debugfs, pvg, &pvg_events_file_fops);
}

void pvg_debugfs_exit(struct pvg_device *pvg)
{
	debugfs_remove_recursive(pvg->debugfs);
}

void pvg_debugfs_register(void)
{
	pvg_debugfs_root = debugfs_create_dir(KBUILD_MODNAME, NULL);
}

void pvg_debugfs_unregister(void)
{
	debugfs_remove(pvg_debugfs_root);
}
