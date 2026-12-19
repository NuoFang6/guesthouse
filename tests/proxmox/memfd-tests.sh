#!/bin/bash
# Tests packaging/proxmox/guesthouse-pve-memfd.py: sealed memfd creation, kernel seal
# enforcement, descriptor 12/13 inheritance, occupied-FD edge cases, input validation,
# test-size guardrails, and /proc/<pid>/fd lookup when the daemon moves the window fd.
#
# Runs standalone (`bash tests/proxmox/memfd-tests.sh [TEST...]`) or sourced by
# `tests/proxmox/run.sh`. Needs no root and no Proxmox.
set -u

memfd_helper() {
    printf '%s/packaging/proxmox/guesthouse-pve-memfd.py' "$REPO"
}

memfd_make_inspector() {
    local path=$T/fake-daemon
    cat >"$path" <<'EOF'
#!/usr/bin/python3 -I
import fcntl
import os
import sys

F_GET_SEALS = getattr(fcntl, "F_GET_SEALS", 1034)
F_ADD_SEALS = getattr(fcntl, "F_ADD_SEALS", 1033)
F_SEAL_WRITE = getattr(fcntl, "F_SEAL_WRITE", 8)

print(f"argv={'|'.join(sys.argv)}")
for fd in (12, 13):
    link = os.readlink(f"/proc/self/fd/{fd}")
    st = os.fstat(fd)
    seals = fcntl.fcntl(fd, F_GET_SEALS)
    cloexec = bool(fcntl.fcntl(fd, fcntl.F_GETFD) & fcntl.FD_CLOEXEC)
    print(f"fd{fd}_link={link}")
    print(f"fd{fd}_size={st.st_size}")
    print(f"fd{fd}_blocks={st.st_blocks}")
    print(f"fd{fd}_seals={seals}")
    print(f"fd{fd}_cloexec={int(cloexec)}")
    for label, target in (("shrink", 0), ("grow", st.st_size + 4096)):
        blocked = 0
        try:
            os.ftruncate(fd, target)
        except PermissionError:
            blocked = 1
        print(f"fd{fd}_{label}_blocked={blocked}")
    seal_locked = 0
    try:
        fcntl.fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE)
    except PermissionError:
        seal_locked = 1
    print(f"fd{fd}_seal_locked={seal_locked}")

extras = []
for name in sorted(os.listdir("/proc/self/fd")):
    if name in ("12", "13"):
        continue
    try:
        target = os.readlink(f"/proc/self/fd/{name}")
    except OSError:
        continue
    if target.startswith("/memfd:gpupv-"):
        extras.append(f"{name}:{target}")
print(f"extra_memfds={','.join(extras)}")

for key in ("GUESTHOUSE_SLOT", "GUESTHOUSE_RAM", "GUESTHOUSE_AMD_CARD"):
    if key in os.environ:
        print(f"env_{key}={os.environ[key]}")
EOF
    chmod 0755 "$path"
    printf '%s' "$path"
}

run_memfd() {
    status=0
    GUESTHOUSE_PVE_ROOT="$R" "$(memfd_helper)" "$@" >"$T/said" 2>&1 || status=$?
}

test_memfd_slot_zero_seals_sizes_and_inheritance() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" 0 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 0
    said "argv=$daemon|$base"
    said "fd12_link=/memfd:gpupv-iomem (deleted)"
    said "fd12_size=68719476736"
    said "fd12_blocks=0"
    said "fd12_seals=7"
    said "fd12_cloexec=0"
    said "fd12_shrink_blocked=1"
    said "fd12_grow_blocked=1"
    said "fd12_seal_locked=1"
    said "fd13_link=/memfd:gpupv-ram (deleted)"
    said "fd13_size=4096"
    said "fd13_seals=7"
    said "fd13_cloexec=0"
    said "fd13_shrink_blocked=1"
    said "fd13_grow_blocked=1"
    said "fd13_seal_locked=1"
    said "extra_memfds="
    local blocks
    blocks=$(sed -n 's/^fd13_blocks=//p' "$T/said")
    [ -n "$blocks" ] && [ "$blocks" -ge 8 ] || fail "fd 13 RAM memfd was not preallocated (blocks=${blocks:-unset})"
}

test_memfd_nonzero_slots_use_slot_suffix() {
    local daemon base slot
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    for slot in 1 2 3; do
        status=0
        GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=8192 \
            "$(memfd_helper)" "$slot" 8 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
        exit_was 0
        said "fd12_link=/memfd:gpupv-iomem-$slot (deleted)"
        said "fd13_link=/memfd:gpupv-ram-$slot (deleted)"
        said "fd12_seals=7"
        said "fd13_seals=7"
        said "fd13_size=8192"
        said "extra_memfds="
    done
}

test_memfd_handles_occupied_fd_12_and_13() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    : >"$T/dummy12"
    : >"$T/dummy13"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" 1 4 "$daemon" "$base" 12<"$T/dummy12" 13<"$T/dummy13" >"$T/said" 2>&1 || status=$?
    exit_was 0
    said "fd12_link=/memfd:gpupv-iomem-1 (deleted)"
    said "fd13_link=/memfd:gpupv-ram-1 (deleted)"
    said "fd12_seals=7"
    said "fd13_seals=7"
    said "extra_memfds="
}

test_memfd_handles_low_fds_occupied_up_to_11() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    # Occupy descriptors 3..11 so the first memfd_create would land on fd 12 if not moved aside.
    status=0
    python3 -I - "$(memfd_helper)" "$daemon" "$base" "$R" >"$T/said" 2>&1 <<'EOF' || status=$?
import os
import subprocess
import sys

helper, daemon, base, root = sys.argv[1:5]
holders = []
try:
    for target in range(3, 12):
        fd = os.open("/dev/null", os.O_RDONLY)
        if fd != target:
            os.dup2(fd, target, inheritable=True)
            os.close(fd)
        else:
            os.set_inheritable(fd, True)
        holders.append(target)
    env = dict(os.environ, GUESTHOUSE_PVE_ROOT=root, GUESTHOUSE_PVE_MEMFD_RAM_BYTES="4096")
    proc = subprocess.run([helper, "2", "4", daemon, base], env=env, pass_fds=tuple(holders), check=False)
    sys.exit(proc.returncode)
finally:
    for fd in holders:
        try:
            os.close(fd)
        except OSError:
            pass
EOF
    exit_was 0
    said "fd12_link=/memfd:gpupv-iomem-2 (deleted)"
    said "fd13_link=/memfd:gpupv-ram-2 (deleted)"
    said "fd12_seals=7"
    said "fd13_seals=7"
    said "extra_memfds="
}

test_memfd_preserves_daemon_environment() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        GUESTHOUSE_SLOT=2 GUESTHOUSE_RAM=8G GUESTHOUSE_AMD_CARD=0000:c4:00.0 \
        "$(memfd_helper)" 2 8 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 0
    said "env_GUESTHOUSE_SLOT=2"
    said "env_GUESTHOUSE_RAM=8G"
    said "env_GUESTHOUSE_AMD_CARD=0000:c4:00.0"
}

test_memfd_rejects_ram_or_window_file_env() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        GUESTHOUSE_RAM_FILE=/dev/shm/gpupv-ram.101 \
        "$(memfd_helper)" 1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "GUESTHOUSE_RAM_FILE cannot be set when using sealed memfds."
    not_said "argv="

    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        GUESTHOUSE_WINDOW_FILE=/dev/shm/gpupv-window.101 \
        "$(memfd_helper)" 1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "GUESTHOUSE_WINDOW_FILE cannot be set when using sealed memfds."
    not_said "argv="
}

test_memfd_rejects_test_bytes_without_pve_root() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    status=0
    env -u GUESTHOUSE_PVE_ROOT GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" 1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "GUESTHOUSE_PVE_MEMFD_RAM_BYTES requires GUESTHOUSE_PVE_ROOT."
    not_said "argv="
}

test_memfd_validates_slot_argument() {
    local daemon base bad
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    for bad in -1 4 01 abc ""; do
        run_memfd "$bad" 4 "$daemon" "$base"
        exit_was 2
        said "slot must be 0, 1, 2, or 3"
        not_said "argv="
    done
}

test_memfd_validates_ram_gib_argument() {
    local daemon base bad
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    for bad in 0 -4 8G 08 abc 1.5 999999999; do
        run_memfd 1 "$bad" "$daemon" "$base"
        exit_was 2
        said "ram-gib must be a positive integer GiB count"
        not_said "argv="
    done
}

test_memfd_validates_paths_executable_and_argc() {
    local daemon base
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"

    run_memfd --help
    exit_was 0
    said "Usage: guesthouse-pve-memfd.py [--user USER --link-dir DIR --log-file PATH] <slot> <ram-gib> <daemon-path> <base-dir>"

    run_memfd 1 4 "$daemon"
    exit_was 2
    said "Usage:"

    run_memfd 1 4 "$daemon" "$base" extra
    exit_was 2
    said "Usage:"

    run_memfd 1 4 relative/daemon "$base"
    exit_was 2
    said "daemon-path must be an absolute path"

    run_memfd 1 4 "$daemon" relative/base
    exit_was 2
    said "base-dir must be an absolute path"

    run_memfd 1 4 "$T/missing-daemon" "$base"
    exit_was 1
    said "daemon is not an executable file"

    : >"$T/nonexec-daemon"
    chmod 0644 "$T/nonexec-daemon"
    run_memfd 1 4 "$T/nonexec-daemon" "$base"
    exit_was 1
    said "daemon is not an executable file"

    run_memfd 1 4 "$base" "$base"
    exit_was 1
    said "daemon is not an executable file"
}

test_memfd_validates_test_ram_bytes_value() {
    local daemon base bad
    daemon=$(memfd_make_inspector)
    base=$T/base
    mkdir -p "$base"
    for bad in 0 -1 4K abc 9223372036854775808; do
        status=0
        GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES="$bad" \
            "$(memfd_helper)" 1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
        exit_was 1
        said "GUESTHOUSE_PVE_MEMFD_RAM_BYTES must be a positive byte count"
        not_said "argv="
    done
}

test_memfd_handles_fallocate_enomem_enospc_and_fd_swap() {
    status=0
    python3 -I - "$(memfd_helper)" >"$T/said" 2>&1 <<'EOF' || status=$?
import errno
import fcntl
import importlib.util
import os
import sys

spec = importlib.util.spec_from_file_location("memfd_helper", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

# Verify ENOMEM and ENOSPC from posix_fallocate raise MemfdError cleanly without leaking fds. The kernel is
# made to refuse POPULATE_WRITE, as one before 5.14 does, so the claim is posix_fallocate's.
orig_fallocate = os.posix_fallocate
def no_populate(_fd, _size):
    raise OSError(errno.EINVAL, os.strerror(errno.EINVAL))
mod.fill_huge = no_populate
for err, name in ((errno.ENOMEM, "ENOMEM"), (errno.ENOSPC, "ENOSPC")):
    before = set(os.listdir("/proc/self/fd"))
    def fail_fallocate(_fd, _off, _len, e=err):
        raise OSError(e, os.strerror(e))
    os.posix_fallocate = fail_fallocate
    try:
        try:
            mod.make_memfd("gpupv-ram-1", 4096, preallocate=True)
            raise AssertionError(f"expected MemfdError for {name}")
        except mod.MemfdError as exc:
            assert "not enough memory to reserve" in str(exc), str(exc)
    finally:
        os.posix_fallocate = orig_fallocate
    after = set(os.listdir("/proc/self/fd"))
    assert before == after, f"leaked fds on {name}: {after - before}"

# Verify place_fds handles swapped (13, 12) and already-in-place (12, 13) cleanly.
w = os.memfd_create("gpupv-iomem-test", os.MFD_ALLOW_SEALING | os.MFD_CLOEXEC)
r = os.memfd_create("gpupv-ram-test", os.MFD_ALLOW_SEALING | os.MFD_CLOEXEC)
os.dup2(w, 13, inheritable=False)
os.close(w)
os.dup2(r, 12, inheritable=False)
os.close(r)
mod.place_fds(13, 12)
assert os.readlink("/proc/self/fd/12") == "/memfd:gpupv-iomem-test (deleted)"
assert os.readlink("/proc/self/fd/13") == "/memfd:gpupv-ram-test (deleted)"
assert os.get_inheritable(12) and os.get_inheritable(13)
# Already in place: must keep open and inheritable.
os.set_inheritable(12, False)
os.set_inheritable(13, False)
mod.place_fds(12, 13)
assert os.readlink("/proc/self/fd/12") == "/memfd:gpupv-iomem-test (deleted)"
assert os.readlink("/proc/self/fd/13") == "/memfd:gpupv-ram-test (deleted)"
assert os.get_inheritable(12) and os.get_inheritable(13)
os.close(12)
os.close(13)
print("unit_checks=ok")
EOF
    exit_was 0
    said "unit_checks=ok"
}

# The RAM is faulted in through a mapping that asks for huge pages, as the daemon's own claim is, and only a
# kernel that doesn't know POPULATE_WRITE (EINVAL) gets posix_fallocate, which makes every page small.
test_memfd_claims_ram_on_huge_pages_and_falls_back_only_on_einval() {
    status=0
    python3 -I - "$(memfd_helper)" >"$T/said" 2>&1 <<'EOF' || status=$?
import errno
import importlib.util
import mmap
import os
import sys

spec = importlib.util.spec_from_file_location("memfd_helper", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
assert (mod.MADV_HUGEPAGE, mod.MADV_POPULATE_WRITE) == (14, 23), (mod.MADV_HUGEPAGE, mod.MADV_POPULATE_WRITE)

asked = []
refuse = {}
class View:
    def __init__(self, fd, size, flags, prot):
        asked.append(("map", size, flags, prot))
    def __enter__(self):
        return self
    def __exit__(self, *_):
        asked.append(("unmap",))
    def madvise(self, word):
        asked.append(("madvise", word))
        if word in refuse:
            raise OSError(refuse[word], os.strerror(refuse[word]))

fallocated = []
orig_mmap, orig_fallocate = mod.mmap.mmap, os.posix_fallocate
mod.mmap.mmap = View
os.posix_fallocate = lambda fd, off, size: fallocated.append((off, size))
try:
    mod.claim(99, 8 << 20)
    assert asked == [("map", 8 << 20, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE),
                     ("madvise", 14), ("madvise", 23), ("unmap",)], asked
    assert fallocated == [], fallocated

    # No huge pages for shared memory: the hint is refused, and the pages are still faulted in.
    asked.clear()
    refuse = {14: errno.EINVAL}
    mod.claim(99, 8 << 20)
    assert ("madvise", 23) in asked and fallocated == [], (asked, fallocated)

    # A kernel before 5.14.
    refuse = {23: errno.EINVAL}
    mod.claim(99, 8 << 20)
    assert fallocated == [(0, 8 << 20)], fallocated

    # No room is no room, and isn't tried again the plain way.
    fallocated.clear()
    for err in (errno.ENOMEM, errno.EFAULT):
        refuse = {23: err}
        try:
            mod.claim(99, 8 << 20)
            raise AssertionError(f"claim went on after {errno.errorcode[err]}")
        except OSError as exc:
            assert exc.errno == err, exc
    assert fallocated == [], fallocated
finally:
    mod.mmap.mmap, os.posix_fallocate = orig_mmap, orig_fallocate

# Through make_memfd, no room from POPULATE_WRITE says so.
def no_room(_fd, _size):
    raise OSError(errno.ENOMEM, os.strerror(errno.ENOMEM))
mod.fill_huge = no_room
try:
    mod.make_memfd("gpupv-ram-1", 4096, preallocate=True)
    raise AssertionError("expected MemfdError")
except mod.MemfdError as exc:
    assert "not enough memory to reserve" in str(exc), str(exc)
print("claim_checks=ok")
EOF
    exit_was 0
    said "claim_checks=ok"
}

test_memfd_proc_lookup_after_daemon_clones_window_fd() {
    # Simulates guesthouse-daemon cloning the window fd (12 -> lower fd) and closing 12,
    # then verifies the hookscript /proc/<pid>/fd name lookup and symlink access.
    local daemon base links pid rf wf
    daemon=$T/clone-daemon
    base=$T/base
    links=$T/run-links
    mkdir -p "$base" "$links"
    cat >"$daemon" <<'EOF'
#!/usr/bin/python3 -I
import os
import signal
import sys
import time

base = sys.argv[1]
cloned = os.dup(12)
os.close(12)
os.pwrite(13, b"GUESTMEM", 0)
with open(os.path.join(base, "ready"), "w", encoding="ascii") as fh:
    fh.write(f"cloned={cloned}\n")
stop = False
def on_term(_sig, _frame):
    global stop
    stop = True
signal.signal(signal.SIGTERM, on_term)
deadline = time.monotonic() + 10
while not stop and time.monotonic() < deadline:
    time.sleep(0.05)
EOF
    chmod 0755 "$daemon"

    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" 1 4 "$daemon" "$base" >"$T/said" 2>&1 &
    pid=$!
    local tries=0
    while [ ! -f "$base/ready" ] && [ "$tries" -lt 100 ]; do
        tries=$((tries + 1))
        sleep 0.05
    done
    if [ ! -f "$base/ready" ]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        fail "clone-daemon did not become ready"
        return
    fi

    # Same lookup hookscript.sh uses: match symlink target by name under /proc/$pid/fd.
    rf='' wf=''
    local f target
    for f in "/proc/$pid/fd"/*; do
        target=$(readlink "$f" 2>/dev/null) || continue
        case $target in
            "/memfd:gpupv-ram-1 (deleted)") rf=$f ;;
            "/memfd:gpupv-iomem-1 (deleted)") wf=$f ;;
        esac
    done
    [ -n "$rf" ] || fail "could not find gpupv-ram-1 under /proc/$pid/fd"
    [ -n "$wf" ] || fail "could not find gpupv-iomem-1 under /proc/$pid/fd"
    [ "$wf" != "/proc/$pid/fd/12" ] || fail "expected cloned window fd to move away from fd 12"

    if [ -n "$rf" ] && [ -n "$wf" ]; then
        ln -sfn "$rf" "$links/ram"
        ln -sfn "$wf" "$links/window"
        status=0
        python3 -I - "$links/ram" "$links/window" >>"$T/said" 2>&1 <<'EOF' || status=$?
import fcntl
import os
import sys

F_GET_SEALS = getattr(fcntl, "F_GET_SEALS", 1034)
for label, path, expect_size in (("ram", sys.argv[1], 4096), ("window", sys.argv[2], 64 << 30)):
    fd = os.open(path, os.O_RDWR)
    try:
        st = os.fstat(fd)
        seals = fcntl.fcntl(fd, F_GET_SEALS)
        assert st.st_size == expect_size, f"{label}: size {st.st_size} != {expect_size}"
        assert seals == 7, f"{label}: seals {seals} != 7"
        if label == "ram":
            data = os.pread(fd, 8, 0)
            assert data == b"GUESTMEM", f"unexpected ram content: {data!r}"
    finally:
        os.close(fd)
print("symlink_open=ok")
EOF
        exit_was 0
        said "symlink_open=ok"
    fi
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}

test_memfd_reports_execv_failure_cleanly() {
    local bad_daemon base
    bad_daemon=$T/broken-daemon
    base=$T/base
    mkdir -p "$base"
    printf '#!/nonexistent/guesthouse-interpreter\n' >"$bad_daemon"
    chmod 0755 "$bad_daemon"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" 1 4 "$bad_daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "could not start $bad_daemon"
    not_said "Traceback"
}

memfd_pick_holder_user() {
    if [ "$(id -u)" -eq 0 ]; then
        printf 'nobody'
    else
        id -un
    fi
}

test_memfd_holder_creates_proc_links_log_forwards_signal_and_cleans_up() {
    local htmp base run link_parent link_dir log_file daemon target_user target_uid target_gid pid tries rc
    target_user=$(memfd_pick_holder_user)
    target_uid=$(id -u "$target_user")
    target_gid=$(id -g "$target_user")
    htmp=$(mktemp -d)
    chmod 0755 "$htmp"
    base=$htmp/base
    run=$htmp/run
    link_parent=$htmp/pve-links
    link_dir=$link_parent/101
    log_file=$run/daemon.out
    daemon=$htmp/daemon
    mkdir -p "$base" "$run"
    cat >"$daemon" <<'EOF'
#!/usr/bin/python3 -IB
import fcntl, os, signal, sys, time
F_GET_SEALS = getattr(fcntl, "F_GET_SEALS", 1034)
base = sys.argv[1]
st12, st13 = os.fstat(12), os.fstat(13)
print(f"child_uid={os.getuid()} child_euid={os.geteuid()} child_gid={os.getgid()} child_egid={os.getegid()}")
print(f"fd12_uid={st12.st_uid} fd13_uid={st13.st_uid}")
print(f"fd12_seals={fcntl.fcntl(12, F_GET_SEALS)} fd13_seals={fcntl.fcntl(13, F_GET_SEALS)}")
# Clone and close fd 12 in daemon to verify root holder keeps /proc/<holder>/fd/12 alive.
cloned = os.dup(12)
os.close(12)
os.pwrite(13, b"GUESTMEM", 0)
sys.stdout.flush()
with open(os.path.join(base, "ready"), "w", encoding="ascii") as fh:
    fh.write(f"cloned={cloned}\n")
stop = [False]
signal.signal(signal.SIGTERM, lambda _s, _f: stop.__setitem__(0, True))
deadline = time.monotonic() + 10
while not stop[0] and time.monotonic() < deadline:
    time.sleep(0.05)
if stop[0]:
    print("got_term=1", file=sys.stderr, flush=True)
    sys.exit(0)
sys.exit(9)
EOF
    chmod 0755 "$daemon"
    if [ "$(id -u)" -eq 0 ]; then
        chown "$target_uid:$target_gid" "$base" "$run"
    fi

    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" --user "$target_user" --link-dir "$link_dir" --log-file "$log_file" \
        1 4 "$daemon" "$base" >"$T/said" 2>&1 &
    pid=$!
    tries=0
    while [ ! -f "$base/ready" ] && [ "$tries" -lt 100 ]; do
        tries=$((tries + 1))
        sleep 0.05
    done
    if [ ! -f "$base/ready" ]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        cat "$log_file" >>"$T/said" 2>/dev/null || true
        rm -rf "$htmp"
        fail "holder daemon did not become ready"
        return
    fi

    [ "$(stat -c %a "$link_parent")" = 700 ] || fail "link parent mode was $(stat -c %a "$link_parent"), not 700"
    [ "$(stat -c %a "$link_dir")" = 700 ] || fail "link dir mode was $(stat -c %a "$link_dir"), not 700"
    [ "$(readlink "$link_dir/ram")" = "/proc/$pid/fd/13" ] ||
        fail "ram link was $(readlink "$link_dir/ram"), expected /proc/$pid/fd/13"
    [ "$(readlink "$link_dir/window")" = "/proc/$pid/fd/12" ] ||
        fail "window link was $(readlink "$link_dir/window"), expected /proc/$pid/fd/12"
    [ "$(stat -c %a "$log_file")" = 600 ] || fail "log file mode was $(stat -c %a "$log_file"), not 600"

    status=0
    python3 -IB - "$link_dir/ram" "$link_dir/window" >>"$T/said" 2>&1 <<'EOF' || status=$?
import fcntl, os, sys
F_GET_SEALS = getattr(fcntl, "F_GET_SEALS", 1034)
for label, path, size in (("ram", sys.argv[1], 4096), ("window", sys.argv[2], 64 << 30)):
    fd = os.open(path, os.O_RDWR)
    try:
        assert os.fstat(fd).st_size == size, f"{label}: wrong size"
        assert fcntl.fcntl(fd, F_GET_SEALS) == 7, f"{label}: wrong seals"
        if label == "ram":
            assert os.pread(fd, 8, 0) == b"GUESTMEM", "wrong ram content"
    finally:
        os.close(fd)
print("holder_links_open=ok")
EOF
    exit_was 0
    said "holder_links_open=ok"

    kill -TERM "$pid"
    rc=0
    wait "$pid" || rc=$?
    status=$rc
    exit_was 0
    [ ! -e "$link_dir/ram" ] && [ ! -e "$link_dir/window" ] && [ ! -e "$link_dir" ] ||
        fail "holder did not clean up $link_dir after exit"
    grep -qF "child_uid=$target_uid child_euid=$target_uid child_gid=$target_gid child_egid=$target_gid" "$log_file" ||
        fail "daemon did not run as $target_user ($target_uid:$target_gid): $(cat "$log_file")"
    grep -qF "fd12_uid=$target_uid fd13_uid=$target_uid" "$log_file" ||
        fail "memfds were not owned by $target_uid: $(cat "$log_file")"
    grep -qF "got_term=1" "$log_file" || fail "SIGTERM was not forwarded to daemon: $(cat "$log_file")"
    rm -rf "$htmp"
}

test_memfd_holder_exits_with_128_plus_sig_on_killed_child() {
    local htmp base run link_dir log_file daemon target_user target_uid target_gid pid tries rc
    target_user=$(memfd_pick_holder_user)
    target_uid=$(id -u "$target_user")
    target_gid=$(id -g "$target_user")
    htmp=$(mktemp -d)
    chmod 0755 "$htmp"
    base=$htmp/base
    run=$htmp/run
    link_dir=$htmp/pve-links/102
    log_file=$run/daemon.out
    daemon=$htmp/daemon
    mkdir -p "$base" "$run"
    cat >"$daemon" <<'EOF'
#!/usr/bin/python3 -IB
import os, sys, time
with open(os.path.join(sys.argv[1], "ready"), "w", encoding="ascii") as fh:
    fh.write("ok\n")
time.sleep(10)
EOF
    chmod 0755 "$daemon"
    [ "$(id -u)" -ne 0 ] || chown "$target_uid:$target_gid" "$base" "$run"

    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" --user "$target_user" --link-dir "$link_dir" --log-file "$log_file" \
        1 4 "$daemon" "$base" >"$T/said" 2>&1 &
    pid=$!
    tries=0
    while [ ! -f "$base/ready" ] && [ "$tries" -lt 100 ]; do
        tries=$((tries + 1))
        sleep 0.05
    done
    kill -TERM "$pid"
    rc=0
    wait "$pid" || rc=$?
    status=$rc
    exit_was 143
    [ ! -e "$link_dir" ] || fail "holder left $link_dir behind after signaled child"
    rm -rf "$htmp"
}

test_memfd_holder_nonroot_pve_root_mode_and_fail_closed() {
    local htmp base run link_dir log_file daemon user uid gid
    user=$(memfd_pick_holder_user)
    uid=$(id -u "$user")
    gid=$(id -g "$user")
    htmp=$(mktemp -d)
    chmod 0755 "$htmp"
    base=$htmp/base
    run=$htmp/run
    link_dir=$htmp/pve-links/103
    log_file=$run/daemon.out
    daemon=$htmp/daemon
    mkdir -p "$base" "$run"
    cat >"$daemon" <<'EOF'
#!/usr/bin/python3 -IB
import os, sys
print(f"nonroot_euid={os.geteuid()} ram={os.readlink(sys.argv[1] + '/../pve-links/103/ram')}")
EOF
    chmod 0755 "$daemon"
    [ "$(id -u)" -ne 0 ] || chown -R "$uid:$gid" "$htmp"

    status=0
    if [ "$(id -u)" -eq 0 ]; then
        runuser -u "$user" -- env GUESTHOUSE_PVE_ROOT="$htmp" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
            "$(memfd_helper)" --user "$user" --link-dir "$link_dir" --log-file "$log_file" \
            1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    else
        GUESTHOUSE_PVE_ROOT="$htmp" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
            "$(memfd_helper)" --user "$user" --link-dir "$link_dir" --log-file "$log_file" \
            1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    fi
    exit_was 0
    grep -qF "nonroot_euid=$uid" "$log_file" || fail "non-root test mode failed: $(cat "$log_file" 2>/dev/null)"
    [ ! -e "$link_dir" ] || fail "non-root test mode did not clean up $link_dir"

    # Without GUESTHOUSE_PVE_ROOT, non-root holder mode must fail closed.
    status=0
    if [ "$(id -u)" -eq 0 ]; then
        runuser -u "$user" -- env -u GUESTHOUSE_PVE_ROOT -u GUESTHOUSE_PVE_MEMFD_RAM_BYTES \
            "$(memfd_helper)" --user "$user" --link-dir "$link_dir" --log-file "$log_file" \
            1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    else
        env -u GUESTHOUSE_PVE_ROOT -u GUESTHOUSE_PVE_MEMFD_RAM_BYTES \
            "$(memfd_helper)" --user "$user" --link-dir "$link_dir" --log-file "$log_file" \
            1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    fi
    exit_was 1
    said "root-holder mode requires root privileges."
    rm -rf "$htmp"
}

test_memfd_holder_refuses_symlinks_in_link_dir_and_log_file() {
    local htmp base run real_dir sym_dir sym_parent log_file log_target daemon user uid gid
    user=$(memfd_pick_holder_user)
    uid=$(id -u "$user")
    gid=$(id -g "$user")
    htmp=$(mktemp -d)
    chmod 0755 "$htmp"
    base=$htmp/base
    run=$htmp/run
    real_dir=$htmp/real
    mkdir -p "$base" "$run" "$real_dir" "$htmp/parent"
    daemon=$(memfd_make_inspector)
    cp "$daemon" "$htmp/daemon"
    daemon=$htmp/daemon
    chmod 0755 "$daemon"
    [ "$(id -u)" -ne 0 ] || chown "$uid:$gid" "$base" "$run"

    # Symlink at link_dir itself.
    sym_dir=$htmp/parent/101
    ln -s "$real_dir" "$sym_dir"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" --user "$user" --link-dir "$sym_dir" --log-file "$run/a.out" \
        1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "refusing symlink"
    [ -L "$sym_dir" ] || fail "rejected symlink link_dir was unexpectedly removed"

    # Symlink at link_dir's parent.
    sym_parent=$htmp/sym-parent
    ln -s "$real_dir" "$sym_parent"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" --user "$user" --link-dir "$sym_parent/101" --log-file "$run/b.out" \
        1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    said "refusing symlink"
    [ -L "$sym_parent" ] || fail "rejected symlink parent was unexpectedly removed"

    # Symlink at log_file must fail in child via O_NOFOLLOW without overwriting target.
    log_target=$run/precious
    printf 'KEEP\n' >"$log_target"
    log_file=$run/sym.out
    ln -s "$log_target" "$log_file"
    [ "$(id -u)" -ne 0 ] || chown -h "$uid:$gid" "$log_target" "$log_file"
    status=0
    GUESTHOUSE_PVE_ROOT="$R" GUESTHOUSE_PVE_MEMFD_RAM_BYTES=4096 \
        "$(memfd_helper)" --user "$user" --link-dir "$htmp/clean-links/101" --log-file "$log_file" \
        1 4 "$daemon" "$base" >"$T/said" 2>&1 || status=$?
    exit_was 1
    [ "$(cat "$log_target")" = KEEP ] || fail "symlinked log_file target was overwritten"
    [ ! -e "$htmp/clean-links/101" ] || fail "link_dir was not cleaned up after log_file error"
    rm -rf "$htmp"
}

test_memfd_holder_validates_user_paths_and_companion_flags() {
    local daemon base user
    daemon=$(memfd_make_inspector)
    base=$T/base
    user=$(memfd_pick_holder_user)
    mkdir -p "$base"

    # Refuses root user.
    run_memfd --user root --link-dir "$T/links/101" --log-file "$T/daemon.out" 1 4 "$daemon" "$base"
    exit_was 2
    said "invalid non-root user"

    # Refuses system user with uid < 1000.
    run_memfd --user daemon --link-dir "$T/links/101" --log-file "$T/daemon.out" 1 4 "$daemon" "$base"
    exit_was 1
    said "requires uid >= 1000"

    # Refuses unknown user.
    run_memfd --user no_such_gh_user_xyz --link-dir "$T/links/101" --log-file "$T/daemon.out" 1 4 "$daemon" "$base"
    exit_was 1
    said "unknown user"

    # Refuses missing companion flags.
    run_memfd --user "$user" 1 4 "$daemon" "$base"
    exit_was 2
    said "must be given together"

    run_memfd --user "$user" --link-dir "$T/links/101" 1 4 "$daemon" "$base"
    exit_was 2
    said "must be given together"

    run_memfd --log-file "$T/daemon.out" 1 4 "$daemon" "$base"
    exit_was 2
    said "must be given together"

    # Refuses '..' and forbidden parents.
    run_memfd --user "$user" --link-dir "$T/links/../101" --log-file "$T/daemon.out" 1 4 "$daemon" "$base"
    exit_was 2
    said "without '..'"

    run_memfd --user "$user" --link-dir "$T/links/101" --log-file "$T/../daemon.out" 1 4 "$daemon" "$base"
    exit_was 2
    said "without '..'"

    run_memfd --user "$user" --link-dir /run/101 --log-file "$T/daemon.out" 1 4 "$daemon" "$base"
    exit_was 2
    said "dedicated parent directory"
}

# --- Standalone runner (when not sourced by tests/proxmox/run.sh) ---
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    HERE=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
    REPO=$(CDPATH='' cd -- "$HERE/../.." && pwd)
    OWN_ROOT=''
    if [ -z "${TEST_ROOT:-}" ]; then
        TEST_ROOT=$(mktemp -d)
        OWN_ROOT=1
        trap 'rm -rf "$TEST_ROOT"' EXIT
    fi
    passed=0
    failed=0
    status=0

    fail() {
        printf '  FAILED: %s\n' "$*"
        test_failed=yes
    }

    said() {
        grep -qF -- "$1" "$T/said" || fail "it didn't say: $1"
    }

    not_said() {
        ! grep -qF -- "$1" "$T/said" || fail "it shouldn't have said: $1"
    }

    exit_was() {
        [ "$status" -eq "$1" ] || fail "exit $status, not $1"
    }

    tests=("$@")
    if [ ${#tests[@]} -eq 0 ]; then
        mapfile -t tests < <(declare -F | awk '{ print $3 }' | grep '^test_memfd_')
    fi
    for name in "${tests[@]}"; do
        T=$TEST_ROOT/$name
        R=$T/root
        rm -rf "$T"
        mkdir -p "$R"
        : >"$T/said"
        test_failed=''
        printf '%s\n' "$name"
        "$name"
        if [ -n "$test_failed" ]; then
            failed=$((failed + 1))
            sed 's/^/    | /' "$T/said"
        else
            passed=$((passed + 1))
        fi
    done
    [ -z "$OWN_ROOT" ] || rm -rf "$TEST_ROOT"
    printf '\n%s passed, %s failed\n' "$passed" "$failed"
    [ "$failed" -eq 0 ]
fi
