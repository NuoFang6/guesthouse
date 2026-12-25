/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#ifndef GH_SCREEN_OBJC_H
#define GH_SCREEN_OBJC_H

#import "screen_shim.h"

#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import "fast_input.h"

NS_ASSUME_NONNULL_BEGIN

// Guest copies may be sent explicitly, but are never automatically offered to another machine.
#define GHGuestCopyType @"com.ruxn.guesthouse.guest-copy"
BOOL GHShareableBoard(NSPasteboard *board);
NSArray<NSURL *> *GHDroppedFileURLsFromPasteboard(NSPasteboard *board);
NSArray<NSURL *> *GHDroppedFileURLs(id<NSDraggingInfo> sender);
void gh_screen_test_record_drop(void * _Nullable ctx, const char * _Nullable json);
BOOL GHClipboardShortcut(NSEventModifierFlags flags, NSString *key);
void GHSendClipboard(NSWindow *window, GHScreenCallbacks cb);

#ifdef GH_TEST_FULL_DRAG
NSPasteboard *GHSessionBoard(void);
void GHTestAttach(GHScreenUI *ui);
void GHTestMessage(NSString *text);
#else
static inline NSPasteboard *GHSessionBoard(void) { return NSPasteboard.generalPasteboard; }
#endif

@interface GHAppTarget : NSObject
@property(nonatomic,strong) CAMetalLayer *layer;
@property(nonatomic) CGRect crop;
@property(nonatomic) CGSize screen;
@end

@interface GHMetalPresenter : NSObject
@property (atomic, copy, nullable) NSArray<GHAppTarget *> *appTargets;
+ (void)configureMetalLayer:(CAMetalLayer *)layer device:(id<MTLDevice>)device format:(GHPixelFormat)fmt;
@property (nonatomic, strong, nullable) CAMetalLayer *metalLayer;
@property (nonatomic, strong) CALayer *pictureLayer;
@property (atomic, strong, nullable) id<MTLSharedEvent> sharedEvent;
@property (nonatomic, copy, nullable) void (^onDisplayStateChanged)(void);
- (nullable instancetype)initWithParentLayer:(nullable CALayer *)parentLayer;
- (GHPixelFormat)updateSlotsGeneration:(uint32_t)gen width:(uint32_t)w height:(uint32_t)h count:(uint32_t)cnt surfaces:(IOSurfaceRef const _Nonnull * _Nullable)surfaces;
- (void)clearSlots;
- (BOOL)presentLayerSurface:(nullable IOSurfaceRef)surface format:(GHPixelFormat)fmt;
- (void)showMetalLayer;
- (BOOL)presentMetalSlot:(uint32_t)slot
              generation:(uint32_t)gen
               waitValue:(uint64_t)waitValue
            missingEvent:(bool *)missingEvent
                hostTime:(uint64_t)hostTime
             onCompleted:(void (* _Nullable)(void * _Nullable, uint32_t, uint32_t))onCompleted
             onPresented:(const GHScreenPresented * _Nullable)onPresented
                   cbCtx:(void * _Nullable)cbCtx;
- (void)setMetalCursorEnabled:(BOOL)enabled;
- (BOOL)metalCursorEnabled;
- (void)updateCursorGlyphWidth:(uint32_t)w height:(uint32_t)h hotX:(uint32_t)hx hotY:(uint32_t)hy bgra:(const uint8_t * _Nullable)pixels bytes:(size_t)len;
- (void)updateCursorPositionX:(int32_t)x y:(int32_t)y shown:(BOOL)shown;
- (void)clear;
@end

void GHToggleFullscreen(NSWindow *window, NSString * _Nullable monitor);

@interface GHResourceCard : NSGlassEffectView
@property (nonatomic) CGFloat topInset;
- (instancetype)initWithClose:(void (^)(void))close;
- (void)layoutInScreen;
- (void)setReadings:(NSArray<NSString *> *)values fps:(int)fps;
@end

@interface GHPillView : NSGlassEffectView
@property (nonatomic, strong) NSUserDefaults *preferences;
- (void)toggleFullscreen;
@property (nonatomic, assign) GHScreenCallbacks cb;
- (instancetype)initWithTitle:(nullable NSString *)title callbacks:(GHScreenCallbacks)cb;
- (void)setMachineTitle:(nullable NSString *)title;
- (void)setCaptureCaptured:(BOOL)captured pointerTaken:(BOOL)pointerTaken systemName:(nullable NSString *)sys;
- (void)setHasInput:(BOOL)hasInput pointerTaken:(BOOL)pointerTaken running:(BOOL)running statsOn:(BOOL)statsOn sound:(BOOL)sound;
- (void)updateSendKeyTitles:(nullable NSArray<NSString *> *)titles;
- (void)setFullscreen:(BOOL)fullscreen;
- (void)dismiss;
- (void)installPanelsInView:(NSView *)view;
- (void)layoutPanels;
- (void)setMediaCamera:(BOOL)camera enabled:(BOOL)enabled pending:(BOOL)pending notice:(nullable NSString *)notice;
- (void)setOutputLevel:(int)level muted:(BOOL)muted notice:(nullable NSString *)notice;
- (void)setReadings:(NSArray<NSString *> *)values fps:(int)fps;
- (void)updatePointer:(NSPoint)point inside:(BOOL)inside pointerLocked:(BOOL)locked;
- (BOOL)containsWindowPoint:(NSPoint)viewPt;
- (void)invalidateTimers;
@end

NSMenu * _Nullable GHAppsDockMenu(void);
NSMenu *GHAppsBuildMainMenu(void);
BOOL GHAppsActive(void);
BOOL GHAppWindowFocused(void);
@class GHScreenView;
void GHAppsSetCursorHost(GHScreenView * _Nullable view);
void GHAppsSetNote(NSString * _Nullable note);
void GHAppsApplicationActiveChanged(BOOL active, GHScreenCallbacks cb);
@interface GHAppDelegate : NSObject <NSApplicationDelegate>
@property (nonatomic, assign) double quitAfterSecs;
@property (nonatomic, assign, nullable) void (*onReady)(void * _Nullable);
@property (nonatomic, assign, nullable) void *readyCtx;
@property (nonatomic, assign, nullable) void (*onWillTerminate)(void * _Nullable);
@property (nonatomic, assign, nullable) void *termCtx;
@end

@interface GHScreenView : NSView
@property (nonatomic, assign) GHScreenCallbacks cb;
@property (nonatomic, strong) GHMetalPresenter *presenter;
@property (nonatomic, strong) GHPillView *pillView;
@property (nonatomic, strong, nullable) CADisplayLink *displayLink;
@property (nonatomic, strong) NSMutableArray<id> *windowObservers;
@property (nonatomic, strong, nullable) id motionMonitor;
@property (nonatomic, strong, nullable) GHFastInput *fastInput;
@property (nonatomic, assign) BOOL captured;
@property (nonatomic, assign) BOOL pointerTaken;
@property (nonatomic, assign) BOOL isFullscreen;
@property (nonatomic, assign) int cursorAppearance;
@property (nonatomic, strong, nullable) NSCursor *cachedGuestCursor;
@property (nonatomic, strong) NSCursor *hiddenCursor;
@property (nonatomic, assign) uint32_t cursorKeyW, cursorKeyH, cursorKeyHx, cursorKeyHy;
@property (nonatomic, assign) double cursorKeyScale;
@property (nonatomic, strong, nullable) NSData *cursorKeyData;
@property (nonatomic, strong) NSView *emptyOverlay;
@property (nonatomic, strong) NSTextField *emptyLabel;
@property (nonatomic, strong) NSButton *emptyActionBtn;
@property (nonatomic, assign) int emptyActionKind;
@property (nonatomic, strong) NSView *statsPill;
@property (nonatomic, strong) NSTextField *statsLabel;
@property (nonatomic, strong) NSView *notePill;
@property (nonatomic, strong) NSTextField *noteLabel;
@property (nonatomic, strong) NSView *viewerPill;
@property (nonatomic, strong) NSTextField *viewerLabel;
- (instancetype)initWithTitle:(nullable NSString *)title callbacks:(GHScreenCallbacks)cb;
- (void)refreshDirectDisplaySnapshot;
- (void)invalidateWindowResources;
- (void)readDirectDisplayStateForPictureWidth:(uint32_t)picW height:(uint32_t)picH outState:(GHDirectDisplayState *)outState;
@end

struct GHScreenUI {
    GHScreenView * _Nullable view;
    NSWindow * _Nullable window;
    GHMetalPresenter * _Nullable presenter;
};

NS_ASSUME_NONNULL_END

#endif
