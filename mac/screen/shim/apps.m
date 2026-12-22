/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"
#import "osmose_icon.h"

// One viewer per machine. This state and all AppKit objects belong to the main thread.
extern void gh_apps_action(const char *, const char *, int32_t, int32_t);
extern void gh_apps_point(void *, const char *, double, double, double, double);

@interface GHCellView : NSView <NSWindowDelegate>
@property(nonatomic) GHScreenCallbacks cb;
@property(nonatomic,copy) NSDictionary *cell;
@property(nonatomic,strong) CAMetalLayer *picture;
@property(nonatomic,strong) NSImage *icon;
@property(nonatomic) double ratio;
@property(nonatomic) BOOL syncing;
@property(nonatomic,strong) NSEvent *captionDown;
@property(nonatomic) BOOL draggingCaption;
@property(nonatomic,strong) NSMutableArray<NSEvent *> *pendingKeys;
@property(nonatomic) BOOL pendingKeysOverflow;
@property(nonatomic) NSUInteger pendingKeysGen;
- (void)clearPendingKeys;
- (void)activateForInput;
- (void)acceptFocus;
@end

static NSMutableDictionary<NSString *, NSWindow *> *windows;
// Windows may report a covered program before it ever has a picture.
static NSMutableDictionary<NSString *, NSString *> *covered;
static NSString *machineFolder;
static char *(*appPins)(const char *);
static NSImage *originalIcon;
static NSString *lastFocus;
static BOOL blocked;
static BOOL suspended;
static NSString *connectionNotice;
static NSWindow *waiting;
static NSTextField *statusLabel;

BOOL GHAppsActive(void) { return windows != nil; }
BOOL GHAppWindowFocused(void) {
    return !blocked && NSApp.active && NSApp.keyWindow && !NSApp.keyWindow.attachedSheet &&
           [windows.allValues containsObject:NSApp.keyWindow];
}

static void ask(NSString *action, NSString *key) {
    if (key.length) gh_apps_action(action.UTF8String, key.UTF8String, 0, 0);
}

// The guest chooses the program's picture. The viewer's own icon in its corner says whose it is.
static NSImage *dockIcon(NSImage *icon) {
    if (!icon) return originalIcon;
    static NSImage *own;
    if (!own) own = guesthouseBadge();
    return markedIcon(icon, own);
}

static GHCellView *viewOf(NSWindow *window) {
    return (GHCellView *)window.contentView;
}

@implementation GHCellView
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { (void)event; return YES; }

- (void)layout {
    [super layout];
    [self sizePicture];
}

// The layer fills the view, including during live resize. Metal never has
// to draw a larger picture than the crop Windows supplied for this view.
- (void)sizePicture {
    NSDictionary *crop = _cell[@"cell"];
    CGSize size = self.bounds.size;
    CGFloat backing = self.window.backingScaleFactor ?: 1;
    CGFloat w = MAX(1, MIN([crop[@"w"] doubleValue], round(size.width * backing)));
    CGFloat h = MAX(1, MIN([crop[@"h"] doubleValue], round(size.height * backing)));
    CGFloat scale = MIN(1, MIN(4096 / w, 4096 / h));
    scale = MIN(scale, sqrt((4096.0 * 2160) / (w * h)));
    _picture.frame = self.bounds;
    _picture.drawableSize = CGSizeMake(MAX(1, floor(w * scale)), MAX(1, floor(h * scale)));
}

- (void)viewDidChangeBackingProperties {
    [super viewDidChangeBackingProperties];
    self.needsLayout = YES;
}

- (void)clearPendingKeys {
    _pendingKeys = nil;
    _pendingKeysOverflow = NO;
    _pendingKeysGen++;
}

// AppKit can already have made this window key while another Windows app
// still owns the keyboard. A click or Dock selection must also cover that case.
- (void)requestFocus {
    if (!windows || !_cell || blocked || suspended || [_cell[@"popup"] boolValue] || _pendingKeys || _pendingKeysOverflow) return;
    if (![_cell[@"focus"] boolValue]) {
        _pendingKeys = [NSMutableArray array];
        _pendingKeysOverflow = NO;
        NSUInteger gen = ++_pendingKeysGen;
        __weak GHCellView *view = self;
        // The helper gives up after 800 ms. Never replay a failed handoff later.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            if (view && view.pendingKeysGen == gen) [view clearPendingKeys];
        });
    }
    ask(@"focus", _cell[@"id"]);
}
- (void)activateForInput {
    if (!windows || !_cell || blocked || suspended || [_cell[@"popup"] boolValue]) return;
    NSWindow *win = self.window;
    if (!NSApp.active) [NSApp activate];
    if (win.miniaturized) [win deminiaturize:nil];
    [win makeKeyAndOrderFront:nil];
    [win makeFirstResponder:self];
    if (![_cell[@"focus"] boolValue] || [_cell[@"state"] isEqual:@"covered"]) [self requestFocus];
}
- (void)windowDidBecomeKey:(NSNotification *)note {
    (void)note;
    if (!windows || !_cell || blocked || suspended) return;
    [self.window makeFirstResponder:self];
    if (!_syncing) [self requestFocus];
    NSApp.applicationIconImage = dockIcon(_icon);
    _cb.on_window_key_changed(_cb.ctx, NSApp.active && self.window.keyWindow && !self.window.attachedSheet);
    _cb.on_capture_keyboard(_cb.ctx);
}
- (void)windowDidResignKey:(NSNotification *)note {
    (void)note;
    [self clearPendingKeys];
    _cb.on_release_keyboard(_cb.ctx, true);
    _cb.on_window_key_changed(_cb.ctx, false);
}
- (BOOL)windowShouldClose:(NSWindow *)sender {
    (void)sender;
    ask(@"close", _cell[@"id"]);
    return NO; // An unsaved document can still ask a question.
}
- (void)windowWillMiniaturize:(NSNotification *)note {
    (void)note;
    if (!_syncing) ask(@"minimize", _cell[@"id"]);
}
- (void)windowDidDeminiaturize:(NSNotification *)note {
    (void)note;
    if (!_syncing) ask(@"restore", _cell[@"id"]);
}
- (void)windowDidResize:(NSNotification *)note {
    (void)note;
    if (!_syncing && !self.inLiveResize) [self sendSize];
}
- (void)viewDidEndLiveResize {
    [super viewDidEndLiveResize];
    [self sendSize];
}
- (void)sendSize {
    if (![_cell[@"resizable"] boolValue] || !_cell || _syncing) return;
    CGSize size = self.bounds.size;
    gh_apps_action("resize", [_cell[@"id"] UTF8String], round(size.width * _ratio), round(size.height * _ratio));
}

- (void)point:(NSEvent *)event {
    if (!windows || !_cell || blocked || suspended) return;
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    gh_apps_point(_cb.ctx, [_cell[@"id"] UTF8String], p.x, p.y, self.bounds.size.width, self.bounds.size.height);
}
- (void)mouseMoved:(NSEvent *)event { [self point:event]; }
- (void)mouseDragged:(NSEvent *)event {
    if (_captionDown) {
        NSEvent *down = _captionDown;
        _captionDown = nil;
        _draggingCaption = YES;
        [self.window performWindowDragWithEvent:down];
    } else if (!_draggingCaption) [self point:event];
}
- (void)rightMouseDragged:(NSEvent *)event { [self point:event]; }
- (void)otherMouseDragged:(NSEvent *)event { [self point:event]; }
- (void)button:(NSEvent *)event down:(BOOL)down {
    if (!windows || !_cell || blocked || suspended) return;
    if (down) [self activateForInput];
    if (down) _cb.on_capture_keyboard(_cb.ctx);
    [self point:event];
    _cb.on_mouse_button(_cb.ctx, (int)event.buttonNumber, down);
}
- (void)mouseDown:(NSEvent *)event {
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    id rawCaption = _cell[@"caption"];
    NSDictionary *caption = [rawCaption isKindOfClass:NSDictionary.class] ? rawCaption : nil;
    // WinUI places live tabs and buttons in the caption. Delay the click
    // until we know whether the pointer is moving the Mac window.
    _draggingCaption = NO;
    BOOL captionHit = caption && ![_cell[@"popup"] boolValue] && p.y * _ratio < [caption[@"h"] doubleValue] &&
        (self.bounds.size.width - p.x) * _ratio > [caption[@"buttons_w"] doubleValue];
    _captionDown = captionHit ? event : nil;
    if (!captionHit) [self button:event down:YES];
}
- (void)mouseUp:(NSEvent *)event {
    if (_captionDown) [self button:_captionDown down:YES];
    _captionDown = nil;
    if (!_draggingCaption) [self button:event down:NO];
}
- (void)rightMouseDown:(NSEvent *)event { [self button:event down:YES]; }
- (void)rightMouseUp:(NSEvent *)event { [self button:event down:NO]; }
- (void)otherMouseDown:(NSEvent *)event { [self button:event down:YES]; }
- (void)otherMouseUp:(NSEvent *)event { [self button:event down:NO]; }
- (void)scrollWheel:(NSEvent *)event {
    if (!windows || !_cell || blocked || suspended) return;
    [self point:event];
    uint32_t gesture = event.phase & (NSEventPhaseBegan | NSEventPhaseMayBegin) ? 1 :
        ((event.phase | event.momentumPhase) & (NSEventPhaseEnded | NSEventPhaseCancelled) ? 2 : 0);
    _cb.on_scroll(_cb.ctx, event.scrollingDeltaX, event.scrollingDeltaY, event.hasPreciseScrollingDeltas, gesture);
}
- (BOOL)canType {
    return windows && _cell && !blocked && !suspended && ![_cell[@"popup"] boolValue] &&
        self.window.keyWindow && self.window.firstResponder == self &&
        ![_cell[@"state"] isEqual:@"covered"] && ![_cell[@"state"] isEqual:@"minimized"];
}
- (BOOL)deferKey:(NSEvent *)event {
    if (![self canType]) return YES;
    if ([_cell[@"focus"] boolValue]) return NO;
    if (_pendingKeysOverflow) return YES;
    [self requestFocus];
    if (_pendingKeys.count < 64) [_pendingKeys addObject:event];
    else {
        _pendingKeys = nil;
        _pendingKeysOverflow = YES;
    }
    return YES;
}
- (void)acceptFocus {
    if (![_cell[@"focus"] boolValue]) return;
    NSArray<NSEvent *> *keys = _pendingKeys;
    [self clearPendingKeys];
    if (!keys || !self.window.keyWindow || self.window.firstResponder != self) return;
    for (NSEvent *event in keys) {
        if (event.type == NSEventTypeFlagsChanged) [self flagsChanged:event];
        else if (event.type == NSEventTypeKeyUp) [self keyUp:event];
        else if (![self performKeyEquivalent:event]) [self keyDown:event];
    }
}
- (void)keyDown:(NSEvent *)event {
    if (![self deferKey:event]) _cb.on_key(_cb.ctx, event.keyCode, true, event.isARepeat);
}
- (void)keyUp:(NSEvent *)event {
    if (![self canType]) return;
    if (![_cell[@"focus"] boolValue]) {
        if (_pendingKeys) [self deferKey:event];
        return;
    }
    _cb.on_key(_cb.ctx, event.keyCode, false, false);
}
- (void)flagsChanged:(NSEvent *)event {
    if (event.keyCode != 54 && event.keyCode != 55 && ![self deferKey:event])
        _cb.on_flags_changed(_cb.ctx, event.keyCode, event.modifierFlags);
}
- (BOOL)performKeyEquivalent:(NSEvent *)event {
    if (event.type == NSEventTypeKeyDown &&
        GHClipboardShortcut(event.modifierFlags, event.charactersIgnoringModifiers)) {
        // Never defer a clipboard command for replay after a focus handoff.
        if (!blocked && !event.isARepeat && [_cell[@"focus"] boolValue] && self.window.firstResponder == self)
            GHSendClipboard(self.window, _cb);
        return YES;
    }
    // Let macOS keep its window and application shortcuts. The common editing
    // shortcuts use Control in a Windows application.
    if ((event.modifierFlags & (NSEventModifierFlagCommand | NSEventModifierFlagControl |
                                NSEventModifierFlagOption)) == NSEventModifierFlagCommand) {
        NSString *key = event.charactersIgnoringModifiers.lowercaseString;
        if (key.length == 1 && [@"acvxzsyf" containsString:key]) {
            if ([self deferKey:event]) return YES;
            _cb.on_flags_changed(_cb.ctx, 59, event.modifierFlags | NSEventModifierFlagControl);
            _cb.on_key(_cb.ctx, event.keyCode, true, false);
            _cb.on_key(_cb.ctx, event.keyCode, false, false);
            _cb.on_flags_changed(_cb.ctx, 59, event.modifierFlags);
            return YES;
        }
    }
    return NO;
}
@end

@interface GHAppMenu : NSObject
@end
@implementation GHAppMenu
- (void)desktop:(id)sender { (void)sender; ask(@"command", @"desktop"); }
- (void)open:(NSMenuItem *)item { ask(@"command", item.representedObject); }
- (void)raise:(NSMenuItem *)item {
    if (blocked || suspended) return;
    NSString *key = item.representedObject;
    if (covered[key]) {
        if (!NSApp.active) [NSApp activate];
        ask(@"focus", key);
    } else {
        [viewOf(windows[key]) activateForInput];
    }
}
@end
static GHAppMenu *menuTarget;

// Do not leave a hidden viewer with no way to sign in or recover if the
// session helper is missing. No guest pixels are shown while connecting.
static void showStatus(NSString *text) {
    if (!text) {
        [waiting close];
        waiting = nil;
        statusLabel = nil;
        return;
    }
    if (!waiting) {
        if (!menuTarget) menuTarget = [[GHAppMenu alloc] init];
        waiting = [[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,420,135)
            styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        waiting.title = @"Osmose";
        waiting.releasedWhenClosed = NO;
        statusLabel = [NSTextField wrappingLabelWithString:@""];
        statusLabel.frame = NSMakeRect(20,50,380,70);
        NSButton *button = [NSButton buttonWithTitle:@"Show Screen" target:menuTarget action:@selector(desktop:)];
        button.frame = NSMakeRect(265,12,140,32);
        [waiting.contentView addSubview:statusLabel];
        [waiting.contentView addSubview:button];
        [waiting center];
        [waiting orderFront:nil];
    }
    statusLabel.stringValue = text;
}

static void refreshStatus(void) {
    if (connectionNotice) showStatus(connectionNotice);
    else if (blocked || windows.count > 0) showStatus(nil);
    else if (covered.count) showStatus(@"Choose a window in the Dock menu. For more room, use Show Screen to increase the Windows resolution.");
    else showStatus(@"No windows yet. Open a program in Guesthouse or use the Dock menu.");
}

// A title bar shortens its text itself. A menu grows to the width of the screen.
static NSString *menuTitle(NSString *title) {
    if (title.length <= 80) return title;
    NSRange whole = [title rangeOfComposedCharacterSequencesForRange:NSMakeRange(0, 79)];
    return [[title substringWithRange:whole] stringByAppendingString:@"…"];
}

static void append(NSMenu *menu, NSString *title, NSString *key, NSWindow *win) {
    NSMenuItem *item = [menu addItemWithTitle:menuTitle(title) action:win ? @selector(raise:) : @selector(open:) keyEquivalent:@""];
    item.target = menuTarget;
    item.representedObject = key;
    if (win) item.image = viewOf(win).icon;
}

NSMenu *GHAppsDockMenu(void) {
    if (!machineFolder) return nil;
    NSString *flag = [machineFolder stringByAppendingPathComponent:@"app-windows"];
    if (!windows && ![NSFileManager.defaultManager fileExistsAtPath:flag]) return nil;
    if (!menuTarget) menuTarget = [[GHAppMenu alloc] init];
    NSMenu *menu = [[NSMenu alloc] init];
    for (NSString *key in windows) {
        NSWindow *win = windows[key];
        if (!covered[key] && ![viewOf(win).cell[@"popup"] boolValue]) append(menu, win.title, key, win);
    }
    for (NSString *key in covered) {
        NSMenuItem *item = [menu addItemWithTitle:menuTitle(covered[key]) action:@selector(raise:) keyEquivalent:@""];
        item.target = menuTarget;
        item.representedObject = key;
        item.image = viewOf(windows[key]).icon;
    }
    if (menu.numberOfItems) [menu addItem:NSMenuItem.separatorItem];
    char *json = appPins ? appPins(machineFolder.UTF8String) : NULL;
    NSData *data = json ? [NSData dataWithBytes:json length:strlen(json)] : nil;
    free(json);
    NSDictionary *pins = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
    if ([pins isKindOfClass:NSDictionary.class]) {
        for (NSString *key in pins) if ([pins[key] isKindOfClass:NSString.class]) append(menu, pins[key], key, nil);
    }
    if (windows) append(menu, @"Show Screen", @"desktop", nil);
    return menu.numberOfItems ? menu : nil;
}

static NSWindow *createWindow(GHScreenUI *ui, NSDictionary *cell, NSSize size) {
    BOOL popup = [cell[@"popup"] boolValue];
    NSWindowStyleMask style = popup ? NSWindowStyleMaskBorderless :
        NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable;
    if (!popup && [cell[@"resizable"] boolValue]) style |= NSWindowStyleMaskResizable;
    NSWindow *win = [[NSWindow alloc] initWithContentRect:(NSRect){NSZeroPoint,size}
        styleMask:style backing:NSBackingStoreBuffered defer:NO];
    win.releasedWhenClosed = NO;
    win.tabbingMode = NSWindowTabbingModeDisallowed;
    win.acceptsMouseMovedEvents = YES;
    win.collectionBehavior = NSWindowCollectionBehaviorFullScreenNone;
    GHCellView *view = [[GHCellView alloc] initWithFrame:(NSRect){NSZeroPoint,size}];
    view.cb = ui->view.cb;
    view.wantsLayer = YES;
    view.picture = [CAMetalLayer layer];
    [GHMetalPresenter configureMetalLayer:view.picture device:ui->presenter.metalLayer.device format:GH_FMT_BGRA8];
    view.picture.contentsGravity = kCAGravityResize;
    [view.layer addSublayer:view.picture];
    // A menu, tooltip or other borderless piece has no title bar to say where it is from.
    // The Mac draws this line over the guest's picture, so the guest cannot paint it away.
    if (popup) {
        view.layer.borderWidth = 1;
        view.layer.borderColor = NSColor.systemBlueColor.CGColor;
    }
    win.contentView = view;
    win.initialFirstResponder = view;
    win.delegate = view;
    [win center];
    if (!popup) {
        CGFloat offset = (windows.count % 7) * 24;
        [win setFrameOrigin:NSMakePoint(win.frame.origin.x + offset, win.frame.origin.y - offset)];
    }
    return win;
}

static void removeWindow(NSString *key) {
    NSWindow *win = windows[key];
    [viewOf(win) clearPendingKeys];
    viewOf(win).cell = nil;
    [win.parentWindow removeChildWindow:win];
    // AppKit hides a child with its parent and shows the parent again with the
    // child. A dialog or menu that stays must not bring a closed window back.
    for (NSWindow *child in win.childWindows.copy) [win removeChildWindow:child];
    [win close];
    [windows removeObjectForKey:key];
}

static void layoutCells(GHScreenUI *ui, NSDictionary *layout) {
    blocked = [layout[@"blocked"] boolValue];
    [covered removeAllObjects];
    NSArray *cells = layout[@"cells"];
    CGFloat ratio = [layout[@"scale"] doubleValue] / 100;
    // The controller sends 100 to 500 percent. Never divide a size by anything else.
    if (!(ratio >= 1 && ratio <= 5)) ratio = 1;
    NSSet *present = [NSSet setWithArray:[cells valueForKey:@"id"]];
    for (NSString *key in windows.allKeys) if (![present containsObject:key]) removeWindow(key);
    NSMutableArray *targets = [NSMutableArray array];
    NSString *focus = nil;
    for (NSDictionary *cell in cells) {
        NSString *key = cell[@"id"];
        if (![key isKindOfClass:NSString.class] || !key.length) continue;
        NSDictionary *r = cell[@"cell"];
        BOOL popup = [cell[@"popup"] boolValue];
        BOOL hidden = [cell[@"state"] isEqual:@"covered"] || blocked;
        NSString *name = [cell[@"title"] length] ? cell[@"title"] : cell[@"exe"];
        NSString *title = name.length ? [@"Windows — " stringByAppendingString:name] : @"Windows";
        if (hidden && !blocked && !popup) covered[key] = title;
        BOOL minimized = [cell[@"state"] isEqual:@"minimized"];
        NSSize size = NSMakeSize([r[@"w"] doubleValue]/ratio, [r[@"h"] doubleValue]/ratio);
        NSWindow *win = windows[key];
        if (win && (![viewOf(win).cell[@"pid"] isEqual:cell[@"pid"]] ||
                    [viewOf(win).cell[@"popup"] boolValue] != popup)) {
            removeWindow(key);
            win = nil;
        }
        if (size.width < 1 || size.height < 1 || size.width > 8192 || size.height > 8192) {
            if (!minimized) hidden = YES;
            size = NSMakeSize(400, 300);
        }
        if (!win && hidden) continue;
        BOOL fresh = !win;
        if (!win) windows[key] = win = createWindow(ui, cell, size);
        GHCellView *view = viewOf(win);
        view.syncing = YES;
        NSDictionary *old = view.cell;
        view.cell = cell;
        if (win.keyWindow && [old[@"focus"] boolValue] && ![cell[@"focus"] boolValue]) {
            view.cb.on_release_keyboard(view.cb.ctx, true);
            if (!blocked && !suspended && !hidden && !minimized) view.cb.on_capture_keyboard(view.cb.ctx);
        }
        if (hidden || minimized) [view clearPendingKeys];
        // A WinUI modal prompt can take away WS_THICKFRAME temporarily.
        if (!popup && [cell[@"resizable"] boolValue] != !!(win.styleMask & NSWindowStyleMaskResizable)) {
            win.styleMask ^= NSWindowStyleMaskResizable;
            [win makeFirstResponder:view];
        }
        win.title = title;
        if (minimized && !win.miniaturized) [win miniaturize:nil];
        if (!minimized && win.miniaturized && [old[@"state"] isEqual:@"minimized"]) [win deminiaturize:nil];
        if (hidden) [win orderOut:nil];
        if (!hidden && !minimized) {
            if (!view.inLiveResize && (view.ratio != ratio || ![old[@"cell"][@"w"] isEqual:r[@"w"]] ||
                ![old[@"cell"][@"h"] isEqual:r[@"h"]])) {
                NSPoint top = NSMakePoint(NSMinX(win.frame), NSMaxY(win.frame));
                [win setContentSize:size];
                [win setFrameTopLeftPoint:top];
            }
            view.ratio = ratio;
            if (!win.visible && !win.miniaturized) [win orderFront:nil];
            if (fresh && !popup && !focus) focus = key;
            if (!popup && [cell[@"focus"] boolValue]) focus = key;
            if (!fresh && [cell[@"maximized"] unsignedIntValue] > [old[@"maximized"] unsignedIntValue]) {
                view.syncing = NO;
                [win performZoom:nil];
            }
            // The crop can shrink while AppKit keeps the same point size.
            if (fresh || ![old[@"cell"][@"w"] isEqual:r[@"w"]] || ![old[@"cell"][@"h"] isEqual:r[@"h"]])
                [view sizePicture];
            GHAppTarget *target = [[GHAppTarget alloc] init];
            target.layer = view.picture;
            target.screen = CGSizeMake([layout[@"screen"][@"w"] doubleValue], [layout[@"screen"][@"h"] doubleValue]);
            target.crop = CGRectMake([r[@"x"] doubleValue], [r[@"y"] doubleValue], [r[@"w"] doubleValue], [r[@"h"] doubleValue]);
            [targets addObject:target];
        }
        view.syncing = NO;
    }
    // Resolve ownership after every parent has been created, including nested menus.
    for (NSDictionary *cell in cells) {
        NSWindow *win = windows[cell[@"id"]];
        BOOL popup = [cell[@"popup"] boolValue];
        NSWindow *parent = windows[popup ? cell[@"parent"] : cell[@"owner"]];
        if (!win || !win.visible) continue;
        if (parent != win.parentWindow) {
            [win.parentWindow removeChildWindow:win];
            NSWindow *ancestor = parent;
            while (ancestor && ancestor != win) ancestor = ancestor.parentWindow;
            if (!ancestor && parent) [parent addChildWindow:win ordered:NSWindowAbove];
        }
        if (popup && parent) {
            NSRect frame = [parent convertRectToScreen:parent.contentView.bounds];
            [win setFrameTopLeftPoint:NSMakePoint(NSMinX(frame)+[cell[@"rel"][@"x"] doubleValue]/ratio,
                NSMaxY(frame)-[cell[@"rel"][@"y"] doubleValue]/ratio)];
        }
    }
    refreshStatus();
    ui->presenter.appTargets = blocked ? nil : targets;
    if (blocked) [ui->window makeKeyAndOrderFront:nil];
    else if (ui->window.visible) [ui->window orderOut:nil];
    if (focus && !suspended && ![focus isEqual:lastFocus] && NSApp.active) {
        NSWindow *win = windows[focus];
        viewOf(win).syncing = YES;
        [win makeKeyAndOrderFront:nil];
        viewOf(win).syncing = NO;
    }
    lastFocus = focus;
    if (focus && !blocked) [viewOf(windows[focus]) acceptFocus];
}

void gh_apps_update(GHScreenUI *ui, const char *json) {
    NSData *data = [NSData dataWithBytes:json length:strlen(json)];
    NSDictionary *msg = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (msg[@"folder"]) {
        machineFolder = msg[@"folder"];
        appPins = ui->view.cb.app_pins;
    }
    if (msg[@"begin"]) {
        originalIcon = NSApp.applicationIconImage;
        windows = [NSMutableDictionary dictionary];
        covered = [NSMutableDictionary dictionary];
        ui->presenter.appTargets = @[];
        connectionNotice = msg[@"notice"];
        refreshStatus();
        [ui->window orderOut:nil];
    } else if (msg[@"desktop"]) {
        if (windows) ui->view.cb.on_release_keyboard(ui->view.cb.ctx, true);
        for (NSString *key in windows.allKeys) removeWindow(key);
        showStatus(nil);
        if (windows) NSApp.applicationIconImage = originalIcon;
        windows = nil;
        covered = nil;
        blocked = NO;
        suspended = NO;
        connectionNotice = nil;
        lastFocus = nil;
        ui->presenter.appTargets = nil;
        [ui->window makeKeyAndOrderFront:nil];
        ui->view.cb.on_visible(ui->view.cb.ctx, true);
    } else if (msg[@"notice"] && windows) {
        connectionNotice = [msg[@"notice"] isKindOfClass:NSString.class] ? msg[@"notice"] : nil;
        suspended = [msg[@"suspended"] boolValue];
        if (suspended && !blocked) {
            for (NSWindow *win in windows.allValues) [viewOf(win) clearPendingKeys];
            ui->view.cb.on_release_keyboard(ui->view.cb.ctx, true);
        } else if (!suspended && !blocked && NSApp.keyWindow && [windows.allValues containsObject:NSApp.keyWindow]) {
            ui->view.cb.on_capture_keyboard(ui->view.cb.ctx);
        }
        refreshStatus();
    } else if (msg[@"cells"]) {
        // Without a session there is no table to own a window. A late layout
        // would otherwise leave one on the Mac that nothing can close.
        if (windows) layoutCells(ui,msg);
    }
    else if (msg[@"icon"]) {
        NSWindow *win = windows[msg[@"id"]];
        GHCellView *view = viewOf(win);
        if ([view.cell[@"pid"] isEqual:msg[@"pid"]]) {
            NSString *text = [msg[@"icon"] isKindOfClass:NSString.class] ? msg[@"icon"] : @"";
            NSData *png = [[NSData alloc] initWithBase64EncodedString:text options:0];
            NSImage *icon = windowIcon(png);
            if (icon) {
                view.icon = icon;
                win.miniwindowImage = dockIcon(icon);
                if (win.keyWindow) NSApp.applicationIconImage = dockIcon(icon);
            }
        }
    }
    if ([msg[@"error"] isKindOfClass:NSString.class]) {
        NSWindow *owner = windows ? (waiting ?: NSApp.keyWindow) : ui->window;
        if (!owner || owner.attachedSheet) return;
        NSAlert *alert = [[NSAlert alloc] init];
        alert.messageText = @"Osmose";
        alert.informativeText = msg[@"error"];
        [alert beginSheetModalForWindow:owner completionHandler:nil];
    }
}
