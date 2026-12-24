/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
// Included by osmose.inc.

// Extended Mac shortcuts (N T W P R O, Cmd/Opt arrows & Backspace, Cmd+Shift+Z), macOS-kept keys and menu bar.
{
    update(&ui, @{@"begin":@YES});
    input.cell = editor;
    setConfirmedFocus(input);
    int k0 = keys, u0 = ups;
    // All 14 Cmd+<letter> shortcuts reach Windows (A C V X Z Y S F N T W P R O).
    const struct { uint16_t code; const char *ch; } cmdLetters[] = {
        {0x00,"a"},{0x08,"c"},{0x09,"v"},{0x07,"x"},{0x06,"z"},{0x10,"y"},{0x01,"s"},
        {0x03,"f"},{0x2D,"n"},{0x11,"t"},{0x0D,"w"},{0x23,"p"},{0x0F,"r"},{0x1F,"o"},
    };
    int expected = 0;
    for (size_t i = 0; i < sizeof(cmdLetters)/sizeof(cmdLetters[0]); i++) {
        NSString *s = [NSString stringWithUTF8String:cmdLetters[i].ch];
        NSEvent *ev = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
            context:nil characters:s charactersIgnoringModifiers:s isARepeat:NO keyCode:cmdLetters[i].code];
        assert([input performKeyEquivalent:ev]);
        expected++;
    }
    // Cmd+Shift+Z -> Ctrl+Y (Redo) and Cmd+Shift+S/T/N -> Ctrl+Shift+S/T/N.
    const struct { uint16_t code; const char *ch; } shiftLetters[] = {
        {0x06,"z"},{0x01,"s"},{0x11,"t"},{0x2D,"n"},
    };
    for (size_t i = 0; i < sizeof(shiftLetters)/sizeof(shiftLetters[0]); i++) {
        NSString *s = [NSString stringWithUTF8String:shiftLetters[i].ch];
        NSEvent *ev = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:NSEventModifierFlagCommand | NSEventModifierFlagShift timestamp:0
            windowNumber:fixture.windowNumber context:nil characters:s.uppercaseString
            charactersIgnoringModifiers:s isARepeat:NO keyCode:shiftLetters[i].code];
        assert([input performKeyEquivalent:ev]);
        expected++;
    }
    // Cmd+Arrows (and Cmd+Shift+Arrows) map to Home/End/Ctrl+Home/Ctrl+End (+Shift).
    for (uint16_t arrow = 0x7B; arrow <= 0x7E; arrow++) {
        for (int sh = 0; sh <= 1; sh++) {
            NSEventModifierFlags m = NSEventModifierFlagCommand | NSEventModifierFlagNumericPad |
                NSEventModifierFlagFunction | (sh ? NSEventModifierFlagShift : 0);
            NSEvent *ev = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
                modifierFlags:m timestamp:0 windowNumber:fixture.windowNumber context:nil
                characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:arrow];
            assert([input performKeyEquivalent:ev]);
            expected++;
        }
    }
    // Cmd+Backspace sends Shift+Home then Backspace (two key presses).
    NSEvent *cmdBs = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"\x7F" charactersIgnoringModifiers:@"\x7F" isARepeat:NO keyCode:0x33];
    assert([input performKeyEquivalent:cmdBs]);
    expected += 2;
    // Option+Arrows (+Shift) and Option+Backspace / Option+Delete map to Ctrl chords without forwarding Alt.
    for (uint16_t arrow = 0x7B; arrow <= 0x7E; arrow++) {
        for (int sh = 0; sh <= 1; sh++) {
            NSEventModifierFlags m = NSEventModifierFlagOption | NSEventModifierFlagNumericPad |
                NSEventModifierFlagFunction | (sh ? NSEventModifierFlagShift : 0);
            NSEvent *ev = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
                modifierFlags:m timestamp:0 windowNumber:fixture.windowNumber context:nil
                characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:arrow];
            [input keyDown:ev];
            assert(!(guest.flags & NSEventModifierFlagOption));
            expected++;
        }
    }
    NSEvent *optBs = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagOption timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"\x7F" charactersIgnoringModifiers:@"\x7F" isARepeat:NO keyCode:0x33];
    NSEvent *optDel = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagOption | NSEventModifierFlagFunction timestamp:0
        windowNumber:fixture.windowNumber context:nil characters:@"" charactersIgnoringModifiers:@""
        isARepeat:NO keyCode:0x75];
    [input keyDown:optBs];
    [input keyDown:optDel];
    assert(!(guest.flags & NSEventModifierFlagOption));
    expected += 2;
    assert(keys == k0 + expected && ups == u0 + expected);

    // Re-check #1 (round 2): drive A down, Command down, A up, Command up through [NSApp sendEvent:]
    // (where NSApplication swallows Command+KeyUp before [fixture sendEvent:] / keyUp:). Test with
    // focus confirmed, pending, and refused, plus focus loss while A is down.
    {
        [fixture makeKeyAndOrderFront:nil];
        [fixture makeFirstResponder:input];
        int kd0 = keys, ku0 = ups, winUp0 = fixtureSendKeyUps;
        NSEvent *aDown = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"a" charactersIgnoringModifiers:@"a" isARepeat:NO keyCode:0x00];
        NSEvent *cmdDown = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
            modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
            context:nil characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:55];
        NSEvent *aUpWithCmd = [NSEvent keyEventWithType:NSEventTypeKeyUp location:NSZeroPoint
            modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
            context:nil characters:@"a" charactersIgnoringModifiers:@"a" isARepeat:NO keyCode:0x00];
        NSEvent *cmdUp = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
            modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:55];
        // Confirmed focus: driven through [NSApp sendEvent:] so AppKit swallows Command+KeyUp
        // (fixtureSendKeyUps stays unchanged) while our local key-up monitor rescues A up.
        [NSApp sendEvent:aDown];
        assert(keys == kd0 + 1 && ups == ku0 && [downKeys containsObject:@(0x00)]);
        [NSApp sendEvent:cmdDown];
        [NSApp sendEvent:aUpWithCmd];
        [NSApp sendEvent:cmdUp];
        assert(fixtureSendKeyUps == winUp0);
        assert(keys == kd0 + 1 && ups == ku0 + 1 && ![downKeys containsObject:@(0x00)]);
        // Pending focus: A down queued, Command down, A up via [NSApp sendEvent:] queued BEFORE
        // Command check; confirming focus replays 1 down and 1 up, leaving nothing held.
        clearConfirmedFocus();
        [input requestFocus];
        [NSApp sendEvent:aDown];
        [NSApp sendEvent:cmdDown];
        [NSApp sendEvent:aUpWithCmd];
        [NSApp sendEvent:cmdUp];
        assert(fixtureSendKeyUps == winUp0);
        assert(keys == kd0 + 1 && ups == ku0 + 1 && input.pendingKeys.count == 2);
        setConfirmedFocus(input);
        [input acceptFocus];
        assert(keys == kd0 + 2 && ups == ku0 + 2 && downKeys.count == 0);
        // Pending focus + refused: queued A down and A up are both discarded, 0 sent.
        clearConfirmedFocus();
        [input requestFocus];
        [NSApp sendEvent:aDown];
        [NSApp sendEvent:aUpWithCmd];
        assert(input.pendingKeys.count == 2);
        [input clearPendingKeys];
        assert(keys == kd0 + 2 && ups == ku0 + 2 && downKeys.count == 0);
        // Focus loss while A is down drives A's key-up from downKeys.
        setConfirmedFocus(input);
        [NSApp sendEvent:aDown];
        assert(keys == kd0 + 3 && ups == ku0 + 2 && [downKeys containsObject:@(0x00)]);
        [input resignFirstResponder];
        assert(keys == kd0 + 3 && ups == ku0 + 3 && downKeys.count == 0);
        [fixture orderOut:nil];
        // Re-check #4 (round 2): hold Option+Left, let Option go and keep Left held ->
        // first bare Left repeat is sent as a press (repeat=false), subsequent repeat has repeat=true,
        // then Left up releases cleanly.
        setConfirmedFocus(input);
        int kp0 = keyPresses, kuOpt0 = ups;
        NSEvent *optLeftDown = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:NSEventModifierFlagOption | NSEventModifierFlagNumericPad | NSEventModifierFlagFunction
            timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:0x7B];
        NSEvent *optRel = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
            modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:58];
        NSEvent *leftRep1 = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:NSEventModifierFlagNumericPad | NSEventModifierFlagFunction
            timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:YES keyCode:0x7B];
        NSEvent *leftRep2 = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:NSEventModifierFlagNumericPad | NSEventModifierFlagFunction
            timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:YES keyCode:0x7B];
        NSEvent *leftUp = [NSEvent keyEventWithType:NSEventTypeKeyUp location:NSZeroPoint
            modifierFlags:NSEventModifierFlagNumericPad | NSEventModifierFlagFunction
            timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:0x7B];
        [input keyDown:optLeftDown]; // sends Ctrl+Left down+up (keyPresses+1, ups+1, 0x7B not in downKeys)
        assert(keyPresses == kp0 + 1 && ups == kuOpt0 + 1 && ![downKeys containsObject:@(0x7B)]);
        [input flagsChanged:optRel];
        [input keyDown:leftRep1]; // first bare repeat after Option up -> press (repeat=false)!
        assert(keyPresses == kp0 + 2 && !lastKeyRepeat && [downKeys containsObject:@(0x7B)]);
        [input keyDown:leftRep2]; // second repeat while already down -> repeat=true!
        assert(keyPresses == kp0 + 2 && lastKeyRepeat);
        [input keyUp:leftUp];
        assert(ups == kuOpt0 + 2 && ![downKeys containsObject:@(0x7B)]);
        // Re-check #5 (round 2): press Control while focus is pending, click with Control held,
        // then confirm focus -> Control stays down without toggling until released.
        clearConfirmedFocus();
        [input requestFocus];
        NSEvent *ctrlDown = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
            modifierFlags:NSEventModifierFlagControl | 0x0001 timestamp:0 windowNumber:fixture.windowNumber
            context:nil characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:59];
        NSEvent *ctrlClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(20, 20)
            modifierFlags:NSEventModifierFlagControl | 0x0001 timestamp:0 windowNumber:fixture.windowNumber
            context:nil eventNumber:1 clickCount:1 pressure:1];
        NSEvent *ctrlUp = [NSEvent keyEventWithType:NSEventTypeFlagsChanged location:NSZeroPoint
            modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber context:nil
            characters:@"" charactersIgnoringModifiers:@"" isARepeat:NO keyCode:59];
        [input flagsChanged:ctrlDown];
        assert(input.pendingKeys && !guest.flags);
        [input mouseDown:ctrlClick];
        assert(guest.flags == ctrlDown.modifierFlags && lastFlagCode == 0xFFFF);
        int flagsBeforeReplay = flagEvents;
        setConfirmedFocus(input);
        [input acceptFocus];
        assert(flagEvents == flagsBeforeReplay && guest.flags == ctrlDown.modifierFlags);
        [input flagsChanged:ctrlUp];
        assert(flagEvents == flagsBeforeReplay + 1 && lastFlagCode == 0xFFFF && !guest.flags);
    }

    // Command+Q, H, Opt+H, M, comma, Tab and ` stay with macOS (performKeyEquivalent returns NO).
    int keptK0 = keys, keptU0 = ups;
    const struct { uint16_t code; const char *ch; NSEventModifierFlags extra; } kept[] = {
        {0x0C,"q",0}, {0x04,"h",0}, {0x04,"h",NSEventModifierFlagOption},
        {0x2E,"m",0}, {0x2B,",",0}, {0x30,"\t",0}, {0x32,"`",0},
        {0x0C,"й",0}, {0x04,"р",0}, {0x2E,"ь",0},
    };
    for (size_t i = 0; i < sizeof(kept)/sizeof(kept[0]); i++) {
        NSString *s = [NSString stringWithUTF8String:kept[i].ch];
        NSEvent *ev = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
            modifierFlags:NSEventModifierFlagCommand | kept[i].extra timestamp:0
            windowNumber:fixture.windowNumber context:nil characters:s charactersIgnoringModifiers:s
            isARepeat:NO keyCode:kept[i].code];
        assert(![input performKeyEquivalent:ev]);
        // Reviewer #6: when mainMenu does not handle a kept Command shortcut (like Cmd+,),
        // AppKit falls through to keyDown:/keyUp: — must be consumed without leaking a bare key.
        [input keyDown:ev];
        NSEvent *evUp = [NSEvent keyEventWithType:NSEventTypeKeyUp location:NSZeroPoint
            modifierFlags:NSEventModifierFlagCommand | kept[i].extra timestamp:0
            windowNumber:fixture.windowNumber context:nil characters:s charactersIgnoringModifiers:s
            isARepeat:NO keyCode:kept[i].code];
        [input keyUp:evUp];
    }
    assert(keys == keptK0 && ups == keptU0);

    // Menu bar: App, File, Edit and Window menus; File toggles Close Tab vs Close Window;
    // Window lists open (non-popup) and covered windows; menu shortcut acts on front view.
    NSMenu *bar = GHAppsBuildMainMenu();
    assert(bar.numberOfItems == 4);
    NSMenu *fileMenu = [bar itemAtIndex:1].submenu;
    NSMenu *editMenu = [bar itemAtIndex:2].submenu;
    NSMenu *winMenu = [bar itemAtIndex:3].submenu;
    assert([fileMenu.title isEqual:@"File"] && [editMenu.title isEqual:@"Edit"] && [winMenu.title isEqual:@"Window"]);
    [fileMenu.delegate menuNeedsUpdate:fileMenu];
    assert(![fileMenu itemWithTag:101].hidden);
    assert([fileMenu itemWithTag:102].keyEquivalentModifierMask == (NSEventModifierFlagCommand | NSEventModifierFlagShift));
    assert([editMenu itemWithTitle:@"Undo"] && [editMenu itemWithTitle:@"Redo"] &&
           [editMenu itemWithTitle:@"Copy"] && [editMenu itemWithTitle:@"Paste"] &&
           [editMenu itemWithTitle:@"Send Mac Clipboard"]);

    int kMenu0 = keys, uMenu0 = ups;
    [input sendMenuShortcut:'y'];
    assert(keys == kMenu0 + 1 && ups == uMenu0 + 1);

    NSMutableDictionary *hiddenWin = [editor mutableCopy];
    hiddenWin[@"id"] = @"9";
    hiddenWin[@"title"] = @"Hidden Calc";
    hiddenWin[@"state"] = @"covered";
    hiddenWin[@"focus"] = @NO;
    NSMutableDictionary *popupWin = [editor mutableCopy];
    popupWin[@"id"] = @"10";
    popupWin[@"popup"] = @YES;
    popupWin[@"owner"] = @"2";
    popupWin[@"focus"] = @NO;
    layout(@[editor, explorer, hiddenWin, popupWin]);
    [winMenu.delegate menuNeedsUpdate:winMenu];
    assert(![winMenu itemWithTag:201].hidden);
    assert([winMenu indexOfItemWithRepresentedObject:@"1"] >= 0);
    assert([winMenu indexOfItemWithRepresentedObject:@"2"] >= 0);
    assert([winMenu indexOfItemWithRepresentedObject:@"9"] >= 0);
    assert([winMenu indexOfItemWithRepresentedObject:@"10"] == -1);
    int foc0 = focused;
    [winMenu performActionForItemAtIndex:[winMenu indexOfItemWithRepresentedObject:@"9"]];
    assert(focused == foc0 + 1);

    // Reviewer #9: Window menu checks process PID so a reused handle cannot raise another program.
    NSMenuItem *oldNotepadItem = [winMenu itemAtIndex:[winMenu indexOfItemWithRepresentedObject:@"2"]];
    NSMenuItem *oldHiddenItem = [winMenu itemAtIndex:[winMenu indexOfItemWithRepresentedObject:@"9"]];
    assert([menuTarget validateMenuItem:oldNotepadItem] && [menuTarget validateMenuItem:oldHiddenItem]);
    NSMutableDictionary *reusedShown = [editor mutableCopy];
    reusedShown[@"pid"] = @99;
    reusedShown[@"title"] = @"Other App";
    reusedShown[@"focus"] = @NO;
    NSMutableDictionary *reusedHidden = [hiddenWin mutableCopy];
    reusedHidden[@"pid"] = @109;
    reusedHidden[@"title"] = @"Other Hidden";
    layout(@[reusedShown, explorer, reusedHidden]);
    assert(![menuTarget validateMenuItem:oldNotepadItem]);
    assert(![menuTarget validateMenuItem:oldHiddenItem]);
    int focReuse0 = focused;
    [menuTarget raise:oldNotepadItem];
    [menuTarget raise:oldHiddenItem];
    assert(focused == focReuse0);
    // Re-check #6: closing a window and making a new one with the SAME handle and SAME pid
    // invalidates the old Window menu item via its per-window serial.
    layout(@[editor]);
    [winMenu.delegate menuNeedsUpdate:winMenu];
    NSMenuItem *samePidItem = [winMenu itemAtIndex:[winMenu indexOfItemWithRepresentedObject:@"2"]];
    assert(samePidItem != nil && [menuTarget validateMenuItem:samePidItem]);
    layout(@[]);
    layout(@[editor]);
    assert(![menuTarget validateMenuItem:samePidItem]);
    int focSamePid0 = focused;
    [menuTarget raise:samePidItem];
    assert(focused == focSamePid0);
    [winMenu.delegate menuNeedsUpdate:winMenu];
    NSMenuItem *freshSamePidItem = [winMenu itemAtIndex:[winMenu indexOfItemWithRepresentedObject:@"2"]];
    assert(freshSamePidItem != nil && [menuTarget validateMenuItem:freshSamePidItem]);
    // Reviewer #11: pointer maps through the aspect-fitted shown rectangle between a resize and its confirmation.
    NSMutableDictionary *wideCell = [editor mutableCopy];
    wideCell[@"cell"] = @{@"x":@0, @"y":@0, @"w":@800, @"h":@400};
    layout(@[wideCell]);
    NSWindow *wideWin = windows[@"2"];
    GHCellView *wideView = viewOf(wideWin);
    wideView.syncing = YES;
    [wideWin setContentSize:NSMakeSize(400, 400)];
    wideView.syncing = NO;
    // Aspect-fitted picture for 800x400 inside 400x400 bounds sits at y in [100, 300], height 200.
    // In AppKit window coordinates (y bottom-up), window y=300 converts to flipped view y=100 (top of picture).
    int ptBefore = pointEvents;
    NSEvent *midTopClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(200, 300)
        modifierFlags:0 timestamp:0 windowNumber:wideWin.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1];
    [wideView mouseDown:midTopClick];
    assert(pointEvents == ptBefore + 1);
    assert(fabs(lastPointX - 200.0) < 0.5 && fabs(lastPointY - 0.0) < 0.5 &&
           fabs(lastPointW - 400.0) < 0.5 && fabs(lastPointH - 200.0) < 0.5);

    update(&ui, @{@"desktop":@YES});
    [fileMenu.delegate menuNeedsUpdate:fileMenu];
    [winMenu.delegate menuNeedsUpdate:winMenu];
    assert([fileMenu itemWithTag:101].hidden);
    assert([fileMenu itemWithTag:102].keyEquivalentModifierMask == NSEventModifierFlagCommand);
    // Reviewer #12: Show Screen hides every Osmose File command and separator, leaving only Close Window.
    int visibleFileItems = 0;
    for (NSMenuItem *it in fileMenu.itemArray) {
        if (!it.hidden) {
            assert(it.tag == 102);
            visibleFileItems++;
        }
    }
    assert(visibleFileItems == 1);
    assert([winMenu itemWithTag:201].hidden);
    puts("Osmose shortcuts (arrows, Backspace, Redo, kept Mac keys) and menu bar OK");
}

// Finder file drops on Osmose windows wait for Windows focus, respect pasteboard rules and show note pills.
{
    update(&ui, @{@"begin":@YES});
    NSMutableDictionary *unfocusedWin = [explorer mutableCopy];
    unfocusedWin[@"focus"] = @NO;
    NSMutableDictionary *popupCell = [editor mutableCopy];
    popupCell[@"id"] = @"12";
    popupCell[@"popup"] = @YES;
    popupCell[@"owner"] = @"1";
    popupCell[@"focus"] = @NO;
    layout(@[unfocusedWin, popupCell]);
    GHCellView *v = viewOf(windows[@"1"]);
    GHCellView *pv = viewOf(windows[@"12"]);
    char *recordedDrop = NULL;
    GHScreenCallbacks savedCb = v.cb;
    GHScreenCallbacks dropCb = savedCb;
    dropCb.ctx = &recordedDrop;
    dropCb.on_drop_files = gh_screen_test_record_drop;
    v.cb = dropCb;
    assert([v.registeredDraggedTypes containsObject:NSPasteboardTypeFileURL]);
    NSPasteboard *board = [NSPasteboard pasteboardWithUniqueName];
    [board clearContents];
    [board writeObjects:@[
        [NSURL fileURLWithPath:@"/tmp/gh-osmose-drop-a.txt"],
        [NSURL fileURLWithPath:@"/tmp/gh-osmose-drop-b.txt"],
    ]];
    // Normal Osmose cell accepts file URLs; popups, self-source, wrong mask and text-only boards do not.
    assert([v canAcceptDropBoard:board source:nil mask:NSDragOperationCopy]);
    assert(![v canAcceptDropBoard:board source:v mask:NSDragOperationCopy]);
    assert(![v canAcceptDropBoard:board source:nil mask:NSDragOperationMove]);
    assert(![pv canAcceptDropBoard:board source:nil mask:NSDragOperationCopy]);
    NSPasteboard *textBoard = [NSPasteboard pasteboardWithUniqueName];
    [textBoard clearContents];
    [textBoard setString:@"plain" forType:NSPasteboardTypeString];
    assert(![v canAcceptDropBoard:textBoard source:nil mask:NSDragOperationCopy]);
    // Concealed pasteboards are rejected by GHShareableBoard.
    NSPasteboard *secret = [NSPasteboard pasteboardWithUniqueName];
    [secret clearContents];
    NSPasteboardItem *secretItem = [NSPasteboardItem new];
    [secretItem setString:[NSURL fileURLWithPath:@"/tmp/secret.txt"].absoluteString forType:NSPasteboardTypeFileURL];
    [secretItem setData:[NSData data] forType:@"org.nspasteboard.ConcealedType"];
    [secret writeObjects:@[secretItem]];
    assert(![v dropFromBoard:secret source:nil mask:NSDragOperationCopy] && !v.pendingDrop);
    // Drop on unfocused cell requests Windows focus and holds delivery until both host and guest focus confirm.
    int focBefore = focused;
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy]);
    assert(v.pendingDrop && [v.pendingDrop containsString:@"gh-osmose-drop-a.txt"]);
    assert(focused == focBefore + 1 && recordedDrop == NULL);
    assert(![v deliverPendingDropWhenReady:YES] && recordedDrop == NULL);
    assert(v.pendingDrop != nil);
    NSMutableDictionary *focusedWin = [unfocusedWin mutableCopy];
    focusedWin[@"focus"] = @YES;
    layout(@[focusedWin, popupCell]);
    assert(![v deliverPendingDropWhenReady:NO] && recordedDrop == NULL);
    assert(v.pendingDrop != nil);
    assert([v deliverPendingDropWhenReady:YES]);
    assert(v.pendingDrop == nil && recordedDrop != NULL);
    assert(strstr(recordedDrop, "gh-osmose-drop-a.txt") && strstr(recordedDrop, "gh-osmose-drop-b.txt"));
    free(recordedDrop);
    recordedDrop = NULL;
    // Re-check #2 (round 2): clicking tab B, pressing a key, or triggering a shortcut while a drop
    // waits for focus confirmation cancels the pending drop with "The drop target changed".
    layout(@[unfocusedWin, popupCell]);
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    NSEvent *tabClick = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(90, 20)
        modifierFlags:0 timestamp:0 windowNumber:windows[@"1"].windowNumber context:nil
        eventNumber:1 clickCount:1 pressure:1];
    [v mouseDown:tabClick];
    assert(v.pendingDrop == nil && !v.notePill.hidden &&
           [v.noteLabel.stringValue isEqual:@"The drop target changed"]);
    layout(@[focusedWin, popupCell]);
    assert(![v deliverPendingDropWhenReady:YES] && recordedDrop == NULL);
    // Same when a key (e.g. Ctrl+Tab) is pressed while waiting for focus confirmation.
    layout(@[unfocusedWin, popupCell]);
    GHAppsSetNote(nil);
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    NSEvent *ctrlTab = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagControl timestamp:0 windowNumber:windows[@"1"].windowNumber
        context:nil characters:@"\t" charactersIgnoringModifiers:@"\t" isARepeat:NO keyCode:0x30];
    [v keyDown:ctrlTab];
    assert(v.pendingDrop == nil && !v.notePill.hidden &&
           [v.noteLabel.stringValue isEqual:@"The drop target changed"]);
    layout(@[focusedWin, popupCell]);
    assert(![v deliverPendingDropWhenReady:YES] && recordedDrop == NULL);
    // Same when a shortcut (e.g. Cmd+T) is pressed while waiting for focus confirmation.
    layout(@[unfocusedWin, popupCell]);
    GHAppsSetNote(nil);
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    NSEvent *cmdT = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:windows[@"1"].windowNumber
        context:nil characters:@"t" charactersIgnoringModifiers:@"t" isARepeat:NO keyCode:0x11];
    assert([v performKeyEquivalent:cmdT]);
    assert(v.pendingDrop == nil && !v.notePill.hidden &&
           [v.noteLabel.stringValue isEqual:@"The drop target changed"]);
    layout(@[focusedWin, popupCell]);
    assert(![v deliverPendingDropWhenReady:YES] && recordedDrop == NULL);
    // Resigning key while a drop waits also cancels with "The drop target changed".
    layout(@[unfocusedWin, popupCell]);
    GHAppsSetNote(nil);
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    [v windowDidResignKey:[NSNotification notificationWithName:NSWindowDidResignKeyNotification object:windows[@"1"]]];
    assert(v.pendingDrop == nil && !v.notePill.hidden &&
           [v.noteLabel.stringValue isEqual:@"The drop target changed"]);
    // Osmose note pill displays progress/completion notices without capturing clicks, and clears cleanly.
    GHAppsSetNote(@"Copied to Windows Desktop");
    assert(v.notePill && !v.notePill.hidden && [v.noteLabel.stringValue isEqual:@"Copied to Windows Desktop"]);
    assert([v.notePill hitTest:NSMakePoint(4, 4)] == nil);
    GHAppsSetNote(nil);
    assert(v.notePill.hidden && noteCell == nil);
    // Covered/removed/minimizing/resizing window clears hover, note, drop and marked text.
    layout(@[unfocusedWin]);
    [v updateHoveredAtPoint:NSMakePoint(40, 40)];
    GHAppsSetNote(@"Note before resize");
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    v.markedText = @"´";
    [v windowWillStartLiveResize:[NSNotification notificationWithName:NSWindowWillStartLiveResizeNotification object:windows[@"1"]]];
    assert(hoveredCell == nil && v.pendingDrop == nil && !v.hasMarkedText);
    [v updateHoveredAtPoint:NSMakePoint(40, 40)];
    GHAppsSetNote(@"Note before minimize");
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    v.markedText = @"´";
    [v windowWillMiniaturize:[NSNotification notificationWithName:NSWindowWillMiniaturizeNotification object:windows[@"1"]]];
    assert(hoveredCell == nil && noteCell == nil && v.pendingDrop == nil && !v.hasMarkedText);
    // Covered cell clears hover, note and pending drop.
    layout(@[unfocusedWin]);
    [v updateHoveredAtPoint:NSMakePoint(40, 40)];
    GHAppsSetNote(@"Note before covered");
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    NSMutableDictionary *cov = [unfocusedWin mutableCopy];
    cov[@"state"] = @"covered";
    layout(@[cov]);
    assert(hoveredCell == nil && noteCell == nil && v.pendingDrop == nil && recordedDrop == NULL);
    // Removing a window clears hoveredCell, noteCell, pendingDrop, wantedFocus and lastFocus.
    layout(@[unfocusedWin]);
    [v updateHoveredAtPoint:NSMakePoint(40, 40)];
    GHAppsSetNote(@"Note before remove");
    assert([v dropFromBoard:board source:nil mask:NSDragOperationCopy] && v.pendingDrop != nil);
    layout(@[]);
    assert(hoveredCell == nil && noteCell == nil && v.pendingDrop == nil && wantedFocus == nil && lastFocus == nil);
    v.cb = savedCb;
    [board releaseGlobally];
    [textBoard releaseGlobally];
    [secret releaseGlobally];
    update(&ui, @{@"desktop":@YES});
    puts("Osmose Finder file drops, Windows focus handoff and note pill OK");
}

// Paused Osmose windows keep open with (Paused) in their titles, and the first click or key wakes without forwarding.
{
    update(&ui, @{@"begin":@YES});
    layout(@[editor]);
    NSWindow *w = windows[@"2"];
    GHCellView *v = viewOf(w);
    assert([w.title isEqual:@"Windows — Notepad"]);
    update(&ui, @{@"notice":@"Windows is paused.", @"suspended":@YES, @"paused":@YES});
    assert(!waiting && vmPaused && suspended);
    assert([w.title isEqual:@"Windows — Notepad (Paused)"]);
    int wakes0 = wakes, clicks0 = clicked, keys0 = keys;
    NSEvent *clickEv = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(40, 40)
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil eventNumber:1 clickCount:1 pressure:1];
    [v mouseDown:clickEv];
    assert(wakes == wakes0 + 1 && clicked == clicks0);
    NSEvent *keyEv = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:0 timestamp:0 windowNumber:w.windowNumber context:nil
        characters:@"a" charactersIgnoringModifiers:@"a" isARepeat:NO keyCode:0];
    [v keyDown:keyEv];
    assert(wakes == wakes0 + 2 && keys == keys0);
    NSEvent *cmdC = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:w.windowNumber context:nil
        characters:@"c" charactersIgnoringModifiers:@"c" isARepeat:NO keyCode:8];
    assert([v performKeyEquivalent:cmdC]);
    assert(wakes == wakes0 + 3 && keys == keys0);
    NSEvent *cmdQ = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:w.windowNumber context:nil
        characters:@"q" charactersIgnoringModifiers:@"q" isARepeat:NO keyCode:12];
    assert(![v performKeyEquivalent:cmdQ]);
    assert(wakes == wakes0 + 3);
    update(&ui, @{@"notice":NSNull.null, @"suspended":@NO, @"paused":@NO});
    assert(!vmPaused && !suspended && [w.title isEqual:@"Windows — Notepad"]);
    // Re-check #5 (round 1) & #3 (round 2): after a paused machine wakes with an unchanged layout,
    // focus is requested for the key window so Edit/Close Tab re-enable, while held repeats stay blocked
    // until released once.
    NSWindow *savedW2 = windows[@"2"];
    [fixture orderFront:nil];
    windows[@"2"] = fixture;
    input.cell = editor;
    setConfirmedFocus(input);
    update(&ui, @{@"notice":@"Windows is paused.", @"suspended":@YES, @"paused":@YES});
    assert(![input hasConfirmedFocus]);
    int wakesBs = wakes, keysBs = keys, upsBs = ups, focResume0 = focused;
    NSEvent *wakeCmdBs = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"\x7F" charactersIgnoringModifiers:@"\x7F" isARepeat:NO keyCode:0x33];
    assert([input performKeyEquivalent:wakeCmdBs] && wakes == wakesBs + 1 && keys == keysBs);
    update(&ui, @{@"notice":NSNull.null, @"suspended":@NO, @"paused":@NO});
    // Waking with an unchanged layout asks Windows for focus of the key window.
    assert(focused == focResume0 + 1 && input.pendingKeys != nil);
    layout(@[editor]);
    assert(focusedOsmoseViewInWindow(fixture) == input);
    windows[@"2"] = savedW2;
    [fixture orderOut:nil];
    NSEvent *repeatCmdBs = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"\x7F" charactersIgnoringModifiers:@"\x7F" isARepeat:YES keyCode:0x33];
    assert([input performKeyEquivalent:repeatCmdBs] && keys == keysBs && ups == upsBs);
    // Even if Command is released while Backspace stays held, a bare Backspace repeat is still blocked.
    NSEvent *repeatBareBs = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
        modifierFlags:0 timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"\x7F" charactersIgnoringModifiers:@"\x7F" isARepeat:YES keyCode:0x33];
    [input keyDown:repeatBareBs];
    assert(keys == keysBs && ups == upsBs);
    // Once Backspace is released (even with Command still held via [NSApp sendEvent:]),
    // a fresh Command+Backspace works again (Shift+Home + Backspace = 2 presses).
    [fixture makeKeyAndOrderFront:nil];
    NSEvent *bsUp = [NSEvent keyEventWithType:NSEventTypeKeyUp location:NSZeroPoint
        modifierFlags:NSEventModifierFlagCommand timestamp:0 windowNumber:fixture.windowNumber
        context:nil characters:@"\x7F" charactersIgnoringModifiers:@"\x7F" isARepeat:NO keyCode:0x33];
    [NSApp sendEvent:bsUp];
    [fixture orderOut:nil];
    assert(keys == keysBs && ups == upsBs);
    assert([input performKeyEquivalent:wakeCmdBs] && keys == keysBs + 2 && ups == upsBs + 2);
    layout(@[]);
    update(&ui, @{@"notice":@"Windows is paused.", @"suspended":@YES, @"paused":@YES});
    assert(waiting.visible);
    update(&ui, @{@"desktop":@YES});
    assert(!vmPaused && !waiting);
    puts("Paused Osmose titles, wake-on-click/key and empty-paused status OK");
}
