// SPDX-License-Identifier: GPL-2.0
/*
 * Kosm-Bus v1.0 paravirtual input driver (kosm_input.ko).
 *
 * Consumes fixed 16-byte binary input events directly from the Normal
 * Write-Back cacheable BAR 4 SPSC ring (offset 0, 64 KiB) in hardirq
 * context on MSI-X vector 4, injecting keyboard, relative mouse, and
 * direct absolute tablet events straight into the Linux input subsystem.
 */

#include <linux/auxiliary_bus.h>
#include <linux/bitops.h>
#include <linux/compiler.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/input.h>
#include <linux/interrupt.h>
#include <linux/kernel.h>
#include <linux/log2.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/types.h>
#include <linux/workqueue.h>
#include <asm/barrier.h>

#include "kosm_bus.h"

#define KOSM_INPUT_MAX_WHEEL_STEP  64
#define KOSM_INPUT_HI_RES_PER_STEP 120
#define KOSM_INPUT_MAX_IRQ_PASSES  16u
#define KOSM_INPUT_MAX_IRQ_EVENTS  4096u

struct kosm_input_dev {
	struct device *dev;
	struct kosm_bus_dev *bus;
	struct kosm_ring_hdr *hdr;
	const struct kosm_input_event *entries;

	u32 capacity;
	u32 mask;
	u64 tail;

	int irq;
	bool active_mouse;
	bool dirty_kbd;
	bool dirty_mouse;
	bool dirty_tablet;
	bool removing;

	struct input_dev *kbd;
	struct input_dev *mouse;
	struct input_dev *tablet;

	spinlock_t drain_lock;
	struct work_struct drain_work;
};

static inline u32 *kosm_input_svc_u32(struct kosm_ring_hdr *hdr, u32 off)
{
	return (u32 *)(hdr->svc_state + off);
}

static void kosm_input_sync_dirty(struct kosm_input_dev *ki)
{
	if (ki->dirty_kbd) {
		input_sync(ki->kbd);
		ki->dirty_kbd = false;
	}
	if (ki->dirty_mouse) {
		input_sync(ki->mouse);
		ki->dirty_mouse = false;
	}
	if (ki->dirty_tablet) {
		input_sync(ki->tablet);
		ki->dirty_tablet = false;
	}
}

static void kosm_input_report_wheel(struct kosm_input_dev *ki,
				    struct input_dev *ptr,
				    bool horiz, s32 notches)
{
	if (!notches)
		return;

	notches = clamp_t(s32, notches, -KOSM_INPUT_MAX_WHEEL_STEP,
			  KOSM_INPUT_MAX_WHEEL_STEP);
	if (horiz) {
		input_report_rel(ptr, REL_HWHEEL, notches);
		if (ptr == ki->mouse)
			input_report_rel(ptr, REL_HWHEEL_HI_RES,
					 notches * KOSM_INPUT_HI_RES_PER_STEP);
	} else {
		input_report_rel(ptr, REL_WHEEL, notches);
		if (ptr == ki->mouse)
			input_report_rel(ptr, REL_WHEEL_HI_RES,
					 notches * KOSM_INPUT_HI_RES_PER_STEP);
	}
}

static void kosm_input_dispatch_event(struct kosm_input_dev *ki,
				      const struct kosm_input_event *ev)
{
	struct input_dev *ptr;
	bool *dirty_ptr;

	switch (ev->kind) {
	case KOSM_INPUT_KIND_NOP:
		return;

	case KOSM_INPUT_KIND_KEY:
		if (ev->code == 0 || ev->code > KEY_MAX)
			return;
		input_report_key(ki->kbd, ev->code, ev->value != 0);
		ki->dirty_kbd = true;
		if (ev->flags & KOSM_INPUT_FLAG_SYNC) {
			input_sync(ki->kbd);
			ki->dirty_kbd = false;
		}
		return;

	case KOSM_INPUT_KIND_BTN:
		ptr = ki->active_mouse ? ki->mouse : ki->tablet;
		dirty_ptr = ki->active_mouse ? &ki->dirty_mouse : &ki->dirty_tablet;

		switch (ev->code) {
		case KOSM_INPUT_BTN_LEFT:
			input_report_key(ptr, BTN_LEFT, ev->value != 0);
			*dirty_ptr = true;
			break;
		case KOSM_INPUT_BTN_MIDDLE:
			input_report_key(ptr, BTN_MIDDLE, ev->value != 0);
			*dirty_ptr = true;
			break;
		case KOSM_INPUT_BTN_RIGHT:
			input_report_key(ptr, BTN_RIGHT, ev->value != 0);
			*dirty_ptr = true;
			break;
		case KOSM_INPUT_BTN_WHEEL_UP:
			if (ev->value != 0) {
				kosm_input_report_wheel(ki, ptr, false, 1);
				*dirty_ptr = true;
			}
			break;
		case KOSM_INPUT_BTN_WHEEL_DOWN:
			if (ev->value != 0) {
				kosm_input_report_wheel(ki, ptr, false, -1);
				*dirty_ptr = true;
			}
			break;
		case KOSM_INPUT_BTN_SIDE:
			input_report_key(ptr, BTN_SIDE, ev->value != 0);
			*dirty_ptr = true;
			break;
		case KOSM_INPUT_BTN_EXTRA:
			input_report_key(ptr, BTN_EXTRA, ev->value != 0);
			*dirty_ptr = true;
			break;
		case KOSM_INPUT_BTN_WHEEL_LEFT:
			if (ev->value != 0) {
				kosm_input_report_wheel(ki, ptr, true, -1);
				*dirty_ptr = true;
			}
			break;
		case KOSM_INPUT_BTN_WHEEL_RIGHT:
			if (ev->value != 0) {
				kosm_input_report_wheel(ki, ptr, true, 1);
				*dirty_ptr = true;
			}
			break;
		default:
			return;
		}
		if ((ev->flags & KOSM_INPUT_FLAG_SYNC) && *dirty_ptr) {
			input_sync(ptr);
			*dirty_ptr = false;
		}
		return;

	case KOSM_INPUT_KIND_REL:
		if (ev->code == KOSM_INPUT_AXIS_X)
			input_report_rel(ki->mouse, REL_X, ev->value);
		else if (ev->code == KOSM_INPUT_AXIS_Y)
			input_report_rel(ki->mouse, REL_Y, ev->value);
		else
			return;
		ki->dirty_mouse = true;
		if (ev->flags & KOSM_INPUT_FLAG_SYNC) {
			input_sync(ki->mouse);
			ki->dirty_mouse = false;
		}
		return;

	case KOSM_INPUT_KIND_ABS: {
		s32 pos = clamp_t(s32, ev->value,
				  KOSM_INPUT_ABS_MIN,
				  KOSM_INPUT_ABS_MAX);

		if (ev->code == KOSM_INPUT_AXIS_X)
			input_report_abs(ki->tablet, ABS_X, pos);
		else if (ev->code == KOSM_INPUT_AXIS_Y)
			input_report_abs(ki->tablet, ABS_Y, pos);
		else
			return;
		ki->dirty_tablet = true;
		if (ev->flags & KOSM_INPUT_FLAG_SYNC) {
			input_sync(ki->tablet);
			ki->dirty_tablet = false;
		}
		return;
	}

	case KOSM_INPUT_KIND_WHEEL:
		if (ev->code != KOSM_INPUT_WHEEL_VERTICAL &&
		    ev->code != KOSM_INPUT_WHEEL_HORIZONTAL)
			return;
		ptr = ki->active_mouse ? ki->mouse : ki->tablet;
		dirty_ptr = ki->active_mouse ? &ki->dirty_mouse : &ki->dirty_tablet;
		kosm_input_report_wheel(ki, ptr,
					ev->code == KOSM_INPUT_WHEEL_HORIZONTAL,
					ev->value);
		*dirty_ptr = true;
		if (ev->flags & KOSM_INPUT_FLAG_SYNC) {
			input_sync(ptr);
			*dirty_ptr = false;
		}
		return;

	case KOSM_INPUT_KIND_POINTER_TARGET:
		if (ki->dirty_mouse) {
			input_sync(ki->mouse);
			ki->dirty_mouse = false;
		}
		if (ki->dirty_tablet) {
			input_sync(ki->tablet);
			ki->dirty_tablet = false;
		}
		if (ev->code == KOSM_INPUT_POINTER_TABLET ||
		    ev->code == KOSM_INPUT_POINTER_MOUSE) {
			ki->active_mouse = (ev->code == KOSM_INPUT_POINTER_MOUSE);
			smp_store_release(kosm_input_svc_u32(ki->hdr,
							     KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF),
					  ev->code);
		}
		return;

	case KOSM_INPUT_KIND_SYNC:
		kosm_input_sync_dirty(ki);
		return;

	case KOSM_INPUT_KIND_REL_XY:
		input_report_rel(ki->mouse, REL_X, (s32)ev->code);
		input_report_rel(ki->mouse, REL_Y, ev->value);
		ki->dirty_mouse = true;
		if (ev->flags & KOSM_INPUT_FLAG_SYNC) {
			input_sync(ki->mouse);
			ki->dirty_mouse = false;
		}
		return;

	case KOSM_INPUT_KIND_ABS_XY:
		input_report_abs(ki->tablet, ABS_X,
				 clamp_t(s32, (s32)ev->code,
					 KOSM_INPUT_ABS_MIN,
					 KOSM_INPUT_ABS_MAX));
		input_report_abs(ki->tablet, ABS_Y,
				 clamp_t(s32, ev->value,
					 KOSM_INPUT_ABS_MIN,
					 KOSM_INPUT_ABS_MAX));
		ki->dirty_tablet = true;
		if (ev->flags & KOSM_INPUT_FLAG_SYNC) {
			input_sync(ki->tablet);
			ki->dirty_tablet = false;
		}
		return;

	default:
		return;
	}
}

/*
 * Drains queued events from BAR 4 into Linux input devices, updates tail
 * with release semantics, re-arms irq_state with a full Dekker barrier,
 * and loops if more events arrived during the re-arm window.
 */
static void kosm_input_drain(struct kosm_input_dev *ki)
{
	struct kosm_ring_hdr *hdr = ki->hdr;
	unsigned long flags;
	u32 total = 0;
	u32 pass;
	bool need_work = false;

	spin_lock_irqsave(&ki->drain_lock, flags);
	if (unlikely(READ_ONCE(ki->removing))) {
		spin_unlock_irqrestore(&ki->drain_lock, flags);
		return;
	}

	for (pass = 0; pass < KOSM_INPUT_MAX_IRQ_PASSES; pass++) {
		u64 head = smp_load_acquire(&hdr->head);
		u64 avail = head - ki->tail;
		u32 batch = 0;

		if (unlikely(avail > (u64)ki->capacity)) {
			dev_warn_ratelimited(ki->dev,
					     "ring desync (head=%llu tail=%llu cap=%u); resyncing\n",
					     head, ki->tail, ki->capacity);
			ki->tail = head;
			smp_store_release(&hdr->tail, ki->tail);
			avail = 0;
		}

		while (avail > 0 && total < KOSM_INPUT_MAX_IRQ_EVENTS) {
			struct kosm_input_event ev;
			u32 slot = (u32)(ki->tail & (u64)ki->mask);

			memcpy(&ev, &ki->entries[slot], sizeof(ev));
			ki->tail++;
			avail--;
			batch++;
			total++;

			kosm_input_dispatch_event(ki, &ev);
		}

		if (batch > 0) {
			smp_store_release(&hdr->tail, ki->tail);
			WRITE_ONCE(hdr->cons_batches,
				   READ_ONCE(hdr->cons_batches) + 1);
		}

		if (total >= KOSM_INPUT_MAX_IRQ_EVENTS) {
			need_work = true;
			break;
		}

		/* Re-arm MSI-X coalescing and Dekker re-check head */
		WRITE_ONCE(hdr->irq_state, KOSM_IRQ_ARMED);
		smp_mb();

		if (smp_load_acquire(&hdr->head) == ki->tail)
			break;
	}

	if (pass == KOSM_INPUT_MAX_IRQ_PASSES)
		need_work = true;

	spin_unlock_irqrestore(&ki->drain_lock, flags);

	if (unlikely(need_work && !READ_ONCE(ki->removing)))
		schedule_work(&ki->drain_work);
}

static void kosm_input_drain_work(struct work_struct *work)
{
	struct kosm_input_dev *ki =
		container_of(work, struct kosm_input_dev, drain_work);

	kosm_input_drain(ki);
}

static irqreturn_t kosm_input_irq(int irq, void *data)
{
	struct kosm_input_dev *ki = data;

	kosm_input_drain(ki);
	return IRQ_HANDLED;
}

static void kosm_input_on_epoch(void *ctx, u32 new_epoch)
{
	struct kosm_input_dev *ki = ctx;
	unsigned long flags;
	u64 head, hdr_tail;

	spin_lock_irqsave(&ki->drain_lock, flags);
	if (!READ_ONCE(ki->removing)) {
		head = smp_load_acquire(&ki->hdr->head);
		hdr_tail = READ_ONCE(ki->hdr->tail);
		if (head - ki->tail > (u64)ki->capacity || hdr_tail != ki->tail)
			ki->tail = (head - hdr_tail <= (u64)ki->capacity) ? hdr_tail : head;
		WRITE_ONCE(ki->hdr->epoch, new_epoch);
	}
	spin_unlock_irqrestore(&ki->drain_lock, flags);

	kosm_input_drain(ki);
}

static int kosm_input_register_devices(struct kosm_input_dev *ki)
{
	struct input_dev *kbd, *mouse, *tablet;
	unsigned int code;
	int ret;

	/* Keyboard */
	kbd = devm_input_allocate_device(ki->dev);
	if (!kbd)
		return -ENOMEM;

	kbd->name = "Kosm Bus Keyboard";
	kbd->phys = "kosm_bus/input0";
	kbd->id.bustype = BUS_VIRTUAL;
	kbd->id.vendor = KOSM_BUS_PCI_VENDOR;
	kbd->id.product = 0x0001;
	kbd->id.version = 0x0001;

	__set_bit(EV_KEY, kbd->evbit);
	__set_bit(EV_REP, kbd->evbit);
	/* Standard keyboard keys (1..255, covering META/SYSRQ/VOLUME*) */
	for (code = 1; code < BTN_MISC; code++)
		__set_bit(code, kbd->keybit);
	/* Extended keyboard keys, excluding BTN_* ranges so udev classifies as keyboard */
	for (code = KEY_OK; code < BTN_DPAD_UP; code++)
		__set_bit(code, kbd->keybit);
	for (code = BTN_DPAD_RIGHT + 1; code < BTN_TRIGGER_HAPPY1; code++)
		__set_bit(code, kbd->keybit);

	ret = input_register_device(kbd);
	if (ret)
		return ret;
	ki->kbd = kbd;

	/* Relative Mouse */
	mouse = devm_input_allocate_device(ki->dev);
	if (!mouse)
		return -ENOMEM;

	mouse->name = "Kosm Bus Mouse";
	mouse->phys = "kosm_bus/input1";
	mouse->id.bustype = BUS_VIRTUAL;
	mouse->id.vendor = KOSM_BUS_PCI_VENDOR;
	mouse->id.product = 0x0002;
	mouse->id.version = 0x0001;

	__set_bit(EV_KEY, mouse->evbit);
	__set_bit(BTN_LEFT, mouse->keybit);
	__set_bit(BTN_RIGHT, mouse->keybit);
	__set_bit(BTN_MIDDLE, mouse->keybit);
	__set_bit(BTN_SIDE, mouse->keybit);
	__set_bit(BTN_EXTRA, mouse->keybit);

	__set_bit(EV_REL, mouse->evbit);
	__set_bit(REL_X, mouse->relbit);
	__set_bit(REL_Y, mouse->relbit);
	__set_bit(REL_WHEEL, mouse->relbit);
	__set_bit(REL_HWHEEL, mouse->relbit);
	__set_bit(REL_WHEEL_HI_RES, mouse->relbit);
	__set_bit(REL_HWHEEL_HI_RES, mouse->relbit);

	ret = input_register_device(mouse);
	if (ret)
		return ret;
	ki->mouse = mouse;

	/* Absolute Direct Tablet (matching virtio-tablet) */
	tablet = devm_input_allocate_device(ki->dev);
	if (!tablet)
		return -ENOMEM;

	tablet->name = "Kosm Bus Tablet";
	tablet->phys = "kosm_bus/input2";
	tablet->id.bustype = BUS_VIRTUAL;
	tablet->id.vendor = KOSM_BUS_PCI_VENDOR;
	tablet->id.product = 0x0003;
	tablet->id.version = 0x0001;

	__set_bit(EV_KEY, tablet->evbit);
	__set_bit(BTN_LEFT, tablet->keybit);
	__set_bit(BTN_RIGHT, tablet->keybit);
	__set_bit(BTN_MIDDLE, tablet->keybit);
	__set_bit(BTN_SIDE, tablet->keybit);
	__set_bit(BTN_EXTRA, tablet->keybit);

	__set_bit(EV_ABS, tablet->evbit);
	input_set_abs_params(tablet, ABS_X, KOSM_INPUT_ABS_MIN,
			     KOSM_INPUT_ABS_MAX, 0, 0);
	input_set_abs_params(tablet, ABS_Y, KOSM_INPUT_ABS_MIN,
			     KOSM_INPUT_ABS_MAX, 0, 0);

	__set_bit(EV_REL, tablet->evbit);
	__set_bit(REL_WHEEL, tablet->relbit);
	__set_bit(REL_HWHEEL, tablet->relbit);

	__set_bit(INPUT_PROP_DIRECT, tablet->propbit);

	ret = input_register_device(tablet);
	if (ret)
		return ret;
	ki->tablet = tablet;

	return 0;
}

static int kosm_input_probe(struct auxiliary_device *auxdev,
			    const struct auxiliary_device_id *id)
{
	struct kosm_bus_aux_dev *kaux = to_kosm_bus_aux_dev(auxdev);
	struct kosm_bus_dev *bus = kaux->bus;
	struct device *dev = &auxdev->dev;
	struct kosm_input_dev *ki;
	struct kosm_ring_hdr *hdr;
	u32 magic, version, svc_id, cap, entry_size, desc_off, msix_idx;
	u64 head, tail;
	int ret, irq;

	hdr = kosm_bus_bar4_va(bus, KOSM_BUS_BAR4_INPUT_OFFSET,
			       KOSM_BUS_BAR4_INPUT_SIZE);
	if (!hdr) {
		dev_err(dev, "BAR 4 input slice (%#llx+%#llx) unavailable\n",
			KOSM_BUS_BAR4_INPUT_OFFSET, KOSM_BUS_BAR4_INPUT_SIZE);
		return -ENODEV;
	}

	magic = smp_load_acquire(&hdr->magic);
	version = READ_ONCE(hdr->version);
	svc_id = READ_ONCE(hdr->service_id);
	cap = READ_ONCE(hdr->capacity);
	entry_size = READ_ONCE(hdr->entry_size);
	desc_off = READ_ONCE(hdr->desc_offset);

	if (magic != KOSM_BUS_RING_MAGIC ||
	    version != KOSM_BUS_RING_VERSION ||
	    svc_id != KOSM_BUS_SVC_INPUT ||
	    entry_size != KOSM_INPUT_SLICE_ENTRY_SIZE ||
	    cap != KOSM_INPUT_SLICE_CAPACITY ||
	    desc_off != KOSM_INPUT_SLICE_DESC_OFFSET ||
	    !is_power_of_2(cap) ||
	    (u64)desc_off + (u64)cap * (u64)entry_size > KOSM_BUS_BAR4_INPUT_SIZE) {
		dev_err(dev,
			"invalid input ring hdr: magic=%#x ver=%u svc=%u cap=%u entry=%u desc_off=%u\n",
			magic, version, svc_id, cap, entry_size, desc_off);
		return -EINVAL;
	}

	msix_idx = kaux->desc.msix_count ? kaux->desc.msix_base : KOSM_BUS_MSIX_INPUT_BASE;
	irq = kosm_bus_irq_vector(bus, msix_idx);
	if (irq < 0) {
		dev_err(dev, "failed to resolve MSI-X vector %u: %d\n", msix_idx, irq);
		return irq;
	}

	ki = devm_kzalloc(dev, sizeof(*ki), GFP_KERNEL);
	if (!ki)
		return -ENOMEM;

	ki->dev = dev;
	ki->bus = bus;
	ki->hdr = hdr;
	ki->entries = (const struct kosm_input_event *)((const u8 *)hdr + desc_off);
	ki->capacity = cap;
	ki->mask = cap - 1u;
	ki->irq = irq;
	spin_lock_init(&ki->drain_lock);
	INIT_WORK(&ki->drain_work, kosm_input_drain_work);
	auxiliary_set_drvdata(auxdev, ki);

	head = smp_load_acquire(&hdr->head);
	tail = READ_ONCE(hdr->tail);
	if (head - tail > (u64)cap) {
		tail = head;
		smp_store_release(&hdr->tail, tail);
	}
	ki->tail = tail;

	ret = kosm_input_register_devices(ki);
	if (ret) {
		dev_err(dev, "failed to register input devices: %d\n", ret);
		return ret;
	}

	ret = kosm_bus_register_epoch_cb(bus, KOSM_BUS_SVC_INPUT,
					 kosm_input_on_epoch, ki);
	if (ret) {
		dev_err(dev, "failed to register epoch callback: %d\n", ret);
		return ret;
	}

	ret = request_irq(irq, kosm_input_irq, 0, "kosm-bus-input", ki);
	if (ret) {
		dev_err(dev, "failed to request IRQ %d (msix %u): %d\n",
			irq, msix_idx, ret);
		kosm_bus_unregister_epoch_cb(bus, KOSM_BUS_SVC_INPUT);
		return ret;
	}

	/* Advertise active keyboard/mouse/tablet capabilities in svc_state */
	smp_store_release(kosm_input_svc_u32(hdr, KOSM_INPUT_SVC_STATE_CAPS_OFF),
			  KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET |
			  KOSM_INPUT_CAP_KBD);
	smp_store_release(kosm_input_svc_u32(hdr, KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF),
			  KOSM_INPUT_POINTER_TABLET);

	/* Arm IRQ coalescing and drain any pre-queued events */
	kosm_input_drain(ki);

	dev_info(dev, "Kosm-Bus input ready (cap=%u, msix=%u, irq=%d)\n",
		 cap, msix_idx, irq);
	return 0;
}

static void kosm_input_remove(struct auxiliary_device *auxdev)
{
	struct kosm_input_dev *ki = auxiliary_get_drvdata(auxdev);

	if (!ki)
		return;

	WRITE_ONCE(ki->removing, true);
	WRITE_ONCE(ki->hdr->irq_state, KOSM_IRQ_FIRED);
	smp_mb();

	kosm_bus_unregister_epoch_cb(ki->bus, KOSM_BUS_SVC_INPUT);
	free_irq(ki->irq, ki);
	cancel_work_sync(&ki->drain_work);
}

static const struct auxiliary_device_id kosm_input_id_table[] = {
	{ .name = "kosm_bus.input" },
	{ }
};
MODULE_DEVICE_TABLE(auxiliary, kosm_input_id_table);

static struct auxiliary_driver kosm_input_driver = {
	.name     = "kosm_input",
	.id_table = kosm_input_id_table,
	.probe    = kosm_input_probe,
	.remove   = kosm_input_remove,
};

module_auxiliary_driver(kosm_input_driver);

MODULE_ALIAS("auxiliary:kosm_bus.input");
MODULE_DESCRIPTION("Kosm-Bus v1.0 paravirtual keyboard, mouse, and tablet driver");
MODULE_LICENSE("GPL");
