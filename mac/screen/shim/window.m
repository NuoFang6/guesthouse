/* SPDX-License-Identifier: GPL-2.0-or-later */
#import "screen_objc.h"

static GHAppDelegate *gAppDelegate = nil;

@implementation GHAppDelegate
- (void)applicationDidFinishLaunching:(NSNotification *)notification {
    (void)notification;
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];

    NSMenu *mainMenu = [[NSMenu alloc] init];
    NSMenuItem *appItem = [[NSMenuItem alloc] init];
    NSMenu *appMenu = [[NSMenu alloc] init];
    [appMenu addItemWithTitle:@"Close Window" action:@selector(performClose:) keyEquivalent:@"w"];
    [appMenu addItem:[NSMenuItem separatorItem]];
    [appMenu addItemWithTitle:@"Quit Guesthouse Screen" action:@selector(terminate:) keyEquivalent:@"q"];
    appItem.submenu = appMenu;
    [mainMenu addItem:appItem];
    NSApp.mainMenu = mainMenu;

    if (self.onReady) self.onReady(self.readyCtx);

    if (self.quitAfterSecs > 0.0) {
        dispatch_after(
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)(self.quitAfterSecs * NSEC_PER_SEC)),
            dispatch_get_main_queue(),
            ^{ [NSApp terminate:nil]; }
        );
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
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

@interface GHScreenView () <NSDraggingSource>
@property (nonatomic, strong, nullable) NSEvent *lastDrag;
@property (atomic) uint64_t activeDrag;
@property (nonatomic) uint64_t nextDrag;
@property (nonatomic) BOOL resumeKeyboard;
@property (nonatomic, strong) NSMutableIndexSet *guestButtons;
@property (nonatomic, strong, nullable) id hoverMonitor;
@end

@implementation GHScreenView

- (instancetype)initWithTitle:(NSString *)title callbacks:(GHScreenCallbacks)cb {
    self = [super initWithFrame:NSMakeRect(0, 0, 1280, 760)];
    if (!self) return nil;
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
    [self registerForDraggedTypes:@[NSPasteboardTypeFileURL]];
    [self buildOverlaysWithTitle:title];
    return self;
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
        if (_cb.on_live_resize) _cb.on_live_resize(_cb.ctx, false);
        if (_cb.on_release_keyboard) _cb.on_release_keyboard(_cb.ctx, false);
        return;
    }

    CADisplayLink *link = [self displayLinkWithTarget:self selector:@selector(onDisplayLink:)];
    [self refreshDisplayLinkRate:link forWindow:win];
    link.paused = YES;
    [link addToRunLoop:[NSRunLoop mainRunLoop] forMode:NSRunLoopCommonModes];
    _displayLink = link;

    __weak GHScreenView *weakSelf = self;
    _hoverMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskMouseMoved handler:^NSEvent *(NSEvent *event) {
        GHScreenView *v = weakSelf;
        if (v && event.window == v.window) {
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
    dispatch_async(dispatch_get_main_queue(), ^{ [weakSelf reportVisibility]; });
    watch(NSWindowDidBecomeKeyNotification, ^(GHScreenView *v) {
        if (v.cb.on_window_key_changed) v.cb.on_window_key_changed(v.cb.ctx, true);
        if (v.resumeKeyboard && v.cb.on_capture_keyboard) v.cb.on_capture_keyboard(v.cb.ctx);
        v.resumeKeyboard = NO;
    });
    watch(NSWindowDidResignKeyNotification, ^(GHScreenView *v) {
        v.resumeKeyboard = v.captured;
        v.activeDrag = 0;
        v.lastDrag = nil;
        [v.guestButtons removeAllIndexes];
        [v.pillView updatePointer:NSZeroPoint inside:NO pointerLocked:NO];
        if (v.cb.on_window_key_changed) v.cb.on_window_key_changed(v.cb.ctx, false);
        if (v.cb.on_release_keyboard) v.cb.on_release_keyboard(v.cb.ctx, false);
    });
    watch(NSWindowWillStartLiveResizeNotification, ^(GHScreenView *v) {
        if (v.cb.on_live_resize) v.cb.on_live_resize(v.cb.ctx, true);
    });
    watch(NSWindowDidEndLiveResizeNotification, ^(GHScreenView *v) {
        if (v.cb.on_live_resize) v.cb.on_live_resize(v.cb.ctx, false);
        [v emitSizeSettled];
    });
    watch(NSWindowDidChangeScreenNotification, ^(GHScreenView *v) {
        if (v.displayLink && v.window) [v refreshDisplayLinkRate:v.displayLink forWindow:v.window];
        [v emitSizeSettled];
    });
    watch(NSWindowDidEnterFullScreenNotification, ^(GHScreenView *v) {
        [v.pillView setFullscreen:YES];
        [v emitSizeSettled];
    });
    watch(NSWindowDidExitFullScreenNotification, ^(GHScreenView *v) {
        [v.pillView setFullscreen:NO];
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
}

- (void)layout {
    [super layout];
    [self.pillView layoutPanels];
    [self updateLayerGeometry];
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
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *ta in self.trackingAreas) [self removeTrackingArea:ta];
    NSTrackingAreaOptions opts = NSTrackingMouseEnteredAndExited | NSTrackingMouseMoved | NSTrackingCursorUpdate | NSTrackingActiveInKeyWindow | NSTrackingInVisibleRect;
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect options:opts owner:self userInfo:nil]];
}

- (void)mouseEntered:(NSEvent *)event {
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    [_pillView updatePointer:p inside:YES pointerLocked:_pointerTaken];
    if (_cb.on_pointer_inside) _cb.on_pointer_inside(_cb.ctx, true, p.x, p.y);
}

- (void)mouseExited:(NSEvent *)event {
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
- (void)mouseDragged:(NSEvent *)event { if (self.activeDrag) _lastDrag = event; [self emitMove:event]; }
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
    else if (((event.phase | event.momentumPhase) & (NSEventPhaseEnded | NSEventPhaseCancelled)) != 0) gesture = 2;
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
    if (_cb.on_release_keyboard) _cb.on_release_keyboard(_cb.ctx, true);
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
    if (p.x < NSMidX(self.bounds)) return;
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

- (NSArray<NSURL *> *)droppedURLs:(id<NSDraggingInfo>)sender {
    NSArray *urls = [sender.draggingPasteboard readObjectsForClasses:@[[NSURL class]] options:@{NSPasteboardURLReadingFileURLsOnlyKey: @YES}];
    NSMutableArray<NSURL *> *out = [[NSMutableArray alloc] init];
    for (NSURL *u in urls) if (u.isFileURL) [out addObject:u];
    return out;
}
- (NSDragOperation)draggingEntered:(id<NSDraggingInfo>)sender {
    if (sender.draggingSource == self || !(sender.draggingSourceOperationMask & NSDragOperationCopy) ||
        !_cb.on_drop_files || ![self droppedURLs:sender].count) return NSDragOperationNone;
    return NSDragOperationCopy;
}
- (BOOL)performDragOperation:(id<NSDraggingInfo>)sender {
    NSArray<NSURL *> *urls = [self droppedURLs:sender];
    if (sender.draggingSource == self || !(sender.draggingSourceOperationMask & NSDragOperationCopy) ||
        !urls.count || !_cb.on_drop_files) return NO;
    NSMutableArray<NSString *> *paths = [NSMutableArray arrayWithCapacity:urls.count];
    for (NSURL *u in urls) [paths addObject:u.path];
    NSData *json = [NSJSONSerialization dataWithJSONObject:paths options:0 error:nil];
    if (!json) return NO;
    NSString *s = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
    _cb.on_drop_files(_cb.ctx, s.UTF8String);
    return YES;
}
@end

void gh_screen_confirm_files(GHScreenUI *ui, int64_t change) {
    __weak GHScreenView *weakView = ui->view;
    dispatch_async(dispatch_get_main_queue(), ^{
        GHScreenView *view = weakView;
        NSPasteboard *p = GHSessionBoard();
        if (!view.window.keyWindow || view.window.attachedSheet || change != p.changeCount) return;
        NSArray *urls = [p readObjectsForClasses:@[NSURL.class] options:@{NSPasteboardURLReadingFileURLsOnlyKey:@YES}];
        if (!urls.count || change != p.changeCount) return;
        NSAlert *alert = [NSAlert new];
        alert.messageText = @"Copy Finder items to the Windows clipboard?";
        alert.informativeText = [NSString stringWithFormat:@"%lu selected item(s), including folder contents. Up to 100 entries and 64 MiB.",
            (unsigned long)urls.count];
        [alert addButtonWithTitle:@"Copy"];
        [alert addButtonWithTitle:@"Cancel"];
        [alert beginSheetModalForWindow:view.window completionHandler:^(NSModalResponse result) {
            GHScreenView *source = weakView;
            if (result != NSAlertFirstButtonReturn || !source.window || change != p.changeCount) return;
            NSData *json = [NSJSONSerialization dataWithJSONObject:@{@"clipboard":[urls valueForKey:@"path"],
                @"change":@(change)} options:0 error:nil];
            NSString *args = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
            GHScreenCallbacks cb = source.cb;
            if (args && cb.on_drop_files) cb.on_drop_files(cb.ctx, args.UTF8String);
        }];
    });
}

uint64_t gh_screen_drag_id(GHScreenUI *ui) {
    return ui->view.activeDrag;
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
            if (view.activeDrag != drag) return false;
            dispatch_async(dispatch_get_main_queue(), ^{
                GHScreenView *target = view;
                if (target.activeDrag == drag) [target exportFiles:urls];
            });
            return true;
        }
        NSPasteboard *p = GHSessionBoard();
        [p clearContents];
        return [p writeObjects:urls];
    }
}
