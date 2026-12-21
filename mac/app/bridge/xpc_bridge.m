/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
#import "mac_bridge.h"

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <Security/Security.h>
#import <ServiceManagement/ServiceManagement.h>

static NSString *const kAgentMachService = @"com.ruxn.guesthouse.agent";
static NSString *const kAgentPlistName = @"com.ruxn.guesthouse.agent.plist";

@protocol AgentListener
- (void)event:(NSString *)line;
@end

@protocol AgentService
- (void)request:(NSString *)line reply:(void (^)(NSString *))reply;
- (void)subscribe:(id<AgentListener>)listener;
- (void)frameSyncEventForService:(NSString *)service reply:(void (^)(MTLSharedEventHandle * _Nullable))reply;
@end

@interface GHXPCClient : NSObject <AgentListener>
@property (nonatomic, strong) NSXPCConnection *connection;
@property (nonatomic, assign) gh_xpc_line_cb onLine;
@property (nonatomic, assign) gh_xpc_close_cb onClose;
@property (nonatomic, assign) void *ctx;
@end

@implementation GHXPCClient
- (void)event:(NSString *)line {
    if (self.onLine && line) {
        self.onLine(self.ctx, line.UTF8String);
    }
}
@end

static NSString *xpc_peer_requirement(void) {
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

int gh_mac_agent_checks_out(int32_t pid) {
    // Not a decision about trust (the connection makes that one, by audit token): this asks
    // whether macOS can check this process against the agent's rule at all. It cannot once the
    // process's program file is deleted or replaced, and then no answer of it would arrive.
    NSDictionary *attributes = @{(__bridge NSString *)kSecGuestAttributePid: @(pid)};
    SecCodeRef code = NULL;
    if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes, kSecCSDefaultFlags, &code)
            != errSecSuccess || !code) {
        return 0;
    }
    SecRequirementRef requirement = NULL;
    OSStatus status = SecRequirementCreateWithString((__bridge CFStringRef)xpc_peer_requirement(),
                                                     kSecCSDefaultFlags, &requirement);
    if (status == errSecSuccess && requirement) {
        status = SecCodeCheckValidity(code, kSecCSDefaultFlags, requirement);
        CFRelease(requirement);
    }
    CFRelease(code);
    return status == errSecSuccess;
}

void *gh_mac_xpc_connect(gh_xpc_line_cb on_line, gh_xpc_close_cb on_close, void *ctx) {
    GHXPCClient *client = [[GHXPCClient alloc] init];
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
    [conn setCodeSigningRequirement:xpc_peer_requirement()];

    __weak GHXPCClient *weakClient = client;
    void (^closed)(void) = ^{
        GHXPCClient *strong = weakClient;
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

void gh_mac_xpc_send(void *raw, const char *line) {
    if (!raw || !line) return;
    GHXPCClient *client = (__bridge GHXPCClient *)raw;
    NSString *payload = [NSString stringWithUTF8String:line];
    if (!payload) return;
    id<AgentService> svc = [client.connection remoteObjectProxyWithErrorHandler:^(NSError * _Nonnull err) {
        (void)err;
    }];
    [svc request:payload reply:^(NSString *reply) {
        if (client.onLine && reply) client.onLine(client.ctx, reply.UTF8String);
    }];
}

int32_t gh_mac_xpc_peer_pid(void *raw) {
    if (!raw) return 0;
    GHXPCClient *client = (__bridge GHXPCClient *)raw;
    return (int32_t)client.connection.processIdentifier;
}

void gh_mac_xpc_close(void *raw) {
    if (!raw) return;
    GHXPCClient *client = (__bridge_transfer GHXPCClient *)raw;
    client.onLine = NULL;
    client.onClose = NULL;
    client.connection.invalidationHandler = nil;
    client.connection.interruptionHandler = nil;
    [client.connection invalidate];
}

int gh_mac_sm_register_agent(char *err_buf, int err_cap) {
    SMAppService *svc = [SMAppService agentServiceWithPlistName:kAgentPlistName];
    if (svc.status == SMAppServiceStatusNotRegistered || svc.status == SMAppServiceStatusNotFound) {
        NSError *err = nil;
        if (![svc registerAndReturnError:&err]) {
            if (err_buf && err_cap > 0) {
                strlcpy(err_buf, err.localizedDescription.UTF8String ?: "register failed", (size_t)err_cap);
            }
            return 2;
        }
    }
    if (svc.status == SMAppServiceStatusEnabled) return 0;
    if (svc.status == SMAppServiceStatusRequiresApproval) return 1;
    if (err_buf && err_cap > 0) {
        snprintf(err_buf, (size_t)err_cap, "launchd status %ld", (long)svc.status);
    }
    return 2;
}

bool gh_mac_sm_unregister_agent(char *err_buf, int err_cap) {
    SMAppService *svc = [SMAppService agentServiceWithPlistName:kAgentPlistName];
    NSError *err = nil;
    if (![svc unregisterAndReturnError:&err]) {
        if (err_buf && err_cap > 0) {
            strlcpy(err_buf, err.localizedDescription.UTF8String ?: "unregister failed", (size_t)err_cap);
        }
        return false;
    }
    return true;
}
