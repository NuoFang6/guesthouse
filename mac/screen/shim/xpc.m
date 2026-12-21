/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
#import "screen_shim.h"

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <Security/Security.h>
#include <stdlib.h>
#include <string.h>

static NSString *const kAgentMachService = @"com.ruxn.guesthouse.agent";

@protocol AgentListener
- (void)event:(NSString *)line;
@end

@protocol AgentService
- (void)request:(NSString *)line reply:(void (^)(NSString *))reply;
- (void)subscribe:(id<AgentListener>)listener;
- (void)frameSyncEventForService:(NSString *)service reply:(void (^)(MTLSharedEventHandle * _Nullable))reply;
@end

@interface GHScreenXPCClient : NSObject <AgentListener>
@property (nonatomic, strong) NSXPCConnection *connection;
@property (nonatomic, assign) gh_screen_xpc_line_cb onLine;
@property (nonatomic, assign) gh_screen_xpc_close_cb onClose;
@property (nonatomic, assign) void *ctx;
@end

@implementation GHScreenXPCClient
- (void)event:(NSString *)line {
    if (self.onLine && line) {
        self.onLine(self.ctx, line.UTF8String);
    }
}
@end

static NSString *peer_requirement(void) {
    SecCodeRef code = NULL;
    NSString *team = nil;
    if (SecCodeCopySelf(kSecCSDefaultFlags, &code) == errSecSuccess && code) {
        SecStaticCodeRef sc = NULL;
        if (SecCodeCopyStaticCode(code, kSecCSDefaultFlags, &sc) == errSecSuccess && sc) {
            CFDictionaryRef info = NULL;
            if (SecCodeCopySigningInformation(sc, kSecCSSigningInformation, &info) == errSecSuccess && info) {
                NSDictionary *dict = (__bridge NSDictionary *)info;
                NSString *t = dict[(__bridge NSString *)kSecCodeInfoTeamIdentifier];
                if ([t isKindOfClass:[NSString class]] && t.length > 0) team = [t copy];
                CFRelease(info);
            }
            CFRelease(sc);
        }
        CFRelease(code);
    }
    NSString *base = @"identifier \"com.ruxn.guesthouse.agent\"";
    if (!team) return base;
    return [NSString stringWithFormat:@"%@ and anchor apple generic and certificate leaf[subject.OU] = \"%@\"", base, team];
}

void *gh_screen_xpc_open(gh_screen_xpc_line_cb on_line, gh_screen_xpc_close_cb on_close, void *ctx) {
    @autoreleasepool {
        GHScreenXPCClient *client = [[GHScreenXPCClient alloc] init];
        client.onLine = on_line;
        client.onClose = on_close;
        client.ctx = ctx;

        NSXPCConnection *conn = [[NSXPCConnection alloc] initWithMachServiceName:kAgentMachService options:0];
        NSXPCInterface *remote = [NSXPCInterface interfaceWithProtocol:@protocol(AgentService)];
        [remote setInterface:[NSXPCInterface interfaceWithProtocol:@protocol(AgentListener)]
                 forSelector:@selector(subscribe:)
               argumentIndex:0
                     ofReply:NO];
        [remote setClasses:[NSSet setWithObject:[MTLSharedEventHandle class]]
               forSelector:@selector(frameSyncEventForService:reply:)
             argumentIndex:0
                   ofReply:YES];

        conn.remoteObjectInterface = remote;
        conn.exportedInterface = [NSXPCInterface interfaceWithProtocol:@protocol(AgentListener)];
        conn.exportedObject = client;
        [conn setCodeSigningRequirement:peer_requirement()];

        __weak GHScreenXPCClient *weakClient = client;
        void (^closed)(void) = ^{
            GHScreenXPCClient *strong = weakClient;
            if (strong && strong.onClose) strong.onClose(strong.ctx);
        };
        conn.invalidationHandler = closed;
        conn.interruptionHandler = closed;
        client.connection = conn;
        [conn resume];

        id<AgentService> svc = [conn remoteObjectProxyWithErrorHandler:^(NSError * _Nonnull err) {
            (void)err;
        }];
        [svc subscribe:client];
        return (__bridge_retained void *)client;
    }
}

void gh_screen_xpc_send(void *raw, const char *line) {
    if (!raw || !line) return;
    @autoreleasepool {
        GHScreenXPCClient *client = (__bridge GHScreenXPCClient *)raw;
        NSString *text = [NSString stringWithUTF8String:line];
        if (!text) return;
        id<AgentService> svc = [client.connection remoteObjectProxyWithErrorHandler:^(NSError * _Nonnull err) {
            (void)err;
        }];
        gh_screen_xpc_line_cb onLine = client.onLine;
        void *ctx = client.ctx;
        [svc request:text reply:^(NSString *answer) {
            if (onLine && answer) onLine(ctx, answer.UTF8String);
        }];
    }
}

void gh_screen_xpc_fetch_sync_event(void *raw, const char *service, gh_screen_xpc_event_cb cb, void *ctx) {
    if (!cb) return;
#ifdef GH_DEVELOPMENT
    const char *disabled = getenv("GUESTHOUSE_NO_FRAME_SYNC_BROKER");
#else
    const char *disabled = NULL;
#endif
    if (!raw || !service || (disabled && strcmp(disabled, "1") == 0)) {
        cb(ctx, NULL);
        return;
    }
    @autoreleasepool {
        GHScreenXPCClient *client = (__bridge GHScreenXPCClient *)raw;
        NSString *svcName = [NSString stringWithUTF8String:service];
        if (!svcName) {
            cb(ctx, NULL);
            return;
        }
        __block BOOL called = NO;
        id<AgentService> proxy = [client.connection remoteObjectProxyWithErrorHandler:^(NSError * _Nonnull err) {
            (void)err;
            if (!called) {
                called = YES;
                cb(ctx, NULL);
            }
        }];
        if (!proxy) {
            cb(ctx, NULL);
            return;
        }
        [proxy frameSyncEventForService:svcName reply:^(MTLSharedEventHandle * _Nullable handle) {
            if (called) return;
            called = YES;
            cb(ctx, handle ? (__bridge_retained void *)handle : NULL);
        }];
    }
}

void gh_screen_xpc_close(void *raw) {
    if (!raw) return;
    @autoreleasepool {
        GHScreenXPCClient *client = (__bridge_transfer GHScreenXPCClient *)raw;
        client.onLine = NULL;
        client.onClose = NULL;
        client.connection.invalidationHandler = nil;
        client.connection.interruptionHandler = nil;
        [client.connection invalidate];
    }
}
