// SPDX-License-Identifier: GPL-2.0
/*
 * Kosm-Bus v1.0 paravirtual byte-stream driver (kosm_stream.ko).
 *
 * Exposes 5 independent SPSC shared-memory byte-stream channels under
 * /dev/kosm/{agent,clipboard,drop,vdec,apps} backed directly by Normal
 * Write-Back cacheable BAR 4 memory (MEMREMAP_WB):
 *   ch 0: agent     (stream_shm +0x000000 TX 512K, +0x084000 RX 512K, MSI-X 10)
 *   ch 1: clipboard (stream_shm +0x108000 TX   1M, +0x20C000 RX   1M, MSI-X 11)
 *   ch 2: drop      (stream_shm +0x310000 TX 256K, +0x354000 RX   4M, MSI-X 12)
 *   ch 3: vdec      (vdec_shm   +0x000000 TX   2M, +0x204000 RX   1M, MSI-X 13)
 *   ch 4: apps      (stream_shm +0x758000 TX 512K, +0x7DC000 RX 512K, MSI-X 14)
 *
 * read() and write() transfer directly between userspace and the BAR 4 rings
 * via copy_to_user() / copy_from_user() in up to 1 MiB wrap-split chunks with
 * zero intermediate kernel bounce buffers.
 */

#include <linux/atomic.h>
#include <linux/auxiliary_bus.h>
#include <linux/cdev.h>
#include <linux/compiler.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/fs.h>
#include <linux/interrupt.h>
#include <linux/kernel.h>
#include <linux/kref.h>
#include <linux/log2.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/poll.h>
#include <linux/rwsem.h>
#include <linux/sched/signal.h>
#include <linux/sizes.h>
#include <linux/slab.h>
#include <linux/types.h>
#include <linux/uaccess.h>
#include <linux/wait.h>
#include <asm/barrier.h>

#include "kosm_bus.h"

#define KOSM_STREAM_MAX_CHUNK SZ_1M

struct kosm_stream_spec {
	const char *name;
	u32 ch_id;
	u64 bar4_base;
	u64 tx_rel_off;
	u32 tx_data_size;
	u64 rx_rel_off;
	u32 rx_data_size;
	u32 msix_vec;
	u32 tx_db_queue;
	u32 rx_db_queue;
};

static const struct kosm_stream_spec kosm_stream_specs[KOSM_STREAM_CH_COUNT] = {
	[KOSM_STREAM_CH_AGENT] = {
		.name         = "agent",
		.ch_id        = KOSM_STREAM_CH_AGENT,
		.bar4_base    = KOSM_BUS_BAR4_STREAM_OFFSET,
		.tx_rel_off   = KOSM_STREAM_AGENT_TX_OFFSET,
		.tx_data_size = KOSM_STREAM_AGENT_TX_DATA_SIZE,
		.rx_rel_off   = KOSM_STREAM_AGENT_RX_OFFSET,
		.rx_data_size = KOSM_STREAM_AGENT_RX_DATA_SIZE,
		.msix_vec     = KOSM_BUS_MSIX_STREAM_AGENT,
		.tx_db_queue  = KOSM_STREAM_CH_AGENT * 2u,
		.rx_db_queue  = KOSM_STREAM_CH_AGENT * 2u + 1u,
	},
	[KOSM_STREAM_CH_CLIPBOARD] = {
		.name         = "clipboard",
		.ch_id        = KOSM_STREAM_CH_CLIPBOARD,
		.bar4_base    = KOSM_BUS_BAR4_STREAM_OFFSET,
		.tx_rel_off   = KOSM_STREAM_CLIPBOARD_TX_OFFSET,
		.tx_data_size = KOSM_STREAM_CLIPBOARD_TX_DATA_SIZE,
		.rx_rel_off   = KOSM_STREAM_CLIPBOARD_RX_OFFSET,
		.rx_data_size = KOSM_STREAM_CLIPBOARD_RX_DATA_SIZE,
		.msix_vec     = KOSM_BUS_MSIX_STREAM_CLIPBOARD,
		.tx_db_queue  = KOSM_STREAM_CH_CLIPBOARD * 2u,
		.rx_db_queue  = KOSM_STREAM_CH_CLIPBOARD * 2u + 1u,
	},
	[KOSM_STREAM_CH_DROP] = {
		.name         = "drop",
		.ch_id        = KOSM_STREAM_CH_DROP,
		.bar4_base    = KOSM_BUS_BAR4_STREAM_OFFSET,
		.tx_rel_off   = KOSM_STREAM_DROP_TX_OFFSET,
		.tx_data_size = KOSM_STREAM_DROP_TX_DATA_SIZE,
		.rx_rel_off   = KOSM_STREAM_DROP_RX_OFFSET,
		.rx_data_size = KOSM_STREAM_DROP_RX_DATA_SIZE,
		.msix_vec     = KOSM_BUS_MSIX_STREAM_DROP,
		.tx_db_queue  = KOSM_STREAM_CH_DROP * 2u,
		.rx_db_queue  = KOSM_STREAM_CH_DROP * 2u + 1u,
	},
	[KOSM_STREAM_CH_VDEC] = {
		.name         = "vdec",
		.ch_id        = KOSM_STREAM_CH_VDEC,
		.bar4_base    = KOSM_BUS_BAR4_VDEC_OFFSET,
		.tx_rel_off   = KOSM_STREAM_VDEC_TX_OFFSET,
		.tx_data_size = KOSM_STREAM_VDEC_TX_DATA_SIZE,
		.rx_rel_off   = KOSM_STREAM_VDEC_RX_OFFSET,
		.rx_data_size = KOSM_STREAM_VDEC_RX_DATA_SIZE,
		.msix_vec     = KOSM_BUS_MSIX_STREAM_VDEC,
		.tx_db_queue  = KOSM_STREAM_CH_VDEC * 2u,
		.rx_db_queue  = KOSM_STREAM_CH_VDEC * 2u + 1u,
	},
	[KOSM_STREAM_CH_APPS] = {
		.name         = "apps",
		.ch_id        = KOSM_STREAM_CH_APPS,
		.bar4_base    = KOSM_BUS_BAR4_STREAM_OFFSET,
		.tx_rel_off   = KOSM_STREAM_APPS_TX_OFFSET,
		.tx_data_size = KOSM_STREAM_APPS_TX_DATA_SIZE,
		.rx_rel_off   = KOSM_STREAM_APPS_RX_OFFSET,
		.rx_data_size = KOSM_STREAM_APPS_RX_DATA_SIZE,
		.msix_vec     = KOSM_BUS_MSIX_STREAM_APPS,
		.tx_db_queue  = KOSM_STREAM_CH_APPS * 2u,
		.rx_db_queue  = KOSM_STREAM_CH_APPS * 2u + 1u,
	},
};

struct kosm_stream_dev;

struct kosm_stream_ch {
	struct kosm_stream_dev *sdev;
	struct kosm_bus_dev *bus;
	const struct kosm_stream_spec *spec;
	struct device *dev;

	struct cdev cdev;
	dev_t devt;
	bool cdev_added;
	bool dev_created;

	struct kosm_ring_hdr *tx_hdr;
	u8 *tx_data;
	u32 tx_size;
	u32 tx_mask;
	u64 tx_region_len;

	struct kosm_ring_hdr *rx_hdr;
	u8 *rx_data;
	u32 rx_size;
	u32 rx_mask;
	u64 rx_region_len;

	bool rings_ready;
	bool disconnected;
	u32 epoch;

	int irq;
	bool irq_requested;
	char irq_name[32];

	atomic_t opened;
	struct mutex rx_lock;
	struct mutex tx_lock;
	struct rw_semaphore io_sem;
	wait_queue_head_t rx_wq;
	wait_queue_head_t tx_wq;
};

struct kosm_stream_dev {
	struct kref kref;
	struct device *aux_dev;
	struct kosm_bus_dev *bus;
	struct kosm_stream_ch channels[KOSM_STREAM_CH_COUNT];
};

static dev_t kosm_stream_devt;
static struct class *kosm_stream_class;
static atomic_t kosm_stream_bound = ATOMIC_INIT(0);

static inline u32 *kosm_stream_svc_u32(struct kosm_ring_hdr *hdr, u32 off)
{
	return (u32 *)(hdr->svc_state + off);
}

static inline void kosm_stream_set_guest_connected(struct kosm_stream_ch *ch,
						   u32 connected)
{
	smp_store_release(kosm_stream_svc_u32(ch->tx_hdr,
					      KOSM_STREAM_STATE_GUEST_CONN_OFF),
			  connected);
	smp_store_release(kosm_stream_svc_u32(ch->rx_hdr,
					      KOSM_STREAM_STATE_GUEST_CONN_OFF),
			  connected);
}

static inline bool kosm_stream_host_connected(const struct kosm_stream_ch *ch)
{
	u32 tx_hc, rx_hc;

	/*
	 * Ch 2 (drop) is a direct-SHM channel written ad-hoc by the host
	 * drop sender without a persistent Unix socket listener toggling
	 * HOST_CONN_OFF. Keep it open so select()/read() wait cleanly for
	 * MSI-X 12 instead of immediately returning EOF.
	 */
	if (ch->spec->ch_id == KOSM_STREAM_CH_DROP &&
	    READ_ONCE(*kosm_stream_svc_u32(ch->rx_hdr,
					   KOSM_STREAM_STATE_DIRECT_SHM_OFF)) != 0u)
		return true;

	tx_hc = smp_load_acquire(kosm_stream_svc_u32(ch->tx_hdr,
						     KOSM_STREAM_STATE_HOST_CONN_OFF));
	rx_hc = smp_load_acquire(kosm_stream_svc_u32(ch->rx_hdr,
						     KOSM_STREAM_STATE_HOST_CONN_OFF));
	return (tx_hc | rx_hc) != 0u;
}

static void kosm_stream_dev_free(struct kref *kref)
{
	struct kosm_stream_dev *sdev =
		container_of(kref, struct kosm_stream_dev, kref);

	kfree(sdev);
}

static int kosm_stream_validate_ring(struct kosm_ring_hdr *hdr,
				     u64 region_len,
				     u32 expected_data_size,
				     u32 *out_data_off,
				     u32 *out_data_size)
{
	u32 magic, version, svc_id, data_off, data_size;

	magic = smp_load_acquire(&hdr->magic);
	if (magic == 0u)
		return -EAGAIN;
	if (magic != KOSM_BUS_RING_MAGIC)
		return -EINVAL;

	version = READ_ONCE(hdr->version);
	svc_id = READ_ONCE(hdr->service_id);
	data_off = READ_ONCE(hdr->data_offset);
	data_size = READ_ONCE(hdr->data_size);

	if (version != KOSM_BUS_RING_VERSION ||
	    svc_id != KOSM_BUS_SVC_STREAM)
		return -EINVAL;

	if (data_off < sizeof(struct kosm_ring_hdr) ||
	    data_size == 0u ||
	    data_size > expected_data_size ||
	    !is_power_of_2(data_size) ||
	    (u64)data_off + (u64)data_size > region_len)
		return -EINVAL;

	*out_data_off = data_off;
	*out_data_size = data_size;
	return 0;
}

static int kosm_stream_check_rings(struct kosm_stream_ch *ch)
{
	u32 tx_off = 0, tx_size = 0;
	u32 rx_off = 0, rx_size = 0;
	int ret;

	if (ch->rings_ready)
		return 0;
	if (!ch->tx_hdr || !ch->rx_hdr)
		return -ENODEV;

	ret = kosm_stream_validate_ring(ch->tx_hdr, ch->tx_region_len,
					ch->spec->tx_data_size,
					&tx_off, &tx_size);
	if (ret)
		return ret;

	ret = kosm_stream_validate_ring(ch->rx_hdr, ch->rx_region_len,
					ch->spec->rx_data_size,
					&rx_off, &rx_size);
	if (ret)
		return ret;

	ch->tx_data = (u8 *)ch->tx_hdr + tx_off;
	ch->tx_size = tx_size;
	ch->tx_mask = tx_size - 1u;

	ch->rx_data = (u8 *)ch->rx_hdr + rx_off;
	ch->rx_size = rx_size;
	ch->rx_mask = rx_size - 1u;

	WRITE_ONCE(ch->rings_ready, true);
	return 0;
}

/* ------------------------------------------------------------------------
 * Interrupt & Epoch Handlers
 * ------------------------------------------------------------------------ */

static irqreturn_t kosm_stream_irq(int irq, void *data)
{
	struct kosm_stream_ch *ch = data;

	if (ch->rx_hdr)
		smp_store_release(&ch->rx_hdr->irq_state, KOSM_IRQ_ARMED);
	if (ch->tx_hdr)
		smp_store_release(&ch->tx_hdr->irq_state, KOSM_IRQ_ARMED);
	smp_mb();

	wake_up_interruptible(&ch->rx_wq);
	wake_up_interruptible(&ch->tx_wq);
	return IRQ_HANDLED;
}

static void kosm_stream_on_epoch(void *ctx, u32 new_epoch)
{
	struct kosm_stream_dev *sdev = ctx;
	u32 i;

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		struct kosm_stream_ch *ch = &sdev->channels[i];

		WRITE_ONCE(ch->epoch, new_epoch);
		wake_up_interruptible_all(&ch->rx_wq);
		wake_up_interruptible_all(&ch->tx_wq);
	}
}

#include "kosm_stream_ops.h"

/* ------------------------------------------------------------------------
 * Auxiliary Driver Probe & Remove
 * ------------------------------------------------------------------------ */

static void kosm_stream_teardown_channels(struct kosm_stream_dev *sdev)
{
	int i;

	for (i = KOSM_STREAM_CH_COUNT - 1; i >= 0; i--) {
		struct kosm_stream_ch *ch = &sdev->channels[i];

		WRITE_ONCE(ch->disconnected, true);
		wake_up_interruptible_all(&ch->rx_wq);
		wake_up_interruptible_all(&ch->tx_wq);
	}

	for (i = KOSM_STREAM_CH_COUNT - 1; i >= 0; i--) {
		struct kosm_stream_ch *ch = &sdev->channels[i];

		if (ch->dev_created) {
			device_destroy(kosm_stream_class, ch->devt);
			ch->dev_created = false;
			ch->dev = NULL;
		}
		if (ch->cdev_added) {
			cdev_del(&ch->cdev);
			ch->cdev_added = false;
		}

		down_write(&ch->io_sem);
		if (ch->tx_hdr && ch->rx_hdr) {
			WRITE_ONCE(ch->tx_hdr->irq_state, KOSM_IRQ_FIRED);
			WRITE_ONCE(ch->rx_hdr->irq_state, KOSM_IRQ_FIRED);
			kosm_stream_set_guest_connected(ch, 0u);
			smp_mb();
		}
		up_write(&ch->io_sem);

		if (ch->irq_requested) {
			free_irq(ch->irq, ch);
			ch->irq_requested = false;
		}

		down_write(&ch->io_sem);
		ch->tx_hdr = NULL;
		ch->tx_data = NULL;
		ch->rx_hdr = NULL;
		ch->rx_data = NULL;
		ch->bus = NULL;
		up_write(&ch->io_sem);
	}
}

static int kosm_stream_probe(struct auxiliary_device *auxdev,
			     const struct auxiliary_device_id *id)
{
	struct kosm_bus_aux_dev *kaux = to_kosm_bus_aux_dev(auxdev);
	struct kosm_bus_dev *bus = kaux->bus;
	struct device *dev = &auxdev->dev;
	struct kosm_stream_dev *sdev;
	u32 i;
	int ret;

	if (atomic_cmpxchg(&kosm_stream_bound, 0, 1) != 0) {
		dev_err(dev, "kosm_stream instance already bound\n");
		return -EBUSY;
	}

	sdev = kzalloc(sizeof(*sdev), GFP_KERNEL);
	if (!sdev) {
		atomic_set(&kosm_stream_bound, 0);
		return -ENOMEM;
	}

	kref_init(&sdev->kref);
	sdev->aux_dev = dev;
	sdev->bus = bus;
	auxiliary_set_drvdata(auxdev, sdev);

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		struct kosm_stream_ch *ch = &sdev->channels[i];

		ch->sdev = sdev;
		ch->bus = bus;
		ch->spec = &kosm_stream_specs[i];
		ch->devt = MKDEV(MAJOR(kosm_stream_devt),
				 MINOR(kosm_stream_devt) + i);
		ch->irq = -1;
		atomic_set(&ch->opened, 0);
		mutex_init(&ch->rx_lock);
		mutex_init(&ch->tx_lock);
		init_rwsem(&ch->io_sem);
		init_waitqueue_head(&ch->rx_wq);
		init_waitqueue_head(&ch->tx_wq);
	}

	ret = kosm_bus_register_epoch_cb(bus, KOSM_BUS_SVC_STREAM,
					 kosm_stream_on_epoch, sdev);
	if (ret) {
		dev_err(dev, "failed to register epoch callback: %d\n", ret);
		goto err_free;
	}

	for (i = 0; i < KOSM_STREAM_CH_COUNT; i++) {
		struct kosm_stream_ch *ch = &sdev->channels[i];
		const struct kosm_stream_spec *spec = ch->spec;
		u64 tx_bar4_off = spec->bar4_base + spec->tx_rel_off;
		u64 rx_bar4_off = spec->bar4_base + spec->rx_rel_off;
		u32 msix_idx;
		int irq;

		ch->tx_region_len = KOSM_STREAM_RING_DATA_OFFSET + (u64)spec->tx_data_size;
		ch->rx_region_len = KOSM_STREAM_RING_DATA_OFFSET + (u64)spec->rx_data_size;

		ch->tx_hdr = kosm_bus_bar4_va(bus, tx_bar4_off, ch->tx_region_len);
		ch->rx_hdr = kosm_bus_bar4_va(bus, rx_bar4_off, ch->rx_region_len);
		if (!ch->tx_hdr || !ch->rx_hdr) {
			dev_err(dev, "channel %s BAR 4 slice unavailable (tx=%#llx rx=%#llx)\n",
				spec->name, tx_bar4_off, rx_bar4_off);
			ret = -ENODEV;
			goto err_teardown;
		}

		ch->tx_data = (u8 *)ch->tx_hdr + KOSM_STREAM_RING_DATA_OFFSET;
		ch->tx_size = spec->tx_data_size;
		ch->tx_mask = spec->tx_data_size - 1u;

		ch->rx_data = (u8 *)ch->rx_hdr + KOSM_STREAM_RING_DATA_OFFSET;
		ch->rx_size = spec->rx_data_size;
		ch->rx_mask = spec->rx_data_size - 1u;

		ret = kosm_stream_check_rings(ch);
		if (ret == -EAGAIN) {
			dev_info(dev, "channel %s ring header not initialized yet; will validate on open\n",
				 spec->name);
		} else if (ret) {
			dev_err(dev, "channel %s invalid ring header: %d\n",
				spec->name, ret);
			goto err_teardown;
		}

		msix_idx = (kaux->desc.msix_count >= KOSM_STREAM_CH_COUNT) ?
			   (kaux->desc.msix_base + i) : spec->msix_vec;
		irq = kosm_bus_irq_vector(bus, msix_idx);
		if (irq < 0) {
			dev_err(dev, "channel %s failed to resolve MSI-X %u: %d\n",
				spec->name, msix_idx, irq);
			ret = irq;
			goto err_teardown;
		}
		ch->irq = irq;
		snprintf(ch->irq_name, sizeof(ch->irq_name),
			 "kosm-stream-%s", spec->name);

		ret = request_irq(irq, kosm_stream_irq, 0, ch->irq_name, ch);
		if (ret) {
			dev_err(dev, "channel %s failed to request IRQ %d: %d\n",
				spec->name, irq, ret);
			goto err_teardown;
		}
		ch->irq_requested = true;

		cdev_init(&ch->cdev, &kosm_stream_fops);
		ch->cdev.owner = THIS_MODULE;
		ret = cdev_add(&ch->cdev, ch->devt, 1);
		if (ret) {
			dev_err(dev, "channel %s cdev_add failed: %d\n",
				spec->name, ret);
			goto err_teardown;
		}
		ch->cdev_added = true;

		ch->dev = device_create(kosm_stream_class, dev, ch->devt,
					ch, "%s", spec->name);
		if (IS_ERR(ch->dev)) {
			ret = PTR_ERR(ch->dev);
			ch->dev = NULL;
			dev_err(dev, "channel %s device_create failed: %d\n",
				spec->name, ret);
			goto err_teardown;
		}
		ch->dev_created = true;

		dev_info(dev,
			 "channel /dev/kosm/%s ready (tx=%uK rx=%uK msix=%u irq=%d db=%u/%u)\n",
			 spec->name, ch->tx_size >> 10, ch->rx_size >> 10,
			 msix_idx, irq, spec->tx_db_queue, spec->rx_db_queue);
	}

	return 0;

err_teardown:
	kosm_bus_unregister_epoch_cb(bus, KOSM_BUS_SVC_STREAM);
	kosm_stream_teardown_channels(sdev);
err_free:
	kref_put(&sdev->kref, kosm_stream_dev_free);
	atomic_set(&kosm_stream_bound, 0);
	return ret;
}

static void kosm_stream_remove(struct auxiliary_device *auxdev)
{
	struct kosm_stream_dev *sdev = auxiliary_get_drvdata(auxdev);

	if (!sdev)
		return;

	kosm_bus_unregister_epoch_cb(sdev->bus, KOSM_BUS_SVC_STREAM);
	kosm_stream_teardown_channels(sdev);
	kref_put(&sdev->kref, kosm_stream_dev_free);
	atomic_set(&kosm_stream_bound, 0);
}

static char *kosm_stream_devnode(const struct device *dev, umode_t *mode)
{
	return kasprintf(GFP_KERNEL, "kosm/%s", dev_name(dev));
}

static const struct auxiliary_device_id kosm_stream_id_table[] = {
	{ .name = "kosm_bus.stream" },
	{ }
};
MODULE_DEVICE_TABLE(auxiliary, kosm_stream_id_table);

static struct auxiliary_driver kosm_stream_driver = {
	.name     = "kosm_stream",
	.id_table = kosm_stream_id_table,
	.probe    = kosm_stream_probe,
	.remove   = kosm_stream_remove,
};

static int __init kosm_stream_init(void)
{
	int ret;

	ret = alloc_chrdev_region(&kosm_stream_devt, 0,
				  KOSM_STREAM_CH_COUNT, "kosm_stream");
	if (ret)
		return ret;

	kosm_stream_class = class_create("kosm");
	if (IS_ERR(kosm_stream_class)) {
		ret = PTR_ERR(kosm_stream_class);
		unregister_chrdev_region(kosm_stream_devt, KOSM_STREAM_CH_COUNT);
		return ret;
	}
	kosm_stream_class->devnode = kosm_stream_devnode;

	ret = auxiliary_driver_register(&kosm_stream_driver);
	if (ret) {
		class_destroy(kosm_stream_class);
		unregister_chrdev_region(kosm_stream_devt, KOSM_STREAM_CH_COUNT);
		return ret;
	}

	return 0;
}
module_init(kosm_stream_init);

static void __exit kosm_stream_exit(void)
{
	auxiliary_driver_unregister(&kosm_stream_driver);
	class_destroy(kosm_stream_class);
	unregister_chrdev_region(kosm_stream_devt, KOSM_STREAM_CH_COUNT);
}
module_exit(kosm_stream_exit);

MODULE_ALIAS("auxiliary:kosm_bus.stream");
MODULE_DESCRIPTION("Kosm-Bus v1.0 paravirtual byte-stream channel driver");
MODULE_LICENSE("GPL");
