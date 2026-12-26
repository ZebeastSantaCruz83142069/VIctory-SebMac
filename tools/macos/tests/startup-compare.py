"""Exercise the startup comparison with synthetic logs: no title data, no real machine or player."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

if not __debug__:
    raise SystemExit("Startup comparison tests require Python assertions. Remove -O and unset PYTHONOPTIMIZE.")

TOOL = Path(__file__).resolve().parents[1] / "startup-compare.py"
tool = runpy.run_path(str(TOOL))
read, verdict, differing = tool["read"], tool["verdict"], tool["differing"]
HOST = "synthetic-host.invalid"


def stamp(s):
    return f"2001-02-03T04:{int(s) // 60:02}:{s % 60:09.6f}Z  INFO "


def log(world=True, stop=None, end=60.0, reader=2.3, colour=False, switches=(), floor=None, up=None, unsaid=()):
    """A start in miniature. `stop`: the step it never gets to. `reader`: when the idle reader orders its first read."""
    late = reader - 2.3
    steps = [
        ("runtime", 0.5, "x: InitializeApiImplEx2 version=1 build=2 flags=2 options=0x0"),
        ("input", 0.7, "x: GameInputCreate"),
        ("file", 0.8, r"x: dstorage: file opened path=\\?\C:\Users\synthetic\a.bin"),
        ("reads", 1.5, "x: dstorage: inflate cache (VICTORY_DSTORAGE_INFLATE_CACHE) requests=1024 hits=0 reused_mib=0"),
        ("idle", 1.8, "x: VICTORY_THREAD_PRIORITY: the title set a thread's priority n=1 thread=11 asked=-15 given=-2 ok=1"),
        ("idle", 1.8, "x: VICTORY_THREAD_PRIORITY: the title set a thread's priority n=2 thread=12 asked=-15 given=-2 ok=1"),
        ("sound", 2.2, "x: audio DSP connected base_length=1"),
        ("reader", reader, "x: VICTORY_THREAD_PRIORITY: a thread of the title's is lifted thread=11 part=Orderer asked=-15 given=0 again=false"),
        ("lookup", reader + 0.03, f"x: network name lookup blocked destination={HOST}"),
        ("user", late + 3.1, "x: XUserAddAsync: the offline local user options=1"),
        ("upscaler", late + 4.7, "x: FidelityFX probe: the title made an upscaler context flags=0x29"),
        ("menu", late + 8.1, "x: VICTORY_KEYS menu: Enter press 1 at 4.0 s after input came up (frame 9: 11 draws; 0 pipelines being made)"),
        ("world", late + 40.0, "x: FidelityFX: first upscaling recorded for the Metal backend's own upscaler"),
    ]
    lines = [f"forjavi-play: started on {HOST}", *(f"switch         {s}" for s in switches), stamp(0) + "x: first line"]
    timed = [(0.5, "x: a line of no step")]
    for key, at, text in steps:
        if key == stop:
            break
        if key not in unsaid:
            timed.append((at, text))
    if up:
        timed.append((0.6, f"x: the computer's time since boot at this start up_s={up}"))
    if floor:
        timed.append((floor, "x: VICTORY_THREAD_PRIORITY: the startup floor ended why=\"world drawn\" threads=1"))
    # A line another thread is only noted with must not make it a reader.
    timed.append((2.6, "x: VICTORY_THREAD_PRIORITY: a thread is left as the title set it thread=13 part=Orderer asked=2"))
    timed += [(t, f"x: metal frame summary frame={int(t * 30)} fps=30.00 frame_ms=33.0 gpu_ms={25.0 if world and t > late + 41 and not stop else 0.4} "
               "pipelines_waiting=0 gpu_errors=0") for t in range(5, int(end) + 1, 5)]
    for at, text in sorted(timed):
        if colour:
            text = text.replace("=", "\x1b[2m=\x1b[0m")
        lines.append(("\x1b[2m" if colour else "") + stamp(at) + text)
    return lines


good = read(log())
assert [k for k in tool["KEYS"] if k in good["steps"]] == tool["KEYS"], good["steps"]
assert good["steps"]["reader"] == 2.3 and good["steps"]["play"] == 50
assert good["idle"] == {11: {"given": -2, "lifted": 2.3}, 12: {"given": -2, "lifted": None}}
assert verdict(good, good)["outcome"] == "reached" and not verdict(good, good)["slow"]

# Colour codes inside key=value hide nothing.
assert read(log(colour=True)) == good

# The black start: the player is registered, presenting goes on, and the upscaler never comes.
black = read(log(stop="upscaler", end=340))
v = verdict(good, black)
assert (v["outcome"], v["step"], v["last"]) == ("stopped", "upscaler", "user"), v
assert 336 < v["waited"] < 337
m = tool["meanwhile"](black, black["steps"]["user"])
assert m["frames"] == 340 * 30 and m["fps"] == 30 and m["last_read"] == 1.5, m

# A log closed soon after says nothing about the step it did not get to.
assert verdict(good, read(log(stop="upscaler", end=20)))["outcome"] == "ended early"
# The reference itself took 31.9 s from the menu to the world: 60 s without it is not yet a stall.
v = verdict(good, read(log(stop="world", end=68)))
assert (v["outcome"], v["step"]) == ("ended early", "world"), v
assert verdict(good, read(log(stop="world", end=140)))["outcome"] == "stopped"

# A start that got there late is told apart from one that never did.
late = verdict(good, read(log(reader=62.3, end=140)))
assert late["outcome"] == "reached" and late["slow"].keys() == {"reader"} and 60 <= late["slow"]["reader"] < 61, late

# A step whose line alone is missing is not where the start stopped.
v = verdict(good, read(log(unsaid={"lookup"})))
assert v["outcome"] == "reached" and v["unsaid"] == "lookup", v
v = verdict(good, read(log(unsaid={"lookup"}, stop="upscaler", end=100)))
assert (v["outcome"], v["step"], v["unsaid"]) == ("stopped", "upscaler", "lookup"), v

assert read(log(floor=9.0))["floor"] == (9.0, "world drawn")
assert (read(log(up=114))["up"], read(log())["up"]) == (114, None)

# Differing switches are named; a path never shows.
a = read(log(switches=["VICTORY_A=1", "VICTORY_B=2", "VICTORY_C=/Users/synthetic/x"]))
b = read(log(switches=["VICTORY_A=1", "VICTORY_B=3", r"VICTORY_C=C:\synthetic", "VICTORY_D=4"]))
assert differing(a, b) == {"VICTORY_B": ("2", "3"), "VICTORY_C": ("<path>", "<path>"), "VICTORY_D": ("unset", "4")}
assert differing(a, a) == {}

# The program itself: its table, its exit status, and nothing private in either form.
with tempfile.TemporaryDirectory() as tmp:
    def saved(name, lines):
        path = Path(tmp) / name
        path.write_text("\n".join(lines) + "\n")
        return str(path)
    one = saved("20010203_040500_synthetic_t.log", log(switches=["VICTORY_C=/Users/synthetic/x"]))
    two = saved("20010203_041000_synthetic_t.log", log(stop="upscaler", end=100))
    run = lambda *args: subprocess.run([sys.executable, "-I", "-B", str(TOOL), *args], capture_output=True, text=True)
    alike, apart, data = run(one, one), run(one, two), run(one, two, "--json")
    assert alike.returncode == 0 and "as in the reference" in alike.stdout, alike
    assert apart.returncode == data.returncode == 1, apart
    assert '04:10:00: stopped before "upscaler made"' in apart.stdout, apart.stdout
    assert json.loads(data.stdout)[1]["step"] == "upscaler"
    for text in (alike.stdout, apart.stdout, data.stdout):
        assert HOST not in text and "synthetic" not in text and tmp not in text, text
print("Startup comparison passed")
