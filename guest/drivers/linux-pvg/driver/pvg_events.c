// SPDX-License-Identifier: GPL-2.0
/*
 * The last notable things the driver met, for debugfs' events: a ring of
 * PVG_EVENTS under a spinlock, written from wherever such a thing happens,
 * the interrupt handler too. The codes are in pvg_events.h. Each event has
 * the kernel log's clock, so that it lies beside dmesg, and the process it
 * happened in.
 */

#include <linux/math64.h>
#include <linux/sched/clock.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/string.h>

#include "pvg.h"

int pvg_events_init(struct pvg_device *pvg)
{
	BUILD_BUG_ON(PVG_EVENTS & (PVG_EVENTS - 1));
	spin_lock_init(&pvg->events_lock);
	pvg->events = devm_kcalloc(&pvg->pdev->dev, PVG_EVENTS, sizeof(*pvg->events),
				   GFP_KERNEL);
	return pvg->events ? 0 : -ENOMEM;
}

/*
 * The process's name as one word: a script splits the lines on spaces, and a
 * name may have some. COMM has room for TASK_COMM_LEN.
 */
static void pvg_current_comm(char *comm)
{
	char *at;

	strscpy_pad(comm, current->comm, TASK_COMM_LEN);
	for (at = comm; *at; at++) {
		if (*at <= ' ' || *at > '~')
			*at = '_';
	}
	if (!comm[0])
		strscpy(comm, "-", TASK_COMM_LEN);
}

void pvg_event(struct pvg_device *pvg, enum pvg_code code, s64 a, s64 b, s64 c)
{
	struct pvg_event event = {
		.time = local_clock(),
		.code = code,
		.a = a,
		.b = b,
		.c = c,
	};
	unsigned long flags;

	if (!pvg->events)
		return;
	if (in_task()) {
		event.pid = task_tgid_nr(current);
		pvg_current_comm(event.comm);
	} else {
		strscpy(event.comm, "-");
	}
	spin_lock_irqsave(&pvg->events_lock, flags);
	event.seq = pvg->events_seq++;
	pvg->events[event.seq % PVG_EVENTS] = event;
	spin_unlock_irqrestore(&pvg->events_lock, flags);
}

/* The ring is copied out under its lock and printed after, oldest first. */
void pvg_events_show(struct seq_file *m, struct pvg_device *pvg)
{
	struct pvg_event *copy;
	unsigned int count, first, i;
	u64 seq;

	seq_puts(m, "seq time pid comm code name a b c\n");
	if (!pvg->events)
		return;
	copy = kvmalloc_array(PVG_EVENTS, sizeof(*copy), GFP_KERNEL);
	if (!copy)
		return;
	spin_lock_irq(&pvg->events_lock);
	seq = pvg->events_seq;
	memcpy(copy, pvg->events, PVG_EVENTS * sizeof(*copy));
	spin_unlock_irq(&pvg->events_lock);

	count = min_t(u64, seq, PVG_EVENTS);
	first = (seq - count) % PVG_EVENTS;
	for (i = 0; i < count; i++) {
		const struct pvg_event *event = &copy[(first + i) % PVG_EVENTS];
		u32 rest;
		u64 seconds = div_u64_rem(event->time, NSEC_PER_SEC, &rest);

		seq_printf(m, "%llu %llu.%06u %d %s E%02u %s %lld %lld %lld\n",
			   event->seq, seconds, rest / 1000, event->pid, event->comm,
			   event->code, pvg_code_name(event->code), event->a, event->b, event->c);
	}
	kvfree(copy);
}
