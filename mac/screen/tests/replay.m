/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* Local AppKit replay driver for osmose.inc, osmose_hostile.inc and visibility/Metal checks. */
#import "apps.m"
#import <IOSurface/IOSurface.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdio.h>
#include <unistd.h>

static NSNumber *fixtureActive;
static int activationRequests;
@interface GHReplayApp : NSApplication
@end
@implementation GHReplayApp
- (BOOL)isActive { return fixtureActive ? fixtureActive.boolValue : super.active; }
- (void)activate {
    if (fixtureActive) activationRequests++;
    else [super activate];
}
@end

@interface GHFixtureCell : GHCellView
@property(nonatomic) BOOL resizing;
@end
@implementation GHFixtureCell
- (BOOL)inLiveResize { return self.resizing || super.inLiveResize; }
@end

@interface GHReplayScreenWindow : NSWindow
@end
@implementation GHReplayScreenWindow
- (void)orderOut:(id)sender {
    // The test process may run without being the frontmost application.
    if (self.visible && !self.keyWindow)
        [NSNotificationCenter.defaultCenter postNotificationName:NSWindowDidResignKeyNotification object:self];
    [super orderOut:sender];
}
@end

@interface VisibleCell : NSWindow
@property(nonatomic) BOOL coveredForTest;
@property(nonatomic) BOOL onDifferentSpace;
@end
@implementation VisibleCell
- (BOOL)isOnActiveSpace { return !self.onDifferentSpace; }
- (NSWindowOcclusionState)occlusionState { return self.coveredForTest ? 0 : NSWindowOcclusionStateVisible; }
@end

static int fixtureSendKeyUps;
static BOOL fixtureNotKey;
@interface GHFixtureWindow : NSPanel
@end
@implementation GHFixtureWindow
- (BOOL)isKeyWindow { return !fixtureNotKey; }
- (BOOL)canBecomeKeyWindow { return YES; }
- (void)sendEvent:(NSEvent *)event {
    if (event.type == NSEventTypeKeyUp) fixtureSendKeyUps++;
    [super sendEvent:event];
}
@end

@interface TestView : NSView
@property(nonatomic) GHScreenCallbacks cb;
@end
@implementation TestView
@end

static int repaints;
static BOOL anyCells;
static int resized, focused, closed, minimized, restored, clicked, keys, keyPresses, ups, wakes;
static bool lastKeyRepeat;
static int flagEvents, pointEvents;
static uint16_t lastFlagCode;
static double lastPointX, lastPointY, lastPointW, lastPointH;
static NSMutableArray<NSString *> *textActions;

// Observe the bridge callbacks, independently of the view's bookkeeping.
typedef struct {
    int code; // Mouse buttons start at -1.
    bool down, repeat;
    NSEventModifierFlags flags;
} Stroke;
static struct {
    Stroke events[128];
    size_t count;
    NSEventModifierFlags flags;
    bool held[128];
    unsigned buttons;
} guest;
static bool recording;
static GHScreenUI *bridgeUI;
static bool bridgeCaptured, bridgePaused, bridgeKey;

static void recordStroke(int code, bool down, bool repeat) {
    if (!recording) return;
    assert(guest.count < sizeof(guest.events) / sizeof(*guest.events));
    guest.events[guest.count++] = (Stroke){code, down, repeat, guest.flags};
    if (code < 0) {
        unsigned bit = 1u << (-1 - code);
        if (down) guest.buttons |= bit;
        else guest.buttons &= ~bit;
    } else {
        assert(code < 128);
        guest.held[code] = down;
    }
}

// Exercise the real asynchronous responder changes and the bridge's capture gate.
static void releaseKeyboard(void *ctx, bool resigning);
static void captureKeyboard(void *ctx) {
    if (bridgePaused) return;
    bool apps = GHAppsActive() && !blocked;
    if (bridgeCaptured) {
        if (apps == GHAppsOwnKeyboard()) return;
        releaseKeyboard(ctx, false);
    }
    bridgeCaptured = true;
    if (apps) {
        gh_apps_keyboard_capture(true);
    } else {
        gh_screen_ui_make_first_responder(bridgeUI, true);
        gh_screen_ui_set_capture_badge(bridgeUI, true, false, NULL);
    }
}

static void releaseKeyboard(void *ctx, bool resigning) {
    (void)ctx;
    if (bridgeCaptured) {
        bridgeCaptured = false;
        gh_apps_keyboard_capture(false);
        if (!resigning) gh_screen_ui_make_first_responder(bridgeUI, false);
        gh_screen_ui_set_capture_badge(bridgeUI, false, false, NULL);
    }
    guest.flags = 0;
    memset(guest.held, 0, sizeof(guest.held));
    guest.buttons = 0;
}

static void repaint(void *ctx, bool shown) {
    (void)ctx;
    anyCells = shown;
    if (shown) repaints++;
}

void gh_apps_action(const char *action, const char *key, int32_t w, int32_t h) {
    (void)w; (void)h;
    if (!strcmp(action, "focus")) focused++;
    else if (!strcmp(action, "resize")) resized++;
    else if (!strcmp(action, "close")) closed++;
    else if (!strcmp(action, "minimize")) minimized++;
    else if (!strcmp(action, "restore")) restored++;
    else if (!strcmp(action, "wake")) wakes++;
    else if (!strcmp(action, "text") && key) {
        if (!textActions) textActions = [NSMutableArray array];
        [textActions addObject:[NSString stringWithUTF8String:key] ?: @""];
    }
}

void gh_apps_point(void *ctx, const char *key, double x, double y, double w, double h) {
    (void)ctx; (void)key;
    pointEvents++;
    lastPointX = x; lastPointY = y; lastPointW = w; lastPointH = h;
}

static void done(void *ctx, uint32_t gen, uint32_t slot) {
    (void)gen; (void)slot;
    if (ctx) dispatch_semaphore_signal((__bridge dispatch_semaphore_t)ctx);
}

static void flag(void *ctx, bool value) { (void)ctx; (void)value; }
static void keyChanged(void *ctx, bool value) { (void)ctx; bridgeKey = value; }
static void on_flags(void *ctx, uint16_t code, uint64_t flags) {
    (void)ctx;
    if (!bridgeCaptured || bridgePaused) return;
    flagEvents++;
    lastFlagCode = code;
    if (code == 0xFFFF) guest.flags = flags;
    else assert(code == 57); // Caps Lock is a tap.
}
static void on_scroll(void *ctx, double dx, double dy, bool p, uint32_t g) { (void)ctx; (void)dx; (void)dy; (void)p; (void)g; }
static void on_ptr_in(void *ctx, bool in, double x, double y) { (void)ctx; (void)in; (void)x; (void)y; }
static void click(void *ctx, int button, bool down) {
    (void)ctx;
    if (!bridgeCaptured || bridgePaused) return;
    recordStroke(-1 - button, down, false);
    if (down) clicked++;
}
static void key(void *ctx, uint16_t code, bool down, bool repeat) {
    (void)ctx;
    if (!bridgeCaptured || bridgePaused) return;
    recordStroke(code, down, repeat);
    if (down) {
        keys++;
        lastKeyRepeat = repeat;
        if (!repeat) keyPresses++;
    } else {
        ups++;
    }
}
static char *on_pins(const char *folder) { (void)folder; return strdup("{}"); }

static void update(GHScreenUI *ui, NSDictionary *message) {
    NSData *json = [NSJSONSerialization dataWithJSONObject:message options:0 error:NULL];
    gh_apps_update(ui, [[[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding] UTF8String]);
}

int main(void) {
    @autoreleasepool {
        setbuf(stdout, NULL);
        [GHReplayApp sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        [NSApp finishLaunching];

        GHScreenUI ui = {0};
        TestView *tv = [[TestView alloc] initWithFrame:NSMakeRect(0, 0, 500, 380)];
        tv.wantsLayer = YES;
        tv.cb = (GHScreenCallbacks){
            .on_window_key_changed = keyChanged,
            .on_capture_keyboard = captureKeyboard,
            .on_release_keyboard = releaseKeyboard,
            .on_key = key,
            .on_flags_changed = on_flags,
            .on_mouse_button = click,
            .on_scroll = on_scroll,
            .on_pointer_inside = on_ptr_in,
            .on_visible = flag,
            .on_app_targets = repaint,
            .app_pins = on_pins,
        };
        ui.view = (GHScreenView *)tv;
        ui.window = [[NSWindow alloc] initWithContentRect:tv.bounds
            styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        ui.window.releasedWhenClosed = NO;
        ui.window.contentView = tv;
        ui.presenter = [[GHMetalPresenter alloc] initWithParentLayer:tv.layer];
        assert(ui.presenter.metalLayer.device);
        printf("test view drawable before setting its geometry = %s\n",
            NSStringFromSize(ui.presenter.metalLayer.drawableSize).UTF8String);
        ui.presenter.metalLayer.frame = tv.bounds;
        ui.presenter.metalLayer.contentsScale = ui.window.backingScaleFactor;
        ui.presenter.metalLayer.drawableSize = NSMakeSize(
            round(tv.bounds.size.width * ui.window.backingScaleFactor),
            round(tv.bounds.size.height * ui.window.backingScaleFactor));

        IOSurfaceRef surf = IOSurfaceCreate((__bridge CFDictionaryRef)@{
            (__bridge NSString *)kIOSurfaceWidth: @1920,
            (__bridge NSString *)kIOSurfaceHeight: @1080,
            (__bridge NSString *)kIOSurfaceBytesPerElement: @4,
            (__bridge NSString *)kIOSurfacePixelFormat: @(0x42475241u),
        });
        [ui.presenter updateSlotsGeneration:1 width:1920 height:1080 count:1 surfaces:&surf];
        CFRelease(surf);

        GHScreenUI *ptr = &ui;
        void (^layout)(NSArray *) = ^(NSArray *cells) {
            update(ptr, @{@"scale":@150, @"screen":@{@"w":@1920, @"h":@1080}, @"cells":cells});
        };
        NSDictionary *editor = @{
            @"id":@"2", @"pid":@2, @"title":@"Notepad", @"exe":@"notepad.exe",
            @"state":@"shown", @"resizable":@YES, @"focus":@YES,
            @"cell":@{@"x":@0, @"y":@0, @"w":@700, @"h":@480},
        };
        NSDictionary *explorer = @{
            @"id":@"1", @"pid":@1, @"title":@"Explorer", @"exe":@"explorer.exe",
            @"state":@"shown", @"resizable":@YES, @"focus":@NO,
            @"cell":@{@"x":@700, @"y":@0, @"w":@600, @"h":@400},
        };

        update(&ui, @{@"begin":@YES, @"folder":@"/nonexistent/Replay"});
        layout(@[explorer, editor]);
        NSWindow *b = windows[@"2"];

        GHFixtureWindow *fixture = [[GHFixtureWindow alloc] initWithContentRect:NSMakeRect(-10000, -10000, 250, 100)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        fixture.becomesKeyOnlyIfNeeded = NO;
        fixture.alphaValue = 0;
        fixture.releasedWhenClosed = NO;
        GHFixtureCell *input = [[GHFixtureCell alloc] initWithFrame:fixture.contentView.bounds];
        input.cb = tv.cb;
        input.cell = editor;
        fixture.contentView = input;
        [fixture makeFirstResponder:input];
        keys = ups = 5;
        update(&ui, @{@"desktop":@YES});

#ifndef GH_PROBE
#include "osmose.inc"
#include "osmose_hostile.inc"
#else
        (void)b; (void)fixture; (void)input; (void)wakes; (void)keyPresses; (void)lastKeyRepeat;
        (void)fixtureSendKeyUps;
        (void)flagEvents; (void)pointEvents; (void)lastFlagCode;
        (void)lastPointX; (void)lastPointY; (void)lastPointW; (void)lastPointH;
#endif

        update(&ui, @{@"begin":@YES});
        VisibleCell *testWin = [[VisibleCell alloc] initWithContentRect:NSMakeRect(0, 0, 410, 300)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskResizable
            backing:NSBackingStoreBuffered defer:NO];
        testWin.releasedWhenClosed = NO;
        GHCellView *visibleView = [[GHCellView alloc] initWithFrame:testWin.contentView.bounds];
        visibleView.cb = tv.cb;
        visibleView.presenter = ui.presenter;
        visibleView.wantsLayer = YES;
        visibleView.picture = [CAMetalLayer layer];
        [GHMetalPresenter configureMetalLayer:visibleView.picture
                                       device:ui.presenter.metalLayer.device
                                       format:GH_FMT_BGRA8];
        [visibleView.layer addSublayer:visibleView.picture];
        visibleView.cell = editor;
        testWin.contentView = visibleView;
        testWin.delegate = visibleView;
        windows[@"2"] = testWin;
        layout(@[editor]);
        assert(anyCells && ui.presenter.appTargets.count == 1);
        int prior = repaints;
        [visibleView setBoundsSize:NSMakeSize(130, 100)];
        [visibleView layout];
        assert(repaints > prior);

        dispatch_semaphore_t signal = dispatch_semaphore_create(0);
        bool missing = false;
        assert([ui.presenter presentMetalSlot:0 generation:1 waitValue:0 missingEvent:&missing
                                     hostTime:0 onCompleted:done onPresented:NULL
                                        cbCtx:(__bridge void *)signal]);
        assert(!dispatch_semaphore_wait(signal, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)));

        NSNotification *note = [NSNotification notificationWithName:NSWindowDidChangeOcclusionStateNotification
                                                             object:testWin];
        testWin.coveredForTest = YES;
        [visibleView windowDidChangeOcclusionState:note];
        assert(!anyCells && !ui.presenter.appTargets.count);
        testWin.onDifferentSpace = YES;
        testWin.coveredForTest = NO;
        [visibleView windowDidChangeOcclusionState:note];
        assert(!anyCells && !ui.presenter.appTargets.count);
        testWin.onDifferentSpace = NO;
        [visibleView windowDidChangeOcclusionState:note];
        assert(anyCells && ui.presenter.appTargets.count == 1);

        update(&ui, @{@"desktop":@YES});
        assert(!anyCells && !ui.presenter.appTargets);
        printf("desktop geometry %s hidden %d\n",
            NSStringFromSize(ui.presenter.metalLayer.drawableSize).UTF8String,
            ui.presenter.metalLayer.hidden);
        assert([ui.presenter presentMetalSlot:0 generation:1 waitValue:0 missingEvent:&missing
                                     hostTime:0 onCompleted:done onPresented:NULL
                                        cbCtx:(__bridge void *)signal]);
        assert(!dispatch_semaphore_wait(signal, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC)));
        puts("Test visibility flags, resize replay, real Metal crop and desktop completion OK");
        puts("PASS");
    }
    return 0;
}
