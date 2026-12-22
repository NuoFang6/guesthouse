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
update(&ui,@{@"desktop":@YES});
assert(ui.window.visible && !waiting && !GHAppsActive());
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
assert(pos >= 0 && !windows[@"8"] && ui.presenter.appTargets.count == 2);
int previous = focused;
[dock performActionForItemAtIndex:pos];
assert(focused == previous + 1 && !windows[@"8"]);
third[@"state"] = @"shown";
third[@"cell"] = @{@"x":@0,@"y":@800,@"w":@360,@"h":@250};
layout(@[editor, explorer, third]);
assert(windows[@"8"].visible && ui.presenter.appTargets.count == 3 && !covered.count);
assert(GHAppsDockMenu().numberOfItems == 5);
layout(@[editor, explorer]);
assert([GHAppsDockMenu() indexOfItemWithRepresentedObject:@"8"] == -1);
update(&ui,@{@"desktop":@YES});
puts("Third program selectable in Dock before its first picture, then visible and removed OK");
