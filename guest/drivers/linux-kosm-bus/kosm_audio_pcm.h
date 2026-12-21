/* SPDX-License-Identifier: GPL-2.0 */
#pragma once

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
