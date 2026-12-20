#!/usr/bin/env python3
"""VICTORY_CPU_LOAD=1: a line a minute on where the Mac's cores went while the game ran, so a run's background load
(a browser, chats, builds beside it) is known for every run, not guessed. tools/macos/forjavi-play.sh starts it beside
the game at nice 19; it changes nothing in the game, its switches or its environment, and needs no sudo.

    cpu-load.py <the run's log> <the launcher's pid>

It waits for the game's process (victory.exe; 10 minutes at most, and not past the launcher's end), then counts in
windows of 60 s from the game's start until it exits, without gaps. A window is the difference of the CPU time each
process has used (proc_pid_rusage) and of every core's busy ticks (host_processor_info), not ps's %cpu (a decaying
average). One line a window goes to <the log without .log>.cpu.txt:

    cpu_load t=<s from the game's start> at=<HH:MM:SS> win=<s> host=<busy cores of 10> game=<victory.exe>
      wine=<the run's other Wine processes> mtl=<MTLCompilerService> user_other=<the user's other processes>
      host_other=<host minus all the user's processes: WindowServer, the kernel, daemons> self=<this watcher>
      top=<name:cores,... the three heaviest of user_other>

(one line in the file; cores with two decimals). mtl is apart: it builds pipelines for the game, it is not someone
else's load. A process that ends inside a window is not readable at its end: the game's, Wine's and MTLCompilerService's
are read every 5 s, so they count up to their last reading (the game's own last seconds included); for the others the
part after their last minute counts in host_other.
When the game has exited, a summary line is appended to the run's log (the launcher writes the log with >>):

    cpu_load summary: minutes=<n> user_other mean=<> max=<> host_other mean=<> max=<> game mean=<> self mean=<>

(means weighted by each window's length)."""
import ctypes, os, sys, time

libc = ctypes.CDLL("/usr/lib/libSystem.dylib", use_errno=True)
libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
WINDOW = 60.0


class Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


tb = Timebase()
libc.mach_timebase_info(ctypes.byref(tb))
ABS_NS = tb.numer / tb.denom  # proc_pid_rusage times are in mach absolute units


def busy_ticks():
    """(busy ticks, all ticks) summed over every core, and the number of cores."""
    n = ctypes.c_uint(); info = ctypes.POINTER(ctypes.c_int)(); count = ctypes.c_uint()
    if libc.host_processor_info(libc.mach_host_self(), 2, ctypes.byref(n), ctypes.byref(info), ctypes.byref(count)) != 0:
        return None
    busy = []
    for i in range(n.value):
        user, system, idle, nice = (info[4 * i + k] & 0xffffffff for k in range(4))
        busy.append((user + system + nice, user + system + idle + nice))
    libc.vm_deallocate(ctypes.c_uint.in_dll(libc, "mach_task_self_"), ctypes.cast(info, ctypes.c_void_p), count.value * 4)
    return busy


class Rusage(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16), ("user", ctypes.c_uint64), ("system", ctypes.c_uint64),
                ("rest", ctypes.c_uint64 * 8)]


NAME = ctypes.create_string_buffer(256)
PATH = ctypes.create_string_buffer(4096)


def processes():
    """pid -> (name, path, cpu ns) for every process whose times this user may read."""
    buf = (ctypes.c_int * 16384)()
    n = libproc.proc_listallpids(buf, ctypes.sizeof(buf))
    out = {}
    for pid in buf[: max(n, 0)]:
        r = Rusage()
        if pid <= 0 or libproc.proc_pid_rusage(pid, 0, ctypes.byref(r)) != 0:
            continue
        NAME.value = b""; PATH.value = b""
        libproc.proc_name(pid, NAME, 256)
        libproc.proc_pidpath(pid, PATH, 4096)
        out[pid] = (NAME.value.decode(errors="replace") or "?", PATH.value.decode(errors="replace"),
                    (r.user + r.system) * ABS_NS)
    return out


def wine_root():
    """The folder of the Wine the launcher uses (tools/macos/victory.sh: WINE, else target/wine-cx/bin/wine)."""
    repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    wine = os.environ.get("WINE") or os.path.join(repo, "target/wine-cx/bin/wine")
    if not os.path.isabs(wine):
        wine = os.path.join(repo, wine)
    return os.path.realpath(os.path.dirname(os.path.dirname(wine))) + "/"


ROOT = wine_root()


def kind(name, path):
    if name == "victory.exe":
        return "game"
    if name.startswith("MTLCompilerService"):
        return "mtl"
    # The run's other Wine processes: wineserver (from this Wine), winedevice.exe and the rest (any .exe: Wine runs them
    # from a temporary folder of its own).
    if name.endswith(".exe") or (path and os.path.realpath(path).startswith(ROOT)):
        return "wine"
    return "user_other"


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def game_pid(procs):
    return next((pid for pid, (name, _, _) in procs.items() if name == "victory.exe"), None)


def cpu_ns(pid):
    r = Rusage()
    return (r.user + r.system) * ABS_NS if libproc.proc_pid_rusage(pid, 0, ctypes.byref(r)) == 0 else None


def window(c0, p0, t0, last):
    """Count from the snapshot (c0, p0, t0) until now; returns the fields of a line and the new snapshot. `last`: the
    latest reading of the game's, Wine's and MTLCompilerService's processes, for those that ended inside the window."""
    c1, p1, t1 = busy_ticks(), processes(), time.monotonic()
    for pid, ns in last.items():
        if pid not in p1 and pid in p0:
            p1 = dict(p1); p1[pid] = (p0[pid][0], p0[pid][1], ns)
    dt = max(t1 - t0, 1e-3)
    host = sum((b1 - b0) / max(1, a1 - a0) for (b1, a1), (b0, a0) in zip(c1, c0)) if c0 and c1 else float("nan")
    sums = {"game": 0.0, "wine": 0.0, "mtl": 0.0, "user_other": 0.0, "self": 0.0}
    other = {}
    me = os.getpid()
    for pid, (name, path, ns1) in p1.items():
        ns0 = p0[pid][2] if pid in p0 and p0[pid][0] == name else 0.0  # a new process: all its time is in this window
        cores = max(0.0, ns1 - ns0) / 1e9 / dt
        k = "self" if pid == me else kind(name, path)
        sums[k] += cores
        if k == "user_other":
            other[name] = other.get(name, 0.0) + cores
    readable = sum(sums.values())
    top = sorted(other.items(), key=lambda kv: -kv[1])[:3]
    f = dict(sums, win=dt, host=host, host_other=host - readable,
             top=",".join(f"{n.replace(' ', '_').replace(',', '_')}:{c:.2f}" for n, c in top))
    return f, (c1, p1, t1)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    log, launcher = sys.argv[1], int(sys.argv[2])
    out = (log[:-4] if log.endswith(".log") else log) + ".cpu.txt"
    waited = 0.0
    while True:
        p = processes()
        game = game_pid(p)
        if game:
            break
        if waited > 600 or not alive(launcher):
            return
        time.sleep(1); waited += 1
    snap = (busy_ticks(), p, time.monotonic())
    start = snap[2]
    watched = lambda procs: [pid for pid, (name, path, _) in procs.items() if kind(name, path) in ("game", "wine", "mtl")]
    rows = []
    with open(out, "a") as fh:
        while True:
            deadline = snap[2] + WINDOW
            ended = False
            last = {}
            while time.monotonic() < deadline:
                time.sleep(min(5.0, max(0.0, deadline - time.monotonic())))
                for pid in watched(snap[1]):
                    ns = cpu_ns(pid)
                    if ns is not None:
                        last[pid] = ns
                if not alive(game):
                    ended = True
                    break
            f, snap = window(*snap, last)
            rows.append(f)
            fh.write(f"cpu_load t={snap[2] - start:.0f} at={time.strftime('%H:%M:%S')} win={f['win']:.1f} "
                     f"host={f['host']:.2f} game={f['game']:.2f} wine={f['wine']:.2f} mtl={f['mtl']:.2f} "
                     f"user_other={f['user_other']:.2f} host_other={f['host_other']:.2f} self={f['self']:.2f} "
                     f"top={f['top'] or '-'}\n")
            fh.flush()
            if ended:
                break
    total = sum(r["win"] for r in rows)
    mean = lambda k: sum(r[k] * r["win"] for r in rows) / total
    peak = lambda k: max(r[k] for r in rows)
    with open(log, "a") as fh:
        fh.write(f"cpu_load summary: minutes={len(rows)} user_other mean={mean('user_other'):.2f} max={peak('user_other'):.2f} "
                 f"host_other mean={mean('host_other'):.2f} max={peak('host_other'):.2f} game mean={mean('game'):.2f} "
                 f"self mean={mean('self'):.2f}\n")


main()
