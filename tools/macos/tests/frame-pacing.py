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
assert walk["missing_title_puts"] == 2 and walk["observed_title_put"] is None
car = pacing["report"](frames, steps, (2, 2))
assert car["observed_title_put"]["p99_ms"] == 200 and car["title_handoff"]["ge200"] == 1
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
assert display["ge90"] == 1 and display["ge100"] == 0
assert display["one_percent_low_fps"] == round(1000 / 91.6, 3)
assert pacing["gaps"]([1, 1.0899, 1.1799, 1.2699])["ge90"] == 2
# Include ties, and use two intervals at 101 samples. The longest gap crosses a missing callback.
tail = pacing["gaps"]([i / 100 + 2 for i in range(99)] + [2.98, 3.08, 0, 3.38])
assert tail["intervals"] == 101 and tail["equal_times"] == 1
assert tail["one_percent_low_fps"] == 5.0 and tail["local_25ms"] == 2
assert pacing["read"]([sample(1, "title", 2.0, 2.01)])[2] is None
unordered, _, _ = pacing["read"]([
    sample(9, "title", 4.2, 4.31, " put 4.12 woke 4.13"),
    sample(4, "title", 4.0, 4.11, " put 3.92 woke 3.93"),
    sample(7, "made", 4.1, 4.08),
    sample(6, "title", 4.05, 0, " put 3.92 woke 3.93"),
    sample(8, "made", 4.15, 4.31),
])
details = pacing["report"](unordered, [])
assert details["equal_shown"] == details["shown_inversions_by_id"] == 1
assert details["missing_callbacks"] == details["unshown"] == 1
assert details["repeated_title_puts"] == 1 and details["observed_title_put"]["intervals"] == 1
assert details["all_display"]["intervals"] == 3 and details["all_display"]["max_ms"] == 200
try:
    pacing["read"]([sample(3, "title", 2.0, 2.1), sample(3, "title", 2.1, 2.2)])
except ValueError as error:
    assert "duplicate picture" in str(error)
else:
    raise AssertionError("a repeated picture ID must be accounted for before comparing two log files")
assert pacing["report"](frames, steps[::2], (1, 2))["unreported_steps"] == [2]
assert car["observed_title_put"]["ge125"] == 1 and car["observed_title_put"]["ge500"] == 0
print("Frame pacing measurements passed")
