// SPDX-License-Identifier: GPL-2.0
/*
 * Kosm-Bus v1.0 PCIe hub core driver (PCI 1af4:10f2, Profil B 00:06.1).
 *
 * Owns BAR 0 (MMIO control, service directory, per-service doorbell pages),
 * BAR 4 (Normal Write-Back cacheable shared memory via MEMREMAP_WB), and
 * MSI-X vector allocation. Enumerates enabled services from the BAR 0
 * service directory and spawns Linux auxiliary_bus child devices
 * ("kosm_bus.input", "kosm_bus.stream", and Wave 2 services).
 */

#include <linux/auxiliary_bus.h>
#include <linux/dma-mapping.h>
#include <linux/errno.h>
#include <linux/idr.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/ioport.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/types.h>
#include <asm/barrier.h>

#include "kosm_bus.h"

struct kosm_bus_epoch_slot {
	void (*cb)(void *ctx, u32 new_epoch);
	void *ctx;
	u32 last_epoch;
};

struct kosm_bus_dev {
	struct pci_dev *pdev;
	int dev_id;

	void __iomem *bar0;
	resource_size_t bar0_len;

	void *bar4_va;
	phys_addr_t bar4_phys;
	resource_size_t bar4_len;

	struct kosm_admin_page *admin_page;

	int num_vectors;
	int admin_irq;

	u64 host_features;
	u64 ack_features;
	u32 num_services;
	struct kosm_svc_desc svc_descs[KOSM_BUS_MAX_SERVICES];

	struct kosm_bus_aux_dev *children[KOSM_BUS_MAX_SERVICES];
	u32 num_children;

	spinlock_t epoch_lock;
	struct kosm_bus_epoch_slot epoch_cb[KOSM_BUS_MAX_SERVICES];
};

static DEFINE_IDA(kosm_bus_ida);

static u64 kosm_bus_read64(struct kosm_bus_dev *bus, u32 reg_lo)
{
	u32 lo = readl(bus->bar0 + reg_lo);
	u32 hi = readl(bus->bar0 + reg_lo + 4u);

	return ((u64)hi << 32) | (u64)lo;
}

static void kosm_bus_write64(struct kosm_bus_dev *bus, u32 reg_lo, u64 val)
{
	writel((u32)(val & 0xffffffffULL), bus->bar0 + reg_lo);
	writel((u32)(val >> 32), bus->bar0 + reg_lo + 4u);
}

static void kosm_bus_read_svc_desc(struct kosm_bus_dev *bus, u32 idx,
				   struct kosm_svc_desc *out)
{
	u32 *dst = (u32 *)out;
	u32 base = kosm_bus_svc_dir_offset(idx);
	size_t i;

	for (i = 0; i < sizeof(*out) / sizeof(u32); i++)
		dst[i] = readl(bus->bar0 + base + i * sizeof(u32));
}

static u32 kosm_bus_read_svc_epoch(struct kosm_bus_dev *bus, u32 svc_id)
{
	if (bus->admin_page &&
	    smp_load_acquire(&bus->admin_page->magic) == KOSM_BUS_ADMIN_MAGIC)
		return smp_load_acquire(&bus->admin_page->service_epochs[svc_id]);

	return readl(bus->bar0 + kosm_bus_svc_dir_offset(svc_id) +
		     offsetof(struct kosm_svc_desc, epoch));
}

static const char *kosm_bus_svc_aux_name(u32 svc_id)
{
	switch (svc_id) {
	case KOSM_BUS_SVC_INPUT:
		return "input";
	case KOSM_BUS_SVC_FS:
		return "fs";
	case KOSM_BUS_SVC_STREAM:
		return "stream";
	case KOSM_BUS_SVC_NET:
		return "net";
	case KOSM_BUS_SVC_AUDIO:
		return "audio";
	case KOSM_BUS_SVC_MEMCTRL:
		return "memctrl";
	default:
		return NULL;
	}
}

/* ------------------------------------------------------------------------
 * Exported In-Kernel Bus API for Auxiliary Children
 * ------------------------------------------------------------------------ */

void kosm_bus_ring_doorbell(struct kosm_bus_dev *bus, u32 svc_id,
			    u32 queue_id, u32 value)
{
	u32 off;

	if (unlikely(!bus || !bus->bar0))
		return;
	if (unlikely(svc_id >= KOSM_BUS_MAX_SERVICES ||
		     queue_id >= KOSM_BUS_MAX_QUEUES_PER_SVC))
		return;

	off = kosm_bus_doorbell_offset(svc_id, queue_id);
	if (unlikely((resource_size_t)off + sizeof(u32) > bus->bar0_len))
		return;

	writel(value, bus->bar0 + off);
}
EXPORT_SYMBOL_GPL(kosm_bus_ring_doorbell);

void *kosm_bus_bar4_va(struct kosm_bus_dev *bus, u64 offset, u64 len)
{
	if (!bus || !bus->bar4_va)
		return NULL;
	if (offset > (u64)bus->bar4_len || len > (u64)bus->bar4_len - offset)
		return NULL;

	return (u8 *)bus->bar4_va + offset;
}
EXPORT_SYMBOL_GPL(kosm_bus_bar4_va);

int kosm_bus_irq_vector(struct kosm_bus_dev *bus, u32 msix_idx)
{
	if (!bus || !bus->pdev)
		return -EINVAL;
	if (msix_idx >= (u32)bus->num_vectors)
		return -EINVAL;

	return pci_irq_vector(bus->pdev, msix_idx);
}
EXPORT_SYMBOL_GPL(kosm_bus_irq_vector);

const struct kosm_admin_page *kosm_bus_admin_page(struct kosm_bus_dev *bus)
{
	return bus ? bus->admin_page : NULL;
}
EXPORT_SYMBOL_GPL(kosm_bus_admin_page);

int kosm_bus_register_epoch_cb(struct kosm_bus_dev *bus, u32 svc_id,
			       void (*cb)(void *ctx, u32 new_epoch), void *ctx)
{
	unsigned long flags;
	u32 cur_epoch;

	if (!bus || !cb || svc_id >= KOSM_BUS_MAX_SERVICES)
		return -EINVAL;

	cur_epoch = kosm_bus_read_svc_epoch(bus, svc_id);

	spin_lock_irqsave(&bus->epoch_lock, flags);
	if (bus->epoch_cb[svc_id].cb) {
		spin_unlock_irqrestore(&bus->epoch_lock, flags);
		return -EBUSY;
	}
	bus->epoch_cb[svc_id].cb = cb;
	bus->epoch_cb[svc_id].ctx = ctx;
	bus->epoch_cb[svc_id].last_epoch = cur_epoch;
	spin_unlock_irqrestore(&bus->epoch_lock, flags);

	return 0;
}
EXPORT_SYMBOL_GPL(kosm_bus_register_epoch_cb);

void kosm_bus_unregister_epoch_cb(struct kosm_bus_dev *bus, u32 svc_id)
{
	unsigned long flags;

	if (!bus || svc_id >= KOSM_BUS_MAX_SERVICES)
		return;

	spin_lock_irqsave(&bus->epoch_lock, flags);
	bus->epoch_cb[svc_id].cb = NULL;
	bus->epoch_cb[svc_id].ctx = NULL;
	spin_unlock_irqrestore(&bus->epoch_lock, flags);

	if (bus->admin_irq >= 0)
		synchronize_irq(bus->admin_irq);
}
EXPORT_SYMBOL_GPL(kosm_bus_unregister_epoch_cb);

/* ------------------------------------------------------------------------
 * Admin MSI-X Vector 0 Interrupt Handler
 * ------------------------------------------------------------------------ */

static irqreturn_t kosm_bus_admin_irq(int irq, void *data)
{
	struct kosm_bus_dev *bus = data;
	u32 svc_id;

	for (svc_id = 0; svc_id < KOSM_BUS_MAX_SERVICES; svc_id++) {
		void (*cb)(void *ctx, u32 new_epoch) = NULL;
		void *ctx = NULL;
		u32 cur_epoch;

		cur_epoch = kosm_bus_read_svc_epoch(bus, svc_id);

		spin_lock(&bus->epoch_lock);
		if (cur_epoch != bus->epoch_cb[svc_id].last_epoch) {
			bus->epoch_cb[svc_id].last_epoch = cur_epoch;
			cb = bus->epoch_cb[svc_id].cb;
			ctx = bus->epoch_cb[svc_id].ctx;
		}
		spin_unlock(&bus->epoch_lock);

		if (cb)
			cb(ctx, cur_epoch);
	}

	return IRQ_HANDLED;
}

/* ------------------------------------------------------------------------
 * Auxiliary Bus Child Management
 * ------------------------------------------------------------------------ */

static void kosm_bus_aux_release(struct device *dev)
{
	struct auxiliary_device *auxdev = to_auxiliary_dev(dev);
	struct kosm_bus_aux_dev *kaux = to_kosm_bus_aux_dev(auxdev);

	kfree(kaux);
}

static void kosm_bus_destroy_children(struct kosm_bus_dev *bus)
{
	while (bus->num_children > 0) {
		struct kosm_bus_aux_dev *child;

		bus->num_children--;
		child = bus->children[bus->num_children];
		bus->children[bus->num_children] = NULL;
		if (!child)
			continue;

		auxiliary_device_delete(&child->auxdev);
		auxiliary_device_uninit(&child->auxdev);
	}
}

static int kosm_bus_spawn_child(struct kosm_bus_dev *bus,
				const struct kosm_svc_desc *desc,
				const char *aux_name)
{
	struct kosm_bus_aux_dev *child;
	int ret;

	child = kzalloc(sizeof(*child), GFP_KERNEL);
	if (!child)
		return -ENOMEM;

	child->bus = bus;
	child->desc = *desc;
	child->auxdev.name = aux_name;
	child->auxdev.id = (u32)bus->dev_id;
	child->auxdev.dev.parent = &bus->pdev->dev;
	child->auxdev.dev.release = kosm_bus_aux_release;

	ret = auxiliary_device_init(&child->auxdev);
	if (ret) {
		kfree(child);
		return ret;
	}

	ret = auxiliary_device_add(&child->auxdev);
	if (ret) {
		auxiliary_device_uninit(&child->auxdev);
		return ret;
	}

	bus->children[bus->num_children++] = child;
	dev_info(&bus->pdev->dev,
		 "registered auxiliary service %s.%s.%u (svc_id=%u msix=%u+%u shm=%#llx+%#llx)\n",
		 KBUILD_MODNAME, aux_name, child->auxdev.id,
		 desc->service_id, desc->msix_base, desc->msix_count,
		 desc->shm_offset, desc->shm_size);
	return 0;
}

/* ------------------------------------------------------------------------
 * PCI Driver Probe & Remove
 * ------------------------------------------------------------------------ */

static int kosm_bus_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	struct device *dev = &pdev->dev;
	struct kosm_bus_dev *bus;
	resource_size_t bar4_len;
	phys_addr_t bar4_phys;
	u64 shm_reg_size, supported_features, admin_off;
	u32 magic, proto_ver, status, i, spawned_mask = 0;
	int ret, irq;

	bus = devm_kzalloc(dev, sizeof(*bus), GFP_KERNEL);
	if (!bus)
		return -ENOMEM;

	bus->pdev = pdev;
	bus->admin_irq = -1;
	spin_lock_init(&bus->epoch_lock);
	pci_set_drvdata(pdev, bus);

	bus->dev_id = ida_alloc(&kosm_bus_ida, GFP_KERNEL);
	if (bus->dev_id < 0)
		return bus->dev_id;

	ret = pcim_enable_device(pdev);
	if (ret)
		goto err_ida;

	pci_set_master(pdev);

	ret = dma_set_mask_and_coherent(dev, DMA_BIT_MASK(64));
	if (ret) {
		dev_err(dev, "64-bit DMA mask failed: %d\n", ret);
		goto err_ida;
	}

	/* Map BAR 0: 512 KiB MMIO control, service directory, and doorbell pages */
	bus->bar0_len = pci_resource_len(pdev, KOSM_BUS_BAR_MMIO);
	if (bus->bar0_len < KOSM_BUS_BAR0_SIZE) {
		dev_err(dev, "BAR 0 too small (%pa < %#x)\n",
			&bus->bar0_len, KOSM_BUS_BAR0_SIZE);
		ret = -ENODEV;
		goto err_ida;
	}

	bus->bar0 = pcim_iomap_region(pdev, KOSM_BUS_BAR_MMIO, "kosm-bus-mmio");
	if (IS_ERR(bus->bar0)) {
		ret = PTR_ERR(bus->bar0);
		dev_err(dev, "failed to map BAR 0: %d\n", ret);
		goto err_ida;
	}

	magic = readl(bus->bar0 + KOSM_BUS_REG_MAGIC);
	if (magic != KOSM_BUS_MAGIC) {
		dev_err(dev, "bad BAR 0 magic %#x (expected %#x)\n",
			magic, KOSM_BUS_MAGIC);
		ret = -ENODEV;
		goto err_ida;
	}

	proto_ver = readl(bus->bar0 + KOSM_BUS_REG_PROTO_VER);
	if ((proto_ver >> 16) != KOSM_BUS_PROTO_MAJOR) {
		dev_err(dev, "unsupported protocol version %u.%u (expected %u.x)\n",
			proto_ver >> 16, proto_ver & 0xffffu,
			KOSM_BUS_PROTO_MAJOR);
		ret = -ENODEV;
		goto err_ida;
	}

	/* Map BAR 4: Normal Write-Back cacheable shared memory (MEMREMAP_WB) */
	bar4_phys = pci_resource_start(pdev, KOSM_BUS_BAR_SHM);
	bar4_len = pci_resource_len(pdev, KOSM_BUS_BAR_SHM);
	if (!bar4_phys || bar4_len < KOSM_BUS_PAGE_SIZE ||
	    !(pci_resource_flags(pdev, KOSM_BUS_BAR_SHM) & IORESOURCE_MEM)) {
		dev_err(dev, "invalid BAR 4 SHM resource (phys=%pa len=%pa)\n",
			&bar4_phys, &bar4_len);
		ret = -ENODEV;
		goto err_ida;
	}

	shm_reg_size = kosm_bus_read64(bus, KOSM_BUS_REG_SHM_BAR4_SIZE_LO);
	if (shm_reg_size && shm_reg_size < (u64)bar4_len)
		bar4_len = (resource_size_t)shm_reg_size;
	else if (shm_reg_size > (u64)bar4_len)
		dev_warn(dev, "SHM_BAR4_SIZE %#llx exceeds BAR 4 len %pa; clamping\n",
			 shm_reg_size, &bar4_len);

	if (!devm_request_mem_region(dev, bar4_phys, bar4_len, "kosm-bus-shm")) {
		dev_err(dev, "failed to request BAR 4 region (%pa + %pa)\n",
			&bar4_phys, &bar4_len);
		ret = -EBUSY;
		goto err_ida;
	}

	bus->bar4_va = devm_memremap(dev, bar4_phys, bar4_len, MEMREMAP_WB);
	if (IS_ERR(bus->bar4_va)) {
		ret = PTR_ERR(bus->bar4_va);
		bus->bar4_va = NULL;
		dev_err(dev, "devm_memremap(MEMREMAP_WB) BAR 4 failed: %d\n", ret);
		goto err_bar4_region;
	}
	bus->bar4_phys = bar4_phys;
	bus->bar4_len = bar4_len;

	/* Allocate MSI-X vectors (1..32) */
	ret = pci_alloc_irq_vectors(pdev, 1, KOSM_BUS_MSIX_VECTORS_DEFAULT,
				    PCI_IRQ_MSIX);
	if (ret < 0) {
		dev_err(dev, "failed to allocate MSI-X vectors: %d\n", ret);
		goto err_bar4_remap;
	}
	bus->num_vectors = ret;

	/* Negotiate global features */
	bus->host_features = kosm_bus_read64(bus, KOSM_BUS_REG_FEATURES_LO);
	supported_features = KOSM_BUS_F_MSIX |
			     KOSM_BUS_F_SHM_BAR4 |
			     KOSM_BUS_F_DIRECT_DOORBELL_PAGES |
			     KOSM_BUS_F_IRQ_COALESCE |
			     KOSM_BUS_F_CLOCK_SYNC |
			     KOSM_BUS_F_SVC_ADMIN |
			     KOSM_BUS_F_SVC_INPUT |
			     KOSM_BUS_F_SVC_FS |
			     KOSM_BUS_F_SVC_STREAM |
			     KOSM_BUS_F_SVC_NET |
			     KOSM_BUS_F_SVC_AUDIO |
			     KOSM_BUS_F_SVC_MEMCTRL;
	bus->ack_features = bus->host_features & supported_features;
	kosm_bus_write64(bus, KOSM_BUS_REG_ACK_FEATURES_LO, bus->ack_features);

	/* Read service directory (all 16 entries at BAR 0 + 0x1000) */
	bus->num_services = readl(bus->bar0 + KOSM_BUS_REG_NUM_SERVICES);
	if (bus->num_services > KOSM_BUS_MAX_SERVICES) {
		dev_warn(dev, "clamping NUM_SERVICES %u to %u\n",
			 bus->num_services, KOSM_BUS_MAX_SERVICES);
		bus->num_services = KOSM_BUS_MAX_SERVICES;
	}
	for (i = 0; i < KOSM_BUS_MAX_SERVICES; i++)
		kosm_bus_read_svc_desc(bus, i, &bus->svc_descs[i]);

	/* Locate shared admin page inside BAR 4 */
	if (bus->svc_descs[KOSM_BUS_SVC_ADMIN].shm_size >= KOSM_BUS_ADMIN_PAGE_SIZE)
		admin_off = bus->svc_descs[KOSM_BUS_SVC_ADMIN].shm_offset;
	else
		admin_off = KOSM_BUS_BAR4_ADMIN_OFFSET;
	bus->admin_page = kosm_bus_bar4_va(bus, admin_off, KOSM_BUS_ADMIN_PAGE_SIZE);

	for (i = 0; i < KOSM_BUS_MAX_SERVICES; i++)
		bus->epoch_cb[i].last_epoch = kosm_bus_read_svc_epoch(bus, i);

	/* Request Admin MSI-X vector 0 */
	irq = pci_irq_vector(pdev, KOSM_BUS_MSIX_ADMIN);
	if (irq < 0) {
		ret = irq;
		dev_err(dev, "failed to get Admin MSI-X vector 0: %d\n", ret);
		goto err_msix;
	}
	ret = devm_request_irq(dev, irq, kosm_bus_admin_irq, 0,
			       "kosm-bus-admin", bus);
	if (ret) {
		dev_err(dev, "failed to request Admin IRQ %d: %d\n", irq, ret);
		goto err_msix;
	}
	bus->admin_irq = irq;

	/* Signal guest readiness before spawning auxiliary service children */
	status = readl(bus->bar0 + KOSM_BUS_REG_DEVICE_STATUS);
	writel((status & ~KOSM_BUS_STATUS_RESET_REQ) | KOSM_BUS_STATUS_GUEST_OK,
	       bus->bar0 + KOSM_BUS_REG_DEVICE_STATUS);

	for (i = 0; i < KOSM_BUS_MAX_SERVICES; i++) {
		const struct kosm_svc_desc *desc = &bus->svc_descs[i];
		const char *aux_name;

		if (!(desc->flags & KOSM_BUS_SVC_F_ENABLED))
			continue;
		if (desc->service_id >= KOSM_BUS_MAX_SERVICES)
			continue;
		if (spawned_mask & (1u << desc->service_id))
			continue;

		aux_name = kosm_bus_svc_aux_name(desc->service_id);
		if (!aux_name)
			continue;

		ret = kosm_bus_spawn_child(bus, desc, aux_name);
		if (ret) {
			dev_err(dev, "failed to register service %s (id=%u): %d\n",
				aux_name, desc->service_id, ret);
			goto err_children;
		}
		spawned_mask |= (1u << desc->service_id);
	}

	dev_info(dev,
		 "Kosm-Bus v%u.%u ready: BAR4=%pa (%llu MiB WB), %d MSI-X vectors, features=%#llx (ack=%#llx), %u services (%u children)\n",
		 proto_ver >> 16, proto_ver & 0xffffu,
		 &bus->bar4_phys, (u64)bus->bar4_len >> 20,
		 bus->num_vectors, bus->host_features, bus->ack_features,
		 bus->num_services, bus->num_children);
	return 0;

err_children:
	kosm_bus_destroy_children(bus);
	status = readl(bus->bar0 + KOSM_BUS_REG_DEVICE_STATUS);
	writel(status & ~KOSM_BUS_STATUS_GUEST_OK,
	       bus->bar0 + KOSM_BUS_REG_DEVICE_STATUS);
	devm_free_irq(dev, bus->admin_irq, bus);
	bus->admin_irq = -1;
err_msix:
	pci_free_irq_vectors(pdev);
err_bar4_remap:
	devm_memunmap(dev, bus->bar4_va);
	bus->bar4_va = NULL;
err_bar4_region:
	devm_release_mem_region(dev, bar4_phys, bar4_len);
err_ida:
	ida_free(&kosm_bus_ida, bus->dev_id);
	return ret;
}

static void kosm_bus_remove(struct pci_dev *pdev)
{
	struct kosm_bus_dev *bus = pci_get_drvdata(pdev);
	u32 status;

	if (!bus)
		return;

	kosm_bus_destroy_children(bus);

	if (bus->bar0) {
		status = readl(bus->bar0 + KOSM_BUS_REG_DEVICE_STATUS);
		writel(status & ~KOSM_BUS_STATUS_GUEST_OK,
		       bus->bar0 + KOSM_BUS_REG_DEVICE_STATUS);
	}

	if (bus->admin_irq >= 0) {
		devm_free_irq(&pdev->dev, bus->admin_irq, bus);
		bus->admin_irq = -1;
	}

	pci_free_irq_vectors(pdev);
	ida_free(&kosm_bus_ida, bus->dev_id);
}

static const struct pci_device_id kosm_bus_pci_ids[] = {
	{ PCI_DEVICE(KOSM_BUS_PCI_VENDOR, KOSM_BUS_PCI_DEVICE) },
	{ }
};
MODULE_DEVICE_TABLE(pci, kosm_bus_pci_ids);

static struct pci_driver kosm_bus_pci_driver = {
	.name     = KBUILD_MODNAME,
	.id_table = kosm_bus_pci_ids,
	.probe    = kosm_bus_probe,
	.remove   = kosm_bus_remove,
};

static int __init kosm_bus_init(void)
{
	return pci_register_driver(&kosm_bus_pci_driver);
}
module_init(kosm_bus_init);

static void __exit kosm_bus_exit(void)
{
	pci_unregister_driver(&kosm_bus_pci_driver);
	ida_destroy(&kosm_bus_ida);
}
module_exit(kosm_bus_exit);

MODULE_DESCRIPTION("Kosm-Bus v1.0 paravirtual PCIe hub core driver");
MODULE_LICENSE("GPL");
