/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
// Included by osmose.inc.

// Full key and modifier matrix: plain keys, shortcuts, kept Mac keys, Shift/Control/Option/
// Control+Option/Command/CapsLock across confirmed, pending, refused, Command-held, and before/after wake.
{
    update(&ui, @{@"begin":@YES});
    NSWindow *savedW2 = windows[@"2"];
    layout(@[editor]);
    savedW2 = windows[@"2"];
    [fixture makeKeyAndOrderFront:nil];
    [fixture makeFirstResponder:input];
    windows[@"2"] = fixture;
    input.cell = editor;
    setConfirmedFocus(input);

    NSEvent *(^mkKey)(NSEventType, uint16_t, NSEventModifierFlags, NSString *, BOOL) =
        ^NSEvent *(NSEventType t, uint16_t code, NSEventModifierFlags f, NSString *ch, BOOL rep) {
            return [NSEvent keyEventWithType:t location:NSZeroPoint modifierFlags:f timestamp:0
                windowNumber:fixture.windowNumber context:nil characters:ch
                charactersIgnoringModifiers:ch isARepeat:rep keyCode:code];
        };

    // 1. Plain key down / repeat / up (no Command) across confirmed, pending->confirm, refused.
    {
        int k0 = keys, kp0 = keyPresses, u0 = ups;
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", NO)];
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", YES)];
        [NSApp sendEvent:mkKey(NSEventTypeKeyUp, 0x00, 0, @"a", NO)];
        assert(keys == k0 + 2 && keyPresses == kp0 + 1 && lastKeyRepeat && ups == u0 + 1 && downKeys.count == 0);
        // Pending -> confirm (no Command): down + up queued and replayed.
        clearConfirmedFocus();
        [input requestFocus];
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", NO)];
        [NSApp sendEvent:mkKey(NSEventTypeKeyUp, 0x00, 0, @"a", NO)];
        assert(keys == k0 + 2 && ups == u0 + 1 && input.pendingKeys.count == 2);
        setConfirmedFocus(input);
        [input acceptFocus];
        assert(keys == k0 + 3 && keyPresses == kp0 + 2 && ups == u0 + 2 && downKeys.count == 0);
        // Pending -> refused (no Command): discarded.
        clearConfirmedFocus();
        [input requestFocus];
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", NO)];
        [NSApp sendEvent:mkKey(NSEventTypeKeyUp, 0x00, 0, @"a", NO)];
        update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        assert(keys == k0 + 3 && ups == u0 + 2 && !input.pendingKeys && downKeys.count == 0);
    }

    // 2. Mapped shortcut (Cmd+C) and Option+Left across pending->confirm and refused; kept Cmd+, across pending/refused.
    {
        int k0 = keys, u0 = ups;
        clearConfirmedFocus();
        [input requestFocus];
        NSEvent *cmdC = mkKey(NSEventTypeKeyDown, 0x08, NSEventModifierFlagCommand, @"c", NO);
        NSEvent *cmdComma = mkKey(NSEventTypeKeyDown, 0x2B, NSEventModifierFlagCommand, @",", NO);
        NSEvent *optLeft = mkKey(NSEventTypeKeyDown, 0x7B,
            NSEventModifierFlagOption | NSEventModifierFlagNumericPad | NSEventModifierFlagFunction, @"", NO);
        NSEvent *leftUp = mkKey(NSEventTypeKeyUp, 0x7B,
            NSEventModifierFlagNumericPad | NSEventModifierFlagFunction, @"", NO);
        assert([input performKeyEquivalent:cmdC]);
        assert(![input performKeyEquivalent:cmdComma]);
        [input keyDown:cmdComma]; // consumed, not queued
        [input keyDown:optLeft];
        [input keyUp:leftUp];
        assert(keys == k0 && ups == u0 && input.pendingKeys.count == 3);
        setConfirmedFocus(input);
        [input acceptFocus];
        // Cmd+C sends Ctrl+C (1 down + 1 up); Option+Left sends Ctrl+Left (1 down + 1 up); leftUp is a no-op.
        assert(keys == k0 + 2 && ups == u0 + 2 && downKeys.count == 0);
        // Refused discards queued Option+Left and Cmd+C; kept Cmd+, never queues.
        clearConfirmedFocus();
        [input requestFocus];
        assert([input performKeyEquivalent:cmdC]);
        assert(![input performKeyEquivalent:cmdComma]);
        [input keyDown:optLeft];
        update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        assert(keys == k0 + 2 && ups == u0 + 2 && !input.pendingKeys && downKeys.count == 0);
    }

    // 3. Modifiers: Shift (L/R), Control (L/R), Option alone, Control+Option, Command (L/R), CapsLock
    // across confirmed (with & without Command held), pending->confirm (with & without click sync), and refused.
    {
        setConfirmedFocus(input);
        int f0 = flagEvents;
        // Command L (55) and R (54) never forward.
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 55, NSEventModifierFlagCommand, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 54, NSEventModifierFlagCommand, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 55, 0, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 54, 0, @"", NO)];
        assert(flagEvents == f0 && !guest.flags);
        // Option L (58) and R (61) alone never forward (confirmed, with Command, pending, refused).
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagOption | 0x0020, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, NSEventModifierFlagOption | NSEventModifierFlagCommand | 0x0040, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, 0, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, 0, @"", NO)];
        assert(flagEvents == f0 && !guest.flags);
        // Shift L (56) + Shift R (60): holding both, releasing one keeps the other; Command held does not break release.
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, NSEventModifierFlagShift | 0x0002, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 60, NSEventModifierFlagShift | 0x0002 | 0x0004, @"", NO)];
        assert(flagEvents == f0 + 2 && guest.flags == (NSEventModifierFlagShift | 6));
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, NSEventModifierFlagShift | NSEventModifierFlagCommand | 0x0004, @"", NO)];
        assert(flagEvents == f0 + 3 && guest.flags == (NSEventModifierFlagShift | 4));
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 60, NSEventModifierFlagCommand, @"", NO)];
        assert(flagEvents == f0 + 4 && !guest.flags);
        // Control + Option confirmed (with Command held on release): Alt forwarded only with Control, released cleanly.
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, NSEventModifierFlagControl | 0x0001, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagControl | NSEventModifierFlagOption | 0x0001 | 0x0020, @"", NO)];
        assert(guest.flags == (NSEventModifierFlagControl | NSEventModifierFlagOption | 0x0021));
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, NSEventModifierFlagOption | NSEventModifierFlagCommand | 0x0020, @"", NO)];
        assert(guest.flags == (NSEventModifierFlagOption | 0x0020));
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagCommand, @"", NO)];
        assert(!guest.flags);
        // Caps Lock (57): confirmed sends tap, pending queues & replays, refused discards.
        int fc0 = flagEvents;
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 57, NSEventModifierFlagCapsLock, @"", NO)];
        assert(flagEvents == fc0 + 1 && lastFlagCode == 57 && !guest.flags);
        clearConfirmedFocus();
        [input requestFocus];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 57, NSEventModifierFlagCapsLock, @"", NO)];
        assert(flagEvents == fc0 + 1 && input.pendingKeys.count == 1);
        setConfirmedFocus(input);
        [input acceptFocus];
        assert(flagEvents == fc0 + 2 && lastFlagCode == 57);
        clearConfirmedFocus();
        [input requestFocus];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 57, NSEventModifierFlagCapsLock, @"", NO)];
        update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        assert(flagEvents == fc0 + 2 && !input.pendingKeys);
        // Pending Shift + Control+Option -> confirm (idempotent with click sync) and refused (click-synced still releases!).
        clearConfirmedFocus();
        [input requestFocus];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, NSEventModifierFlagShift | 0x0002, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, NSEventModifierFlagShift | NSEventModifierFlagControl | 0x0002 | 0x0001, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagShift | NSEventModifierFlagControl | NSEventModifierFlagOption | 0x0002 | 0x0001 | 0x0020, @"", NO)];
        NSEvent *modClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(20, 20)
            modifierFlags:NSEventModifierFlagShift | NSEventModifierFlagControl | NSEventModifierFlagOption | 0x0002 | 0x0001 | 0x0020
            timestamp:0 windowNumber:fixture.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1];
        [input mouseDown:modClick];
        assert(guest.flags == modClick.modifierFlags);
        int fPre = flagEvents;
        setConfirmedFocus(input);
        [input acceptFocus];
        assert(flagEvents == fPre && guest.flags == modClick.modifierFlags);
        // Release all three cleanly.
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagShift | NSEventModifierFlagControl | 0x0002 | 0x0001, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, NSEventModifierFlagShift | 0x0002, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
        assert(!guest.flags);
        // Refused focus after a Shift+Option click still releases both modifiers when let go.
        clearConfirmedFocus();
        [input requestFocus];
        NSEvent *soClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(20, 20)
            modifierFlags:NSEventModifierFlagShift | NSEventModifierFlagOption | 0x0002 | 0x0020
            timestamp:0 windowNumber:fixture.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1];
        [input mouseDown:soClick];
        update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        assert(![input hasConfirmedFocus] && guest.flags == soClick.modifierFlags);
        int fRefRel = flagEvents;
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagShift | 0x0002, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
        assert(flagEvents == fRefRel + 2 && !guest.flags);
    }

    // 4. Before & after wake: modifiers do not wake; plain key repeat while paused does not double-wake;
    // held plain key repeat after wake stays blocked until released (even with Command held via [NSApp sendEvent:]),
    // then fresh press and modifiers work again.
    {
        setConfirmedFocus(input);
        [input keyDown:mkKey(NSEventTypeKeyDown, 123, 0, @"\uf702", NO)];
        update(&ui, @{@"notice":@"Windows is paused.", @"suspended":@YES, @"paused":@YES});
        int w0 = wakes, k0 = keys, f0 = flagEvents;
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, NSEventModifierFlagShift | 0x0002, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, NSEventModifierFlagControl | 0x0001, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, NSEventModifierFlagOption | 0x0020, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 57, NSEventModifierFlagCapsLock, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 55, NSEventModifierFlagCommand, @"", NO)];
        assert(wakes == w0 && flagEvents == f0 && !guest.flags);
        // Plain A wakes once; repeat A while paused does not wake again.
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", NO)];
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", YES)];
        assert(wakes == w0 + 1 && keys == k0);
        // Resume with unchanged layout -> focus requested automatically.
        int foc0 = focused;
        update(&ui, @{@"notice":NSNull.null, @"suspended":@NO, @"paused":@NO});
        assert(focused == foc0 + 1 && input.pendingKeys != nil);
        layout(@[editor]);
        assert([input hasConfirmedFocus] && !input.pendingKeys);
        // Left was already held before the pause and did not cause the wake.
        [input keyDown:mkKey(NSEventTypeKeyDown, 123, 0, @"\uf702", YES)];
        [input keyUp:mkKey(NSEventTypeKeyUp, 123, 0, @"\uf702", NO)];
        assert(keys == k0);
        // Held A repeat stays suppressed after wake until released (even with Command held).
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", YES)];
        assert(keys == k0);
        [NSApp sendEvent:mkKey(NSEventTypeKeyUp, 0x00, NSEventModifierFlagCommand, @"a", NO)];
        // Fresh A press + up and Shift down + up work after wake.
        [NSApp sendEvent:mkKey(NSEventTypeKeyDown, 0x00, 0, @"a", NO)];
        [NSApp sendEvent:mkKey(NSEventTypeKeyUp, 0x00, 0, @"a", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, NSEventModifierFlagShift | 0x0002, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
        assert(keys == k0 + 1 && flagEvents == f0 + 2 && downKeys.count == 0 && !guest.flags);
    }

    // A discarded down cannot start another focus request or become a press after confirmation.
    for (int reason = 0; reason < 3; reason++) {
        int k0 = keys, u0 = ups;
        [input requestFocus];
        NSEvent *press = mkKey(NSEventTypeKeyDown, 123, 0, @"\uf702", NO);
        NSEvent *repeat = mkKey(NSEventTypeKeyDown, 123, 0, @"\uf702", YES);
        NSEvent *up = mkKey(NSEventTypeKeyUp, 123, 0, @"\uf702", NO);
        [input keyDown:press];
        assert(input.pendingKeys.count == 1);
        if (reason == 0) update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        if (reason == 1) [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:1.1]];
        if (reason == 2) {
            for (int i = 0; i < 64; i++) [input keyDown:repeat];
            assert(input.pendingKeysOverflow);
        }
        assert(!input.pendingKeys && !fixture.attachedSheet);
        int requests = focused;
        [input keyDown:repeat];
        layout(@[editor]);
        [input keyDown:repeat];
        [input keyUp:up];
        assert(focused == requests && keys == k0 && ups == u0);
        [input keyDown:press];
        [input keyUp:up];
        assert(keys == k0 + 1 && !lastKeyRepeat && ups == u0 + 1);
    }

    NSEvent *(^mouse)(NSEventType, NSEventModifierFlags) = ^NSEvent *(NSEventType t, NSEventModifierFlags f) {
        if (t == NSEventTypeRightMouseDown || t == NSEventTypeRightMouseUp ||
            t == NSEventTypeOtherMouseDown || t == NSEventTypeOtherMouseUp) {
            // The NSEvent constructor always gives us button zero.
            CGMouseButton button = t == NSEventTypeRightMouseDown || t == NSEventTypeRightMouseUp
                ? kCGMouseButtonRight : kCGMouseButtonCenter;
            CGEventRef cg = CGEventCreateMouseEvent(NULL, (CGEventType)t, CGPointMake(20, 20), button);
            CGEventSetFlags(cg, (CGEventFlags)f);
            NSEvent *event = [NSEvent eventWithCGEvent:cg];
            CFRelease(cg);
            assert(event.buttonNumber == button);
            return event;
        }
        return [NSEvent mouseEventWithType:t location:NSMakePoint(20, 20) modifierFlags:f timestamp:0
            windowNumber:fixture.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1];
    };
    const NSEventModifierFlags ctrl = NSEventModifierFlagControl | 1, shift = NSEventModifierFlagShift | 2;
    const NSEventModifierFlags leftAlt = NSEventModifierFlagOption | 32, rightAlt = NSEventModifierFlagOption | 64;
    NSDictionary *pause = @{@"notice":@"Paused", @"suspended":@YES, @"paused":@YES};
    NSDictionary *resume = @{@"notice":NSNull.null, @"suspended":@NO, @"paused":@NO};
    recording = true;
    // Neither the click nor its Control may overtake the plain X.
    {
        [input requestFocus];
        [input keyDown:mkKey(NSEventTypeKeyDown, 7, 0, @"x", NO)];
        [input keyUp:mkKey(NSEventTypeKeyUp, 7, 0, @"x", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, ctrl, @"", NO)];
        [input mouseDown:mouse(NSEventTypeLeftMouseDown, ctrl)];
        [input mouseUp:mouse(NSEventTypeLeftMouseUp, ctrl)];
        assert(!guest.count);
        layout(@[editor]);
        assert(guest.count == 4 && guest.events[0].code == 7 && guest.events[0].down && !guest.events[0].flags);
        assert(guest.events[1].code == 7 && !guest.events[1].down && !guest.events[1].flags);
        assert(guest.events[2].code == -1 && guest.events[2].down && guest.events[2].flags == ctrl);
        assert(guest.events[3].code == -1 && !guest.events[3].down && guest.flags == ctrl);
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, 0, @"", NO)];
        guest.count = 0;
    }

    // Missing device bits must not move Shift to the other side during replay.
    {
        const NSEventModifierFlags rightShift = NSEventModifierFlagShift | 4;
        [input requestFocus];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 60, rightShift, @"", NO)];
        [input keyDown:mkKey(NSEventTypeKeyDown, 7, NSEventModifierFlagShift, @"X", NO)];
        [input keyUp:mkKey(NSEventTypeKeyUp, 7, NSEventModifierFlagShift, @"X", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 60, 0, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, shift, @"", NO)];
        layout(@[editor]);
        assert(guest.count == 2 && guest.events[0].flags == rightShift && guest.flags == shift);
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
        guest.count = 0;
    }

    // Refusal must release a focus click whose up was queued behind typing.
    {
        [input requestFocus];
        [input mouseDown:mouse(NSEventTypeLeftMouseDown, 0)];
        [input keyDown:mkKey(NSEventTypeKeyDown, 7, 0, @"x", NO)];
        [input mouseUp:mouse(NSEventTypeLeftMouseUp, 0)];
        assert(guest.buttons && guest.count == 1);
        update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        [input keyUp:mkKey(NSEventTypeKeyUp, 7, 0, @"x", NO)];
        layout(@[editor]);
        assert(!guest.buttons && guest.count == 2 && guest.events[1].code == -1 && !guest.events[1].down);
        guest.count = 0;
    }

    // Shift stays down across wake and the unchanged focus layout.
    {
        update(&ui, pause);
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, shift, @"", NO)];
        [input keyDown:mkKey(NSEventTypeKeyDown, 0, shift, @"A", NO)];
        [input keyUp:mkKey(NSEventTypeKeyUp, 0, shift, @"A", NO)];
        int requests = focused;
        update(&ui, resume);
        assert(focused == requests + 1 && input.pendingKeys);
        layout(@[editor]);
        assert([input hasConfirmedFocus] && !input.pendingKeys && guest.flags == shift);
        [input keyDown:mkKey(NSEventTypeKeyDown, 11, shift, @"B", NO)];
        [input keyUp:mkKey(NSEventTypeKeyUp, 11, shift, @"B", NO)];
        assert(guest.count == 2 && guest.events[0].code == 11 && guest.events[0].flags == shift);
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
        guest.count = 0;
    }

    // The unforwarded right Option outlives the left Alt sent with Control.
    {
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, ctrl, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, ctrl | leftAlt, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, leftAlt, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, leftAlt | rightAlt, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 58, rightAlt, @"", NO)];
        assert(!guest.flags);
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, ctrl | rightAlt, @"", NO)];
        [input keyDown:mkKey(NSEventTypeKeyDown, 7, ctrl | rightAlt, @"x", NO)];
        [input keyUp:mkKey(NSEventTypeKeyUp, 7, ctrl | rightAlt, @"x", NO)];
        assert(guest.count == 2 && guest.events[0].flags == (ctrl | rightAlt));
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, ctrl, @"", NO)];
        [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, 0, @"", NO)];
        guest.count = 0;
    }
    // The wake click can be the only event telling us which Shift is down.
    update(&ui, pause);
    [input mouseDown:mouse(NSEventTypeLeftMouseDown, shift)];
    update(&ui, resume);
    layout(@[editor]);
    assert(guest.flags == shift && !guest.buttons);
    [input mouseUp:mouse(NSEventTypeLeftMouseUp, shift)];
    [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];

    fixtureActive = @YES;
    GHScreenView *screen = [[GHScreenView alloc] initWithFrame:fixture.contentView.bounds];
    screen.cb = tv.cb;
    screen.windowObservers = [NSMutableArray array];
    NSWindow *desktop = [[GHReplayScreenWindow alloc] initWithContentRect:NSMakeRect(-10000, -10000, 250, 100)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    desktop.releasedWhenClosed = NO;
    desktop.alphaValue = 0;
    desktop.contentView = screen;
    GHScreenUI screenUI = {.window = desktop, .view = screen, .presenter = ui.presenter};
    bridgeUI = &screenUI;
    void (^drain)(void) = ^{
        __block BOOL done = NO;
        dispatch_async(dispatch_get_main_queue(), ^{ done = YES; });
        NSDate *limit = [NSDate dateWithTimeIntervalSinceNow:1];
        while (!done && limit.timeIntervalSinceNow > 0) {
            [NSRunLoop.currentRunLoop runMode:NSDefaultRunLoopMode beforeDate:limit];
        }
        assert(done);
    };
    void (^endPrompt)(void) = ^{
        update(bridgeUI, @{@"blocked":@YES, @"cells":@[editor]});
        captureKeyboard(NULL);
        drain();
        assert(desktop.visible && desktop.firstResponder == screen && bridgeCaptured && !GHAppsOwnKeyboard());
        update(bridgeUI, @{@"blocked":@NO, @"cells":@[editor]});
        assert(!desktop.visible && [input hasConfirmedFocus] && bridgeCaptured && GHAppsOwnKeyboard());
    };
    // Hiding the desktop queues a responder change. By the time it runs, Shift belongs to Notepad.
    endPrompt();
    [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, shift, @"", NO)];
    assert(guest.flags == shift);
    drain();
    assert(desktop.firstResponder != screen && bridgeCaptured && guest.flags == shift);
    [NSNotificationCenter.defaultCenter postNotificationName:NSWindowDidResignKeyNotification object:desktop];
    assert(bridgeCaptured && GHAppsOwnKeyboard() && guest.flags == shift);
    [input keyDown:mkKey(NSEventTypeKeyDown, 11, shift, @"B", NO)];
    [input keyUp:mkKey(NSEventTypeKeyUp, 11, shift, @"B", NO)];
    assert(guest.count == 2 && guest.events[0].code == 11 && guest.events[0].flags == shift);
    [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
    guest.count = 0;

    // A second prompt can arrive before AppKit has finished hiding the first.
    endPrompt();
    endPrompt();
    drain();
    assert(bridgeCaptured && GHAppsOwnKeyboard());

    // While the prompt shows, the desktop has the keyboard. Nothing of Osmose takes it away: not a
    // window that hears late that it is no longer key, nor Command+Tab.
    update(bridgeUI, @{@"blocked":@YES, @"cells":@[editor]});
    captureKeyboard(NULL);
    drain();
    GHAppsSetCursorHost(screen);
    bridgeKey = true;
    [input windowDidResignKey:[NSNotification notificationWithName:NSWindowDidResignKeyNotification object:fixture]];
    assert(bridgeCaptured && bridgeKey && !GHAppsOwnKeyboard());
    GHAppsApplicationActiveChanged(NO, tv.cb);
    assert(bridgeCaptured && desktop.firstResponder == screen);
    GHAppsApplicationActiveChanged(YES, tv.cb);
    update(bridgeUI, @{@"blocked":@NO, @"cells":@[editor]});
    drain();
    assert(bridgeCaptured && GHAppsOwnKeyboard());
    GHAppsSetCursorHost(nil);

    // A short pause releases the bridge before a suspended notice reaches the viewer.
    [input mouseDown:mouse(NSEventTypeLeftMouseDown, shift)];
    [input keyDown:mkKey(NSEventTypeKeyDown, 123, shift, @"\uf702", NO)];
    assert(guest.buttons && guest.held[123] && guest.flags == shift);
    bridgePaused = true;
    releaseKeyboard(NULL, false);
    drain();
    assert(!bridgeCaptured && !GHAppsOwnKeyboard() && !sentModifiers);
    assert(!downKeys.count && !pressedKeys.count && !downButtons.count);
    [input keyDown:mkKey(NSEventTypeKeyDown, 7, shift, @"X", NO)];
    assert(!pressedKeys.count && !downKeys.count && !sentModifiers);
    bridgePaused = false;
    [input keyDown:mkKey(NSEventTypeKeyDown, 7, shift, @"X", YES)];
    [input keyUp:mkKey(NSEventTypeKeyUp, 7, shift, @"X", NO)];
    [input keyDown:mkKey(NSEventTypeKeyDown, 123, shift, @"\uf702", YES)];
    [input keyUp:mkKey(NSEventTypeKeyUp, 123, shift, @"\uf702", NO)];
    [input mouseUp:mouse(NSEventTypeLeftMouseUp, shift)];
    [input keyDown:mkKey(NSEventTypeKeyDown, 11, shift, @"B", NO)];
    [input keyUp:mkKey(NSEventTypeKeyUp, 11, shift, @"B", NO)];
    assert(bridgeCaptured && GHAppsOwnKeyboard() && guest.count == 4);
    assert(guest.events[2].code == 11 && guest.events[2].flags == shift);
    [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
    guest.count = 0;

    // A pause during the handoff also invalidates the waiting press.
    [input requestFocus];
    [input keyDown:mkKey(NSEventTypeKeyDown, 123, 0, @"\uf702", NO)];
    assert(input.pendingKeys.count == 1);
    releaseKeyboard(NULL, false);
    layout(@[editor]);
    [input keyDown:mkKey(NSEventTypeKeyDown, 123, 0, @"\uf702", YES)];
    [input keyUp:mkKey(NSEventTypeKeyUp, 123, 0, @"\uf702", NO)];
    assert(!guest.count && !input.pendingKeys);
    guest.count = 0;

    NSMutableDictionary *popup = [editor mutableCopy];
    [popup addEntriesFromDictionary:@{@"id":@"13", @"popup":@YES, @"parent":@"2", @"focus":@NO}];
    layout(@[editor, popup]);
    GHCellView *menu = viewOf(windows[@"13"]);
    [input rightMouseDown:mouse(NSEventTypeRightMouseDown, 0)];
    [menu mouseDown:mouse(NSEventTypeLeftMouseDown, 0)];
    assert(guest.buttons == 3);
    layout(@[editor]);
    assert(guest.buttons == 2 && guest.count == 3 && !guest.events[2].down);
    [menu mouseUp:mouse(NSEventTypeLeftMouseUp, 0)];
    [input rightMouseUp:mouse(NSEventTypeRightMouseUp, 0)];
    assert(!guest.buttons && guest.count == 4);
    guest.count = 0;

    [input rightMouseDown:mouse(NSEventTypeRightMouseDown, ctrl)];
    [input otherMouseDown:mouse(NSEventTypeOtherMouseDown, ctrl)];
    assert(guest.buttons == 6);
    input.resizing = YES;
    [input windowWillStartLiveResize:[NSNotification notificationWithName:NSWindowWillStartLiveResizeNotification
                                                                  object:fixture]];
    [input rightMouseUp:mouse(NSEventTypeRightMouseUp, ctrl)];
    assert(guest.buttons == 4 && guest.flags == ctrl);
    [input otherMouseUp:mouse(NSEventTypeOtherMouseUp, 0)];
    input.resizing = NO;
    assert(!guest.buttons && !guest.flags && guest.count == 4);
    guest.count = 0;

    // The corresponding down can also be waiting behind a key.
    [input requestFocus];
    [input keyDown:mkKey(NSEventTypeKeyDown, 7, 0, @"x", NO)];
    [input keyUp:mkKey(NSEventTypeKeyUp, 7, 0, @"x", NO)];
    [input otherMouseDown:mouse(NSEventTypeOtherMouseDown, 0)];
    input.resizing = YES;
    [input otherMouseUp:mouse(NSEventTypeOtherMouseUp, 0)];
    input.resizing = NO;
    layout(@[editor]);
    assert(!guest.buttons && guest.count == 4 && guest.events[3].code == -3 && !guest.events[3].down);
    guest.count = 0;

    // A borderless menu can accept the first click without ever receiving flagsChanged.
    layout(@[editor, popup]);
    menu = viewOf(windows[@"13"]);
    fixtureActive = @NO;
    GHAppsApplicationActiveChanged(NO, tv.cb);
    int beforeClick = activationRequests;
    [menu mouseDown:mouse(NSEventTypeLeftMouseDown, leftAlt)];
    [menu mouseUp:mouse(NSEventTypeLeftMouseUp, leftAlt)];
    assert(activationRequests == beforeClick + 1);
    assert(guest.count == 2 && guest.events[0].flags == leftAlt);
    assert(!guest.buttons && !guest.flags);

    // Such a click takes the keyboard although no window of Osmose is key. A prompt has to get it back.
    fixtureNotKey = YES;
    [menu mouseDown:mouse(NSEventTypeLeftMouseDown, 0)];
    [menu mouseUp:mouse(NSEventTypeLeftMouseUp, 0)];
    assert(!keyOsmoseWindow() && GHAppsOwnKeyboard());
    update(bridgeUI, @{@"blocked":@YES, @"cells":@[editor, popup]});
    assert(!GHAppsOwnKeyboard());
    update(bridgeUI, @{@"blocked":@NO, @"cells":@[editor, popup]});
    fixtureNotKey = NO;
    drain();
    fixtureActive = @YES;
    GHAppsApplicationActiveChanged(YES, tv.cb);
    layout(@[editor]);
    guest.count = 0;

    // Keep an independent transcript of physical input. Only clicks before the first
    // keystroke survive a failed handoff. A fixed sequence makes each trial reproducible.
    uint32_t seed = 0x52bad17;
    for (unsigned trial = 0; trial < 256; trial++) @autoreleasepool {
        const uint16_t code[] = {7, 123};
        NSString *chars[] = {@"x", @"\uf702"};
        bool held[] = {false, false};
        NSEventModifierFlags mods = 0;
        Stroke expected[40];
        size_t count = 0, immediate = 0;
        [input requestFocus];
        for (int step = 0; step < 12; step++) {
            seed = seed * 1664525u + 1013904223u;
            unsigned action = seed >> 29;
            if (action < 4) {
                unsigned i = action & 1;
                bool down = action < 2 || !held[i], repeat = down && held[i];
                NSEventType type = down ? NSEventTypeKeyDown : NSEventTypeKeyUp;
                NSEvent *event = mkKey(type, code[i], mods, chars[i], repeat);
                if (down) [input keyDown:event];
                else [input keyUp:event];
                expected[count++] = (Stroke){code[i], down, repeat, mods};
                held[i] = down;
            } else if (action == 4) {
                mods ^= shift;
                [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, mods, @"", NO)];
            } else if (action == 5) {
                if (mods & rightAlt) {
                    mods &= ~rightAlt;
                    [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, mods, @"", NO)];
                }
                mods ^= ctrl;
                [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, mods, @"", NO)];
            } else if (action == 6 && (mods & ctrl)) {
                mods ^= rightAlt;
                [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, mods, @"", NO)];
            } else {
                [input mouseDown:mouse(NSEventTypeLeftMouseDown, mods)];
                [input mouseUp:mouse(NSEventTypeLeftMouseUp, mods)];
                if (immediate == count) immediate += 2;
                expected[count++] = (Stroke){-1, true, false, mods};
                expected[count++] = (Stroke){-1, false, false, mods};
            }
        }
        assert(guest.count == immediate);
        unsigned outcome = trial % 4;
        if (outcome == 1) update(&ui, @{@"refused":@"focus", @"id":@"2", @"pid":@2});
        if (outcome == 2) [input clearPendingKeys]; // Timeout callback, also tested on the real timer above.
        if (outcome == 3) {
            update(&ui, pause);
            [input keyDown:mkKey(NSEventTypeKeyDown, 0, mods, @"a", NO)];
            [input keyUp:mkKey(NSEventTypeKeyUp, 0, mods, @"a", NO)];
            update(&ui, resume);
        }
        if (outcome != 0) count = immediate;
        layout(@[editor]);
        assert([input hasConfirmedFocus] && !input.pendingKeys);
        for (int i = 0; i < 2; i++) {
            if (!held[i]) continue;
            [input keyDown:mkKey(NSEventTypeKeyDown, code[i], mods, chars[i], YES)];
            [input keyUp:mkKey(NSEventTypeKeyUp, code[i], mods, chars[i], NO)];
            if (outcome == 0) {
                expected[count++] = (Stroke){code[i], true, true, mods};
                expected[count++] = (Stroke){code[i], false, false, mods};
            }
        }
        // Interrupt each kind of handoff with the modifiers still held.
        unsigned interruption = trial / 4 % 4;
        if (interruption < 2) {
            [input keyDown:mkKey(NSEventTypeKeyDown, 123, mods, @"\uf702", NO)];
            expected[count++] = (Stroke){123, true, false, mods};
            if (interruption == 0) {
                endPrompt();
                expected[count++] = (Stroke){123, false, false, mods};
                drain();
            } else {
                // Resume and type before the main queue processes the off-thread release.
                bridgePaused = true;
                dispatch_semaphore_t released = dispatch_semaphore_create(0);
                dispatch_async(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
                    releaseKeyboard(NULL, false);
                    dispatch_semaphore_signal(released);
                });
                assert(!dispatch_semaphore_wait(released, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)));
                assert(!bridgeCaptured && !GHAppsOwnKeyboard());
                bridgePaused = false;
            }
            [input keyDown:mkKey(NSEventTypeKeyDown, 123, mods, @"\uf702", YES)];
            [input keyUp:mkKey(NSEventTypeKeyUp, 123, mods, @"\uf702", NO)];
        } else if (interruption == 2) {
            layout(@[editor, popup]);
            GHCellView *view = viewOf(windows[@"13"]);
            [view mouseDown:mouse(NSEventTypeLeftMouseDown, mods)];
            layout(@[editor]);
            assert(!guest.buttons);
            if (seed & 0x100) [view mouseUp:mouse(NSEventTypeLeftMouseUp, mods)];
            expected[count++] = (Stroke){-1, true, false, mods};
            expected[count++] = (Stroke){-1, false, false, mods};
        } else {
            [input rightMouseDown:mouse(NSEventTypeRightMouseDown, mods)];
            input.resizing = YES;
            [input rightMouseUp:mouse(NSEventTypeRightMouseUp, mods)];
            input.resizing = NO;
            expected[count++] = (Stroke){-2, true, false, mods};
            expected[count++] = (Stroke){-2, false, false, mods};
        }
        [input keyDown:mkKey(NSEventTypeKeyDown, 11, mods, @"b", NO)];
        if (interruption == 1) drain();
        [input keyUp:mkKey(NSEventTypeKeyUp, 11, mods, @"b", NO)];
        expected[count++] = (Stroke){11, true, false, mods};
        expected[count++] = (Stroke){11, false, false, mods};
        if (mods & rightAlt) [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 61, mods & ~rightAlt, @"", NO)];
        if (mods & ctrl) [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 59, mods & shift, @"", NO)];
        if (mods & shift) [input flagsChanged:mkKey(NSEventTypeFlagsChanged, 56, 0, @"", NO)];
        if (guest.count != count) {
            printf("FAIL input trial %u: expected %zu events, got %zu\n", trial, count, guest.count);
            return 1;
        }
        for (size_t i = 0; i < count; i++) {
            Stroke got = guest.events[i], want = expected[i];
            if (got.code != want.code || got.down != want.down || got.repeat != want.repeat || got.flags != want.flags) {
                printf("FAIL input trial %u event %zu: code/down/repeat/flags expected %d/%d/%d/%lx, got %d/%d/%d/%lx\n",
                       trial, i, want.code, want.down, want.repeat, (unsigned long)want.flags,
                       got.code, got.down, got.repeat, (unsigned long)got.flags);
                return 1;
            }
        }
        for (int i = 0; i < 128; i++) assert(!guest.held[i]);
        assert(!guest.buttons && !guest.flags);
        assert(!sentModifiers && !downKeys.count && !pressedKeys.count && !downButtons.count);
        assert(bridgeCaptured && GHAppsOwnKeyboard() && [input hasConfirmedFocus]);
        guest.count = 0;
    }
    puts("Osmose 256 keyboard, focus, pause, UAC, popup and resize sequences OK");
    releaseKeyboard(NULL, false);
    drain();
    desktop.contentView = nil;
    [desktop close];
    bridgeUI = NULL;
    fixtureActive = nil;
    recording = false;
    windows[@"2"] = savedW2;
    [fixture orderOut:nil];
    update(&ui, @{@"desktop":@YES});
    puts("Osmose full key and modifier matrix OK");
}
