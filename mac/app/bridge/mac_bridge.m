/* SPDX-License-Identifier: GPL-2.0-or-later */
#import "mac_bridge.h"

#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <Security/Security.h>
#import <UserNotifications/UserNotifications.h>
#import <dlfcn.h>

#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

static void copy_cstr(NSString *str, char *buf, int cap) {
    if (!buf || cap <= 0) return;
    const char *utf8 = str ? str.UTF8String : "";
    if (!utf8) utf8 = "";
    strlcpy(buf, utf8, (size_t)cap);
}

static char *dup_cstr(NSString *str) {
    if (!str) return NULL;
    const char *utf8 = str.UTF8String;
    return utf8 ? strdup(utf8) : NULL;
}

static NSString *signing_team(void) {
    SecCodeRef code = NULL;
    if (SecCodeCopySelf(kSecCSDefaultFlags, &code) != errSecSuccess || !code) return nil;
    SecStaticCodeRef staticCode = NULL;
    OSStatus rc = SecCodeCopyStaticCode(code, kSecCSDefaultFlags, &staticCode);
    CFRelease(code);
    if (rc != errSecSuccess || !staticCode) return nil;
    CFDictionaryRef info = NULL;
    rc = SecCodeCopySigningInformation(staticCode, kSecCSSigningInformation, &info);
    CFRelease(staticCode);
    if (rc != errSecSuccess || !info) return nil;
    NSDictionary *dict = (__bridge NSDictionary *)info;
    NSString *team = dict[(__bridge NSString *)kSecCodeInfoTeamIdentifier];
    NSString *result = [team isKindOfClass:[NSString class]] ? [team copy] : nil;
    CFRelease(info);
    return result;
}

bool gh_mac_is_signed_build(void) {
    static BOOL cached = NO;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSString *team = signing_team();
        cached = (team.length > 0);
    });
    return cached;
}

void gh_mac_bundle_info(char *version_buf, int version_cap,
                        char *build_buf, int build_cap,
                        char *bundle_buf, int bundle_cap,
                        char *exe_buf, int exe_cap) {
    NSDictionary *info = NSBundle.mainBundle.infoDictionary;
    copy_cstr(info[@"CFBundleShortVersionString"] ?: @"0", version_buf, version_cap);
    copy_cstr(info[@"CFBundleVersion"] ?: @"0", build_buf, build_cap);
    copy_cstr(NSBundle.mainBundle.bundleURL.path ?: @"", bundle_buf, bundle_cap);
    copy_cstr(NSBundle.mainBundle.executableURL.path ?: @"", exe_buf, exe_cap);
}

bool gh_mac_launched_as_login_item(void) {
    NSAppleEventDescriptor *evt = NSAppleEventManager.sharedAppleEventManager.currentAppleEvent;
    if (!evt) return false;
    NSAppleEventDescriptor *prop = [evt paramDescriptorForKeyword:keyAEPropData];
    return prop && prop.enumCodeValue == keyAELaunchedAsLogInItem;
}

static NSMutableDictionary *keychain_query(const char *service, const char *account) {
    return [@{
        (__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
        (__bridge id)kSecAttrService: [NSString stringWithUTF8String:service],
        (__bridge id)kSecAttrAccount: [NSString stringWithUTF8String:account],
    } mutableCopy];
}

bool gh_mac_keychain_save(const char *service, const char *account, const char *label, const char *password) {
    if (!service || !account || !password) return false;
    SecItemDelete((__bridge CFDictionaryRef)keychain_query(service, account));
    NSMutableDictionary *item = keychain_query(service, account);
    item[(__bridge id)kSecValueData] = [[NSString stringWithUTF8String:password] dataUsingEncoding:NSUTF8StringEncoding];
    if (label) item[(__bridge id)kSecAttrLabel] = [NSString stringWithUTF8String:label];
    item[(__bridge id)kSecAttrAccessible] = (__bridge id)kSecAttrAccessibleWhenUnlockedThisDeviceOnly;
    return SecItemAdd((__bridge CFDictionaryRef)item, NULL) == errSecSuccess;
}

char *gh_mac_keychain_read(const char *service, const char *account) {
    if (!service || !account) return NULL;
    NSMutableDictionary *item = keychain_query(service, account);
    item[(__bridge id)kSecReturnData] = @YES;
    item[(__bridge id)kSecMatchLimit] = (__bridge id)kSecMatchLimitOne;
    CFTypeRef found = NULL;
    if (SecItemCopyMatching((__bridge CFDictionaryRef)item, &found) != errSecSuccess || !found) return NULL;
    NSData *data = (__bridge_transfer NSData *)found;
    return dup_cstr([[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding]);
}

void gh_mac_keychain_delete(const char *service, const char *account) {
    if (!service || !account) return;
    SecItemDelete((__bridge CFDictionaryRef)keychain_query(service, account));
}

static NSUserDefaults *defaults_for(const char *suite) {
    if (!suite || !*suite) return NSUserDefaults.standardUserDefaults;
    NSString *name = [NSString stringWithUTF8String:suite];
    if ([name isEqualToString:NSBundle.mainBundle.bundleIdentifier]) {
        return NSUserDefaults.standardUserDefaults;
    }
    return [[NSUserDefaults alloc] initWithSuiteName:name] ?: NSUserDefaults.standardUserDefaults;
}

bool gh_mac_defaults_get_bool(const char *suite, const char *key, bool fallback) {
    if (!key) return fallback;
    NSUserDefaults *ud = defaults_for(suite);
    id obj = [ud objectForKey:[NSString stringWithUTF8String:key]];
    return [obj isKindOfClass:[NSNumber class]] ? [obj boolValue] : fallback;
}

void gh_mac_defaults_set_bool(const char *suite, const char *key, bool value) {
    if (!key) return;
    [defaults_for(suite) setBool:value forKey:[NSString stringWithUTF8String:key]];
}

char *gh_mac_defaults_get_string(const char *suite, const char *key) {
    if (!key) return NULL;
    return dup_cstr([defaults_for(suite) stringForKey:[NSString stringWithUTF8String:key]]);
}

void gh_mac_defaults_set_string(const char *suite, const char *key, const char *value) {
    if (!key) return;
    NSUserDefaults *ud = defaults_for(suite);
    NSString *k = [NSString stringWithUTF8String:key];
    if (value) [ud setObject:[NSString stringWithUTF8String:value] forKey:k];
    else [ud removeObjectForKey:k];
}

int64_t gh_mac_defaults_get_int(const char *suite, const char *key, int64_t fallback) {
    if (!key) return fallback;
    NSUserDefaults *ud = defaults_for(suite);
    id obj = [ud objectForKey:[NSString stringWithUTF8String:key]];
    return [obj isKindOfClass:[NSNumber class]] ? [obj longLongValue] : fallback;
}

void gh_mac_defaults_set_int(const char *suite, const char *key, int64_t value) {
    if (!key) return;
    [defaults_for(suite) setInteger:(NSInteger)value forKey:[NSString stringWithUTF8String:key]];
}

char *gh_mac_defaults_get_string_array(const char *suite, const char *key) {
    if (!key) return NULL;
    NSArray *arr = [defaults_for(suite) stringArrayForKey:[NSString stringWithUTF8String:key]];
    if (!arr) return strdup("[]");
    NSData *data = [NSJSONSerialization dataWithJSONObject:arr options:0 error:nil];
    if (!data) return strdup("[]");
    NSString *json = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    return dup_cstr(json ?: @"[]");
}

void gh_mac_defaults_set_string_array(const char *suite, const char *key, const char *json_array) {
    if (!key) return;
    NSUserDefaults *ud = defaults_for(suite);
    NSString *k = [NSString stringWithUTF8String:key];
    if (!json_array) {
        [ud removeObjectForKey:k];
        return;
    }
    NSData *data = [[NSString stringWithUTF8String:json_array] dataUsingEncoding:NSUTF8StringEncoding];
    id obj = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
    if ([obj isKindOfClass:[NSArray class]]) {
        [ud setObject:obj forKey:k];
    }
}

bool gh_mac_metal_gpu_info(char *name_buf, int name_cap, uint64_t *budget_out, uint64_t *alloc_out) {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) return false;
    copy_cstr(dev.name, name_buf, name_cap);
    if (budget_out) *budget_out = (uint64_t)dev.recommendedMaxWorkingSetSize;
    if (alloc_out) *alloc_out = (uint64_t)dev.currentAllocatedSize;
    return true;
}

char *gh_mac_screen_names(void) {
    __block NSArray<NSString *> *names = @[];
    void (^collect)(void) = ^{
        NSMutableArray<NSString *> *arr = [NSMutableArray array];
        for (NSScreen *s in NSScreen.screens) {
            NSString *n = s.localizedName;
            if (n.length > 0) [arr addObject:n];
        }
        names = arr;
    };
    if (NSThread.isMainThread) {
        collect();
    } else {
        dispatch_sync(dispatch_get_main_queue(), collect);
    }
    NSData *data = [NSJSONSerialization dataWithJSONObject:names options:0 error:nil];
    if (!data) return strdup("[]");
    NSString *json = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    return dup_cstr(json ?: @"[]");
}

void gh_mac_show_in_finder(const char *path) {
    if (!path) return;
    NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
    dispatch_async(dispatch_get_main_queue(), ^{
        [NSWorkspace.sharedWorkspace activateFileViewerSelectingURLs:@[url]];
    });
}

bool gh_mac_move_to_trash(const char *path) {
    if (!path) return false;
    NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
    return [NSFileManager.defaultManager trashItemAtURL:url resultingItemURL:nil error:nil];
}

void gh_mac_open_url(const char *url) {
    if (!url) return;
    NSURL *parsed = [NSURL URLWithString:[NSString stringWithUTF8String:url]];
    if (!parsed) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        [NSWorkspace.sharedWorkspace openURL:parsed];
    });
}

void gh_mac_activate_app(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
    });
}

bool gh_mac_activate_pid(int pid) {
    if (pid <= 1) return false;
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:(pid_t)pid];
    if (!app) return false;
    return [app activateWithOptions:0];
}

typedef int (*GH_CGSConnectionFn)(void);
typedef int (*GH_CGSSetBlurFn)(int cid, NSInteger wid, int radius);

static int g_blur_radius = 52;

static bool apply_window_blur_now(int blur_radius) {
    GH_CGSConnectionFn cgsMain = (GH_CGSConnectionFn)dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
    GH_CGSSetBlurFn cgsBlur = (GH_CGSSetBlurFn)dlsym(RTLD_DEFAULT, "CGSSetWindowBackgroundBlurRadius");
    bool applied = false;
    for (NSWindow *win in NSApp.windows) {
        NSView *cv = win.contentView;
        if (!cv) continue;
        for (NSView *sub in cv.subviews) {
            if ([NSStringFromClass(sub.class) isEqualToString:@"BlurredView"] ||
                [sub.identifier isEqualToString:@"gh_native_blur_view"]) {
                sub.hidden = YES;
            }
        }
        if (win.windowNumber > 0 && cgsMain && cgsBlur) {
            cgsBlur(cgsMain(), win.windowNumber, blur_radius);
            [win invalidateShadow];
            applied = true;
        }
    }
    return applied;
}

static void schedule_blur_retry(int attempts_left) {
    if (apply_window_blur_now(g_blur_radius) || attempts_left <= 0) {
        return;
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(80 * NSEC_PER_MSEC)), dispatch_get_main_queue(), ^{
        schedule_blur_retry(attempts_left - 1);
    });
}

void gh_mac_set_window_blur(int blur_radius) {
    void (^apply)(void) = ^{
        g_blur_radius = blur_radius;
        schedule_blur_retry(25);
    };
    if (NSThread.isMainThread) {
        apply();
    } else {
        dispatch_async(dispatch_get_main_queue(), apply);
    }
}

// The event loop is off the main thread. Observe AppKit there on its own queue,
// without making a tick wait for the UI (which joins the loop on quit).
bool gh_mac_window_visible(void) {
    static atomic_bool visible = true;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        dispatch_async(dispatch_get_main_queue(), ^{
            void (^update)(NSNotification *) = ^(NSNotification *note) {
                (void)note;
                atomic_store(&visible, (NSApp.occlusionState & NSApplicationOcclusionStateVisible) != 0);
            };
            [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidChangeOcclusionStateNotification
                                                            object:NSApp queue:nil usingBlock:update];
            update(nil);
        });
    });
    return atomic_load(&visible);
}

void gh_mac_request_redraw(void) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(25 * NSEC_PER_MSEC)), dispatch_get_main_queue(), ^{
        apply_window_blur_now(g_blur_radius);
        for (NSWindow *win in NSApp.windows) {
            if ((win.occlusionState & NSWindowOcclusionStateVisible) != 0) {
                continue;
            }
            NSView *cv = win.contentView;
            if (!cv) continue;
            [cv setNeedsDisplay:YES];
            if (cv.layer) [cv.layer setNeedsDisplay];
            for (NSView *sub in cv.subviews) {
                [sub setNeedsDisplay:YES];
                if (sub.layer) [sub.layer setNeedsDisplay];
            }
            [win displayIfNeeded];
        }
    });
}

void gh_mac_notify(const char *identifier, const char *title, const char *body) {
    if (![NSBundle.mainBundle.bundleURL.pathExtension isEqualToString:@"app"] || !NSBundle.mainBundle.bundleIdentifier) {
        return;
    }
    NSString *nid = [NSString stringWithUTF8String:identifier ?: "notice"];
    NSString *ntitle = [NSString stringWithUTF8String:title ?: ""];
    NSString *nbody = [NSString stringWithUTF8String:body ?: ""];
    dispatch_async(dispatch_get_main_queue(), ^{
        UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
        [center requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                              completionHandler:^(BOOL granted, NSError * _Nullable err) {
            (void)err;
            if (!granted) return;
            UNMutableNotificationContent *content = [[UNMutableNotificationContent alloc] init];
            content.title = ntitle;
            content.body = nbody;
            content.sound = UNNotificationSound.defaultSound;
            UNNotificationRequest *req = [UNNotificationRequest requestWithIdentifier:nid content:content trigger:nil];
            [center addNotificationRequest:req withCompletionHandler:nil];
        }];
    });
}

int gh_mac_quit_confirm(int running_count) {
    if (running_count <= 0) return 1;
    __block int result = 0;
    void (^ask)(void) = ^{
        NSAlert *alert = [[NSAlert alloc] init];
        alert.messageText = running_count == 1
            ? @"A machine is still running."
            : [NSString stringWithFormat:@"%d machines are still running.", running_count];
        alert.informativeText = @"They can keep running without the app, and the app will find them again when it opens.";
        [alert addButtonWithTitle:@"Keep Running"];
        [alert addButtonWithTitle:@"Shut Down All"];
        [alert addButtonWithTitle:@"Cancel"];
        alert.showsSuppressionButton = YES;
        alert.suppressionButton.title = @"Don't ask again";
        NSModalResponse resp = [alert runModal];
        BOOL remember = alert.suppressionButton.state == NSControlStateValueOn;
        if (resp == NSAlertFirstButtonReturn) result = remember ? 3 : 1;
        else if (resp == NSAlertSecondButtonReturn) result = remember ? 4 : 2;
        else result = 0;
    };
    if (NSThread.isMainThread) ask();
    else dispatch_sync(dispatch_get_main_queue(), ask);
    return result;
}

@interface GHMenuActionTarget : NSObject
@property (nonatomic, assign) void (*callback)(void *, const char *, const char *);
@property (nonatomic, assign) void *ctx;
@end

@implementation GHMenuActionTarget
- (void)handleAction:(NSMenuItem *)sender {
    NSArray<NSString *> *parts = [sender.representedObject isKindOfClass:[NSArray class]] ? sender.representedObject : nil;
    if (!self.callback || parts.count < 2) return;
    self.callback(self.ctx, parts[0].UTF8String, parts[1].UTF8String);
}
@end

static NSStatusItem *g_status_item = nil;
static GHMenuActionTarget *g_menu_target = nil;

void gh_mac_set_menu_bar_items(bool show, const char *json_items,
                               void (*on_action)(void *ctx, const char *kind, const char *id),
                               void *ctx) {
    NSString *json = json_items ? [NSString stringWithUTF8String:json_items] : @"[]";
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!show) {
            if (g_status_item) {
                [NSStatusBar.systemStatusBar removeStatusItem:g_status_item];
                g_status_item = nil;
            }
            return;
        }
        if (!g_menu_target) g_menu_target = [[GHMenuActionTarget alloc] init];
        g_menu_target.callback = on_action;
        g_menu_target.ctx = ctx;

        if (!g_status_item) {
            g_status_item = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
            NSImage *icon = [NSImage imageNamed:@"MenuBarIcon"];
            if (icon) {
                icon.template = YES;
                g_status_item.button.image = icon;
            } else {
                g_status_item.button.title = @"GH";
            }
        }
        NSMenu *menu = [[NSMenu alloc] init];
        NSArray *items = [NSJSONSerialization JSONObjectWithData:[json dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil];
        if ([items isKindOfClass:[NSArray class]]) {
            for (NSDictionary *entry in items) {
                NSString *idStr = entry[@"id"] ?: @"";
                NSString *name = entry[@"name"] ?: idStr;
                NSString *state = entry[@"state"] ?: @"running";
                NSMenuItem *hdr = [[NSMenuItem alloc] initWithTitle:[NSString stringWithFormat:@"%@ (%@)", name, state] action:nil keyEquivalent:@""];
                hdr.enabled = NO;
                [menu addItem:hdr];

                NSMenuItem *openItem = [[NSMenuItem alloc] initWithTitle:@"Open Screen" action:@selector(handleAction:) keyEquivalent:@""];
                openItem.target = g_menu_target;
                openItem.representedObject = @[@"screen", idStr];
                [menu addItem:openItem];

                NSMenuItem *stopItem = [[NSMenuItem alloc] initWithTitle:@"Shut Down" action:@selector(handleAction:) keyEquivalent:@""];
                stopItem.target = g_menu_target;
                stopItem.representedObject = @[@"stop", idStr];
                [menu addItem:stopItem];
                [menu addItem:[NSMenuItem separatorItem]];
            }
        }
        NSMenuItem *showApp = [[NSMenuItem alloc] initWithTitle:@"Show Guesthouse" action:@selector(handleAction:) keyEquivalent:@""];
        showApp.target = g_menu_target;
        showApp.representedObject = @[@"show", @""];
        [menu addItem:showApp];
        g_status_item.menu = menu;
    });
}

void gh_mac_free(char *ptr) {
    free(ptr);
}
