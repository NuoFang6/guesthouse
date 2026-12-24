/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"
#import "osmose_icon.h"
#import <Carbon/Carbon.h>
#import <IOKit/hidsystem/IOLLEvent.h>

// One viewer per machine. This state and all AppKit objects belong to the main thread.
extern void gh_apps_action(const char *, const char *, int32_t, int32_t);
extern void gh_apps_point(void *, const char *, double, double, double, double);

@interface GHNotePillView : NSView
@end
@implementation GHNotePillView
- (NSView *)hitTest:(NSPoint)point { (void)point; return nil; }
@end

@interface GHQueuedInput : NSObject
@property(nonatomic,strong) NSEvent *event;
@property(nonatomic) uint16_t modifiers;
@end
@implementation GHQueuedInput
@end

@interface GHCellView : NSView <NSWindowDelegate, NSTextInputClient>
@property(nonatomic) GHScreenCallbacks cb;
@property(nonatomic,copy) NSDictionary *cell;
@property(nonatomic,strong) CAMetalLayer *picture;
@property(nonatomic,weak) GHMetalPresenter *presenter;
@property(nonatomic,strong) GHAppTarget *target;
@property(nonatomic) BOOL needsOrder;
@property(nonatomic) BOOL positioned;
@property(nonatomic,strong) NSImage *icon;
@property(nonatomic) double ratio;
@property(nonatomic,strong) NSTimer *resizeTimer;
@property(nonatomic) BOOL syncing;
@property(nonatomic) BOOL windowsRestored;
@property(nonatomic) double pinchRemainder;
@property(nonatomic,copy) NSString *markedText;
@property(nonatomic) NSRange markedSelectedRange;
@property(nonatomic) BOOL textInserted;
@property(nonatomic,strong) NSTextField *markedPill;
@property(nonatomic,strong) GHNotePillView *notePill;
@property(nonatomic,strong) NSTextField *noteLabel;
@property(nonatomic,copy) NSString *pendingDrop;
@property(nonatomic) NSUInteger pendingDropGen;
@property(nonatomic,strong) NSMutableArray<GHQueuedInput *> *pendingKeys;
@property(nonatomic) BOOL pendingKeysOverflow;
@property(nonatomic) NSUInteger pendingKeysGen;
@property(nonatomic) uint64_t windowSerial;
- (BOOL)hasConfirmedFocus;
- (void)handleKeyUp:(NSEvent *)event;
- (void)clearPendingKeys;
- (void)clearPendingDrop;
- (void)clearHovered;
- (void)discardMarked;
- (void)setNote:(NSString *)note;
- (void)requestFocus;
- (void)activateForInput;
- (void)acceptFocus;
- (void)tryDeliverPendingDrop;
- (BOOL)deliverPendingDropWhenReady:(BOOL)hostFocused;
- (BOOL)canAcceptDropBoard:(NSPasteboard *)board source:(id)source mask:(NSDragOperation)mask;
- (BOOL)dropFromBoard:(NSPasteboard *)board source:(id)source mask:(NSDragOperation)mask;
- (void)sendMenuShortcut:(unichar)ch;
@end

static NSMutableDictionary<NSString *, NSWindow *> *windows;
// Windows may report a covered program before it ever has a picture.
static NSMutableDictionary<NSString *, NSString *> *covered;
static NSMutableDictionary<NSString *, NSNumber *> *coveredPids;
static NSMutableDictionary<NSString *, NSNumber *> *coveredSerials;
static uint64_t nextWindowSerial;
static NSString *machineFolder;
static char *(*appPins)(const char *);
static NSImage *originalIcon;
static __weak NSWindow *lastFocus;
static __weak NSWindow *wantedFocus;
static __weak GHCellView *confirmedFocusView;
static BOOL blocked;
static BOOL layingOut;
static BOOL suspended;
static BOOL vmPaused;
static _Atomic bool appsCaptured;
static uint16_t physicalModifiers, sentModifiers;
static NSMutableSet<NSNumber *> *downKeys;
// Physical presses admitted in this focus, including keys translated to a chord or text.
static NSMutableSet<NSNumber *> *pressedKeys;
static NSMutableDictionary<NSNumber *, GHCellView *> *downButtons;
static id keyUpMonitor;
static NSString *connectionNotice;
static NSWindow *waiting;
static NSTextField *statusLabel;
static __weak GHScreenView *cursorHost;
static __weak GHCellView *hoveredCell;
static __weak GHCellView *noteCell;
static NSUInteger appsNoteGen;
static NSUInteger blurGen;
static BOOL errorSheetOpen;
static __weak NSWindow *errorSheetOwner;

static void showLocalNote(NSString *note);
static BOOL cancelPendingDropsWithReason(GHCellView *origin, NSString *reason);

void GHAppsSetCursorHost(GHScreenView *view) { cursorHost = view; }

// The Mac's sharpest screen, as a percentage Windows knows. Read by the controller, which must not
// wait for the main thread: at a quit that one waits for the controller.
static _Atomic int32_t backingPercent = 100;
int32_t gh_apps_backing_percent(void) { return backingPercent; }

static void readBackingPercent(void) {
    CGFloat most = 1;
    for (NSScreen *screen in NSScreen.screens) most = MAX(most, screen.backingScaleFactor);
    backingPercent = (int32_t)MIN(most, 3) * 100;
}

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

static NSString *windowTitle(NSDictionary *cell, BOOL isPaused) {
    NSString *name = [cell[@"title"] length] ? cell[@"title"] : cell[@"exe"];
    NSString *base = name.length ? [@"Windows — " stringByAppendingString:name] : @"Windows";
    return isPaused ? [base stringByAppendingString:@" (Paused)"] : base;
}

static void forgetGuestInput(void) {
    sentModifiers = 0;
    [downButtons removeAllObjects];
    [pressedKeys removeAllObjects];
    [downKeys removeAllObjects];
    for (NSWindow *win in windows.allValues) [viewOf(win).pendingKeys removeAllObjects];
}

bool GHAppsOwnKeyboard(void) { return appsCaptured; }

// Called with the input lock held. Capture is on the main thread, but a pause can
// release from another thread. Never wait for AppKit or call back into the bridge.
void gh_apps_keyboard_capture(bool captured) {
    if (appsCaptured == captured) return;
    appsCaptured = captured;
    // A new capture may beat the queued reset. Clear the old state before accepting input.
    if (NSThread.isMainThread) forgetGuestInput();
    else dispatch_async(dispatch_get_main_queue(), ^{
        if (!appsCaptured) forgetGuestInput();
    });
}

static BOOL captureGuestKeyboard(GHScreenCallbacks cb) {
    if (!appsCaptured && cb.on_capture_keyboard) cb.on_capture_keyboard(cb.ctx);
    return appsCaptured;
}

static void releaseGuestKeyboard(GHScreenCallbacks cb) {
    physicalModifiers = 0;
    // The desktop window has it, as during a UAC prompt, and gives it up by itself.
    if (!appsCaptured) return;
    if (cb.on_key) {
        for (NSNumber *n in downKeys.allObjects) cb.on_key(cb.ctx, n.unsignedShortValue, false, false);
    }
    if (cb.on_release_keyboard) cb.on_release_keyboard(cb.ctx, true);
}

// Keep the device bits until the bridge needs the corresponding family flags.
enum {
    ShiftSides = NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK,
    ControlSides = NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK,
    OptionSides = NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK,
};

static uint16_t modifierSides(NSEventModifierFlags flags, uint16_t changed) {
    static const struct { NSEventModifierFlags flag; uint16_t left, right, lcode, rcode; } families[] = {
        { NSEventModifierFlagShift,   NX_DEVICELSHIFTKEYMASK, NX_DEVICERSHIFTKEYMASK, 56, 60 },
        { NSEventModifierFlagControl, NX_DEVICELCTLKEYMASK,   NX_DEVICERCTLKEYMASK,   59, 62 },
        { NSEventModifierFlagOption,  NX_DEVICELALTKEYMASK,   NX_DEVICERALTKEYMASK,   58, 61 },
    };
    uint16_t result = 0;
    for (size_t i = 0; i < sizeof(families) / sizeof(*families); i++) {
        if (!(flags & families[i].flag)) continue;
        uint16_t mask = families[i].left | families[i].right;
        uint16_t sides = flags & mask;
        if (!sides) {
            // Some events carry only the family. Preserve the known side if possible.
            sides = physicalModifiers & mask;
            if (changed == families[i].lcode) sides ^= families[i].left;
            if (changed == families[i].rcode) sides ^= families[i].right;
        }
        result |= sides ?: families[i].left;
    }
    return result;
}

// Option alone belongs to AppKit. Keep an Alt sent for a click or Ctrl+Option until its own release.
static uint16_t typingModifiers(uint16_t sides) {
    return (sides & ControlSides) ? sides : sides & (~OptionSides | sentModifiers);
}

static NSWindow *keyOsmoseWindow(void) {
    if (!windows) return nil;
    NSWindow *w = NSApp.keyWindow;
    if (w && [windows.allValues containsObject:w]) return w;
    for (NSWindow *cand in windows.allValues) {
        if (cand.keyWindow) return cand;
    }
    return nil;
}

static void handleKeyUpFromMonitor(NSEvent *event) {
    if (!windows) return;
    // NSApplication swallows NSEventTypeKeyUp while Command is held before it reaches the key window.
    if (!(event.modifierFlags & NSEventModifierFlagCommand)) return;
    NSWindow *win = event.window ?: keyOsmoseWindow();
    GHCellView *view = ([win.contentView isKindOfClass:GHCellView.class]) ? (GHCellView *)win.contentView : nil;
    if (view) {
        [view handleKeyUp:event];
    } else if ([downKeys containsObject:@(event.keyCode)]) {
        GHCellView *any = viewOf(windows.allValues.firstObject);
        if (any) [any handleKeyUp:event];
    }
}

static void installKeyUpMonitor(void) {
    if (keyUpMonitor) return;
    keyUpMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskKeyUp handler:^NSEvent *(NSEvent *ev) {
        handleKeyUpFromMonitor(ev);
        return ev;
    }];
}

static void removeKeyUpMonitor(void) {
    if (!keyUpMonitor) return;
    [NSEvent removeMonitor:keyUpMonitor];
    keyUpMonitor = nil;
}

static void updatePausedState(BOOL isPaused) {
    vmPaused = isPaused;
    for (NSWindow *win in windows.allValues) {
        GHCellView *v = viewOf(win);
        if (v.cell && ![v.cell[@"popup"] boolValue]) {
            win.title = windowTitle(v.cell, vmPaused);
        }
    }
    NSString *suffix = @" (Paused)";
    for (NSString *key in covered.allKeys) {
        NSString *title = covered[key];
        BOOL has = [title hasSuffix:suffix];
        if (vmPaused && !has) covered[key] = [title stringByAppendingString:suffix];
        else if (!vmPaused && has) covered[key] = [title substringToIndex:title.length - suffix.length];
    }
}

static BOOL wakeIfPaused(GHCellView *view, NSEvent *event) {
    if (!vmPaused || !windows || !view.cell || blocked || view.inLiveResize ||
        view.window.miniaturized || view.window.attachedSheet) return NO;
    if (event) physicalModifiers = modifierSides(event.modifierFlags, 0);
    if (!event || event.type != NSEventTypeKeyDown || !event.isARepeat) {
        gh_apps_action("wake", "", 0, 0);
    }
    return YES;
}

// An occluded layer can wait a second for a drawable on the one thread all windows share.
static void publishTargets(GHMetalPresenter *presenter, GHScreenCallbacks cb) {
    if (!windows || layingOut) return;
    NSMutableArray *targets = [NSMutableArray array];
    if (!blocked && !NSApp.hidden) {
        for (NSWindow *win in windows.allValues) {
            GHAppTarget *target = viewOf(win).target;
            if (target && win.visible && !win.miniaturized && win.onActiveSpace &&
                (win.occlusionState & NSWindowOcclusionStateVisible)) [targets addObject:target];
        }
    }
    presenter.appTargets = blocked ? nil : targets;
    if (cb.on_app_targets) cb.on_app_targets(cb.ctx, targets.count > 0);
}

static void placeWindows(NSArray<NSWindow *> *ordered);
static void rememberWindow(NSWindow *win);
static NSRect insideScreen(NSRect frame, NSRect area);
static void cancelBlur(void);

static void applyFocus(void) {
    NSWindow *win = wantedFocus;
    if (!win || win == lastFocus || !NSApp.active || suspended || blocked || layingOut ||
        !win.visible || win.miniaturized || !viewOf(win).target) return;
    GHCellView *view = viewOf(win);
    BOOL alreadyKey = win.keyWindow;
    view.syncing = YES;
    [win makeKeyAndOrderFront:nil];
    view.syncing = NO;
    if (win.keyWindow) {
        lastFocus = win;
        if (alreadyKey) {
            cancelBlur();
            [win makeFirstResponder:view];
            NSApp.applicationIconImage = dockIcon(view.icon);
            if (view.cb.on_window_key_changed) view.cb.on_window_key_changed(view.cb.ctx, !win.attachedSheet);
            captureGuestKeyboard(view.cb);
            [view tryDeliverPendingDrop];
        }
    }
}

static void watchVisibility(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void (^changed)(NSNotification *) = ^(NSNotification *note) {
            (void)note;
            GHCellView *view = viewOf(windows.allValues.firstObject);
            if (view && !layingOut && !blocked && !NSApp.hidden) placeWindows(windows.allValues);
            if (view) publishTargets(view.presenter, view.cb);
            if (view && !layingOut) applyFocus();
        };
        for (NSNotificationName name in @[NSApplicationDidHideNotification, NSApplicationDidUnhideNotification])
            [NSNotificationCenter.defaultCenter addObserverForName:name object:NSApp
                queue:NSOperationQueue.mainQueue usingBlock:changed];
        [NSWorkspace.sharedWorkspace.notificationCenter addObserverForName:NSWorkspaceActiveSpaceDidChangeNotification
            object:nil queue:NSOperationQueue.mainQueue usingBlock:changed];
        [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidBecomeActiveNotification
            object:NSApp queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
                (void)note;
                applyFocus();
            }];
        [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillTerminateNotification
            object:NSApp queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
                (void)note;
                for (NSWindow *win in windows.allValues) rememberWindow(win);
            }];
    });
}

static void cancelBlur(void) { blurGen++; }

static void setConfirmedFocus(GHCellView *view) {
    confirmedFocusView = view;
    for (NSWindow *win in windows.allValues) {
        GHCellView *v = viewOf(win);
        BOOL want = (v == view);
        if (v.cell && [v.cell[@"focus"] boolValue] != want) {
            NSMutableDictionary *copy = [v.cell mutableCopy];
            copy[@"focus"] = @(want);
            v.cell = copy;
        }
    }
}

static void clearConfirmedFocus(void) { setConfirmedFocus(nil); }

static void scheduleBlur(void) {
    if (!windows || blocked || suspended) return;
    NSUInteger gen = ++blurGen;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 80 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
        if (blurGen != gen || !windows || blocked || suspended) return;
        if (!GHAppWindowFocused()) {
            clearConfirmedFocus();
            gh_apps_action("blur", "", 0, 0);
        }
    });
}

void GHAppsApplicationActiveChanged(BOOL active, GHScreenCallbacks cb) {
    if (!windows) return;
    if (!active) {
        clearConfirmedFocus();
        for (NSWindow *win in windows.allValues) {
            GHCellView *v = viewOf(win);
            [v clearPendingKeys];
            [v clearPendingDrop];
            [v discardMarked];
        }
        [hoveredCell clearHovered];
        releaseGuestKeyboard(cb);
        scheduleBlur();
        return;
    }
    cancelBlur();
    if (!blocked && !suspended) applyFocus();
    if (!blocked && !suspended && GHAppWindowFocused()) {
        GHCellView *v = viewOf(NSApp.keyWindow);
        [NSApp.keyWindow makeFirstResponder:v];
        captureGuestKeyboard(cb);
        if (![v hasConfirmedFocus]) [v requestFocus];
        __weak GHCellView *weakV = v;
        dispatch_async(dispatch_get_main_queue(), ^{ [weakV tryDeliverPendingDrop]; });
    }
}

static uint32_t scrollGesturePhases(NSEventPhase phase, NSEventPhase momentum) {
    if (phase & (NSEventPhaseBegan | NSEventPhaseMayBegin)) return 1;
    if ((phase & NSEventPhaseCancelled) ||
        (momentum & (NSEventPhaseEnded | NSEventPhaseCancelled))) return 2;
    return 0;
}

static int pinchSteps(double *rem, NSEventPhase phase, double delta) {
    if (phase & (NSEventPhaseBegan | NSEventPhaseMayBegin)) *rem = 0;
    int steps = 0;
    if (isfinite(delta) && delta != 0) {
        if (*rem != 0 && ((*rem > 0) != (delta > 0))) *rem = 0;
        *rem += delta;
        const double step = 0.08;
        steps = (int)trunc(*rem / step);
        if (steps != 0) {
            *rem -= steps * step;
            if (steps > 10) steps = 10;
            if (steps < -10) steps = -10;
        }
    }
    if (phase & (NSEventPhaseEnded | NSEventPhaseCancelled)) *rem = 0;
    return steps;
}

static unichar translateKeyCode(uint16_t keyCode, UInt32 mods, const UCKeyboardLayout *layout) {
    if (!layout) return 0;
    UInt32 dead = 0;
    UniChar buf[4] = {0};
    UniCharCount len = 0;
    OSStatus st = UCKeyTranslate(layout, keyCode, kUCKeyActionDown, mods, LMGetKbdType(),
                                 kUCKeyTranslateNoDeadKeysMask, &dead, 4, &len, buf);
    if (st != noErr || len != 1) return 0;
    return buf[0];
}

static const UCKeyboardLayout *layoutDataOf(TISInputSourceRef source) {
    if (!source) return NULL;
    CFDataRef data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
    return data ? (const UCKeyboardLayout *)CFDataGetBytePtr(data) : NULL;
}

static unichar ansiFallbackChar(uint16_t keyCode) {
    static const struct { uint16_t code; unichar ch; } table[] = {
        {0x00,'a'},{0x01,'s'},{0x02,'d'},{0x03,'f'},{0x04,'h'},{0x05,'g'},{0x06,'z'},
        {0x07,'x'},{0x08,'c'},{0x09,'v'},{0x0B,'b'},{0x0C,'q'},{0x0D,'w'},{0x0E,'e'},
        {0x0F,'r'},{0x10,'y'},{0x11,'t'},{0x1F,'o'},{0x20,'u'},{0x22,'i'},{0x23,'p'},
        {0x25,'l'},{0x26,'j'},{0x28,'k'},{0x2B,','},{0x2D,'n'},{0x2E,'m'},{0x30,'\t'},
        {0x32,'`'},
    };
    for (size_t i = 0; i < sizeof(table) / sizeof(table[0]); i++) {
        if (table[i].code == keyCode) return table[i].ch;
    }
    return 0;
}

static unichar shortcutChar(NSEvent *event, const UCKeyboardLayout *asciiLayoutOverride) {
    NSString *ign = event.charactersIgnoringModifiers.lowercaseString;
    if (ign.length == 1) {
        unichar c = [ign characterAtIndex:0];
        if ((c >= 'a' && c <= 'z') || c == ',' || c == '`' || c == '\t') return c;
    }
    const UCKeyboardLayout *layout = asciiLayoutOverride;
    TISInputSourceRef owned = NULL;
    if (!layout) {
        owned = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
        layout = layoutDataOf(owned);
    }
    unichar c = translateKeyCode(event.keyCode, 0, layout);
    if (owned) CFRelease(owned);
    if (c >= 'A' && c <= 'Z') c = (unichar)(c + ('a' - 'A'));
    if ((c >= 'a' && c <= 'z') || c == ',' || c == '`' || c == '\t') return c;
    return ansiFallbackChar(event.keyCode);
}

static uint16_t keyCodeForShortcutChar(unichar ch, const UCKeyboardLayout *asciiLayoutOverride) {
    if (ch >= 'A' && ch <= 'Z') ch = (unichar)(ch + ('a' - 'A'));
    const UCKeyboardLayout *layout = asciiLayoutOverride;
    TISInputSourceRef owned = NULL;
    if (!layout) {
        owned = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
        layout = layoutDataOf(owned);
    }
    uint16_t found = 0xFFFF;
    if (layout) {
        for (uint16_t code = 0; code < 0x36; code++) {
            unichar c = translateKeyCode(code, 0, layout);
            if (c >= 'A' && c <= 'Z') c = (unichar)(c + ('a' - 'A'));
            if (c == ch) { found = code; break; }
        }
    }
    if (owned) CFRelease(owned);
    if (found != 0xFFFF) return found;
    for (uint16_t code = 0; code < 0x36; code++) {
        if (ansiFallbackChar(code) == ch) return code;
    }
    return 0xFFFF;
}

static BOOL isInputMethodActive(void) {
    TISInputSourceRef src = TISCopyCurrentKeyboardInputSource();
    if (!src) return NO;
    CFStringRef type = TISGetInputSourceProperty(src, kTISPropertyInputSourceType);
    BOOL ime = type && CFEqual(type, kTISTypeKeyboardInputMode);
    CFRelease(src);
    return ime;
}

static BOOL isPrintableText(NSString *text) {
    if (!text.length || text.length > 4096) return NO;
    for (NSUInteger i = 0; i < text.length; i++) {
        unichar c = [text characterAtIndex:i];
        if (c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F)) return NO;
        if (c >= 0xD800 && c <= 0xDBFF) {
            if (i + 1 >= text.length) return NO;
            unichar lo = [text characterAtIndex:i + 1];
            if (lo < 0xDC00 || lo > 0xDFFF) return NO;
            i++;
        } else if (c >= 0xDC00 && c <= 0xDFFF) {
            return NO;
        }
    }
    return YES;
}

static void sendTextChunks(NSString *cellId, NSString *text) {
    NSString *prefix = cellId.length ? [cellId stringByAppendingString:@"\n"] : @"\n";
    NSUInteger offset = 0, total = text.length;
    while (offset < total) {
        NSUInteger len = MIN((NSUInteger)128, total - offset);
        // Never split a UTF-16 surrogate pair across chunks.
        if (len < total - offset) {
            unichar last = [text characterAtIndex:offset + len - 1];
            if (last >= 0xD800 && last <= 0xDBFF) len--;
        }
        if (len == 0) break;
        NSString *chunk = [text substringWithRange:NSMakeRange(offset, len)];
        NSString *payload = [prefix stringByAppendingString:chunk];
        if (payload.UTF8String) gh_apps_action("text", payload.UTF8String, 0, 0);
        offset += len;
    }
}

#include "apps_view.h"

static BOOL isMenuWindow(NSWindow *win) {
    if (!win || (!win.visible && !win.miniaturized)) return NO;
    GHCellView *v = viewOf(win);
    return v.cell != nil && ![v.cell[@"popup"] boolValue];
}

static GHCellView *frontOsmoseView(void) {
    if (!windows || blocked || suspended) return nil;
    NSWindow *w = NSApp.keyWindow ?: NSApp.mainWindow;
    if (!w || !w.visible || w.miniaturized || w.attachedSheet || ![windows.allValues containsObject:w]) return nil;
    GHCellView *v = viewOf(w);
    if (!v.cell || v.inLiveResize || [v.cell[@"popup"] boolValue] ||
        [v.cell[@"state"] isEqual:@"covered"] || [v.cell[@"state"] isEqual:@"minimized"]) {
        return nil;
    }
    return v;
}

static GHCellView *focusedOsmoseViewInWindow(NSWindow *w) {
    if (!windows || blocked || suspended || !w || !w.visible || w.miniaturized || w.attachedSheet ||
        ![windows.allValues containsObject:w]) return nil;
    GHCellView *v = viewOf(w);
    return (v && [v canType] && [v hasConfirmedFocus]) ? v : nil;
}

static GHCellView *focusedOsmoseView(void) {
    return focusedOsmoseViewInWindow(NSApp.keyWindow ?: NSApp.mainWindow);
}

void GHAppsSetNote(NSString *note) {
    appsNoteGen++;
    if (!note.length || !windows) {
        [noteCell setNote:nil];
        noteCell = nil;
        return;
    }
    GHCellView *target = frontOsmoseView();
    if (!target && noteCell && noteCell.cell && noteCell.window &&
        [windows.allValues containsObject:noteCell.window] &&
        noteCell.window.visible && !noteCell.window.miniaturized &&
        ![noteCell.cell[@"popup"] boolValue]) target = noteCell;
    if (!target) {
        for (NSWindow *win in windows.allValues) {
            GHCellView *v = viewOf(win);
            if (v.cell && win.visible && !win.miniaturized && ![v.cell[@"popup"] boolValue] &&
                ![v.cell[@"state"] isEqual:@"covered"] && ![v.cell[@"state"] isEqual:@"minimized"]) {
                target = v;
                break;
            }
        }
    }
    if (noteCell && noteCell != target) [noteCell setNote:nil];
    noteCell = target;
    [target setNote:note];
}

static void showLocalNote(NSString *note) {
    GHAppsSetNote(note);
    NSUInteger gen = appsNoteGen;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        if (appsNoteGen == gen) GHAppsSetNote(nil);
    });
}

static BOOL cancelPendingDropsWithReason(GHCellView *origin, NSString *reason) {
    BOOL cancelled = NO;
    if (origin.pendingDrop) {
        [origin clearPendingDrop];
        if (!noteCell) noteCell = origin;
        cancelled = YES;
    }
    for (NSWindow *win in windows.allValues) {
        GHCellView *v = viewOf(win);
        if (v.pendingDrop) {
            [v clearPendingDrop];
            if (!noteCell) noteCell = v;
            cancelled = YES;
        }
    }
    if (cancelled && reason.length) showLocalNote(reason);
    return cancelled;
}

#include "apps_menu.h"

#include "apps_windows.h"

static BOOL sessionHasSheet(void) {
    if (errorSheetOpen) return YES;
    if (waiting.attachedSheet) return YES;
    for (NSWindow *w in windows.allValues) {
        if (w.attachedSheet) return YES;
    }
    return NO;
}

void gh_apps_update(GHScreenUI *ui, const char *json) {
    NSData *data = [NSData dataWithBytes:json length:strlen(json)];
    NSDictionary *msg = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (msg[@"folder"]) {
        machineFolder = msg[@"folder"];
        appPins = ui->view.cb.app_pins;
    }
    // Only what a person chose on the Mac, Open or Show Screen, may activate a background viewer.
    if ([msg[@"activate"] boolValue]) {
        lastFocus = nil;
        if (NSApp.hidden) [NSApp unhide:nil];
        if (!NSApp.active) [NSApp activate];
    }
    if (msg[@"begin"]) {
        readBackingPercent();
        watchVisibility();
        originalIcon = NSApp.applicationIconImage;
        windows = [NSMutableDictionary dictionary];
        covered = [NSMutableDictionary dictionary];
        coveredPids = [NSMutableDictionary dictionary];
        coveredSerials = [NSMutableDictionary dictionary];
        confirmedFocusView = nil;
        physicalModifiers = sentModifiers = 0;
        downKeys = [NSMutableSet set];
        pressedKeys = [NSMutableSet set];
        downButtons = [NSMutableDictionary dictionary];
        installKeyUpMonitor();
        errorSheetOpen = NO;
        errorSheetOwner = nil;
        vmPaused = NO;
        ui->presenter.appTargets = @[];
        connectionNotice = msg[@"notice"];
        refreshStatus();
        [ui->window orderOut:nil];
        if (ui->view.cb.on_visible) ui->view.cb.on_visible(ui->view.cb.ctx, false);
    } else if (msg[@"desktop"]) {
        layingOut = YES;
        if (windows) releaseGuestKeyboard(ui->view.cb);
        // Make the desktop drawable before the presenter can take the last frame again.
        // A cancelled launch can still have the ordinary layer's original picture.
        if (windows && !ui->presenter.pictureLayer.contents) [ui->presenter showMetalLayer];
        for (NSString *key in windows.allKeys) removeWindow(key);
        [hoveredCell clearHovered];
        GHAppsSetNote(nil);
        showStatus(nil);
        if (windows) NSApp.applicationIconImage = originalIcon;
        removeKeyUpMonitor();
        windows = nil;
        layingOut = NO;
        covered = nil;
        coveredPids = nil;
        coveredSerials = nil;
        confirmedFocusView = nil;
        downKeys = nil;
        pressedKeys = nil;
        downButtons = nil;
        blocked = NO;
        suspended = NO;
        vmPaused = NO;
        connectionNotice = nil;
        lastFocus = nil;
        wantedFocus = nil;
        errorSheetOpen = NO;
        errorSheetOwner = nil;
        ui->presenter.appTargets = nil;
        GHScreenCallbacks cb = ui->view.cb;
        if (cb.on_app_targets) cb.on_app_targets(cb.ctx, false);
        [ui->window makeKeyAndOrderFront:nil];
        if (ui->view.cb.on_visible) ui->view.cb.on_visible(ui->view.cb.ctx, true);
    } else if (msg[@"notice"] && windows) {
        connectionNotice = [msg[@"notice"] isKindOfClass:NSString.class] ? msg[@"notice"] : nil;
        BOOL wasSuspended = suspended;
        BOOL wasPaused = vmPaused;
        suspended = [msg[@"suspended"] boolValue];
        if (msg[@"paused"]) updatePausedState([msg[@"paused"] boolValue]);
        if (suspended && !blocked) {
            clearConfirmedFocus();
            for (NSWindow *win in windows.allValues) {
                GHCellView *v = viewOf(win);
                [v clearPendingKeys];
                [v clearPendingDrop];
                [v discardMarked];
            }
            [hoveredCell clearHovered];
            releaseGuestKeyboard(ui->view.cb);
        } else if (!suspended && !blocked) {
            NSWindow *keyWin = keyOsmoseWindow();
            if (keyWin && !keyWin.attachedSheet && !keyWin.miniaturized) {
                GHCellView *keyView = viewOf(keyWin);
                [keyWin makeFirstResponder:keyView];
                if ([keyView canType]) {
                    captureGuestKeyboard(ui->view.cb);
                    if ((wasSuspended || wasPaused) && ![keyView hasConfirmedFocus]) [keyView requestFocus];
                }
            }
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
    } else if ([msg[@"refused"] isKindOfClass:NSString.class] && windows) {
        NSString *kind = msg[@"refused"];
        NSString *key = [msg[@"id"] isKindOfClass:NSString.class] ? msg[@"id"] : nil;
        NSWindow *win = key ? windows[key] : nil;
        GHCellView *view = viewOf(win);
        if ([kind isEqual:@"focus"]) clearConfirmedFocus();
        if (view && [view.cell[@"pid"] isEqual:msg[@"pid"]]) {
            if ([kind isEqual:@"focus"]) {
                [view clearPendingKeys];
                [view clearPendingDrop];
            } else if ([kind isEqual:@"resize"]) {
                [view.resizeTimer invalidate];
                [view fitGuestSize];
            } else if ([kind isEqual:@"minimize"] || [kind isEqual:@"restore"]) {
                BOOL minimized = [view.cell[@"state"] isEqual:@"minimized"];
                view.syncing = YES;
                if (minimized && !win.miniaturized) [win miniaturize:nil];
                else if (!minimized && win.miniaturized) {
                    view.windowsRestored = YES;
                    [win deminiaturize:nil];
                }
                view.syncing = NO;
            }
        }
    } else if ([msg[@"redirected"] isKindOfClass:NSDictionary.class] && windows) {
        clearConfirmedFocus();
        NSDictionary *redir = msg[@"redirected"];
        NSString *from = [redir[@"from"] isKindOfClass:NSString.class] ? redir[@"from"] : nil;
        NSWindow *fromWin = from ? windows[from] : nil;
        GHCellView *fromView = viewOf(fromWin);
        if (fromView && [fromView.cell[@"pid"] isEqual:redir[@"pid"]]) {
            [fromView clearPendingKeys];
            [fromView clearPendingDrop];
        }
        NSString *to = [redir[@"to"] isKindOfClass:NSString.class] ? redir[@"to"] : nil;
        NSWindow *toWin = to ? windows[to] : nil;
        if (toWin && toWin.visible) {
            wantedFocus = toWin;
            if (lastFocus == toWin && !toWin.keyWindow) lastFocus = nil;
            applyFocus();
        }
    }
    if ([msg[@"error"] isKindOfClass:NSString.class]) {
        BOOL inSession = windows != nil;
        if (inSession && sessionHasSheet()) return;
        NSString *key = [msg[@"id"] isKindOfClass:NSString.class] ? msg[@"id"] : nil;
        NSWindow *target = key && inSession ? windows[key] : nil;
        if (target && !target.visible) target = nil;
        NSWindow *fallback = waiting ?: (GHAppWindowFocused() ? NSApp.keyWindow : nil);
        if (!fallback && inSession) {
            for (NSWindow *w in windows.allValues) {
                if (w.visible) { fallback = w; break; }
            }
        }
        NSWindow *owner = inSession ? (target ?: fallback) : ui->window;
        if (!owner || owner.attachedSheet) return;
        NSAlert *alert = [[NSAlert alloc] init];
        alert.messageText = @"Osmose";
        alert.informativeText = msg[@"error"];
        BOOL offerScreen = inSession && [msg[@"show_screen"] boolValue];
        if (offerScreen) {
            [alert addButtonWithTitle:@"OK"];
            [alert addButtonWithTitle:@"Show Screen"];
        }
        if (inSession) {
            errorSheetOpen = YES;
            errorSheetOwner = owner;
        }
        [alert beginSheetModalForWindow:owner completionHandler:^(NSModalResponse response) {
            if (inSession && errorSheetOwner == owner) {
                errorSheetOwner = nil;
                errorSheetOpen = NO;
            }
            if (offerScreen && response == NSAlertSecondButtonReturn) ask(@"command", @"desktop");
        }];
    }
}
