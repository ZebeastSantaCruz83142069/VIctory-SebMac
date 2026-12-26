"""Exercise the log reader with synthetic activity and no title input."""
from pathlib import Path
import runpy

if not __debug__:
    raise SystemExit("Frame pacing tests require Python assertions. Remove -O and unset PYTHONOPTIMIZE.")

pacing = runpy.run_path(str(Path(__file__).resolve().parents[1] / "frame-pacing.py"))


def sample(n, kind, when, shown, extra=""):
    return f"framegen times: {n} {kind} handed {when} hold 0.0000 shown {shown} own 1 pace 2{extra}"


frames, steps, errors = pacing["read"]([
    "pilot: t 1.0 step 1: walk",
    sample(1, "title", 2.0, 2.01),
    sample(3, "title", 2.1, 2.11),
    sample(2, "made", 2.05, 2.06),
    "pilot: t 2.0 step 2: car",
    sample(4, "title", 2.2, 2.21, " put 2.18 woke 2.19"),
    sample(5, "made", 2.25, 0),
    sample(7, "title", 2.4, 2.41, " put 2.38 woke 2.39"),
    "pilot: t 3.0 step 3: drive",
    "metal frame summary gpu_errors=2",
])
assert errors == 2
walk = pacing["report"](frames, steps, (1, 1))
assert walk["actions"] == ["walk"] and walk["title_handoff"]["fps"] == 10
assert walk["all_display"]["fps"] == 20 and walk["generated_shown"] == 1
assert walk["title_display"]["ge100"] == 1 and "producer" not in walk
car = pacing["report"](frames, steps, (2, 2))
assert car["producer"]["p99_ms"] == 200 and car["title_handoff"]["ge200"] == 1
assert car["all_display"]["ge200_per_min"] == 300 and car["generated_shown"] == 0
assert car["unshown"] == car["missing_callbacks"] == 1
try:
    pacing["report"](frames, steps, (2, 3))
except ValueError as e:
    assert "missing boundary" in str(e)
else:
    raise AssertionError("accepted a truncated segment")
# A missing visible neighbor must never remove the following long gap.
display = pacing["gaps"]([2.1000, 2.1833, 0, 2.2749])
assert display["intervals"] == 2 and display["max_ms"] == 91.6
assert pacing["read"]([sample(1, "title", 2.0, 2.01)])[2] is None
assert pacing["report"](frames, steps[::2], (1, 2))["unreported_steps"] == [2]
assert car["producer"]["ge125"] == 1 and car["producer"]["ge500"] == 0
print("Frame pacing measurements passed")
