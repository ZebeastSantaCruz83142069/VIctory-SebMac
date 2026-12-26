#!/bin/sh
# VICTORY_FAULT_PRIORITY (tools/macos/metal-bridge.sh): the priority of Rosetta's page-fault thread stays as it was
# without the switch and with `log`, and is 63 with it at 1; no write to a guarded page is lost. Prints how long such a
# write takes without and with the switch, alone and beside busy threads at the priority of the title's recording threads
# (40). From WinMac's #625 (mattvicemusic, GPL-3.0). Needs Rosetta; no Wine, GPU or game. It fills every core:
# not beside a measured run. FAULT_SECONDS=<s>: for each of the four figures, 1 unless set.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
arch -x86_64 /usr/bin/true 2> /dev/null || { echo "SKIP: no Rosetta"; exit 0; }
tmp=$(mktemp -d "${TMPDIR:-/tmp}/fault-priority.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
sed -n '/^\/\/ fault priority: begin/,/^\/\/ fault priority: end/p' "$here/metal-bridge.sh" > "$tmp/bridge-part.h"
grep -q 'static void fault_priority' "$tmp/bridge-part.h" || { echo "FAIL: the bridge's part was not found"; exit 1; }
cat > "$tmp/test.c" <<'C'
#include <mach/mach.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include "bridge-part.h"

enum { BLOCKS = 64, BLOCK = 1 << 16, MOST = 1 << 20 };
static char *memory;
static _Atomic int stop;
static double took[MOST];

static void priority(int above, int timeshare)
{
    thread_extended_policy_data_t share = { timeshare };
    thread_precedence_policy_data_t ahead = { above };
    const thread_act_t self = pthread_mach_thread_np(pthread_self());
    thread_policy_set(self, THREAD_EXTENDED_POLICY, (thread_policy_t)&share, THREAD_EXTENDED_POLICY_COUNT);
    thread_policy_set(self, THREAD_PRECEDENCE_POLICY, (thread_policy_t)&ahead, THREAD_PRECEDENCE_POLICY_COUNT);
}

static void on_fault(int number, siginfo_t *info, void *context)
{
    (void)context;
    const uintptr_t at = (uintptr_t)info->si_addr, from = (uintptr_t)memory;
    if (at < from || at >= from + BLOCKS * BLOCK) { signal(number, SIG_DFL); return; }
    mprotect(memory + (at - from) / BLOCK * BLOCK, BLOCK, PROT_READ | PROT_WRITE);
}

static void *busy(void *unused)
{
    priority(9, 1); // 40
    for (volatile uint64_t x = 1; !atomic_load_explicit(&stop, memory_order_relaxed);)
        for (int i = 0; i < 20000; i++) x = x * 6364136223846793005u + 1;
    return unused;
}

static int shorter(const void *a, const void *b) { const double x = *(const double *)a, y = *(const double *)b; return (x > y) - (x < y); }
static uint64_t now_ns(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }

static int faults(const char *how, int threads, double seconds)
{
    pthread_t thread[64];
    int n = 0, wrong = 0;
    double all = 0;
    atomic_store(&stop, 0);
    for (int i = 0; i < threads; i++) pthread_create(&thread[i], NULL, busy, NULL);
    usleep(100000);
    for (const uint64_t end = now_ns() + (uint64_t)(seconds * 1e9); n + BLOCKS <= MOST && now_ns() < end; usleep(1000)) {
        mprotect(memory, BLOCKS * BLOCK, PROT_READ);
        for (int i = 0; i < BLOCKS; i++) {
            const char value = (char)(n + 1);
            const uint64_t t = now_ns();
            *(volatile char *)(memory + i * BLOCK + 64) = value;
            took[n++] = (now_ns() - t) / 1e3;
            wrong += memory[i * BLOCK + 64] != value;
        }
    }
    atomic_store(&stop, 1);
    for (int i = 0; i < threads; i++) pthread_join(thread[i], NULL);
    for (int i = 0; i < n; i++) all += took[i];
    qsort(took, (size_t)n, sizeof *took, shorter);
    printf("%s, beside %2d busy threads: %6d faults, mean %8.1f us, median %6.1f, p99 %8.1f, longest %8.1f\n",
           how, threads, n, all / n, took[n / 2], took[n - 1 - n / 100], took[n - 1]);
    return wrong;
}

static int has(void) { int now = 0; return fault_thread_priority(0, &now); }

int main(void)
{
    const char *say = getenv("FAULT_SECONDS");
    const double seconds = say && atof(say) > 0 ? atof(say) : 1;
    int threads = (int)sysconf(_SC_NPROCESSORS_ONLN) + 4, wrong = 0;
    if (threads > 64) threads = 64;
    struct sigaction action = { .sa_sigaction = on_fault, .sa_flags = SA_SIGINFO };
    sigaction(SIGBUS, &action, NULL);
    sigaction(SIGSEGV, &action, NULL);
    memory = mmap(NULL, BLOCKS * BLOCK, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
    if (memory == MAP_FAILED) { puts("FAIL: no memory"); return 1; }
    memset(memory, 1, BLOCKS * BLOCK);
    priority(63, 0); // as the title's frame thread
    const int before = has();
    if (!before) { puts("SKIP: no page-fault thread of Rosetta's in this process"); return 0; }
    printf("Rosetta's page-fault thread has priority %d\n", before);
    unsetenv("VICTORY_FAULT_PRIORITY");
    fault_priority();
    for (int i = 0; i < 3; i++) {
        setenv("VICTORY_FAULT_PRIORITY", (const char *[]){ "0", "log", "yes" }[i], 1);
        fault_priority();
    }
    if (has() != before) { puts("FAIL: the priority changed without the switch at 1"); return 1; }
    wrong += faults("without", 0, seconds) + faults("without", threads, seconds);
    setenv("VICTORY_FAULT_PRIORITY", "1", 1);
    fault_priority();
    if (has() != 63) { printf("FAIL: priority %d with the switch at 1, not 63\n", has()); return 1; }
    wrong += faults("with   ", 0, seconds) + faults("with   ", threads, seconds);
    if (wrong) { printf("FAIL: %d writes were lost\n", wrong); return 1; }
    puts("ok");
    return 0;
}
C
/usr/bin/clang -arch x86_64 -O2 -Wall -Wextra -Wno-missing-field-initializers "$tmp/test.c" -o "$tmp/test"
"$tmp/test"
