#!/usr/bin/python3 -IB
"""Create sealed memfds for a Proxmox GPU-PV guest and run guesthouse-daemon.

Places 64 GiB sparse IO window on fd 12 and RAM, claimed in full on huge pages where the host gives
them, on fd 13 (sealed SEAL|SHRINK|GROW).
With --user/--link-dir/--log-file, holds fds 12/13 as root, links them, and runs daemon as USER.
"""
from contextlib import suppress
import errno, fcntl, mmap, os, pwd, re, signal, stat, sys

GIB, MAX_RAM_GIB, WINDOW_FD, RAM_FD, KEPT_ABOVE = 1 << 30, 1 << 20, 12, 13, 64
WINDOW_BYTES = 64 * GIB
F_ADD_SEALS, F_GET_SEALS = getattr(fcntl, "F_ADD_SEALS", 1033), getattr(fcntl, "F_GET_SEALS", 1034)
SEALS = getattr(fcntl, "F_SEAL_SEAL", 1) | getattr(fcntl, "F_SEAL_SHRINK", 2) | getattr(fcntl, "F_SEAL_GROW", 4)
# Linux's numbers for these, as a Python's mmap module may lack the names. POPULATE_WRITE came with Linux 5.14.
MADV_HUGEPAGE, MADV_POPULATE_WRITE = getattr(mmap, "MADV_HUGEPAGE", 14), getattr(mmap, "MADV_POPULATE_WRITE", 23)
POS_INT, SAFE_USER, SAFE_PATH = re.compile(r"[1-9][0-9]*"), re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]*"), re.compile(r"/[A-Za-z0-9_./:-]+")
FORBIDDEN_PARENTS = frozenset(("/", "/run", "/tmp", "/var", "/var/run"))
SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)
USAGE = "Usage: guesthouse-pve-memfd.py [--user USER --link-dir DIR --log-file PATH] <slot> <ram-gib> <daemon-path> <base-dir>"

class UsageError(Exception): ...
class MemfdError(Exception): ...

def quiet(fn, *args, **kw):
    with suppress(OSError):
        return fn(*args, **kw)

def check_safe_path(label, path, strip_slash=False):
    if not path or "\0" in path or not os.path.isabs(path) or (not strip_slash and path.endswith("/")):
        raise UsageError(f"{label} must be a valid absolute path, not {path!r}.")
    clean = path.rstrip("/")
    if not clean or not SAFE_PATH.fullmatch(clean) or ".." in clean.split("/"):
        raise UsageError(f"{label} must be a safe absolute path without '..': {path!r}.")
    return clean

def parse_args(argv):
    if argv in (["-h"], ["--help"]):
        return None
    opts, i = {}, 0
    while i < len(argv) and argv[i] in ("--user", "--link-dir", "--log-file", "--"):
        arg = argv[i]
        if arg == "--":
            i += 1; break
        if i + 1 >= len(argv) or arg in opts:
            raise UsageError(f"{arg} requires a single value.")
        opts[arg], i = argv[i + 1], i + 2
    if opts and len(opts) != 3:
        raise UsageError("--user, --link-dir, and --log-file must be given together.")
    if len(argv) - i != 4:
        raise UsageError(USAGE)
    slot_arg, ram_arg, daemon, base = argv[i:]
    if slot_arg not in ("0", "1", "2", "3"):
        raise UsageError(f"slot must be 0, 1, 2, or 3, not {slot_arg!r}.")
    if not POS_INT.fullmatch(ram_arg) or int(ram_arg) > MAX_RAM_GIB:
        raise UsageError(f"ram-gib must be a positive integer GiB count, not {ram_arg!r}.")
    for label, path in (("daemon-path", daemon), ("base-dir", base)):
        if not path or "\0" in path or not os.path.isabs(path):
            raise UsageError(f"{label} must be an absolute path, not {path!r}.")
    if not opts:
        return int(slot_arg), int(ram_arg), daemon, base, None
    user = opts["--user"]
    if not user or user == "root" or not SAFE_USER.fullmatch(user):
        raise UsageError(f"invalid non-root user {user!r}.")
    link_dir = check_safe_path("link-dir", opts["--link-dir"], strip_slash=True)
    if os.path.dirname(link_dir) in FORBIDDEN_PARENTS:
        raise UsageError(f"link-dir must live inside a dedicated parent directory, not {link_dir!r}.")
    return int(slot_arg), int(ram_arg), daemon, base, (user, link_dir, check_safe_path("log-file", opts["--log-file"]))

def resolve_holder_user(user, env):
    try:
        pw = pwd.getpwnam(user)
    except KeyError as exc:
        raise MemfdError(f"unknown user {user!r}.") from exc
    if pw.pw_uid < 1000:
        raise MemfdError(f"refusing user {user!r} with uid {pw.pw_uid} (requires uid >= 1000).")
    euid = os.geteuid()
    if euid != 0 and not (env.get("GUESTHOUSE_PVE_ROOT") and pw.pw_uid == euid):
        raise MemfdError("root-holder mode requires root privileges.")
    return pw.pw_uid, pw.pw_gid

def resolve_ram_bytes(ram_gib, env):
    for var in ("GUESTHOUSE_RAM_FILE", "GUESTHOUSE_WINDOW_FILE"):
        if env.get(var):
            raise MemfdError(f"{var} cannot be set when using sealed memfds.")
    override = env.get("GUESTHOUSE_PVE_MEMFD_RAM_BYTES", "")
    if not override:
        return ram_gib * GIB
    if not env.get("GUESTHOUSE_PVE_ROOT"):
        raise MemfdError("GUESTHOUSE_PVE_MEMFD_RAM_BYTES requires GUESTHOUSE_PVE_ROOT.")
    if not POS_INT.fullmatch(override) or int(override) >= (1 << 63):
        raise MemfdError(f"GUESTHOUSE_PVE_MEMFD_RAM_BYTES must be a positive byte count, not {override!r}.")
    return int(override)

def fill_huge(fd, size):
    """Faults every page of the file in through a shared mapping that asks for huge pages, as the daemon's
    fill_huge does. QEMU asks for them on its own mapping, but a page keeps the size it was made at, and
    posix_fallocate makes them all small. A kernel without huge pages for shared memory refuses the hint,
    and the pages are small."""
    with mmap.mmap(fd, size, flags=mmap.MAP_SHARED, prot=mmap.PROT_READ | mmap.PROT_WRITE) as view:
        with suppress(OSError):
            view.madvise(MADV_HUGEPAGE)
        view.madvise(MADV_POPULATE_WRITE)

def claim(fd, size):
    """All of the RAM, now. A kernel before 5.14 refuses POPULATE_WRITE with EINVAL and gets the plain claim."""
    try:
        fill_huge(fd, size)
    except OSError as exc:
        if exc.errno != errno.EINVAL:
            raise
        os.posix_fallocate(fd, 0, size)

def make_memfd(name, size, preallocate, owner=None):
    try:
        raw_fd = os.memfd_create(name, os.MFD_ALLOW_SEALING | os.MFD_CLOEXEC)
        try:
            fd = fcntl.fcntl(raw_fd, fcntl.F_DUPFD_CLOEXEC, KEPT_ABOVE)
        finally:
            os.close(raw_fd)
    except OSError as exc:
        raise MemfdError(f"could not create memfd {name}: {exc.strerror}") from exc
    try:
        os.ftruncate(fd, size)
        if preallocate:
            claim(fd, size)
        if owner is not None and os.geteuid() == 0:
            quiet(os.fchown, fd, owner[0], owner[1])
        fcntl.fcntl(fd, F_ADD_SEALS, SEALS)
        applied = fcntl.fcntl(fd, F_GET_SEALS)
        if (applied & SEALS) != SEALS:
            raise MemfdError(f"memfd {name} did not retain required seals (got {applied:#x}).")
        return fd
    except OSError as exc:
        os.close(fd)
        if preallocate and exc.errno in (errno.ENOMEM, errno.ENOSPC):
            raise MemfdError(f"not enough memory to reserve {size} bytes for {name}: {exc.strerror}") from exc
        raise MemfdError(f"could not prepare memfd {name}: {exc.strerror}") from exc
    except Exception:
        os.close(fd); raise

def place_fds(window_fd, ram_fd):
    """Move both memfds onto descriptors 12 and 13, inheritable across exec."""
    try:
        if window_fd == RAM_FD:
            window_fd, old = fcntl.fcntl(window_fd, fcntl.F_DUPFD_CLOEXEC, KEPT_ABOVE), window_fd
            os.close(old)
        if ram_fd == WINDOW_FD:
            ram_fd, old = fcntl.fcntl(ram_fd, fcntl.F_DUPFD_CLOEXEC, KEPT_ABOVE), ram_fd
            os.close(old)
        for fd, target in ((window_fd, WINDOW_FD), (ram_fd, RAM_FD)):
            os.set_inheritable(fd, True) if fd == target else (os.dup2(fd, target, inheritable=True), os.close(fd))
    except OSError as exc:
        raise MemfdError(f"could not place memfd descriptors: {exc.strerror}") from exc

def ensure_private_dir(path):
    try:
        os.mkdir(path, 0o700)
    except FileExistsError:
        pass
    except OSError as exc:
        raise MemfdError(f"could not create directory {path}: {exc.strerror}") from exc
    try:
        dir_fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as exc:
        msg = f"refusing symlink or non-directory at {path}." if exc.errno in (errno.ELOOP, errno.ENOTDIR) else f"could not open directory {path}: {exc.strerror}"
        raise MemfdError(msg) from exc
    try:
        st = os.fstat(dir_fd)
        if st.st_uid != os.geteuid() or not stat.S_ISDIR(st.st_mode):
            raise MemfdError(f"directory {path} is not owned by uid {os.geteuid()}.")
        os.fchmod(dir_fd, 0o700)
        return dir_fd
    except Exception:
        os.close(dir_fd); raise

def cleanup_links(link_dir):
    for name in ("ram", "window"):
        quiet(os.unlink, os.path.join(link_dir, name))
    quiet(os.rmdir, link_dir)

def child_exec(user, uid, gid, log_file, daemon, base):
    try:
        for sig in SIGNALS:
            signal.signal(sig, signal.SIG_DFL)
        for entry in os.listdir("/proc/self/fd"):
            if entry.isdigit() and int(entry) not in (0, 1, 2, WINDOW_FD, RAM_FD):
                quiet(os.close, int(entry))
        if os.geteuid() == 0:
            os.initgroups(user, gid)
            os.setgid(gid)
            os.setuid(uid)
            if (os.geteuid(), os.getuid(), os.getegid(), os.getgid()) != (uid, uid, gid, gid):
                raise MemfdError("failed to drop privileges.")
        elif not (os.environ.get("GUESTHOUSE_PVE_ROOT") and uid == os.geteuid()):
            raise MemfdError("root-holder mode requires root privileges.")
        log_fd = os.open(log_file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        for target in (1, 2):
            os.set_inheritable(target, True) if log_fd == target else os.dup2(log_fd, target, inheritable=True)
        if log_fd not in (1, 2):
            os.close(log_fd)
        os.execv(daemon, [daemon, base])
    except BaseException as exc:
        quiet(os.write, 2, f"guesthouse-pve-memfd: {exc}\n".encode("utf-8", errors="replace"))
        os._exit(1)

def run_holder(user, uid, gid, link_dir, log_file, daemon, base):
    parent_pid = os.getpid()
    os.close(ensure_private_dir(os.path.dirname(link_dir)))
    dir_fd = ensure_private_dir(link_dir)
    try:
        for name, fd_num in (("ram", RAM_FD), ("window", WINDOW_FD)):
            tmp = f".{name}.{parent_pid}.tmp"
            quiet(os.unlink, tmp, dir_fd=dir_fd)
            try:
                os.symlink(f"/proc/{parent_pid}/fd/{fd_num}", tmp, dir_fd=dir_fd)
                os.replace(tmp, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
            except OSError as exc:
                quiet(os.unlink, tmp, dir_fd=dir_fd)
                raise MemfdError(f"could not link {name}: {exc.strerror}") from exc
    except Exception:
        cleanup_links(link_dir)
        raise
    finally:
        os.close(dir_fd)
    state = [0, 0]
    def forward(signum, _frame):
        quiet(os.kill, state[0], signum) if state[0] > 0 else state.__setitem__(1, signum)
    for sig in SIGNALS:
        signal.signal(sig, forward)
    try:
        pid = os.fork()
        if pid == 0:
            child_exec(user, uid, gid, log_file, daemon, base)
        state[0] = pid
        if state[1]:
            quiet(os.kill, pid, state[1])
        while True:
            with suppress(InterruptedError):
                _, status = os.waitpid(pid, 0)
                break
        return os.WEXITSTATUS(status) if os.WIFEXITED(status) else (128 + os.WTERMSIG(status) if os.WIFSIGNALED(status) else 1)
    finally:
        cleanup_links(link_dir)
        for fd in (WINDOW_FD, RAM_FD):
            quiet(os.close, fd)

def main(argv=None):
    parsed = parse_args(sys.argv[1:] if argv is None else argv)
    if parsed is None:
        print(USAGE)
        return 0
    slot, ram_gib, daemon, base, holder = parsed
    owner = resolve_holder_user(holder[0], os.environ) if holder else None
    if holder and any(os.path.islink(p) for p in (os.path.dirname(holder[1]), holder[1])):
        raise MemfdError(f"refusing symlink in link-dir path: {holder[1]}.")
    ram_bytes = resolve_ram_bytes(ram_gib, os.environ)
    if not os.path.isfile(daemon) or not os.access(daemon, os.X_OK):
        raise MemfdError(f"daemon is not an executable file: {daemon}")
    suffix = "" if slot == 0 else f"-{slot}"
    window_fd = make_memfd(f"gpupv-iomem{suffix}", WINDOW_BYTES, False, owner)
    try:
        ram_fd = make_memfd(f"gpupv-ram{suffix}", ram_bytes, True, owner)
    except Exception:
        os.close(window_fd)
        raise
    place_fds(window_fd, ram_fd)
    if holder:
        return run_holder(holder[0], owner[0], owner[1], holder[1], holder[2], daemon, base)
    try:
        os.execv(daemon, [daemon, base])
    except OSError as exc:
        raise MemfdError(f"could not start {daemon}: {exc.strerror}") from exc

if __name__ == "__main__":
    try:
        sys.exit(main())
    except (UsageError, MemfdError) as err:
        print(f"guesthouse-pve-memfd: {err}", file=sys.stderr)
        sys.exit(2 if isinstance(err, UsageError) else 1)
