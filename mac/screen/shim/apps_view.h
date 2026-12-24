/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* The view of one Windows window: drawing, mouse, keys, text and drops. Part of apps.m. */

@implementation GHCellView
- (instancetype)initWithFrame:(NSRect)frame {
    self = [super initWithFrame:frame];
    if (self) {
        [self updateTrackingAreas];
        [self registerForDraggedTypes:@[NSPasteboardTypeFileURL]];
    }
    return self;
}
- (void)setNote:(NSString *)note {
    if (!note.length) {
        _notePill.hidden = YES;
        if (noteCell == self) noteCell = nil;
        return;
    }
    if (!_notePill) {
        _notePill = [[GHNotePillView alloc] initWithFrame:NSZeroRect];
        _notePill.translatesAutoresizingMaskIntoConstraints = NO;
        _notePill.wantsLayer = YES;
        _notePill.layer.backgroundColor = [NSColor colorWithWhite:0 alpha:0.82].CGColor;
        _notePill.layer.cornerRadius = 15;
        _notePill.layer.zPosition = 2;
        _noteLabel = [NSTextField labelWithString:@""];
        _noteLabel.font = [NSFont systemFontOfSize:13 weight:NSFontWeightSemibold];
        _noteLabel.textColor = NSColor.whiteColor;
        _noteLabel.lineBreakMode = NSLineBreakByWordWrapping;
        _noteLabel.maximumNumberOfLines = 0;
        _noteLabel.translatesAutoresizingMaskIntoConstraints = NO;
        [_notePill addSubview:_noteLabel];
        [self addSubview:_notePill];
        [NSLayoutConstraint activateConstraints:@[
            [_noteLabel.topAnchor constraintEqualToAnchor:_notePill.topAnchor constant:6],
            [_noteLabel.bottomAnchor constraintEqualToAnchor:_notePill.bottomAnchor constant:-6],
            [_noteLabel.leadingAnchor constraintEqualToAnchor:_notePill.leadingAnchor constant:14],
            [_noteLabel.trailingAnchor constraintEqualToAnchor:_notePill.trailingAnchor constant:-14],
            [_notePill.topAnchor constraintEqualToAnchor:self.topAnchor constant:14],
            [_notePill.centerXAnchor constraintEqualToAnchor:self.centerXAnchor],
            [_notePill.widthAnchor constraintLessThanOrEqualToAnchor:self.widthAnchor constant:-24],
        ]];
    }
    _noteLabel.stringValue = note;
    _notePill.hidden = NO;
}
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { (void)event; return YES; }

- (double)cursorScale {
    return (_ratio >= 1 && _ratio <= 5) ? (1.0 / _ratio) : 1.0;
}

- (BOOL)cursorInsideAtPoint:(NSPoint)p {
    if (!windows || !_cell || blocked || suspended || self.inLiveResize ||
        self.window.miniaturized || !self.window.visible || self.window.attachedSheet) return NO;
    NSRect b = self.bounds;
    if (!NSPointInRect(p, b)) return NO;
    if (![_cell[@"popup"] boolValue] && [_cell[@"resizable"] boolValue]) {
        const CGFloat margin = 4.0;
        if (p.x < margin || p.x > b.size.width - margin || p.y > b.size.height - margin) return NO;
    }
    return YES;
}

- (void)updateHoveredAtPoint:(NSPoint)p {
    BOOL inside = [self cursorInsideAtPoint:p];
    if (inside) {
        hoveredCell = self;
        if (_cb.on_pointer_inside) _cb.on_pointer_inside(_cb.ctx, true, [self cursorScale], 0);
    } else if (hoveredCell == self) {
        hoveredCell = nil;
        if (_cb.on_pointer_inside) _cb.on_pointer_inside(_cb.ctx, false, 1.0, 0);
    }
}

- (void)clearHovered {
    if (hoveredCell != self) return;
    hoveredCell = nil;
    if (_cb.on_pointer_inside) _cb.on_pointer_inside(_cb.ctx, false, 1.0, 0);
}

- (void)setRatio:(double)ratio {
    BOOL changed = fabs(_ratio - ratio) > 0.001;
    _ratio = ratio;
    if (changed && hoveredCell == self && _cb.on_pointer_inside) {
        _cb.on_pointer_inside(_cb.ctx, true, [self cursorScale], 0);
    }
}

- (void)setCell:(NSDictionary *)cell {
    _cell = [cell copy];
    if (!_cell || [_cell[@"popup"] boolValue] ||
        [_cell[@"state"] isEqual:@"covered"] || [_cell[@"state"] isEqual:@"minimized"]) {
        [self clearPendingDrop];
        [self discardMarked];
        [self clearHovered];
        [self setNote:nil];
    }
    if (!_cell) {
        _pinchRemainder = 0;
    }
}

- (void)discardMarked {
    if (_markedText.length) [self.inputContext discardMarkedText];
    [self unmarkText];
}

- (void)updateMarkedPill {
    if (!_markedText.length) {
        _markedPill.hidden = YES;
        return;
    }
    if (!_markedPill) {
        _markedPill = [NSTextField labelWithString:@""];
        _markedPill.font = [NSFont systemFontOfSize:13 weight:NSFontWeightMedium];
        _markedPill.textColor = NSColor.whiteColor;
        _markedPill.backgroundColor = [NSColor colorWithWhite:0 alpha:0.78];
        _markedPill.drawsBackground = YES;
        _markedPill.wantsLayer = YES;
        _markedPill.layer.cornerRadius = 6;
        _markedPill.layer.masksToBounds = YES;
        _markedPill.layer.zPosition = 2;
        [self addSubview:_markedPill];
    }
    _markedPill.stringValue = [NSString stringWithFormat:@" %@ ", _markedText];
    [_markedPill sizeToFit];
    NSSize sz = _markedPill.frame.size;
    _markedPill.frame = NSMakeRect(12, MAX(8, self.bounds.size.height - sz.height - 12), sz.width, sz.height);
    _markedPill.hidden = NO;
}

- (void)viewWillMoveToWindow:(NSWindow *)newWindow {
    if (!newWindow) [self clearHovered];
    [super viewWillMoveToWindow:newWindow];
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *ta in self.trackingAreas) [self removeTrackingArea:ta];
    NSTrackingAreaOptions opts = NSTrackingMouseEnteredAndExited | NSTrackingCursorUpdate |
        NSTrackingActiveInActiveApp | NSTrackingInVisibleRect;
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect options:opts owner:self userInfo:nil]];
}

- (void)mouseEntered:(NSEvent *)event {
    [self updateHoveredAtPoint:[self convertPoint:event.locationInWindow fromView:nil]];
}

- (void)mouseExited:(NSEvent *)event {
    [self clearHovered];
}

- (void)cursorUpdate:(NSEvent *)event {
    (void)event;
    if (hoveredCell != self || !windows || !_cell || blocked || suspended || self.inLiveResize) {
        [[NSCursor arrowCursor] set];
        return;
    }
    GHScreenView *host = cursorHost;
    if (host.cursorAppearance == GH_CURSOR_HIDDEN && host.hiddenCursor) [host.hiddenCursor set];
    else if (host.cursorAppearance == GH_CURSOR_GUEST_HARDWARE && host.cachedGuestCursor) [host.cachedGuestCursor set];
    else [[NSCursor arrowCursor] set];
}

- (void)layout {
    [super layout];
    [self sizePicture];
    if (_markedPill && !_markedPill.hidden) [self updateMarkedPill];
}

// Keep the crop's proportions until Windows sends a picture of the new size.
- (void)sizePicture {
    NSDictionary *crop = _cell[@"cell"];
    CGSize size = self.bounds.size;
    CGFloat backing = self.window.backingScaleFactor ?: 1;
    CGFloat w = MAX(1, [crop[@"w"] doubleValue]), h = MAX(1, [crop[@"h"] doubleValue]);
    CGFloat scale = MIN(1, MIN(round(size.width * backing) / w, round(size.height * backing) / h));
    scale = MIN(scale, MIN(8192 / w, 8192 / h));
    scale = MIN(scale, sqrt((5120.0 * 2880) / (w * h)));
    CGSize draw = CGSizeMake(MAX(1, floor(w * scale)), MAX(1, floor(h * scale)));
    BOOL changed = !CGSizeEqualToSize(_picture.drawableSize, draw) || _picture.contentsScale != backing;
    _picture.contentsScale = backing;
    _picture.frame = self.bounds;
    _picture.drawableSize = draw;
    if (changed && !layingOut && _target && _cb.on_app_targets && [_presenter.appTargets containsObject:_target])
        _cb.on_app_targets(_cb.ctx, true);
}

- (void)viewDidChangeBackingProperties {
    [super viewDidChangeBackingProperties];
    self.needsLayout = YES;
}

static BOOL buttonUp(NSEventType type) {
    return type == NSEventTypeLeftMouseUp || type == NSEventTypeRightMouseUp || type == NSEventTypeOtherMouseUp;
}
- (void)releaseButton:(NSInteger)button {
    if (!downButtons[@(button)]) return;
    [downButtons removeObjectForKey:@(button)];
    if (_cb.on_mouse_button) _cb.on_mouse_button(_cb.ctx, (int)button, false);
    // A first click can finish before activation. No key window will see the modifier ups.
    if (!downButtons.count && (!NSApp.active || !keyOsmoseWindow())) [self syncModifiers:0];
}
- (void)releaseButtons {
    for (NSNumber *button in [downButtons allKeysForObject:self]) [self releaseButton:button.integerValue];
}
- (NSArray<GHQueuedInput *> *)takePendingInput {
    NSArray<GHQueuedInput *> *queue = _pendingKeys;
    _pendingKeys = nil;
    _pendingKeysOverflow = NO;
    return queue;
}
- (void)clearPendingKeys {
    // A focus click can already be down when typing starts to queue.
    for (GHQueuedInput *input in [self takePendingInput]) {
        if (buttonUp(input.event.type)) [self releaseButton:input.event.buttonNumber];
    }
}
- (void)queueInput:(NSEvent *)event {
    GHQueuedInput *input = [GHQueuedInput new];
    input.event = event;
    input.modifiers = physicalModifiers;
    [_pendingKeys addObject:input];
    if (_pendingKeys.count > 64) {
        [self clearPendingKeys];
        _pendingKeysOverflow = YES;
    }
}
- (void)clearPendingDrop {
    _pendingDrop = nil;
    _pendingDropGen++;
}
- (BOOL)canAcceptDropBoard:(NSPasteboard *)board source:(id)source mask:(NSDragOperation)mask {
    if (!windows || !_cell || blocked || suspended || [_cell[@"popup"] boolValue] ||
        [_cell[@"state"] isEqual:@"covered"] || [_cell[@"state"] isEqual:@"minimized"] ||
        self.inLiveResize || self.window.miniaturized || !self.window.visible || self.window.attachedSheet) return NO;
    if (source == self || !(mask & NSDragOperationCopy) || !_cb.on_drop_files ||
        ![board.types containsObject:NSPasteboardTypeFileURL]) return NO;
    return YES;
}
- (BOOL)hasConfirmedFocus {
    return windows && _cell && !blocked && !suspended &&
           ![_cell[@"popup"] boolValue] &&
           ![_cell[@"state"] isEqual:@"covered"] &&
           ![_cell[@"state"] isEqual:@"minimized"] &&
           confirmedFocusView == self;
}
- (BOOL)deliverPendingDropWhenReady:(BOOL)hostFocused {
    if (!_pendingDrop) return NO;
    if (!windows || !_cell || blocked || suspended || [_cell[@"popup"] boolValue] ||
        [_cell[@"state"] isEqual:@"covered"] || [_cell[@"state"] isEqual:@"minimized"] ||
        self.inLiveResize || self.window.miniaturized || !self.window.visible || self.window.attachedSheet) {
        [self clearPendingDrop];
        return NO;
    }
    if (!hostFocused || ![self hasConfirmedFocus]) return NO;
    NSString *json = _pendingDrop;
    [self clearPendingDrop];
    if (_cb.on_window_key_changed) _cb.on_window_key_changed(_cb.ctx, true);
    noteCell = self;
    if (_cb.on_drop_files) _cb.on_drop_files(_cb.ctx, json.UTF8String);
    return YES;
}
- (void)tryDeliverPendingDrop {
    [self deliverPendingDropWhenReady:(NSApp.active && self.window.keyWindow)];
}
- (BOOL)dropFromBoard:(NSPasteboard *)board source:(id)source mask:(NSDragOperation)mask {
    if (![self canAcceptDropBoard:board source:source mask:mask]) return NO;
    NSArray<NSURL *> *urls = GHDroppedFileURLsFromPasteboard(board);
    if (!urls.count) return NO;
    NSMutableArray<NSString *> *paths = [NSMutableArray arrayWithCapacity:urls.count];
    for (NSURL *u in urls) [paths addObject:u.path];
    NSData *json = [NSJSONSerialization dataWithJSONObject:paths options:0 error:nil];
    if (!json) return NO;
    NSString *s = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
    if (!s) return NO;
    cancelBlur();
    _pendingDrop = s;
    NSUInteger gen = ++_pendingDropGen;
    __weak GHCellView *weakSelf = self;
    // Wait for macOS activation and Windows focus confirmation; never fire a stale drop later.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 1500 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
        GHCellView *v = weakSelf;
        if (v && v.pendingDropGen == gen) [v clearPendingDrop];
    });
    [self activateForInput];
    dispatch_async(dispatch_get_main_queue(), ^{ [weakSelf tryDeliverPendingDrop]; });
    return YES;
}
- (NSDragOperation)draggingEntered:(id<NSDraggingInfo>)sender {
    return [self canAcceptDropBoard:sender.draggingPasteboard source:sender.draggingSource
                               mask:sender.draggingSourceOperationMask]
        ? NSDragOperationCopy : NSDragOperationNone;
}
- (BOOL)performDragOperation:(id<NSDraggingInfo>)sender {
    return [self dropFromBoard:sender.draggingPasteboard source:sender.draggingSource
                          mask:sender.draggingSourceOperationMask];
}

// AppKit can already have made this window key while another Windows app
// still owns the keyboard. A click or Dock selection must also cover that case.
- (void)requestFocus {
    if (!windows || !_cell || blocked || suspended || [_cell[@"popup"] boolValue] || _pendingKeys || _pendingKeysOverflow) return;
    clearConfirmedFocus();
    _pendingKeys = [NSMutableArray array];
    NSUInteger gen = ++_pendingKeysGen;
    __weak GHCellView *view = self;
    // The helper gives up after 800 ms. Never replay a failed handoff later.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        if (view && view.pendingKeysGen == gen) [view clearPendingKeys];
    });
    ask(@"focus", _cell[@"id"]);
}
- (void)activateForInput {
    if (!windows || !_cell || blocked || suspended) return;
    NSWindow *win = self.window;
    BOOL popup = [_cell[@"popup"] boolValue];
    if (!popup) wantedFocus = win;
    if (!NSApp.active) [NSApp activate];
    if (popup) return;
    if (win.miniaturized) [win deminiaturize:nil];
    [win makeKeyAndOrderFront:nil];
    if (win.keyWindow) lastFocus = win;
    [win makeFirstResponder:self];
    if (![self hasConfirmedFocus] || [_cell[@"state"] isEqual:@"covered"]) [self requestFocus];
}
- (BOOL)resignFirstResponder {
    [self clearPendingKeys];
    [self discardMarked];
    releaseGuestKeyboard(_cb);
    return YES;
}
- (void)windowDidBecomeKey:(NSNotification *)note {
    (void)note;
    if (!windows || !_cell || blocked || suspended || layingOut) return;
    cancelBlur();
    if (!_syncing) {
        wantedFocus = self.window;
        lastFocus = self.window;
    }
    [self.window makeFirstResponder:self];
    if (!_syncing) [self requestFocus];
    NSApp.applicationIconImage = dockIcon(_icon);
    if (_cb.on_window_key_changed) _cb.on_window_key_changed(_cb.ctx, NSApp.active && self.window.keyWindow && !self.window.attachedSheet);
    captureGuestKeyboard(_cb);
    [self tryDeliverPendingDrop];
}
- (void)windowDidResignKey:(NSNotification *)note {
    (void)note;
    if (confirmedFocusView == self) clearConfirmedFocus();
    [self clearPendingKeys];
    BOOL hadDrop = _pendingDrop != nil;
    [self clearPendingDrop];
    if (hadDrop) showLocalNote(@"The drop target changed");
    [self discardMarked];
    if (lastFocus == self.window) lastFocus = nil;
    releaseGuestKeyboard(_cb);
    // This can come after the desktop window has become key.
    if (_cb.on_window_key_changed && !cursorHost.window.keyWindow) _cb.on_window_key_changed(_cb.ctx, false);
    if (windows && _cell && !layingOut) scheduleBlur();
}
- (void)windowWillBeginSheet:(NSNotification *)note {
    (void)note;
    if (confirmedFocusView == self) clearConfirmedFocus();
    [self clearPendingKeys];
    [self clearPendingDrop];
    [self discardMarked];
    [self clearHovered];
    releaseGuestKeyboard(_cb);
    if (_cb.on_window_key_changed) _cb.on_window_key_changed(_cb.ctx, false);
    if (windows && _cell) scheduleBlur();
}
- (void)windowDidEndSheet:(NSNotification *)note {
    (void)note;
    if (!windows || !_cell || blocked || suspended) return;
    if (NSApp.active && self.window.keyWindow && !self.window.attachedSheet) {
        cancelBlur();
        [self.window makeFirstResponder:self];
        if (_cb.on_window_key_changed) _cb.on_window_key_changed(_cb.ctx, true);
        captureGuestKeyboard(_cb);
        if (![self hasConfirmedFocus]) [self requestFocus];
    }
}
- (BOOL)windowShouldClose:(NSWindow *)sender {
    (void)sender;
    [self discardMarked];
    ask(@"close", _cell[@"id"]);
    return NO; // An unsaved document can still ask a question.
}
- (void)windowWillMiniaturize:(NSNotification *)note {
    (void)note;
    [self releaseButtons];
    [self clearPendingDrop];
    [self discardMarked];
    [self clearHovered];
    [self setNote:nil];
    if (confirmedFocusView == self) clearConfirmedFocus();
    if (lastFocus == self.window) lastFocus = nil;
    if (!_syncing) ask(@"minimize", _cell[@"id"]);
}
- (void)windowWillStartLiveResize:(NSNotification *)note {
    (void)note;
    [self clearHovered];
    [self clearPendingDrop];
    [self discardMarked];
}
- (void)windowDidChangeOcclusionState:(NSNotification *)note {
    (void)note;
    if (_cell) publishTargets(_presenter, _cb);
}
- (void)windowDidMiniaturize:(NSNotification *)note {
    [self windowDidChangeOcclusionState:note];
}
- (void)windowDidDeminiaturize:(NSNotification *)note {
    [self windowDidChangeOcclusionState:note];
    // The Dock's animation ends long after `syncing`. Asked for again, Windows would move its focus here.
    if (!_syncing && !_windowsRestored) {
        clearConfirmedFocus();
        ask(@"restore", _cell[@"id"]);
    }
    _windowsRestored = NO;
}
- (void)windowDidResize:(NSNotification *)note {
    (void)note;
    if (!_syncing && !self.inLiveResize) [self sendSize];
}
- (void)viewDidEndLiveResize {
    [super viewDidEndLiveResize];
    [self sendSize];
}
- (void)fitGuestSize {
    if (self.inLiveResize || _ratio < 1 || !_cell || _resizeTimer.valid) return;
    NSDictionary *crop = _cell[@"cell"];
    NSSize size = NSMakeSize([crop[@"w"] doubleValue] / _ratio, [crop[@"h"] doubleValue] / _ratio);
    if (size.width < 1 || size.height < 1 || size.width > 8192 || size.height > 8192) return;
    NSWindow *win = self.window;
    NSRect area = win.screen.visibleFrame;
    if (_positioned && !NSIsEmptyRect(area)) {
        NSSize available = [win contentRectForFrameRect:area].size;
        CGFloat fit = MIN(1, MIN(available.width / size.width, available.height / size.height));
        size = NSMakeSize(size.width * fit, size.height * fit);
    }
    if (fabs(size.width - self.bounds.size.width) < 1 && fabs(size.height - self.bounds.size.height) < 1) return;
    NSRect frame = [win frameRectForContentRect:(NSRect){NSZeroPoint, size}];
    frame.origin = NSMakePoint(NSMinX(win.frame), NSMaxY(win.frame) - frame.size.height);
    if (_positioned && !NSIsEmptyRect(area)) frame = insideScreen(frame, area);
    BOOL syncing = _syncing;
    _syncing = YES;
    [win setFrame:frame display:NO];
    [self sizePicture];
    _syncing = syncing;
}
- (void)sendSize {
    if (_syncing || _ratio < 1 || ![_cell[@"resizable"] boolValue] || [_cell[@"popup"] boolValue]) return;
    CGSize size = self.bounds.size;
    [_resizeTimer invalidate];
    // The helper waits one second. Refusing the size need not produce another layout.
    __weak GHCellView *view = self;
    _resizeTimer = [NSTimer scheduledTimerWithTimeInterval:1.2 repeats:NO block:^(NSTimer *timer) {
        GHCellView *current = view;
        if (current.resizeTimer != timer) return;
        current.resizeTimer = nil;
        [current fitGuestSize];
    }];
    gh_apps_action("resize", [_cell[@"id"] UTF8String], round(size.width * _ratio), round(size.height * _ratio));
}

- (NSRect)shownPictureRect {
    NSRect b = self.bounds;
    NSDictionary *crop = _cell[@"cell"];
    CGFloat cw = [crop[@"w"] doubleValue], ch = [crop[@"h"] doubleValue];
    if (cw <= 0 || ch <= 0 || b.size.width <= 0 || b.size.height <= 0) return b;
    CGFloat scale = MIN(b.size.width / cw, b.size.height / ch);
    CGFloat w = cw * scale, h = ch * scale;
    return NSMakeRect(b.origin.x + (b.size.width - w) * 0.5,
                      b.origin.y + (b.size.height - h) * 0.5, w, h);
}
- (void)point:(NSEvent *)event {
    if (!windows || !_cell || blocked || suspended) return;
    NSRect shown = [self shownPictureRect];
    if (shown.size.width <= 0 || shown.size.height <= 0) return;
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    gh_apps_point(_cb.ctx, [_cell[@"id"] UTF8String],
                  p.x - shown.origin.x, p.y - shown.origin.y,
                  shown.size.width, shown.size.height);
}
- (void)mouseMoved:(NSEvent *)event {
    [self updateHoveredAtPoint:[self convertPoint:event.locationInWindow fromView:nil]];
    [self point:event];
}
- (void)mouseDragged:(NSEvent *)event {
    if (!_pendingKeys.count) { [self point:event]; return; }
    physicalModifiers = modifierSides(event.modifierFlags, 0);
    // A long drag must not fill the focus queue.
    if (_pendingKeys.lastObject.event.type == event.type) [_pendingKeys removeLastObject];
    [self queueInput:event];
}
- (void)rightMouseDragged:(NSEvent *)event { [self mouseDragged:event]; }
- (void)otherMouseDragged:(NSEvent *)event { [self mouseDragged:event]; }
- (void)syncModifiers:(uint16_t)sides {
    if (sides == sentModifiers || !_cb.on_flags_changed) return;
    NSEventModifierFlags flags = sides;
    if (sides & ShiftSides) flags |= NSEventModifierFlagShift;
    if (sides & ControlSides) flags |= NSEventModifierFlagControl;
    if (sides & OptionSides) flags |= NSEventModifierFlagOption;
    sentModifiers = sides;
    _cb.on_flags_changed(_cb.ctx, 0xFFFF, flags);
}
- (void)sendButton:(NSEvent *)event {
    NSInteger button = event.buttonNumber;
    BOOL up = buttonUp(event.type);
    if (up && !downButtons[@(button)]) return;
    [self syncModifiers:up ? typingModifiers(physicalModifiers) : physicalModifiers];
    [self point:event];
    if (up) [self releaseButton:button];
    else if (_cb.on_mouse_button) {
        downButtons[@(button)] = self;
        _cb.on_mouse_button(_cb.ctx, (int)button, true);
    }
}
- (void)button:(NSEvent *)event {
    BOOL down = !buttonUp(event.type);
    if (down && wakeIfPaused(self, event)) return;
    if (!down && _pendingKeys.count) {
        physicalModifiers = modifierSides(event.modifierFlags, 0);
        [self queueInput:event];
        return;
    }
    if (!windows || !_cell || blocked || suspended || self.inLiveResize ||
        self.window.miniaturized || self.window.attachedSheet) {
        if (!down && downButtons[@(event.buttonNumber)] == self) {
            [self syncModifiers:sentModifiers & modifierSides(event.modifierFlags, 0)];
            [self releaseButton:event.buttonNumber];
        }
        return;
    }
    if (down) {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        [self activateForInput];
        if (!captureGuestKeyboard(_cb)) return;
    }
    physicalModifiers = modifierSides(event.modifierFlags, 0);
    // A first click still focuses immediately. A later one must not pass waiting keystrokes.
    if (_pendingKeys.count) [self queueInput:event];
    else [self sendButton:event];
}
- (void)mouseDown:(NSEvent *)event { [self button:event]; }
- (void)mouseUp:(NSEvent *)event { [self button:event]; }
- (void)rightMouseDown:(NSEvent *)event { [self button:event]; }
- (void)rightMouseUp:(NSEvent *)event { [self button:event]; }
- (void)otherMouseDown:(NSEvent *)event { [self button:event]; }
- (void)otherMouseUp:(NSEvent *)event { [self button:event]; }
- (void)scrollWheel:(NSEvent *)event {
    if (!windows || !_cell || blocked || suspended || self.inLiveResize ||
        self.window.miniaturized || self.window.attachedSheet ||
        [_cell[@"state"] isEqual:@"covered"] || [_cell[@"state"] isEqual:@"minimized"]) return;
    [self point:event];
    if (_cb.on_scroll) _cb.on_scroll(_cb.ctx, event.scrollingDeltaX, event.scrollingDeltaY, event.hasPreciseScrollingDeltas,
        scrollGesturePhases(event.phase, event.momentumPhase));
}
- (void)magnifyWithEvent:(NSEvent *)event {
    if (!windows || !_cell || blocked || suspended || self.inLiveResize ||
        self.window.miniaturized || self.window.attachedSheet ||
        [_cell[@"state"] isEqual:@"covered"] || [_cell[@"state"] isEqual:@"minimized"]) return;
    double rem = _pinchRemainder;
    int steps = pinchSteps(&rem, event.phase, event.magnification);
    _pinchRemainder = rem;
    if (steps != 0) {
        [self point:event];
        if (_cb.on_scroll) _cb.on_scroll(_cb.ctx, 0, steps, false, 3);
    }
}
- (BOOL)canType {
    return windows && _cell && !blocked && !suspended && ![_cell[@"popup"] boolValue] &&
        !self.inLiveResize && !self.window.miniaturized && !self.window.attachedSheet &&
        self.window.keyWindow && self.window.firstResponder == self &&
        ![_cell[@"state"] isEqual:@"covered"] && ![_cell[@"state"] isEqual:@"minimized"];
}
- (BOOL)hasQueuedKeyDown:(uint16_t)code {
    for (GHQueuedInput *input in _pendingKeys.reverseObjectEnumerator) {
        NSEvent *ev = input.event;
        if ((ev.type == NSEventTypeKeyDown || ev.type == NSEventTypeKeyUp) && ev.keyCode == code)
            return ev.type == NSEventTypeKeyDown;
    }
    return NO;
}
- (BOOL)ignoreRepeat:(NSEvent *)event {
    if (!event.isARepeat) return NO;
    if (!appsCaptured) return YES;
    // A discarded queue cannot authorize a new press, even if focus is later granted.
    return [self hasConfirmedFocus] ? ![pressedKeys containsObject:@(event.keyCode)]
                                    : ![self hasQueuedKeyDown:event.keyCode];
}
- (BOOL)deferKey:(NSEvent *)event {
    if (![self canType] || !captureGuestKeyboard(_cb)) return YES;
    physicalModifiers = modifierSides(event.modifierFlags, 0);
    if ([self hasConfirmedFocus]) {
        if (event.type == NSEventTypeKeyDown) [pressedKeys addObject:@(event.keyCode)];
        return NO;
    }
    if (_pendingKeysOverflow) return YES;
    [self requestFocus];
    [self queueInput:event];
    return YES;
}
- (void)acceptFocus {
    if (![self hasConfirmedFocus]) return;
    [self tryDeliverPendingDrop];
    if (![self canType]) { [self clearPendingKeys]; return; }
    if (_pendingKeys && !captureGuestKeyboard(_cb)) { [self clearPendingKeys]; return; }
    NSArray<GHQueuedInput *> *queue = [self takePendingInput];
    if (!queue) return;
    uint16_t current = physicalModifiers;
    for (GHQueuedInput *input in queue) {
        NSEvent *event = input.event;
        physicalModifiers = input.modifiers;
        switch (event.type) {
            case NSEventTypeFlagsChanged: [self flagsChanged:event]; break;
            case NSEventTypeKeyUp: [self keyUp:event]; break;
            case NSEventTypeKeyDown:
                if (![self performKeyEquivalent:event]) [self keyDown:event];
                break;
            case NSEventTypeLeftMouseDragged:
            case NSEventTypeRightMouseDragged:
            case NSEventTypeOtherMouseDragged:
                [self syncModifiers:typingModifiers(input.modifiers)];
                [self point:event];
                break;
            default: [self sendButton:event]; break;
        }
    }
    physicalModifiers = current;
    [self syncModifiers:typingModifiers(current)];
}
- (void)sendChordCtrl:(BOOL)ctrl shift:(BOOL)shift key:(uint16_t)code restoreFlags:(NSEventModifierFlags)flags {
    if (code == 0xFFFF || ![self canType] || ![self hasConfirmedFocus] || !captureGuestKeyboard(_cb)) return;
    [self discardMarked];
    uint16_t restore = typingModifiers(modifierSides(flags, 0));
    uint16_t want = 0;
    if (ctrl) want |= (restore & ControlSides) ?: NX_DEVICELCTLKEYMASK;
    if (shift) want |= (restore & ShiftSides) ?: NX_DEVICELSHIFTKEYMASK;
    [self syncModifiers:want];
    if (_cb.on_key) {
        _cb.on_key(_cb.ctx, code, true, false);
        _cb.on_key(_cb.ctx, code, false, false);
    }
    [downKeys removeObject:@(code)];
    [self syncModifiers:restore];
}

- (void)sendMenuShortcut:(unichar)ch {
    if (![self canType] || ![self hasConfirmedFocus]) return;
    uint16_t code = keyCodeForShortcutChar(ch, NULL);
    if (code == 0xFFFF) return;
    cancelPendingDropsWithReason(self, @"The drop target changed");
    [self sendChordCtrl:YES shift:NO key:code restoreFlags:NSEvent.modifierFlags];
}

// NSTextInputClient: handles Mac Option characters, dead keys and macOS input methods.
- (void)insertText:(id)string replacementRange:(NSRange)replacementRange {
    (void)replacementRange;
    NSString *text = [string isKindOfClass:NSAttributedString.class] ? [(NSAttributedString *)string string] : string;
    _markedText = nil;
    _markedSelectedRange = NSMakeRange(NSNotFound, 0);
    [self updateMarkedPill];
    if (![self canType] || ![self hasConfirmedFocus]) return;
    if ([text isKindOfClass:NSString.class] && isPrintableText(text)) {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        _textInserted = YES;
        [self syncModifiers:physicalModifiers & ~OptionSides];
        sendTextChunks(_cell[@"id"], text);
    }
}
- (void)setMarkedText:(id)string selectedRange:(NSRange)selectedRange replacementRange:(NSRange)replacementRange {
    (void)replacementRange;
    if (![self canType]) { [self unmarkText]; return; }
    NSString *text = [string isKindOfClass:NSAttributedString.class] ? [(NSAttributedString *)string string] : string;
    _markedText = ([text isKindOfClass:NSString.class] && text.length) ? [text copy] : nil;
    _markedSelectedRange = _markedText ? selectedRange : NSMakeRange(NSNotFound, 0);
    [self updateMarkedPill];
}
- (void)unmarkText {
    _markedText = nil;
    _markedSelectedRange = NSMakeRange(NSNotFound, 0);
    [self updateMarkedPill];
}
- (NSRange)selectedRange { return NSMakeRange(0, 0); }
- (NSRange)markedRange {
    return _markedText.length ? NSMakeRange(0, _markedText.length) : NSMakeRange(NSNotFound, 0);
}
- (BOOL)hasMarkedText { return _markedText.length > 0; }
- (NSAttributedString *)attributedSubstringForProposedRange:(NSRange)range actualRange:(NSRangePointer)actualRange {
    (void)range; (void)actualRange; return nil;
}
- (NSArray<NSAttributedStringKey> *)validAttributesForMarkedText { return @[]; }
- (NSRect)firstRectForCharacterRange:(NSRange)range actualRange:(NSRangePointer)actualRange {
    (void)range;
    if (actualRange) *actualRange = NSMakeRange(0, 0);
    NSRect local = NSMakeRect(16, MAX(0, self.bounds.size.height - 32), 1, 20);
    return [self.window convertRectToScreen:[self convertRect:local toView:nil]];
}
- (NSUInteger)characterIndexForPoint:(NSPoint)point { (void)point; return NSNotFound; }
- (void)doCommandBySelector:(SEL)selector { (void)selector; }

- (void)keyDown:(NSEvent *)event {
    // Shortcuts kept for macOS (e.g. Command+,) must never leak to Windows as bare keys.
    if (event.modifierFlags & NSEventModifierFlagCommand) return;
    if (wakeIfPaused(self, event)) return;
    if ([self ignoreRepeat:event]) return;
    if (windows && _cell && !blocked && !suspended && !self.inLiveResize &&
        !self.window.miniaturized && !self.window.attachedSheet) {
        cancelPendingDropsWithReason(self,
            event.keyCode == 53 ? @"File transfer cancelled" : @"The drop target changed");
    }
    if ([self deferKey:event]) return;
    NSEventModifierFlags mods = event.modifierFlags &
        (NSEventModifierFlagCommand | NSEventModifierFlagControl | NSEventModifierFlagOption | NSEventModifierFlagShift);
    BOOL optOnly = (mods & NSEventModifierFlagOption) &&
        !(mods & (NSEventModifierFlagCommand | NSEventModifierFlagControl));
    BOOL hadMarked = _markedText.length > 0;
    if (optOnly && !hadMarked) {
        BOOL hasShift = (mods & NSEventModifierFlagShift) != 0;
        uint16_t code = event.keyCode;
        // Option+arrows move/select by word or paragraph; Option+Backspace/Delete erase a word.
        if (code >= 0x7B && code <= 0x7E) {
            [self sendChordCtrl:YES shift:hasShift key:code restoreFlags:event.modifierFlags];
            return;
        }
        if (!hasShift && (code == 0x33 || code == 0x75)) {
            [self sendChordCtrl:YES shift:NO key:code restoreFlags:event.modifierFlags];
            return;
        }
    }
    BOOL deadKey = !(mods & (NSEventModifierFlagCommand | NSEventModifierFlagControl)) &&
        event.characters.length == 0;
    BOOL useText = optOnly || deadKey || hadMarked ||
        (!(mods & (NSEventModifierFlagCommand | NSEventModifierFlagControl)) && isInputMethodActive());
    if (useText) {
        _textInserted = NO;
        [self interpretKeyEvents:@[event]];
        if (_textInserted || _markedText.length > 0 || hadMarked) return;
    }
    [self syncModifiers:physicalModifiers];
    BOOL alreadyDown = [downKeys containsObject:@(event.keyCode)];
    [downKeys addObject:@(event.keyCode)];
    // If Windows does not hold the key yet (e.g. Option+Left held, then Option released while Left
    // stays down), send the first bare repeat as a press so input_bridge does not drop it.
    if (_cb.on_key) _cb.on_key(_cb.ctx, event.keyCode, true, event.isARepeat && alreadyDown);
}
- (void)handleKeyUp:(NSEvent *)event {
    NSNumber *code = @(event.keyCode);
    [pressedKeys removeObject:code];
    if (!windows || !_cell || blocked) return;
    physicalModifiers = modifierSides(event.modifierFlags, 0);
    // Any key whose down went to Windows must get its up regardless of current modifiers.
    if ([downKeys containsObject:code]) {
        [downKeys removeObject:code];
        if (!suspended && _cb.on_key) {
            [self syncModifiers:typingModifiers(physicalModifiers)];
            _cb.on_key(_cb.ctx, event.keyCode, false, false);
        }
    } else if ([self hasQueuedKeyDown:event.keyCode]) {
        [self queueInput:event];
    }
}
- (void)keyUp:(NSEvent *)event {
    [self handleKeyUp:event];
}
- (void)flagsChanged:(NSEvent *)event {
    if (!windows || !_cell || blocked) return;
    uint16_t code = event.keyCode;
    if (code == 54 || code == 55) return;
    uint16_t before = physicalModifiers;
    physicalModifiers = modifierSides(event.modifierFlags, code);
    if (suspended) return;
    if (code == 57) {
        // Caps Lock is a tap, so it has its own place in the queue.
        if (![self deferKey:event] && _cb.on_flags_changed) {
            [self syncModifiers:typingModifiers(physicalModifiers)];
            _cb.on_flags_changed(_cb.ctx, code, event.modifierFlags);
        }
        return;
    }
    uint16_t want = typingModifiers(physicalModifiers);
    if ([self canType] && [self hasConfirmedFocus] && captureGuestKeyboard(_cb)) {
        [self syncModifiers:want];
    } else {
        // Always release a forwarded modifier, even on a popup or after a refusal.
        [self syncModifiers:sentModifiers & want];
        if ((want & ~before) && [self canType]) [self requestFocus];
    }
}
- (BOOL)performKeyEquivalent:(NSEvent *)event {
    if (event.type != NSEventTypeKeyDown) return NO;
    unichar ch = shortcutChar(event, NULL);
    NSString *key = ch ? [NSString stringWithCharacters:&ch length:1] : @"";
    NSEventModifierFlags mods = event.modifierFlags &
        (NSEventModifierFlagCommand | NSEventModifierFlagControl | NSEventModifierFlagOption | NSEventModifierFlagShift);
    BOOL isClip = GHClipboardShortcut(event.modifierFlags, key);
    if (vmPaused && ![_cell[@"popup"] boolValue]) {
        if (isClip) {
            wakeIfPaused(self, event);
            return YES;
        }
        if (!(mods & NSEventModifierFlagCommand)) return NO;
        if (ch == 'q' || ch == 'h' || ch == 'm' || ch == ',' || ch == '\t' || ch == '`') return NO;
        wakeIfPaused(self, event);
        return YES;
    }
    if (!isClip) {
        if (!(mods & NSEventModifierFlagCommand)) return NO;
        // macOS keeps its own application, hide, minimize, settings and window-switch shortcuts.
        if (ch == 'q' || ch == 'h' || ch == 'm' || ch == ',' || ch == '\t' || ch == '`') return NO;
    }
    if ([self ignoreRepeat:event]) return YES;
    if (isClip) {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        // Never defer a clipboard command for replay after a focus handoff.
        if ([self canType] && [self hasConfirmedFocus] && !event.isARepeat) {
            [self discardMarked];
            GHSendClipboard(self.window, _cb);
        }
        return YES;
    }
    if (mods == (NSEventModifierFlagCommand | NSEventModifierFlagShift) && ch == 'w') {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        if (!event.isARepeat && windows && _cell && !blocked && !suspended && ![_cell[@"popup"] boolValue]) {
            [self discardMarked];
            [self.window performClose:nil];
        }
        return YES;
    }
    if (mods == (NSEventModifierFlagCommand | NSEventModifierFlagShift) && ch == 'z') {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        if ([self deferKey:event]) return YES;
        [self sendChordCtrl:YES shift:NO key:keyCodeForShortcutChar('y', NULL) restoreFlags:event.modifierFlags];
        return YES;
    }
    // Command+arrows jump to line or document boundaries (and extend selection with Shift).
    if (mods == NSEventModifierFlagCommand || mods == (NSEventModifierFlagCommand | NSEventModifierFlagShift)) {
        BOOL hasShift = (mods & NSEventModifierFlagShift) != 0;
        uint16_t code = event.keyCode;
        if (code == 0x7B || code == 0x7C || code == 0x7D || code == 0x7E) {
            cancelPendingDropsWithReason(self, @"The drop target changed");
            if ([self deferKey:event]) return YES;
            BOOL doc = (code == 0x7E || code == 0x7D);
            uint16_t target = (code == 0x7B || code == 0x7E) ? 0x73 : 0x77; // Home / End
            [self sendChordCtrl:doc shift:hasShift key:target restoreFlags:event.modifierFlags];
            return YES;
        }
        if (!hasShift && code == 0x33) {
            // Command+Backspace deletes from the caret to the start of the line.
            cancelPendingDropsWithReason(self, @"The drop target changed");
            if ([self deferKey:event]) return YES;
            [self sendChordCtrl:NO shift:YES key:0x73 restoreFlags:0];
            [self sendChordCtrl:NO shift:NO key:0x33 restoreFlags:event.modifierFlags];
            return YES;
        }
    }
    // Common editing, tab and document shortcuts map Command to Control in Windows.
    if (mods == NSEventModifierFlagCommand && key.length == 1 && [@"acvxzsyfntwpro" containsString:key]) {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        if ([self deferKey:event]) return YES;
        if (event.isARepeat && [@"wntops" containsString:key]) return YES;
        [self sendChordCtrl:YES shift:NO key:event.keyCode restoreFlags:event.modifierFlags];
        return YES;
    }
    if (mods == (NSEventModifierFlagCommand | NSEventModifierFlagShift) &&
        key.length == 1 && [@"acvxsfntpro" containsString:key]) {
        cancelPendingDropsWithReason(self, @"The drop target changed");
        if ([self deferKey:event]) return YES;
        if (event.isARepeat && [@"ntops" containsString:key]) return YES;
        [self sendChordCtrl:YES shift:YES key:event.keyCode restoreFlags:event.modifierFlags];
        return YES;
    }
    return NO;
}
@end
