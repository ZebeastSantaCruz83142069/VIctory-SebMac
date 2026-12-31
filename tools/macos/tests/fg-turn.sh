#!/bin/sh
# The order in which generated and real pictures go to the display (VICTORY_FRAMEGEN_PACE=seen, with and without
# VICTORY_FRAMEGEN_HAND and VICTORY_FRAMEGEN_ORDER), on a display that is made up: it can lose a picture, answer late, twice
# or out of order, and as CoreAnimation does it holds a lock while it answers: with VICTORY_FRAMEGEN_HAND nothing may be
# presented there. And how even the pictures are while the title is ahead of the GPU by up to three frames.
# The code under test is the shipping code of metal-bridge.sh (FG_WAIT, FG_TURN). Needs macOS, no Metal, no window.
set -eu
src="$(dirname "$0")/../metal-bridge.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#include <assert.h>
#include <math.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include <unistd.h>
typedef unsigned long long u64;
@protocol CAMetalDrawable <NSObject>
- (void)present;
- (void)presentAtTime:(double)at;
@end
static double clock_now = 1000.0; // the made up clock of the single-threaded cases
static _Atomic int real_time;
static double real_now(void) { return (double)clock_gettime_nsec_np(CLOCK_UPTIME_RAW) * 1e-9; }
static unsigned preempt_us;
static void nap(unsigned us)
{
    if (atomic_load(&real_time)) { (usleep)(us); return; }
    clock_now += (us + preempt_us) * 1e-6;
    preempt_us = 0;
}
#define usleep(us) nap(us)
OBJC
    sed -n '/^\/\/ FG_WAIT_BEGIN/,/^\/\/ FG_WAIT_END/p' "$src"
    sed -n '/^\/\/ FG_TURN_BEGIN/,/^\/\/ FG_TURN_END/p' "$src"
    cat <<'OBJC'
static double fg_clock(void) { return atomic_load(&real_time) ? real_now() : clock_now; }
static int order;            // the switch, as fg_submit tells it with a frame
static _Atomic u64 finished; // the newest frame whose pictures the GPU has finished
static int fg_finished(u64 frame) { return atomic_load(&finished) >= frame; }

// What went to the display, in order: pair, generated or not, the time asked for (0: at once).
struct shown { u64 pair; int made; double at, asked; };
static struct shown log_[200000];
static _Atomic int logged, inside;   // `inside`: pictures presented while the display gives its answer
static __thread int answering;
@interface Picture : NSObject <CAMetalDrawable> { @public u64 pair; int made; }
@end
@implementation Picture
- (void)presentAtTime:(double)at { if (answering) atomic_fetch_add(&inside, 1); int i = atomic_fetch_add(&logged, 1); assert(i < 200000); log_[i] = (struct shown){ pair, made, at, fg_clock() }; }
- (void)present { [self presentAtTime:0.0]; }
@end
static Picture *picture(u64 pair, int made) { Picture *p = [Picture new]; p->pair = pair; p->made = made; return p; }
static int hand; // the switch, as fg_show passes it on
static void settle(void) { dispatch_sync(fg_hand_queue, ^{}); }
static void seen(u64 pair, double at) // the display's answer to a generated picture
{
    answering = 1; fg_turn_seen(pair, at, hand); answering = 0;
    if (!atomic_load(&real_time)) settle();
}
static void shown(u64 pair, double at, double half) { answering = 1; fg_turn_shown(pair, at, half); answering = 0; }
static void reset(void)
{
    settle();
    fg_turn.drawable = nil; fg_turn.pair = fg_turn.frame = 0; fg_turn.half = 0; fg_turn.order = 0;
    fg_waiting_n = 0; atomic_store(&finished, 0);
    fg_seen_pair = fg_pair = fg_timed_pair = fg_shown_pair = fg_gone_pair = fg_late_pair = fg_at_work = 0;
    fg_seen_at = fg_lead = fg_due = fg_made_when = fg_made_hold = 0;
    fg_watch_min = 0.014;
    fg_made_pair = fg_lag_n = 0; memset(fg_lags, 0, sizeof fg_lags);
    atomic_store(&fg_turn_going, 0); atomic_store(&fg_newest, 0);
    atomic_store(&fg_n_lost, 0); atomic_store(&fg_n_hurried, 0); atomic_store(&fg_n_early, 0); atomic_store(&fg_n_unseen, 0);
    atomic_store(&logged, 0); atomic_store(&inside, 0);
}
static void title(u64 pair, double half) // as fg_show leaves a title's frame that has a generated one before it
{
    os_unfair_lock_lock(&fg_turn_lock);
    fg_turn.drawable = picture(pair, 0); fg_turn.half = half; fg_turn.pair = pair; fg_turn.frame = pair; fg_turn.order = order;
    os_unfair_lock_unlock(&fg_turn_lock);
    fg_turn_go(0);
}
static void made(u64 pair) { [picture(pair, 1) present]; } // a generated one goes with its command buffer
// Its completed handler: in how long it is due. (fg_show calls fg_made_late when the wait after that is over, too.)
static double due_in(double hold)
{
    const double wait = fg_made_done(fg_made_pair + 1, hold, 0);
    os_unfair_lock_lock(&fg_turn_lock);
    const double due = wait - fg_seen_wait();
    os_unfair_lock_unlock(&fg_turn_lock);
    return due;
}
#define NEAR(a, b) assert(fabs((a) - (b)) < 1e-6)
// `n` pairs on a display that says `lag` after the time a generated picture was due that it showed it. How long the next is waited for.
static double wait_after(int n, double lag)
{
    static u64 pair;
    if (pair <= fg_seen_pair) pair = fg_seen_pair;
    for (int i = 0; i < n; i++) {
        pair++;
        fg_due = 0; // due at once
        made(pair);
        (void)fg_made_done(pair, 0.025, 0);
        title(pair, 0.030);
        clock_now += lag;
        seen(pair, clock_now);
        clock_now += 0.040;
    }
    return fg_seen_wait();
}

static void cases(void)
{
    // An even pair: the title's frame half a frame after its generated one was seen, neither before nor twice.
    reset();
    double at = clock_now + 0.027;
    made(1);
    title(1, 0.030);
    assert(logged == 1 && log_[0].made);
    seen(1, at);
    assert(logged == 2 && !log_[1].made);
    NEAR(log_[1].at, at + 0.030);
    NEAR(fg_due, at + 0.030);
    shown(1, at + 0.031, 0.030);
    NEAR(fg_due, at + 0.031); // where it really was
    assert(fg_made_late(1) == 0.0); // its watch runs out later: nothing is left to do
    assert(logged == 2 && fg_n_unseen == 0);

    // A generated picture is due a hold after the title's frame before it; now, if that has passed, if nothing is known
    // of that frame, or if its time is none (a clock that jumped).
    reset();
    fg_due = clock_now + 0.005;
    NEAR(due_in(0.025), 0.030);
    fg_due = clock_now - 0.040;
    NEAR(due_in(0.025), 0);
    fg_due = 0;
    NEAR(due_in(0.025), 0);
    fg_due = clock_now + 30;
    NEAR(due_in(0.025), 0);

    // A lead learnt for presentAtTime only changes absolute title
    // submission. A relative hold starts at the previous shown title.
    for (int d = -1; d <= 1; d += 2) {
        reset();
        fg_lead = d * 0.008;
        shown(1, clock_now - 0.005, 0.0);
        const double remaining = fg_made_done(2, 0.025, 0);
        if (fabs(remaining - (0.020 + 0.014)) > 1e-6) {
            fprintf(stderr, "relative hold due in %.3f ms instead of 20.0 when absolute lead is %+.1f ms\n",
                    (remaining - 0.014) * 1e3, fg_lead * 1e3);
            exit(1);
        }
        // The actual preceding title was later than its estimate.
        reset();
        fg_lead = d * 0.008;
        (void)fg_made_done(2, 0.025, 0);
        clock_now += 0.010;
        shown(1, clock_now - 0.002, 0.0);
        clock_now += 0.004;
        NEAR(fg_made_late(2), 0.019 + 0.014);
    }

    // The display never says that it showed the generated picture. The title's frame waits for the watch and no longer, and
    // goes at once: that is what brings the other one to the screen.
    reset();
    made(1);
    title(1, 0.030);
    assert(logged == 1);
    fg_made_late(1);
    assert(logged == 2 && !log_[1].made && log_[1].at == 0.0 && fg_n_unseen == 1 && fg_n_hurried == 1);
    NEAR(fg_due, clock_now);
    seen(1, clock_now + 0.005); // it is on the screen now: the frame is not shown a second time,
    fg_turn_go(1);
    assert(logged == 2);
    shown(1, clock_now + 0.009, 0.030); // and how late it was says nothing about the display
    assert(fg_lead == 0.0 && fg_timed_pair == 0);
    // Two newer frames are waiting: at once. With VICTORY_FRAMEGEN_ORDER=1 they wait their turn and this one goes at its
    // time, unless the GPU has finished the next one already.
    for (u64 done = 1; done <= 2; done++) {
        reset();
        made(1);
        title(1, 0.030);
        atomic_store(&fg_newest, 3);
        atomic_store(&finished, done);
        at = clock_now;
        seen(1, at);
        const int hurried = !order || done == 2;
        assert(logged == 2 && fg_n_early == (u64)hurried && fg_n_unseen == 0);
        NEAR(log_[1].at, hurried ? 0.0 : at + 0.030);
    }
    // The same when the watch runs out before the title's frame is there.
    reset();
    made(1);
    fg_made_late(1);
    title(1, 0.030);
    assert(logged == 2 && !log_[1].made);
    // That was this pair's; the next one waits for its own picture again.
    made(2);
    title(2, 0.030);
    assert(logged == 3);
    // A watch from before says nothing about the pair that waits now.
    fg_made_late(1);
    assert(logged == 3 && fg_n_unseen == 1);

    // The frame before was seen only after the GPU had finished the next generated picture, so that one is due later than its
    // watch knew: it looks again, and gives up as long after the right time. Here a frame without a generated one, shown at 12 ms;
    reset();
    double from = clock_now;
    made(2);
    clock_now = from + 0.005;
    NEAR(fg_made_done(2, 0.030, 0), 0.014);
    title(2, 0.030);
    clock_now = from + 0.012;
    shown(1, clock_now, 0.0);
    clock_now = from + 0.019;
    NEAR(fg_made_late(2), 0.012 + 0.030 + 0.014 - 0.019);
    assert(logged == 1 && fg_n_unseen == 0);
    clock_now = from + 0.0565;
    assert(fg_made_done(1, 0.025, 0) == 0.0 && fg_made_pair == 2);
    shown(1, clock_now, 0.0);
    NEAR(fg_due, from + 0.012);
    assert(fg_made_late(2) == 0.0 && logged == 2 && log_[1].at == 0.0 && fg_n_unseen == 1);
    // and here a title's frame that came 20 ms after its time. This time the picture is seen before the watch looks again.
    reset();
    from = clock_now;
    made(1);
    title(1, 0.030);
    seen(1, from);
    made(2);
    clock_now = from + 0.010;
    NEAR(fg_made_done(2, 0.025, 0), 0.045 + 0.014);
    title(2, 0.030);
    clock_now = from + 0.050;
    shown(1, clock_now, 0.030);
    clock_now = from + 0.069;
    const double more = fg_made_late(2);
    assert(more > 0.010 && more < 0.021 && logged == 3 && fg_n_unseen == 0);
    seen(2, from + 0.075);
    assert(logged == 4 && log_[3].at > clock_now && fg_n_unseen == 0);
    clock_now = from + 0.069 + more;
    assert(fg_made_late(2) == 0.0 && logged == 4 && fg_n_unseen == 0);
    // A time further away than any hold is a clock gone wrong: no longer wait for that.
    reset();
    made(1);
    (void)fg_made_done(1, 0.025, 0);
    title(1, 0.030);
    fg_due = clock_now + 30;
    assert(fg_made_late(1) == 0.0 && logged == 2 && fg_n_unseen == 1);

    // A completion after a positive answer does not arm another watch. Repeated callbacks must not retime a newer frame.
    reset();
    made(1);
    title(1, 0.030);
    seen(1, clock_now);
    assert(fg_made_done(1, 0.025, 0) == 0.0);
    shown(2, clock_now + 0.045, 0.0);
    shown(1, clock_now + 0.080, 0.030);
    NEAR(fg_due, clock_now + 0.045);
    assert(fg_lead == 0.0);
    made(3);
    (void)fg_made_done(3, 0.025, 0);
    assert(fg_made_done(3, 0.010, 0) == 0.0);
    clock_now += 0.1;
    assert(fg_made_late(3) == 0.0 && fg_n_unseen == 1);
    assert(fg_made_late(3) == 0.0 && fg_n_unseen == 1);
    title(3, 0.030);
    assert(logged == 4);
    // The display dropped the generated picture (a time of 0): the title's frame goes at once.
    reset();
    made(1);
    title(1, 0.030);
    seen(1, 0.0);
    assert(logged == 2 && log_[1].at == 0.0 && fg_timed_pair == 0);
    // Such a frame teaches nothing about how late the display is.
    shown(1, clock_now + 0.5, 0.030);
    assert(fg_lead == 0.0);

    // Answers out of order: the older one neither rewinds the pair nor lets the newer title's frame go.
    reset();
    made(5);
    title(5, 0.030);
    seen(4, clock_now + 0.001);
    assert(logged == 1);
    at = clock_now + 0.002;
    seen(5, at);
    NEAR(log_[1].at, at + 0.030);
    seen(4, clock_now + 9);
    NEAR(fg_seen_at, at);
    fg_due = clock_now + 1;
    shown(4, clock_now + 7, 0.030); // a title's frame from before the last one handed over
    NEAR(fg_due, clock_now + 1);

    // A coalesced pair or a clock that steps back cannot teach us the
    // display lead. A non-finite timestamp cannot be a target.
    for (int i = 0; i < 2; ++i) {
        reset();
        made(1);
        title(1, 0.020);
        seen(1, clock_now);
        shown(1, clock_now - i * 0.001, 0.020);
        assert(fg_lead == 0.0 && logged == 2);
        NEAR(fg_due, i ? clock_now + 0.020 : clock_now);
    }
    for (int i = 0; i < 3; ++i) {
        reset();
        const double invalid[] = { INFINITY, -INFINITY, NAN };
        made(1);
        title(1, 0.020);
        seen(1, invalid[i]);
        assert(logged == 2 && log_[1].at == 0.0 && fg_timed_pair == 0);
        assert(fg_seen_at == 0.0 && isfinite(fg_due));
        double due = fg_due;
        shown(1, invalid[i], 0.020);
        assert(!fg_shown_pair && fg_lead == 0.0 && fg_due == due);
        shown(1, clock_now + 0.030, 0.020);
        NEAR(fg_due, clock_now + 0.030);
    }

    // If Core Animation has answered but the serial handoff queue is
    // stalled, the display thread can use the answer immediately.
    if (hand) for (int i = 0; i < 2; ++i) {
        reset();
        made(1);
        title(1, 0.030);
        dispatch_suspend(fg_hand_queue);
        double received = clock_now;
        answering = 1;
        fg_turn_seen(1, i ? received : 0.0, 1);
        answering = 0;
        assert(logged == 1);
        fg_turn_first();
        assert(logged == 2 && !log_[1].made && log_[1].pair == 1);
        NEAR(log_[1].at, i ? received + 0.030 : 0.0);
        NEAR(log_[1].asked, received);
        assert(clock_now == received && !fg_n_hurried && !inside);
        dispatch_resume(fg_hand_queue);
        settle();
        assert(logged == 2);
    }
    reset();
    made(1);
    title(1, 0.030);
    fg_late_pair = 1;
    double late_before = clock_now;
    fg_turn_first();
    assert(clock_now == late_before && fg_n_hurried == 1 && logged == 2 && !log_[1].made);

    // VICTORY_METAL_AB=made_time: a generated picture's own time is the title's before it and the hold, asked for as much
    // earlier as the display is late. If nobody knows when that title's frame is due, or a clock jumped, a hold it is.
    reset();
    fg_lead = 0.004;
    fg_due = clock_now + 0.025;
    NEAR(fg_made_time(0.0235), clock_now + 0.025 + 0.0235 - 0.004);
    assert(fg_made_time(0.0) == 0.0);
    fg_due = 0;
    assert(fg_made_time(0.0235) == 0.0);
    fg_due = clock_now - 0.030;
    assert(fg_made_time(0.0235) == 0.0);
    fg_due = clock_now + 30;
    assert(fg_made_time(0.0235) == 0.0);

    // Before another picture is handed over the waiting one goes, after 25 ms if nothing is heard (both ways alike).
    reset();
    title(1, 0.030);
    double before = clock_now;
    fg_turn_first();
    assert(logged == 1 && clock_now - before > 0.024 && clock_now - before < 0.030 && fg_n_hurried == 1);
    before = clock_now;
    fg_turn_first(); // nothing waits
    assert(logged == 1 && clock_now == before);
    // One oversleep consumes the budget, even if fewer than 100 polls ran.
    // With no callback we must still release the pending title exactly once.
    const unsigned delayed[] = { 16130, 41000 };
    for (int i = 0; i < 2; i++) {
        reset();
        title(1, 0.030);
        before = clock_now;
        preempt_us = delayed[i];
        fg_turn_first();
        const double elapsed = clock_now - before;
        const double expected = fmax(0.025, (delayed[i] + 250) * 1e-6);
        if (fabs(elapsed - expected) > 0.000002 || preempt_us || logged != 1 ||
            fg_turn.drawable || fg_n_hurried != 1) {
            fprintf(stderr, "Delayed wake %u us, elapsed %.3f ms, expected %.3f ms\n",
                    delayed[i], elapsed * 1000.0, expected * 1000.0);
            exit(1);
        }
        seen(1, clock_now);
        assert(logged == 1);
    }

    // How late the display is, learnt and asked for less, stays within two steps of 1/240 s.
    reset();
    for (u64 i = 1; i <= 400; i++) {
        made(i);
        title(i, 0.030);
        seen(i, clock_now);
        shown(i, clock_now + 0.030 + 0.020, 0.030);
        clock_now += 0.060;
    }
    assert(fg_lead <= 0.0085 + 1e-9 && fg_lead > 0.008);
    assert(logged == 800);
    assert(atomic_load(&inside) == (hand ? 0 : 400)); // the older way presents each title's frame inside the answer

    // A title's frame without a generated one (a cut, a menu) goes with its command buffer. The next pair's watch starts
    // from it, and it teaches nothing about how late the display is.
    reset();
    shown(3, clock_now + 0.004, 0.0);
    NEAR(fg_due, clock_now + 0.004);
    NEAR(due_in(0.025), 0.029);
    assert(fg_lead == 0.0);
}

// The wait follows the display: 14 ms at 120 Hz, longer where its steps are, never so long that the screen seems to stop.
static void waits(void)
{
    reset();
    NEAR(wait_after(14, 0.020), 0.014);             // too few to go by
    if (!hand) { NEAR(wait_after(40, 0.020), 0.014); assert(fg_lag_n == 0); return; } // the older way learns nothing
    NEAR(wait_after(1, 0.020), 0.035);              // 40 ms would be: the limit
    NEAR(wait_after(15, 0.006), 0.014);             // this Mac at 120 Hz
    NEAR(wait_after(7, 0.060), 0.014);              // seven of fifteen that got stuck change nothing
    reset();
    for (int i = 0; i < 8; i++) { (void)wait_after(1, 0.004 + 0.0002 * i); (void)wait_after(1, 0.021 - 0.0002 * i); }
    assert(fg_seen_wait() > 0.014 && fg_seen_wait() <= 0.035); // 60 Hz: anywhere in a step of 16.7 ms, and the way there
    NEAR(wait_after(15, 0.0125), 0.025);
    // One the display dropped, one of another pair and one shown before its time teach nothing wrong.
    const u64 n = fg_lag_n, pair = fg_seen_pair;
    (void)fg_made_done(pair + 1, 0.025, 0); seen(pair + 1, 0.0);
    seen(pair + 2, clock_now);
    assert(fg_lag_n == n);
    fg_due = clock_now + 0.005;
    NEAR(fg_made_done(pair + 3, 0.025, 0), 0.055);
    clock_now += 0.020;
    seen(pair + 3, clock_now);
    assert(fg_lag_n == n + 1 && fg_lags[n % FG_LAGS] == 0.0);

    // A callback after one slow display step still owns the pair. A
    // missing one must never strand the title or release it twice.
    reset();
    made(1);
    NEAR(fg_made_done(1, 0.0, 1), 0.018);
    title(1, 0.028);
    clock_now += 0.016;
    seen(1, clock_now); settle();
    assert(logged == 2 && fg_n_unseen == 0);
    assert(fg_made_late(1) == 0.0 && fg_n_unseen == 0);
    reset();
    made(1);
    NEAR(fg_made_done(1, 0.0, 1), 0.018);
    title(1, 0.028);
    clock_now += 0.018;
    assert(fg_made_late(1) == 0.0 && fg_n_unseen == 1 && logged == 2);
    assert(fg_made_late(1) == 0.0 && fg_n_unseen == 1 && logged == 2);
    reset();
    NEAR(wait_after(15, 0.006), 0.014);
    fg_due=0;
    NEAR(fg_made_done(fg_seen_pair+1, 0.0, 1), 0.018);
    assert(fg_made_done(fg_seen_pair+1, 0.0, 0)==0.0);
    NEAR(fg_seen_wait(), 0.018);
    reset();
}

// A title that is ahead of the GPU: it tells of a frame every `every` seconds, and the pictures are there `behind` later. The
// queue and the hand-over are the shipping ones, the rest of the display thread is as in fg_thread. The display has steps of
// 1/240 s, keeps a picture for two of them at least, and shows nothing new for `still` seconds from `stop` on.
enum { FRAMES = 400 };
static _Atomic int reading[FRAMES + 1];
static double from, every, behind, stop, still;
static u64 told;
static double told_at(u64 frame) { return from + (double)frame * every; }
static void tell(double until) // what the title and the GPU have done by then
{
    while (told < FRAMES && told_at(told + 1) <= until) {
        told++;
        atomic_store(&fg_newest, told);
        const struct fg_frame f = { .seq = told, .slot = (int)told, .previous = (int)told - 1, .generated = 1, .order = order,
                                    .dt = every, .middle = every, .put = told_at(told) };
        fg_wait_put(f, order ? FG_WAITING : 1, reading);
    }
    u64 n = atomic_load(&finished);
    while (n < told && told_at(n + 1) + behind <= until) n++;
    atomic_store(&finished, n);
}
static double step_after(double at, double last)
{
    at = fmax(at, last + 1.0 / 120);
    if (at >= from + stop && at < from + stop + still) at = from + stop + still;
    return ceil(at * 240 - 1e-6) / 240;
}
struct rhythm { u64 lost, uneven, pairs; double late[FRAMES + 1]; };
static void play(struct rhythm *r)
{
    reset();
    memset(r, 0, sizeof *r);
    for (int i = 0; i <= FRAMES; i++) atomic_store(&reading[i], 0);
    told = 0;
    from = clock_now + 1;
    const double half = fmin(every * 0.5, 0.05), hold = fmin(every * 0.4, 1.0 / 30);
    double t = told_at(1), made_at = 0, title_at = 0; // the thread's time; when the last two pictures were on the screen
    tell(t);
    struct fg_frame f = fg_wait_take();
    for (u64 last = 0; f.seq < FRAMES - 4;) {
        r->lost += f.seq - last - 1;
        last = f.seq;
        t = fmax(t, made_at); // a drawable is free again once the picture after its own is on the screen
        const double drawn = fmax(t, told_at(f.seq) + behind) + 0.001;
        const double seen_at = step_after(title_at > 0.0 ? fmax(drawn, title_at + hold - fg_lead) : drawn, title_at);
        if (title_at > 0.0 && seen_at - made_at < 0.2) {
            r->pairs++;
            if (fabs((title_at - made_at) - (seen_at - title_at)) * 0.5 > 0.012) r->uneven++;
        }
        t = fmax(t, title_at) + 0.001; // the title's frame is drawn and waits: the thread is done with this one
        const double heard = seen_at + 0.005;
        tell(t);
        const double begun = fg_waiting_n ? t : told_at(told + 1); // when it begins with the next
        struct fg_frame next = f;
        if (begun <= heard) { tell(begun); next = fg_wait_take(); }
        tell(heard);
        clock_now = heard;
        made(f.seq);
        title(f.seq, half);
        seen(f.seq, seen_at);
        const double asked = log_[logged - 1].at;
        assert(logged % 2 == 0 && !log_[logged - 1].made);
        made_at = seen_at;
        title_at = step_after(asked > 0.0 ? asked : heard, seen_at);
        shown(f.seq, title_at, half);
        r->late[f.seq] = title_at - told_at(f.seq);
        if (begun > heard) { tell(begun); next = fg_wait_take(); }
        atomic_fetch_sub(&reading[f.slot], 1); // it lets go of a slot when it begins with the next
        f = next;
        t = begun;
    }
    int pins = 0;
    for (int i = 0; i <= FRAMES; i++) { assert(reading[i] == 0 || reading[i] == 1); pins += reading[i]; }
    assert(pins == 1 + fg_waiting_n); // the one at work and those that wait
}
static void ahead(void)
{
    static struct rhythm r;
    every = 0.0625; stop = still = 0;
    // Most of the time the title has told of the next frame before the pictures of this one are there.
    behind = 1.26 * every;
    play(&r);
    assert(r.pairs > 390 && !r.lost && !r.uneven && !fg_n_early);
    const double usual = r.late[300];
    // Two frames ahead nothing is late either, but every title's frame was hurried.
    behind = 2.05 * every;
    play(&r);
    if (order) assert(r.pairs > 390 && !r.lost && !r.uneven && !fg_n_early); else assert(r.uneven > r.pairs * 9 / 10);
    // Further ahead frames were left out as well.
    behind = 3.2 * every;
    play(&r);
    if (order) assert(r.pairs > 390 && !r.lost && !r.uneven && !fg_n_early); else assert(r.lost > 100);
    // Short frames, where half a pair is little more than a step of the display.
    every = 0.0225; behind = 2.05 * every;
    play(&r);
    if (order) assert(r.pairs > 390 && !r.lost && !r.uneven && !fg_n_early);
    // The display stands still for 0.3 s (at frame 160): the oldest are given up, and the title's frames are soon as
    // recent as before.
    every = 0.0625; behind = 1.26 * every; stop = 10; still = 0.3;
    play(&r);
    assert(r.lost >= 1 && r.lost <= 4 && r.uneven <= 2);
    for (u64 i = 175; i < FRAMES - 4; i++) assert(fabs(r.late[i] - usual) < 0.010);
}

// A display that forgets: what was seen of the reference display in six drives (30 December 2026), made up again. It takes the
// newest picture that is finished and due, drops the older ones, and has steps of 1/240 s, two at least for a picture. A
// picture given with a hold is now and then not looked at again until another one is handed over (0.84% there; every 50th
// here), one given with a time always is (all but 2 of 34,667). That is all this knows of the display: that a generated
// picture with a time is not forgotten either is what VICTORY_METAL_AB=made_time is to find out in the game.
struct given { u64 pair; int made, forgotten; double at, hold, ready; };
struct seen_of { int lost, late, pairs; double worst, off; };
static struct seen_of forgets(int timed)
{
    enum { N = 1000 };
    static struct given q[3 * N];
    static double made_at[N + 2], title_at[N + 2], ready[N + 2], given_at[N + 2], free_at[N + 2];
    memset(made_at, 0, sizeof made_at); memset(title_at, 0, sizeof title_at); memset(free_at, 0, sizeof free_at);
    reset();
    struct seen_of r = { 0 };
    const double pair_s = 0.0588, half = pair_s * 0.5, hold = pair_s * 0.4, start = clock_now + 1, step = 1.0 / 240, tick = 0.0001;
    unsigned seed = 7;
    for (int i = 1; i <= N; i++) {
        ready[i] = start + i * pair_s + (rand_r(&seed) % 4000 - 2000) * 1e-6; // when the GPU has finished it: up to 2 ms off
        given_at[i] = start + i * pair_s - 0.0498;                            // and handed over that much before (measured)
    }
    int n = 0, read = 0, told = 0, next = 1, finished_n = 1;
    double last = 0, watch = 0, tell_at = 0, now_step = 0;
    u64 watched = 0; struct given tell = { 0 };
    for (double t = given_at[1] - 0.001; t < ready[N] + 0.2; t += tick) {
        clock_now = t;
        // As fg_show does for a pair, once it has a drawable: the layer has three, and one is free again when the screen has changed.
        if (next <= N && t >= given_at[next] && (next == 1 || (free_at[next - 1] > 0.0 && t >= free_at[next - 1]))) {
            fg_turn_first();
            const double at = timed ? fg_made_time(hold) : 0.0;
            for (int i = 0; i < n; i++) q[i].forgotten = 0;
            q[n++] = (struct given){ .pair = (u64)next, .made = 1, .at = at, .hold = at > 0.0 ? 0.0 : hold, .ready = ready[next], .forgotten = at == 0.0 && next % 50 == 25 };
            fg_pair = fg_at_work = (u64)next;
            title((u64)next, half);
            next++;
        }
        if (finished_n <= N && t >= ready[finished_n]) {
            const double wait = fg_made_done((u64)finished_n, hold, 0);
            if (wait > 0.0) { watch = t + wait; watched = (u64)finished_n; }
            finished_n++;
        }
        if (watch > 0.0 && t >= watch) { const double more = fg_made_late(watched); watch = more > 0.0 ? t + more : 0.0; }
        if (tell_at > 0.0 && t >= tell_at) { // the display's answer
            tell_at = 0.0;
            if (tell.made) seen(tell.pair, made_at[tell.pair]); else shown(tell.pair, title_at[tell.pair], half);
        }
        for (; read < logged; read++) { // the title's frames the shipping code has handed over
            for (int i = 0; i < n; i++) q[i].forgotten = 0;
            q[n++] = (struct given){ .pair = log_[read].pair, .at = log_[read].at, .ready = ready[log_[read].pair] + 0.0004 };
        }
        if (t < now_step) continue;
        now_step = ceil(t / step + 1e-6) * step;
        if (last > 0.0 && t < last + 2 * step - tick) continue;
        int take = -1;
        for (int i = told; i < n; i++)
            if (!q[i].forgotten && q[i].ready + 0.002 <= t && q[i].at <= t && (q[i].hold <= 0.0 || last <= 0.0 || t >= last + q[i].hold)) take = i;
        if (take < 0) continue;
        for (int i = told; i <= take; i++) if (q[i].made) free_at[q[i].pair] = t + 0.0036;
        for (int i = told; i < take; i++) if (q[i].made) { r.lost++; seen(q[i].pair, 0.0); }
        told = take + 1;
        if (q[take].made) made_at[q[take].pair] = t; else title_at[q[take].pair] = t;
        if (last > 0.0 && t - last > r.worst) r.worst = t - last;
        last = t; tell = q[take]; tell_at = t + 0.0006;
    }
    for (int i = 2; i < N; i++) {
        assert(title_at[i] > title_at[i - 1]); // each of the title's frames once and in order
        if (made_at[i] <= 0.0) continue;
        const double off = fabs((made_at[i] - title_at[i - 1]) - (title_at[i] - made_at[i])) * 0.5;
        r.pairs++; r.off += off; r.late += off > 0.008;
    }
    r.off /= r.pairs;
    return r;
}
static void forgetful(void)
{
    const struct seen_of held = forgets(0), timed = forgets(1);
    printf("A display that forgets every 50th picture with a hold: held %d lost, %d late, worst %.1f ms, off the middle by %.2f ms; "
           "with a time %d lost, %d late, worst %.1f ms, %.2f ms\n", held.lost, held.late, held.worst * 1e3, held.off * 1e3,
           timed.lost, timed.late, timed.worst * 1e3, timed.off * 1e3);
    assert(held.lost + held.late >= 19 && held.worst > 0.044); // the fault, as it was measured
    assert(!timed.lost && !timed.late && timed.worst < 0.040 && timed.off < held.off + 0.0005);
}

// Three threads, as in the game: the display thread, the GPU's completed handlers and the display's answers. Now and
// then a picture is lost, or finished late. Every picture goes once, each title's frame after its own generated one, and
// nothing stops.
enum { PAIRS = 6000 };
static _Atomic u64 done_pair, answered;
static _Atomic int over;
static void *gpu(void *unused)
{
    (void)unused;
    unsigned seed = 11;
    for (u64 pair = 1; pair <= PAIRS; pair++) @autoreleasepool {
        while (atomic_load(&done_pair) < pair) (usleep)(5);
        if (rand_r(&seed) % 40 == 0) (usleep)(rand_r(&seed) % 900);
        const int lost = rand_r(&seed) % 100 == 0;
        double wait = hand ? fg_made_done(pair, 0.0001, 0) : 0.0;
        if (!lost) atomic_store(&answered, pair);
        else while (wait > 0.0) { (usleep)((unsigned)(wait * 1e6)); wait = fg_made_late(pair); } // (off: nobody looks for it)
    }
    return NULL;
}
static void *display(void *unused)
{
    (void)unused;
    unsigned seed = 5;
    u64 last = 0;
    while (!atomic_load(&over)) @autoreleasepool {
        u64 pair = atomic_load(&answered);
        if (pair == last) { (usleep)(3); continue; }
        seen(pair, rand_r(&seed) % 30 ? fg_clock() : 0.0);
        if (rand_r(&seed) % 3 == 0 && pair > 2) seen(pair - 2, fg_clock());
        shown(pair, fg_clock(), 0.0001);
        last = pair;
    }
    return NULL;
}
static void threads(void)
{
    reset();
    atomic_store(&done_pair, 0); atomic_store(&answered, 0); atomic_store(&over, 0);
    atomic_store(&real_time, 1);
    pthread_t a, b;
    pthread_create(&a, NULL, gpu, NULL);
    pthread_create(&b, NULL, display, NULL);
    unsigned seed = 3;
    for (u64 pair = 1; pair <= PAIRS; pair++) @autoreleasepool {
        fg_turn_first();
        atomic_store(&fg_newest, pair + (rand_r(&seed) % 20 == 0 ? 2 : 0));
        atomic_store(&finished, atomic_load(&fg_newest));
        fg_at_work = pair; fg_pair = pair;
        made(pair);
        atomic_store(&done_pair, pair);
        if (rand_r(&seed) % 4 == 0) (usleep)(rand_r(&seed) % 60);
        title(pair, 0.0001);
    }
    pthread_join(a, NULL);
    fg_turn_first();
    atomic_store(&over, 1);
    pthread_join(b, NULL);
    settle();
    static int titles[PAIRS + 1], mades[PAIRS + 1];
    memset(titles, 0, sizeof titles); memset(mades, 0, sizeof mades);
    u64 newest = 0;
    for (int i = 0; i < logged; i++) {
        struct shown s = log_[i];
        assert(s.pair >= 1 && s.pair <= PAIRS);
        assert(s.pair >= newest); // never back to an older pair
        newest = s.pair;
        if (s.made) { assert(!titles[s.pair]); mades[s.pair]++; } else titles[s.pair]++;
    }
    for (int i = 1; i <= PAIRS; i++) assert(titles[i] == 1 && mades[i] == 1);
    assert(!hand || !atomic_load(&inside));
    printf("Frame order, VICTORY_FRAMEGEN_HAND %s, _ORDER %s: %d pairs on three threads, %llu title frames not kept waiting\n",
           hand ? "on" : "off", order ? "on" : "off", PAIRS, (u64)fg_n_hurried);
}
int main(void)
{
    @autoreleasepool {
        fg_hand_queue = dispatch_queue_create("hand over", DISPATCH_QUEUE_SERIAL);
        for (hand = 0; hand < 2; hand++) for (order = 0; order < 2; order++) {
            atomic_store(&real_time, 0);
            cases();
            waits();
            ahead();
            if (hand && !order) forgetful(); // R7's settings
            threads();
        }
    }
    return 0;
}
OBJC
} > "$tmp/fg-turn.m"
xcrun clang -fobjc-arc -Wall -Wextra -Werror -Wno-unused-function -framework Foundation "$tmp/fg-turn.m" -o "$tmp/fg-turn"
"$tmp/fg-turn"
echo 'Frame order checks passed'
