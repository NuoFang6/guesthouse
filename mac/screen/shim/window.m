/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"
#import <os/lock.h>

extern bool GHAppsOwnKeyboard(void);

static GHAppDelegate *gAppDelegate = nil;

@implementation GHAppDelegate
- (void)applicationDidFinishLaunching:(NSNotification *)notification {
    (void)notification;
    const char *noAct = getenv("GUESTHOUSE_SCREEN_NO_ACTIVATE");
    BOOL quiet = (noAct && strcmp(noAct, "1") == 0);
    [NSApp setActivationPolicy:quiet ? NSApplicationActivationPolicyAccessory
                                     : NSApplicationActivationPolicyRegular];

    NSApp.mainMenu = GHAppsBuildMainMenu();

    if (self.onReady) self.onReady(self.readyCtx);

    if (self.quitAfterSecs > 0.0) {
        dispatch_after(
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)(self.quitAfterSecs * NSEC_PER_SEC)),
            dispatch_get_main_queue(),
            ^{ [NSApp terminate:nil]; }
        );
    }
    if (!quiet) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
    }
}

- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)sender {
    (void)sender;
    return !GHAppsActive();
}

- (NSMenu *)applicationDockMenu:(NSApplication *)sender {
    (void)sender;
    return GHAppsDockMenu();
}

- (void)applicationWillTerminate:(NSNotification *)notification {
    (void)notification;
    if (self.onWillTerminate) self.onWillTerminate(self.termCtx);
}
@end

static NSCursor *make_hidden_cursor(void) {
    NSImage *img = [[NSImage alloc] initWithSize:NSMakeSize(1, 1)];
    return [[NSCursor alloc] initWithImage:img hotSpot:NSZeroPoint];
}

static NSTextField *make_label(CGFloat size, NSFontWeight weight, NSColor *color) {
    NSTextField *tf = [NSTextField labelWithString:@""];
    tf.font = [NSFont systemFontOfSize:size weight:weight];
    tf.textColor = color;
    tf.lineBreakMode = NSLineBreakByWordWrapping;
    tf.maximumNumberOfLines = 0;
    tf.translatesAutoresizingMaskIntoConstraints = NO;
    return tf;
}

static BOOL focusedViewer(NSWindow *window) {
    return NSApp.active && window.keyWindow && !window.attachedSheet;
}

void GHSendClipboard(NSWindow *window, GHScreenCallbacks cb) {
    if (focusedViewer(window) && cb.on_send_clipboard) cb.on_send_clipboard(cb.ctx);
}

@interface GHScreenView () <NSDraggingSource>
@property (nonatomic, strong, nullable) NSEvent *lastDrag;
@property (atomic) uint64_t activeDrag;
@property (atomic) uint64_t outsideDrag;
@property (nonatomic) uint64_t nextDrag;
@property (nonatomic) BOOL resumeKeyboard;
@property (nonatomic, strong) NSMutableIndexSet *guestButtons;
@property (nonatomic, strong, nullable) id hoverMonitor;
@end

// Require the same physical drag to leave the right edge, even if an offer arrived earlier.
static uint64_t crossedRightEdge(uint64_t drag, NSPoint p, NSRect bounds) {
    return p.x >= NSMaxX(bounds) && p.y >= NSMinY(bounds) && p.y < NSMaxY(bounds) ? drag : 0;
}

#ifdef GH_TEST_FULL_DRAG
bool gh_screen_test_drag_boundary(void) {
    NSRect bounds = NSMakeRect(0, 0, 800, 600);
    return !crossedRightEdge(7, NSMakePoint(500, 300), bounds) &&
           !crossedRightEdge(7, NSMakePoint(799, 300), bounds) &&
           !crossedRightEdge(7, NSMakePoint(810, 601), bounds) &&
           !crossedRightEdge(0, NSMakePoint(810, 300), bounds) &&
           crossedRightEdge(7, NSMakePoint(810, 300), bounds) == 7;
}
#endif

@implementation GHScreenView {
    os_unfair_lock _ddLock;
    GHDirectDisplayState _ddCache;
    uint32_t _ddDrawableW;
    uint32_t _ddDrawableH;
    uint32_t _ddScreenW;
    uint32_t _ddScreenH;
    uint32_t _ddSafeW;
    uint32_t _ddSafeH;
}

- (void)invalidateWindowResources {
    [_displayLink invalidate];
    _displayLink = nil;
    for (id obs in _windowObservers) {
        [NSNotificationCenter.defaultCenter removeObserver:obs];
    }
    [_windowObservers removeAllObjects];
    if (_hoverMonitor) {
        [NSEvent removeMonitor:_hoverMonitor];
        _hoverMonitor = nil;
    }
}

- (void)dealloc {
    for (id obs in _windowObservers) {
        [NSNotificationCenter.defaultCenter removeObserver:obs];
    }
    [_windowObservers removeAllObjects];
    CADisplayLink *dl = _displayLink;
    _displayLink = nil;
    id hm = _hoverMonitor;
    _hoverMonitor = nil;
    if (dl || hm) {
        void (^releaseMain)(void) = ^{
            [dl invalidate];
            if (hm) [NSEvent removeMonitor:hm];
        };
        if ([NSThread isMainThread]) {
            releaseMain();
        } else {
            dispatch_async(dispatch_get_main_queue(), releaseMain);
        }
    }
}

- (instancetype)initWithTitle:(NSString *)title callbacks:(GHScreenCallbacks)cb {
    self = [super initWithFrame:NSMakeRect(0, 0, 1280, 760)];
    if (!self) return nil;
    _ddLock = OS_UNFAIR_LOCK_INIT;
    _cb = cb;
    _windowObservers = [[NSMutableArray alloc] init];
    _guestButtons = [NSMutableIndexSet indexSet];
    _hiddenCursor = make_hidden_cursor();

    CALayer *root = [CALayer layer];
    CGColorRef black = CGColorCreateSRGB(0, 0, 0, 1);
    root.backgroundColor = black;
    if (black) CGColorRelease(black);
    root.opaque = YES;
    self.layer = root;
    self.wantsLayer = YES;
    self.layerContentsRedrawPolicy = NSViewLayerContentsRedrawNever;

    _presenter = [[GHMetalPresenter alloc] initWithParentLayer:root];
    __weak GHScreenView *weakSelf = self;
    _presenter.onDisplayStateChanged = ^{
        [weakSelf refreshDirectDisplaySnapshot];
    };
    [self registerForDraggedTypes:@[NSPasteboardTypeFileURL]];
    [self buildOverlaysWithTitle:title];
    _fastInput = [[GHFastInput alloc] initWithView:self];
    [self refreshDirectDisplaySnapshot];
    return self;
}

- (void)refreshDirectDisplaySnapshot {
    if (![NSThread isMainThread]) {
        __weak GHScreenView *weakSelf = self;
        dispatch_async(dispatch_get_main_queue(), ^{ [weakSelf refreshDirectDisplaySnapshot]; });
        return;
    }
    NSWindow *win = self.window;
    CAMetalLayer *ml = _presenter.metalLayer;
    BOOL fs = win && ((win.styleMask & NSWindowStyleMaskFullScreen) != 0);
    BOOL metalActive = (ml != nil && !ml.hidden && _presenter.pictureLayer.hidden);
    BOOL opaque = (ml != nil && ml.isOpaque && self.layer.isOpaque && (!win || win.isOpaque));
    BOOL edr = (ml != nil && ml.wantsExtendedDynamicRangeContent);
    uint32_t overlays = 0;
    for (NSView *sub in self.subviews) {
        if (!sub.hidden && sub.alphaValue > 0.0) overlays++;
    }
    uint32_t drawables = ml ? (uint32_t)ml.maximumDrawableCount : gh_screen_metal_drawable_count();
    BOOL vsync = ml ? ml.displaySyncEnabled : gh_screen_metal_vsync_enabled();
    BOOL metalCur = _presenter ? [_presenter metalCursorEnabled] : NO;
    CGSize ds = ml ? ml.drawableSize : CGSizeZero;
    uint32_t dw = (uint32_t)llround(ds.width);
    uint32_t dh = (uint32_t)llround(ds.height);
    NSScreen *scr = win.screen ?: NSScreen.mainScreen;
    CGFloat scale = win ? win.backingScaleFactor : (scr ? scr.backingScaleFactor : 1.0);
    uint32_t sw = scr ? (uint32_t)llround(scr.frame.size.width * scale) : 0;
    uint32_t sh = scr ? (uint32_t)llround(scr.frame.size.height * scale) : 0;
    NSEdgeInsets insets = NSEdgeInsetsZero;
    if (scr) {
        if (@available(macOS 12.0, *)) {
            insets = scr.safeAreaInsets;
        }
    }
    CGFloat safePtsW = scr ? MAX(0.0, scr.frame.size.width - insets.left - insets.right) : 0.0;
    CGFloat safePtsH = scr ? MAX(0.0, scr.frame.size.height - insets.top - insets.bottom) : 0.0;
    uint32_t safeW = scr ? (uint32_t)llround(safePtsW * scale) : 0;
    uint32_t safeH = scr ? (uint32_t)llround(safePtsH * scale) : 0;
    CGFloat curEdr = scr ? scr.maximumExtendedDynamicRangeColorComponentValue : 1.0;
    CGFloat potEdr = scr ? scr.maximumPotentialExtendedDynamicRangeColorComponentValue : 1.0;
    float edrHeadroom = (isfinite(curEdr) && curEdr >= 1.0) ? (float)curEdr : 1.0f;
    float edrPotential = (isfinite(potEdr) && potEdr >= 1.0) ? (float)potEdr : 1.0f;

    os_unfair_lock_lock(&_ddLock);
    _ddCache.fullscreen = fs;
    _ddCache.metal_active = metalActive;
    _ddCache.opaque = opaque;
    _ddCache.edr_active = edr;
    _ddCache.edr_headroom = edrHeadroom;
    _ddCache.edr_potential = edrPotential;
    _ddCache.visible_overlays = overlays;
    _ddCache.drawables = drawables;
    _ddCache.vsync = vsync;
    _ddCache.metal_cursor = metalCur;
    _ddDrawableW = dw;
    _ddDrawableH = dh;
    _ddScreenW = sw;
    _ddScreenH = sh;
    _ddSafeW = safeW;
    _ddSafeH = safeH;
    os_unfair_lock_unlock(&_ddLock);
}

- (void)readDirectDisplayStateForPictureWidth:(uint32_t)picW height:(uint32_t)picH outState:(GHDirectDisplayState *)outState {
    if (!outState) return;
    os_unfair_lock_lock(&_ddLock);
    GHDirectDisplayState st = _ddCache;
    uint32_t dw = _ddDrawableW, dh = _ddDrawableH;
    uint32_t sw = _ddScreenW, sh = _ddScreenH;
    uint32_t safeW = _ddSafeW, safeH = _ddSafeH;
    os_unfair_lock_unlock(&_ddLock);
    bool picMatches = (picW > 0 && picH > 0 && dw == picW && dh == picH);
    bool matchesFull = (sw > 0 && sh > 0 && dw == sw && dh == sh);
    bool matchesSafe = (safeW > 0 && safeH > 0 && dw == safeW && dh == safeH);
    bool screenMatches = (!st.fullscreen || matchesFull || matchesSafe);
    st.scale_1to1 = picMatches && screenMatches;
    st.ready = st.fullscreen && st.metal_active && st.opaque && st.visible_overlays == 0 && st.scale_1to1;
    *outState = st;
}

- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return _captured; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { (void)event; return YES; }

- (NSView *)hitTest:(NSPoint)point {
    if (_pointerTaken && NSPointInRect(point, self.frame)) return self;
    return [super hitTest:point];
}

- (void)buildOverlaysWithTitle:(NSString *)title {
    _emptyOverlay = [[NSView alloc] initWithFrame:NSZeroRect];
    _emptyOverlay.translatesAutoresizingMaskIntoConstraints = NO;
    _emptyOverlay.wantsLayer = YES;
    _emptyOverlay.layer.cornerRadius = 10;
    _emptyLabel = make_label(18, NSFontWeightRegular, [NSColor colorWithWhite:1.0 alpha:0.65]);
    _emptyLabel.alignment = NSTextAlignmentCenter;
    _emptyActionBtn = [NSButton buttonWithTitle:@"Start" target:self action:@selector(onEmptyAction:)];
    _emptyActionBtn.translatesAutoresizingMaskIntoConstraints = NO;
    _emptyActionBtn.hidden = YES;
    [_emptyOverlay addSubview:_emptyLabel];
    [_emptyOverlay addSubview:_emptyActionBtn];
    [self addSubview:_emptyOverlay];

    _statsPill = [self makePillWithBackground:[NSColor colorWithWhite:0 alpha:0.72] radius:8];
    _statsLabel = make_label(11, NSFontWeightRegular, NSColor.whiteColor);
    _statsLabel.font = [NSFont monospacedSystemFontOfSize:11 weight:NSFontWeightRegular];
    [self embedLabel:_statsLabel inPill:_statsPill padX:10 padY:8];
    _statsPill.hidden = YES;
    [self addSubview:_statsPill];

    _notePill = [self makePillWithBackground:[NSColor colorWithWhite:0 alpha:0.82] radius:15];
    _noteLabel = make_label(13, NSFontWeightSemibold, NSColor.whiteColor);
    [self embedLabel:_noteLabel inPill:_notePill padX:14 padY:6];
    _notePill.hidden = YES;
    [self addSubview:_notePill];

    _viewerPill = [self makePillWithBackground:[NSColor colorWithWhite:0 alpha:0.82] radius:12];
    _viewerLabel = make_label(11, NSFontWeightRegular, NSColor.whiteColor);
    [self embedLabel:_viewerLabel inPill:_viewerPill padX:10 padY:4];
    _viewerPill.hidden = YES;
    [self addSubview:_viewerPill];

    _pillView = [[GHPillView alloc] initWithTitle:title callbacks:_cb];
    [self addSubview:_pillView];
    [_pillView installPanelsInView:self];

    [NSLayoutConstraint activateConstraints:@[
        [_emptyOverlay.centerXAnchor constraintEqualToAnchor:self.centerXAnchor],
        [_emptyOverlay.centerYAnchor constraintEqualToAnchor:self.centerYAnchor],
        [_emptyOverlay.widthAnchor constraintLessThanOrEqualToAnchor:self.widthAnchor constant:-48],
        [_emptyLabel.topAnchor constraintEqualToAnchor:_emptyOverlay.topAnchor constant:14],
        [_emptyLabel.leadingAnchor constraintEqualToAnchor:_emptyOverlay.leadingAnchor constant:18],
        [_emptyLabel.trailingAnchor constraintEqualToAnchor:_emptyOverlay.trailingAnchor constant:-18],
        [_emptyActionBtn.topAnchor constraintEqualToAnchor:_emptyLabel.bottomAnchor constant:14],
        [_emptyActionBtn.centerXAnchor constraintEqualToAnchor:_emptyOverlay.centerXAnchor],
        [_emptyActionBtn.bottomAnchor constraintEqualToAnchor:_emptyOverlay.bottomAnchor constant:-14],

        [_statsPill.topAnchor constraintEqualToAnchor:self.topAnchor constant:58],
        [_statsPill.leadingAnchor constraintEqualToAnchor:self.leadingAnchor constant:14],

        [_notePill.topAnchor constraintEqualToAnchor:self.topAnchor constant:58],
        [_notePill.centerXAnchor constraintEqualToAnchor:self.centerXAnchor],

        [_viewerPill.bottomAnchor constraintEqualToAnchor:self.bottomAnchor constant:-12],
        [_viewerPill.trailingAnchor constraintEqualToAnchor:self.trailingAnchor constant:-12],
    ]];
}

- (NSView *)makePillWithBackground:(NSColor *)bg radius:(CGFloat)radius {
    NSView *v = [[NSView alloc] initWithFrame:NSZeroRect];
    v.translatesAutoresizingMaskIntoConstraints = NO;
    v.wantsLayer = YES;
    v.layer.backgroundColor = bg.CGColor;
    v.layer.cornerRadius = radius;
    return v;
}

- (void)embedLabel:(NSTextField *)tf inPill:(NSView *)pill padX:(CGFloat)px padY:(CGFloat)py {
    [pill addSubview:tf];
    [NSLayoutConstraint activateConstraints:@[
        [tf.topAnchor constraintEqualToAnchor:pill.topAnchor constant:py],
        [tf.bottomAnchor constraintEqualToAnchor:pill.bottomAnchor constant:-py],
        [tf.leadingAnchor constraintEqualToAnchor:pill.leadingAnchor constant:px],
        [tf.trailingAnchor constraintEqualToAnchor:pill.trailingAnchor constant:-px],
    ]];
}

- (void)onEmptyAction:(id)sender {
    (void)sender;
    if (_emptyActionKind == 1 && _cb.on_start_machine) _cb.on_start_machine(_cb.ctx);
    else if (_emptyActionKind == 3 && _cb.on_continue_machine) _cb.on_continue_machine(_cb.ctx);
    else if (_emptyActionKind == 2 && _cb.on_report_problem) _cb.on_report_problem(_cb.ctx);
}

- (void)releaseKeyboard:(BOOL)resigning {
    // Ordering out the desktop can finish after an Osmose window has taken the keyboard.
    if (!GHAppsOwnKeyboard() && _cb.on_release_keyboard) _cb.on_release_keyboard(_cb.ctx, resigning);
}

- (void)viewDidMoveToWindow {
    [super viewDidMoveToWindow];
    [_displayLink invalidate];
    _displayLink = nil;
    for (id obs in _windowObservers) {
        [NSNotificationCenter.defaultCenter removeObserver:obs];
    }
    [_windowObservers removeAllObjects];

    if (_hoverMonitor) { [NSEvent removeMonitor:_hoverMonitor]; _hoverMonitor = nil; }
    _resumeKeyboard = NO;
    NSWindow *win = self.window;
    if (!win) {
        [_fastInput stop];
        if (_cb.on_live_resize) _cb.on_live_resize(_cb.ctx, false);
        [self releaseKeyboard:NO];
        return;
    }

    CADisplayLink *link = [self displayLinkWithTarget:self selector:@selector(onDisplayLink:)];
    [self refreshDisplayLinkRate:link forWindow:win];
    link.paused = YES;
    [link addToRunLoop:[NSRunLoop mainRunLoop] forMode:NSRunLoopCommonModes];
    _displayLink = link;

    __weak GHScreenView *weakSelf = self;
    _hoverMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskMouseMoved | NSEventMaskKeyDown handler:^NSEvent *(NSEvent *event) {
        GHScreenView *v = weakSelf;
        if (v && event.window == v.window) {
            if (event.type == NSEventTypeKeyDown) {
                // A Finder drop can focus the window before the guest owns the keyboard.
                if (!v.captured && event.keyCode == 53 && focusedViewer(v.window) && v.cb.on_key)
                    v.cb.on_key(v.cb.ctx, event.keyCode, true, event.isARepeat);
                return event;
            }
            NSPoint p = [v convertPoint:event.locationInWindow fromView:nil];
            [v.pillView updatePointer:p inside:NSPointInRect(p, v.bounds) pointerLocked:v.pointerTaken];
            if ([v.pillView containsWindowPoint:p]) [NSCursor.arrowCursor set];
        }
        return event;
    }];
    void (^watch)(NSNotificationName, void (^)(GHScreenView *)) = ^(NSNotificationName name, void (^block)(GHScreenView *)) {
        id token = [NSNotificationCenter.defaultCenter addObserverForName:name object:win queue:[NSOperationQueue mainQueue] usingBlock:^(NSNotification *n) {
            (void)n;
            GHScreenView *strong = weakSelf;
            if (strong) block(strong);
        }];
        [_windowObservers addObject:token];
    };

    watch(NSWindowDidChangeOcclusionStateNotification, ^(GHScreenView *v) {
        [v reportVisibility];
    });
    dispatch_async(dispatch_get_main_queue(), ^{
        GHScreenView *v = weakSelf;
        [v reportVisibility];
        // The first notification can arrive before Rust finishes constructing the session.
        if (v && focusedViewer(v.window) && v.cb.on_window_key_changed)
            v.cb.on_window_key_changed(v.cb.ctx, true);
    });
    // Key changes and activation can arrive in either order. The screen process
    // owns the desktop and individual application windows of just this machine.
    for (NSNotificationName name in @[NSApplicationDidBecomeActiveNotification,
                                       NSApplicationWillResignActiveNotification]) {
        id token = [NSNotificationCenter.defaultCenter addObserverForName:name object:NSApp
            queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *notification) {
                GHScreenView *v = weakSelf;
                if (!v || !v.cb.on_window_key_changed) return;
                BOOL active = [notification.name isEqual:NSApplicationDidBecomeActiveNotification];
                if (GHAppsActive()) GHAppsApplicationActiveChanged(active, v.cb);
                v.cb.on_window_key_changed(v.cb.ctx, active && (focusedViewer(v.window) || GHAppWindowFocused()));
                [v.fastInput updateFocusState];
            }];
        [_windowObservers addObject:token];
    }
    watch(NSWindowDidBecomeKeyNotification, ^(GHScreenView *v) {
        if (v.cb.on_window_key_changed) v.cb.on_window_key_changed(v.cb.ctx, focusedViewer(v.window));
        if (v.resumeKeyboard && v.cb.on_capture_keyboard) v.cb.on_capture_keyboard(v.cb.ctx);
        v.resumeKeyboard = NO;
        [v.fastInput updateFocusState];
    });
    watch(NSWindowDidResignKeyNotification, ^(GHScreenView *v) {
        v.resumeKeyboard = v.captured;
        v.activeDrag = 0;
        v.lastDrag = nil;
        [v.guestButtons removeAllIndexes];
        [v.pillView updatePointer:NSZeroPoint inside:NO pointerLocked:NO];
        if (!GHAppsOwnKeyboard() && v.cb.on_window_key_changed) v.cb.on_window_key_changed(v.cb.ctx, false);
        [v releaseKeyboard:NO];
        [v.fastInput updateFocusState];
    });
    watch(NSWindowWillStartLiveResizeNotification, ^(GHScreenView *v) {
        if (v.cb.on_live_resize) v.cb.on_live_resize(v.cb.ctx, true);
    });
    watch(NSWindowDidEndLiveResizeNotification, ^(GHScreenView *v) {
        if (v.cb.on_live_resize) v.cb.on_live_resize(v.cb.ctx, false);
        [v.fastInput updateGeometry];
        [v emitSizeSettled];
    });
    watch(NSWindowDidMoveNotification, ^(GHScreenView *v) {
        [v.fastInput updateGeometry];
    });
    watch(NSWindowDidChangeScreenNotification, ^(GHScreenView *v) {
        if (v.displayLink && v.window) [v refreshDisplayLinkRate:v.displayLink forWindow:v.window];
        [v updateLayerGeometry];
        [v.pillView layoutPanels];
        [v.fastInput updateGeometry];
        [v emitSizeSettled];
    });
    watch(NSWindowDidChangeScreenProfileNotification, ^(GHScreenView *v) {
        if (v.displayLink && v.window) [v refreshDisplayLinkRate:v.displayLink forWindow:v.window];
        [v updateLayerGeometry];
        [v.fastInput updateGeometry];
        [v emitSizeSettled];
    });
    {
        id token = [NSNotificationCenter.defaultCenter
            addObserverForName:NSApplicationDidChangeScreenParametersNotification
                        object:NSApp
                         queue:NSOperationQueue.mainQueue
                    usingBlock:^(NSNotification *n) {
                        (void)n;
                        GHScreenView *v = weakSelf;
                        if (!v) return;
                        if (v.displayLink && v.window) [v refreshDisplayLinkRate:v.displayLink forWindow:v.window];
                        [v updateLayerGeometry];
                        [v.pillView layoutPanels];
                        [v.fastInput updateGeometry];
                        [v emitSizeSettled];
                    }];
        [_windowObservers addObject:token];
    }
    watch(NSWindowDidEnterFullScreenNotification, ^(GHScreenView *v) {
        v.isFullscreen = YES;
        [v.pillView setFullscreen:YES];
        [v.pillView dismiss];
        v.window.opaque = YES;
        v.window.hasShadow = NO;
        if (v.cb.on_fullscreen_changed) v.cb.on_fullscreen_changed(v.cb.ctx, true);
        [v updateLayerGeometry];
        [v refreshDirectDisplaySnapshot];
        [v.fastInput updateGeometry];
        [v emitSizeSettled];
    });
    watch(NSWindowDidExitFullScreenNotification, ^(GHScreenView *v) {
        v.isFullscreen = NO;
        [v.pillView setFullscreen:NO];
        v.window.hasShadow = YES;
        if (v.cb.on_fullscreen_changed) v.cb.on_fullscreen_changed(v.cb.ctx, false);
        [v updateLayerGeometry];
        [v refreshDirectDisplaySnapshot];
        [v.fastInput updateGeometry];
        [v emitSizeSettled];
    });

    [self viewDidChangeBackingProperties];
    dispatch_async(dispatch_get_main_queue(), ^{ [weakSelf emitSizeSettled]; });
}

- (void)refreshDisplayLinkRate:(CADisplayLink *)link forWindow:(NSWindow *)win {
    NSInteger hz = win.screen ? win.screen.maximumFramesPerSecond : (NSScreen.mainScreen ? NSScreen.mainScreen.maximumFramesPerSecond : 60);
    if (hz <= 0) hz = 60;
    if (hz > 240) hz = 240;
    link.preferredFrameRateRange = CAFrameRateRangeMake((float)hz, (float)hz, (float)hz);
}

- (void)reportVisibility {
    if (_cb.on_visible) {
        _cb.on_visible(_cb.ctx, (self.window.occlusionState & NSWindowOcclusionStateVisible) != 0);
    }
}

- (void)onDisplayLink:(CADisplayLink *)link {
    if (_cb.on_release_leaving) _cb.on_release_leaving(_cb.ctx);
    link.paused = YES;
}

- (void)emitSizeSettled {
    NSSize b = self.bounds.size;
    if (b.width <= 0 || b.height <= 0) return;
    NSScreen *scr = self.window.screen ?: NSScreen.mainScreen;
    NSInteger hz = scr ? scr.maximumFramesPerSecond : 60;
    CGFloat scale = self.window ? self.window.backingScaleFactor : 2.0;
    if (_cb.on_size_settled) _cb.on_size_settled(_cb.ctx, b.width, b.height, (int)hz, scale);
}

- (void)viewDidChangeBackingProperties {
    [super viewDidChangeBackingProperties];
    [self updateLayerGeometry];
    [self.fastInput updateGeometry];
    if (self.window != nil) {
        [self emitSizeSettled];
    }
}

- (void)layout {
    [super layout];
    [self.pillView layoutPanels];
    [self updateLayerGeometry];
    [self.fastInput updateGeometry];
}

- (void)updateLayerGeometry {
    CGFloat scale = self.window ? self.window.backingScaleFactor : 2.0;
    NSSize b = self.bounds.size;
    CGFloat dw = MAX(1.0, round(b.width * scale));
    CGFloat dh = MAX(1.0, round(b.height * scale));
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    self.layer.contentsScale = scale;
    _presenter.pictureLayer.frame = self.bounds;
    _presenter.pictureLayer.contentsScale = scale;
    if (_presenter.metalLayer) {
        _presenter.metalLayer.frame = self.bounds;
        _presenter.metalLayer.contentsScale = scale;
        _presenter.metalLayer.drawableSize = CGSizeMake(dw, dh);
    }
    [CATransaction commit];
    [self refreshDirectDisplaySnapshot];
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *ta in self.trackingAreas) [self removeTrackingArea:ta];
    NSTrackingAreaOptions opts = NSTrackingMouseEnteredAndExited | NSTrackingMouseMoved | NSTrackingCursorUpdate | NSTrackingActiveInKeyWindow | NSTrackingInVisibleRect;
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect options:opts owner:self userInfo:nil]];
}

- (void)mouseEntered:(NSEvent *)event {
    if (GHAppsActive() && !self.window.visible) return;
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    [_pillView updatePointer:p inside:YES pointerLocked:_pointerTaken];
    if (_cb.on_pointer_inside) _cb.on_pointer_inside(_cb.ctx, true, p.x, p.y);
}

- (void)mouseExited:(NSEvent *)event {
    if (GHAppsActive() && !self.window.visible) return;
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    [_pillView updatePointer:p inside:NO pointerLocked:_pointerTaken];
    if (_cb.on_pointer_inside) _cb.on_pointer_inside(_cb.ctx, false, p.x, p.y);
}

- (void)cursorUpdate:(NSEvent *)event {
    (void)event;
    if (_cursorAppearance == GH_CURSOR_HIDDEN) [_hiddenCursor set];
    else if (_cursorAppearance == GH_CURSOR_GUEST_HARDWARE && _cachedGuestCursor) [_cachedGuestCursor set];
    else [[NSCursor arrowCursor] set];
}

- (void)emitMove:(NSEvent *)event {
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    [_pillView updatePointer:p inside:YES pointerLocked:_pointerTaken];
    if ([_pillView containsWindowPoint:p]) { [NSCursor.arrowCursor set]; return; }
    if (_cb.on_mouse_move) _cb.on_mouse_move(_cb.ctx, p.x, p.y, self.bounds.size.width, self.bounds.size.height);
}

- (void)mouseMoved:(NSEvent *)event { [self emitMove:event]; }
- (void)mouseDragged:(NSEvent *)event {
    if (self.activeDrag) {
        _lastDrag = event;
        NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
        self.outsideDrag = crossedRightEdge(self.activeDrag, p, self.bounds);
    }
    [self emitMove:event];
}
- (void)rightMouseDragged:(NSEvent *)event { [self emitMove:event]; }
- (void)otherMouseDragged:(NSEvent *)event { [self emitMove:event]; }

- (void)press:(NSEvent *)event down:(BOOL)down {
    if (self.window.attachedSheet) return;
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    NSUInteger button = (NSUInteger)event.buttonNumber;
    if (down) {
        if ([_pillView containsWindowPoint:p]) return;
        if (!NSApp.active) [NSApp activate];
        if (!self.window.keyWindow) [self.window makeKeyAndOrderFront:nil];
        if (!_captured && _cb.on_capture_keyboard) _cb.on_capture_keyboard(_cb.ctx);
        if (button == 0) {
            _lastDrag = nil;
            self.activeDrag = ++_nextDrag;
        }
        [_guestButtons addIndex:button];
    } else {
        if (![_guestButtons containsIndex:button]) return;
        [_guestButtons removeIndex:button];
    }
    [self emitMove:event];
    // The Rust callback checks capture synchronously; the AppKit badge updates on the main queue.
    if (_cb.on_mouse_button) _cb.on_mouse_button(_cb.ctx, (int)button, down);
}

- (void)mouseDown:(NSEvent *)event { [self press:event down:YES]; }
- (void)mouseUp:(NSEvent *)event { self.activeDrag = 0; _lastDrag = nil; [self press:event down:NO]; }
- (void)rightMouseDown:(NSEvent *)event { [self press:event down:YES]; }
- (void)rightMouseUp:(NSEvent *)event { [self press:event down:NO]; }
- (void)otherMouseDown:(NSEvent *)event { [self press:event down:YES]; }
- (void)otherMouseUp:(NSEvent *)event { [self press:event down:NO]; }

- (void)scrollWheel:(NSEvent *)event {
    if ([_pillView containsWindowPoint:[self convertPoint:event.locationInWindow fromView:nil]]) return;
    if (!_captured) { [super scrollWheel:event]; return; }
    uint32_t gesture = 0;
    if ((event.phase & (NSEventPhaseBegan | NSEventPhaseMayBegin)) != 0) gesture = 1;
    else if ((event.phase & NSEventPhaseCancelled) != 0 ||
             (event.momentumPhase & (NSEventPhaseEnded | NSEventPhaseCancelled)) != 0) gesture = 2;
    if (_cb.on_scroll) _cb.on_scroll(_cb.ctx, event.scrollingDeltaX, event.scrollingDeltaY, event.hasPreciseScrollingDeltas, gesture);
}

- (void)keyDown:(NSEvent *)event {
    if (event.keyCode == 53) { self.activeDrag = 0; _lastDrag = nil; }
    if (!_captured) { [super keyDown:event]; return; }
    if (_cb.on_key) _cb.on_key(_cb.ctx, event.keyCode, true, event.isARepeat);
}
- (void)keyUp:(NSEvent *)event {
    if (!_captured) { [super keyUp:event]; return; }
    if (_cb.on_key) _cb.on_key(_cb.ctx, event.keyCode, false, false);
}
- (void)flagsChanged:(NSEvent *)event {
    if (!_captured) { [super flagsChanged:event]; return; }
    if (_cb.on_flags_changed) _cb.on_flags_changed(_cb.ctx, event.keyCode, (uint64_t)event.modifierFlags);
}
- (BOOL)performKeyEquivalent:(NSEvent *)event {
    NSEventModifierFlags mods = event.modifierFlags & (NSEventModifierFlagControl | NSEventModifierFlagCommand |
        NSEventModifierFlagShift | NSEventModifierFlagOption);
    if (self.window.keyWindow && event.type == NSEventTypeKeyDown &&
        mods == (NSEventModifierFlagControl | NSEventModifierFlagCommand)) {
        NSString *key = event.charactersIgnoringModifiers.lowercaseString;
        if (GHClipboardShortcut(mods, key) && _cb.on_send_clipboard) {
            if (!event.isARepeat) GHSendClipboard(self.window, _cb);
            return YES;
        }
        if ([key isEqualToString:@"g"] && _cb.on_toggle_pointer) {
            if (!event.isARepeat) _cb.on_toggle_pointer(_cb.ctx);
            return YES;
        }
        if ([key isEqualToString:@"f"]) {
            if (!event.isARepeat) [_pillView toggleFullscreen];
            return YES;
        }
    }
    if (_captured && self.window.firstResponder == self && event.type == NSEventTypeKeyDown && _cb.on_key_equivalent) {
        NSString *lower = [event.charactersIgnoringModifiers lowercaseString];
        if (_cb.on_key_equivalent(_cb.ctx, event.keyCode, (uint64_t)event.modifierFlags, lower.UTF8String)) {
            return YES;
        }
    }
    return [super performKeyEquivalent:event];
}
- (BOOL)resignFirstResponder {
    // The bridge clears captured before it asks AppKit to resign on its behalf.
    if (_captured) [self releaseKeyboard:YES];
    return YES;
}

- (NSDragOperation)draggingSession:(NSDraggingSession *)session
        sourceOperationMaskForDraggingContext:(NSDraggingContext)context {
    (void)session;
    return context == NSDraggingContextOutsideApplication ? NSDragOperationCopy : NSDragOperationNone;
}

- (void)exportFiles:(NSArray<NSURL *> *)urls {
    NSEvent *event = _lastDrag;
    if (!event || !self.window.keyWindow || ![_guestButtons containsIndex:0] ||
        !(NSEvent.pressedMouseButtons & 1) || _pointerTaken) return;
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    if (!focusedViewer(self.window) || !self.activeDrag || self.outsideDrag != self.activeDrag ||
        !crossedRightEdge(self.activeDrag, p, self.bounds)) return;
    NSMutableArray *items = [NSMutableArray array];
    for (NSURL *url in urls) {
        NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:url];
        NSImage *icon = [NSWorkspace.sharedWorkspace iconForFile:url.path];
        [item setDraggingFrame:NSMakeRect(p.x-16, p.y-16, 32, 32) contents:icon];
        [items addObject:item];
    }
    self.activeDrag = 0;
    [_guestButtons removeIndex:0];
    _lastDrag = nil;
    if (_cb.on_mouse_button) _cb.on_mouse_button(_cb.ctx, 0, false);
    [self beginDraggingSessionWithItems:items event:event source:self];
}

NSArray<NSURL *> *GHDroppedFileURLsFromPasteboard(NSPasteboard *board) {
    if (!board) return @[];
    NSInteger change = board.changeCount;
    if (!GHShareableBoard(board)) return @[];
    NSArray *urls = [board readObjectsForClasses:@[[NSURL class]]
                                         options:@{NSPasteboardURLReadingFileURLsOnlyKey: @YES}];
    if (change != board.changeCount) return @[];
    NSMutableArray<NSURL *> *out = [[NSMutableArray alloc] init];
    for (NSURL *u in urls) if (u.isFileURL) [out addObject:u];
    return out;
}

NSArray<NSURL *> *GHDroppedFileURLs(id<NSDraggingInfo> sender) {
    return GHDroppedFileURLsFromPasteboard(sender.draggingPasteboard);
}

- (NSDragOperation)draggingEntered:(id<NSDraggingInfo>)sender {
    if (sender.draggingSource == self || !(sender.draggingSourceOperationMask & NSDragOperationCopy) ||
        !_cb.on_drop_files || ![sender.draggingPasteboard.types containsObject:NSPasteboardTypeFileURL])
        return NSDragOperationNone;
    return NSDragOperationCopy;
}
- (BOOL)performDragOperation:(id<NSDraggingInfo>)sender {
    NSArray<NSURL *> *urls = GHDroppedFileURLs(sender);
    if (sender.draggingSource == self || !(sender.draggingSourceOperationMask & NSDragOperationCopy) ||
        !urls.count || !_cb.on_drop_files) return NO;
    NSMutableArray<NSString *> *paths = [NSMutableArray arrayWithCapacity:urls.count];
    for (NSURL *u in urls) [paths addObject:u.path];
    NSData *json = [NSJSONSerialization dataWithJSONObject:paths options:0 error:nil];
    if (!json) return NO;
    NSString *s = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
    // Finder owns focus while dragging. Only the completed drop may activate this window.
    if (!focusedViewer(self.window)) {
        [NSApp activate];
        [self.window makeKeyAndOrderFront:nil];
    }
    __weak GHScreenView *weakView = self;
    dispatch_async(dispatch_get_main_queue(), ^{
        GHScreenView *view = weakView;
        if (!focusedViewer(view.window)) return;
        GHScreenCallbacks cb = view.cb;
        if (cb.on_drop_files) cb.on_drop_files(cb.ctx, s.UTF8String);
    });
    return YES;
}
@end

void gh_screen_confirm_files(GHScreenUI *ui, int64_t change) {
    if (!ui) return;
    __weak GHScreenView *weakView = ui->view;
    // Automatic requests can arrive on the session ticker. Consult AppKit on main.
    dispatch_async(dispatch_get_main_queue(), ^{
        NSWindow *window = NSApp.keyWindow;
        __weak NSWindow *commandWindow = window;
        NSPasteboard *p = GHSessionBoard();
        if (!weakView || !focusedViewer(window) || (window != weakView.window && !GHAppWindowFocused()) ||
            change != p.changeCount || !GHShareableBoard(p)) return;
        NSArray *urls = [p readObjectsForClasses:@[NSURL.class] options:@{NSPasteboardURLReadingFileURLsOnlyKey:@YES}];
        if (!urls.count || change != p.changeCount) return;
        NSAlert *alert = [NSAlert new];
        alert.messageText = @"Copy Finder items to the Windows clipboard?";
        alert.informativeText = [NSString stringWithFormat:@"%lu selected item(s), including folder contents. Up to 100 entries and 64 MiB.",
            (unsigned long)urls.count];
        [alert addButtonWithTitle:@"Copy"];
        [alert addButtonWithTitle:@"Cancel"];
        [alert beginSheetModalForWindow:window completionHandler:^(NSModalResponse result) {
            if (result != NSAlertFirstButtonReturn || change != p.changeCount) return;
            NSData *json = [NSJSONSerialization dataWithJSONObject:@{@"clipboard":[urls valueForKey:@"path"],
                @"change":@(change)} options:0 error:nil];
            NSString *args = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
            dispatch_async(dispatch_get_main_queue(), ^{
                GHScreenView *source = weakView;
                if (!source || !focusedViewer(commandWindow) || change != p.changeCount || !GHShareableBoard(p)) return;
                GHScreenCallbacks cb = source.cb;
                if (args && cb.on_drop_files) cb.on_drop_files(cb.ctx, args.UTF8String);
            });
        }];
    });
}

uint64_t gh_screen_drag_id(GHScreenUI *ui) {
    return ui ? ui->view.activeDrag : 0;
}

bool gh_screen_drag_outside(GHScreenUI *ui, uint64_t drag) {
    return drag && gh_screen_drag_id(ui) == drag && ui->view.outsideDrag == drag;
}

bool gh_screen_receive_files(GHScreenUI *ui, const char *json, uint64_t drag) {
    @autoreleasepool {
        NSData *bytes = [NSData dataWithBytes:json length:strlen(json)];
        NSArray *paths = [NSJSONSerialization JSONObjectWithData:bytes options:0 error:nil];
        NSMutableArray *urls = [NSMutableArray array];
        for (NSString *path in paths) [urls addObject:[NSURL fileURLWithPath:path]];
        if (!urls.count) return false;
        if (drag) {
            __weak GHScreenView *view = ui->view;
            if (!gh_screen_drag_outside(ui, drag)) return false;
            dispatch_async(dispatch_get_main_queue(), ^{
                GHScreenView *target = view;
                if (target.activeDrag == drag) [target exportFiles:urls];
            });
            return true;
        }
        NSPasteboard *p = GHSessionBoard();
        NSMutableArray *items = [NSMutableArray array];
        for (NSURL *url in urls) {
            NSPasteboardItem *item = [NSPasteboardItem new];
            [item setString:url.absoluteString forType:NSPasteboardTypeFileURL];
            [item setData:[NSData data] forType:GHGuestCopyType];
            [items addObject:item];
        }
        [p clearContents];
        return [p writeObjects:items];
    }
}
