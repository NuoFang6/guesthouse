/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* The menu bar and the Dock menu. Part of apps.m. */

static NSImage *menuIcon(NSImage *icon) {
    if (!icon) return nil;
    NSImage *small = [icon copy];
    small.size = NSMakeSize(16, 16);
    return small;
}

static NSString *menuTitle(NSString *title);

@interface GHWindowMenuItem : NSMenuItem
@property (nonatomic, copy) NSNumber *pid;
@property (nonatomic) uint64_t windowSerial;
@end
@implementation GHWindowMenuItem
@end

static NSNumber *currentPidForKey(NSString *key) {
    if (covered[key]) return coveredPids[key];
    NSWindow *win = windows[key];
    return isMenuWindow(win) ? viewOf(win).cell[@"pid"] : nil;
}

static uint64_t currentSerialForKey(NSString *key) {
    if (covered[key]) return [coveredSerials[key] unsignedLongLongValue];
    NSWindow *win = windows[key];
    return isMenuWindow(win) ? viewOf(win).windowSerial : 0;
}

static BOOL matchesLiveWindowItem(NSMenuItem *item, NSString **outKey, BOOL *outCovered) {
    if (!windows || blocked || suspended) return NO;
    if (![item isKindOfClass:GHWindowMenuItem.class]) return NO;
    NSString *key = item.representedObject;
    if (![key isKindOfClass:NSString.class] || !key.length) return NO;
    BOOL isCovered = covered[key] != nil;
    if (!isCovered && !isMenuWindow(windows[key])) return NO;
    GHWindowMenuItem *wi = (GHWindowMenuItem *)item;
    NSNumber *wantPid = wi.pid;
    NSNumber *livePid = currentPidForKey(key);
    if (!wantPid || !livePid || ![wantPid isEqual:livePid]) return NO;
    uint64_t liveSerial = currentSerialForKey(key);
    if (wi.windowSerial == 0 || wi.windowSerial != liveSerial) return NO;
    if (outKey) *outKey = key;
    if (outCovered) *outCovered = isCovered;
    return YES;
}

@interface GHAppMenu : NSObject <NSMenuDelegate, NSMenuItemValidation>
@end
@implementation GHAppMenu
- (void)desktop:(id)sender {
    (void)sender;
    cancelPendingDropsWithReason(nil, @"The drop target changed");
    ask(@"command", @"desktop");
}
- (void)open:(NSMenuItem *)item {
    cancelPendingDropsWithReason(nil, @"The drop target changed");
    ask(@"command", item.representedObject);
}
- (void)raise:(NSMenuItem *)item {
    NSString *key = nil;
    BOOL isCovered = NO;
    if (!matchesLiveWindowItem(item, &key, &isCovered)) return;
    cancelPendingDropsWithReason(nil, @"The drop target changed");
    if (isCovered) {
        clearConfirmedFocus();
        if (!NSApp.active) [NSApp activate];
        ask(@"focus", key);
    } else {
        [viewOf(windows[key]) activateForInput];
    }
}
- (void)raiseWindow:(NSMenuItem *)item {
    if (GHAppsActive()) return;
    NSNumber *num = item.representedObject;
    if (![num isKindOfClass:NSNumber.class]) return;
    NSWindow *win = [NSApp windowWithWindowNumber:num.integerValue];
    if (win && (win.visible || win.miniaturized) && (win.styleMask & NSWindowStyleMaskTitled)) {
        if (win.miniaturized) [win deminiaturize:nil];
        [win makeKeyAndOrderFront:nil];
    }
}
- (void)sendShortcut:(NSMenuItem *)item {
    GHCellView *v = focusedOsmoseView();
    NSString *spec = item.representedObject;
    if (v && [spec isKindOfClass:NSString.class] && spec.length) {
        [v sendMenuShortcut:[spec characterAtIndex:0]];
    }
}
- (void)sendMacClipboard:(id)sender {
    (void)sender;
    GHCellView *v = focusedOsmoseView();
    if (v) {
        [v discardMarked];
        GHSendClipboard(v.window, v.cb);
        return;
    }
    if (!GHAppsActive() && cursorHost && cursorHost.window.keyWindow && !cursorHost.window.attachedSheet) {
        GHSendClipboard(cursorHost.window, cursorHost.cb);
    }
}
- (BOOL)validateMenuItem:(NSMenuItem *)item {
    if (item.action == @selector(sendShortcut:)) return focusedOsmoseView() != nil;
    if (item.action == @selector(sendMacClipboard:)) {
        return focusedOsmoseView() != nil ||
               (!GHAppsActive() && cursorHost && cursorHost.window.keyWindow && !cursorHost.window.attachedSheet);
    }
    if (item.action == @selector(desktop:)) return GHAppsActive();
    if (item.action == @selector(raise:)) {
        return matchesLiveWindowItem(item, NULL, NULL);
    }
    if (item.action == @selector(raiseWindow:)) {
        if (GHAppsActive()) return NO;
        NSNumber *num = item.representedObject;
        if (![num isKindOfClass:NSNumber.class]) return NO;
        NSWindow *win = [NSApp windowWithWindowNumber:num.integerValue];
        return win && (win.visible || win.miniaturized);
    }
    return YES;
}
- (void)menuNeedsUpdate:(NSMenu *)menu {
    BOOL osmose = GHAppsActive();
    if ([menu.title isEqualToString:@"File"]) {
        for (NSMenuItem *it in menu.itemArray) {
            if (it.tag == 101 || it.tag == 103) it.hidden = !osmose;
        }
        [menu itemWithTag:102].keyEquivalentModifierMask = osmose
            ? (NSEventModifierFlagCommand | NSEventModifierFlagShift)
            : NSEventModifierFlagCommand;
        return;
    }
    if (![menu.title isEqualToString:@"Window"]) return;
    [menu itemWithTag:201].hidden = !osmose;
    for (NSInteger i = menu.numberOfItems - 1; i >= 0; i--) {
        if ([menu itemAtIndex:i].tag == 202) [menu removeItemAtIndex:i];
    }
    if (osmose) {
        NSMutableArray<NSString *> *shown = [NSMutableArray array];
        for (NSString *key in windows) {
            if (!covered[key] && isMenuWindow(windows[key])) [shown addObject:key];
        }
        [shown sortUsingComparator:^NSComparisonResult(NSString *a, NSString *b) {
            NSComparisonResult r = [menuTitle(windows[a].title) localizedCaseInsensitiveCompare:menuTitle(windows[b].title)];
            return r != NSOrderedSame ? r : [a compare:b];
        }];
        NSArray<NSString *> *hidden = [covered.allKeys sortedArrayUsingComparator:^NSComparisonResult(NSString *a, NSString *b) {
            NSComparisonResult r = [menuTitle(covered[a]) localizedCaseInsensitiveCompare:menuTitle(covered[b])];
            return r != NSOrderedSame ? r : [a compare:b];
        }];
        if (shown.count || hidden.count) {
            NSMenuItem *sep = [NSMenuItem separatorItem];
            sep.tag = 202;
            [menu addItem:sep];
        }
        for (NSString *key in shown) {
            NSWindow *win = windows[key];
            GHWindowMenuItem *it = [[GHWindowMenuItem alloc] initWithTitle:menuTitle(win.title)
                                                                    action:@selector(raise:)
                                                             keyEquivalent:@""];
            it.target = self;
            it.representedObject = key;
            it.pid = viewOf(win).cell[@"pid"];
            it.windowSerial = viewOf(win).windowSerial;
            it.image = menuIcon(viewOf(win).icon);
            it.state = (win == NSApp.keyWindow) ? NSControlStateValueOn : NSControlStateValueOff;
            it.tag = 202;
            [menu addItem:it];
        }
        for (NSString *key in hidden) {
            GHWindowMenuItem *it = [[GHWindowMenuItem alloc] initWithTitle:menuTitle(covered[key])
                                                                    action:@selector(raise:)
                                                             keyEquivalent:@""];
            it.target = self;
            it.representedObject = key;
            it.pid = coveredPids[key];
            it.windowSerial = [coveredSerials[key] unsignedLongLongValue];
            it.image = menuIcon(viewOf(windows[key]).icon);
            it.tag = 202;
            [menu addItem:it];
        }
    } else {
        NSMutableArray<NSWindow *> *open = [NSMutableArray array];
        for (NSWindow *w in NSApp.windows) {
            if (w != waiting && (w.visible || w.miniaturized) && w.windowNumber > 0 &&
                (w.styleMask & NSWindowStyleMaskTitled)) [open addObject:w];
        }
        if (open.count) {
            NSMenuItem *sep = [NSMenuItem separatorItem];
            sep.tag = 202;
            [menu addItem:sep];
            for (NSWindow *w in open) {
                NSString *t = w.title.length ? w.title : @"Guesthouse Screen";
                NSMenuItem *it = [menu addItemWithTitle:menuTitle(t) action:@selector(raiseWindow:) keyEquivalent:@""];
                it.target = self;
                it.representedObject = @(w.windowNumber);
                it.state = (w == NSApp.keyWindow) ? NSControlStateValueOn : NSControlStateValueOff;
                it.tag = 202;
            }
        }
    }
}
@end
static GHAppMenu *menuTarget;

static NSMenuItem *addShortcutItem(NSMenu *menu, NSString *title, NSString *keyEq,
                                   NSEventModifierFlags mask, NSString *spec) {
    NSMenuItem *item = [menu addItemWithTitle:title action:@selector(sendShortcut:) keyEquivalent:keyEq];
    item.target = menuTarget;
    item.keyEquivalentModifierMask = mask;
    item.representedObject = spec;
    return item;
}

NSMenu *GHAppsBuildMainMenu(void) {
    if (!menuTarget) menuTarget = [[GHAppMenu alloc] init];
    NSMenu *mainMenu = [[NSMenu alloc] init];

    NSMenuItem *appItem = [[NSMenuItem alloc] init];
    NSMenu *appMenu = [[NSMenu alloc] initWithTitle:@"Guesthouse Screen"];
    NSMenuItem *hide = [appMenu addItemWithTitle:@"Hide Guesthouse Screen" action:@selector(hide:) keyEquivalent:@"h"];
    hide.target = NSApp;
    NSMenuItem *hideOthers = [appMenu addItemWithTitle:@"Hide Others" action:@selector(hideOtherApplications:) keyEquivalent:@"h"];
    hideOthers.target = NSApp;
    hideOthers.keyEquivalentModifierMask = NSEventModifierFlagCommand | NSEventModifierFlagOption;
    NSMenuItem *showAll = [appMenu addItemWithTitle:@"Show All" action:@selector(unhideAllApplications:) keyEquivalent:@""];
    showAll.target = NSApp;
    [appMenu addItem:[NSMenuItem separatorItem]];
    NSMenuItem *quit = [appMenu addItemWithTitle:@"Quit Guesthouse Screen" action:@selector(terminate:) keyEquivalent:@"q"];
    quit.target = NSApp;
    appItem.submenu = appMenu;
    [mainMenu addItem:appItem];

    NSMenuItem *fileItem = [[NSMenuItem alloc] init];
    NSMenu *fileMenu = [[NSMenu alloc] initWithTitle:@"File"];
    fileMenu.delegate = menuTarget;
    BOOL osmose = GHAppsActive();
    NSMenuItem *osmoseFile = addShortcutItem(fileMenu, @"New", @"n", NSEventModifierFlagCommand, @"n");
    osmoseFile.tag = 103; osmoseFile.hidden = !osmose;
    osmoseFile = addShortcutItem(fileMenu, @"New Tab", @"t", NSEventModifierFlagCommand, @"t");
    osmoseFile.tag = 103; osmoseFile.hidden = !osmose;
    osmoseFile = addShortcutItem(fileMenu, @"Open…", @"o", NSEventModifierFlagCommand, @"o");
    osmoseFile.tag = 103; osmoseFile.hidden = !osmose;
    NSMenuItem *sep = [NSMenuItem separatorItem];
    sep.tag = 103; sep.hidden = !osmose;
    [fileMenu addItem:sep];
    NSMenuItem *closeTab = addShortcutItem(fileMenu, @"Close Tab", @"w", NSEventModifierFlagCommand, @"w");
    closeTab.tag = 101;
    closeTab.hidden = !osmose;
    NSMenuItem *closeWin = [fileMenu addItemWithTitle:@"Close Window" action:@selector(performClose:) keyEquivalent:@"w"];
    closeWin.keyEquivalentModifierMask = osmose
        ? (NSEventModifierFlagCommand | NSEventModifierFlagShift)
        : NSEventModifierFlagCommand;
    closeWin.tag = 102;
    sep = [NSMenuItem separatorItem];
    sep.tag = 103; sep.hidden = !osmose;
    [fileMenu addItem:sep];
    osmoseFile = addShortcutItem(fileMenu, @"Save", @"s", NSEventModifierFlagCommand, @"s");
    osmoseFile.tag = 103; osmoseFile.hidden = !osmose;
    osmoseFile = addShortcutItem(fileMenu, @"Reload", @"r", NSEventModifierFlagCommand, @"r");
    osmoseFile.tag = 103; osmoseFile.hidden = !osmose;
    sep = [NSMenuItem separatorItem];
    sep.tag = 103; sep.hidden = !osmose;
    [fileMenu addItem:sep];
    osmoseFile = addShortcutItem(fileMenu, @"Print…", @"p", NSEventModifierFlagCommand, @"p");
    osmoseFile.tag = 103; osmoseFile.hidden = !osmose;
    fileItem.submenu = fileMenu;
    [mainMenu addItem:fileItem];

    NSMenuItem *editItem = [[NSMenuItem alloc] init];
    NSMenu *editMenu = [[NSMenu alloc] initWithTitle:@"Edit"];
    addShortcutItem(editMenu, @"Undo", @"z", NSEventModifierFlagCommand, @"z");
    addShortcutItem(editMenu, @"Redo", @"z", NSEventModifierFlagCommand | NSEventModifierFlagShift, @"y");
    [editMenu addItem:[NSMenuItem separatorItem]];
    addShortcutItem(editMenu, @"Cut", @"x", NSEventModifierFlagCommand, @"x");
    addShortcutItem(editMenu, @"Copy", @"c", NSEventModifierFlagCommand, @"c");
    addShortcutItem(editMenu, @"Paste", @"v", NSEventModifierFlagCommand, @"v");
    addShortcutItem(editMenu, @"Select All", @"a", NSEventModifierFlagCommand, @"a");
    [editMenu addItem:[NSMenuItem separatorItem]];
    addShortcutItem(editMenu, @"Find…", @"f", NSEventModifierFlagCommand, @"f");
    [editMenu addItem:[NSMenuItem separatorItem]];
    NSMenuItem *sendClip = [editMenu addItemWithTitle:@"Send Mac Clipboard" action:@selector(sendMacClipboard:) keyEquivalent:@"v"];
    sendClip.target = menuTarget;
    sendClip.keyEquivalentModifierMask = NSEventModifierFlagControl | NSEventModifierFlagCommand;
    editItem.submenu = editMenu;
    [mainMenu addItem:editItem];

    NSMenuItem *winItem = [[NSMenuItem alloc] init];
    NSMenu *winMenu = [[NSMenu alloc] initWithTitle:@"Window"];
    winMenu.delegate = menuTarget;
    [winMenu addItemWithTitle:@"Minimize" action:@selector(performMiniaturize:) keyEquivalent:@"m"];
    [winMenu addItemWithTitle:@"Zoom" action:@selector(performZoom:) keyEquivalent:@""];
    [winMenu addItem:[NSMenuItem separatorItem]];
    NSMenuItem *bringAll = [winMenu addItemWithTitle:@"Bring All to Front" action:@selector(arrangeInFront:) keyEquivalent:@""];
    bringAll.target = NSApp;
    NSMenuItem *showScreen = [winMenu addItemWithTitle:@"Show Screen" action:@selector(desktop:) keyEquivalent:@""];
    showScreen.target = menuTarget;
    showScreen.tag = 201;
    showScreen.hidden = !GHAppsActive();
    winItem.submenu = winMenu;
    [mainMenu addItem:winItem];

    return mainMenu;
}

// Do not leave a hidden viewer with no way to sign in or recover if the
// session helper is missing. No guest pixels are shown while connecting.
static void showStatus(NSString *text) {
    if (!text) {
        if (waiting && waiting.attachedSheet) {
            [waiting endSheet:waiting.attachedSheet];
            if (waiting == errorSheetOwner) {
                errorSheetOwner = nil;
                errorSheetOpen = NO;
            }
        }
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
    if (vmPaused && windows.count > 0) { showStatus(nil); return; }
    if (connectionNotice) showStatus(connectionNotice);
    else if (blocked || windows.count > 0) showStatus(nil);
    else if (covered.count) showStatus(@"Choose a window in the Dock menu. For more room, close or minimize another one.");
    else showStatus(@"No windows yet. Open a program in Guesthouse or use the Dock menu.");
}

// A title bar shortens its text itself. A menu grows to the width of the screen.
static NSString *menuTitle(NSString *title) {
    if (![title isKindOfClass:NSString.class] || !title.length) return @"Windows";
    if (title.length <= 80) return title;
    NSRange whole = [title rangeOfComposedCharacterSequencesForRange:NSMakeRange(0, 79)];
    return [[title substringWithRange:whole] stringByAppendingString:@"…"];
}

static void append(NSMenu *menu, NSString *title, NSString *key, NSWindow *win) {
    NSMenuItem *item;
    if (win) {
        GHWindowMenuItem *wi = [[GHWindowMenuItem alloc] initWithTitle:menuTitle(title)
                                                                action:@selector(raise:)
                                                         keyEquivalent:@""];
        wi.pid = viewOf(win).cell[@"pid"];
        wi.windowSerial = viewOf(win).windowSerial;
        wi.image = viewOf(win).icon;
        item = wi;
    } else {
        item = [[NSMenuItem alloc] initWithTitle:menuTitle(title)
                                          action:@selector(open:)
                                   keyEquivalent:@""];
    }
    item.target = menuTarget;
    item.representedObject = key;
    [menu addItem:item];
}

NSMenu *GHAppsDockMenu(void) {
    if (!machineFolder) return nil;
    NSString *flag = [machineFolder stringByAppendingPathComponent:@"app-windows"];
    if (!windows && ![NSFileManager.defaultManager fileExistsAtPath:flag]) return nil;
    if (!menuTarget) menuTarget = [[GHAppMenu alloc] init];
    NSMenu *menu = [[NSMenu alloc] init];
    for (NSString *key in windows) {
        NSWindow *win = windows[key];
        if (!covered[key] && isMenuWindow(win)) append(menu, win.title, key, win);
    }
    for (NSString *key in covered) {
        GHWindowMenuItem *item = [[GHWindowMenuItem alloc] initWithTitle:menuTitle(covered[key])
                                                                  action:@selector(raise:)
                                                           keyEquivalent:@""];
        item.target = menuTarget;
        item.representedObject = key;
        item.pid = coveredPids[key];
        item.windowSerial = [coveredSerials[key] unsignedLongLongValue];
        item.image = viewOf(windows[key]).icon;
        [menu addItem:item];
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
