//! mac: the exceptions the process takes, by kind, thread and place
//! (`VICTORY_EXCEPTION_STATS=1`, off by default).
//!
//! A vectored handler put first (added at the first "metal frame summary",
//! after every handler of ours, each of which goes in front) counts each
//! exception dispatched to the vectored handlers and passes it on
//! (`EXCEPTION_CONTINUE_SEARCH`): by code (an access violation by read,
//! write or execution), by thread id, and by the instruction's address. A
//! line beside each frame summary gives them per frame, with the threads
//! and places that took the most, named then (not in the handler).
//!
//! What it does not see: faults Wine handles in its own signal handler and
//! never dispatches (its write watches over `XMemVirtualAlloc` pools, guard
//! pages of thread stacks), and Rosetta's own work before the signal.
//!
//! The handler takes no lock and allocates nothing: atomic counters in
//! fixed tables; a place's slot is claimed by a compare-and-swap, and a
//! place that finds no slot within a few probes is counted as left out.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};

/// The kinds counted, in the line's order.
const KINDS: [&str; 13] = [
    "av_read",
    "av_write",
    "av_execute",
    "guard_page",
    "illegal",
    "privileged",
    "breakpoint",
    "single_step",
    "int_divide",
    "float",
    "cxx",
    "debug_print",
    "other",
];

/// The kind of exception `code` (with an access violation's first
/// parameter `access`).
fn kind(code: u32, access: usize) -> usize {
    match code {
        0xC000_0005 => match access {
            0 => 0,
            1 => 1,
            _ => 2,
        },
        0x8000_0001 => 3,
        0xC000_001D => 4,
        0xC000_0096 => 5,
        0x8000_0003 | 0x4000_001F => 6,
        0x8000_0004 | 0x4000_001E => 7,
        0xC000_0094 | 0xC000_0095 => 8,
        0xC000_008D..=0xC000_0093 | 0xC000_02B4 | 0xC000_02B5 => 9,
        0xE06D_7363 => 10,
        0x4001_0006 | 0x4001_000A | 0x406D_1388 => 11,
        _ => 12,
    }
}

static KIND_COUNTS: [AtomicU64; KINDS.len()] = [const { AtomicU64::new(0) }; KINDS.len()];

/// By thread: the id in its place (ids are multiples of four), and its count.
const THREADS: usize = 1024;
static THREAD_IDS: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
static THREAD_COUNTS: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];

/// By place: the instruction's address (0: free), and its count.
const PLACES: usize = 1024;
const PROBES: usize = 8;
static PLACE_AT: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
static PLACE_COUNTS: [AtomicU32; PLACES] = [const { AtomicU32::new(0) }; PLACES];
/// The last code of an "other" exception, and places left out.
static OTHER_CODE: AtomicU32 = AtomicU32::new(0);
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether `VICTORY_EXCEPTION_STATS=1` (read once).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_EXCEPTION_STATS"))
}

fn slot(at: u64) -> usize {
    (at.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as usize % PLACES
}

/// Counts one exception at `at` of `code` in thread `thread`.
fn count(code: u32, access: usize, at: u64, thread: u32) {
    let k = kind(code, access);
    KIND_COUNTS[k].fetch_add(1, Relaxed);
    if k == KINDS.len() - 1 {
        OTHER_CODE.store(code, Relaxed);
    }
    let t = (thread as usize / 4) % THREADS;
    THREAD_IDS[t].store(thread, Relaxed);
    THREAD_COUNTS[t].fetch_add(1, Relaxed);
    let first = slot(at);
    for k in 0..PROBES {
        let i = (first + k) % PLACES;
        let held = match PLACE_AT[i].load(Relaxed) {
            0 => PLACE_AT[i].compare_exchange(0, at, Relaxed, Relaxed).map_or_else(|now| now, |_| at),
            held => held,
        };
        if held == at {
            PLACE_COUNTS[i].fetch_add(1, Relaxed);
            return;
        }
    }
    LEFT_OUT.fetch_add(1, Relaxed);
}

unsafe extern "system" fn on_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the dispatcher's record, valid for the call.
    unsafe {
        if let Some(rec) = info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) {
            let access = if rec.NumberParameters > 0 { rec.ExceptionInformation[0] } else { 0 };
            count(
                rec.ExceptionCode as u32,
                access,
                rec.ExceptionAddress as u64,
                windows_sys::Win32::System::Threading::GetCurrentThreadId(),
            );
        }
    }
    // EXCEPTION_CONTINUE_SEARCH: the next handler decides.
    0
}

/// Adds the handler once (first in line), when the switch is on.
fn install() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Relaxed) {
        return;
    }
    // SAFETY: a handler that only counts.
    let handler = unsafe { AddVectoredExceptionHandler(1, Some(on_exception)) };
    tracing::info!(
        installed = !handler.is_null(),
        "VICTORY_EXCEPTION_STATS=1: exceptions counted by kind, thread and place, by a vectored handler put first; \
         faults Wine handles itself (its write watches, stack guard pages) are not seen"
    );
}

/// `module+0xrva` for an address.
fn place_name(at: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: plain loader queries; the name is read into our buffer.
    unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            at as usize as *const u16,
            &mut module,
        ) == 0
        {
            return format!("{at:#x}");
        }
        let mut name = [0u16; 260];
        let len = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) as usize;
        let path = String::from_utf16_lossy(&name[..len.min(name.len())]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
        format!("{file}+{:#x}", at - module as usize as u64)
    }
}

/// A thread's name and Windows priority, asked now.
fn thread_name(id: u32) -> String {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::System::Threading::{
        GetThreadDescription, GetThreadPriority, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: opens a thread of this process, reads its description into
    // memory the system hands over and frees, and closes it.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
        if handle.is_null() {
            return format!("{id} (ended)");
        }
        let priority = GetThreadPriority(handle);
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut name = String::new();
        if GetThreadDescription(handle, &mut text) >= 0 && !text.is_null() {
            let mut len = 0;
            while *text.add(len) != 0 && len < 256 {
                len += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text as *mut c_void);
        }
        CloseHandle(handle);
        format!("{id} \"{name}\" priority {priority}")
    }
}

/// The line for `frames` frames, and the counts start again. The handler
/// is added at the first call.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    install();
    let frames = frames.max(1.0);
    let kinds: Vec<u64> = KIND_COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    let all: u64 = kinds.iter().sum();
    let by_kind: Vec<String> = KINDS
        .iter()
        .zip(&kinds)
        .filter(|(_, n)| **n > 0)
        .map(|(k, n)| format!("{k} {:.1}", *n as f64 / frames))
        .collect();
    let mut threads: Vec<(u32, u32)> = (0..THREADS)
        .map(|i| (THREAD_IDS[i].load(Relaxed), THREAD_COUNTS[i].swap(0, Relaxed)))
        .filter(|&(id, n)| id != 0 && n > 0)
        .collect();
    threads.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let threads: Vec<String> = threads
        .iter()
        .take(8)
        .map(|&(id, n)| format!("{:.1} {}", f64::from(n) / frames, thread_name(id)))
        .collect();
    let mut places: Vec<(u64, u32)> = Vec::new();
    for i in 0..PLACES {
        let n = PLACE_COUNTS[i].swap(0, Relaxed);
        let at = PLACE_AT[i].load(Relaxed);
        if n > 0 && at != 0 {
            places.push((at, n));
        } else if n == 0 && at != 0 {
            // Not seen this time: the slot is free again.
            let _ = PLACE_AT[i].compare_exchange(at, 0, Relaxed, Relaxed);
        }
    }
    places.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let places: Vec<String> = places
        .iter()
        .take(8)
        .map(|&(at, n)| format!("{:.1} {}", f64::from(n) / frames, place_name(at)))
        .collect();
    tracing::info!(
        per_frame = format_args!("{:.1}", all as f64 / frames),
        kinds = %by_kind.join(", "),
        last_other_code = format_args!("{:#x}", OTHER_CODE.load(Relaxed)),
        places_left_out = LEFT_OUT.swap(0, Relaxed),
        threads = %threads.join("; "),
        places = %places.join("; "),
        "exception stats per frame (VICTORY_EXCEPTION_STATS): by kind, the threads and instructions that took most"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exception_codes_fall_in_their_kinds() {
        assert_eq!(KINDS[kind(0xC000_0005, 0)], "av_read");
        assert_eq!(KINDS[kind(0xC000_0005, 1)], "av_write");
        assert_eq!(KINDS[kind(0xC000_0005, 8)], "av_execute");
        assert_eq!(KINDS[kind(0xC000_001D, 0)], "illegal");
        assert_eq!(KINDS[kind(0xC000_0096, 0)], "privileged");
        assert_eq!(KINDS[kind(0x8000_0003, 0)], "breakpoint");
        assert_eq!(KINDS[kind(0xE06D_7363, 0)], "cxx");
        assert_eq!(KINDS[kind(0x406D_1388, 0)], "debug_print");
        assert_eq!(KINDS[kind(0xC000_0090, 0)], "float");
        assert_eq!(KINDS[kind(0x1234, 0)], "other");
    }

    #[test]
    fn counts_go_to_their_kind_thread_and_place() {
        // A place no other test uses.
        let at = 0x7_1234_5678;
        for _ in 0..3 {
            count(0xC000_0005, 1, at, 4000);
        }
        let i = (0..PLACES).find(|&i| PLACE_AT[i].load(Relaxed) == at).expect("a slot");
        assert!(PLACE_COUNTS[i].load(Relaxed) >= 3);
        assert_eq!(THREAD_IDS[(4000 / 4) % THREADS].load(Relaxed), 4000);
        assert!(KIND_COUNTS[1].load(Relaxed) >= 3);
    }
}
