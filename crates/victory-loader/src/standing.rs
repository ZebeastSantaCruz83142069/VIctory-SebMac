// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the threads of this process stand still, for a start that does not
//! go on (`VICTORY_STARTUP_REPORT`, victory-hle's `startup_report`).
//!
//! Every thread is stopped twice for as long as it takes to read where it is.
//! One that is in the same system call with the same stack both times waits
//! there, or comes back to that wait: its stack is walked the way
//! [`crate::pause_watch`] does it, and threads that wait in one place are
//! given once. Any other is given with where it was alone: it could hold a
//! lock of the system's that the walk needs. (Its processor time would say
//! that it ran, but under Wine that of another thread reads as nothing.)

/// Threads that wait in one place, and the return addresses from there out.
type Place = (Vec<u32>, Vec<u64>);

/// The threads of one place together, the place most of them share first.
fn by_place(threads: Vec<(u32, Vec<u64>)>) -> Vec<Place> {
    let mut places: Vec<Place> = Vec::new();
    for (thread, frames) in threads {
        match places.iter_mut().find(|p| p.1 == frames) {
            Some(place) => place.0.push(thread),
            None => places.push((vec![thread], frames)),
        }
    }
    for place in &mut places {
        place.0.sort_unstable();
    }
    places.sort_by_key(|(threads, _)| (std::cmp::Reverse(threads.len()), threads[0]));
    places
}

/// What [`look`] found.
#[derive(Debug, Default)]
pub struct Standing {
    /// The waiting threads by place, each frame as `module+offset`.
    pub places: Vec<(Vec<u32>, Vec<String>)>,
    /// The other threads, and where each was at the second look.
    pub moving: Vec<(u32, String)>,
    /// Waiting threads not walked: `budget` was used up.
    pub left: usize,
}

/// Where a thread is: its next instruction and its stack pointer. It is
/// stopped for that alone and nothing is asked of the system meanwhile.
#[cfg(windows)]
fn spot(thread: usize) -> Option<(u64, u64)> {
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};
    let thread = thread as windows_sys::Win32::Foundation::HANDLE;
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = crate::crash::Aligned16(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
    // SAFETY: a handle of ours to another thread of this process, let go again whatever the read says.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return None;
        }
        let read = GetThreadContext(thread, &mut context.0);
        ResumeThread(thread);
        (read != 0).then_some((context.0.Rip, context.0.Rsp))
    }
}

/// The threads of this process but the caller's, looked at twice `apart`.
/// No more stacks are walked once `budget` is used up.
#[cfg(windows)]
pub fn look(apart: std::time::Duration, budget: std::time::Duration) -> Standing {
    use crate::pause_watch::{Threads, stopped_frames};
    let mut threads = Threads::default();
    threads.list();
    // (`to_stop` leaves out the caller's own.)
    let known: Vec<(u32, usize)> = threads.times().into_keys().filter_map(|id| Some((id, threads.to_stop(id)?))).collect();
    let first: Vec<_> = known.iter().map(|&(_, handle)| spot(handle)).collect();
    std::thread::sleep(apart);
    let (start, mut found, mut waiting) = (std::time::Instant::now(), Standing::default(), Vec::new());
    for ((thread, handle), was) in known.into_iter().zip(first) {
        let Some(is) = spot(handle) else { continue };
        // Named with the thread going again: it may take a lock.
        let place = crate::crash::locate(is.0 as usize);
        let in_call = ["ntdll.dll+", "win32u.dll+"].iter().any(|module| place.starts_with(module));
        if was != Some(is) || !in_call {
            found.moving.push((thread, place));
        } else if start.elapsed() > budget {
            found.left += 1;
        } else {
            waiting.push((thread, stopped_frames(handle)));
        }
    }
    found.moving.sort();
    found.places = by_place(waiting)
        .into_iter()
        .map(|(threads, frames)| (threads, frames.iter().map(|&pc| crate::crash::locate(pc as usize)).collect()))
        .collect();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_that_wait_in_one_place_are_given_once() {
        let rows = vec![(9, vec![1, 2]), (4, vec![7]), (3, vec![1, 2]), (5, vec![1, 2, 3])];
        assert_eq!(
            by_place(rows),
            [(vec![3, 9], vec![1, 2]), (vec![4], vec![7]), (vec![5], vec![1, 2, 3])]
        );
        assert!(by_place(Vec::new()).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn waiting_threads_are_walked_and_go_on() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;
        // SAFETY: a plain query.
        let id = || unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let (stop, (numbers, ids)) = (Arc::new(AtomicBool::new(false)), mpsc::channel());
        let mut parked = Vec::new();
        for _ in 0..3 {
            let (go, wait) = mpsc::channel::<u32>();
            let numbers = numbers.clone();
            parked.push((go, std::thread::spawn(move || {
                numbers.send(id()).unwrap();
                wait.recv().unwrap() + 1
            })));
        }
        let waiting: Vec<u32> = ids.iter().take(3).collect();
        let busy = std::thread::spawn({
            let stop = stop.clone();
            move || {
                numbers.send(id()).unwrap();
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            }
        });
        let busy_id = ids.recv().unwrap();
        // The parked ones need a moment to reach their wait.
        std::thread::sleep(Duration::from_millis(300));
        let found = look(Duration::from_millis(500), Duration::from_secs(5));
        for thread in &waiting {
            let (_, frames) = found.places.iter().find(|p| p.0.contains(thread)).expect("a parked thread waits");
            assert!(frames.len() >= 3 && frames.iter().any(|f| f.contains("+0x")), "{frames:?}");
        }
        assert!(found.moving.iter().any(|(t, _)| *t == busy_id), "{:?}", found.moving);
        assert!(!found.places.iter().any(|p| p.0.contains(&busy_id) || p.0.contains(&id())));
        assert_eq!(found.left, 0);
        // With nothing left of the budget they are counted, not stopped.
        assert!(look(Duration::from_millis(100), Duration::ZERO).left >= 3);
        stop.store(true, Ordering::Relaxed);
        busy.join().unwrap();
        for (go, thread) in parked {
            go.send(1).unwrap();
            assert_eq!(thread.join().unwrap(), 2);
        }
    }
}
