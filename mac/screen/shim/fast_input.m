/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
/* Off-main-thread high-rate raw input capture for Guesthouse Screen on macOS:
 *  - Pointer-captured mode: attaches to GCMouse devices on a QOS_CLASS_USER_INTERACTIVE
 *    serial GCD queue, coalescing sub-0.5 ms bursts (4K/8K Hz mice -> <=2000 Hz) while
 *    forwarding 1000-2000 Hz deltas directly to the lock-free input_ring with zero
 *    AppKit main-thread bounce.
 *  - Focused desktop mode: disables AppKit mouse coalescing (NSEvent.mouseCoalescingEnabled)
 *    when AppKit delivers raw moves, or runs a listen-only CGEventTap on a dedicated
 *    user-interactive thread when listen-event access is granted.
 *  - Opt-out via GUESTHOUSE_SCREEN_FAST_INPUT=0.
 */
#import "fast_input.h"
#import "screen_objc.h"

#import <ApplicationServices/ApplicationServices.h>
#import <GameController/GameController.h>
#import <math.h>
#import <os/lock.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>

static bool parse_fast_input_env(const char *val) {
    if (!val || val[0] == '\0') return true;
    if (strcmp(val, "0") == 0 || strcasecmp(val, "false") == 0 ||
        strcasecmp(val, "off") == 0 || strcasecmp(val, "no") == 0) {
        return false;
    }
    return true;
}

bool gh_screen_fast_input_enabled(void) {
    static bool enabled = true;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        enabled = parse_fast_input_env(getenv("GUESTHOUSE_SCREEN_FAST_INPUT"));
    });
    return enabled;
}

static inline uint64_t monotonic_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

bool gh_motion_coalescer_push(
    GHMotionCoalescer *c,
    double dx,
    double dy,
    uint64_t now_ns,
    double *out_dx,
    double *out_dy,
    uint64_t *out_schedule_ns)
{
    *out_dx = 0.0;
    *out_dy = 0.0;
    *out_schedule_ns = 0;

    if (!isfinite(dx) || !isfinite(dy) || (dx == 0.0 && dy == 0.0)) {
        return false;
    }

    c->sum_x += dx;
    c->sum_y += dy;

    uint64_t deadline = c->last_send_ns + GH_FAST_INPUT_COALESCE_NS;
    if (c->last_send_ns == 0 || now_ns >= deadline) {
        *out_dx = c->sum_x;
        *out_dy = c->sum_y;
        c->sum_x = 0.0;
        c->sum_y = 0.0;
        c->last_send_ns = now_ns;
        c->flush_pending = false;
        return (*out_dx != 0.0 || *out_dy != 0.0);
    }

    if (!c->flush_pending) {
        c->flush_pending = true;
        *out_schedule_ns = deadline;
    }
    return false;
}

bool gh_motion_coalescer_flush(
    GHMotionCoalescer *c,
    uint64_t now_ns,
    double *out_dx,
    double *out_dy)
{
    *out_dx = c->sum_x;
    *out_dy = c->sum_y;
    c->sum_x = 0.0;
    c->sum_y = 0.0;
    c->flush_pending = false;
    if (*out_dx != 0.0 || *out_dy != 0.0) {
        c->last_send_ns = now_ns;
        return true;
    }
    return false;
}

/* Snapshot of view geometry in Quartz top-left screen coordinates, shared with the tap thread. */
typedef struct {
    bool active;
    bool pointer_taken;
    CGRect view_cg_frame;
    CGSize view_bounds;
    CGRect pill_cg_frame;
    bool has_pill_frame;
    uint64_t last_tap_ts_ns;
    GHScreenCallbacks cb;
} GHTapSnapshot;

static bool cg_point_to_view(
    CGPoint loc,
    CGRect view_cg,
    CGSize bounds,
    CGRect pill_cg,
    bool has_pill,
    bool clamp,
    double *out_x,
    double *out_y)
{
    if (view_cg.size.width <= 0.0 || view_cg.size.height <= 0.0 ||
        bounds.width <= 0.0 || bounds.height <= 0.0 ||
        !isfinite(loc.x) || !isfinite(loc.y)) {
        return false;
    }
    if (!clamp) {
        if (!CGRectContainsPoint(view_cg, loc)) return false;
        if (has_pill && !CGRectIsEmpty(pill_cg) && CGRectContainsPoint(pill_cg, loc)) return false;
    }
    double fx = (loc.x - view_cg.origin.x) / view_cg.size.width;
    double fy = (loc.y - view_cg.origin.y) / view_cg.size.height;
    if (fx < 0.0) fx = 0.0;
    if (fx > 1.0) fx = 1.0;
    if (fy < 0.0) fy = 0.0;
    if (fy > 1.0) fy = 1.0;
    *out_x = fx * bounds.width;
    *out_y = fy * bounds.height;
    return true;
}

static CGEventRef gh_fast_input_tap_cb(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *userInfo);

@interface GHFastInput () {
    __weak GHScreenView *_view;
    dispatch_queue_t _inputQueue;
    os_unfair_lock _lock;

    BOOL _enabled;
    BOOL _pointerTaken;
    BOOL _rawMouseActive;
    uint64_t _captureGen;
    GHMotionCoalescer _coalescer;
    _Atomic uint64_t _lastRawMouseNs;
    id _Nullable _mouseConnectObs;

    /* Optional off-main-thread CGEventTap for free desktop pointer motion */
    GHTapSnapshot _snap;
    BOOL _tapWanted;
    BOOL _tapRunning;
    NSThread *_Nullable _tapThread;
    CFRunLoopRef _Nullable _tapRunLoop;
    CFMachPortRef _Nullable _tapPort;
    CFRunLoopSourceRef _Nullable _tapSource;
}
- (void)handleTapType:(CGEventType)type event:(CGEventRef)event;
@end

static CGEventRef gh_fast_input_tap_cb(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *userInfo)
{
    (void)proxy;
    GHFastInput *fi = (__bridge GHFastInput *)userInfo;
    if (!fi) return event;
    [fi handleTapType:type event:event];
    return event;
}

@implementation GHFastInput

- (instancetype)initWithView:(GHScreenView *)view {
    self = [super init];
    if (!self) return nil;
    _view = view;
    _enabled = gh_screen_fast_input_enabled();
    _lock = OS_UNFAIR_LOCK_INIT;
    dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(
        DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0);
    _inputQueue = dispatch_queue_create("com.ruxn.guesthouse.fast-input", attr);
    atomic_init(&_lastRawMouseNs, 0);
    return self;
}

- (void)dealloc {
    [self stop];
}

- (BOOL)isRawMouseSpeaking {
    if (!_enabled) return NO;
    uint64_t last = atomic_load_explicit(&_lastRawMouseNs, memory_order_acquire);
    if (last == 0) return NO;
    uint64_t now = monotonic_ns();
    return now >= last && (now - last) < 250000000ULL;
}

- (BOOL)wasMoveHandledAtEventTimestamp:(NSTimeInterval)timestamp {
    if (!_enabled || !isfinite(timestamp) || timestamp <= 0.0) return NO;
    uint64_t evNs = (uint64_t)llround(timestamp * 1e9);
    os_unfair_lock_lock(&_lock);
    uint64_t lastNs = _snap.last_tap_ts_ns;
    os_unfair_lock_unlock(&_lock);
    if (lastNs == 0) return NO;
    return evNs <= lastNs + 1500000ULL;
}

- (void)setPointerTaken:(BOOL)taken {
    if (!_enabled) return;
    _pointerTaken = taken;
    if (taken) {
        [self startRawMice];
    } else {
        [self stopRawMice];
    }
    [self updateFocusState];
}

- (void)startRawMice {
    if (_rawMouseActive) return;
    _rawMouseActive = YES;

    GHScreenView *v = _view;
    GHScreenCallbacks cb = v ? v.cb : (GHScreenCallbacks){0};

    os_unfair_lock_lock(&_lock);
    _captureGen += 1;
    uint64_t gen = _captureGen;
    memset(&_coalescer, 0, sizeof(_coalescer));
    _snap.cb = cb;
    os_unfair_lock_unlock(&_lock);

    for (GCMouse *mouse in [GCMouse mice]) {
        [self attachMouse:mouse generation:gen];
    }
    __weak GHFastInput *weakSelf = self;
    _mouseConnectObs = [NSNotificationCenter.defaultCenter
        addObserverForName:GCMouseDidConnectNotification
                    object:nil
                     queue:NSOperationQueue.mainQueue
                usingBlock:^(NSNotification *n) {
                    GHFastInput *strong = weakSelf;
                    if (!strong || !strong->_rawMouseActive) return;
                    GCMouse *m = n.object;
                    if ([m isKindOfClass:[GCMouse class]]) {
                        os_unfair_lock_lock(&strong->_lock);
                        uint64_t curGen = strong->_captureGen;
                        os_unfair_lock_unlock(&strong->_lock);
                        [strong attachMouse:m generation:curGen];
                        [strong updateMouseCoalescing];
                    }
                }];
}

- (void)stopRawMice {
    if (!_rawMouseActive) return;
    _rawMouseActive = NO;
    if (_mouseConnectObs) {
        [NSNotificationCenter.defaultCenter removeObserver:_mouseConnectObs];
        _mouseConnectObs = nil;
    }
    for (GCMouse *mouse in [GCMouse mice]) {
        mouse.mouseInput.mouseMovedHandler = nil;
    }
    os_unfair_lock_lock(&_lock);
    _captureGen += 1;
    memset(&_coalescer, 0, sizeof(_coalescer));
    os_unfair_lock_unlock(&_lock);
    atomic_store_explicit(&_lastRawMouseNs, 0, memory_order_release);
}

- (void)attachMouse:(GCMouse *)mouse generation:(uint64_t)gen {
    mouse.handlerQueue = _inputQueue;
    __weak GHFastInput *weakSelf = self;
    mouse.mouseInput.mouseMovedHandler = ^(GCMouseInput *mi, float deltaX, float deltaY) {
        (void)mi;
        if (deltaX == 0.0f && deltaY == 0.0f) return;
        GHFastInput *strong = weakSelf;
        if (!strong) return;

        uint64_t now = monotonic_ns();
        /* GCMouse reports +Y upward; AppKit and QEMU expect +Y downward. */
        double dx = (double)deltaX;
        double dy = -(double)deltaY;

        double emitX = 0.0, emitY = 0.0;
        uint64_t schedNs = 0;
        GHScreenCallbacks cb = {0};

        os_unfair_lock_lock(&strong->_lock);
        if (!strong->_rawMouseActive || strong->_captureGen != gen) {
            os_unfair_lock_unlock(&strong->_lock);
            return;
        }
        atomic_store_explicit(&strong->_lastRawMouseNs, now, memory_order_release);
        bool emitNow = gh_motion_coalescer_push(
            &strong->_coalescer, dx, dy, now, &emitX, &emitY, &schedNs);
        cb = strong->_snap.cb;
        os_unfair_lock_unlock(&strong->_lock);

        if (emitNow && cb.on_mouse_motion) {
            cb.on_mouse_motion(cb.ctx, emitX, emitY);
        } else if (schedNs > 0) {
            int64_t delay = (schedNs > now) ? (int64_t)(schedNs - now) : 0;
            dispatch_after(
                dispatch_time(DISPATCH_TIME_NOW, delay),
                strong->_inputQueue,
                ^{
                    GHFastInput *s2 = weakSelf;
                    if (!s2) return;
                    double fx = 0.0, fy = 0.0;
                    GHScreenCallbacks cb2 = {0};
                    os_unfair_lock_lock(&s2->_lock);
                    bool active = (s2->_rawMouseActive && s2->_captureGen == gen);
                    bool have = active && gh_motion_coalescer_flush(&s2->_coalescer, monotonic_ns(), &fx, &fy);
                    cb2 = s2->_snap.cb;
                    os_unfair_lock_unlock(&s2->_lock);
                    if (have && cb2.on_mouse_motion) {
                        cb2.on_mouse_motion(cb2.ctx, fx, fy);
                    }
                });
        }
    };
}

- (void)updateGeometry {
    if (!_enabled) return;
    GHScreenView *v = _view;
    NSWindow *win = v ? v.window : nil;
    CGRect viewCG = CGRectZero;
    CGRect pillCG = CGRectZero;
    bool hasPill = false;
    CGSize bounds = CGSizeZero;

    if (v && win && NSScreen.screens.count > 0) {
        CGFloat primaryH = NSScreen.screens.firstObject.frame.size.height;
        if (primaryH > 0.0) {
            NSRect winRect = [v convertRect:v.bounds toView:nil];
            NSRect scrRect = [win convertRectToScreen:winRect];
            viewCG = CGRectMake(scrRect.origin.x,
                                primaryH - NSMaxY(scrRect),
                                scrRect.size.width,
                                scrRect.size.height);
            bounds = v.bounds.size;
            if (v.pillView && !v.pillView.hidden && v.pillView.alphaValue > 0.01) {
                NSRect pWin = [v.pillView convertRect:v.pillView.bounds toView:nil];
                NSRect pScr = [win convertRectToScreen:pWin];
                pillCG = CGRectMake(pScr.origin.x,
                                    primaryH - NSMaxY(pScr),
                                    pScr.size.width,
                                    pScr.size.height);
                hasPill = true;
            }
        }
    }

    os_unfair_lock_lock(&_lock);
    _snap.view_cg_frame = viewCG;
    _snap.view_bounds = bounds;
    _snap.pill_cg_frame = pillCG;
    _snap.has_pill_frame = hasPill;
    if (v) _snap.cb = v.cb;
    os_unfair_lock_unlock(&_lock);
}

- (void)updateFocusState {
    if (!_enabled) return;
    GHScreenView *v = _view;
    NSWindow *win = v ? v.window : nil;
    BOOL focused = (v != nil && win != nil && NSApp.active && win.keyWindow && !win.attachedSheet);

    [self updateGeometry];

    BOOL wantTap = focused && !_pointerTaken && CGPreflightListenEventAccess();

    os_unfair_lock_lock(&_lock);
    BOOL wasActive = _snap.active;
    _snap.active = focused;
    _snap.pointer_taken = _pointerTaken;
    if (!focused && wasActive) {
        _snap.last_tap_ts_ns = 0;
    }
    os_unfair_lock_unlock(&_lock);

    if (wantTap) {
        [self ensureTapStarted];
    } else {
        [self stopTap];
    }
    [self updateMouseCoalescing];
}

- (void)updateMouseCoalescing {
    if (![NSThread isMainThread]) return;
    GHScreenView *v = _view;
    NSWindow *win = v ? v.window : nil;
    BOOL focused = (v != nil && win != nil && NSApp.active && win.keyWindow && !win.attachedSheet);
    if (!_enabled || !focused) {
        NSEvent.mouseCoalescingEnabled = YES;
        return;
    }
    os_unfair_lock_lock(&_lock);
    BOOL tapUp = _tapRunning;
    os_unfair_lock_unlock(&_lock);

    /* Disable AppKit mouse coalescing when AppKit itself carries raw motion (no GCMouse while
     * pointer-captured, or no listen-only CGEventTap on the free desktop). When GCMouse or
     * CGEventTap already delivers raw off-main-thread input, keep AppKit coalesced so WindowServer
     * does not spam discarded 4K/8K events on the main thread. */
    BOOL appKitNeedsRaw = _pointerTaken ? ([GCMouse mice].count == 0) : !tapUp;
    NSEvent.mouseCoalescingEnabled = !appKitNeedsRaw;
}

- (void)ensureTapStarted {
    os_unfair_lock_lock(&_lock);
    if (_tapWanted) {
        os_unfair_lock_unlock(&_lock);
        return;
    }
    _tapWanted = YES;
    os_unfair_lock_unlock(&_lock);

    NSThread *t = [[NSThread alloc] initWithTarget:self selector:@selector(tapThreadMain) object:nil];
    t.name = @"guesthouse.fast-input-tap";
    t.qualityOfService = NSQualityOfServiceUserInteractive;
    os_unfair_lock_lock(&_lock);
    _tapThread = t;
    os_unfair_lock_unlock(&_lock);
    [t start];
}

- (void)stopTap {
    CFRunLoopRef rl = NULL;
    CFMachPortRef port = NULL;
    CFRunLoopSourceRef src = NULL;

    os_unfair_lock_lock(&_lock);
    _tapWanted = NO;
    _tapRunning = NO;
    rl = _tapRunLoop;
    port = _tapPort;
    src = _tapSource;
    _tapRunLoop = NULL;
    _tapPort = NULL;
    _tapSource = NULL;
    _tapThread = nil;
    _snap.last_tap_ts_ns = 0;
    os_unfair_lock_unlock(&_lock);

    if (port) {
        CGEventTapEnable(port, false);
        CFMachPortInvalidate(port);
    }
    if (rl) {
        if (src) CFRunLoopRemoveSource(rl, src, kCFRunLoopCommonModes);
        CFRunLoopStop(rl);
    }
}

- (void)tapThreadMain {
    @autoreleasepool {
        CGEventMask mask =
            CGEventMaskBit(kCGEventMouseMoved) |
            CGEventMaskBit(kCGEventLeftMouseDragged) |
            CGEventMaskBit(kCGEventRightMouseDragged) |
            CGEventMaskBit(kCGEventOtherMouseDragged);

        CFMachPortRef port = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionListenOnly,
            mask,
            gh_fast_input_tap_cb,
            (__bridge void *)self);
        if (!port) {
            os_unfair_lock_lock(&_lock);
            _tapWanted = NO;
            _tapRunning = NO;
            _tapThread = nil;
            os_unfair_lock_unlock(&_lock);
            dispatch_async(dispatch_get_main_queue(), ^{ [self updateMouseCoalescing]; });
            return;
        }

        CFRunLoopRef rl = CFRunLoopGetCurrent();
        CFRunLoopSourceRef src = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, port, 0);

        os_unfair_lock_lock(&_lock);
        BOOL keep = _tapWanted && (src != NULL);
        if (keep) {
            _tapPort = port;
            _tapSource = src;
            _tapRunLoop = rl;
            _tapRunning = YES;
        }
        os_unfair_lock_unlock(&_lock);

        if (!keep) {
            if (src) CFRelease(src);
            CGEventTapEnable(port, false);
            CFMachPortInvalidate(port);
            CFRelease(port);
            return;
        }

        CFRunLoopAddSource(rl, src, kCFRunLoopCommonModes);
        CGEventTapEnable(port, true);
        dispatch_async(dispatch_get_main_queue(), ^{ [self updateMouseCoalescing]; });

        CFRunLoopRun();

        CFRunLoopRemoveSource(rl, src, kCFRunLoopCommonModes);
        CGEventTapEnable(port, false);
        CFMachPortInvalidate(port);
        CFRelease(src);
        CFRelease(port);
    }
}

- (void)handleTapType:(CGEventType)type event:(CGEventRef)event {
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        os_unfair_lock_lock(&_lock);
        CFMachPortRef port = _tapPort;
        os_unfair_lock_unlock(&_lock);
        if (port) CGEventTapEnable(port, true);
        return;
    }

    bool dragging = (type == kCGEventLeftMouseDragged ||
                     type == kCGEventRightMouseDragged ||
                     type == kCGEventOtherMouseDragged);
    CGPoint loc = CGEventGetLocation(event);
    uint64_t tsNs = (uint64_t)CGEventGetTimestamp(event);

    double vx = 0.0, vy = 0.0, vw = 0.0, vh = 0.0;
    void (*fn)(void *, double, double, double, double) = NULL;
    void *ctx = NULL;

    os_unfair_lock_lock(&_lock);
    if (_snap.active && !_snap.pointer_taken && _snap.cb.on_mouse_move_fast) {
        if (cg_point_to_view(loc, _snap.view_cg_frame, _snap.view_bounds,
                             _snap.pill_cg_frame, _snap.has_pill_frame, dragging,
                             &vx, &vy)) {
            if (tsNs >= _snap.last_tap_ts_ns) _snap.last_tap_ts_ns = tsNs;
            vw = _snap.view_bounds.width;
            vh = _snap.view_bounds.height;
            fn = _snap.cb.on_mouse_move_fast;
            ctx = _snap.cb.ctx;
        }
    }
    os_unfair_lock_unlock(&_lock);

    if (fn) {
        fn(ctx, vx, vy, vw, vh);
    }
}

- (void)stop {
    [self stopRawMice];
    [self stopTap];
    if ([NSThread isMainThread]) {
        NSEvent.mouseCoalescingEnabled = YES;
    } else {
        dispatch_async(dispatch_get_main_queue(), ^{ NSEvent.mouseCoalescingEnabled = YES; });
    }
}

@end

int gh_screen_test_fast_input(void) {
    /* 1. Env parser defaults ON and honors explicit opt-out. */
    if (!parse_fast_input_env(NULL) || !parse_fast_input_env("") || !parse_fast_input_env("1")) {
        return -1;
    }
    if (parse_fast_input_env("0") || parse_fast_input_env("false") || parse_fast_input_env("off")) {
        return -2;
    }

    /* 2. 1000 Hz events (1 ms apart) emit immediately with zero added delay. */
    GHMotionCoalescer c = {0};
    double ox = 0.0, oy = 0.0;
    uint64_t sched = 0;
    double sumX = 0.0, sumY = 0.0;
    int emitted = 0;
    for (int i = 0; i < 10; i++) {
        uint64_t t = 1000000000ULL + (uint64_t)i * 1000000ULL;
        if (gh_motion_coalescer_push(&c, 2.0, -1.0, t, &ox, &oy, &sched)) {
            emitted++;
            sumX += ox;
            sumY += oy;
        }
        if (sched != 0) return -3;
    }
    if (emitted != 10 || fabs(sumX - 20.0) > 1e-6 || fabs(sumY + 10.0) > 1e-6) return -4;

    /* 3. 8000 Hz burst (125 us apart) coalesces inside 0.5 ms window with zero lost counts. */
    memset(&c, 0, sizeof(c));
    sumX = 0.0;
    sumY = 0.0;
    emitted = 0;
    int scheduled = 0;
    for (int i = 0; i < 8; i++) {
        uint64_t t = 2000000000ULL + (uint64_t)i * 125000ULL;
        if (gh_motion_coalescer_push(&c, 1.5, -0.5, t, &ox, &oy, &sched)) {
            emitted++;
            sumX += ox;
            sumY += oy;
        }
        if (sched != 0) scheduled++;
    }
    if (gh_motion_coalescer_flush(&c, 2001500000ULL, &ox, &oy)) {
        emitted++;
        sumX += ox;
        sumY += oy;
    }
    if (emitted > 3 || scheduled == 0) return -5;
    if (fabs(sumX - 12.0) > 1e-6 || fabs(sumY + 4.0) > 1e-6) return -6;

    /* 4. Coordinate mapping excludes pill rect and clamps drags cleanly. */
    CGRect viewCG = CGRectMake(100, 50, 1000, 500);
    CGSize bounds = CGSizeMake(1000, 500);
    CGRect pillCG = CGRectMake(400, 50, 200, 40);
    double vx = 0.0, vy = 0.0;
    if (!cg_point_to_view(CGPointMake(600, 300), viewCG, bounds, pillCG, true, false, &vx, &vy)) return -7;
    if (fabs(vx - 500.0) > 1e-6 || fabs(vy - 250.0) > 1e-6) return -8;
    if (cg_point_to_view(CGPointMake(500, 60), viewCG, bounds, pillCG, true, false, &vx, &vy)) return -9;
    if (!cg_point_to_view(CGPointMake(1200, 600), viewCG, bounds, pillCG, true, true, &vx, &vy)) return -10;
    if (fabs(vx - 1000.0) > 1e-6 || fabs(vy - 500.0) > 1e-6) return -11;

    return 0;
}
