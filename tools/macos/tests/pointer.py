#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Is the mouse pointer gone over the title's window, and back everywhere else (VICTORY_HIDE_CURSOR)?

usage: tools/macos/tests/pointer.py

Shows a window of the kind the title gets, 640x400, twice for a few seconds, and looks at macOS's own pointer from outside:
with the window in front, with another application in front, and with the window in front again, the pointer not touched by a
hand in between (a game played with a controller). The first time without the switch: the arrow has to be there, or the test
sees nothing. Takes the focus for some ten seconds in all. Leave the mouse alone meanwhile: a step in which a hand moved it is
tried again, up to four times.
"""
import ctypes as C
import os
import plistlib
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
NAME = "modules::lifecycle::tests::a_window_for_a_look_at_the_pointer"
P = C.c_void_p


def function(library, name, result, *arguments):
    f = getattr(library, name)
    f.restype, f.argtypes = result, arguments
    return f


frameworks = "/System/Library/Frameworks/"
cg = C.CDLL(frameworks + "CoreGraphics.framework/CoreGraphics")
cf = C.CDLL(frameworks + "CoreFoundation.framework/CoreFoundation")
C.CDLL(frameworks + "AppKit.framework/AppKit")
objc = C.CDLL("/usr/lib/libobjc.A.dylib")
visible = function(cg, "CGCursorIsVisible", C.c_int)
idle = function(cg, "CGEventSourceSecondsSinceLastEventType", C.c_double, C.c_int32, C.c_uint32)
listed = function(cg, "CGWindowListCopyWindowInfo", P, C.c_uint32, C.c_uint32)
encoded = function(cf, "CFPropertyListCreateData", P, P, P, C.c_long, C.c_long, P)
data = function(cf, "CFDataGetBytePtr", P, P)
size = function(cf, "CFDataGetLength", C.c_long, P)
release = function(cf, "CFRelease", None, P)
MOVED = 5  # kCGEventMouseMoved


def windows():
    """The windows on the screen, from the front."""
    found = listed(1, 0)
    if not found:
        return []
    packed = encoded(None, found, 200, 0, None)
    release(found)
    if not packed:
        return []
    try:
        return [w for w in plistlib.loads(C.string_at(data(packed), size(packed))) if w.get("kCGWindowLayer") == 0]
    finally:
        release(packed)


def activate(pid):
    name = function(objc, "sel_registerName", P, C.c_char_p)
    kind = function(objc, "objc_getClass", P, C.c_char_p)
    send = C.cast(objc.objc_msgSend, P).value
    app = C.CFUNCTYPE(P, P, P, C.c_int)(send)(
        kind(b"NSRunningApplication"), name(b"runningApplicationWithProcessIdentifier:"), pid)
    return bool(app) and C.CFUNCTYPE(C.c_bool, P, P, C.c_ulong)(send)(app, name(b"activateWithOptions:"), 3)


def front():
    """The process whose window lies in front."""
    seen = windows()
    return seen[0]["kCGWindowOwnerPID"] if seen else None


def until(wanted, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if wanted():
            return True
        time.sleep(0.05)
    return False


def look(switch):
    """What the pointer does with the switch at `switch`: a list of (where, visible, or why it is not known)."""
    before = {w["kCGWindowOwnerPID"] for w in windows()}
    other = front()
    stop = Path(tempfile.mkdtemp(prefix="pointer.")) / "stop"
    env = dict(os.environ, VICTORY_HIDE_CURSOR=switch, VICTORY_POINTER_SECONDS="40", WINEMSYNC="1",
               VICTORY_POINTER_STOP="Z:" + str(stop).replace("/", "\\"), CARGO_PROFILE_TEST_DEBUG="0")
    test = subprocess.Popen(
        [ROOT / "tools/macos/test-wine.sh", "-p", "victory-hle", "--lib", "--", "--ignored", "--exact", NAME],
        cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    ours = []

    def shown():
        ours[:] = [w["kCGWindowOwnerPID"] for w in windows()
                   if w["kCGWindowOwnerPID"] not in before and w["kCGWindowBounds"]["Width"] >= 600]
        return ours or test.poll() is not None

    until(shown, 400)
    if not ours:
        sys.exit("the window did not come up:\n" + test.communicate()[0][-2000:])
    us, seen = ours[0], []

    def step(pid):
        """Brings `pid` to the front and looks at the pointer once it has lain still there."""
        # (macOS does not always follow the first time it is asked.)
        if not any(front() == pid or (activate(pid) and until(lambda: front() == pid, 0.8)) for _ in range(5)):
            return "it did not come to the front"
        time.sleep(0.8)
        shows = bool(visible())
        if front() != pid:
            return "something else came to the front"
        return "a hand moved the mouse" if idle(1, MOVED) < 0.8 else shows

    for where, pid, away in (("in front", us, other), ("behind", other, us), ("in front again", us, other)):
        for _ in range(4):
            shows = step(pid)
            if isinstance(shows, bool) or test.poll() is not None:
                break
            step(away)
        seen.append((where, shows))
    activate(other)
    stop.touch()
    said = test.communicate()[0]
    stop.unlink()
    stop.parent.rmdir()
    if test.returncode:
        sys.exit(said[-2000:])
    return seen


def main():
    wrong = unknown = 0
    for switch, wanted in (("0", (True, True, True)), ("1", (False, True, False))):
        for (where, shows), right in zip(look(switch), wanted):
            if isinstance(shows, bool):
                wrong += shows != right
                told = ("an arrow" if shows else "no arrow") + ("" if shows == right else ": WRONG")
            else:
                unknown += 1
                told = f"not known: {shows}"
            print(f"VICTORY_HIDE_CURSOR={switch}, the window {where}: {told}", flush=True)
        time.sleep(1)
    sys.exit(1 if wrong else 2 if unknown else 0)


main()
