#!/bin/sh
# Part of the Metal bridge's Objective-C source (tools/macos/metal-bridge.sh),
# printed in its place there: the profiler's looks through Mach
# (VICTORY_PROFILE_MACH=1; crates/victory-gpu/src/profile/mach.rs). Kept apart
# only so that each script stays under the asset policy's size limit.
cat <<'OBJC'
// mac: the profiler's looks through Mach (VICTORY_PROFILE_MACH=1; crates/victory-gpu/src/profile/mach.rs). Wine stops
// a thread for SuspendThread with a signal, and under Rosetta that signal kills a thread that is inside the handling of
// a fault ("nested exception on signal stack"), so the PE sampler leaves threads that take faults all the time unseen:
// the title's pool of about 15 threads. thread_suspend stops a thread in the kernel with no signal, wherever it is
// (measured on an M1 Max with a plain x86_64 program under Rosetta: 6,000 looks, none failed, 140,000 faults taken
// meanwhile in the thread looked at, about 37 us a look), and thread_get_state gives its x86 registers. Nothing here
// allocates, locks or calls dladdr while a thread stands stopped; memory is read with vm_read_overwrite, which fails
// instead of faulting. Only the profiler's own thread calls these entries, one at a time.
struct mach_want { u64 teb, low, high, port, priority, how; };
struct mach_match_args { u64 wants, count, matched, threads, ok; };
struct mach_look_args {
    u64 port, low, high, copy, room, ranges, nranges; // in: PE stack, copy of it, PE images as sorted [from, to) pairs
    u64 ok, kr, run_state, user_ns, system_ns, priority; // out; the state and times are read before the stop
    u64 regs[18]; // the thread's own: rax rbx rcx rdx rdi rsi rbp rsp r8-r15 rip rflags (macOS order)
    u64 found;    // 0: regs are on the PE stack or nothing found; 1: a signal context, 2: Wine's system call frame
    u64 user[18]; // the context to walk: regs, or the PE one found on the stack the thread is on
    u64 got, offset, held_ns;
    u64 unix_ret[8]; // off the PE stack: [rsp] (a leaf's return address, as a system call's stub), then the rbp chain's
};
struct mach_name_args { u64 at, ok, offset; char image[64]; char symbol[128]; };

#define MACH_AUX (32 << 10)
static u64 mach_aux[MACH_AUX / 8];
#define MACH_KNOWN 4096
static u64 mach_known_ids[MACH_KNOWN];
static int mach_known_n;

static u64 mach_read(u64 at, void *to, u64 len)
{
    mach_vm_size_t got = 0;
    if (!len || mach_vm_read_overwrite(mach_task_self(), at, len, (mach_vm_address_t)to, &got)) return 0;
    return got;
}

// As much of [at, at + len) as is readable from its start, 4 KiB at a time: a read that crosses into an unmapped page
// fails whole, and a signal stack's top is often the last page mapped.
static u64 mach_read_upto(u64 at, void *to, u64 len)
{
    u64 done = 0;
    while (done < len) {
        u64 step = 4096 - ((at + done) & 4095);
        if (step > len - done) step = len - done;
        if (mach_read(at + done, (char *)to + done, step) != step) break;
        done += step;
    }
    return done;
}

static int mach_in_ranges(const u64 *r, u64 n, u64 at)
{
    u64 lo = 0, hi = n;
    while (lo < hi) { u64 mid = (lo + hi) / 2; if (r[2 * mid] <= at) lo = mid + 1; else hi = mid; }
    return lo > 0 && at < r[2 * (lo - 1) + 1];
}

// The PE context the thread was in before it went to the stack it is on: the x86 thread state of a signal frame
// (macOS order: rip at 16, rsp at 7) or Wine's syscall_frame (rax..r15 in Wine's order, rip at 14, rsp at 17, rbp
// at 19), whichever comes first going up from the stack pointer: a PE instruction address with a stack pointer
// inside the PE stack beside it. user gets it in macOS order.
static u64 mach_find_frame(const u64 *q, u64 n, const u64 *r, u64 nr, u64 low, u64 high, u64 *user)
{
    for (u64 k = 0; k + 20 <= n; k++) {
        if (q[k + 7] >= low && q[k + 7] < high && mach_in_ranges(r, nr, q[k + 16])) {
            for (int i = 0; i < 18; i++) user[i] = q[k + i];
            return 1;
        }
        if (q[k + 17] >= low && q[k + 17] < high && mach_in_ranges(r, nr, q[k + 14])) {
            // Wine: rax rbx rcx rdx rsi rdi r8..r15 rip cs eflags rsp ss rbp.
            user[0] = q[k + 0]; user[1] = q[k + 1]; user[2] = q[k + 2]; user[3] = q[k + 3];
            user[4] = q[k + 5]; user[5] = q[k + 4]; user[6] = q[k + 19]; user[7] = q[k + 17];
            for (int i = 0; i < 8; i++) user[8 + i] = q[k + 6 + i];
            user[16] = q[k + 14]; user[17] = q[k + 16];
            return 2;
        }
    }
    return 0;
}

// Under Rosetta a signal's x86 frame is not on the signal stack: _sigtramp is entered with the stack pointer at the
// signal stack's top and the ucontext elsewhere (measured: r8 points at it on entry; deeper, the pointer is kept in
// a register or a stack slot). A ucontext is told by its mcontext's size (uc_mcsize, at 40) and its mcontext
// (uc_mcontext, at 48), whose thread state (after the 16-byte exception state) holds a PE instruction pointer and a
// stack pointer inside the PE stack.
static int mach_try_uc(u64 p, const u64 *r, u64 nr, u64 low, u64 high, u64 *user)
{
    u64 uc[8], ss[18];
    if ((p & 7) || p < 0x10000 || p >> 47) return 0;
    if (mach_read(p, uc, sizeof uc) != sizeof uc) return 0;
    if (uc[5] < 0x200 || uc[5] > 0x4000 || (uc[6] & 7) || !uc[6]) return 0;
    if (mach_read(uc[6] + 16, ss, sizeof ss) != sizeof ss) return 0;
    if (!(ss[7] >= low && ss[7] < high && mach_in_ranges(r, nr, ss[16]))) return 0;
    memcpy(user, ss, sizeof ss);
    return 1;
}

// The ucontext among the registers and the first words of the stack the thread is on (at most 96 tried, each a
// read or two while the thread stands stopped).
static u64 mach_find_uc(const u64 *regs, const u64 *q, u64 n, u64 sp, const u64 *r, u64 nr, u64 low, u64 high,
                        u64 *user)
{
    int tried = 0;
    for (int i = 0; i < 16; i++)
        if (i != 7 && tried++ < 96 && mach_try_uc(regs[i], r, nr, low, high, user)) return 1;
    for (u64 k = 0; k < n && k < 2048 && tried < 96; k++) {
        u64 v = q[k];
        // Not a pointer into the stack being searched, nor a small number or code.
        if ((v & 7) || v < 0x10000 || v >> 47 || (v >= sp && v < sp + n * 8) || mach_in_ranges(r, nr, v)) continue;
        tried++;
        if (mach_try_uc(v, r, nr, low, high, user)) return 1;
    }
    return 0;
}

static kern_return_t mach_state(thread_act_t t, u64 *regs)
{
    x86_thread_state64_t st;
    mach_msg_type_number_t c = x86_THREAD_STATE64_COUNT;
    kern_return_t kr = thread_get_state(t, x86_THREAD_STATE64, (thread_state_t)&st, &c);
    if (kr) return kr;
    u64 v[18] = { st.__rax, st.__rbx, st.__rcx, st.__rdx, st.__rdi, st.__rsi, st.__rbp, st.__rsp, st.__r8, st.__r9,
                  st.__r10, st.__r11, st.__r12, st.__r13, st.__r14, st.__r15, st.__rip, st.__rflags };
    memcpy(regs, v, sizeof v);
    return 0;
}

// Pairs the wanted PE threads (their TEB and stack) with Mach threads not paired before. Windows code finds its TEB
// at gs:0x30, and Wine on macOS keeps it there in the thread's TSD, whose base is the Mach thread's handle: how 1.
// Else a thread is stopped and paired by a stack pointer inside the PE stack (how 2), at most 4 times a thread: a PE
// thread that stays in Wine's unix side meanwhile stays unpaired. A paired thread's port right is kept for its
// looks; the others are let go. Threads named by the system (com.apple.*: Rosetta's exception server among them)
// are never stopped.
#define MACH_TRIES 4096
static u64 mach_tried_ids[MACH_TRIES];
static unsigned char mach_tried_n[MACH_TRIES];
static NTSTATUS mach_match(void *p)
{
    struct mach_match_args *a = p;
    struct mach_want *w = (struct mach_want *)(uintptr_t)a->wants;
    thread_act_array_t list; mach_msg_type_number_t n = 0;
    a->ok = 0; a->matched = 0;
    if (task_threads(mach_task_self(), &list, &n)) return 0;
    a->threads = n;
    mach_port_t me = mach_thread_self();
    for (mach_msg_type_number_t i = 0; i < n; i++) {
        thread_act_t t = list[i];
        int keep = 0;
        thread_identifier_info_data_t id; mach_msg_type_number_t c = THREAD_IDENTIFIER_INFO_COUNT;
        thread_extended_info_data_t ex; mach_msg_type_number_t ec = THREAD_EXTENDED_INFO_COUNT;
        if (t != me && !thread_info(t, THREAD_IDENTIFIER_INFO, (thread_info_t)&id, &c)
            && !thread_info(t, THREAD_EXTENDED_INFO, (thread_info_t)&ex, &ec)
            && strncmp(ex.pth_name, "com.apple.", 10)) {
            int known = 0;
            for (int k = 0; k < mach_known_n && !known; k++) known = mach_known_ids[k] == id.thread_id;
            u64 hit = a->count, how = 0, teb = 0;
            if (!known && id.thread_handle && mach_read(id.thread_handle + 0x30, &teb, 8) == 8 && teb)
                for (u64 j = 0; j < a->count && hit == a->count; j++)
                    if (!w[j].port && w[j].teb == teb) { hit = j; how = 1; }
            unsigned char *tries = &mach_tried_n[id.thread_id % MACH_TRIES];
            if (mach_tried_ids[id.thread_id % MACH_TRIES] != id.thread_id) {
                mach_tried_ids[id.thread_id % MACH_TRIES] = id.thread_id;
                *tries = 0;
            }
            if (!known && hit == a->count && *tries < 4 && !thread_suspend(t)) {
                u64 regs[18];
                if (!mach_state(t, regs))
                    for (u64 j = 0; j < a->count && hit == a->count; j++)
                        if (!w[j].port && regs[7] >= w[j].low && regs[7] < w[j].high) { hit = j; how = 2; }
                thread_resume(t);
                ++*tries;
            }
            if (hit < a->count && mach_known_n < MACH_KNOWN) {
                w[hit].priority = (u64)ex.pth_priority;
                w[hit].port = t; w[hit].how = how;
                mach_known_ids[mach_known_n++] = id.thread_id;
                a->matched++;
                keep = 1;
            }
        }
        if (!keep) mach_port_deallocate(mach_task_self(), t);
    }
    mach_port_deallocate(mach_task_self(), me);
    vm_deallocate(mach_task_self(), (vm_address_t)list, n * sizeof *list);
    a->ok = 1;
    return 0;
}

static NTSTATUS mach_look(void *p)
{
    struct mach_look_args *a = p;
    thread_act_t t = (thread_act_t)a->port;
    const u64 *r = (const u64 *)(uintptr_t)a->ranges;
    a->ok = 0; a->found = 0; a->got = 0; a->offset = 0;
    memset(a->unix_ret, 0, sizeof a->unix_ret);
    if (!t) {
        // Warm-up, nothing stopped: under Rosetta this library's code is translated when first run, and a thread
        // stopped while it holds the translator's lock would hold up a first look. The profiler runs this before
        // its first look, on its own stack.
        u64 here = (u64)(uintptr_t)__builtin_frame_address(0), t0 = now_ns();
        u64 got = mach_read_upto(here & ~7ull, mach_aux, MACH_AUX) / 8;
        a->found = mach_find_frame(mach_aux, got, r, a->nranges, a->low, a->high, a->user);
        memcpy(a->user, a->regs, sizeof a->user);
        a->got = mach_read(here, (void *)(uintptr_t)a->copy, a->room < 4096 ? a->room : 4096);
        a->held_ns = now_ns() - t0;
        return 0;
    }
    thread_extended_info_data_t ex; mach_msg_type_number_t ec = THREAD_EXTENDED_INFO_COUNT;
    a->kr = thread_info(t, THREAD_EXTENDED_INFO, (thread_info_t)&ex, &ec);
    if (a->kr) return 0;
    a->run_state = ex.pth_run_state; a->user_ns = ex.pth_user_time; a->system_ns = ex.pth_system_time;
    a->priority = ex.pth_curpri;
    u64 t0 = now_ns();
    if ((a->kr = thread_suspend(t))) return 0;
    a->kr = mach_state(t, a->regs);
    if (!a->kr) {
        u64 rsp = a->regs[7];
        memcpy(a->user, a->regs, sizeof a->user);
        if (!(rsp >= a->low && rsp < a->high)) {
            u64 got = mach_read_upto(rsp & ~7ull, mach_aux, MACH_AUX) / 8;
            a->found = mach_find_frame(mach_aux, got, r, a->nranges, a->low, a->high, a->user);
            if (!a->found && mach_find_uc(a->regs, mach_aux, got, rsp & ~7ull, r, a->nranges, a->low, a->high, a->user))
                a->found = 1;
            if (!a->found) memcpy(a->user, a->regs, sizeof a->user);
            // What called the unix code: the return addresses of the frame pointers' chain, in what was read.
            u64 base = rsp & ~7ull, fp = a->regs[6];
            a->unix_ret[0] = got ? mach_aux[0] : 0;
            for (int k = 1; k < 8 && !(fp & 7) && fp >= base && fp + 16 <= base + got * 8; k++) {
                const u64 *f = &mach_aux[(fp - base) / 8];
                a->unix_ret[k] = f[1];
                if (f[0] <= fp) break;
                fp = f[0];
            }
        }
        u64 ursp = a->user[7];
        if (ursp >= a->low && ursp < a->high) {
            u64 len = a->high - ursp;
            if (len > a->room) len = a->room;
            a->offset = ursp & 15;
            a->got = mach_read_upto(ursp, (void *)(uintptr_t)(a->copy + a->offset), len);
        }
    }
    thread_resume(t);
    a->held_ns = now_ns() - t0;
    a->ok = !a->kr;
    return 0;
}

// One round's states, nothing stopped: for each port its run state and Mach's CPU time (user and system, ns); 0 for
// both when the thread is gone. A thread whose CPU time has not moved since its last look and that is not runnable
// has not run since: the profiler takes it as standing where it stood.
struct mach_poll_args { u64 ports, count, out, ok; };
static NTSTATUS mach_poll(void *p)
{
    struct mach_poll_args *a = p;
    const u64 *ports = (const u64 *)(uintptr_t)a->ports;
    u64 *out = (u64 *)(uintptr_t)a->out;
    for (u64 i = 0; i < a->count; i++) {
        thread_extended_info_data_t ex; mach_msg_type_number_t c = THREAD_EXTENDED_INFO_COUNT;
        if (!ports[i] || thread_info((thread_act_t)ports[i], THREAD_EXTENDED_INFO, (thread_info_t)&ex, &c)) {
            out[2 * i] = out[2 * i + 1] = 0;
            continue;
        }
        // As mach_look reads them.
        out[2 * i] = (u64)ex.pth_run_state;
        out[2 * i + 1] = ex.pth_user_time + ex.pth_system_time;
    }
    a->ok = 1;
    return 0;
}

static NTSTATUS mach_name(void *p)
{
    struct mach_name_args *a = p;
    Dl_info d;
    a->ok = 0; a->image[0] = a->symbol[0] = 0; a->offset = 0;
    if (!dladdr((void *)(uintptr_t)a->at, &d) || !d.dli_fname) return 0;
    const char *base = strrchr(d.dli_fname, '/');
    snprintf(a->image, sizeof a->image, "%s", base ? base + 1 : d.dli_fname);
    if (d.dli_sname) {
        snprintf(a->symbol, sizeof a->symbol, "%s", d.dli_sname);
        a->offset = a->at - (u64)(uintptr_t)d.dli_saddr;
    } else
        a->offset = a->at - (u64)(uintptr_t)d.dli_fbase;
    a->ok = 1;
    return 0;
}

// The calling thread's processor time so far, in nanoseconds (as macOS counts it for the thread the PE thread runs on).
// Wine's GetThreadTimes gives the whole process's for the calling thread and nothing for another (17 December 2026).
// And its priority as macOS has it: the base one (what Wine's server made of the Windows priority) and the one it
// is scheduled at now, each plus 1 (0: not known).
struct thread_cpu_args { u64 ns, base, current; };
static NTSTATUS thread_cpu(void *p)
{
    struct thread_cpu_args *a = p;
    // (Not clock_gettime(CLOCK_THREAD_CPUTIME_ID): under Rosetta it answered in the processor's ticks, 41.67 ns each.)
    mach_port_t me = mach_thread_self();
    thread_extended_info_data_t ex; mach_msg_type_number_t c = THREAD_EXTENDED_INFO_COUNT;
    const int known = !thread_info(me, THREAD_EXTENDED_INFO, (thread_info_t)&ex, &c);
    a->ns = known ? ex.pth_user_time + ex.pth_system_time : 0;
    a->base = known ? (u64)ex.pth_priority + 1 : 0;
    a->current = known ? (u64)ex.pth_curpri + 1 : 0;
    mach_port_deallocate(mach_task_self(), me);
    return 0;
}

// 25 (VICTORY_BUILDING_HOLDER_FIRST=1; ABI 48): the calling thread's importance, which is what Wine's server makes of its
// Windows priority (on a normal thread's base priority: 9 at highest, -4 below normal), changed without that server, which
// waits for a core as any process does. `want`, plus 1000: it is raised to that if it stands lower, and `had` and `set`
// say from what to what, each plus 1000 (0: left alone, it stands as high or has a class of macOS's). `want` 0: it gets
// `had` again, unless what it has is no longer what was `set` (its priority was set meanwhile).
struct thread_rank_args { u64 want, had, set; };
static NTSTATUS thread_rank(void *p)
{
    struct thread_rank_args *a = p;
    const mach_port_t me = pthread_mach_thread_np(pthread_self());
    thread_precedence_policy_data_t at = {0}; mach_msg_type_number_t c = THREAD_PRECEDENCE_POLICY_COUNT; boolean_t standard = FALSE;
    const int known = !thread_policy_get(me, THREAD_PRECEDENCE_POLICY, (thread_policy_t)&at, &c, &standard);
    const u64 now = (u64)(at.importance + 1000), want = a->want;
    const int change = known && (want ? now < want && qos_class_self() <= QOS_CLASS_DEFAULT : a->had && now == a->set);
    const u64 to = want ? want : a->had;
    a->had = a->set = 0;
    if (!change) return 0;
    at.importance = (integer_t)to - 1000;
    if (thread_policy_set(me, THREAD_PRECEDENCE_POLICY, (thread_policy_t)&at, THREAD_PRECEDENCE_POLICY_COUNT)) return 0;
    a->had = now;
    a->set = to;
    return 0;
}

// 26 (VICTORY_THREAD_PRIORITY=record_fixed; ABI 49): the level of one thread, by its Mach port. how 0: the port of the
// calling thread, with a right of its own that keeps the name from another thread until it is given back (how 4).
// how 1: 10 over normal (41 in a process at 31), not timeshared, so that macOS does not lower it for the time it runs.
// how 2: 9 over normal, timeshared: what Wine's server gives THREAD_PRIORITY_HIGHEST. how 3: nothing is set. After 0 to
// 3 the thread's priority as macOS has it, base and current, each plus 1 (0: not known); `error`: the first refusal of
// thread_policy_set (0: none). Wine's server sets these two policies anew at every SetThreadPriority of the thread.
// (ZverDVD M1 Max v0.5.0, 736a0b03, GPL-3.0.)
struct thread_level_args { u64 port, how, base, current, error; };
static NTSTATUS thread_level(void *p)
{
    struct thread_level_args *a = p;
    a->base = a->current = a->error = 0;
    if (a->how == 0) a->port = mach_thread_self();
    const mach_port_t thread = (mach_port_t)a->port;
    if (!thread) return 0;
    if (a->how == 4) {
        mach_port_deallocate(mach_task_self(), thread);
        a->port = 0;
        return 0;
    }
    if (a->how == 1 || a->how == 2) {
        thread_extended_policy_data_t share = { .timeshare = a->how == 2 };
        thread_precedence_policy_data_t ahead = { .importance = a->how == 1 ? 10 : 9 };
        kern_return_t r = thread_policy_set(thread, THREAD_EXTENDED_POLICY, (thread_policy_t)&share, THREAD_EXTENDED_POLICY_COUNT);
        const kern_return_t second = thread_policy_set(thread, THREAD_PRECEDENCE_POLICY, (thread_policy_t)&ahead, THREAD_PRECEDENCE_POLICY_COUNT);
        a->error = (u64)(uint32_t)(r ? r : second);
    }
    thread_extended_info_data_t ex; mach_msg_type_number_t c = THREAD_EXTENDED_INFO_COUNT;
    if (!thread_info(thread, THREAD_EXTENDED_INFO, (thread_info_t)&ex, &c)) {
        a->base = (u64)ex.pth_priority + 1;
        a->current = (u64)ex.pth_curpri + 1;
    }
    return 0;
}

// 27 (VICTORY_DSTORAGE_CHECK in the layer; ABI 50): whether `[at, at + len)` can be written, as the kernel has it, asked without Wine's process-wide memory lock
// (VirtualQuery holds it while it walks to the end of the region). `answer` 1: every page is mapped and writable;
// 0: some page is not; 2: mapped by something else than Wine (`tag`, a VM_MEMORY_* of a framework or malloc), so
// Wine must be asked: an address the title gave back may be the host's by now. (WinMac 038a342, GPL-3.0.)
struct memory_writable_args { u64 at, len, answer, tag; };
static NTSTATUS memory_writable(void *p)
{
    struct memory_writable_args *a = p;
    mach_vm_address_t cur = (mach_vm_address_t)a->at, end = cur + (mach_vm_address_t)(a->len ? a->len : 1);
    a->answer = 0;
    a->tag = 0;
    natural_t depth = 0;
    while (cur < end) {
        mach_vm_address_t start = cur;
        mach_vm_size_t size = 0;
        vm_region_submap_info_data_64_t info;
        mach_msg_type_number_t count = VM_REGION_SUBMAP_INFO_COUNT_64;
        if (mach_vm_region_recurse(mach_task_self(), &start, &size, &depth, (vm_region_recurse_info_t)&info, &count) != KERN_SUCCESS)
            return 0;
        if (start > cur || size == 0) return 0; // a hole
        if (info.is_submap) { depth++; continue; }
        if (!(info.protection & VM_PROT_WRITE)) return 0;
        if (info.user_tag != 0) { a->answer = 2; a->tag = info.user_tag; return 0; }
        cur = start + size;
        depth = 0;
    }
    a->answer = 1;
    return 0;
}
OBJC
