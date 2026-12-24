// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// The device's MSI messages, as the graphics kernel delivers them. Message
// 2 is Kosmodrom's and reads no register (pvg_kosm.c). The device raises no
// other message, so no other is claimed.

#include "pvg.h"

BOOLEAN ruxnwddm_interrupt(RUXNWDDM_ADAPTER *a, ULONG message)
{
	if (message != RUXNWDDM_MSG_KOSM)
		return FALSE;
	InterlockedIncrement64(&a->irqs);
	if (a->kosm) {
		kosm_irq(a->kosm);
		a->dxgk.DxgkCbQueueDpc(a->dxgk.DeviceHandle);
	}
	return TRUE;
}

// Wakes what waits on the transport, and the flip worker waiting for a show
// to be acknowledged. The graphics kernel is also handed the notifications
// the driver raised (fences done, vertical blanks): until DxgkCbNotifyDpc
// they are not acted on.
void ruxnwddm_dpc(RUXNWDDM_ADAPTER *a)
{
	if (a->kosm) {
		kosm_dpc(a->kosm);
		if (a->video_online)
			KeSetEvent(&a->video_wake, IO_NO_INCREMENT, FALSE);
		if (a->flip.running)
			KeSetEvent(&a->flip.show_wake, IO_NO_INCREMENT, FALSE);
	}
	if (InterlockedExchange(&a->flip.immediate_pending, 0))
		KeSetEvent(&a->flip.copy_wake, IO_NO_INCREMENT, FALSE);
	a->dxgk.DxgkCbNotifyDpc(a->dxgk.DeviceHandle);
}
