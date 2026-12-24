/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
// Include inside the local AppKit replay immediately before its final PASS.
assert([b.title isEqual:@"Windows — Notepad"]);
for (int side = 32; side <= 64; side *= 2) {
    NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
        pixelsWide:side pixelsHigh:side bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
        isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:0 bitsPerPixel:0];
    NSData *png = [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    assert(png.length && (windowIcon(png) != nil) == (side == 64));
}
assert(!windowIcon([@"Not an icon" dataUsingEncoding:NSUTF8StringEncoding]));
puts("Windows title and 64x64 Dock PNG OK");
// The fixture still claims key-window status and confirmed Windows focus.
// Events queued before Show Screen must no longer reach the input callbacks.
NSEvent *late = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
    modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber context:nil
    characters:@"h" charactersIgnoringModifiers:@"h" isARepeat:NO keyCode:4];
[input keyDown:late];
[input keyUp:late];
assert(keys == 5 && ups == 5 && !input.pendingKeys);
update(&ui,@{@"begin":@YES});
input.cell = @{@"id":@"2", @"focus":@YES, @"state":@"covered"};
[input keyDown:late];
[input keyUp:late];
assert(keys == 5 && ups == 5 && !input.pendingKeys);
update(&ui,@{@"desktop":@YES});
puts("Late keyboard events after Show Screen and on a covered window ignored");
update(&ui,@{@"begin":@YES,@"notice":@"Waiting for Windows"});
assert(waiting.visible && [statusLabel.stringValue isEqual:@"Waiting for Windows"]);
NSWindow *panel = waiting;
update(&ui,@{@"notice":@"Sign in to Windows and open GuesthouseOsmose.exe."});
assert(panel == waiting && [statusLabel.stringValue containsString:@"GuesthouseOsmose.exe"]);
update(&ui,@{@"notice":NSNull.null});
layout(@[editor]);
assert(!waiting && windows.count == 1);
update(&ui,@{@"notice":@"Paused",@"suspended":@YES});
assert(waiting.visible && suspended);
input.cell = editor;
[input keyDown:late];
[input keyUp:late];
assert(keys == 5 && ups == 5);
update(&ui,@{@"notice":NSNull.null,@"suspended":@NO});
assert(!waiting && !suspended && windows.count == 1);
[ui.presenter presentLayerSurface:NULL format:GH_FMT_BGRA8];
assert(ui.presenter.metalLayer.hidden);
update(&ui,@{@"desktop":@YES});
assert(ui.window.visible && !waiting && !GHAppsActive());
assert(!ui.presenter.appTargets && !ui.presenter.metalLayer.hidden && ui.presenter.pictureLayer.hidden);
puts("Waiting, sign-in hint, pause, recovery and second desktop return OK");
update(&ui,@{@"begin":@YES});
NSMutableDictionary *third = [editor mutableCopy];
third[@"id"] = @"8";
third[@"title"] = @"Third window";
third[@"state"] = @"covered";
third[@"focus"] = @NO;
layout(@[editor, explorer, third]);
NSMenu *dock = GHAppsDockMenu();
NSInteger pos = [dock indexOfItemWithRepresentedObject:@"8"];
// The replay can run behind another app. Even then every shown cell has a crop.
GHMetalPresenter *cellPresenter = ui.presenter;
void (^checkTargets)(NSUInteger) = ^(NSUInteger expected) {
    NSUInteger crops = 0, visible = 0;
    for (NSWindow *win in windows.allValues) {
        GHAppTarget *crop = viewOf(win).target;
        if (!crop) continue;
        crops++;
        BOOL seen = win.visible && !win.miniaturized && win.onActiveSpace && !NSApp.hidden &&
            (win.occlusionState & NSWindowOcclusionStateVisible);
        assert([cellPresenter.appTargets containsObject:crop] == seen);
        visible += seen;
    }
    assert(crops == expected && cellPresenter.appTargets.count == visible);
};
assert(pos >= 0 && !windows[@"8"]);
checkTargets(2);
int previous = focused;
[dock performActionForItemAtIndex:pos];
assert(focused == previous + 1 && !windows[@"8"]);
third[@"state"] = @"shown";
third[@"cell"] = @{@"x":@0,@"y":@800,@"w":@360,@"h":@250};
layout(@[editor, explorer, third]);
assert(windows[@"8"].visible && !covered.count);
checkTargets(3);
NSWindow *hiddenCell = windows[@"8"];
[hiddenCell orderOut:nil];
[viewOf(hiddenCell) windowDidChangeOcclusionState:
    [NSNotification notificationWithName:NSWindowDidChangeOcclusionStateNotification object:hiddenCell]];
checkTargets(3);
assert(![cellPresenter.appTargets containsObject:viewOf(hiddenCell).target]);
[hiddenCell orderFront:nil];
[viewOf(hiddenCell) windowDidChangeOcclusionState:
    [NSNotification notificationWithName:NSWindowDidChangeOcclusionStateNotification object:hiddenCell]];
checkTargets(3);
assert(GHAppsDockMenu().numberOfItems == 5);
layout(@[editor, explorer]);
assert([GHAppsDockMenu() indexOfItemWithRepresentedObject:@"8"] == -1);
update(&ui,@{@"desktop":@YES});
puts("Third program selectable in Dock before its first picture, then visible and removed OK");
{
    update(&ui, @{@"begin":@YES});
    layout(@[editor]);
    NSWindow *win = windows[@"2"];
    NSMutableDictionary *iconic = [editor mutableCopy];
    iconic[@"state"] = @"minimized";
    iconic[@"focus"] = @NO;
    iconic[@"cell"] = @{@"x":@0,@"y":@0,@"w":@0,@"h":@0};
    void (^waitForDock)(BOOL) = ^(BOOL minimized) {
        NSDate *limit = [NSDate dateWithTimeIntervalSinceNow:2];
        while (win.miniaturized != minimized && limit.timeIntervalSinceNow > 0)
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
        assert(win.miniaturized == minimized);
    };
    [win miniaturize:nil];
    waitForDock(YES);
    layout(@[editor]);
    assert(win.miniaturized && !ui.presenter.appTargets.count);
    layout(@[iconic]);
    [win deminiaturize:nil];
    waitForDock(NO);
    int before = minimized;
    layout(@[iconic]);
    [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.5]];
    assert(!win.miniaturized && minimized == before);
    layout(@[editor]);
    assert(!win.miniaturized && win.visible);
    layout(@[iconic]);
    waitForDock(YES);
    update(&ui, @{@"desktop":@YES});
    puts("A stale layout during minimize or restore leaves the Dock alone");
}
{
    update(&ui, @{@"begin":@YES});
    layout(@[editor]);
    NSWindow *win = windows[@"2"];
    GHCellView *view = viewOf(win);
    NSSize original = view.bounds.size;
    [win setContentSize:NSMakeSize(original.width + 80, original.height - 30)];
    [view viewDidEndLiveResize];
    assert(view.resizeTimer.valid);
    layout(@[editor]);
    assert(view.bounds.size.width > original.width);
    int sent = resized;
    [view.resizeTimer fire];
    assert(NSEqualSizes(view.bounds.size, original) && resized == sent);
    [win setContentSize:NSMakeSize(original.width + 60, original.height)];
    [view viewDidEndLiveResize];
    NSMutableDictionary *accepted = [editor mutableCopy];
    accepted[@"cell"] = @{@"x":@0,@"y":@0,@"w":@600,@"h":@390};
    update(&ui, @{@"scale":@150, @"screen":@{@"w":@1920, @"h":@1080}, @"cells":@[accepted]});
    assert(!view.resizeTimer.valid && NSEqualSizes(view.bounds.size, NSMakeSize(400, 260)));
    update(&ui, @{@"desktop":@YES});
    puts("A refused size snaps back without a layout, a changed crop settles immediately");
}
{
    NSString *oldFolder = machineFolder;
    machineFolder = NSUUID.UUID.UUIDString;
    NSString *firstMachine = machineFolder;
    NSMutableDictionary *doc = [editor mutableCopy];
    doc[@"app"] = @"C:\\Tools\\Editor.exe";
    doc[@"resizable"] = @YES;
    doc[@"cell"] = @{@"x":@0,@"y":@0,@"w":@700,@"h":@480};
    NSMutableDictionary *dialog = [doc mutableCopy];
    dialog[@"id"] = @"10";
    dialog[@"owner"] = @"2";
    dialog[@"focus"] = @YES;
    dialog[@"cell"] = @{@"x":@800,@"y":@0,@"w":@300,@"h":@240};
    doc[@"focus"] = @NO;
    update(&ui, @{@"begin":@YES});
    layout(@[doc]);
    NSWindow *win = windows[@"2"];
    NSRect area = win.screen.visibleFrame;
    [win setFrame:NSMakeRect(NSMinX(area) + 32, NSMinY(area) + 32, 500, 350) display:NO];
    NSRect saved = win.frame;
    layout(@[dialog, doc]);
    NSWindow *prompt = windows[@"10"];
    assert(prompt.parentWindow == win && NSContainsRect(area, prompt.frame));
    assert(fabs(NSMidX(prompt.frame) - NSMidX(win.frame)) <= 1);
    assert(fabs(NSMidY(prompt.frame) - NSMidY(win.frame)) <= 1);
    assert(wantedFocus == prompt && (!lastFocus || lastFocus.keyWindow || !NSApp.active));
    layout(@[doc]);
    assert(!positions().count);
    update(&ui, @{@"desktop":@YES});
    assert(NSEqualRects(savedFrame(programOf(doc)), saved));
    machineFolder = NSUUID.UUID.UUIDString;
    assert(NSIsEmptyRect(savedFrame(programOf(doc))));
    machineFolder = firstMachine;
    update(&ui, @{@"begin":@YES});
    int calls = resized;
    layout(@[doc]);
    assert(NSEqualRects(windows[@"2"].frame, saved) && resized == calls + 1);
    layout(@[doc]);
    assert(resized == calls + 1);
    update(&ui, @{@"desktop":@YES});
    [NSUserDefaults.standardUserDefaults removeObjectForKey:positionsKey()];
    machineFolder = oldFolder;
    puts("A dialog follows its owner, only the program's Mac frame returns on this machine");
}

// Cursor tracking inside Osmose cells, at 1/ratio scale, leaving nothing behind on exit or removal.
{
    update(&ui, @{@"begin":@YES});
    update(&ui, @{@"scale":@200, @"screen":@{@"w":@1920,@"h":@1080}, @"cells":@[editor]});
    GHCellView *cv = viewOf(windows[@"2"]);
    assert(cv.trackingAreas.count >= 1);
    assert(fabs([cv cursorScale] - 0.5) < 0.001);
    assert([cv cursorInsideAtPoint:NSMakePoint(40, 40)]);
    assert(![cv cursorInsideAtPoint:NSMakePoint(1, 40)]);
    assert(![cv cursorInsideAtPoint:NSMakePoint(cv.bounds.size.width - 1, 40)]);
    assert(![cv cursorInsideAtPoint:NSMakePoint(40, cv.bounds.size.height - 1)]);
    assert([cv cursorInsideAtPoint:NSMakePoint(40, 1)]);
    [cv updateHoveredAtPoint:NSMakePoint(40, 40)];
    assert(hoveredCell == cv);
    [cv updateHoveredAtPoint:NSMakePoint(1, 40)];
    assert(hoveredCell == nil);
    [cv updateHoveredAtPoint:NSMakePoint(40, 40)];
    assert(hoveredCell == cv);
    update(&ui, @{@"scale":@150, @"screen":@{@"w":@1920,@"h":@1080}, @"cells":@[editor]});
    assert(fabs([cv cursorScale] - (1.0 / 1.5)) < 0.001);
    update(&ui, @{@"desktop":@YES});
    assert(hoveredCell == nil);
    puts("Osmose cursor tracking, scale and cleanup OK");
}

// Trackpad scroll momentum phases and pinch-to-zoom accumulator.
{
    assert(scrollGesturePhases(NSEventPhaseMayBegin, NSEventPhaseNone) == 1);
    assert(scrollGesturePhases(NSEventPhaseBegan, NSEventPhaseNone) == 1);
    assert(scrollGesturePhases(NSEventPhaseChanged, NSEventPhaseNone) == 0);
    // Finger lift must keep remainder for momentum instead of emitting End.
    assert(scrollGesturePhases(NSEventPhaseEnded, NSEventPhaseNone) == 0);
    assert(scrollGesturePhases(NSEventPhaseNone, NSEventPhaseBegan) == 0);
    assert(scrollGesturePhases(NSEventPhaseNone, NSEventPhaseChanged) == 0);
    assert(scrollGesturePhases(NSEventPhaseNone, NSEventPhaseEnded) == 2);
    assert(scrollGesturePhases(NSEventPhaseNone, NSEventPhaseCancelled) == 2);
    assert(scrollGesturePhases(NSEventPhaseCancelled, NSEventPhaseNone) == 2);

    double rem = 0;
    assert(pinchSteps(&rem, NSEventPhaseBegan, 0.05) == 0);
    assert(pinchSteps(&rem, NSEventPhaseChanged, 0.05) == 1);
    assert(fabs(rem - 0.02) < 1e-6);
    // Reversing drops the positive remainder.
    assert(pinchSteps(&rem, NSEventPhaseChanged, -0.05) == 0);
    assert(pinchSteps(&rem, NSEventPhaseChanged, -0.04) == -1);
    assert(pinchSteps(&rem, NSEventPhaseChanged, 5.0) == 10);
    assert(pinchSteps(&rem, NSEventPhaseEnded, 0.01) == 0 && rem == 0);
    puts("Osmose scroll momentum and pinch accumulator OK");
}

// Clicks, shaky clicks, tab drags and double-clicks inside the Windows caption reach Windows directly.
{
    update(&ui, @{@"begin":@YES});
    NSMutableDictionary *tabbed = [editor mutableCopy];
    tabbed[@"caption"] = @{@"h":@48, @"buttons_w":@138};
    layout(@[tabbed]);
    NSWindow *w = windows[@"2"];
    GHCellView *v = viewOf(w);
    NSPoint origin = w.frame.origin;
    CGFloat topY = v.bounds.size.height - 10; // Flipped y = 10, inside caption.h.
    int before = clicked;
    NSEvent *down1 = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(60, topY)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1];
    NSEvent *jitter = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDragged location:NSMakePoint(62, topY)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:2 clickCount:1 pressure:1];
    NSEvent *drag = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDragged location:NSMakePoint(120, topY)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:3 clickCount:1 pressure:1];
    NSEvent *up1 = [NSEvent mouseEventWithType:NSEventTypeLeftMouseUp location:NSMakePoint(120, topY)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:4 clickCount:1 pressure:0];
    NSEvent *down2 = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(160, topY)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:5 clickCount:2 pressure:1];
    NSEvent *up2 = [NSEvent mouseEventWithType:NSEventTypeLeftMouseUp location:NSMakePoint(160, topY)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:6 clickCount:2 pressure:0];
    [v mouseDown:down1];
    assert(clicked == before + 1);
    [v mouseDragged:jitter];
    [v mouseDragged:drag];
    [v mouseUp:up1];
    [v mouseDown:down2];
    [v mouseUp:up2];
    assert(clicked == before + 2);
    assert(NSEqualPoints(w.frame.origin, origin));
    update(&ui, @{@"desktop":@YES});
    puts("Osmose caption clicks, tab drags and double-clicks pass through OK");
}

// Sheet/resign/app-deactivation release modifiers, schedule and cancel blur, and click-to-focus syncs modifiers.
{
    update(&ui, @{@"begin":@YES});
    layout(@[explorer, editor]);
    GHCellView *v1 = viewOf(windows[@"1"]);
    GHCellView *v2 = viewOf(windows[@"2"]);
    [v2 updateHoveredAtPoint:NSMakePoint(40, 40)];
    assert(hoveredCell == v2);
    NSUInteger gen0 = blurGen;
    NSNotification *note = [NSNotification notificationWithName:NSWindowWillBeginSheetNotification object:windows[@"2"]];
    [v2 windowWillBeginSheet:note];
    assert(hoveredCell == nil && blurGen == gen0 + 1 && !v2.pendingKeys);
    // Becoming key on another Osmose window cancels the pending blur.
    [v1 windowDidBecomeKey:[NSNotification notificationWithName:NSWindowDidBecomeKeyNotification object:windows[@"1"]]];
    assert(blurGen == gen0 + 2);
    // Deactivating the app clears hover and schedules blur; reactivating cancels it.
    [v1 updateHoveredAtPoint:NSMakePoint(40, 40)];
    GHAppsApplicationActiveChanged(NO, v1.cb);
    assert(hoveredCell == nil && blurGen == gen0 + 3);
    GHAppsApplicationActiveChanged(YES, v1.cb);
    assert(blurGen == gen0 + 4);
    assert([v1 resignFirstResponder]);
    // Shift+Click on an unfocused Osmose window activates and clicks cleanly.
    int beforeClick = clicked;
    NSEvent *shiftClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(40, 40)
        modifierFlags:NSEventModifierFlagShift timestamp:0 windowNumber:windows[@"1"].windowNumber
        context:nil eventNumber:1 clickCount:1 pressure:1];
    [v1 mouseDown:shiftClick];
    assert(clicked == beforeClick + 1);
    // While layingOut is YES, transient key/resign notifications neither request focus nor schedule blur.
    int focBeforeLayout = focused;
    NSUInteger blurBeforeLayout = blurGen;
    wantedFocus = windows[@"2"];
    lastFocus = windows[@"2"];
    layingOut = YES;
    [v1 windowDidBecomeKey:[NSNotification notificationWithName:NSWindowDidBecomeKeyNotification object:windows[@"1"]]];
    [v2 windowDidResignKey:[NSNotification notificationWithName:NSWindowDidResignKeyNotification object:windows[@"2"]]];
    layingOut = NO;
    assert(focused == focBeforeLayout && blurGen == blurBeforeLayout && wantedFocus == windows[@"2"] && lastFocus == nil);
    // Activating W1 updates wantedFocus so a following applyFocus cannot yank focus back to W2.
    [v1 activateForInput];
    assert(wantedFocus == windows[@"1"]);
    // Refused or redirected focus and suspended notices clear pending drops and update wantedFocus.
    v1.pendingDrop = @"[\"/tmp/drop.txt\"]";
    update(&ui, @{@"refused":@"focus", @"id":@"1", @"pid":@1});
    assert(v1.pendingDrop == nil);
    v1.pendingDrop = @"[\"/tmp/drop.txt\"]";
    update(&ui, @{@"redirected":@{@"from":@"1", @"to":@"2", @"pid":@1}});
    assert(v1.pendingDrop == nil && wantedFocus == windows[@"2"]);
    v2.pendingDrop = @"[\"/tmp/drop.txt\"]";
    [v2 updateHoveredAtPoint:NSMakePoint(40, 40)];
    update(&ui, @{@"notice":@"Paused", @"suspended":@YES});
    assert(v2.pendingDrop == nil && hoveredCell == nil);
    update(&ui, @{@"notice":NSNull.null, @"suspended":@NO});
    // Reviewer #1: File -> Close Tab on unfocused B must be disabled when offered and must not fire
    // Ctrl+W while Windows still has focus on A.
    layout(@[explorer, editor]); // explorer ("1", focus=NO), editor ("2", focus=YES)
    v1 = viewOf(windows[@"1"]);
    v2 = viewOf(windows[@"2"]);
    int kMenu0 = keys, uMenu0 = ups;
    NSMenu *chkBar = GHAppsBuildMainMenu();
    NSMenuItem *closeTabItem = [[chkBar itemAtIndex:1].submenu itemWithTag:101];
    assert(closeTabItem != nil);
    NSWindow *savedWin1 = windows[@"1"];
    [fixture orderFront:nil];
    windows[@"1"] = fixture;
    input.cell = explorer; // Unfocused window B in a key fixture.
    assert(focusedOsmoseViewInWindow(fixture) == nil);
    assert(![menuTarget validateMenuItem:closeTabItem]);
    [input sendMenuShortcut:'w'];
    assert(keys == kMenu0 && ups == uMenu0);
    // Once B has confirmed focus, both offering and sending succeed.
    NSMutableDictionary *focusedB = [explorer mutableCopy];
    focusedB[@"focus"] = @YES;
    input.cell = focusedB;
    setConfirmedFocus(input);
    assert(focusedOsmoseViewInWindow(fixture) == input);
    [input sendMenuShortcut:'w'];
    assert(keys == kMenu0 + 1 && ups == uMenu0 + 1);
    // Re-check #2: window with focus=true still cached becomes key -> drops confirmed focus
    // immediately so Ctrl+W does not go out before confirmation, and stays blocked after a
    // rate-limited refusal (no error sheet) until a fresh layout confirms focus.
    int kRef0 = keys, uRef0 = ups, focRef0 = focused;
    [input windowDidBecomeKey:[NSNotification notificationWithName:NSWindowDidBecomeKeyNotification object:fixture]];
    assert(focused == focRef0 + 1 && ![input hasConfirmedFocus]);
    assert(focusedOsmoseViewInWindow(fixture) == nil);
    [input sendMenuShortcut:'w'];
    assert(keys == kRef0 && ups == uRef0);
    NSEvent *cmdWUnconf = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"w" charactersIgnoringModifiers:@"w" isARepeat:NO keyCode:0x0D];
    assert([input performKeyEquivalent:cmdWUnconf] && keys == kRef0 && ups == uRef0 && input.pendingKeys.count == 1);
    // Simulate a refusal where ErrorGate withheld the error sheet (no "error" key).
    update(&ui, @{@"refused":@"focus", @"id":@"1", @"pid":@1});
    assert(![input hasConfirmedFocus] && !input.pendingKeys && !fixture.attachedSheet);
    [input sendMenuShortcut:'w'];
    assert(keys == kRef0 && ups == uRef0);
    // Even if a refusal arrives directly while confirmed (with no sheet), confirmed focus clears.
    setConfirmedFocus(input);
    assert([input hasConfirmedFocus]);
    update(&ui, @{@"refused":@"focus", @"id":@"1", @"pid":@1});
    assert(![input hasConfirmedFocus]);
    [input sendMenuShortcut:'w'];
    assert(keys == kRef0 && ups == uRef0);
    [input clearPendingKeys];
    windows[@"1"] = savedWin1;
    [fixture orderOut:nil];
    // Reviewer #2: Option-click unfocused B, release Option before focus confirms -> Alt releases at once.
    NSEvent *optClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(40, 40)
        modifierFlags:NSEventModifierFlagOption timestamp:0 windowNumber:windows[@"1"].windowNumber
        context:nil eventNumber:1 clickCount:1 pressure:1];
    [v1 mouseDown:optClick];
    assert(lastFlagCode == 0xFFFF && (guest.flags & NSEventModifierFlagOption));
    int flagsBeforeUp = flagEvents;
    NSEvent *optUp = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
        modifierFlags:0 timestamp:0 windowNumber:windows[@"1"].windowNumber context:nil
        characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:58];
    [v1 flagsChanged:optUp];
    assert(flagEvents == flagsBeforeUp + 1 &&
           lastFlagCode == 0xFFFF && !(guest.flags & NSEventModifierFlagOption));
    [v1 clearPendingKeys];
    // Re-check #3: Option-click a borderless popup, then release Option over its key parent ->
    // the parent releases the Alt sent by the popup.
    NSMutableDictionary *popupForAlt = [editor mutableCopy];
    popupForAlt[@"id"] = @"13";
    popupForAlt[@"popup"] = @YES;
    popupForAlt[@"parent"] = @"2";
    popupForAlt[@"focus"] = @NO;
    layout(@[editor, popupForAlt]);
    GHCellView *parentView = viewOf(windows[@"2"]);
    GHCellView *popupView = viewOf(windows[@"13"]);
    NSEvent *popOptClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(20, 20)
        modifierFlags:NSEventModifierFlagOption timestamp:0 windowNumber:windows[@"13"].windowNumber
        context:nil eventNumber:1 clickCount:1 pressure:1];
    [popupView mouseDown:popOptClick];
    assert(lastFlagCode == 0xFFFF && (guest.flags & NSEventModifierFlagOption));
    int flagsBeforePopUp = flagEvents;
    NSEvent *parentOptUp = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
        modifierFlags:0 timestamp:0 windowNumber:windows[@"2"].windowNumber context:nil
        characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:58];
    [parentView flagsChanged:parentOptUp];
    assert(flagEvents == flagsBeforePopUp + 1 &&
           lastFlagCode == 0xFFFF && !(guest.flags & NSEventModifierFlagOption));
    // Reviewer #3: A has focus, hand-over to B begins, Windows accepts B and A is chosen again before
    // a layout arrives -> A's cached focus was dropped immediately, so A requests focus and defers keys.
    layout(@[explorer, editor]);
    v1 = viewOf(windows[@"1"]);
    v2 = viewOf(windows[@"2"]);
    assert([v2.cell[@"focus"] boolValue] && ![v1.cell[@"focus"] boolValue]);
    [v1 requestFocus];
    assert(![v2.cell[@"focus"] boolValue]);
    int focBeforeBack = focused;
    [v2 requestFocus];
    assert(focused == focBeforeBack + 1 && v2.pendingKeys != nil);
    [v2 clearPendingKeys];
    // Typing in A before a layout confirms A must defer instead of leaking into B.
    input.cell = v2.cell;
    int kLeak0 = keys;
    NSEvent *aKey = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"a" charactersIgnoringModifiers:@"a" isARepeat:NO keyCode:0x00];
    [input keyDown:aKey];
    assert(keys == kLeak0 && input.pendingKeys.count == 1);
    [input clearPendingKeys];
    [v1 clearPendingKeys];
    update(&ui, @{@"desktop":@YES});
    puts("Osmose sheet/focus release, blur scheduling and click-to-focus modifiers OK");
}

// Cmd+W vs Cmd+Shift+W, US/German/Russian shortcut resolution, Option chars and dead keys.
{
    TISInputSourceRef (^findLayout)(NSString *) = ^TISInputSourceRef(NSString *sourceId) {
        NSDictionary *filter = @{(__bridge NSString *)kTISPropertyInputSourceID: sourceId};
        CFArrayRef list = TISCreateInputSourceList((__bridge CFDictionaryRef)filter, true);
        TISInputSourceRef found = (list && CFArrayGetCount(list) > 0) ? (TISInputSourceRef)CFRetain(CFArrayGetValueAtIndex(list, 0)) : NULL;
        if (list) CFRelease(list);
        return found;
    };
    TISInputSourceRef usSrc = findLayout(@"com.apple.keylayout.ABC") ?: findLayout(@"com.apple.keylayout.US");
    TISInputSourceRef deSrc = findLayout(@"com.apple.keylayout.German");
    TISInputSourceRef ruSrc = findLayout(@"com.apple.keylayout.Russian");
    const UCKeyboardLayout *us = layoutDataOf(usSrc);
    const UCKeyboardLayout *de = layoutDataOf(deSrc);
    const UCKeyboardLayout *ru = layoutDataOf(ruSrc);
    assert(us && de && ru);
    // Reverse lookup matches each Latin layout's Y/Z placement.
    assert(keyCodeForShortcutChar('z', us) == 0x06 && keyCodeForShortcutChar('y', us) == 0x10);
    assert(keyCodeForShortcutChar('z', de) == 0x10 && keyCodeForShortcutChar('y', de) == 0x06);
    // Verify real macOS uchr Option characters and dead-key composition on US and German layouts.
    assert(translateKeyCode(0x25, (optionKey >> 8) & 0xFF, de) == '@');
    assert(translateKeyCode(0x17, (optionKey >> 8) & 0xFF, de) == '[');
    assert(translateKeyCode(0x0E, (optionKey >> 8) & 0xFF, de) == 0x20AC); // €
    assert(translateKeyCode(0x05, (optionKey >> 8) & 0xFF, us) == 0x00A9); // ©
    {
        // US Option+E (dead acute) then E -> é; German dead acute (0x18) then E -> é.
        UInt32 dead = 0; UniChar out[4] = {0}; UniCharCount n = 0;
        assert(UCKeyTranslate(us, 0x0E, kUCKeyActionDown, (optionKey >> 8) & 0xFF, LMGetKbdType(), 0, &dead, 4, &n, out) == noErr && dead != 0);
        assert(UCKeyTranslate(us, 0x0E, kUCKeyActionDown, 0, LMGetKbdType(), 0, &dead, 4, &n, out) == noErr && n == 1 && out[0] == 0x00E9);
        dead = 0; n = 0;
        assert(UCKeyTranslate(de, 0x18, kUCKeyActionDown, 0, LMGetKbdType(), 0, &dead, 4, &n, out) == noErr && dead != 0);
        assert(UCKeyTranslate(de, 0x0E, kUCKeyActionDown, 0, LMGetKbdType(), 0, &dead, 4, &n, out) == noErr && n == 1 && out[0] == 0x00E9);
        // Russian physical keys produce Cyrillic without modifiers, yet resolve to Latin shortcuts.
        assert(translateKeyCode(0x08, 0, ru) == 0x0441); // Cyrillic с
    }
    // Non-Latin Russian Cmd events resolve through the ASCII-capable layout.
    NSEvent *ruC = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"с" charactersIgnoringModifiers:@"с" isARepeat:NO keyCode:0x08];
    NSEvent *ruW = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"ц" charactersIgnoringModifiers:@"ц" isARepeat:NO keyCode:0x0D];
    NSEvent *ruQ = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"й" charactersIgnoringModifiers:@"й" isARepeat:NO keyCode:0x0C];
    NSEvent *ruShiftW = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand | NSEventModifierFlagShift timestamp:0
        windowNumber:fixture.windowNumber context:nil
        characters:@"Ц" charactersIgnoringModifiers:@"Ц" isARepeat:NO keyCode:0x0D];
    NSEvent *deZ = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"z" charactersIgnoringModifiers:@"z" isARepeat:NO keyCode:0x10];
    assert(shortcutChar(ruC, us) == 'c' && shortcutChar(ruW, us) == 'w' && shortcutChar(ruQ, us) == 'q');
    assert(shortcutChar(deZ, de) == 'z');

    update(&ui, @{@"begin":@YES});
    input.cell = editor;
    setConfirmedFocus(input);
    int k0 = keys, u0 = ups, c0 = closed;
    // Cmd+W sends Ctrl+W (close tab) rather than closing the window.
    NSEvent *usW = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"w" charactersIgnoringModifiers:@"w" isARepeat:NO keyCode:0x0D];
    assert([input performKeyEquivalent:usW] && keys == k0 + 1 && ups == u0 + 1 && closed == c0);
    // Russian Cmd+C and Cmd+W also reach Windows; Russian Cmd+Q stays with macOS.
    assert([input performKeyEquivalent:ruC] && keys == k0 + 2 && ups == u0 + 2);
    assert([input performKeyEquivalent:ruW] && keys == k0 + 3 && ups == u0 + 3 && closed == c0);
    assert(![input performKeyEquivalent:ruQ]);
    // German Cmd+Z reaches Windows.
    assert([input performKeyEquivalent:deZ] && keys == k0 + 4 && ups == u0 + 4);
    // Cmd+Shift+W closes the window (even on Russian layout).
    assert([input performKeyEquivalent:ruShiftW]);
    // NSTextInputClient dead-key marked state and Unicode commit (carries target window id).
    [textActions removeAllObjects];
    [input setMarkedText:@"´" selectedRange:NSMakeRange(1, 0) replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(input.hasMarkedText && input.markedRange.length == 1 && !input.markedPill.hidden);
    input.textInserted = NO;
    [input insertText:@"é" replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(!input.hasMarkedText && input.markedPill.hidden && input.textInserted);
    assert(textActions.count == 1 && [textActions[0] isEqual:@"2\né"]);
    input.textInserted = NO;
    [input insertText:@"\n" replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(!input.textInserted && textActions.count == 1);
    // Reviewer #7: >128 UTF-16 units (65 emoji = 130 units, and "a"+65 emoji = 131 units) split at scalar boundaries.
    NSMutableString *emoji65 = [NSMutableString string];
    for (int i = 0; i < 65; i++) [emoji65 appendString:@"😀"];
    [textActions removeAllObjects];
    input.textInserted = NO;
    [input insertText:emoji65 replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(input.textInserted && textActions.count == 2);
    assert([textActions[0] hasPrefix:@"2\n"] && [textActions[1] hasPrefix:@"2\n"]);
    NSString *ch0 = [textActions[0] substringFromIndex:2], *ch1 = [textActions[1] substringFromIndex:2];
    assert(ch0.length == 128 && ch1.length == 2 && [[ch0 stringByAppendingString:ch1] isEqual:emoji65]);
    NSString *shifted65 = [@"a" stringByAppendingString:emoji65];
    [textActions removeAllObjects];
    input.textInserted = NO;
    [input insertText:shifted65 replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(input.textInserted && textActions.count == 2);
    NSString *s0 = [textActions[0] substringFromIndex:2], *s1 = [textActions[1] substringFromIndex:2];
    assert(s0.length == 127 && s1.length == 4 && [[s0 stringByAppendingString:s1] isEqual:shifted65]);
    // Reviewer #8: Cmd+W while text is being composed cancels composition before sending Ctrl+W.
    [input setMarkedText:@"´" selectedRange:NSMakeRange(1, 0) replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(input.hasMarkedText && !input.markedPill.hidden);
    int kComp0 = keys, uComp0 = ups;
    assert([input performKeyEquivalent:usW] && !input.hasMarkedText && input.markedPill.hidden &&
           keys == kComp0 + 1 && ups == uComp0 + 1);
    // Cmd+Shift+W also cancels composition before closing.
    [input setMarkedText:@"´" selectedRange:NSMakeRange(1, 0) replacementRange:NSMakeRange(NSNotFound, 0)];
    assert(input.hasMarkedText);
    assert([input performKeyEquivalent:ruShiftW] && !input.hasMarkedText);
    // Option press alone does not forward LeftAlt to Windows.
    NSEvent *optDown = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
        modifierFlags:NSEventModifierFlagOption timestamp:0 windowNumber:fixture.windowNumber context:nil
        characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:0x3A];
    [input flagsChanged:optDown];
    assert(!(guest.flags & NSEventModifierFlagOption));
    update(&ui, @{@"desktop":@YES});
    CFRelease(usSrc); CFRelease(deSrc); CFRelease(ruSrc);
    puts("Osmose layout shortcuts (US/German/Russian), Cmd+W, Option chars and dead keys OK");
}

#include "osmose_shortcuts.inc"
#include "osmose_keys.inc"
