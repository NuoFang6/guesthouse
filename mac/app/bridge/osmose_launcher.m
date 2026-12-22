/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
// A standalone, fixed executable. No paths, commands or document handlers from the bundle.
#import <AppKit/AppKit.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

static BOOL validID(id text) {
    NSCharacterSet *hex = [NSCharacterSet characterSetWithCharactersInString:@"0123456789abcdef"];
    return [text isKindOfClass:NSString.class] && [text length] == 32 &&
        [text rangeOfCharacterFromSet:hex.invertedSet].location == NSNotFound;
}

static void problem(NSString *message, BOOL obsolete) {
    [NSApplication sharedApplication];
    [NSApp activate];
    NSAlert *alert = [NSAlert new];
    alert.messageText = @"Guesthouse Osmose";
    alert.informativeText = message;
    [alert addButtonWithTitle:obsolete ? @"Keep" : @"OK"];
    if (obsolete) [alert addButtonWithTitle:@"Move Shortcut to Trash"];
    if ([alert runModal] == NSAlertSecondButtonReturn && obsolete) {
        NSURL *url = NSBundle.mainBundle.bundleURL;
        if (![NSFileManager.defaultManager trashItemAtURL:url resultingItemURL:nil error:nil])
            problem(@"Could not move this shortcut to the Trash.", NO);
    }
}

// A stale copy can remain after a machine was moved in Finder. This is a
// courtesy check only. Guesthouse always checks the library and the opt-in.
static BOOL machinePresent(NSString *support, NSString *receipt) {
    NSString *path = [support stringByAppendingPathComponent:receipt];
    int fd = open(path.fileSystemRepresentation, O_RDONLY | O_NONBLOCK | O_NOFOLLOW);
    if (fd < 0) return errno != ENOENT;
    struct stat st;
    if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size > 512 * 1024) {
        close(fd);
        return YES;
    }
    NSMutableData *data = [NSMutableData dataWithLength:(NSUInteger)st.st_size];
    ssize_t n = read(fd, data.mutableBytes, data.length);
    close(fd);
    if (n != st.st_size) return YES;
    id info = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (![info isKindOfClass:NSDictionary.class]) return YES;
    NSString *name = info[@"machine"];
    if (![name isKindOfClass:NSString.class] || !name.length || [name containsString:@"/"] ||
        [name isEqual:@"."] || [name isEqual:@".."]) return YES;
    NSString *folder = [[support stringByAppendingPathComponent:@"Machines"] stringByAppendingPathComponent:name];
    if (lstat(folder.fileSystemRepresentation, &st)) return errno != ENOENT;
    return [info[@"inode"] isEqual:@(st.st_ino)];
}

// Same one-line handoff as instance.rs. Do not start a second GUI just to
// forward two ids. A test library can only reach its own running instance.
static BOOL forward(NSString *support, NSString *ids) {
    NSString *path = [support stringByAppendingPathComponent:@"Run/app.sock"];
    struct sockaddr_un addr = {.sun_family = AF_UNIX, .sun_len = sizeof addr};
    if (strlcpy(addr.sun_path, path.fileSystemRepresentation, sizeof addr.sun_path) >= sizeof addr.sun_path)
        return NO;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return NO;
    int yes = 1;
    NSData *request = [[NSString stringWithFormat:@"osmose:%@\n", ids] dataUsingEncoding:NSUTF8StringEncoding];
    BOOL sent = fcntl(fd, F_SETFL, O_NONBLOCK) == 0 &&
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, sizeof yes) == 0 &&
        connect(fd, (struct sockaddr *)&addr, sizeof addr) == 0 &&
        send(fd, request.bytes, request.length, 0) == (ssize_t)request.length;
    close(fd);
    return sent;
}

int main(void) {
    @autoreleasepool {
        NSDictionary *info = NSBundle.mainBundle.infoDictionary;
        NSString *machine = info[@"GHMachine"], *program = info[@"GHProgram"];
        if (!validID(machine) || !validID(program)) {
            problem(@"Invalid shortcut. Add the program again in Guesthouse.", NO);
            return 1;
        }
        // A copy in another folder can outlive its machine. Only the user can trash it.
        NSString *receipt = [NSString stringWithFormat:@"osmose-%@.json", machine];
        NSString *custom = NSProcessInfo.processInfo.environment[@"GUESTHOUSE_SUPPORT_DIR"];
        // An isolated library keeps Applications inside its own support folder.
        // Never pass that path to a fresh copy of the app.
        NSString *guesthouse = NSBundle.mainBundle.bundlePath.stringByDeletingLastPathComponent.stringByDeletingLastPathComponent;
        NSString *applications = guesthouse.stringByDeletingLastPathComponent;
        NSString *root = applications.stringByDeletingLastPathComponent;
        if (!custom && [guesthouse.lastPathComponent isEqual:@"Guesthouse"] &&
            [applications.lastPathComponent isEqual:@"Applications"] && ![root isEqual:NSHomeDirectory()] &&
            [NSFileManager.defaultManager fileExistsAtPath:[root stringByAppendingPathComponent:receipt]])
            custom = root;
        NSString *support = custom ?:
            [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Application Support/Guesthouse"];
        if (!machinePresent(support, receipt)) {
            problem(@"This machine or its Osmose shortcuts are no longer in Guesthouse.", YES);
            return 1;
        }
        NSString *ids = [NSString stringWithFormat:@"%@:%@", machine, program];
        if (forward(support, ids)) return 0;
        if (custom) {
            problem(@"Open Guesthouse with this test library first.", NO);
            return 1;
        }
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        NSURL *url = [workspace URLForApplicationWithBundleIdentifier:@"com.ruxn.guesthouse"];
        if (!url) {
            problem(@"Open Guesthouse once on this Mac, then try again.", NO);
            return 1;
        }
        NSWorkspaceOpenConfiguration *config = NSWorkspaceOpenConfiguration.configuration;
        // A fresh process hands the request to the existing single-instance socket, if any.
        config.createsNewApplicationInstance = YES;
        config.arguments = @[@"--osmose", ids];
        [workspace openApplicationAtURL:url configuration:config
                     completionHandler:^(NSRunningApplication *app, NSError *error) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (!app || error) problem(@"Could not open Guesthouse.", NO);
                exit(app && !error ? 0 : 1);
            });
        }];
        [NSRunLoop.mainRunLoop run];
    }
    return 1;
}
