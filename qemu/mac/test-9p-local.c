// SPDX-License-Identifier: GPL-2.0-or-later
// Build with the patched 9p-local.c include path and its QEMU compilation flags.
// Link 9p-util-darwin.c, libqemuutil and GLib with -Wl,-dead_strip. No VM needed.
// Omit the QOM constructor from a scratch copy of the utility archive first
// (ar -d libtestutil.a util_thread-context.c.o).
#include "9p-local.c"
#ifdef NDEBUG
#error Build this test with assertions enabled
#endif

static void check_file(const char *name, bool marked)
{
    struct stat st, parent;
    char mark[64] = {0};
    assert(lstat(name, &st) == 0 && S_ISREG(st.st_mode));
    assert(!stat(".", &parent) && st.st_uid == getuid() && st.st_gid == parent.st_gid);
    assert((st.st_mode & 07777) == 0600 && st.st_nlink == 1);
    ssize_t len = getxattr(name, "com.apple.quarantine", mark, sizeof(mark), 0, 0);
    if (marked) {
        assert(len > 0 && !strncmp(mark, "0083;", 5) && strstr(mark, ";Guesthouse;"));
    } else {
        assert(len == -1 && errno == ENOATTR);
    }
}

int main(void)
{
    char scratch[] = "share-9p.XXXXXX";
    assert(mkdtemp(scratch) && chdir(scratch) == 0);
    LocalData data = { .mountfd = open(".", O_RDONLY | O_DIRECTORY) };
    assert(data.mountfd >= 0);
    FsContext ctx = { .private = &data, .export_flags = V9FS_SM_MAPPED,
                      .fmode = 0600, .dmode = 0700 };
    char dot[] = ".", mac[] = "mac", legacy[] = "legacy", tool[] = "tool", alias[] = "alias";
    V9fsPath root = { .data = dot }, old = { .data = legacy }, host = { .data = mac };
    V9fsPath file = { .data = tool }, link = { .data = alias };
    V9fsFidOpenState fid;
    struct stat st;
    char buf[64] = {0};
    umask(0077);

    int fd = open(mac, O_WRONLY | O_CREAT | O_EXCL, 0700);
    assert(fd >= 0 && write(fd, "Mac", 3) == 3 && close(fd) == 0);
    assert(symlink(mac, legacy) == 0);
    assert(local_lstat(&ctx, &old, &st) == 0 && S_ISLNK(st.st_mode));
    assert(local_readlink(&ctx, &old, buf, sizeof(buf)) == 3 && !strcmp(buf, mac));
    assert(local_lstat(&ctx, &host, &st) == 0 && (st.st_mode & 07777) == 0700);
    assert(local_open(&ctx, &host, O_RDWR, &fid) >= 0);
    assert(read(fid.fd, buf, 3) == 3 && !memcmp(buf, "Mac", 3));
    assert(write(fid.fd, "!", 1) == 1 && local_close(&ctx, &fid) == 0);
    puts("Mac file read/write, native mode and legacy symlink passed");

    FsCred create = { 1234, 1235, 0755, -1 };
    assert(local_open2(&ctx, &root, tool, O_RDWR | O_CREAT | O_EXCL, &create, &fid) >= 0);
    assert(local_close(&ctx, &fid) == 0);
    FsCred mode = { -1, -1, S_IFREG | 06755, -1 }, owner = { 4321, 4322, -1, -1 };
    assert(local_chmod(&ctx, &file, &mode) == 0 && local_chown(&ctx, &file, &owner) == 0);
    assert(local_lstat(&ctx, &file, &st) == 0 && (st.st_mode & 07777) == 06755);
    assert(st.st_uid == 4321 && st.st_gid == 4322);
    assert(local_link(&ctx, &file, &root, "hard") == -1 && errno == EPERM);
    check_file(tool, false);
    puts("Guest chmod, chown, set-ID, hard link refusal and default quarantine off passed");

    ctx.export_flags |= V9FS_GUESTHOUSE_QUARANTINE;
    assert(local_open(&ctx, &file, O_RDWR, &fid) >= 0 && local_close(&ctx, &fid) == 0);
    check_file(tool, true);
    FsCred sym = { 1234, 1235, 0777, -1 };
    assert(local_symlink(&ctx, tool, &root, alias, &sym) == 0);
    assert(local_lstat(&ctx, &link, &st) == 0 && S_ISLNK(st.st_mode));
    assert(local_readlink(&ctx, &link, buf, sizeof(buf)) == 4 && !memcmp(buf, tool, 4));
    check_file(alias, true);
    assert(local_open2(&ctx, &root, "new", O_RDWR | O_CREAT | O_EXCL, &create, &fid) >= 0);
    assert(local_close(&ctx, &fid) == 0);
    check_file("new", true);
    FsCred fifo = { 1234, 1235, S_IFIFO | 0644, 0 };
    assert(local_mknod(&ctx, &root, "fifo", &fifo) == 0);
    check_file("fifo", true);
    puts("Guest symlink and FIFO represented by regular Mac files, quarantine on create and overwrite passed");
    close(data.mountfd);
    assert(!unlink("fifo"));
    assert(!unlink("new") && !unlink(alias) && !unlink(tool) && !unlink(legacy) && !unlink(mac));
    assert(!chdir("..") && !rmdir(scratch));
    return 0;
}
