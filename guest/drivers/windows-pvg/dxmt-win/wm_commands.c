// SPDX-License-Identifier: MIT
//
// winemetal's queues, command buffers and encoders, which are Kosmodrom's
// (wm_kosm_cb.c, wm_kosm_enc.c).

#include "wm_internal.h"

// ---------------------------------------------------------------------
// Queues, command buffers and encoders.

obj_handle_t MTLDevice_newCommandQueue(obj_handle_t dev, uint64_t maxCommandBufferCount)
{
	CALLED();
	(void)dev;
	(void)maxCommandBufferCount;
	return wm_kosm_new_queue();
}

obj_handle_t MTLCommandQueue_commandBuffer(obj_handle_t queue)
{
	CALLED();
	return wm_kosm_new_command_buffer(queue);
}

obj_handle_t MTLCommandBuffer_renderCommandEncoder(obj_handle_t cmdbuf, struct WMTRenderPassInfo *info)
{
	CALLED();
	return wm_kosm_begin_render(cmdbuf, info);
}

obj_handle_t MTLCommandBuffer_blitCommandEncoder(obj_handle_t cmdbuf)
{
	CALLED();
	return wm_kosm_begin_blit(cmdbuf);
}

obj_handle_t MTLCommandBuffer_computeCommandEncoder(obj_handle_t cmdbuf, bool concurrent)
{
	CALLED();
	return wm_kosm_begin_compute(cmdbuf, concurrent);
}

void MTLRenderCommandEncoder_encodeCommands(obj_handle_t encoder, const struct wmtcmd_base *cmd_head)
{
	CALLED();
	wm_kosm_encode_render(encoder, cmd_head);
}

void MTLBlitCommandEncoder_encodeCommands(obj_handle_t encoder, const struct wmtcmd_base *cmd_head)
{
	CALLED();
	wm_kosm_encode_blit(encoder, cmd_head);
}

void MTLComputeCommandEncoder_encodeCommands(obj_handle_t encoder, const struct wmtcmd_base *cmd_head)
{
	CALLED();
	wm_kosm_encode_compute(encoder, cmd_head);
}

void MTLCommandEncoder_endEncoding(obj_handle_t encoder)
{
	CALLED();
	wm_kosm_end_encoding(encoder);
}

void MTLCommandEncoder_setLabel(obj_handle_t encoder, obj_handle_t label)
{
	CALLED();
	(void)encoder;
	(void)label;
}

void MTLCommandBuffer_encodeSignalEvent(obj_handle_t cmdbuf, obj_handle_t event, uint64_t value)
{
	CALLED();
	wm_kosm_cb_signal_event(cmdbuf, event, value);
}

void MTLCommandBuffer_encodeWaitForEvent(obj_handle_t cmdbuf, obj_handle_t event, uint64_t value)
{
	CALLED();
	wm_kosm_cb_wait_event(cmdbuf, event, value);
}

void MTLCommandBuffer_commit(obj_handle_t cmdbuf)
{
	CALLED();
	wm_kosm_cb_commit(cmdbuf);
}

void MTLCommandBuffer_waitUntilCompleted(obj_handle_t cmdbuf)
{
	CALLED();
	wm_kosm_cb_wait(cmdbuf);
}

enum WMTCommandBufferStatus MTLCommandBuffer_status(obj_handle_t cmdbuf)
{
	CALLED();
	return wm_kosm_cb_status(cmdbuf);
}

obj_handle_t MTLCommandBuffer_error(obj_handle_t cmdbuf)
{
	CALLED();
	return wm_kosm_cb_error(cmdbuf);
}

obj_handle_t MTLCommandBuffer_logs(obj_handle_t cmdbuf)
{
	CALLED();
	(void)cmdbuf;
	return 0;
}
