/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Run in an empty disposable directory. See ../README.md. */
#include <errno.h>
#include <stdio.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include "fsd-sandbox.h"

#define CHECK(expr) do { \
    if (!(expr)) { \
        fprintf(stderr, "failed: %s (errno %d)\n", #expr, errno); \
        return 1; \
    } \
} while (0)

#define DENIED(expr) do { \
    errno = 0; \
    CHECK((expr) == -1 && (errno == EPERM || errno == EACCES)); \
    printf("denied: %s (errno %d)\n", #expr, errno); \
} while (0)

int main(int argc, char **argv)
{
    bool project = argc == 2 && !strcmp(argv[1], "--project-rw");
    bool writable = project || (argc == 2 && !strcmp(argv[1], "--rw"));
    CHECK(argc == 1 || writable);
    /* Exercise parameter passing with profile syntax in the folder name. */
    const char *name = "Shared, \"Files\" (test)";
    const char *outside = "../Shared, \"Files\" (test)-other";
    CHECK(mkdir(name, 0700) == 0);
    int root = open(name, O_DIRECTORY | O_RDONLY);
    CHECK(root >= 0);
    int file = openat(root, "sample", O_CREAT | O_EXCL | O_WRONLY, 0600);
    CHECK(file >= 0 && write(file, "x", 1) == 1 && close(file) == 0);
    int sibling = openat(root, outside, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(sibling >= 0 && close(sibling) == 0);
    CHECK(symlinkat(outside, root, "link") == 0);

    /* Call the same policy as the service, without any FUSE filtering. */
    char path[PATH_MAX];
    CHECK(sandbox_export(root, writable, project, false, path));
    char byte;
    file = openat(root, "sample", O_RDONLY);
    CHECK(file >= 0 && read(file, &byte, 1) == 1 && byte == 'x');
    CHECK(close(file) == 0);
    puts("read inside export succeeded");
    DENIED(openat(root, outside, O_RDONLY));
    DENIED(openat(root, "link", O_RDONLY));
    struct stat st;
    DENIED(fstatat(root, outside, &st, 0));
    DENIED(openat(root, outside, O_WRONLY));
    DENIED(openat(root, "link", O_WRONLY));
    DENIED(openat(root, "../other", O_CREAT | O_EXCL | O_WRONLY, 0600));
    DENIED(unlinkat(root, outside, 0));
    DENIED(renameat(root, "sample", root, "../other"));
    if (writable) {
        file = openat(root, "sample", O_RDWR);
        CHECK(file >= 0 && pwrite(file, "y", 1, 0) == 1 && !ftruncate(file, 0));
        DENIED(fsetxattr(file, GHFS_QUARANTINE, "x", 1, 0, 0));
        if (project) {
            DENIED(fchmod(file, 0700));
            CHECK(!fsetxattr(file, GHFS_MODE, "x", 1, 0, 0));
            DENIED(fsetxattr(root, GHFS_MODE, "x", 1, 0, 0));
            CHECK(!futimens(file, NULL));
            DENIED(fsetxattr(file, "org.example.test", "x", 1, 0, 0));
            DENIED(fchflags(file, UF_HIDDEN));
            puts("project metadata changes succeeded");
        } else {
            DENIED(fsetxattr(file, GHFS_MODE, "x", 1, 0, 0));
            DENIED(fchmod(file, 0700));
            DENIED(futimens(file, NULL));
        }
        DENIED(fchmod(root, 0755));
        DENIED(futimens(root, NULL));
        DENIED(fchmodat(root, outside, 0700, 0));
        DENIED(utimensat(root, outside, NULL, 0));
        CHECK(!fsync(file) && !close(file));
        CHECK(!mkdirat(root, "dir", 0700));
        file = openat(root, "dir/new", O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(file >= 0 && !close(file));
        CHECK(!renameat(root, "dir/new", root, "sample"));
        CHECK(!unlinkat(root, "dir", AT_REMOVEDIR));
        CHECK(!unlinkat(root, "sample", 0) && !fsync(root));
        puts("write, truncate, create, replace, delete and sync inside export succeeded");
    } else {
        DENIED(openat(root, "sample", O_WRONLY));
        DENIED(openat(root, "new", O_CREAT | O_EXCL | O_WRONLY, 0600));
        DENIED(unlinkat(root, "sample", 0));
    }

    int sock = socket(AF_INET, SOCK_STREAM, 0);
    if (sock >= 0) {
        struct sockaddr_in addr = {
            .sin_family = AF_INET,
            .sin_addr.s_addr = htonl(INADDR_LOOPBACK),
        };
        DENIED(bind(sock, (struct sockaddr *)&addr, sizeof(addr)));
    } else {
        CHECK(errno == EPERM || errno == EACCES);
        puts("denied: TCP socket");
    }
    return 0;
}
