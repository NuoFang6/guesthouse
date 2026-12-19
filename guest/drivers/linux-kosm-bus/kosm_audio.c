// SPDX-License-Identifier: GPL-2.0
/*
 * Kosm-Bus v1.0 paravirtual CoreAudio ALSA PCM driver (kosm_audio.ko).
 *
 * Binds to auxiliary device "kosm_bus.audio" exported by kosm_bus.ko and
 * bridges Linux ALSA PCM streams directly to the Normal Write-Back cacheable
 * BAR 4 Audio slice:
 *   Page 0 (+0x00000): struct kosm_audio_header (capabilities, format, atomic mixer)
 *   +0x10000: Playback SPSC byte-stream ring (+0x4000: 512 KiB PCM, DB 0, MSI-X 24)
 *   +0xa0000: Capture  SPSC byte-stream ring (+0x4000: 512 KiB PCM, DB 1, MSI-X 25)
 *
 * Uses ALSA vmalloc-managed DMA buffers with SNDRV_PCM_INFO_SYNC_APPLPTR so
 * PipeWire, PulseAudio, and aplay mmap() seamlessly while ops->ack() and the
 * MSI-X 24 handler stream frames directly into the BAR 4 PCM ring with zero
 * idle wakeups when stopped.
 */

#include <linux/auxiliary_bus.h>
#include <linux/compiler.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/interrupt.h>
#include <linux/kernel.h>
#include <linux/log2.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/types.h>
#include <linux/workqueue.h>
#include <asm/barrier.h>

#include <sound/control.h>
#include <sound/core.h>
#include <sound/pcm.h>
#include <sound/pcm_params.h>

#include "kosm_bus.h"

#define KOSM_AUDIO_BUFFER_BYTES_MAX (128u * 1024u)
#define KOSM_AUDIO_PERIOD_BYTES_MIN 1024u
#define KOSM_AUDIO_PERIOD_BYTES_MAX (16u * 1024u)
#define KOSM_AUDIO_PERIODS_MIN      2u
#define KOSM_AUDIO_PERIODS_MAX      16u
#define KOSM_AUDIO_MIN_INFLIGHT     1024u

struct kosm_audio_pb_stream {
	spinlock_t lock;
	struct snd_pcm_substream *substream;
	bool running;
	u32 frame_bytes;
	u32 max_inflight_frames;
	u64 hw_base_frames;
	u64 pushed_total;
	snd_pcm_uframes_t pushed_appl;
};

struct kosm_audio_cap_stream {
	spinlock_t lock;
	struct snd_pcm_substream *substream;
	bool running;
	u32 frame_bytes;
	snd_pcm_uframes_t dma_pos;
};

struct kosm_audio_chip {
	struct device *dev;
	struct kosm_bus_dev *bus;
	struct snd_card *card;
	struct snd_pcm *pcm;

	struct kosm_audio_header *hdr;
	u32 capabilities;
	bool has_capture;
	bool removing;
	u32 epoch;

	struct kosm_ring_hdr *pb_ring;
	u8 *pb_data;
	u32 pb_cap;
	u32 pb_mask;
	int pb_irq;
	bool pb_irq_requested;

	struct kosm_ring_hdr *cap_ring;
	u8 *cap_data;
	u32 cap_cap;
	u32 cap_mask;
	int cap_irq;
	bool cap_irq_requested;

	struct mutex state_lock;
	struct work_struct epoch_work;
	struct kosm_audio_pb_stream pb;
	struct kosm_audio_cap_stream cap;
};

static const struct snd_pcm_hardware kosm_audio_base_hw = {
	.info             = SNDRV_PCM_INFO_MMAP |
			    SNDRV_PCM_INFO_MMAP_VALID |
			    SNDRV_PCM_INFO_INTERLEAVED |
			    SNDRV_PCM_INFO_BLOCK_TRANSFER |
			    SNDRV_PCM_INFO_PAUSE |
			    SNDRV_PCM_INFO_RESUME |
			    SNDRV_PCM_INFO_SYNC_APPLPTR,
	.formats          = SNDRV_PCM_FMTBIT_S16_LE | SNDRV_PCM_FMTBIT_FLOAT_LE,
	.rates            = SNDRV_PCM_RATE_48000,
	.rate_min         = KOSM_AUDIO_DEFAULT_RATE,
	.rate_max         = KOSM_AUDIO_DEFAULT_RATE,
	.channels_min     = KOSM_AUDIO_DEFAULT_CHANNELS,
	.channels_max     = KOSM_AUDIO_DEFAULT_CHANNELS,
	.buffer_bytes_max = KOSM_AUDIO_BUFFER_BYTES_MAX,
	.period_bytes_min = KOSM_AUDIO_PERIOD_BYTES_MIN,
	.period_bytes_max = KOSM_AUDIO_PERIOD_BYTES_MAX,
	.periods_min      = KOSM_AUDIO_PERIODS_MIN,
	.periods_max      = KOSM_AUDIO_PERIODS_MAX,
};

/* ------------------------------------------------------------------------
 * Circular BAR 4 PCM Ring Copy Helpers
 * ------------------------------------------------------------------------ */

static snd_pcm_uframes_t kosm_audio_appl_delta(snd_pcm_uframes_t appl_ptr,
					       snd_pcm_uframes_t last_ptr,
					       snd_pcm_uframes_t boundary)
{
	if (appl_ptr >= last_ptr)
		return appl_ptr - last_ptr;
	return boundary - last_ptr + appl_ptr;
}

static void kosm_audio_ring_write(u8 *ring_data, u32 ring_cap, u32 ring_mask,
				  u64 *head_io, const u8 *src, size_t bytes)
{
	size_t pos = (size_t)(*head_io & (u64)ring_mask);
	size_t first = min(bytes, (size_t)ring_cap - pos);
	size_t second = bytes - first;

	memcpy(ring_data + pos, src, first);
	if (second)
		memcpy(ring_data, src + first, second);
	*head_io += (u64)bytes;
}

static void kosm_audio_ring_read(const u8 *ring_data, u32 ring_cap,
				 u32 ring_mask, u64 *tail_io, u8 *dst,
				 size_t bytes)
{
	size_t pos = (size_t)(*tail_io & (u64)ring_mask);
	size_t first = min(bytes, (size_t)ring_cap - pos);
	size_t second = bytes - first;

	memcpy(dst, ring_data + pos, first);
	if (second)
		memcpy(dst + first, ring_data, second);
	*tail_io += (u64)bytes;
}

static void kosm_audio_populate_hw(struct snd_pcm_hardware *hw, u32 caps,
				   u32 rate, u16 channels)
{
	u64 formats = 0;
	unsigned int rate_bit;

	*hw = kosm_audio_base_hw;

	if (caps & KOSM_AUDIO_CAP_FMT_S16_LE)
		formats |= SNDRV_PCM_FMTBIT_S16_LE;
	if (caps & KOSM_AUDIO_CAP_FMT_F32_LE)
		formats |= SNDRV_PCM_FMTBIT_FLOAT_LE;
	if (!formats)
		formats = SNDRV_PCM_FMTBIT_S16_LE;
	hw->formats = formats;

	if (!rate)
		rate = KOSM_AUDIO_DEFAULT_RATE;
	rate_bit = snd_pcm_rate_to_rate_bit(rate);
	hw->rates = (rate_bit == SNDRV_PCM_RATE_KNOT) ?
		    SNDRV_PCM_RATE_CONTINUOUS : rate_bit;
	hw->rate_min = rate;
	hw->rate_max = rate;

	if (channels < 1u || channels > 2u)
		channels = KOSM_AUDIO_DEFAULT_CHANNELS;
	hw->channels_min = channels;
	hw->channels_max = channels;
}

/* ------------------------------------------------------------------------
 * Playback Stream Operations
 * ------------------------------------------------------------------------ */

static void kosm_audio_pb_feed_locked(struct kosm_audio_chip *chip,
				      struct snd_pcm_substream *substream,
				      bool force_doorbell)
{
	struct kosm_audio_pb_stream *pb = &chip->pb;
	struct snd_pcm_runtime *runtime = substream->runtime;
	snd_pcm_uframes_t appl_ptr, avail_appl, dma_off;
	u64 head, tail, used_bytes, free_bytes, budget;
	u32 free_frames, inflight_frames;
	size_t first_frames, second_frames;

	if (unlikely(!pb->running || !runtime || !runtime->dma_area ||
		     !pb->frame_bytes || !runtime->buffer_size)) {
		if (force_doorbell)
			kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
					       KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
		return;
	}

	appl_ptr = runtime->control->appl_ptr;
	avail_appl = kosm_audio_appl_delta(appl_ptr, pb->pushed_appl,
					   runtime->boundary);
	if (avail_appl == 0 || avail_appl > runtime->buffer_size) {
		if (force_doorbell)
			kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
					       KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
		return;
	}

	head = READ_ONCE(chip->pb_ring->head);
	tail = smp_load_acquire(&chip->pb_ring->tail);
	used_bytes = head - tail;
	if (unlikely(used_bytes > (u64)chip->pb_cap)) {
		dev_warn_ratelimited(chip->dev,
				     "playback ring desync (head=%llu tail=%llu cap=%u)\n",
				     head, tail, chip->pb_cap);
		return;
	}

	free_bytes = (u64)chip->pb_cap - used_bytes;
	free_frames = (u32)(free_bytes / pb->frame_bytes);
	inflight_frames = (u32)(used_bytes / pb->frame_bytes);

	if (inflight_frames >= pb->max_inflight_frames || free_frames == 0u) {
		if (force_doorbell ||
		    READ_ONCE(chip->hdr->host_playback_running) == 0u ||
		    READ_ONCE(chip->pb_ring->cons_sleeping) != 0u)
			kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
					       KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
		return;
	}

	budget = min_t(u64, avail_appl,
		       min_t(u32, pb->max_inflight_frames - inflight_frames,
			     free_frames));

	dma_off = pb->pushed_appl % runtime->buffer_size;
	first_frames = min_t(size_t, (size_t)budget,
			     (size_t)(runtime->buffer_size - dma_off));
	second_frames = (size_t)budget - first_frames;

	kosm_audio_ring_write(chip->pb_data, chip->pb_cap, chip->pb_mask,
			      &head,
			      runtime->dma_area + dma_off * pb->frame_bytes,
			      first_frames * pb->frame_bytes);
	if (second_frames)
		kosm_audio_ring_write(chip->pb_data, chip->pb_cap,
				      chip->pb_mask, &head, runtime->dma_area,
				      second_frames * pb->frame_bytes);

	smp_store_release(&chip->pb_ring->head, head);

	pb->pushed_appl += (snd_pcm_uframes_t)budget;
	if (pb->pushed_appl >= runtime->boundary)
		pb->pushed_appl -= runtime->boundary;
	pb->pushed_total += budget;

	/* Dekker wake: ring doorbell only when host output is stopped or requested. */
	smp_mb();
	if (force_doorbell ||
	    READ_ONCE(chip->hdr->host_playback_running) == 0u ||
	    READ_ONCE(chip->pb_ring->cons_sleeping) != 0u)
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_PLAYBACK, 1u);
}

static int kosm_audio_pb_open(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct snd_pcm_runtime *runtime = substream->runtime;
	unsigned long flags;
	u32 rate;
	u16 channels;
	int ret;

	mutex_lock(&chip->state_lock);
	if (READ_ONCE(chip->removing)) {
		mutex_unlock(&chip->state_lock);
		return -ENODEV;
	}
	if (chip->pb.substream) {
		mutex_unlock(&chip->state_lock);
		return -EBUSY;
	}

	rate = READ_ONCE(chip->hdr->playback_rate);
	channels = READ_ONCE(chip->hdr->playback_channels);
	kosm_audio_populate_hw(&runtime->hw, chip->capabilities, rate, channels);

	ret = snd_pcm_hw_constraint_integer(runtime, SNDRV_PCM_HW_PARAM_PERIODS);
	if (ret < 0) {
		mutex_unlock(&chip->state_lock);
		return ret;
	}

	spin_lock_irqsave(&chip->pb.lock, flags);
	chip->pb.substream = substream;
	chip->pb.running = false;
	chip->pb.frame_bytes = 0;
	chip->pb.pushed_total = 0;
	chip->pb.pushed_appl = 0;
	spin_unlock_irqrestore(&chip->pb.lock, flags);

	mutex_unlock(&chip->state_lock);
	return 0;
}

static int kosm_audio_pb_close(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	unsigned long flags;

	mutex_lock(&chip->state_lock);
	spin_lock_irqsave(&chip->pb.lock, flags);
	chip->pb.running = false;
	chip->pb.substream = NULL;
	spin_unlock_irqrestore(&chip->pb.lock, flags);

	if (!READ_ONCE(chip->removing)) {
		smp_store_release(&chip->hdr->playback_active, 0u);
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_PLAYBACK, 0u);
		if (chip->pb_irq_requested && chip->pb_irq >= 0)
			synchronize_irq(chip->pb_irq);
	}
	mutex_unlock(&chip->state_lock);

	return 0;
}

static int kosm_audio_pb_prepare(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct snd_pcm_runtime *runtime = substream->runtime;
	unsigned long flags;
	ssize_t frame_bytes;
	u16 wire_fmt;
	u32 buf_frames, per_frames, four_periods, ring_frames, target_inflight;

	if (READ_ONCE(chip->removing))
		return -ENODEV;

	switch (runtime->format) {
	case SNDRV_PCM_FORMAT_S16_LE:
		wire_fmt = KOSM_AUDIO_FMT_S16_LE;
		break;
	case SNDRV_PCM_FORMAT_FLOAT_LE:
		wire_fmt = KOSM_AUDIO_FMT_F32_LE;
		break;
	default:
		return -EINVAL;
	}

	frame_bytes = frames_to_bytes(runtime, 1);
	if (frame_bytes <= 0 || frame_bytes > 16)
		return -EINVAL;

	buf_frames = (u32)runtime->buffer_size;
	per_frames = (u32)runtime->period_size;
	ring_frames = chip->pb_cap / (u32)frame_bytes;
	four_periods = (per_frames <= buf_frames / 4u) ?
		       (per_frames * 4u) : buf_frames;
	target_inflight = max(four_periods,
			      min(buf_frames, KOSM_AUDIO_MIN_INFLIGHT));
	target_inflight = min(target_inflight, ring_frames);

	spin_lock_irqsave(&chip->pb.lock, flags);
	chip->pb.running = false;
	chip->pb.frame_bytes = (u32)frame_bytes;
	chip->pb.max_inflight_frames = max(target_inflight, 1u);
	chip->pb.pushed_total = 0;
	chip->pb.pushed_appl = 0;

	WRITE_ONCE(chip->hdr->playback_rate, runtime->rate);
	WRITE_ONCE(chip->hdr->playback_channels, (u16)runtime->channels);
	WRITE_ONCE(chip->hdr->playback_format, wire_fmt);
	WRITE_ONCE(chip->hdr->playback_period_frames,
		   (u32)runtime->period_size);
	smp_wmb();
	spin_unlock_irqrestore(&chip->pb.lock, flags);

	return 0;
}

static int kosm_audio_pb_trigger(struct snd_pcm_substream *substream, int cmd)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct kosm_audio_pb_stream *pb = &chip->pb;
	unsigned long flags;
	u64 head, tail, used_bytes, leftover_frames;
	int ret = 0;

	spin_lock_irqsave(&pb->lock, flags);

	switch (cmd) {
	case SNDRV_PCM_TRIGGER_START:
		if (unlikely(READ_ONCE(chip->removing) || !pb->frame_bytes)) {
			ret = -ENODEV;
			break;
		}
		head = READ_ONCE(chip->pb_ring->head);
		tail = smp_load_acquire(&chip->pb_ring->tail);
		used_bytes = head - tail;
		leftover_frames = (used_bytes <= (u64)chip->pb_cap) ?
				  (used_bytes / pb->frame_bytes) : 0ULL;

		pb->hw_base_frames =
			smp_load_acquire(&chip->hdr->playback_frames_consumed) +
			leftover_frames;
		pb->pushed_total = 0;
		pb->pushed_appl = 0;
		pb->running = true;

		smp_store_release(&chip->pb_ring->irq_state, KOSM_IRQ_ARMED);
		smp_store_release(&chip->hdr->playback_active, 1u);
		kosm_audio_pb_feed_locked(chip, substream, true);
		break;

	case SNDRV_PCM_TRIGGER_RESUME:
	case SNDRV_PCM_TRIGGER_PAUSE_RELEASE:
		if (unlikely(READ_ONCE(chip->removing))) {
			ret = -ENODEV;
			break;
		}
		pb->running = true;
		smp_store_release(&chip->pb_ring->irq_state, KOSM_IRQ_ARMED);
		smp_store_release(&chip->hdr->playback_active, 1u);
		kosm_audio_pb_feed_locked(chip, substream, true);
		break;

	case SNDRV_PCM_TRIGGER_STOP:
	case SNDRV_PCM_TRIGGER_SUSPEND:
	case SNDRV_PCM_TRIGGER_PAUSE_PUSH:
		pb->running = false;
		smp_store_release(&chip->hdr->playback_active, 0u);
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_PLAYBACK, 0u);
		break;

	default:
		ret = -EINVAL;
		break;
	}

	spin_unlock_irqrestore(&pb->lock, flags);
	return ret;
}

static int kosm_audio_pb_sync_stop(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);

	mutex_lock(&chip->state_lock);
	if (!READ_ONCE(chip->removing) && chip->pb_irq_requested &&
	    chip->pb_irq >= 0)
		synchronize_irq(chip->pb_irq);
	mutex_unlock(&chip->state_lock);
	return 0;
}

static int kosm_audio_pb_ack(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	unsigned long flags;

	spin_lock_irqsave(&chip->pb.lock, flags);
	if (chip->pb.running)
		kosm_audio_pb_feed_locked(chip, substream, false);
	spin_unlock_irqrestore(&chip->pb.lock, flags);
	return 0;
}

static snd_pcm_uframes_t kosm_audio_pb_pointer(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct snd_pcm_runtime *runtime = substream->runtime;
	struct kosm_audio_pb_stream *pb = &chip->pb;
	unsigned long flags;
	u64 consumed, delta;
	snd_pcm_uframes_t pos = 0;

	if (unlikely(!runtime || !runtime->buffer_size))
		return 0;

	spin_lock_irqsave(&pb->lock, flags);
	consumed = smp_load_acquire(&chip->hdr->playback_frames_consumed);
	if (consumed <= pb->hw_base_frames)
		delta = 0;
	else
		delta = consumed - pb->hw_base_frames;
	if (delta > pb->pushed_total)
		delta = pb->pushed_total;
	pos = (snd_pcm_uframes_t)(delta % (u64)runtime->buffer_size);
	spin_unlock_irqrestore(&pb->lock, flags);

	return pos;
}

static const struct snd_pcm_ops kosm_audio_playback_ops = {
	.open      = kosm_audio_pb_open,
	.close     = kosm_audio_pb_close,
	.prepare   = kosm_audio_pb_prepare,
	.trigger   = kosm_audio_pb_trigger,
	.sync_stop = kosm_audio_pb_sync_stop,
	.pointer   = kosm_audio_pb_pointer,
	.ack       = kosm_audio_pb_ack,
};

static irqreturn_t kosm_audio_pb_irq(int irq, void *data)
{
	struct kosm_audio_chip *chip = data;
	struct snd_pcm_substream *substream;
	unsigned long flags;

	spin_lock_irqsave(&chip->pb.lock, flags);
	substream = chip->pb.running ? chip->pb.substream : NULL;
	if (substream) {
		kosm_audio_pb_feed_locked(chip, substream, false);
		smp_store_release(&chip->pb_ring->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
	}
	spin_unlock_irqrestore(&chip->pb.lock, flags);

	if (substream)
		snd_pcm_period_elapsed(substream);
	return IRQ_HANDLED;
}

/* ------------------------------------------------------------------------
 * Capture Stream Operations (Active only when KOSM_AUDIO_CAP_CAPTURE set)
 * ------------------------------------------------------------------------ */

static void kosm_audio_cap_drain_locked(struct kosm_audio_chip *chip,
					struct snd_pcm_substream *substream)
{
	struct kosm_audio_cap_stream *cap = &chip->cap;
	struct snd_pcm_runtime *runtime = substream->runtime;
	u64 head, tail, avail_bytes;
	size_t avail_frames, frames_to_copy, first_frames, second_frames;

	if (unlikely(!cap->running || !runtime || !runtime->dma_area ||
		     !cap->frame_bytes || !runtime->buffer_size))
		return;

	head = smp_load_acquire(&chip->cap_ring->head);
	tail = READ_ONCE(chip->cap_ring->tail);
	avail_bytes = head - tail;

	if (unlikely(avail_bytes > (u64)chip->cap_cap)) {
		smp_store_release(&chip->cap_ring->tail, head);
		return;
	}

	avail_frames = (size_t)(avail_bytes / cap->frame_bytes);
	if (avail_frames == 0)
		return;

	/* Bound each drain pass to one ALSA ring buffer to avoid overwriting unread frames. */
	frames_to_copy = min_t(size_t, avail_frames, (size_t)runtime->buffer_size);
	if (avail_frames > frames_to_copy)
		tail += (u64)(avail_frames - frames_to_copy) * cap->frame_bytes;

	first_frames = min_t(size_t, frames_to_copy,
			     (size_t)(runtime->buffer_size - cap->dma_pos));
	second_frames = frames_to_copy - first_frames;

	kosm_audio_ring_read(chip->cap_data, chip->cap_cap, chip->cap_mask,
			     &tail,
			     runtime->dma_area + cap->dma_pos * cap->frame_bytes,
			     first_frames * cap->frame_bytes);
	if (second_frames)
		kosm_audio_ring_read(chip->cap_data, chip->cap_cap,
				     chip->cap_mask, &tail, runtime->dma_area,
				     second_frames * cap->frame_bytes);

	smp_store_release(&chip->cap_ring->tail, tail);
	cap->dma_pos = (cap->dma_pos + frames_to_copy) % runtime->buffer_size;
}

static int kosm_audio_cap_open(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct snd_pcm_runtime *runtime = substream->runtime;
	unsigned long flags;
	u32 rate;
	u16 channels;
	int ret;

	mutex_lock(&chip->state_lock);
	if (READ_ONCE(chip->removing) || !chip->has_capture) {
		mutex_unlock(&chip->state_lock);
		return -ENODEV;
	}
	if (chip->cap.substream) {
		mutex_unlock(&chip->state_lock);
		return -EBUSY;
	}

	rate = READ_ONCE(chip->hdr->capture_rate);
	channels = READ_ONCE(chip->hdr->capture_channels);
	kosm_audio_populate_hw(&runtime->hw, chip->capabilities, rate, channels);

	ret = snd_pcm_hw_constraint_integer(runtime, SNDRV_PCM_HW_PARAM_PERIODS);
	if (ret < 0) {
		mutex_unlock(&chip->state_lock);
		return ret;
	}

	spin_lock_irqsave(&chip->cap.lock, flags);
	chip->cap.substream = substream;
	chip->cap.running = false;
	chip->cap.frame_bytes = 0;
	chip->cap.dma_pos = 0;
	spin_unlock_irqrestore(&chip->cap.lock, flags);

	mutex_unlock(&chip->state_lock);
	return 0;
}

static int kosm_audio_cap_close(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	unsigned long flags;

	mutex_lock(&chip->state_lock);
	spin_lock_irqsave(&chip->cap.lock, flags);
	chip->cap.running = false;
	chip->cap.substream = NULL;
	spin_unlock_irqrestore(&chip->cap.lock, flags);

	if (!READ_ONCE(chip->removing)) {
		smp_store_release(&chip->hdr->capture_active, 0u);
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_CAPTURE, 0u);
		if (chip->cap_irq_requested && chip->cap_irq >= 0)
			synchronize_irq(chip->cap_irq);
	}
	mutex_unlock(&chip->state_lock);

	return 0;
}

static int kosm_audio_cap_prepare(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct snd_pcm_runtime *runtime = substream->runtime;
	unsigned long flags;
	ssize_t frame_bytes;
	u16 wire_fmt;

	if (READ_ONCE(chip->removing))
		return -ENODEV;

	switch (runtime->format) {
	case SNDRV_PCM_FORMAT_S16_LE:
		wire_fmt = KOSM_AUDIO_FMT_S16_LE;
		break;
	case SNDRV_PCM_FORMAT_FLOAT_LE:
		wire_fmt = KOSM_AUDIO_FMT_F32_LE;
		break;
	default:
		return -EINVAL;
	}

	frame_bytes = frames_to_bytes(runtime, 1);
	if (frame_bytes <= 0 || frame_bytes > 16)
		return -EINVAL;

	spin_lock_irqsave(&chip->cap.lock, flags);
	chip->cap.running = false;
	chip->cap.frame_bytes = (u32)frame_bytes;
	chip->cap.dma_pos = 0;

	WRITE_ONCE(chip->hdr->capture_rate, runtime->rate);
	WRITE_ONCE(chip->hdr->capture_channels, (u16)runtime->channels);
	WRITE_ONCE(chip->hdr->capture_format, wire_fmt);
	WRITE_ONCE(chip->hdr->capture_period_frames,
		   (u32)runtime->period_size);
	smp_wmb();
	spin_unlock_irqrestore(&chip->cap.lock, flags);

	return 0;
}

static int kosm_audio_cap_trigger(struct snd_pcm_substream *substream, int cmd)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	struct kosm_audio_cap_stream *cap = &chip->cap;
	unsigned long flags;
	u64 head;
	int ret = 0;

	spin_lock_irqsave(&cap->lock, flags);

	switch (cmd) {
	case SNDRV_PCM_TRIGGER_START:
		if (unlikely(READ_ONCE(chip->removing) || !cap->frame_bytes)) {
			ret = -ENODEV;
			break;
		}
		head = smp_load_acquire(&chip->cap_ring->head);
		smp_store_release(&chip->cap_ring->tail, head);
		cap->dma_pos = 0;
		cap->running = true;

		smp_store_release(&chip->cap_ring->irq_state, KOSM_IRQ_ARMED);
		smp_store_release(&chip->hdr->capture_active, 1u);
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_CAPTURE, 1u);
		break;

	case SNDRV_PCM_TRIGGER_RESUME:
	case SNDRV_PCM_TRIGGER_PAUSE_RELEASE:
		if (unlikely(READ_ONCE(chip->removing))) {
			ret = -ENODEV;
			break;
		}
		cap->running = true;
		smp_store_release(&chip->cap_ring->irq_state, KOSM_IRQ_ARMED);
		smp_store_release(&chip->hdr->capture_active, 1u);
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_CAPTURE, 1u);
		break;

	case SNDRV_PCM_TRIGGER_STOP:
	case SNDRV_PCM_TRIGGER_SUSPEND:
	case SNDRV_PCM_TRIGGER_PAUSE_PUSH:
		cap->running = false;
		smp_store_release(&chip->hdr->capture_active, 0u);
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_CAPTURE, 0u);
		break;

	default:
		ret = -EINVAL;
		break;
	}

	spin_unlock_irqrestore(&cap->lock, flags);
	return ret;
}

static int kosm_audio_cap_sync_stop(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);

	mutex_lock(&chip->state_lock);
	if (!READ_ONCE(chip->removing) && chip->cap_irq_requested &&
	    chip->cap_irq >= 0)
		synchronize_irq(chip->cap_irq);
	mutex_unlock(&chip->state_lock);
	return 0;
}

static snd_pcm_uframes_t kosm_audio_cap_pointer(struct snd_pcm_substream *substream)
{
	struct kosm_audio_chip *chip = snd_pcm_substream_chip(substream);
	unsigned long flags;
	snd_pcm_uframes_t pos;

	spin_lock_irqsave(&chip->cap.lock, flags);
	if (chip->cap.running)
		kosm_audio_cap_drain_locked(chip, substream);
	pos = chip->cap.dma_pos;
	spin_unlock_irqrestore(&chip->cap.lock, flags);

	return pos;
}

static const struct snd_pcm_ops kosm_audio_capture_ops = {
	.open      = kosm_audio_cap_open,
	.close     = kosm_audio_cap_close,
	.prepare   = kosm_audio_cap_prepare,
	.trigger   = kosm_audio_cap_trigger,
	.sync_stop = kosm_audio_cap_sync_stop,
	.pointer   = kosm_audio_cap_pointer,
};

static irqreturn_t kosm_audio_cap_irq(int irq, void *data)
{
	struct kosm_audio_chip *chip = data;
	struct snd_pcm_substream *substream;
	unsigned long flags;

	spin_lock_irqsave(&chip->cap.lock, flags);
	substream = chip->cap.running ? chip->cap.substream : NULL;
	if (substream) {
		kosm_audio_cap_drain_locked(chip, substream);
		smp_store_release(&chip->cap_ring->irq_state, KOSM_IRQ_ARMED);
		smp_mb();
	}
	spin_unlock_irqrestore(&chip->cap.lock, flags);

	if (substream)
		snd_pcm_period_elapsed(substream);
	return IRQ_HANDLED;
}

/* ------------------------------------------------------------------------
 * ALSA Mixer Controls (Synchronized Lock-Free with Host Atomic Mixer)
 * ------------------------------------------------------------------------ */

static int kosm_audio_vol_info(struct snd_kcontrol *kcontrol,
			       struct snd_ctl_elem_info *uinfo)
{
	uinfo->type = SNDRV_CTL_ELEM_TYPE_INTEGER;
	uinfo->count = 1;
	uinfo->value.integer.min = 0;
	uinfo->value.integer.max = KOSM_AUDIO_MAX_VOLUME;
	return 0;
}

static int kosm_audio_vol_get(struct snd_kcontrol *kcontrol,
			      struct snd_ctl_elem_value *ucontrol)
{
	struct kosm_audio_chip *chip = snd_kcontrol_chip(kcontrol);
	u32 vol;

	if (READ_ONCE(chip->removing))
		return -ENODEV;

	vol = smp_load_acquire(&chip->hdr->mixer_volume);
	if (vol > KOSM_AUDIO_MAX_VOLUME)
		vol = KOSM_AUDIO_MAX_VOLUME;
	ucontrol->value.integer.value[0] = (long)vol;
	return 0;
}

static int kosm_audio_vol_put(struct snd_kcontrol *kcontrol,
			      struct snd_ctl_elem_value *ucontrol)
{
	struct kosm_audio_chip *chip = snd_kcontrol_chip(kcontrol);
	long val = ucontrol->value.integer.value[0];
	u32 cur;

	if (READ_ONCE(chip->removing))
		return -ENODEV;

	if (val < 0 || val > (long)KOSM_AUDIO_MAX_VOLUME)
		return -EINVAL;

	cur = smp_load_acquire(&chip->hdr->mixer_volume);
	if (cur == (u32)val)
		return 0;

	smp_store_release(&chip->hdr->mixer_volume, (u32)val);
	return 1;
}

static int kosm_audio_mute_info(struct snd_kcontrol *kcontrol,
				struct snd_ctl_elem_info *uinfo)
{
	uinfo->type = SNDRV_CTL_ELEM_TYPE_BOOLEAN;
	uinfo->count = 1;
	uinfo->value.integer.min = 0;
	uinfo->value.integer.max = 1;
	return 0;
}

static int kosm_audio_mute_get(struct snd_kcontrol *kcontrol,
			       struct snd_ctl_elem_value *ucontrol)
{
	struct kosm_audio_chip *chip = snd_kcontrol_chip(kcontrol);
	u32 muted;

	if (READ_ONCE(chip->removing))
		return -ENODEV;

	muted = smp_load_acquire(&chip->hdr->mixer_muted);
	ucontrol->value.integer.value[0] = muted ? 0 : 1;
	return 0;
}

static int kosm_audio_mute_put(struct snd_kcontrol *kcontrol,
			       struct snd_ctl_elem_value *ucontrol)
{
	struct kosm_audio_chip *chip = snd_kcontrol_chip(kcontrol);
	u32 new_muted = ucontrol->value.integer.value[0] ? 0u : 1u;
	u32 cur;

	if (READ_ONCE(chip->removing))
		return -ENODEV;

	cur = smp_load_acquire(&chip->hdr->mixer_muted);
	if (cur == new_muted)
		return 0;

	smp_store_release(&chip->hdr->mixer_muted, new_muted);
	return 1;
}

static const struct snd_kcontrol_new kosm_audio_vol_ctl = {
	.iface = SNDRV_CTL_ELEM_IFACE_MIXER,
	.name  = "Master Playback Volume",
	.info  = kosm_audio_vol_info,
	.get   = kosm_audio_vol_get,
	.put   = kosm_audio_vol_put,
};

static const struct snd_kcontrol_new kosm_audio_mute_ctl = {
	.iface = SNDRV_CTL_ELEM_IFACE_MIXER,
	.name  = "Master Playback Switch",
	.info  = kosm_audio_mute_info,
	.get   = kosm_audio_mute_get,
	.put   = kosm_audio_mute_put,
};

/* ------------------------------------------------------------------------
 * Host Reset / Epoch Notification
 * ------------------------------------------------------------------------ */

static void kosm_audio_epoch_work(struct work_struct *work)
{
	struct kosm_audio_chip *chip =
		container_of(work, struct kosm_audio_chip, epoch_work);

	mutex_lock(&chip->state_lock);
	if (!READ_ONCE(chip->removing)) {
		if (chip->pb.substream && READ_ONCE(chip->pb.running))
			snd_pcm_stop_xrun(chip->pb.substream);
		if (chip->cap.substream && READ_ONCE(chip->cap.running))
			snd_pcm_stop_xrun(chip->cap.substream);
	}
	mutex_unlock(&chip->state_lock);
}

static void kosm_audio_on_epoch(void *ctx, u32 new_epoch)
{
	struct kosm_audio_chip *chip = ctx;

	WRITE_ONCE(chip->epoch, new_epoch);
	if (!READ_ONCE(chip->removing))
		schedule_work(&chip->epoch_work);
}

/* ------------------------------------------------------------------------
 * Auxiliary Driver Probe & Remove
 * ------------------------------------------------------------------------ */

static int kosm_audio_bind_ring(u8 *slice_base, u64 slice_len, u32 ring_off,
				u32 ring_cap, struct kosm_ring_hdr **out_hdr,
				u8 **out_data, u32 *out_cap, u32 *out_mask)
{
	struct kosm_ring_hdr *ring;
	u32 data_off = KOSM_AUDIO_RING_DATA_OFF;
	u32 magic;

	if (!ring_cap || !is_power_of_2(ring_cap) ||
	    ring_cap < KOSM_BUS_PAGE_SIZE ||
	    (ring_off & (KOSM_BUS_PAGE_SIZE - 1u)) != 0u)
		return -EINVAL;

	if ((u64)ring_off + (u64)data_off + (u64)ring_cap > slice_len)
		return -EINVAL;

	ring = (struct kosm_ring_hdr *)(slice_base + ring_off);
	magic = smp_load_acquire(&ring->magic);
	if (magic == KOSM_BUS_RING_MAGIC) {
		u32 hdr_data_off = READ_ONCE(ring->data_offset);
		u32 hdr_data_size = READ_ONCE(ring->data_size);

		if (hdr_data_off < sizeof(struct kosm_ring_hdr) ||
		    hdr_data_size != ring_cap ||
		    (u64)ring_off + (u64)hdr_data_off + (u64)hdr_data_size > slice_len)
			return -EINVAL;
		data_off = hdr_data_off;
	} else if (magic != 0u) {
		return -EINVAL;
	}

	*out_hdr = ring;
	*out_data = (u8 *)ring + data_off;
	*out_cap = ring_cap;
	*out_mask = ring_cap - 1u;
	return 0;
}

static int kosm_audio_probe(struct auxiliary_device *auxdev,
			    const struct auxiliary_device_id *id)
{
	struct kosm_bus_aux_dev *kaux = to_kosm_bus_aux_dev(auxdev);
	struct kosm_bus_dev *bus = kaux->bus;
	struct device *dev = &auxdev->dev;
	struct snd_card *card = NULL;
	struct kosm_audio_chip *chip;
	struct kosm_audio_header *hdr;
	struct snd_pcm *pcm;
	u8 *slice_base;
	u64 slice_off, slice_len;
	u32 magic, version, pb_off, pb_cap, cap_off, cap_cap;
	u32 pb_msix, cap_msix;
	int ret, irq;

	slice_off = (kaux->desc.shm_size >= KOSM_BUS_BAR4_AUDIO_SIZE) ?
		    kaux->desc.shm_offset : KOSM_BUS_BAR4_AUDIO_OFFSET;
	slice_len = (kaux->desc.shm_size >= KOSM_BUS_BAR4_AUDIO_SIZE) ?
		    kaux->desc.shm_size : KOSM_BUS_BAR4_AUDIO_SIZE;

	slice_base = kosm_bus_bar4_va(bus, slice_off, slice_len);
	if (!slice_base) {
		dev_err(dev, "BAR 4 audio slice (%#llx+%#llx) unavailable\n",
			slice_off, slice_len);
		return -ENODEV;
	}

	hdr = (struct kosm_audio_header *)slice_base;
	magic = smp_load_acquire(&hdr->magic);
	version = READ_ONCE(hdr->version);
	if (magic != KOSM_AUDIO_MAGIC || version != KOSM_AUDIO_VERSION) {
		dev_err(dev, "invalid audio header: magic=%#x version=%u\n",
			magic, version);
		return -EINVAL;
	}

	ret = snd_card_new(dev, -1, "KosmAudio", THIS_MODULE,
			   sizeof(*chip), &card);
	if (ret < 0)
		return ret;

	chip = card->private_data;
	chip->dev = dev;
	chip->bus = bus;
	chip->card = card;
	chip->hdr = hdr;
	chip->capabilities = READ_ONCE(hdr->capabilities);
	chip->has_capture = (chip->capabilities & KOSM_AUDIO_CAP_CAPTURE) != 0u;
	chip->pb_irq = -1;
	chip->cap_irq = -1;
	mutex_init(&chip->state_lock);
	spin_lock_init(&chip->pb.lock);
	spin_lock_init(&chip->cap.lock);
	INIT_WORK(&chip->epoch_work, kosm_audio_epoch_work);
	auxiliary_set_drvdata(auxdev, chip);

	pb_off = READ_ONCE(hdr->playback_ring_off);
	pb_cap = READ_ONCE(hdr->playback_ring_cap);
	ret = kosm_audio_bind_ring(slice_base, slice_len, pb_off, pb_cap,
				   &chip->pb_ring, &chip->pb_data,
				   &chip->pb_cap, &chip->pb_mask);
	if (ret) {
		dev_err(dev, "invalid playback ring geometry (off=%#x cap=%#x)\n",
			pb_off, pb_cap);
		goto err_card;
	}

	if (chip->has_capture) {
		cap_off = READ_ONCE(hdr->capture_ring_off);
		cap_cap = READ_ONCE(hdr->capture_ring_cap);
		ret = kosm_audio_bind_ring(slice_base, slice_len,
					   cap_off, cap_cap,
					   &chip->cap_ring, &chip->cap_data,
					   &chip->cap_cap, &chip->cap_mask);
		if (ret) {
			dev_warn(dev, "invalid capture ring geometry; disabling capture\n");
			chip->has_capture = false;
		}
	}

	strscpy(card->driver, "KosmAudio", sizeof(card->driver));
	strscpy(card->shortname, "Kosm-Bus Audio", sizeof(card->shortname));
	strscpy(card->longname, "Guesthouse Kosm-Bus CoreAudio PCM",
		sizeof(card->longname));

	ret = snd_pcm_new(card, "Kosm-Bus PCM", 0, 1,
			  chip->has_capture ? 1 : 0, &pcm);
	if (ret < 0)
		goto err_card;

	pcm->private_data = chip;
	pcm->info_flags = 0;
	strscpy(pcm->name, "Kosm-Bus PCM", sizeof(pcm->name));
	chip->pcm = pcm;

	snd_pcm_set_ops(pcm, SNDRV_PCM_STREAM_PLAYBACK,
			&kosm_audio_playback_ops);
	if (chip->has_capture)
		snd_pcm_set_ops(pcm, SNDRV_PCM_STREAM_CAPTURE,
				&kosm_audio_capture_ops);

	snd_pcm_set_managed_buffer_all(pcm, SNDRV_DMA_TYPE_VMALLOC, NULL, 0, 0);

	ret = snd_ctl_add(card, snd_ctl_new1(&kosm_audio_vol_ctl, chip));
	if (ret < 0)
		goto err_card;
	ret = snd_ctl_add(card, snd_ctl_new1(&kosm_audio_mute_ctl, chip));
	if (ret < 0)
		goto err_card;

	pb_msix = (kaux->desc.msix_count >= 1u) ?
		  kaux->desc.msix_base : KOSM_BUS_MSIX_AUDIO_PLAYBACK;
	irq = kosm_bus_irq_vector(bus, pb_msix);
	if (irq < 0) {
		ret = irq;
		dev_err(dev, "failed to resolve playback MSI-X %u: %d\n",
			pb_msix, ret);
		goto err_card;
	}
	ret = request_irq(irq, kosm_audio_pb_irq, 0, "kosm-audio-pb", chip);
	if (ret) {
		dev_err(dev, "failed to request playback IRQ %d: %d\n",
			irq, ret);
		goto err_card;
	}
	chip->pb_irq = irq;
	chip->pb_irq_requested = true;

	if (chip->has_capture) {
		cap_msix = (kaux->desc.msix_count >= 2u) ?
			   (kaux->desc.msix_base + 1u) :
			   KOSM_BUS_MSIX_AUDIO_CAPTURE;
		irq = kosm_bus_irq_vector(bus, cap_msix);
		if (irq < 0) {
			ret = irq;
			dev_err(dev, "failed to resolve capture MSI-X %u: %d\n",
				cap_msix, ret);
			goto err_pb_irq;
		}
		ret = request_irq(irq, kosm_audio_cap_irq, 0,
				  "kosm-audio-cap", chip);
		if (ret) {
			dev_err(dev, "failed to request capture IRQ %d: %d\n",
				irq, ret);
			goto err_pb_irq;
		}
		chip->cap_irq = irq;
		chip->cap_irq_requested = true;
	}

	ret = kosm_bus_register_epoch_cb(bus, KOSM_BUS_SVC_AUDIO,
					 kosm_audio_on_epoch, chip);
	if (ret) {
		dev_err(dev, "failed to register epoch callback: %d\n", ret);
		goto err_cap_irq;
	}

	ret = snd_card_register(card);
	if (ret < 0) {
		dev_err(dev, "snd_card_register failed: %d\n", ret);
		goto err_epoch;
	}

	dev_info(dev,
		 "Kosm-Bus Audio ready (%u Hz %uch, pb_ring=%uK, capture=%s, msix=%u)\n",
		 READ_ONCE(hdr->playback_rate),
		 READ_ONCE(hdr->playback_channels),
		 chip->pb_cap >> 10,
		 chip->has_capture ? "on" : "off",
		 pb_msix);
	return 0;

err_epoch:
	kosm_bus_unregister_epoch_cb(bus, KOSM_BUS_SVC_AUDIO);
	cancel_work_sync(&chip->epoch_work);
err_cap_irq:
	if (chip->cap_irq_requested) {
		free_irq(chip->cap_irq, chip);
		chip->cap_irq_requested = false;
	}
err_pb_irq:
	if (chip->pb_irq_requested) {
		free_irq(chip->pb_irq, chip);
		chip->pb_irq_requested = false;
	}
err_card:
	snd_card_free(card);
	return ret;
}

static void kosm_audio_remove(struct auxiliary_device *auxdev)
{
	struct kosm_audio_chip *chip = auxiliary_get_drvdata(auxdev);

	if (!chip)
		return;

	WRITE_ONCE(chip->removing, true);
	snd_card_disconnect(chip->card);

	kosm_bus_unregister_epoch_cb(chip->bus, KOSM_BUS_SVC_AUDIO);
	cancel_work_sync(&chip->epoch_work);

	smp_store_release(&chip->hdr->playback_active, 0u);
	smp_store_release(&chip->hdr->capture_active, 0u);
	WRITE_ONCE(chip->pb_ring->irq_state, KOSM_IRQ_FIRED);
	if (chip->cap_ring)
		WRITE_ONCE(chip->cap_ring->irq_state, KOSM_IRQ_FIRED);
	smp_mb();

	kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
			       KOSM_AUDIO_QUEUE_PLAYBACK, 0u);
	if (chip->has_capture)
		kosm_bus_ring_doorbell(chip->bus, KOSM_BUS_SVC_AUDIO,
				       KOSM_AUDIO_QUEUE_CAPTURE, 0u);

	mutex_lock(&chip->state_lock);
	if (chip->cap_irq_requested) {
		free_irq(chip->cap_irq, chip);
		chip->cap_irq_requested = false;
		chip->cap_irq = -1;
	}
	if (chip->pb_irq_requested) {
		free_irq(chip->pb_irq, chip);
		chip->pb_irq_requested = false;
		chip->pb_irq = -1;
	}
	mutex_unlock(&chip->state_lock);

	snd_card_free(chip->card);
}

static const struct auxiliary_device_id kosm_audio_id_table[] = {
	{ .name = "kosm_bus.audio" },
	{ }
};
MODULE_DEVICE_TABLE(auxiliary, kosm_audio_id_table);

static struct auxiliary_driver kosm_audio_driver = {
	.name     = "kosm_audio",
	.id_table = kosm_audio_id_table,
	.probe    = kosm_audio_probe,
	.remove   = kosm_audio_remove,
};

module_auxiliary_driver(kosm_audio_driver);

MODULE_ALIAS("auxiliary:kosm_bus.audio");
MODULE_DESCRIPTION("Kosm-Bus v1.0 paravirtual CoreAudio ALSA PCM driver");
MODULE_LICENSE("GPL");
