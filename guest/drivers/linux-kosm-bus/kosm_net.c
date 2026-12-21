// SPDX-License-Identifier: GPL-2.0
/*
 * Kosm-Bus v1.0 paravirtual multi-queue NAPI network driver (kosm_net.ko).
 *
 * Maps the 16 MiB Normal Write-Back cacheable BAR 4 Net slice
 * (BAR4 + KOSM_BUS_BAR4_NET_OFFSET) directly and exposes a multi-queue
 * Ethernet net_device backed by lock-free SPSC descriptor rings and circular
 * packet arenas:
 *   - TX queues 0..num_queues-1: Doorbell Page 5 queues 0..3, MSI-X 20..23
 *   - RX queues 0..num_queues-1: Doorbell Page 5 queues 4..7, MSI-X 16..19
 *
 * Default link MTU is 32768 with hardware checksum offload (CHECKSUM_PARTIAL
 * on TX, CHECKSUM_UNNECESSARY on RX when KOSM_NET_DESC_F_DATA_VALID is set),
 * scatter-gather, GRO, and TSOv4/TSOv6 support.
 */

#include <linux/auxiliary_bus.h>
#include <linux/compiler.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/etherdevice.h>
#include <linux/ethtool.h>
#include <linux/interrupt.h>
#include <linux/kernel.h>
#include <linux/log2.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/netdevice.h>
#include <linux/skbuff.h>
#include <linux/tcp.h>
#include <linux/types.h>
#include <linux/u64_stats_sync.h>
#include <asm/barrier.h>

#include "kosm_bus.h"

#define KOSM_NET_TX_KICK_BATCH 16u

struct kosm_net_priv;

struct kosm_net_rxq {
	struct kosm_net_priv *priv;
	struct napi_struct napi;
	u32 q_idx;

	struct kosm_ring_hdr *hdr;
	struct kosm_net_ring_ctrl *ctrl;
	const struct kosm_net_desc *descs;
	const u8 *arena;
	u32 arena_size;
	u32 ring_entries;
	u32 ring_mask;

	u64 tail;
	u32 arena_tail;
	u32 epoch;

	int irq;
	bool irq_requested;
	char irq_name[32];

	struct u64_stats_sync syncp;
	u64_stats_t packets;
	u64_stats_t bytes;
	u64_stats_t drops;
};

struct kosm_net_txq {
	struct kosm_net_priv *priv;
	u32 q_idx;

	struct kosm_ring_hdr *hdr;
	struct kosm_net_ring_ctrl *ctrl;
	struct kosm_net_desc *descs;
	u8 *arena;
	u32 arena_size;
	u32 ring_entries;
	u32 ring_mask;

	u64 head;
	u32 arena_head;
	u32 epoch;
	u32 pending_kick;

	int irq;
	bool irq_requested;
	char irq_name[32];

	struct u64_stats_sync syncp;
	u64_stats_t packets;
	u64_stats_t bytes;
	u64_stats_t drops;
};

struct kosm_net_priv {
	struct net_device *netdev;
	struct device *dev;
	struct kosm_bus_dev *bus;

	u8 *slice_va;
	struct kosm_net_header *hdr;

	u32 features;
	u16 num_queues;
	u16 ring_entries;
	u32 tx_arena_size;
	u32 rx_arena_size;

	struct kosm_net_txq txqs[KOSM_NET_MAX_QUEUES];
	struct kosm_net_rxq rxqs[KOSM_NET_MAX_QUEUES];
};

/* ------------------------------------------------------------------------
 * Circular Arena Allocator (exact mirror of host src/net/ring.rs)
 * ------------------------------------------------------------------------ */

static inline bool kosm_net_alloc_arena(u32 arena_head, u32 arena_tail,
					u32 arena_size, u32 aligned_len,
					u32 *out_off, u32 *out_next,
					bool *out_wrapped)
{
	if (unlikely(aligned_len == 0u || aligned_len >= arena_size ||
		     arena_head >= arena_size || arena_tail >= arena_size))
		return false;

	if (arena_head >= arena_tail) {
		u32 end = arena_head + aligned_len;

		if (end < arena_size) {
			*out_off = arena_head;
			*out_next = end;
			*out_wrapped = false;
			return true;
		}
		if (end == arena_size && arena_tail > 0u) {
			*out_off = arena_head;
			*out_next = 0u;
			*out_wrapped = false;
			return true;
		}
		if (aligned_len < arena_tail) {
			*out_off = 0u;
			*out_next = aligned_len;
			*out_wrapped = true;
			return true;
		}
		return false;
	}

	if (arena_head + aligned_len < arena_tail) {
		*out_off = arena_head;
		*out_next = arena_head + aligned_len;
		*out_wrapped = false;
		return true;
	}
	return false;
}

static inline void kosm_net_kick_tx(struct kosm_net_txq *txq)
{
	txq->pending_kick = 0u;
	smp_mb();
	if (READ_ONCE(txq->hdr->cons_sleeping)) {
		kosm_bus_ring_doorbell(txq->priv->bus, KOSM_BUS_SVC_NET,
				       kosm_net_tx_queue(txq->q_idx),
				       (u32)txq->head);
		WRITE_ONCE(txq->hdr->prod_kicks,
			   READ_ONCE(txq->hdr->prod_kicks) + 1);
	}
}

/* ------------------------------------------------------------------------
 * Interrupt Handlers & NAPI RX Poller
 * ------------------------------------------------------------------------ */

static irqreturn_t kosm_net_rx_irq(int irq, void *data)
{
	struct kosm_net_rxq *rxq = data;

	if (napi_schedule_prep(&rxq->napi)) {
		/* Suppress further RX MSI-X until NAPI drains and re-arms */
		smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_FIRED);
		__napi_schedule(&rxq->napi);
	}
	return IRQ_HANDLED;
}

static irqreturn_t kosm_net_tx_irq(int irq, void *data)
{
	struct kosm_net_txq *txq = data;
	struct netdev_queue *nq =
		netdev_get_tx_queue(txq->priv->netdev, txq->q_idx);

	WRITE_ONCE(txq->hdr->prod_sleeping, 0u);
	if (netif_tx_queue_stopped(nq))
		netif_tx_wake_queue(nq);

	return IRQ_HANDLED;
}

static int kosm_net_poll(struct napi_struct *napi, int budget)
{
	struct kosm_net_rxq *rxq = container_of(napi, struct kosm_net_rxq, napi);
	struct kosm_net_priv *priv = rxq->priv;
	struct net_device *netdev = priv->netdev;
	struct kosm_ring_hdr *hdr = rxq->hdr;
	u64 head, avail, orig_tail;
	u32 cur_epoch;
	u64 batch_pkts = 0, batch_bytes = 0, batch_drops = 0;
	int work_done = 0;

	cur_epoch = smp_load_acquire(&hdr->epoch);
	if (unlikely(cur_epoch != rxq->epoch)) {
		rxq->epoch = cur_epoch;
		rxq->tail = READ_ONCE(hdr->tail);
		rxq->arena_tail = READ_ONCE(rxq->ctrl->arena_tail);
		if (rxq->arena_tail >= rxq->arena_size)
			rxq->arena_tail = 0u;
	}

	orig_tail = rxq->tail;
	head = smp_load_acquire(&hdr->head);
	avail = head - rxq->tail;

	if (unlikely(avail > (u64)rxq->ring_entries)) {
		dev_warn_ratelimited(priv->dev,
				     "rxq %u ring desync (head=%llu tail=%llu); resyncing\n",
				     rxq->q_idx, head, rxq->tail);
		rxq->tail = head;
		rxq->arena_tail = READ_ONCE(rxq->ctrl->arena_tail);
		if (rxq->arena_tail >= rxq->arena_size)
			rxq->arena_tail = 0u;
		batch_drops++;
		avail = 0;
	}

	while (work_done < budget && avail > 0) {
		struct kosm_net_desc desc;
		struct sk_buff *skb;
		u32 slot = (u32)(rxq->tail & (u64)rxq->ring_mask);

		memcpy(&desc, &rxq->descs[slot], sizeof(desc));
		rxq->tail++;
		avail--;

		if (unlikely(desc.data_len < ETH_HLEN ||
			     desc.data_len > KOSM_NET_MAX_FRAME_LEN ||
			     (u64)desc.data_off + (u64)desc.data_len >
				     (u64)rxq->arena_size ||
			     desc.arena_next >= rxq->arena_size)) {
			batch_drops++;
			if (desc.arena_next < rxq->arena_size)
				rxq->arena_tail = desc.arena_next;
			continue;
		}

		skb = napi_alloc_skb(napi, desc.data_len);
		if (unlikely(!skb)) {
			batch_drops++;
			rxq->arena_tail = desc.arena_next;
			continue;
		}

		skb_put_data(skb, rxq->arena + desc.data_off, desc.data_len);
		skb->protocol = eth_type_trans(skb, netdev);
		if (desc.flags & KOSM_NET_DESC_F_DATA_VALID)
			skb->ip_summed = CHECKSUM_UNNECESSARY;

		napi_gro_receive(napi, skb);

		rxq->arena_tail = desc.arena_next;
		batch_pkts++;
		batch_bytes += desc.data_len;
		work_done++;
	}

	if (rxq->tail != orig_tail) {
		smp_store_release(&rxq->ctrl->arena_tail, rxq->arena_tail);
		smp_store_release(&hdr->tail, rxq->tail);

		u64_stats_update_begin(&rxq->syncp);
		u64_stats_add(&rxq->packets, batch_pkts);
		u64_stats_add(&rxq->bytes, batch_bytes);
		u64_stats_add(&rxq->drops, batch_drops);
		u64_stats_update_end(&rxq->syncp);

		/* Dekker wakeup if host stalled waiting for RX ring/arena room */
		smp_mb();
		if (READ_ONCE(hdr->prod_sleeping))
			kosm_bus_ring_doorbell(priv->bus, KOSM_BUS_SVC_NET,
					       kosm_net_rx_queue(rxq->q_idx),
					       (u32)rxq->tail);
	}

	if (work_done < budget && napi_complete_done(napi, work_done)) {
		smp_store_release(&hdr->irq_state, KOSM_IRQ_ARMED);
		smp_mb();

		if (smp_load_acquire(&hdr->head) != rxq->tail &&
		    napi_schedule_prep(napi)) {
			smp_store_release(&hdr->irq_state, KOSM_IRQ_FIRED);
			__napi_schedule(napi);
		}
	}

	return work_done;
}

/* ------------------------------------------------------------------------
 * Lock-Free Per-Queue TX Path (ndo_start_xmit)
 * ------------------------------------------------------------------------ */

static bool kosm_net_tx_try_reserve(struct kosm_net_txq *txq, u32 aligned_len,
				    u32 *out_off, u32 *out_next,
				    bool *out_wrapped)
{
	u64 tail = smp_load_acquire(&txq->hdr->tail);
	u32 arena_tail;

	if ((txq->head - tail) >= (u64)txq->ring_entries)
		return false;

	arena_tail = smp_load_acquire(&txq->ctrl->arena_tail);
	return kosm_net_alloc_arena(txq->arena_head, arena_tail,
				    txq->arena_size, aligned_len,
				    out_off, out_next, out_wrapped);
}

static netdev_tx_t kosm_net_start_xmit(struct sk_buff *skb,
				       struct net_device *netdev)
{
	struct kosm_net_priv *priv = netdev_priv(netdev);
	u16 q = skb_get_queue_mapping(skb);
	struct kosm_net_txq *txq;
	struct netdev_queue *nq;
	struct kosm_net_desc desc;
	u32 len, aligned_len, cur_epoch, data_off = 0, arena_next = 0, slot;
	bool wrapped = false;
	u16 flags = 0;

	if (unlikely(q >= priv->num_queues))
		q = 0;
	txq = &priv->txqs[q];
	nq = netdev_get_tx_queue(netdev, q);

	cur_epoch = smp_load_acquire(&txq->hdr->epoch);
	if (unlikely(cur_epoch != txq->epoch)) {
		txq->epoch = cur_epoch;
		txq->head = READ_ONCE(txq->hdr->head);
		txq->arena_head = READ_ONCE(txq->ctrl->arena_tail);
		if (txq->arena_head >= txq->arena_size)
			txq->arena_head = 0u;
		txq->pending_kick = 0u;
	}

	len = skb->len;
	if (unlikely(len == 0u || len > KOSM_NET_MAX_FRAME_LEN)) {
		dev_kfree_skb_any(skb);
		u64_stats_update_begin(&txq->syncp);
		u64_stats_inc(&txq->drops);
		u64_stats_update_end(&txq->syncp);
		return NETDEV_TX_OK;
	}

	if (unlikely(len < ETH_HLEN)) {
		if (skb_put_padto(skb, ETH_HLEN)) {
			u64_stats_update_begin(&txq->syncp);
			u64_stats_inc(&txq->drops);
			u64_stats_update_end(&txq->syncp);
			return NETDEV_TX_OK;
		}
		len = ETH_HLEN;
	}

	aligned_len = ALIGN(len, KOSM_NET_ARENA_ALIGN);

	if (unlikely(!kosm_net_tx_try_reserve(txq, aligned_len,
					      &data_off, &arena_next,
					      &wrapped))) {
		/* Dekker stop-queue handshake with host TX consumer */
		netif_tx_stop_queue(nq);
		WRITE_ONCE(txq->hdr->prod_sleeping, 1u);
		smp_store_release(&txq->hdr->irq_state, KOSM_IRQ_ARMED);
		smp_mb();

		if (kosm_net_tx_try_reserve(txq, aligned_len,
					    &data_off, &arena_next,
					    &wrapped)) {
			WRITE_ONCE(txq->hdr->prod_sleeping, 0u);
			netif_tx_wake_queue(nq);
		} else {
			WRITE_ONCE(txq->hdr->prod_full,
				   READ_ONCE(txq->hdr->prod_full) + 1);
			kosm_net_kick_tx(txq);
			return NETDEV_TX_BUSY;
		}
	}

	if (unlikely(skb_copy_bits(skb, 0, txq->arena + data_off, len))) {
		dev_kfree_skb_any(skb);
		u64_stats_update_begin(&txq->syncp);
		u64_stats_inc(&txq->drops);
		u64_stats_update_end(&txq->syncp);
		return NETDEV_TX_OK;
	}

	memset(&desc, 0, sizeof(desc));
	desc.data_off = data_off;
	desc.data_len = len;
	desc.arena_next = arena_next;

	if (wrapped)
		flags |= KOSM_NET_DESC_F_WRAPPED;

	if (skb->ip_summed == CHECKSUM_PARTIAL) {
		flags |= KOSM_NET_DESC_F_NEEDS_CSUM;
		desc.csum_start = (u16)skb_checksum_start_offset(skb);
		desc.csum_offset = skb->csum_offset;
	}

	if (skb_is_gso(skb)) {
		unsigned int gso_type = skb_shinfo(skb)->gso_type;

		if (gso_type & SKB_GSO_TCPV4)
			flags |= KOSM_NET_DESC_F_GSO_TCPV4;
		else if (gso_type & SKB_GSO_TCPV6)
			flags |= KOSM_NET_DESC_F_GSO_TCPV6;

		desc.gso_size = skb_shinfo(skb)->gso_size;
		if ((gso_type & (SKB_GSO_TCPV4 | SKB_GSO_TCPV6)) &&
		    skb_transport_header_was_set(skb))
			desc.hdr_len = (u16)(skb_transport_offset(skb) +
					     tcp_hdrlen(skb));
	}

	desc.flags = flags;

	slot = (u32)(txq->head & (u64)txq->ring_mask);
	txq->descs[slot] = desc;
	txq->arena_head = arena_next;
	txq->head++;
	txq->pending_kick++;

	smp_store_release(&txq->hdr->head, txq->head);

	u64_stats_update_begin(&txq->syncp);
	u64_stats_inc(&txq->packets);
	u64_stats_add(&txq->bytes, len);
	u64_stats_update_end(&txq->syncp);

	dev_consume_skb_any(skb);

	if (!netdev_xmit_more() || txq->pending_kick >= KOSM_NET_TX_KICK_BATCH)
		kosm_net_kick_tx(txq);

	return NETDEV_TX_OK;
}

/* ------------------------------------------------------------------------
 * Lifecycle Operations (ndo_open / ndo_stop / stats / MTU / epoch)
 * ------------------------------------------------------------------------ */

static void kosm_net_free_queue_irqs(struct kosm_net_priv *priv, u16 count)
{
	u16 q;

	for (q = 0; q < count; q++) {
		struct kosm_net_rxq *rxq = &priv->rxqs[q];
		struct kosm_net_txq *txq = &priv->txqs[q];

		if (rxq->irq_requested) {
			smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_FIRED);
			smp_mb();
			free_irq(rxq->irq, rxq);
			rxq->irq_requested = false;
		}
		if (txq->irq_requested) {
			smp_store_release(&txq->hdr->irq_state, KOSM_IRQ_FIRED);
			smp_mb();
			free_irq(txq->irq, txq);
			txq->irq_requested = false;
		}
	}
}

static int kosm_net_open(struct net_device *netdev)
{
	struct kosm_net_priv *priv = netdev_priv(netdev);
	u16 q, i;
	int ret;

	for (q = 0; q < priv->num_queues; q++) {
		struct kosm_net_rxq *rxq = &priv->rxqs[q];
		struct kosm_net_txq *txq = &priv->txqs[q];
		u64 cur_tx_head;
		u32 tx_epoch;

		/* Sync local cursors with live SHM rings */
		rxq->epoch = smp_load_acquire(&rxq->hdr->epoch);
		rxq->tail = READ_ONCE(rxq->hdr->tail);
		rxq->arena_tail = READ_ONCE(rxq->ctrl->arena_tail);
		if (rxq->arena_tail >= rxq->arena_size)
			rxq->arena_tail = 0u;

		tx_epoch = smp_load_acquire(&txq->hdr->epoch);
		cur_tx_head = READ_ONCE(txq->hdr->head);
		if (tx_epoch != txq->epoch || cur_tx_head != txq->head) {
			txq->epoch = tx_epoch;
			txq->head = cur_tx_head;
			txq->arena_head = READ_ONCE(txq->ctrl->arena_tail);
			if (txq->arena_head >= txq->arena_size)
				txq->arena_head = 0u;
		}
		txq->pending_kick = 0u;

		WRITE_ONCE(txq->hdr->prod_sleeping, 0u);
		smp_store_release(&txq->hdr->irq_state, KOSM_IRQ_ARMED);
		smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_FIRED);
		smp_mb();

		ret = request_irq(rxq->irq, kosm_net_rx_irq, 0,
				  rxq->irq_name, rxq);
		if (ret) {
			netdev_err(netdev,
				   "failed to request RX%u IRQ %d: %d\n",
				   q, rxq->irq, ret);
			goto err_irqs;
		}
		rxq->irq_requested = true;

		ret = request_irq(txq->irq, kosm_net_tx_irq, 0,
				  txq->irq_name, txq);
		if (ret) {
			netdev_err(netdev,
				   "failed to request TX%u IRQ %d: %d\n",
				   q, txq->irq, ret);
			goto err_irqs;
		}
		txq->irq_requested = true;

		napi_enable(&rxq->napi);

		/* Arm RX IRQ and schedule immediately if host already queued frames */
		smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
		if (smp_load_acquire(&rxq->hdr->head) != rxq->tail &&
		    napi_schedule_prep(&rxq->napi)) {
			smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_FIRED);
			__napi_schedule(&rxq->napi);
		}
	}

	if (READ_ONCE(priv->hdr->link_state) & KOSM_NET_LINK_UP)
		netif_carrier_on(netdev);
	else
		netif_carrier_off(netdev);

	netif_tx_start_all_queues(netdev);
	return 0;

err_irqs:
	for (i = 0; i < q; i++)
		napi_disable(&priv->rxqs[i].napi);
	kosm_net_free_queue_irqs(priv, q + 1u);
	return ret;
}

static int kosm_net_stop(struct net_device *netdev)
{
	struct kosm_net_priv *priv = netdev_priv(netdev);
	u16 q;

	netif_tx_stop_all_queues(netdev);
	netif_carrier_off(netdev);

	for (q = 0; q < priv->num_queues; q++) {
		struct kosm_net_rxq *rxq = &priv->rxqs[q];
		struct kosm_net_txq *txq = &priv->txqs[q];

		smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_FIRED);
		smp_store_release(&txq->hdr->irq_state, KOSM_IRQ_FIRED);
		WRITE_ONCE(txq->hdr->prod_sleeping, 0u);
		smp_mb();

		napi_disable(&rxq->napi);
	}

	kosm_net_free_queue_irqs(priv, priv->num_queues);
	return 0;
}

static void kosm_net_get_stats64(struct net_device *netdev,
				 struct rtnl_link_stats64 *stats)
{
	struct kosm_net_priv *priv = netdev_priv(netdev);
	u16 q;

	for (q = 0; q < priv->num_queues; q++) {
		struct kosm_net_rxq *rxq = &priv->rxqs[q];
		struct kosm_net_txq *txq = &priv->txqs[q];
		unsigned int start;
		u64 pkts, bytes, drops;

		do {
			start = u64_stats_fetch_begin(&rxq->syncp);
			pkts = u64_stats_read(&rxq->packets);
			bytes = u64_stats_read(&rxq->bytes);
			drops = u64_stats_read(&rxq->drops);
		} while (u64_stats_fetch_retry(&rxq->syncp, start));

		stats->rx_packets += pkts;
		stats->rx_bytes += bytes;
		stats->rx_dropped += drops;

		do {
			start = u64_stats_fetch_begin(&txq->syncp);
			pkts = u64_stats_read(&txq->packets);
			bytes = u64_stats_read(&txq->bytes);
			drops = u64_stats_read(&txq->drops);
		} while (u64_stats_fetch_retry(&txq->syncp, start));

		stats->tx_packets += pkts;
		stats->tx_bytes += bytes;
		stats->tx_dropped += drops;
	}
}

static int kosm_net_change_mtu(struct net_device *netdev, int new_mtu)
{
	WRITE_ONCE(netdev->mtu, new_mtu);
	return 0;
}

static void kosm_net_on_epoch(void *ctx, u32 new_epoch)
{
	struct kosm_net_priv *priv = ctx;
	struct net_device *netdev = priv->netdev;
	u16 q;

	if (!netif_running(netdev))
		return;

	if (READ_ONCE(priv->hdr->link_state) & KOSM_NET_LINK_UP)
		netif_carrier_on(netdev);
	else
		netif_carrier_off(netdev);

	for (q = 0; q < priv->num_queues; q++) {
		struct kosm_net_rxq *rxq = &priv->rxqs[q];
		struct netdev_queue *nq = netdev_get_tx_queue(netdev, q);

		if (netif_tx_queue_stopped(nq))
			netif_tx_wake_queue(nq);

		if (napi_schedule_prep(&rxq->napi)) {
			smp_store_release(&rxq->hdr->irq_state, KOSM_IRQ_FIRED);
			__napi_schedule(&rxq->napi);
		}
	}
}

static const struct ethtool_ops kosm_net_ethtool_ops = {
	.get_link = ethtool_op_get_link,
};

static const struct net_device_ops kosm_net_ops = {
	.ndo_open         = kosm_net_open,
	.ndo_stop         = kosm_net_stop,
	.ndo_start_xmit   = kosm_net_start_xmit,
	.ndo_get_stats64  = kosm_net_get_stats64,
	.ndo_change_mtu   = kosm_net_change_mtu,
	.ndo_set_mac_address = eth_mac_addr,
	.ndo_validate_addr   = eth_validate_addr,
};

/* ------------------------------------------------------------------------
 * Auxiliary Driver Probe & Remove
 * ------------------------------------------------------------------------ */

static int kosm_net_validate_header(struct device *dev,
				    const struct kosm_net_header *hdr,
				    u16 *out_queues, u16 *out_entries,
				    u32 *out_tx_arena, u32 *out_rx_arena)
{
	u32 magic, version, tx_asize, rx_asize;
	u16 nq, entries, q;

	magic = smp_load_acquire(&hdr->magic);
	if (magic != KOSM_NET_MAGIC) {
		dev_err(dev, "bad net header magic %#x (expected %#x)\n",
			magic, KOSM_NET_MAGIC);
		return -ENODEV;
	}

	version = READ_ONCE(hdr->version);
	if (version != KOSM_NET_VERSION) {
		dev_err(dev, "unsupported net header version %u\n", version);
		return -EINVAL;
	}

	nq = READ_ONCE(hdr->num_queues);
	entries = READ_ONCE(hdr->ring_entries);
	tx_asize = READ_ONCE(hdr->tx_arena_size);
	rx_asize = READ_ONCE(hdr->rx_arena_size);

	if (nq == 0u || nq > KOSM_NET_MAX_QUEUES ||
	    entries < 2u || entries > KOSM_NET_RING_ENTRIES ||
	    !is_power_of_2(entries) ||
	    tx_asize < KOSM_NET_ARENA_ALIGN ||
	    rx_asize < KOSM_NET_ARENA_ALIGN ||
	    (tx_asize & (KOSM_NET_ARENA_ALIGN - 1u)) != 0u ||
	    (rx_asize & (KOSM_NET_ARENA_ALIGN - 1u)) != 0u) {
		dev_err(dev,
			"invalid net geometry: queues=%u entries=%u tx_arena=%u rx_arena=%u\n",
			nq, entries, tx_asize, rx_asize);
		return -EINVAL;
	}

	for (q = 0; q < nq; q++) {
		u32 tx_r = READ_ONCE(hdr->tx_ring_off[q]);
		u32 rx_r = READ_ONCE(hdr->rx_ring_off[q]);
		u32 tx_a = READ_ONCE(hdr->tx_arena_off[q]);
		u32 rx_a = READ_ONCE(hdr->rx_arena_off[q]);

		if ((u64)tx_r + KOSM_NET_RING_REGION_SIZE > KOSM_BUS_BAR4_NET_SIZE ||
		    (u64)rx_r + KOSM_NET_RING_REGION_SIZE > KOSM_BUS_BAR4_NET_SIZE ||
		    (u64)tx_a + tx_asize > KOSM_BUS_BAR4_NET_SIZE ||
		    (u64)rx_a + rx_asize > KOSM_BUS_BAR4_NET_SIZE ||
		    tx_r < KOSM_BUS_PAGE_SIZE || rx_r < KOSM_BUS_PAGE_SIZE) {
			dev_err(dev,
				"net queue %u offsets out of BAR 4 slice bounds\n",
				q);
			return -EINVAL;
		}
	}

	*out_queues = nq;
	*out_entries = entries;
	*out_tx_arena = tx_asize;
	*out_rx_arena = rx_asize;
	return 0;
}

static int kosm_net_probe(struct auxiliary_device *auxdev,
			  const struct auxiliary_device_id *id)
{
	struct kosm_bus_aux_dev *kaux = to_kosm_bus_aux_dev(auxdev);
	struct kosm_bus_dev *bus = kaux->bus;
	struct device *dev = &auxdev->dev;
	struct kosm_net_header *hdr;
	struct net_device *netdev;
	struct kosm_net_priv *priv;
	netdev_features_t ndev_feats;
	u8 *slice_va;
	u8 mac[ETH_ALEN];
	u32 features, mtu, tx_asize = 0, rx_asize = 0;
	u16 num_queues = 0, ring_entries = 0, q, i;
	u32 rx_msix_base, tx_msix_base;
	int ret;

	slice_va = kosm_bus_bar4_va(bus, KOSM_BUS_BAR4_NET_OFFSET,
				    KOSM_BUS_BAR4_NET_SIZE);
	if (!slice_va) {
		dev_err(dev, "BAR 4 net slice (%#llx+%#llx) unavailable\n",
			KOSM_BUS_BAR4_NET_OFFSET, KOSM_BUS_BAR4_NET_SIZE);
		return -ENODEV;
	}

	hdr = (struct kosm_net_header *)(slice_va + KOSM_NET_HDR_OFF);
	ret = kosm_net_validate_header(dev, hdr, &num_queues, &ring_entries,
				       &tx_asize, &rx_asize);
	if (ret)
		return ret;

	netdev = alloc_etherdev_mqs(sizeof(*priv), num_queues, num_queues);
	if (!netdev)
		return -ENOMEM;

	SET_NETDEV_DEV(netdev, dev);
	netdev->netdev_ops = &kosm_net_ops;
	netdev->ethtool_ops = &kosm_net_ethtool_ops;
	netdev->tx_queue_len = 1024;

	priv = netdev_priv(netdev);
	priv->netdev = netdev;
	priv->dev = dev;
	priv->bus = bus;
	priv->slice_va = slice_va;
	priv->hdr = hdr;
	priv->num_queues = num_queues;
	priv->ring_entries = ring_entries;
	priv->tx_arena_size = tx_asize;
	priv->rx_arena_size = rx_asize;

	features = READ_ONCE(hdr->features);
	priv->features = features;

	mtu = READ_ONCE(hdr->mtu);
	netdev->min_mtu = KOSM_NET_MIN_MTU;
	netdev->max_mtu = KOSM_NET_MAX_MTU - ETH_HLEN;
	if (mtu < netdev->min_mtu || mtu > netdev->max_mtu)
		mtu = clamp_t(u32, KOSM_NET_DEFAULT_MTU,
			      netdev->min_mtu, netdev->max_mtu);
	netdev->mtu = mtu;

	memcpy(mac, hdr->mac, ETH_ALEN);
	if (is_valid_ether_addr(mac))
		eth_hw_addr_set(netdev, mac);
	else
		eth_hw_addr_random(netdev);

	ndev_feats = NETIF_F_SG | NETIF_F_HIGHDMA;
	if (features & KOSM_NET_F_CSUM) {
		ndev_feats |= NETIF_F_IP_CSUM | NETIF_F_IPV6_CSUM;
		if (features & KOSM_NET_F_TSO4)
			ndev_feats |= NETIF_F_TSO;
		if (features & KOSM_NET_F_TSO6)
			ndev_feats |= NETIF_F_TSO6;
	}
	if (features & KOSM_NET_F_GRO)
		ndev_feats |= NETIF_F_GRO;

	netdev->features = ndev_feats;
	netdev->hw_features = ndev_feats;
	netif_set_tso_max_size(netdev, KOSM_NET_MAX_FRAME_LEN - ETH_HLEN);

	rx_msix_base = (kaux->desc.msix_count >= KOSM_BUS_MSIX_NET_COUNT) ?
		       kaux->desc.msix_base : KOSM_BUS_MSIX_NET_RX_BASE;
	tx_msix_base = rx_msix_base + KOSM_BUS_MSIX_NET_RX_COUNT;

	for (q = 0; q < num_queues; q++) {
		struct kosm_net_txq *txq = &priv->txqs[q];
		struct kosm_net_rxq *rxq = &priv->rxqs[q];
		u32 tx_ring_off = READ_ONCE(hdr->tx_ring_off[q]);
		u32 rx_ring_off = READ_ONCE(hdr->rx_ring_off[q]);
		u32 tx_arena_off = READ_ONCE(hdr->tx_arena_off[q]);
		u32 rx_arena_off = READ_ONCE(hdr->rx_arena_off[q]);
		int rx_irq, tx_irq;

		rx_irq = kosm_bus_irq_vector(bus, rx_msix_base + q);
		tx_irq = kosm_bus_irq_vector(bus, tx_msix_base + q);
		if (rx_irq < 0 || tx_irq < 0) {
			dev_err(dev,
				"failed to resolve MSI-X for queue %u (rx=%d tx=%d)\n",
				q, rx_irq, tx_irq);
			ret = (rx_irq < 0) ? rx_irq : tx_irq;
			goto err_napi;
		}

		txq->priv = priv;
		txq->q_idx = q;
		txq->hdr = (struct kosm_ring_hdr *)(slice_va + tx_ring_off);
		txq->ctrl = (struct kosm_net_ring_ctrl *)(slice_va + tx_ring_off +
							  KOSM_NET_RING_CTRL_OFF);
		txq->descs = (struct kosm_net_desc *)(slice_va + tx_ring_off +
						      KOSM_NET_RING_DESC_OFF);
		txq->arena = slice_va + tx_arena_off;
		txq->arena_size = tx_asize;
		txq->ring_entries = ring_entries;
		txq->ring_mask = ring_entries - 1u;
		txq->irq = tx_irq;
		snprintf(txq->irq_name, sizeof(txq->irq_name),
			 "kosm-net-tx%u", q);
		u64_stats_init(&txq->syncp);

		rxq->priv = priv;
		rxq->q_idx = q;
		rxq->hdr = (struct kosm_ring_hdr *)(slice_va + rx_ring_off);
		rxq->ctrl = (struct kosm_net_ring_ctrl *)(slice_va + rx_ring_off +
							  KOSM_NET_RING_CTRL_OFF);
		rxq->descs = (const struct kosm_net_desc *)(slice_va + rx_ring_off +
							    KOSM_NET_RING_DESC_OFF);
		rxq->arena = slice_va + rx_arena_off;
		rxq->arena_size = rx_asize;
		rxq->ring_entries = ring_entries;
		rxq->ring_mask = ring_entries - 1u;
		rxq->irq = rx_irq;
		snprintf(rxq->irq_name, sizeof(rxq->irq_name),
			 "kosm-net-rx%u", q);
		u64_stats_init(&rxq->syncp);

		netif_napi_add(netdev, &rxq->napi, kosm_net_poll);
	}

	auxiliary_set_drvdata(auxdev, priv);
	netif_carrier_off(netdev);

	ret = kosm_bus_register_epoch_cb(bus, KOSM_BUS_SVC_NET,
					 kosm_net_on_epoch, priv);
	if (ret) {
		dev_err(dev, "failed to register epoch callback: %d\n", ret);
		goto err_napi;
	}

	ret = register_netdev(netdev);
	if (ret) {
		dev_err(dev, "register_netdev failed: %d\n", ret);
		goto err_epoch;
	}

	dev_info(dev,
		 "%s ready: mac=%pM mtu=%u queues=%u features=%#x arena=%uK\n",
		 netdev->name, netdev->dev_addr, netdev->mtu,
		 num_queues, features, tx_asize >> 10);
	return 0;

err_epoch:
	kosm_bus_unregister_epoch_cb(bus, KOSM_BUS_SVC_NET);
err_napi:
	for (i = 0; i < q; i++)
		netif_napi_del(&priv->rxqs[i].napi);
	free_netdev(netdev);
	return ret;
}

static void kosm_net_remove(struct auxiliary_device *auxdev)
{
	struct kosm_net_priv *priv = auxiliary_get_drvdata(auxdev);
	struct net_device *netdev;
	u16 q;

	if (!priv)
		return;

	netdev = priv->netdev;
	kosm_bus_unregister_epoch_cb(priv->bus, KOSM_BUS_SVC_NET);
	unregister_netdev(netdev);

	for (q = 0; q < priv->num_queues; q++)
		netif_napi_del(&priv->rxqs[q].napi);

	free_netdev(netdev);
}

static const struct auxiliary_device_id kosm_net_id_table[] = {
	{ .name = "kosm_bus.net" },
	{ }
};
MODULE_DEVICE_TABLE(auxiliary, kosm_net_id_table);

static struct auxiliary_driver kosm_net_driver = {
	.name     = "kosm_net",
	.id_table = kosm_net_id_table,
	.probe    = kosm_net_probe,
	.remove   = kosm_net_remove,
};

module_auxiliary_driver(kosm_net_driver);

MODULE_ALIAS("auxiliary:kosm_bus.net");
MODULE_DESCRIPTION("Kosm-Bus v1.0 paravirtual multi-queue NAPI network driver");
MODULE_LICENSE("GPL");
