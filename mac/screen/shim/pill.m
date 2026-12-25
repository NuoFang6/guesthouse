/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"

@interface GHPillIconButton : NSButton
@property (nonatomic, strong) NSColor *normalBg;
@property (nonatomic, strong) NSColor *hoverBg;
@property (nonatomic, assign) BOOL hovered;
@property (nonatomic, strong, nullable) NSTrackingArea *hoverArea;
@end

@implementation GHPillIconButton
+ (instancetype)buttonWithSymbol:(NSString *)symbol
                            size:(CGFloat)size
                          radius:(CGFloat)radius
                        normalBg:(NSColor *)normalBg
                         hoverBg:(NSColor *)hoverBg
                          target:(id)target
                          action:(SEL)action {
    GHPillIconButton *b = [[GHPillIconButton alloc] initWithFrame:NSMakeRect(0, 0, size, size)];
    b.translatesAutoresizingMaskIntoConstraints = NO;
    b.bordered = NO;
    b.title = @"";
    b.target = target;
    b.action = action;
    b.refusesFirstResponder = YES;
    b.focusRingType = NSFocusRingTypeNone;
    b.wantsLayer = YES;
    b.layer.cornerRadius = radius;
    b.normalBg = normalBg;
    b.hoverBg = hoverBg;
    b.layer.backgroundColor = normalBg.CGColor;
    [b setSymbol:symbol pointSize:(size >= 28.0 ? 12.5 : 11.0)];
    [NSLayoutConstraint activateConstraints:@[
        [b.widthAnchor constraintEqualToConstant:size],
        [b.heightAnchor constraintEqualToConstant:size],
    ]];
    return b;
}

- (void)setSymbol:(NSString *)symbol pointSize:(CGFloat)pt {
    NSImageSymbolConfiguration *cfg = [NSImageSymbolConfiguration configurationWithPointSize:pt weight:NSFontWeightMedium];
    NSImage *img = [NSImage imageWithSystemSymbolName:symbol accessibilityDescription:symbol];
    if (cfg && img) img = [img imageWithSymbolConfiguration:cfg];
    self.image = img;
    self.imagePosition = NSImageOnly;
    self.contentTintColor = [NSColor colorWithWhite:0.96 alpha:1.0];
}

- (void)applyBg {
    self.layer.backgroundColor = (self.enabled && self.hovered) ? self.hoverBg.CGColor : self.normalBg.CGColor;
}

- (void)setEnabled:(BOOL)enabled {
    [super setEnabled:enabled];
    self.alphaValue = enabled ? 1.0 : 0.4;
    [self applyBg];
}

- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    if (self.hoverArea) [self removeTrackingArea:self.hoverArea];
    NSTrackingAreaOptions opts = NSTrackingMouseEnteredAndExited | NSTrackingActiveAlways | NSTrackingInVisibleRect;
    self.hoverArea = [[NSTrackingArea alloc] initWithRect:NSZeroRect options:opts owner:self userInfo:nil];
    [self addTrackingArea:self.hoverArea];
}

- (void)mouseEntered:(NSEvent *)event {
    (void)event;
    self.hovered = YES;
    [self applyBg];
}

- (void)mouseExited:(NSEvent *)event {
    (void)event;
    self.hovered = NO;
    [self applyBg];
}
@end

@interface GHPillView () <NSMenuDelegate>
@property (nonatomic, strong) NSTextField *nameLabel;
@property (nonatomic, strong) NSTextField *hintLabel;
@property (nonatomic, strong) NSLayoutConstraint *captionWidth;
@property (nonatomic, strong) GHPillIconButton *pointerBtn, *boltBtn, *speakerBtn, *micBtn, *cameraBtn, *moreBtn;
@property (nonatomic, strong) NSButton *minBtn, *fullscreenBtn, *muteBtn, *retryBtn;
@property (nonatomic, strong) GHResourceCard *card;
@property (nonatomic, strong) NSGlassEffectView *soundPanel;
@property (nonatomic, strong) NSSlider *slider;
@property (nonatomic, strong) NSTextField *soundNotice;
@property (nonatomic) BOOL micEnabled, cameraEnabled, micPending, cameraPending, muted;
@property (nonatomic, strong) NSMutableArray<NSString *> *sendKeyTitles;
@property (nonatomic, assign) BOOL hasInput, pointerTaken, captured, running, statsOn, isFullscreen;
@property (nonatomic, assign) BOOL menuOpen;
@property (nonatomic, strong, nullable) NSTimer *restTimer;
@end

@implementation GHPillView

- (GHPillIconButton *)icon:(NSString *)symbol title:(NSString *)title action:(SEL)action {
    GHPillIconButton *button = [GHPillIconButton buttonWithSymbol:symbol size:26 radius:13 normalBg:NSColor.clearColor
                                                         hoverBg:[NSColor colorWithWhite:1 alpha:0.14] target:self action:action];
    button.toolTip = title;
    button.accessibilityLabel = title;
    return button;
}

- (NSButton *)light:(NSColor *)color label:(NSString *)label action:(SEL)action {
    NSButton *button = [NSButton buttonWithTitle:@"" target:self action:action];
    button.translatesAutoresizingMaskIntoConstraints = NO;
    button.bordered = NO;
    button.refusesFirstResponder = YES;
    NSSize size = NSMakeSize(18, 26);
    button.image = [NSImage imageWithSize:size flipped:NO drawingHandler:^BOOL(NSRect rect) {
        [color setFill];
        [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(NSMidX(rect) - 6.5, NSMidY(rect) - 6.5, 13, 13)] fill];
        return YES;
    }];
    button.toolTip = label;
    button.accessibilityLabel = label;
    [NSLayoutConstraint activateConstraints:@[
        [button.widthAnchor constraintEqualToConstant:size.width],
        [button.heightAnchor constraintEqualToConstant:size.height],
    ]];
    return button;
}

- (instancetype)initWithTitle:(NSString *)title callbacks:(GHScreenCallbacks)cb {
    self = [super initWithFrame:NSZeroRect];
    if (!self) return nil;
    _cb = cb;
    _sendKeyTitles = [NSMutableArray new];
    self.hidden = YES;
    self.cornerRadius = 20;
    NSButton *close = [self light:NSColor.systemRedColor label:@"Close Window" action:@selector(onClose:)];
    _minBtn = [self light:NSColor.systemYellowColor label:@"Minimize" action:@selector(onMinimize:)];
    _fullscreenBtn = [self light:NSColor.systemGreenColor label:@"Full Screen" action:@selector(onFullscreen:)];
    NSStackView *lights = [NSStackView stackViewWithViews:@[close, _minBtn, _fullscreenBtn]];
    lights.spacing = 0;
    _nameLabel = [NSTextField labelWithString:(title ?: @"Screen")];
    _nameLabel.font = [NSFont systemFontOfSize:13.0 weight:NSFontWeightSemibold];
    _nameLabel.textColor = [NSColor colorWithWhite:0.96 alpha:1.0];
    _nameLabel.lineBreakMode = NSLineBreakByTruncatingTail;
    _nameLabel.maximumNumberOfLines = 1;
    [_nameLabel setContentCompressionResistancePriority:NSLayoutPriorityDefaultLow forOrientation:NSLayoutConstraintOrientationHorizontal];

    _hintLabel = [NSTextField labelWithString:@""];
    _hintLabel.font = [NSFont systemFontOfSize:11];
    _hintLabel.textColor = NSColor.secondaryLabelColor;
    _hintLabel.lineBreakMode = NSLineBreakByTruncatingTail;
    _hintLabel.maximumNumberOfLines = 1;
    [_hintLabel setContentCompressionResistancePriority:NSLayoutPriorityDefaultLow forOrientation:NSLayoutConstraintOrientationHorizontal];
    NSStackView *caption = [NSStackView stackViewWithViews:@[_nameLabel, _hintLabel]];
    caption.orientation = NSUserInterfaceLayoutOrientationVertical;
    caption.alignment = NSLayoutAttributeLeading;
    caption.spacing = 0;
    _captionWidth = [caption.widthAnchor constraintEqualToConstant:MIN(200, _nameLabel.intrinsicContentSize.width)];
    _captionWidth.priority = NSLayoutPriorityDefaultHigh;
    _captionWidth.active = YES;
    _pointerBtn = [self icon:@"scope" title:@"Take the Pointer" action:@selector(onPointer:)];
    _boltBtn = [self icon:@"bolt" title:@"GPU, CPU and memory usage" action:@selector(toggleCard:)];
    _speakerBtn = [self icon:@"speaker.wave.2" title:@"Guest volume" action:@selector(toggleSound:)];
    _micBtn = [self icon:@"mic.slash" title:@"Share Mac microphone" action:@selector(toggleMic:)];
    _cameraBtn = [self icon:@"video.slash" title:@"Share Mac camera" action:@selector(toggleCamera:)];
    _moreBtn = [self icon:@"ellipsis" title:@"More" action:@selector(onMore:)];
    NSStackView *stack = [NSStackView stackViewWithViews:@[lights, caption, _pointerBtn, _boltBtn, _speakerBtn, _micBtn, _cameraBtn, _moreBtn]];
    stack.spacing = 5;
    stack.edgeInsets = NSEdgeInsetsMake(0, 12, 0, 12);
    stack.alignment = NSLayoutAttributeCenterY;
    stack.detachesHiddenViews = NO;
    self.contentView = stack;
    return self;
}

- (void)setMachineTitle:(NSString *)title {
    _nameLabel.stringValue = (title && title.length > 0) ? title : @"Screen";
    [self refreshHint];
}

- (void)refreshHint {
    _hintLabel.stringValue = _pointerTaken ? @"Pointer locked · ⌃⌥ releases" :
        _captured ? @"Keyboard captured · ⌃⌥ releases" : self.window.subtitle ?: @"";
    [self layoutPanels];
    _pointerBtn.toolTip = _pointerTaken ? @"Give the Pointer Back" : @"Take the Pointer";
    _pointerBtn.accessibilityLabel = _pointerBtn.toolTip;
}

- (void)setCaptureCaptured:(BOOL)captured pointerTaken:(BOOL)pointerTaken systemName:(NSString *)sys {
    _captured = captured;
    _pointerTaken = pointerTaken;
    (void)sys;
    if (_pointerTaken) [self dismiss];
    [self refreshHint];
}

- (void)setHasInput:(BOOL)hasInput pointerTaken:(BOOL)pointerTaken running:(BOOL)running statsOn:(BOOL)statsOn sound:(BOOL)sound {
    _hasInput = hasInput;
    _pointerTaken = pointerTaken;
    _running = running;
    _statsOn = statsOn;
    _speakerBtn.enabled = sound;
    _pointerBtn.enabled = hasInput;
    _micBtn.enabled = !self.micPending && (hasInput || self.micEnabled);
    _cameraBtn.enabled = !self.cameraPending && (hasInput || self.cameraEnabled);
    [self refreshHint];
    if (_pointerTaken) [self dismiss];
}

- (void)updateSendKeyTitles:(NSArray<NSString *> *)titles {
    [_sendKeyTitles setArray:titles ?: @[]];
}

- (void)setFullscreen:(BOOL)fullscreen {
    _isFullscreen = fullscreen;
    _fullscreenBtn.toolTip = fullscreen ? @"Exit Full Screen" : @"Full Screen";
    _fullscreenBtn.accessibilityLabel = _fullscreenBtn.toolTip;
    _minBtn.toolTip = fullscreen ? @"Hide Viewer" : @"Minimize";
    _minBtn.accessibilityLabel = _minBtn.toolTip;
    [self layoutPanels];
}

- (CGFloat)topNotchInset {
    if (!_isFullscreen) return 0;
    NSWindow *win = self.window;
    NSScreen *scr = win.screen;
    if (!win || !scr) return 0;
    if (@available(macOS 12.0, *)) {
        CGFloat safeTop = scr.safeAreaInsets.top;
        if (safeTop <= 0) return 0;
        CGFloat overlap = NSMaxY(win.frame) - (NSMaxY(scr.frame) - safeTop);
        return overlap > 0 ? ceil(overlap) : 0;
    }
    return 0;
}

- (void)invalidateTimers {
    [_restTimer invalidate];
    _restTimer = nil;
}

- (void)dismiss {
    [self invalidateTimers];
    self.hidden = YES;
    if (_soundPanel && !_soundPanel.hidden) [self toggleSound:nil];
    if ([self.superview isKindOfClass:[GHScreenView class]])
        [(GHScreenView *)self.superview refreshDirectDisplaySnapshot];
}

- (BOOL)inRevealArea:(NSPoint)p {
    CGFloat w = NSWidth(self.superview.bounds);
    CGFloat topInset = [self topNotchInset];
    return p.y >= topInset && p.y <= topInset + 64 && p.x >= w / 3 && p.x <= 2 * w / 3;
}

- (void)updatePointer:(NSPoint)p inside:(BOOL)inside pointerLocked:(BOOL)locked {
    if (locked || !self.window.keyWindow || self.window.attachedSheet) { [self dismiss]; return; }
    if (_menuOpen || (!self.hidden && inside &&
        (NSPointInRect(p, NSInsetRect(self.frame, -16, -10)) ||
         (!_soundPanel.hidden && NSPointInRect(p, NSInsetRect(_soundPanel.frame, -6, -6)))))) return;
    if (!inside || ![self inRevealArea:p]) { [self dismiss]; return; }
    if (!self.hidden || _restTimer || NSEvent.pressedMouseButtons != 0) return;
    __weak GHPillView *weak = self;
    _restTimer = [NSTimer scheduledTimerWithTimeInterval:0.30 repeats:NO block:^(NSTimer *timer) {
        (void)timer;
        GHPillView *s = weak;
        s.restTimer = nil;
        NSWindow *win = s.window;
        if (!win.keyWindow || win.attachedSheet || NSEvent.pressedMouseButtons != 0 || s.pointerTaken) return;
        NSPoint location = [s.superview convertPoint:win.mouseLocationOutsideOfEventStream fromView:nil];
        if ([s inRevealArea:location]) {
            s.hidden = NO;
            if ([s.superview isKindOfClass:[GHScreenView class]])
                [(GHScreenView *)s.superview refreshDirectDisplaySnapshot];
        }
    }];
}

- (BOOL)containsWindowPoint:(NSPoint)p {
    return !_pointerTaken && ((!self.hidden && NSPointInRect(p, self.frame)) ||
        (!_soundPanel.hidden && NSPointInRect(p, _soundPanel.frame)) ||
        (!_card.hidden && NSPointInRect(p, _card.frame)));
}

- (NSView *)hitTest:(NSPoint)point {
    NSView *hit = [super hitTest:point];
    if (!hit) return nil;
    for (NSView *v = hit; v && v != self; v = v.superview) {
        if ([v isKindOfClass:NSButton.class]) return v;
    }
    return self;
}

- (void)installPanelsInView:(NSView *)view {
    __weak GHPillView *weak = self;
    _card = [[GHResourceCard alloc] initWithClose:^{ [weak toggleCard:nil]; }];
    [view addSubview:_card positioned:NSWindowBelow relativeTo:self];
    _soundPanel = [[NSGlassEffectView alloc] initWithFrame:NSZeroRect];
    _soundPanel.cornerRadius = 14;
    _soundPanel.hidden = YES;
    NSView *body = [[NSView alloc] initWithFrame:NSZeroRect];
    _soundPanel.contentView = body;
    _muteBtn = [self icon:@"speaker.wave.2.fill" title:@"Mute VM sound" action:@selector(toggleMute:)];
    _slider = [NSSlider sliderWithValue:255 minValue:0 maxValue:255 target:self action:@selector(setGain:)];
    _slider.translatesAutoresizingMaskIntoConstraints = NO;
    _slider.accessibilityLabel = @"VM playback volume";
    _slider.numberOfTickMarks = 0;
    _slider.continuous = YES;
    _slider.refusesFirstResponder = YES;
    _soundNotice = [NSTextField labelWithString:@"Connecting to VM sound…"];
    _soundNotice.font = [NSFont systemFontOfSize:11];
    _soundNotice.lineBreakMode = NSLineBreakByWordWrapping;
    _soundNotice.maximumNumberOfLines = 3;
    _soundNotice.translatesAutoresizingMaskIntoConstraints = NO;
    _retryBtn = [NSButton buttonWithTitle:@"Retry" target:self action:@selector(retryOutput:)];
    _retryBtn.bezelStyle = NSBezelStyleAccessoryBarAction;
    _retryBtn.refusesFirstResponder = YES;
    _retryBtn.translatesAutoresizingMaskIntoConstraints = NO;
    for (NSView *child in @[_muteBtn, _slider, _soundNotice, _retryBtn]) [body addSubview:child];
    [NSLayoutConstraint activateConstraints:@[
        [_muteBtn.leadingAnchor constraintEqualToAnchor:body.leadingAnchor constant:10],
        [_muteBtn.centerYAnchor constraintEqualToAnchor:body.centerYAnchor],
        [_slider.leadingAnchor constraintEqualToAnchor:_muteBtn.trailingAnchor constant:8],
        [_slider.trailingAnchor constraintEqualToAnchor:body.trailingAnchor constant:-10],
        [_slider.centerYAnchor constraintEqualToAnchor:body.centerYAnchor],
        [_soundNotice.leadingAnchor constraintEqualToAnchor:body.leadingAnchor constant:10],
        [_soundNotice.trailingAnchor constraintEqualToAnchor:_retryBtn.leadingAnchor constant:-6],
        [_soundNotice.centerYAnchor constraintEqualToAnchor:body.centerYAnchor],
        [_retryBtn.trailingAnchor constraintEqualToAnchor:body.trailingAnchor constant:-8],
        [_retryBtn.centerYAnchor constraintEqualToAnchor:body.centerYAnchor],
    ]];
    [self setOutputLevel:-1 muted:NO notice:nil];
    [view addSubview:_soundPanel positioned:NSWindowAbove relativeTo:self];
}

- (void)layoutPanels {
    // At small widths only the caption truncates. The fixed controls keep their hit areas.
    CGFloat screen = NSWidth(self.superview.bounds);
    CGFloat desired = MIN(200, MAX(_nameLabel.intrinsicContentSize.width, _hintLabel.intrinsicContentSize.width));
    CGFloat caption = MIN(desired, MAX(0, screen - 289));
    if (_captionWidth.constant != caption) _captionWidth.constant = caption;
    CGFloat capsuleWidth = MIN(screen, 269 + caption);
    CGFloat topInset = [self topNotchInset];
    self.frame = NSMakeRect(round((screen - capsuleWidth) / 2), topInset + 8, capsuleWidth, 40);
    _card.topInset = topInset;
    [_card layoutInScreen];
    NSRect speaker = [_speakerBtn convertRect:_speakerBtn.bounds toView:self.superview];
    CGFloat width = MIN(196, NSWidth(self.superview.bounds));
    CGFloat x = MAX(0, MIN(NSMidX(speaker) - width / 2, NSWidth(self.superview.bounds) - width));
    _soundPanel.frame = NSMakeRect(x, NSMaxY(self.frame) + 4, width, _soundNotice.hidden ? 44 : 60);
}

- (void)toggleCard:(id)sender {
    (void)sender;
    _card.hidden = !_card.hidden;
    [_boltBtn setSymbol:_card.hidden ? @"bolt" : @"bolt.fill" pointSize:12.5];
    if (_cb.on_resources_visible) _cb.on_resources_visible(_cb.ctx, !_card.hidden);
    [self layoutPanels];
    if ([self.superview isKindOfClass:[GHScreenView class]])
        [(GHScreenView *)self.superview refreshDirectDisplaySnapshot];
}

- (void)setReadings:(NSArray<NSString *> *)values fps:(int)fps { [_card setReadings:values fps:fps]; }

- (void)toggleSound:(id)sender {
    (void)sender;
    _soundPanel.hidden = !_soundPanel.hidden;
    if (!_soundPanel.hidden) [self setOutputLevel:-1 muted:NO notice:nil];
    [self layoutPanels];
    if (_cb.on_volume_panel) _cb.on_volume_panel(_cb.ctx, !_soundPanel.hidden);
    if ([self.superview isKindOfClass:[GHScreenView class]])
        [(GHScreenView *)self.superview refreshDirectDisplaySnapshot];
}

- (void)setOutputLevel:(int)level muted:(BOOL)muted notice:(NSString *)notice {
    _muted = muted;
    _muteBtn.hidden = level < 0;
    _slider.hidden = level < 0;
    _soundNotice.hidden = level >= 0;
    _retryBtn.hidden = level >= 0 || !notice.length;
    _soundNotice.stringValue = notice.length ? notice : @"Connecting to VM sound…";
    if (level >= 0) {
        _slider.integerValue = level;
        _muteBtn.toolTip = muted ? @"Unmute VM sound" : @"Mute VM sound";
        _muteBtn.accessibilityLabel = _muteBtn.toolTip;
        [(GHPillIconButton *)_muteBtn setSymbol:muted ? @"speaker.slash.fill" : @"speaker.wave.2.fill" pointSize:12.5];
    }
    [self layoutPanels];
}

- (void)retryOutput:(id)sender { (void)sender; if (_cb.on_output_retry) _cb.on_output_retry(_cb.ctx); }
- (void)setGain:(id)sender {
    (void)sender;
    if (_cb.on_output_gain) _cb.on_output_gain(_cb.ctx, (int)_slider.integerValue, _muted);
}
- (void)toggleMute:(id)sender { _muted = !_muted; [self setGain:sender]; }
- (void)toggleMic:(id)sender { (void)sender; if (_cb.on_capture_device) _cb.on_capture_device(_cb.ctx, false); }
- (void)toggleCamera:(id)sender { (void)sender; if (_cb.on_capture_device) _cb.on_capture_device(_cb.ctx, true); }

- (void)setMediaCamera:(BOOL)camera enabled:(BOOL)enabled pending:(BOOL)pending notice:(NSString *)notice {
    GHPillIconButton *btn = camera ? _cameraBtn : _micBtn;
    if (camera) { _cameraEnabled = enabled; _cameraPending = pending; }
    else { _micEnabled = enabled; _micPending = pending; }
    NSString *name = camera ? @"camera" : @"microphone";
    NSString *title = [NSString stringWithFormat:enabled ? @"Stop sharing %@" : @"Share Mac %@", name];
    btn.accessibilityLabel = title;
    btn.accessibilityValue = enabled ? @"On" : @"Off";
    if (notice.length && !pending && ![btn.accessibilityHelp isEqualToString:notice] && self.window && !self.window.attachedSheet) {
        NSAlert *alert = [[NSAlert alloc] init];
        alert.messageText = camera ? @"Camera sharing" : @"Microphone sharing";
        alert.informativeText = notice;
        [alert beginSheetModalForWindow:self.window completionHandler:nil];
    }
    btn.accessibilityHelp = notice;
    btn.toolTip = notice.length ? [NSString stringWithFormat:@"%@ — %@", title, notice] : title;
    [btn setSymbol:camera ? (enabled ? @"video.fill" : @"video.slash") : (enabled ? @"mic.fill" : @"mic.slash")
         pointSize:12.5];
    btn.contentTintColor = enabled ? NSColor.systemGreenColor : NSColor.labelColor;
    btn.enabled = !pending && (_hasInput || enabled);
}

- (void)onPointer:(id)sender { (void)sender; if (_cb.on_toggle_pointer) _cb.on_toggle_pointer(_cb.ctx); }
- (void)toggleFullscreen { GHToggleFullscreen(self.window, [self.preferences stringForKey:@"fullscreenMonitor"]); }
- (void)onFullscreen:(id)sender { (void)sender; [self toggleFullscreen]; }
- (void)selectDisplay:(NSMenuItem *)item {
    [self.preferences setObject:item.representedObject forKey:@"fullscreenMonitor"];
}
- (void)onMinimize:(id)sender { (void)sender; if (_isFullscreen) [NSApp hide:nil]; else [self.window miniaturize:nil]; }
- (void)onClose:(id)sender { (void)sender; [self.window performClose:nil]; }
- (void)onToggleStats:(id)sender { (void)sender; if (_cb.on_toggle_stats) _cb.on_toggle_stats(_cb.ctx); }
- (void)onShutDown:(id)sender { (void)sender; if (_cb.on_shut_down) _cb.on_shut_down(_cb.ctx); }

- (void)onSendKeyItem:(NSMenuItem *)item {
    if (_cb.on_send_keys_index) _cb.on_send_keys_index(_cb.ctx, (int)item.tag);
}

- (void)sendClipboard:(id)sender {
    (void)sender;
    GHSendClipboard(self.window, _cb);
}

- (void)onMore:(id)sender {
    (void)sender;
    NSMenu *menu = [[NSMenu alloc] initWithTitle:@""];
    menu.autoenablesItems = NO;
    menu.delegate = self;

    NSMenuItem *sendRoot = [[NSMenuItem alloc] initWithTitle:@"Send Keys" action:nil keyEquivalent:@""];
    sendRoot.enabled = _hasInput && _sendKeyTitles.count > 0;
    if (_sendKeyTitles.count > 0) {
        NSMenu *sub = [[NSMenu alloc] initWithTitle:@"Send Keys"];
        sub.autoenablesItems = NO;
        for (NSUInteger i = 0; i < _sendKeyTitles.count; i++) {
            NSMenuItem *it = [[NSMenuItem alloc] initWithTitle:_sendKeyTitles[i] action:@selector(onSendKeyItem:) keyEquivalent:@""];
            it.target = self;
            it.tag = (NSInteger)i;
            it.enabled = _hasInput;
            [sub addItem:it];
        }
        sendRoot.submenu = sub;
    }
    [menu addItem:sendRoot];
    NSMenuItem *clip = [menu addItemWithTitle:@"Send Mac Clipboard to Guest"
                                       action:@selector(sendClipboard:) keyEquivalent:@"v"];
    clip.keyEquivalentModifierMask = NSEventModifierFlagControl | NSEventModifierFlagCommand;
    clip.target = self;
    clip.enabled = _hasInput && _cb.on_send_clipboard;

    NSMenuItem *displayRoot = [[NSMenuItem alloc] initWithTitle:@"Full Screen Display" action:nil keyEquivalent:@""];
    displayRoot.submenu = [[NSMenu alloc] initWithTitle:displayRoot.title];
    NSString *preferred = [self.preferences stringForKey:@"fullscreenMonitor"] ?: @"";
    NSMutableArray *names = [NSMutableArray arrayWithObject:@""];
    for (NSScreen *screen in NSScreen.screens) [names addObject:screen.localizedName];
    for (NSString *name in names) {
        NSMenuItem *item = [displayRoot.submenu addItemWithTitle:name.length ? name : @"Current Display"
                                                         action:@selector(selectDisplay:) keyEquivalent:@""];
        item.target = self;
        item.representedObject = name;
        item.state = [preferred isEqualToString:name] ? NSControlStateValueOn : NSControlStateValueOff;
    }
    [menu addItem:displayRoot];
    NSMenuItem *statsItem = [[NSMenuItem alloc] initWithTitle:@"Performance Overlay" action:@selector(onToggleStats:) keyEquivalent:@""];
    statsItem.target = self;
    statsItem.state = _statsOn ? NSControlStateValueOn : NSControlStateValueOff;
    [menu addItem:statsItem];

    [menu addItem:[NSMenuItem separatorItem]];

    NSMenuItem *shutItem = [[NSMenuItem alloc] initWithTitle:@"Shut Down" action:@selector(onShutDown:) keyEquivalent:@""];
    shutItem.target = self;
    shutItem.enabled = _running;
    [menu addItem:shutItem];

    _menuOpen = YES;
    [menu popUpMenuPositioningItem:nil atLocation:NSMakePoint(0, NSHeight(_moreBtn.bounds) + 6.0) inView:_moreBtn];
}

- (void)menuDidClose:(NSMenu *)menu {
    (void)menu;
    _menuOpen = NO;
    NSPoint p = [self.superview convertPoint:self.window.mouseLocationOutsideOfEventStream fromView:nil];
    [self updatePointer:p inside:NSPointInRect(p, self.superview.bounds) pointerLocked:_pointerTaken];
}

- (void)mouseDown:(NSEvent *)event {
    if (event.clickCount == 2) {
        [self.window zoom:nil];
    } else {
        [self.window performWindowDragWithEvent:event];
    }
}
- (void)mouseUp:(NSEvent *)event { (void)event; }
- (void)rightMouseDown:(NSEvent *)event { (void)event; }
- (void)rightMouseUp:(NSEvent *)event { (void)event; }
@end

void gh_screen_ui_set_media_state(GHScreenUI *ui, bool camera, bool enabled, bool pending, const char *notice) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    NSString *msg = notice ? [NSString stringWithUTF8String:notice] : nil;
    dispatch_async(dispatch_get_main_queue(), ^{ [v.pillView setMediaCamera:camera enabled:enabled pending:pending notice:msg]; });
}

void gh_screen_ui_set_volume(GHScreenUI *ui, int level, bool muted, const char *notice) {
    if (!ui) return;
    GHScreenView *v = ui->view;
    NSString *msg = notice ? [NSString stringWithUTF8String:notice] : nil;
    dispatch_async(dispatch_get_main_queue(), ^{ [v.pillView setOutputLevel:level muted:muted notice:msg]; });
}
