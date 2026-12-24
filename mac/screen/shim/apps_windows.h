/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* Makes, places and removes the windows of a layout. Part of apps.m. */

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
    view.windowSerial = ++nextWindowSerial;
    view.cb = ui->view.cb;
    view.presenter = ui->presenter;
    view.wantsLayer = YES;
    view.picture = [CAMetalLayer layer];
    [GHMetalPresenter configureMetalLayer:view.picture device:ui->presenter.metalLayer.device format:GH_FMT_BGRA8];
    view.picture.contentsGravity = kCAGravityResizeAspect;
    [view.layer addSublayer:view.picture];
    // A menu, tooltip or other borderless piece has no title bar to say where it is from.
    // The Mac draws this line over the guest's picture, so the guest cannot paint it away.
    if (popup) {
        win.collectionBehavior |= NSWindowCollectionBehaviorTransient | NSWindowCollectionBehaviorIgnoresCycle;
        win.excludedFromWindowsMenu = YES;
        view.layer.borderWidth = 1;
        view.layer.borderColor = NSColor.systemBlueColor.CGColor;
    }
    win.contentView = view;
    win.initialFirstResponder = view;
    win.delegate = view;
    return win;
}

// Guest program names are values only. Keep the last 32 ordinary windows for this machine.
static NSString *programOf(NSDictionary *cell) {
    if (!machineFolder.length || [cell[@"popup"] boolValue] || [cell[@"owner"] length]) return nil;
    NSString *name = [cell[@"app"] length] ? cell[@"app"] : cell[@"exe"];
    return name.length && name.length <= 512 ? name.lowercaseString : nil;
}

static NSString *positionsKey(void) {
    return [@"osmoseWindows." stringByAppendingString:machineFolder];
}

static NSArray *positions(void) {
    NSArray *rows = [NSUserDefaults.standardUserDefaults arrayForKey:positionsKey()];
    return rows.count <= 32 ? rows : nil;
}

static void rememberWindow(NSWindow *win) {
    GHCellView *view = viewOf(win);
    NSString *program = programOf(view.cell);
    if (!program || !view.positioned) return;
    NSMutableArray *rows = [NSMutableArray arrayWithObject:@{@"app":program, @"frame":NSStringFromRect(win.frame)}];
    for (NSDictionary *row in positions()) {
        if ([row isKindOfClass:NSDictionary.class] && ![row[@"app"] isEqual:program]) [rows addObject:row];
        if (rows.count >= 32) break;
    }
    [NSUserDefaults.standardUserDefaults setObject:rows forKey:positionsKey()];
}

static NSRect savedFrame(NSString *program) {
    if (!program) return NSZeroRect;
    for (NSDictionary *row in positions()) {
        if (![row isKindOfClass:NSDictionary.class] || ![row[@"app"] isEqual:program]) continue;
        NSString *text = row[@"frame"];
        if (![text isKindOfClass:NSString.class] || text.length > 128) break;
        NSRect frame = NSRectFromString(text);
        if (isfinite(frame.origin.x) && isfinite(frame.origin.y) &&
            frame.size.width >= 1 && frame.size.width <= 8192 && frame.size.height >= 1 && frame.size.height <= 8192)
            return frame;
    }
    return NSZeroRect;
}

static void removeWindow(NSString *key) {
    NSWindow *win = windows[key];
    if (win && win.attachedSheet) {
        [win endSheet:win.attachedSheet];
        if (win == errorSheetOwner) {
            errorSheetOwner = nil;
            errorSheetOpen = NO;
        }
    }
    rememberWindow(win);
    if (lastFocus == win) lastFocus = nil;
    if (wantedFocus == win) wantedFocus = nil;
    if (confirmedFocusView == viewOf(win)) confirmedFocusView = nil;
    [viewOf(win) clearPendingKeys];
    [viewOf(win) releaseButtons];
    [viewOf(win).resizeTimer invalidate];
    viewOf(win).target = nil;
    viewOf(win).cell = nil;
    [win.parentWindow removeChildWindow:win];
    // AppKit hides a child with its parent and shows the parent again with the
    // child. A dialog or menu that stays must not bring a closed window back.
    for (NSWindow *child in win.childWindows.copy) [win removeChildWindow:child];
    [win close];
    [windows removeObjectForKey:key];
}

static NSRect insideScreen(NSRect frame, NSRect area) {
    frame.origin.x = MAX(NSMinX(area), MIN(frame.origin.x, NSMaxX(area) - frame.size.width));
    frame.origin.y = MIN(NSMaxY(area) - frame.size.height, MAX(frame.origin.y, NSMinY(area)));
    return frame;
}

static NSScreen *screenForFrame(NSRect frame) {
    CGFloat best = 0;
    NSScreen *found = nil;
    for (NSScreen *screen in NSScreen.screens) {
        NSRect overlap = NSIntersectionRect(frame, screen.visibleFrame);
        CGFloat pixels = overlap.size.width * overlap.size.height;
        if (pixels > best) {
            found = screen;
            best = pixels;
        }
    }
    return found;
}

static BOOL positionWindow(NSWindow *win, NSWindow *parent) {
    GHCellView *view = viewOf(win);
    NSRect saved = savedFrame(programOf(view.cell));
    NSScreen *previous = screenForFrame(saved);
    NSScreen *screen = previous ?: parent.screen ?: NSScreen.mainScreen;
    NSRect area = screen.visibleFrame;
    if (NSIsEmptyRect(area)) return NO;
    NSRect frame = win.frame;
    BOOL resize = NO;
    if (previous) {
        NSSize content = [win contentRectForFrameRect:saved].size;
        if ([view.cell[@"resizable"] boolValue] && content.width >= 8 && content.height >= 8) {
            content.width = MIN(content.width, MIN(5120, view.target.screen.width) / view.ratio);
            content.height = MIN(content.height, MIN(2880, view.target.screen.height) / view.ratio);
            frame.size = [win frameRectForContentRect:(NSRect){NSZeroPoint, content}].size;
            resize = YES;
        }
        frame.origin = NSMakePoint(NSMinX(saved), NSMaxY(saved) - frame.size.height);
    } else {
        NSRect around = parent ? parent.frame : area;
        frame.origin = NSMakePoint(round(NSMidX(around) - frame.size.width / 2),
                                   round(NSMidY(around) - frame.size.height / 2));
    }
    frame.size.width = MIN(frame.size.width, area.size.width);
    frame.size.height = MIN(frame.size.height, area.size.height);
    frame = insideScreen(frame, area);
    if (!parent) {
        for (int step = 0; step < 6; step++) {
            BOOL taken = NO;
            for (NSWindow *other in windows.allValues) {
                if (other != win && viewOf(other).positioned && other.visible &&
                    fabs(NSMinX(other.frame) - NSMinX(frame)) < 8 && fabs(NSMaxY(other.frame) - NSMaxY(frame)) < 8)
                    taken = YES;
            }
            if (!taken) break;
            frame = insideScreen(NSOffsetRect(frame, 24, -24), area);
        }
    }
    [win setFrame:frame display:NO];
    view.positioned = YES;
    if (!resize) [view fitGuestSize];
    [view sizePicture];
    return resize && (fabs(view.bounds.size.width - view.target.crop.size.width / view.ratio) >= 1 ||
                      fabs(view.bounds.size.height - view.target.crop.size.height / view.ratio) >= 1);
}

static void placePopup(NSWindow *win, NSWindow *parent) {
    GHCellView *view = viewOf(win);
    NSRect content = [parent convertRectToScreen:parent.contentView.bounds];
    NSRect area = (parent.screen ?: NSScreen.mainScreen).visibleFrame;
    NSSize size = view.target.crop.size;
    CGFloat ratio = MAX(view.ratio, MAX(size.width / area.size.width, size.height / area.size.height));
    NSRect frame = NSMakeRect(0, 0, ceil(size.width / ratio), ceil(size.height / ratio));
    NSDictionary *rel = view.cell[@"rel"];
    NSSize source = viewOf(parent).target.crop.size;
    frame.origin.x = NSMinX(content) + round([rel[@"x"] doubleValue] * content.size.width / source.width);
    frame.origin.y = NSMaxY(content) - round([rel[@"y"] doubleValue] * content.size.height / source.height) - frame.size.height;
    [win setFrame:insideScreen(frame, area) display:NO];
    [view sizePicture];
}

// A child can precede its owner in a layout. Break cycles before calling AppKit.
static BOOL placeWindow(NSWindow *win, NSMutableSet *placing, NSMutableSet *placed) {
    GHCellView *view = viewOf(win);
    if (!view.target || win.miniaturized || [placing containsObject:win]) return NO;
    if ([placed containsObject:win]) return win.visible;
    [placing addObject:win];
    NSDictionary *cell = view.cell;
    BOOL popup = [cell[@"popup"] boolValue];
    NSWindow *parent = windows[popup ? cell[@"parent"] : cell[@"owner"]];
    if ((!popup && [viewOf(parent).cell[@"popup"] boolValue]) || !placeWindow(parent, placing, placed) ||
        (popup && (!parent.onActiveSpace || NSIsEmptyRect(parent.screen.visibleFrame))))
        parent = nil;
    [placing removeObject:win];
    [placed addObject:win];
    if (parent != win.parentWindow) [win.parentWindow removeChildWindow:win];
    if (popup && !parent) {
        [view releaseButtons];
        [win orderOut:nil];
        return NO;
    }
    view.syncing = YES;
    BOOL resize = !popup && (!view.positioned || (parent && !win.parentWindow)) && positionWindow(win, parent);
    if (popup) placePopup(win, parent);
    if (parent && !win.parentWindow) [parent addChildWindow:win ordered:NSWindowAbove];
    if (!win.visible && (view.needsOrder || popup || [cell[@"owner"] length])) [win orderFront:nil];
    if (win.visible) view.needsOrder = NO;
    view.syncing = NO;
    if (resize) [view sendSize];
    return win.visible;
}

static void placeWindows(NSArray<NSWindow *> *ordered) {
    if (NSApp.hidden) return;
    NSMutableSet *placing = [NSMutableSet set], *placed = [NSMutableSet set];
    for (NSWindow *win in ordered) placeWindow(win, placing, placed);
}

static void layoutCells(GHScreenUI *ui, NSDictionary *layout) {
    layingOut = YES;
    GHCellView *prevConfirmed = confirmedFocusView;
    blocked = [layout[@"blocked"] boolValue];
    NSDictionary *oldCoveredPids = [coveredPids copy];
    NSDictionary *oldCoveredSerials = [coveredSerials copy];
    [covered removeAllObjects];
    [coveredPids removeAllObjects];
    [coveredSerials removeAllObjects];
    NSArray *cells = layout[@"cells"];
    CGFloat ratio = [layout[@"scale"] doubleValue] / 100;
    // The controller sends 100 to 500 percent. Never divide a size by anything else.
    if (!(ratio >= 1 && ratio <= 5)) ratio = 1;
    NSSet *present = [NSSet setWithArray:[cells valueForKey:@"id"]];
    for (NSString *key in windows.allKeys) if (![present containsObject:key]) removeWindow(key);
    NSMutableArray *ordered = [NSMutableArray array];
    NSString *focus = nil;
    GHCellView *nextConfirmed = nil;
    for (NSDictionary *cell in cells) {
        NSString *key = cell[@"id"];
        if (![key isKindOfClass:NSString.class] || !key.length) continue;
        NSDictionary *r = cell[@"cell"];
        BOOL popup = [cell[@"popup"] boolValue];
        BOOL hidden = [cell[@"state"] isEqual:@"covered"] || blocked;
        NSString *title = windowTitle(cell, vmPaused);
        if (hidden && !blocked && !popup) {
            covered[key] = title;
            if (cell[@"pid"]) coveredPids[key] = cell[@"pid"];
            uint64_t serial = 0;
            if (windows[key] && [viewOf(windows[key]).cell[@"pid"] isEqual:cell[@"pid"]]) {
                serial = viewOf(windows[key]).windowSerial;
            } else if (oldCoveredSerials[key] && [oldCoveredPids[key] isEqual:cell[@"pid"]]) {
                serial = [oldCoveredSerials[key] unsignedLongLongValue];
            } else {
                serial = ++nextWindowSerial;
            }
            coveredSerials[key] = @(serial);
        }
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
        if (!view.target) view.needsOrder = YES;
        view.target = nil;
        NSDictionary *old = view.cell;
        view.cell = cell;
        if (hidden || minimized) {
            [view clearPendingKeys];
            [view releaseButtons];
            [view clearPendingDrop];
            [view discardMarked];
            [view clearHovered];
            [view setNote:nil];
        }
        // A WinUI modal prompt can take away WS_THICKFRAME temporarily.
        if (!popup && [cell[@"resizable"] boolValue] != !!(win.styleMask & NSWindowStyleMaskResizable)) {
            win.styleMask ^= NSWindowStyleMaskResizable;
            [win makeFirstResponder:view];
        }
        win.title = title;
        // A layout can still carry the old state while Windows acts on a Dock click.
        if (minimized != [old[@"state"] isEqual:@"minimized"]) {
            if (minimized && !win.miniaturized) [win miniaturize:nil];
            if (!minimized && win.miniaturized) {
                view.windowsRestored = YES;
                [win deminiaturize:nil];
            }
        }
        if (hidden || minimized) [win.parentWindow removeChildWindow:win];
        if (hidden) [win orderOut:nil];
        BOOL changed = view.ratio != ratio || ![old[@"cell"][@"w"] isEqual:r[@"w"]] ||
            ![old[@"cell"][@"h"] isEqual:r[@"h"]];
        if (hidden || minimized || changed) [view.resizeTimer invalidate];
        if (!hidden && !minimized) {
            view.ratio = ratio;
            if (!popup && view.positioned) [view fitGuestSize];
            if (!popup && !win.miniaturized && !blocked && !suspended && [cell[@"focus"] boolValue])
                nextConfirmed = view;
            if (!popup && !win.miniaturized && ((fresh && !focus) || [cell[@"focus"] boolValue])) focus = key;
            if (!popup && !fresh && !win.miniaturized &&
                [cell[@"maximized"] unsignedIntValue] > [old[@"maximized"] unsignedIntValue]) {
                view.syncing = NO;
                [win performZoom:nil];
            }
            // The crop can shrink while AppKit keeps the same point size.
            if (!popup && changed) [view sizePicture];
            GHAppTarget *target = [[GHAppTarget alloc] init];
            target.layer = view.picture;
            target.screen = CGSizeMake([layout[@"screen"][@"w"] doubleValue], [layout[@"screen"][@"h"] doubleValue]);
            target.crop = CGRectMake([r[@"x"] doubleValue], [r[@"y"] doubleValue], [r[@"w"] doubleValue], [r[@"h"] doubleValue]);
            view.target = target;
            [ordered addObject:win];
        }
        view.syncing = NO;
    }
    placeWindows(ordered);
    refreshStatus();
    if (blocked && !ui->presenter.pictureLayer.contents) [ui->presenter showMetalLayer];
    setConfirmedFocus(nextConfirmed);
    if (prevConfirmed && prevConfirmed != nextConfirmed && prevConfirmed.window.keyWindow) {
        releaseGuestKeyboard(prevConfirmed.cb);
        if (!blocked && !suspended && prevConfirmed.cell &&
            ![prevConfirmed.cell[@"state"] isEqual:@"covered"] &&
            ![prevConfirmed.cell[@"state"] isEqual:@"minimized"]) {
            captureGuestKeyboard(prevConfirmed.cb);
        }
    }
    layingOut = NO;
    publishTargets(ui->presenter, ui->view.cb);
    if (blocked) {
        // A click on a popup can have it without any window being key.
        releaseGuestKeyboard(ui->view.cb);
        [ui->window makeKeyAndOrderFront:nil];
    } else if (ui->window.visible) [ui->window orderOut:nil];
    wantedFocus = windows[focus];
    if (!wantedFocus) lastFocus = nil;
    applyFocus();
    if (!wantedFocus && !blocked && !suspended && GHAppWindowFocused()) {
        NSWindow *keyWin = NSApp.keyWindow;
        GHCellView *keyView = viewOf(keyWin);
        [keyWin makeFirstResponder:keyView];
        NSApp.applicationIconImage = dockIcon(keyView.icon);
        if (keyView.cb.on_window_key_changed) keyView.cb.on_window_key_changed(keyView.cb.ctx, true);
        captureGuestKeyboard(keyView.cb);
    }
    if (nextConfirmed && !blocked) [nextConfirmed acceptFocus];
}
