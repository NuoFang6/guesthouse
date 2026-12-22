/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#ifndef GH_FAST_INPUT_H
#define GH_FAST_INPUT_H

#import <AppKit/AppKit.h>
#include <stdbool.h>
#include <stdint.h>

NS_ASSUME_NONNULL_BEGIN

@class GHScreenView;

/* Burst coalescer threshold (0.5 ms = 500,000 ns): passes 1000-2000 Hz mice immediately
 * with zero delay while coalescing 4K/8K Hz sub-0.5 ms bursts cleanly. */
#define GH_FAST_INPUT_COALESCE_NS 500000ULL

typedef struct {
    double sum_x;
    double sum_y;
    uint64_t last_send_ns;
    bool flush_pending;
} GHMotionCoalescer;

bool gh_screen_fast_input_enabled(void);

/* Pure coalescer step: returns true if (out_dx, out_dy) should be emitted immediately;
 * sets *out_schedule_ns > 0 when a deferred flush should be scheduled at that deadline. */
bool gh_motion_coalescer_push(
    GHMotionCoalescer *c,
    double dx,
    double dy,
    uint64_t now_ns,
    double *out_dx,
    double *out_dy,
    uint64_t *out_schedule_ns
);

/* Drains accumulated burst deltas when a scheduled timer fires. */
bool gh_motion_coalescer_flush(
    GHMotionCoalescer *c,
    uint64_t now_ns,
    double *out_dx,
    double *out_dy
);

@interface GHFastInput : NSObject
- (instancetype)initWithView:(GHScreenView *)view;
- (void)setPointerTaken:(BOOL)taken;
- (void)updateFocusState;
- (void)updateGeometry;
- (BOOL)isRawMouseSpeaking;
- (BOOL)wasMoveHandledAtEventTimestamp:(NSTimeInterval)timestamp;
- (void)stop;
@end

NS_ASSUME_NONNULL_END

#endif
