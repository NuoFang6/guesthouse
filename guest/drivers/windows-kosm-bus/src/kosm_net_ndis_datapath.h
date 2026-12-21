/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * NetAdapterCx multi-queue TX/RX datapath, queue lifecycle, and offload
 * callbacks for kosmnet.sys (included by kosm_net_ndis.c).
 */

#pragma once

/* ------------------------------------------------------------------------
 * NetAdapterCx Multi-Queue TX Datapath (with TX Doorbell Batching)
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmNetTxQueueAdvance(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_TX_QUEUE txq = KosmNetGetQueueRef(PacketQueue)->Tx;
	NET_RING *pr;
	NET_RING *fr;
	uint32_t curEpoch;

	if (!txq || !txq->Hdr || !txq->Rings)
		return;

	pr = NetRingCollectionGetPacketRing(txq->Rings);
	fr = NetRingCollectionGetFragmentRing(txq->Rings);

	curEpoch = KosmLoadAcquire32(&txq->Hdr->epoch);
	if (curEpoch != txq->Epoch) {
		txq->Epoch = curEpoch;
		txq->Head = KosmReadOnce64(&txq->Hdr->head);
		txq->ArenaHead = KosmReadOnce32(&txq->Ctrl->arena_tail);
		if (txq->ArenaHead >= txq->ArenaSize)
			txq->ArenaHead = 0u;
		txq->PendingKick = 0u;
	}

	while (pr->BeginIndex != pr->EndIndex) {
		NET_PACKET *pkt = NetRingGetPacketAtIndex(pr, pr->BeginIndex);
		uint32_t totalLen = 0u;
		uint32_t alignedLen;
		uint32_t dataOff = 0u;
		uint32_t arenaNext = 0u;
		BOOLEAN wrapped = FALSE;
		struct kosm_net_desc desc;
		uint16_t flags = 0u;
		uint32_t fIdx;
		uint32_t copyPos;
		uint32_t slot;
		USHORT fi;

		if (pkt->Ignore) {
			pr->BeginIndex = NetRingIncrementIndex(pr, pr->BeginIndex);
			continue;
		}

		fIdx = pkt->FragmentIndex;
		for (fi = 0; fi < pkt->FragmentCount; fi++) {
			NET_FRAGMENT *frag = NetRingGetFragmentAtIndex(fr, fIdx);

			totalLen += (uint32_t)frag->ValidLength;
			fIdx = NetRingIncrementIndex(fr, fIdx);
		}

		if (totalLen == 0u || totalLen > KOSM_NET_MAX_FRAME_LEN) {
			InterlockedIncrement64(&txq->Drops);
			fr->BeginIndex = fIdx;
			fr->NextIndex = fr->BeginIndex;
			pr->BeginIndex = NetRingIncrementIndex(pr, pr->BeginIndex);
			pr->NextIndex = pr->BeginIndex;
			continue;
		}

		alignedLen = KosmAlignUp32(
			totalLen < KOSM_NET_ETH_HLEN ? KOSM_NET_ETH_HLEN : totalLen,
			KOSM_NET_ARENA_ALIGN);

		if (!KosmNetTxTryReserve(txq, alignedLen,
					 &dataOff, &arenaNext, &wrapped)) {
			/* Dekker stall handshake with host TX consumer */
			KosmWriteOnce32(&txq->Hdr->prod_sleeping, 1u);
			KosmStoreRelease32(&txq->Hdr->irq_state, KOSM_IRQ_ARMED);
			KosmMb();

			if (KosmNetTxTryReserve(txq, alignedLen,
						&dataOff, &arenaNext, &wrapped)) {
				KosmWriteOnce32(&txq->Hdr->prod_sleeping, 0u);
			} else {
				KosmWriteOnce64(&txq->Hdr->prod_full,
						KosmReadOnce64(&txq->Hdr->prod_full) + 1ULL);
				KosmNetKickTx(txq);
				break;
			}
		}

		/* Linearize NetAdapterCx packet fragments into BAR 4 circular arena */
		copyPos = 0u;
		fIdx = pkt->FragmentIndex;
		for (fi = 0; fi < pkt->FragmentCount; fi++) {
			NET_FRAGMENT *frag = NetRingGetFragmentAtIndex(fr, fIdx);
			NET_FRAGMENT_VIRTUAL_ADDRESS *fragVa =
				NetExtensionGetFragmentVirtualAddress(&txq->VaExt, fIdx);
			const UCHAR *src = (const UCHAR *)fragVa->VirtualAddress + frag->Offset;
			uint32_t fragLen = (uint32_t)frag->ValidLength;

			if (fragLen > 0u) {
				RtlCopyMemory(txq->Arena + dataOff + copyPos, src, fragLen);
				copyPos += fragLen;
			}
			fIdx = NetRingIncrementIndex(fr, fIdx);
		}

		if (totalLen < KOSM_NET_ETH_HLEN) {
			RtlZeroMemory(txq->Arena + dataOff + totalLen,
				      KOSM_NET_ETH_HLEN - totalLen);
			totalLen = KOSM_NET_ETH_HLEN;
		}

		RtlZeroMemory(&desc, sizeof(desc));
		desc.data_off = dataOff;
		desc.data_len = totalLen;
		desc.arena_next = arenaNext;

		if (wrapped)
			flags |= KOSM_NET_DESC_F_WRAPPED;

		if (txq->ChecksumExt.Enabled) {
			NET_PACKET_CHECKSUM *csum =
				NetExtensionGetPacketChecksum(&txq->ChecksumExt, pr->BeginIndex);

			if (csum->Layer4 == NetPacketTxChecksumActionRequired) {
				uint16_t l4Off = (uint16_t)(pkt->Layout.Layer2HeaderLength +
							    pkt->Layout.Layer3HeaderLength);
				flags |= KOSM_NET_DESC_F_NEEDS_CSUM;
				desc.csum_start = l4Off;
				desc.csum_offset = (pkt->Layout.Layer4Type == NetPacketLayer4TypeTcp)
							   ? 16u : 6u;
			}
		}

		if (txq->GsoExt.Enabled) {
			NET_PACKET_GSO *gso =
				NetExtensionGetPacketGso(&txq->GsoExt, pr->BeginIndex);

			if (gso->TCP.Mss > 0u) {
				if (pkt->Layout.Layer3Type == NetPacketLayer3TypeIPv4NoOptions ||
				    pkt->Layout.Layer3Type == NetPacketLayer3TypeIPv4WithOptions ||
				    pkt->Layout.Layer3Type == NetPacketLayer3TypeIPv4UnspecifiedOptions) {
					flags |= KOSM_NET_DESC_F_GSO_TCPV4;
				} else {
					flags |= KOSM_NET_DESC_F_GSO_TCPV6;
				}
				desc.gso_size = (uint16_t)gso->TCP.Mss;
				desc.hdr_len = (uint16_t)(pkt->Layout.Layer2HeaderLength +
							  pkt->Layout.Layer3HeaderLength +
							  pkt->Layout.Layer4HeaderLength);
			}
		}

		desc.flags = flags;

		slot = (uint32_t)(txq->Head & (uint64_t)txq->RingMask);
		txq->Descs[slot] = desc;
		txq->ArenaHead = arenaNext;
		txq->Head++;
		txq->PendingKick++;

		KosmStoreRelease64(&txq->Hdr->head, txq->Head);

		InterlockedIncrement64(&txq->Packets);
		InterlockedAdd64(&txq->Bytes, (LONG64)totalLen);

		/* Release consumed packet and fragment descriptors back to OS */
		fr->BeginIndex = fIdx;
		fr->NextIndex = fr->BeginIndex;
		pr->BeginIndex = NetRingIncrementIndex(pr, pr->BeginIndex);
		pr->NextIndex = pr->BeginIndex;

		if (txq->PendingKick >= KOSM_NET_TX_KICK_BATCH)
			KosmNetKickTx(txq);
	}

	if (txq->PendingKick > 0u)
		KosmNetKickTx(txq);
}

static VOID NTAPI KosmNetTxQueueSetNotificationEnabled(
	_In_ NETPACKETQUEUE PacketQueue,
	_In_ BOOLEAN NotificationEnabled)
{
	PKOSM_NET_TX_QUEUE txq = KosmNetGetQueueRef(PacketQueue)->Tx;

	if (!txq || !txq->Hdr)
		return;

	KosmStoreRelease32(&txq->Hdr->irq_state,
			   NotificationEnabled ? KOSM_IRQ_ARMED : KOSM_IRQ_FIRED);
	KosmMb();
}

static VOID NTAPI KosmNetTxQueueCancel(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_TX_QUEUE txq = KosmNetGetQueueRef(PacketQueue)->Tx;
	NET_RING *pr;
	NET_RING *fr;

	if (!txq || !txq->Rings)
		return;

	pr = NetRingCollectionGetPacketRing(txq->Rings);
	fr = NetRingCollectionGetFragmentRing(txq->Rings);
	pr->BeginIndex = pr->EndIndex;
	fr->BeginIndex = fr->EndIndex;
}

/* ------------------------------------------------------------------------
 * NetAdapterCx Multi-Queue RX Datapath
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmNetRxQueueAdvance(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_RX_QUEUE rxq = KosmNetGetQueueRef(PacketQueue)->Rx;
	PKOSM_NET_ADAPTER_CONTEXT adapter;
	NET_RING *pr;
	NET_RING *fr;
	uint64_t head;
	uint64_t avail;
	uint64_t origTail;
	uint32_t curEpoch;

	if (!rxq || !rxq->Hdr || !rxq->Rings)
		return;

	adapter = rxq->Adapter;
	pr = NetRingCollectionGetPacketRing(rxq->Rings);
	fr = NetRingCollectionGetFragmentRing(rxq->Rings);

	curEpoch = KosmLoadAcquire32(&rxq->Hdr->epoch);
	if (curEpoch != rxq->Epoch) {
		rxq->Epoch = curEpoch;
		rxq->Tail = KosmReadOnce64(&rxq->Hdr->tail);
		rxq->ArenaTail = KosmReadOnce32(&rxq->Ctrl->arena_tail);
		if (rxq->ArenaTail >= rxq->ArenaSize)
			rxq->ArenaTail = 0u;
	}

	origTail = rxq->Tail;
	head = KosmLoadAcquire64(&rxq->Hdr->head);
	avail = KosmRingAvailable(head, rxq->Tail);

	if (avail > (uint64_t)rxq->RingEntries) {
		rxq->Tail = head;
		rxq->ArenaTail = KosmReadOnce32(&rxq->Ctrl->arena_tail);
		if (rxq->ArenaTail >= rxq->ArenaSize)
			rxq->ArenaTail = 0u;
		InterlockedIncrement64(&rxq->Drops);
		avail = 0ULL;
	}

	while (avail > 0ULL &&
	       pr->BeginIndex != pr->EndIndex &&
	       fr->BeginIndex != fr->EndIndex) {
		struct kosm_net_desc desc;
		uint32_t slot = (uint32_t)(rxq->Tail & (uint64_t)rxq->RingMask);
		NET_PACKET *pkt = NetRingGetPacketAtIndex(pr, pr->BeginIndex);
		NET_FRAGMENT *frag = NetRingGetFragmentAtIndex(fr, fr->BeginIndex);
		NET_FRAGMENT_VIRTUAL_ADDRESS *fragVa =
			NetExtensionGetFragmentVirtualAddress(&rxq->VaExt, fr->BeginIndex);

		RtlCopyMemory(&desc, &rxq->Descs[slot], sizeof(desc));
		rxq->Tail++;
		avail--;

		if (desc.data_len < KOSM_NET_ETH_HLEN ||
		    desc.data_len > KOSM_NET_MAX_FRAME_LEN ||
		    (uint64_t)desc.data_off + (uint64_t)desc.data_len > (uint64_t)rxq->ArenaSize ||
		    desc.arena_next >= rxq->ArenaSize ||
		    frag->Offset >= frag->Capacity ||
		    (uint64_t)desc.data_len > (frag->Capacity - frag->Offset)) {
			InterlockedIncrement64(&rxq->Drops);
			if (desc.arena_next < rxq->ArenaSize)
				rxq->ArenaTail = desc.arena_next;
			continue;
		}

		RtlCopyMemory((UCHAR *)fragVa->VirtualAddress + frag->Offset,
			      rxq->Arena + desc.data_off,
			      desc.data_len);
		frag->ValidLength = desc.data_len;

		RtlZeroMemory(&pkt->Layout, sizeof(pkt->Layout));
		pkt->Layout.Layer2Type = NetPacketLayer2TypeEthernet;
		pkt->Layout.Layer2HeaderLength = KOSM_NET_ETH_HLEN;
		pkt->FragmentIndex = fr->BeginIndex;
		pkt->FragmentCount = 1u;
		pkt->Ignore = 0u;

		if (rxq->ChecksumExt.Enabled &&
		    (desc.flags & KOSM_NET_DESC_F_DATA_VALID) != 0u) {
			NET_PACKET_CHECKSUM *csum =
				NetExtensionGetPacketChecksum(&rxq->ChecksumExt, pr->BeginIndex);
			csum->Layer3 = NetPacketRxChecksumEvaluationValid;
			csum->Layer4 = NetPacketRxChecksumEvaluationValid;
		}

		rxq->ArenaTail = desc.arena_next;
		InterlockedIncrement64(&rxq->Packets);
		InterlockedAdd64(&rxq->Bytes, (LONG64)desc.data_len);

		fr->BeginIndex = NetRingIncrementIndex(fr, fr->BeginIndex);
		fr->NextIndex = fr->BeginIndex;
		pr->BeginIndex = NetRingIncrementIndex(pr, pr->BeginIndex);
		pr->NextIndex = pr->BeginIndex;
	}

	if (rxq->Tail != origTail) {
		KosmStoreRelease32(&rxq->Ctrl->arena_tail, rxq->ArenaTail);
		KosmStoreRelease64(&rxq->Hdr->tail, rxq->Tail);

		/* Dekker wakeup if host stalled waiting for RX ring/arena room */
		KosmMb();
		if (KosmReadOnce32(&rxq->Hdr->prod_sleeping) != 0u) {
			adapter->BusIf.RingDoorbell(adapter->BusIf.InterfaceHeader.Context,
						    KOSM_BUS_SVC_NET,
						    kosm_net_rx_queue(rxq->QueueIdx),
						    (ULONG)rxq->Tail);
		}
	}
}

static VOID NTAPI KosmNetRxQueueSetNotificationEnabled(
	_In_ NETPACKETQUEUE PacketQueue,
	_In_ BOOLEAN NotificationEnabled)
{
	PKOSM_NET_RX_QUEUE rxq = KosmNetGetQueueRef(PacketQueue)->Rx;

	if (!rxq || !rxq->Hdr)
		return;

	if (!NotificationEnabled) {
		KosmStoreRelease32(&rxq->Hdr->irq_state, KOSM_IRQ_FIRED);
		return;
	}

	if (KosmRingArmIrqAndCheck(rxq->Hdr, rxq->Tail)) {
		KosmStoreRelease32(&rxq->Hdr->irq_state, KOSM_IRQ_FIRED);
		NetRxQueueNotifyMoreReceivedPacketsAvailable(PacketQueue);
	}
}

static VOID NTAPI KosmNetRxQueueCancel(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_RX_QUEUE rxq = KosmNetGetQueueRef(PacketQueue)->Rx;
	NET_RING *pr;
	NET_RING *fr;

	if (!rxq || !rxq->Rings)
		return;

	pr = NetRingCollectionGetPacketRing(rxq->Rings);
	fr = NetRingCollectionGetFragmentRing(rxq->Rings);
	while (pr->BeginIndex != pr->EndIndex) {
		NET_PACKET *pkt = NetRingGetPacketAtIndex(pr, pr->BeginIndex);
		pkt->Ignore = 1u;
		pr->BeginIndex = NetRingIncrementIndex(pr, pr->BeginIndex);
	}
	fr->BeginIndex = fr->EndIndex;
}

/* ------------------------------------------------------------------------
 * NetAdapterCx Queue Lifecycle & Offload Configuration Callbacks
 * ------------------------------------------------------------------------ */

static VOID NTAPI KosmNetTxQueueStart(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_TX_QUEUE txq = KosmNetGetQueueRef(PacketQueue)->Tx;
	PKOSM_NET_ADAPTER_CONTEXT devCtx;

	if (!txq || !txq->Hdr || !txq->Adapter)
		return;
	devCtx = txq->Adapter;

	txq->Epoch = KosmLoadAcquire32(&txq->Hdr->epoch);
	txq->Head = KosmReadOnce64(&txq->Hdr->head);
	txq->ArenaHead = KosmReadOnce32(&txq->Ctrl->arena_tail);
	if (txq->ArenaHead >= txq->ArenaSize)
		txq->ArenaHead = 0u;
	txq->PendingKick = 0u;

	KosmWriteOnce32(&txq->Hdr->prod_sleeping, 0u);
	KosmStoreRelease32(&txq->Hdr->irq_state, KOSM_IRQ_ARMED);
	KosmMb();

	if (!txq->MsixRegistered && devCtx->BusIfAcquired) {
		if (NT_SUCCESS(devCtx->BusIf.RegisterMsixHandler(
			    devCtx->BusIf.InterfaceHeader.Context,
			    txq->MsixVector, NULL, KosmNetTxMsixDpc, txq))) {
			txq->MsixRegistered = TRUE;
		}
	}
}

static VOID NTAPI KosmNetTxQueueStop(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_TX_QUEUE txq = KosmNetGetQueueRef(PacketQueue)->Tx;
	PKOSM_NET_ADAPTER_CONTEXT devCtx;

	if (!txq)
		return;
	devCtx = txq->Adapter;

	if (txq->Hdr) {
		KosmStoreRelease32(&txq->Hdr->irq_state, KOSM_IRQ_FIRED);
		KosmWriteOnce32(&txq->Hdr->prod_sleeping, 0u);
		KosmMb();
	}
	if (txq->MsixRegistered && devCtx && devCtx->BusIfAcquired) {
		devCtx->BusIf.UnregisterMsixHandler(
			devCtx->BusIf.InterfaceHeader.Context,
			txq->MsixVector);
		txq->MsixRegistered = FALSE;
	}
	KeFlushQueuedDpcs();
}

static VOID NTAPI KosmNetRxQueueStart(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_RX_QUEUE rxq = KosmNetGetQueueRef(PacketQueue)->Rx;
	PKOSM_NET_ADAPTER_CONTEXT devCtx;

	if (!rxq || !rxq->Hdr || !rxq->Adapter)
		return;
	devCtx = rxq->Adapter;

	rxq->Epoch = KosmLoadAcquire32(&rxq->Hdr->epoch);
	rxq->Tail = KosmReadOnce64(&rxq->Hdr->tail);
	rxq->ArenaTail = KosmReadOnce32(&rxq->Ctrl->arena_tail);
	if (rxq->ArenaTail >= rxq->ArenaSize)
		rxq->ArenaTail = 0u;

	if (!rxq->MsixRegistered && devCtx->BusIfAcquired) {
		if (NT_SUCCESS(devCtx->BusIf.RegisterMsixHandler(
			    devCtx->BusIf.InterfaceHeader.Context,
			    rxq->MsixVector, NULL, KosmNetRxMsixDpc, rxq))) {
			rxq->MsixRegistered = TRUE;
		}
	}

	if (KosmRingArmIrqAndCheck(rxq->Hdr, rxq->Tail)) {
		KosmStoreRelease32(&rxq->Hdr->irq_state, KOSM_IRQ_FIRED);
		NetRxQueueNotifyMoreReceivedPacketsAvailable(rxq->NetQueue);
	}
}

static VOID NTAPI KosmNetRxQueueStop(_In_ NETPACKETQUEUE PacketQueue)
{
	PKOSM_NET_RX_QUEUE rxq = KosmNetGetQueueRef(PacketQueue)->Rx;
	PKOSM_NET_ADAPTER_CONTEXT devCtx;

	if (!rxq)
		return;
	devCtx = rxq->Adapter;

	if (rxq->Hdr) {
		KosmStoreRelease32(&rxq->Hdr->irq_state, KOSM_IRQ_FIRED);
		KosmMb();
	}
	if (rxq->MsixRegistered && devCtx && devCtx->BusIfAcquired) {
		devCtx->BusIf.UnregisterMsixHandler(
			devCtx->BusIf.InterfaceHeader.Context,
			rxq->MsixVector);
		rxq->MsixRegistered = FALSE;
	}
	KeFlushQueuedDpcs();
}

static VOID NTAPI KosmNetQueueCleanup(_In_ WDFOBJECT QueueObject)
{
	PKOSM_NET_QUEUE_REF ref = KosmNetGetQueueRef(QueueObject);

	if (!ref)
		return;
	if (ref->Tx) {
		KosmNetTxQueueStop((NETPACKETQUEUE)QueueObject);
		ref->Tx->NetQueue = NULL;
		ref->Tx->Rings = NULL;
		ref->Tx = NULL;
	}
	if (ref->Rx) {
		KosmNetRxQueueStop((NETPACKETQUEUE)QueueObject);
		ref->Rx->NetQueue = NULL;
		ref->Rx->Rings = NULL;
		ref->Rx = NULL;
	}
}

static VOID NTAPI KosmNetEvtOffloadSetTxChecksum(
	_In_ NETADAPTER Adapter,
	_In_ NETOFFLOAD Offload)
{
	PKOSM_NET_ADAPTER_CONTEXT devCtx = KosmNetGetAdapterRef(Adapter)->Adapter;

	if (!devCtx)
		return;
	devCtx->TxCsumIpv4Enabled = NetOffloadIsTxChecksumIPv4Enabled(Offload);
	devCtx->TxCsumTcpEnabled = NetOffloadIsTxChecksumTcpEnabled(Offload);
	devCtx->TxCsumUdpEnabled = NetOffloadIsTxChecksumUdpEnabled(Offload);
}

static VOID NTAPI KosmNetEvtOffloadSetRxChecksum(
	_In_ NETADAPTER Adapter,
	_In_ NETOFFLOAD Offload)
{
	PKOSM_NET_ADAPTER_CONTEXT devCtx = KosmNetGetAdapterRef(Adapter)->Adapter;

	if (!devCtx)
		return;
	devCtx->RxCsumIpv4Enabled = NetOffloadIsRxChecksumIPv4Enabled(Offload);
	devCtx->RxCsumTcpEnabled = NetOffloadIsRxChecksumTcpEnabled(Offload);
	devCtx->RxCsumUdpEnabled = NetOffloadIsRxChecksumUdpEnabled(Offload);
}

static VOID NTAPI KosmNetEvtOffloadSetGso(
	_In_ NETADAPTER Adapter,
	_In_ NETOFFLOAD Offload)
{
	PKOSM_NET_ADAPTER_CONTEXT devCtx = KosmNetGetAdapterRef(Adapter)->Adapter;

	if (!devCtx)
		return;
	devCtx->GsoV4Enabled = NetOffloadIsLsoIPv4Enabled(Offload);
	devCtx->GsoV6Enabled = NetOffloadIsLsoIPv6Enabled(Offload);
}

static NTSTATUS NTAPI KosmNetEvtCreateTxQueue(
	_In_ NETADAPTER Adapter,
	_Inout_ NETTXQUEUE_INIT *TxQueueInit)
{
	PKOSM_NET_ADAPTER_CONTEXT devCtx = KosmNetGetAdapterRef(Adapter)->Adapter;
	ULONG qIdx = NetTxQueueInitGetQueueId(TxQueueInit);
	PKOSM_NET_TX_QUEUE txq;
	NET_PACKET_QUEUE_CONFIG qCfg;
	WDF_OBJECT_ATTRIBUTES attrs;
	NET_EXTENSION_QUERY extQuery;
	NTSTATUS status;

	if (qIdx >= devCtx->NumQueues)
		return STATUS_INVALID_PARAMETER;

	txq = &devCtx->TxQueues[qIdx];

	NET_PACKET_QUEUE_CONFIG_INIT(&qCfg,
				     KosmNetTxQueueAdvance,
				     KosmNetTxQueueSetNotificationEnabled,
				     KosmNetTxQueueCancel);
	qCfg.EvtStart = KosmNetTxQueueStart;
	qCfg.EvtStop = KosmNetTxQueueStop;

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_NET_QUEUE_REF);
	attrs.EvtCleanupCallback = KosmNetQueueCleanup;

	status = NetTxQueueCreate(TxQueueInit, &attrs, &qCfg, &txq->NetQueue);
	if (!NT_SUCCESS(status))
		return status;

	KosmNetGetQueueRef(txq->NetQueue)->Tx = txq;
	KosmNetGetQueueRef(txq->NetQueue)->Rx = NULL;
	txq->Rings = NetTxQueueGetRingCollection(txq->NetQueue);

	NET_EXTENSION_QUERY_INIT(&extQuery,
				 NET_FRAGMENT_EXTENSION_VIRTUAL_ADDRESS_NAME,
				 NET_FRAGMENT_EXTENSION_VIRTUAL_ADDRESS_VERSION_1,
				 NetExtensionTypeFragment);
	NetTxQueueGetExtension(txq->NetQueue, &extQuery, &txq->VaExt);

	NET_EXTENSION_QUERY_INIT(&extQuery,
				 NET_PACKET_EXTENSION_CHECKSUM_NAME,
				 NET_PACKET_EXTENSION_CHECKSUM_VERSION_1,
				 NetExtensionTypePacket);
	NetTxQueueGetExtension(txq->NetQueue, &extQuery, &txq->ChecksumExt);

	NET_EXTENSION_QUERY_INIT(&extQuery,
				 NET_PACKET_EXTENSION_GSO_NAME,
				 NET_PACKET_EXTENSION_GSO_VERSION_1,
				 NetExtensionTypePacket);
	NetTxQueueGetExtension(txq->NetQueue, &extQuery, &txq->GsoExt);

	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmNetEvtCreateRxQueue(
	_In_ NETADAPTER Adapter,
	_Inout_ NETRXQUEUE_INIT *RxQueueInit)
{
	PKOSM_NET_ADAPTER_CONTEXT devCtx = KosmNetGetAdapterRef(Adapter)->Adapter;
	ULONG qIdx = NetRxQueueInitGetQueueId(RxQueueInit);
	PKOSM_NET_RX_QUEUE rxq;
	NET_PACKET_QUEUE_CONFIG qCfg;
	WDF_OBJECT_ATTRIBUTES attrs;
	NET_EXTENSION_QUERY extQuery;
	NTSTATUS status;

	if (qIdx >= devCtx->NumQueues)
		return STATUS_INVALID_PARAMETER;

	rxq = &devCtx->RxQueues[qIdx];

	NET_PACKET_QUEUE_CONFIG_INIT(&qCfg,
				     KosmNetRxQueueAdvance,
				     KosmNetRxQueueSetNotificationEnabled,
				     KosmNetRxQueueCancel);
	qCfg.EvtStart = KosmNetRxQueueStart;
	qCfg.EvtStop = KosmNetRxQueueStop;

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_NET_QUEUE_REF);
	attrs.EvtCleanupCallback = KosmNetQueueCleanup;

	status = NetRxQueueCreate(RxQueueInit, &attrs, &qCfg, &rxq->NetQueue);
	if (!NT_SUCCESS(status))
		return status;

	KosmNetGetQueueRef(rxq->NetQueue)->Tx = NULL;
	KosmNetGetQueueRef(rxq->NetQueue)->Rx = rxq;
	rxq->Rings = NetRxQueueGetRingCollection(rxq->NetQueue);

	NET_EXTENSION_QUERY_INIT(&extQuery,
				 NET_FRAGMENT_EXTENSION_VIRTUAL_ADDRESS_NAME,
				 NET_FRAGMENT_EXTENSION_VIRTUAL_ADDRESS_VERSION_1,
				 NetExtensionTypeFragment);
	NetRxQueueGetExtension(rxq->NetQueue, &extQuery, &rxq->VaExt);

	NET_EXTENSION_QUERY_INIT(&extQuery,
				 NET_PACKET_EXTENSION_CHECKSUM_NAME,
				 NET_PACKET_EXTENSION_CHECKSUM_VERSION_1,
				 NetExtensionTypePacket);
	NetRxQueueGetExtension(rxq->NetQueue, &extQuery, &rxq->ChecksumExt);

	return STATUS_SUCCESS;
}
