// SPDX-License-Identifier: GPL-2.0
/*
 * Guest driver for Kosmodrom's device, the Mac host's graphics device: the
 * PCI device and the memory the Mac's helper is handed.
 */

#include <linux/aperture.h>
#include <linux/gfp.h>
#include <linux/module.h>
#include <linux/pci.h>

#include <drm/drm_drv.h>

#include "pvg_kosm.h"

/* MSI gives a power of two: Kosmodrom's vector is 2. */
#define PVG_VECTORS	4

static bool modeset = true;
module_param(modeset, bool, 0444);
MODULE_PARM_DESC(modeset, "Register a display (default on)");

static bool firmware = true;
module_param(firmware, bool, 0444);
MODULE_PARM_DESC(firmware,
		 "Take the screen from the firmware: remove its framebuffer and turn the early framebuffer off (default on)");

/*
 * The helper reads guest memory by its physical address: the host maps the
 * guest's RAM as a whole and knows nothing of an IOMMU the guest may have.
 * So memory for it comes from the page allocator, not from the DMA interface,
 * whose handles are the bus's addresses. A block of the page allocator is
 * aligned to its own size, which makes any block of 16 KiB or more a run of
 * whole pages of the Mac's.
 */
struct page *pvg_alloc_pages(size_t bytes)
{
	return alloc_pages(GFP_KERNEL | __GFP_ZERO | __GFP_NOWARN,
			   get_order(max(bytes, PVG_PAGE_SIZE)));
}

void pvg_free_pages(struct page *pages, size_t bytes)
{
	if (pages)
		__free_pages(pages, get_order(max(bytes, PVG_PAGE_SIZE)));
}

/*
 * The device is BAR 4 and its vectors (QEMU's pvg-fwd): page 0 the doorbell,
 * page 1 Kosmodrom's registers and the early framebuffer's. All of the
 * driver's work goes through Kosmodrom, so without it there is nothing to
 * drive.
 */
static int pvg_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	struct pvg_device *pvg;
	int ret;

	pvg = devm_drm_dev_alloc(&pdev->dev, &pvg_drm_driver, struct pvg_device, drm);
	if (IS_ERR(pvg))
		return PTR_ERR(pvg);
	pvg->pdev = pdev;
	/* Without memory for the events the driver runs, and keeps none. */
	pvg_events_init(pvg);
	pci_set_drvdata(pdev, pvg);

	ret = pcim_enable_device(pdev);
	if (ret)
		return ret;
	pvg->firmware = firmware;

	/*
	 * The firmware may have left a picture: an option ROM such as
	 * Guesthouse's pvgfb turns the early framebuffer on and hands the
	 * firmware a framebuffer in guest memory, which Linux then shows its
	 * console on through simpledrm. That framebuffer lies in no BAR of this
	 * device, so the aperture helper finds it by the firmware's
	 * screen_info, which names no PCI device: sysfb's device goes, with
	 * simpledrm on it, and pvg_kosm_probe() turns the framebuffer off.
	 */
	if (firmware) {
		ret = aperture_remove_conflicting_pci_devices(pdev, KBUILD_MODNAME);
		if (ret)
			pvg_report(pvg, PVG_FIRMWARE_STAYS, ret, 0, 0,
				   "the firmware's framebuffer was not removed: %d\n", ret);
	}
	/*
	 * The device has no other interrupt than MSI, and QEMU delivers MSI
	 * through the device's bus-master address space.
	 */
	pci_set_master(pdev);
	ret = pci_alloc_irq_vectors(pdev, PVG_VECTORS, PVG_VECTORS, PCI_IRQ_MSI);
	if (ret < 0) {
		pvg_report(pvg, PVG_PROBE_FAILED, 2, ret, 0, "no MSI: %d\n", ret);
		return ret;
	}
	pvg->vectors = ret;
	pvg_debugfs_init(pvg);

	ret = pvg_kosm_probe(pvg);
	if (!ret && !pvg->kosm)
		ret = -ENODEV;
	if (ret) {
		pvg_report(pvg, PVG_PROBE_FAILED, 6, ret, 0, "no kosm: %d\n", ret);
		pvg_debugfs_exit(pvg);
		return ret;
	}
	if (modeset) {
		ret = pvg_kms_init(pvg);
		if (ret)
			pvg_report(pvg, PVG_PROBE_FAILED, 5, ret, 0, "no display: %d\n", ret);
	}
	return 0;
}

static void pvg_remove(struct pci_dev *pdev)
{
	struct pvg_device *pvg = pci_get_drvdata(pdev);

	pvg_kosm_leave(pvg);
	if (pvg->kms)
		pvg_kms_exit(pvg);
	pvg_kosm_remove(pvg);
	pvg_debugfs_exit(pvg);
}

static const struct pci_device_id pvg_ids[] = {
	{ PCI_DEVICE(KOSM_PCI_VENDOR, KOSM_PCI_DEVICE) },
	{ }
};
MODULE_DEVICE_TABLE(pci, pvg_ids);

static struct pci_driver pvg_driver = {
	.name = KBUILD_MODNAME,
	.id_table = pvg_ids,
	.probe = pvg_probe,
	.remove = pvg_remove,
	.dev_groups = pvg_kosm_groups,
};

static int __init pvg_init(void)
{
	int ret;

	pvg_debugfs_register();
	ret = pci_register_driver(&pvg_driver);
	if (ret)
		pvg_debugfs_unregister();
	return ret;
}
module_init(pvg_init);

static void __exit pvg_exit(void)
{
	pci_unregister_driver(&pvg_driver);
	pvg_debugfs_unregister();
}
module_exit(pvg_exit);

MODULE_DESCRIPTION("Guest driver for Kosmodrom's device, the Mac host's graphics device");
MODULE_LICENSE("GPL");
