/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* Usage: finder_drag in|out|osmose PRIVATE_TEST_DIRECTORY. Requires an interactive Mac,
 * explicit permission to control the pointer, and the viewer's own libscreen_shim.a.
 * Only drives a uniquely named fixture window in Finder and this process's view. */
#import "screen_objc.h"
#import <ApplicationServices/ApplicationServices.h>

static NSString *root, *folder;
static BOOL sending, down, copied;
#ifdef GH_TEST_FULL_DRAG
static int guestX, guestY, guestWidth, guestHeight;
static BOOL started, handoff, acknowledged, manual;
static void continueIntoFinder(void);
#else
static BOOL osmoseMode, osmoseFocused;
static NSWindow *targetWindow;
extern void gh_apps_update(GHScreenUI *ui, const char *json);
#endif
static GHScreenUI *ui;
static id finderWindow;
static NSRunningApplication *finder, *previous;
static CGPoint startPoint, endPoint, saved;
static CGFloat height;

@implementation GHScreenView (TestDrag)
- (void)draggingSession:(NSDraggingSession *)session willBeginAtPoint:(NSPoint)point {
    (void)session;
#ifdef GH_TEST_FULL_DRAG
    if (!manual) continueIntoFinder();
#endif
    fprintf(stderr, "AppKit drag began at %.0f,%.0f\n", point.x, point.y);
}
- (void)draggingSession:(NSDraggingSession *)session endedAtPoint:(NSPoint)point operation:(NSDragOperation)operation {
    (void)session;
    copied = operation == NSDragOperationCopy;
    fprintf(stderr, "AppKit drag ended at %.0f,%.0f operation %lu\n", point.x, point.y, (unsigned long)operation);
}
@end

static id attr(id node, NSString *name) {
    CFTypeRef value = NULL;
    if (node) AXUIElementCopyAttributeValue((__bridge AXUIElementRef)node, (__bridge CFStringRef)name, &value);
    return CFBridgingRelease(value);
}

static BOOL matches(id win) {
    if (!win) return NO;
    NSString *doc = attr(win, @"AXDocument");
    if (doc.length) return [[[NSURL URLWithString:doc] path].stringByStandardizingPath isEqual:folder];
    return [attr(win, @"AXTitle") isEqual:folder.lastPathComponent] && [folder.lastPathComponent hasPrefix:@"GH-Drag-"];
}

static CGRect rect(id node) {
    CGRect r = CGRectZero;
    id pos = attr(node, @"AXPosition"), size = attr(node, @"AXSize");
    if (pos && size) {
        AXValueGetValue((__bridge AXValueRef)pos, kAXValueCGPointType, &r.origin);
        AXValueGetValue((__bridge AXValueRef)size, kAXValueCGSizeType, &r.size);
    }
    return r;
}

static void after(double seconds, dispatch_block_t block) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * NSEC_PER_SEC)), dispatch_get_main_queue(), block);
}

static CGPoint cursor(void) {
    CGEventRef event = CGEventCreate(NULL);
    CGPoint pt = CGEventGetLocation(event);
    CFRelease(event);
    return pt;
}

static void mouse(CGEventType type, CGPoint pt) {
    CGEventRef event = CGEventCreateMouseEvent(NULL, type, pt, kCGMouseButtonLeft);
    CGEventSetFlags(event, 0);
    CGEventSetIntegerValueField(event, kCGMouseEventClickState, 1);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
}

static void closeFixture(void) {
    if (matches(finderWindow)) {
        id close = attr(finderWindow, @"AXCloseButton");
        if (close) AXUIElementPerformAction((__bridge AXUIElementRef)close, kAXPressAction);
    }
    finderWindow = nil;
}

static void finish(int code, const char *why) {
    if (down) mouse(kCGEventLeftMouseUp, cursor());
    fprintf(stderr, "%s %s\n",code ? "FAIL" : "PASS",why);
    closeFixture();
    if (!down) CGWarpMouseCursorPosition(saved);
    [previous activateWithOptions:0];
    exit(code);
}

static id item(id node, int depth) {
    if (!node || depth > 16) return nil;
    NSString *value = attr(node, @"AXValue");
    if ([value isKindOfClass:NSString.class] && [value isEqual:@"Folder"]) return node;
    if ([attr(node, @"AXTitle") isEqual:@"Folder"]) return node;
    for (id child in attr(node, @"AXChildren")) {
        id found = item(child, depth + 1);
        if (found) return found;
    }
    return nil;
}

static BOOL owned(CGPoint p, pid_t pid) {
    AXUIElementRef system = AXUIElementCreateSystemWide(), node = NULL;
    pid_t owner = 0;
    AXUIElementCopyElementAtPosition(system, p.x, p.y, &node);
    if (node) {
        AXUIElementGetPid(node, &owner);
        CFRelease(node);
    }
    CFRelease(system);
    return owner == pid;
}

#ifndef GH_TEST_FULL_DRAG
static BOOL received;

// The standalone view links the app-window shim without a Rust session.
// Desktop drag tests fail on any app-window call; osmose mode simulates Windows focus confirmation.
void gh_apps_action(const char *action, const char *key, int32_t w, int32_t h) {
    (void)w; (void)h;
    if (!osmoseMode) finish(1, "unexpected app-window action");
    if (!strcmp(action, "focus") && !strcmp(key, "1")) {
        if (received) finish(1, "Osmose drop fired before Windows confirmed focus");
        after(0.08, ^{
            osmoseFocused = YES;
            gh_apps_update(ui, "{\"scale\":100,\"screen\":{\"w\":1920,\"h\":1080},\"cells\":[{\"id\":\"1\","
                "\"pid\":1,\"exe\":\"explorer.exe\",\"cls\":\"CabinetWClass\",\"title\":\"Documents\","
                "\"resizable\":true,\"state\":\"shown\",\"focus\":true,"
                "\"cell\":{\"x\":0,\"y\":0,\"w\":380,\"h\":330}}]}");
        });
    }
}
void gh_apps_point(void *ctx, const char *key, double x, double y, double w, double h) {
    (void)ctx; (void)key; (void)x; (void)y; (void)w; (void)h;
    if (!osmoseMode) finish(1, "unexpected app-window input");
}

static void incoming(void *ctx, const char *json) {
    (void)ctx;
    if (osmoseMode && !osmoseFocused) finish(1, "Osmose drop arrived without Windows focus");
    NSData *raw = [NSData dataWithBytes:json length:strlen(json)];
    NSArray *paths = [NSJSONSerialization JSONObjectWithData:raw options:0 error:nil];
    if (!sending || paths.count != 2 || ![paths containsObject:[folder stringByAppendingPathComponent:@"Folder"]] ||
        ![paths containsObject:[folder stringByAppendingPathComponent:@"probe.bin"]]) {
        fprintf(stderr, "Unexpected drag, %lu items\n", (unsigned long)paths.count);
        return;
    }
    received = [raw writeToFile:[root stringByAppendingPathComponent:@"selection.json"] atomically:YES];
}

#endif

static void verify(void) {
#ifdef GH_TEST_FULL_DRAG
    if (sending) {
        closeFixture();
        CGWarpMouseCursorPosition(saved);
        fprintf(stderr, "Finder mouse released over viewer, waiting for guest validation\n");
        return;
    }
    if (!handoff || !copied) finish(1, "no native Finder copy");
    NSData *keep = [@"KEEP" dataUsingEncoding:NSASCIIStringEncoding];
    for (NSString *leaf in @[@"probe.bin", @"Folder/keep.txt"]) {
        NSData *bytes = [NSData dataWithContentsOfFile:[folder stringByAppendingPathComponent:leaf]];
        if (![bytes isEqual:keep]) finish(1, "wrong Finder contents");
    }
    NSArray *empty = [NSFileManager.defaultManager contentsOfDirectoryAtPath:
        [folder stringByAppendingPathComponent:@"Folder/empty"] error:nil];
    if (!empty || empty.count) finish(1, "empty subfolder missing");
    closeFixture();
    CGWarpMouseCursorPosition(saved);
    [NSApp activate];
    [ui->window makeKeyAndOrderFront:nil];
    after(0.5, ^{
        if (!ui->window.keyWindow) finish(1, "viewer lost focus before acknowledgement");
        [GHSessionBoard() clearContents];
        [GHSessionBoard() setString:@"GH_DRAG_RECEIVED" forType:NSPasteboardTypeString];
        GHSendClipboard(ui->window, ui->view.cb);
        acknowledged = YES;
        fprintf(stderr, "PASS continuous Explorer to Finder, two original files and empty folder\n");
        after(2.0, ^{ [previous activateWithOptions:0]; });
    });
#else
    if (sending) {
        if (!received) finish(1,"Finder selection missing at viewer callback");
        if (osmoseMode) {
            if (!osmoseFocused) finish(1,"Osmose focus never confirmed");
            finish(0,"Finder to Osmose GHCellView.performDragOperation after Windows focus, two file URLs");
        }
        finish(0,"Finder to GHScreenView.performDragOperation, two file URLs");
    }
    for (NSString *leaf in @[@"probe.bin", @"Folder/keep.txt", @"Folder/empty"]) {
        NSString *source = [[root stringByAppendingPathComponent:@"Return"] stringByAppendingPathComponent:leaf];
        NSString *dest = [folder stringByAppendingPathComponent:leaf];
        if (![NSFileManager.defaultManager contentsEqualAtPath:source andPath:dest])
            finish(1,"Finder contents or original missing");
    }
    finish(0,"GHScreenView to Finder copy, both roots intact including empty directory");
#endif
}

static void releaseDrag(void) {
    if (!matches(finderWindow)) finish(1,"fixture no longer visible");
    fprintf(stderr, "Release at %.0f,%.0f, Finder frame %s\n",cursor().x,cursor().y,NSStringFromRect(rect(finderWindow)).UTF8String);
    mouse(kCGEventLeftMouseUp,endPoint);
    down = NO;
    after(1.0, ^{ verify(); });
}

static void moveAcross(void) {
    for (int i=1;i<=12;i++) {
        after(0.035*i, ^{
            CGPoint p = CGPointMake(startPoint.x + (endPoint.x-startPoint.x)*i/12,
                                    startPoint.y + (endPoint.y-startPoint.y)*i/12);
            mouse(kCGEventLeftMouseDragged, p);
        });
    }
    after(0.80, ^{ releaseDrag(); });
}

#ifdef GH_TEST_FULL_DRAG
static CGPoint guestPoint(CGFloat x, CGFloat y) {
    NSRect view = ui->view.bounds;
    CGFloat scale = MIN(view.size.width / guestWidth, view.size.height / guestHeight);
    NSPoint p = NSMakePoint(NSMidX(view) + (x-guestWidth/2.0)*scale, NSMidY(view) + (y-guestHeight/2.0)*scale);
    NSPoint global = [ui->window convertPointToScreen:[ui->view convertPoint:p toView:nil]];
    return CGPointMake(global.x, height-global.y);
}

static void continueIntoFinder(void) {
    if (!down || sending || handoff || !(NSEvent.pressedMouseButtons & 1))
        finish(1, "physical button not held during handoff");
    handoff = YES;
    fprintf(stderr, "AppKit took over while the original mouse button was still down\n");
    startPoint = cursor();
    after(0.3, ^{ moveAcross(); });
}

static void moveInGuest(CGFloat x, CGFloat y) {
    if (handoff) return;
    CGPoint p = guestPoint(x,y);
    if (!ui->window.keyWindow || !gh_screen_drag_id(ui) || !(NSEvent.pressedMouseButtons & 1))
        finish(1, "lost active viewer gesture");
    fprintf(stderr, "Held through viewer at guest %.0f,%.0f\n",x,y);
    mouse(kCGEventLeftMouseDragged, p);
}
#endif

static void drive(void) {
    CGRect r = rect(finderWindow);
    if (CGRectIsEmpty(r) || !matches(finderWindow)) finish(1,"missing fixture frame");
#ifdef GH_TEST_FULL_DRAG
    CGRect view = [ui->window convertRectToScreen:ui->view.bounds];
#else
    NSWindow *dropWin = targetWindow ?: ui->window;
    CGRect view = [dropWin convertRectToScreen:dropWin.contentView.bounds];
#endif
    CGPoint here = CGPointMake(CGRectGetMaxX(view)-75, height-CGRectGetMidY(view));
#ifdef GH_TEST_FULL_DRAG
    if (!sending) here = guestPoint(guestX,guestY);
#endif
    CGPoint there = CGPointMake(CGRectGetMinX(r)+290,CGRectGetMidY(r));
    if (sending) {
        id file = item(finderWindow,0);
        CGRect row = rect(file);
        if (!file || CGRectIsEmpty(row)) finish(1,"no selected Finder folder row");
        there = CGPointMake(CGRectGetMinX(row)+MIN(18,CGRectGetWidth(row)/2),CGRectGetMidY(row));
    }
    if (!CGRectContainsPoint(r,there) || !owned(there,finder.processIdentifier) || !owned(here,getpid()))
        finish(1,"another window covers the test");
    if (NSEvent.pressedMouseButtons || (NSEvent.modifierFlags & (NSEventModifierFlagOption|
        NSEventModifierFlagCommand|NSEventModifierFlagControl|NSEventModifierFlagShift)))
        finish(1,"pointer or modifier keys busy");
    startPoint = sending ? there : here;
    endPoint = sending ? here : there;
    fprintf(stderr, "Mouse down %.0f,%.0f, viewer %s\n", startPoint.x, startPoint.y, NSStringFromRect(view).UTF8String);
    mouse(kCGEventMouseMoved,startPoint);
    mouse(kCGEventLeftMouseDown,startPoint);
    down = YES;
#ifdef GH_TEST_FULL_DRAG
    if (!sending) {
        after(0.25, ^{ moveInGuest(guestX+22,guestY+4); });
        after(0.80, ^{ moveInGuest(guestWidth-130,guestHeight/2); });
        after(3.20, ^{ moveInGuest(guestWidth-35,guestHeight/2); });
        after(3.45, ^{ moveInGuest(guestWidth-20,guestHeight/2); });
        after(4.10, ^{
            if (handoff) finish(1,"handoff before leaving the viewer");
            mouse(kCGEventLeftMouseDragged, CGPointMake(CGRectGetMaxX(view)+8, height-CGRectGetMidY(view)));
        });
        after(8.5, ^{ if (!handoff) finish(1,"no live handoff from Explorer"); });
        return;
    }
#endif
    after(0.15, ^{
        mouse(kCGEventLeftMouseDragged,CGPointMake(startPoint.x + (sending ? 12 : -12),startPoint.y));
        if (!sending) after(0.12, ^{
            mouse(kCGEventLeftMouseDragged, CGPointMake(CGRectGetMaxX(view)+8, height-CGRectGetMidY(view)));
        });
        after(0.25, ^{
            if (sending) { moveAcross(); return; }
#ifndef GH_TEST_FULL_DRAG
            uint64_t drag = gh_screen_drag_id(ui);
            fprintf(stderr, "Gesture %llu, key %d, pressed %lu, combined %d, event %s\n", (unsigned long long)drag,
                ui->window.keyWindow, (unsigned long)NSEvent.pressedMouseButtons,
                CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState,kCGMouseButtonLeft),
                [[ui->view valueForKey:@"lastDrag"] description].UTF8String);
            if (!drag) finish(1,"viewer did not see the drag");
            NSString *src = [root stringByAppendingPathComponent:@"Return"];
            NSData *json = [NSJSONSerialization dataWithJSONObject:@[[src stringByAppendingPathComponent:@"probe.bin"],
                [src stringByAppendingPathComponent:@"Folder"]] options:0 error:nil];
            NSString *paths = [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
            if (gh_screen_receive_files(ui, paths.UTF8String, drag+1)) finish(1,"stale drag was accepted");
            if (!gh_screen_receive_files(ui, paths.UTF8String, drag)) finish(1,"drag rejected");
            after(0.30, ^{ moveAcross(); });
#endif
        });
    });
}

static void position(void) {
    id app = CFBridgingRelease(AXUIElementCreateApplication(finder.processIdentifier));
    for (id win in attr(app, @"AXWindows")) {
        if (matches(win)) { finderWindow = win; break; }
    }
    if (!finderWindow) finish(1,"no dedicated Finder window for test directory");
    CGPoint p = CGPointMake(70,120);
    CGSize s = CGSizeMake(620,450);
    AXValueRef pos = AXValueCreate(kAXValueCGPointType,&p), size = AXValueCreate(kAXValueCGSizeType,&s);
    AXUIElementSetAttributeValue((__bridge AXUIElementRef)finderWindow,kAXSizeAttribute,size);
    AXUIElementSetAttributeValue((__bridge AXUIElementRef)finderWindow,kAXPositionAttribute,pos);
    CFRelease(pos);
    CFRelease(size);
    if (!sending) { [NSApp activate]; [ui->window makeKeyAndOrderFront:nil]; }
    after(0.7, ^{ drive(); });
}

static void launch(void *ctx) {
    (void)ctx;
    NSRect screen = NSScreen.screens.firstObject.frame;
    height = screen.size.height;
    if (screen.size.width < 1120 || height < 660) finish(1,"display too small");
#ifndef GH_TEST_FULL_DRAG
    ui = gh_screen_ui_create("Guesthouse Drag Test", "", "org.guesthouse.test.drag",
        (GHScreenCallbacks){.on_drop_files=incoming}, false);
    if (osmoseMode) {
        gh_apps_update(ui, "{\"begin\":true}");
        gh_apps_update(ui, "{\"scale\":100,\"screen\":{\"w\":1920,\"h\":1080},\"cells\":[{\"id\":\"1\","
            "\"pid\":1,\"exe\":\"explorer.exe\",\"cls\":\"CabinetWClass\",\"title\":\"Documents\","
            "\"resizable\":true,\"state\":\"shown\",\"focus\":false,"
            "\"cell\":{\"x\":0,\"y\":0,\"w\":380,\"h\":330}}]}");
        for (NSWindow *w in NSApp.windows) {
            if (w != ui->window && w.visible) { targetWindow = w; break; }
        }
        if (!targetWindow) finish(1,"Osmose drop target window missing");
        [targetWindow setFrame:NSMakeRect(screen.size.width-420,height-535,380,330) display:YES];
    } else {
        targetWindow = ui->window;
        [ui->window setFrame:NSMakeRect(screen.size.width-420,height-535,380,330) display:YES];
    }
#endif
    if (sending) {
        [NSWorkspace.sharedWorkspace activateFileViewerSelectingURLs:@[
            [NSURL fileURLWithPath:[folder stringByAppendingPathComponent:@"Folder"]],
            [NSURL fileURLWithPath:[folder stringByAppendingPathComponent:@"probe.bin"]]]];
    } else {
        [NSWorkspace.sharedWorkspace openURL:[NSURL fileURLWithPath:folder isDirectory:YES]];
    }
    after(1.7, ^{ position(); });
#ifndef GH_TEST_FULL_DRAG
    after(10, ^{ finish(1,"native drag timed out"); });
#endif
}

#ifdef GH_TEST_FULL_DRAG
// This variant is linked into the debug viewer only. Its file transfers always
// go through the running session and real guest. The board holds test signals.
NSPasteboard *GHSessionBoard(void) {
    static NSPasteboard *board;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ board = [NSPasteboard pasteboardWithUniqueName]; });
    return board;
}

// For the offline viewer socket test only. The regular shim has no such entry point.
void gh_test_set_private_board(bool concealed) {
    @autoreleasepool {
        NSPasteboard *board = GHSessionBoard();
        NSPasteboardItem *item = [NSPasteboardItem new];
        [item setString:@"test copy" forType:NSPasteboardTypeString];
        if (concealed) [item setData:[NSData data] forType:@"org.nspasteboard.ConcealedType"];
        [board clearContents];
        [board writeObjects:@[item]];
    }
}

void gh_test_board_kind(int kind) {
    @autoreleasepool {
        NSPasteboard *p = GHSessionBoard();
        [p clearContents];
        if (kind == 4) {
            [p writeObjects:@[[NSURL fileURLWithPath:@"/tmp/guesthouse-test-file"]]];
            return;
        }
        NSPasteboardItem *first = [NSPasteboardItem new], *second = [NSPasteboardItem new];
        [first setString:@"test copy" forType:NSPasteboardTypeString];
        [first setData:[@"{\\rtf1 test copy}" dataUsingEncoding:NSUTF8StringEncoding] forType:NSPasteboardTypeRTF];
        [second setString:@"second" forType:NSPasteboardTypeString];
        if (kind != 0) {
            NSArray *markers = @[@"org.nspasteboard.ConcealedType", @"org.nspasteboard.TransientType",
                                  @"org.nspasteboard.AutoGeneratedType"];
            [second setData:[NSData data] forType:markers[kind-1]];
        }
        [p writeObjects:@[first, second]];
    }
}

// Manual runs use the same private board, without driving Finder or the pointer.
bool gh_test_seed_board(const char *name, const char *directory) {
    @autoreleasepool {
        NSString *support = [NSString stringWithUTF8String:directory];
        if (!support.isAbsolutePath || ![support.lastPathComponent hasPrefix:@"GH-Drag-"]) return false;
        NSString *kind = [NSString stringWithUTF8String:name];
        if ([kind isEqual:@"files"]) {
            NSString *path = [support stringByAppendingPathComponent:@"probe.txt"];
            if (![NSFileManager.defaultManager isReadableFileAtPath:path]) return false;
            [GHSessionBoard() clearContents];
            return [GHSessionBoard() writeObjects:@[[NSURL fileURLWithPath:path]]];
        }
        if ([kind isEqual:@"text"]) {
            gh_test_set_private_board(false);
            return true;
        }
        NSUInteger index = [@[@"rich", @"concealed", @"transient", @"generated"] indexOfObject:kind];
        if (index == NSNotFound) return false;
        gh_test_board_kind((int)index);
        return true;
    }
}

void GHTestAttach(GHScreenUI *viewer) {
    NSDictionary *env = NSProcessInfo.processInfo.environment;
    root = env[@"GH_TEST_DRAG_DIR"];
    NSString *support = env[@"GUESTHOUSE_SUPPORT_DIR"];
    NSString *seed = env[@"GH_TEST_CLIPBOARD"];
    if (seed) {
        if (!support || root || !gh_test_seed_board(seed.UTF8String, support.UTF8String)) exit(3);
        manual = YES;
        fprintf(stderr, "Manual viewer, private session pasteboard, no gesture automation\n");
        return;
    }
    if (!support.isAbsolutePath || ![support.lastPathComponent hasPrefix:@"GH-Drag-"] ||
        !root.isAbsolutePath || ![root.lastPathComponent hasPrefix:@"GH-Drag-"] ||
        !AXIsProcessTrusted() || !CGPreflightPostEventAccess()) exit(3);
    ui = viewer;
    previous = NSWorkspace.sharedWorkspace.frontmostApplication;
    finder = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.finder"].firstObject;
    CGRect screen = NSScreen.screens.firstObject.visibleFrame;
    if (screen.size.width < 1750 || screen.size.height < 750) exit(4);
    CGFloat width = MIN(1280, screen.size.width-760);
    [ui->window setFrame:NSMakeRect(NSMaxX(screen)-width-30, NSMidY(screen)-width*0.28125,
                                    width,width*0.5625) display:YES];
    fprintf(stderr, "Viewer attached, private session pasteboard, waiting for Explorer\n");
}

void GHTestMessage(NSString *text) {
    if (manual) return;
    if (!started && [text isEqual:@"GH_EXPLORER_READY"]) {
        sending = started = YES;
    } else if (started && sending && sscanf(text.UTF8String,"GH_DRAG_POS %d %d %d %d",
               &guestX,&guestY,&guestWidth,&guestHeight) == 4) {
        if (guestWidth < 640 || guestWidth > 7680 || guestHeight < 400 || guestHeight > 4320 ||
            guestX < 1 || guestX >= guestWidth || guestY < 1 || guestY >= guestHeight || down || finderWindow)
            finish(1,"invalid Explorer geometry or unfinished inbound gesture");
        fprintf(stderr, "PASS continuous Finder to Explorer, Windows confirmed files. Guest %dx%d row %d,%d\n",
            guestWidth,guestHeight,guestX,guestY);
        sending = NO;
    } else if (acknowledged && [text isEqual:@"GH_TEST_DONE"]) {
        fprintf(stderr,"PASS complete viewer drag, guest confirmed originals\n");
        [GHSessionBoard() releaseGlobally];
        gh_screen_app_terminate();
        return;
    } else return;
    folder = [root stringByAppendingPathComponent:[root.lastPathComponent stringByAppendingString:
            sending ? @"-Source" : @"-Destination"]];
    NSArray *files = [NSFileManager.defaultManager contentsOfDirectoryAtPath:folder error:nil];
    if (!files || (!sending && files.count) ||
        (sending && (![files containsObject:@"Folder"] || ![files containsObject:@"probe.bin"])))
        finish(1,"missing or reused test folder");
    saved = cursor();
    launch(NULL);
}
#else
int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 3 || (strcmp(argv[1],"in") && strcmp(argv[1],"out") && strcmp(argv[1],"osmose"))) return 2;
        root = [NSString stringWithUTF8String:argv[2]];
        osmoseMode = !strcmp(argv[1],"osmose");
        sending = osmoseMode || !strcmp(argv[1],"in");
        folder = [root stringByAppendingPathComponent:[root.lastPathComponent stringByAppendingString:
            sending ? @"-Source" : @"-Destination"]];
        if (!root.isAbsolutePath || ![root.lastPathComponent hasPrefix:@"GH-Drag-"] ||
            !AXIsProcessTrusted() || !CGPreflightPostEventAccess()) return 3;
        NSFileManager *files = NSFileManager.defaultManager;
        NSArray *contents = [files contentsOfDirectoryAtPath:folder error:nil];
        if (!contents || (!sending && contents.count)) return 4;
        NSString *source = sending ? folder : [root stringByAppendingPathComponent:@"Return"];
        for (NSString *leaf in @[@"probe.bin", @"Folder"]) {
            if (![files fileExistsAtPath:[source stringByAppendingPathComponent:leaf]]) return 4;
        }
        saved = cursor();
        previous = NSWorkspace.sharedWorkspace.frontmostApplication;
        finder = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.finder"].firstObject;
        gh_screen_app_run(0,launch,NULL);
    }
    return 1;
}
#endif
