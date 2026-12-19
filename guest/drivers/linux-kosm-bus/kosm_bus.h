/* SPDX-License-Identifier: GPL-2.0 */
/*
 * In-kernel API exported by kosm_bus.ko to auxiliary_driver service children
 * (kosm_input.ko, kosm_stream.ko, and Wave 2 services).
 */

#ifndef KOSM_BUS_H
#define KOSM_BUS_H

#include <linux/auxiliary_bus.h>
#include <linux/container_of.h>
#include <linux/types.h>

#include "kosm_bus_proto.h"

struct kosm_bus_dev;

struct kosm_bus_aux_dev {
	struct auxiliary_device auxdev;
	struct kosm_bus_dev *bus;
	struct kosm_svc_desc desc;
};

static inline struct kosm_bus_aux_dev *
to_kosm_bus_aux_dev(struct auxiliary_device *auxdev)
{
	return container_of(auxdev, struct kosm_bus_aux_dev, auxdev);
}

void kosm_bus_ring_doorbell(struct kosm_bus_dev *bus, u32 svc_id,
			    u32 queue_id, u32 value);

void *kosm_bus_bar4_va(struct kosm_bus_dev *bus, u64 offset, u64 len);

int kosm_bus_irq_vector(struct kosm_bus_dev *bus, u32 msix_idx);

const struct kosm_admin_page *kosm_bus_admin_page(struct kosm_bus_dev *bus);

int kosm_bus_register_epoch_cb(struct kosm_bus_dev *bus, u32 svc_id,
			       void (*cb)(void *ctx, u32 new_epoch), void *ctx);

void kosm_bus_unregister_epoch_cb(struct kosm_bus_dev *bus, u32 svc_id);

#endif /* KOSM_BUS_H */
