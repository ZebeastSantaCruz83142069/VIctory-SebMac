//! mac: the sampler's looks through Mach (`VICTORY_PROFILE_MACH=1`); what
//! they are and how they are summed is in `profile::mach`.
//!
//! The bridge pairs each watched thread with its Mach thread (by the TEB
//! Wine keeps at gs:0x30 in the thread's TSD, else by its stack pointer)
//! and, for a look, stops it with `thread_suspend`, takes its x86 registers
//! and copies its PE stack with `vm_read_overwrite`, which fails instead of
//! faulting, and lets it go. While a thread stands stopped nothing of ours
//! allocates, takes a lock or calls the loader: all of that happens in the
//! bridge, in C, between the stop and the resumption. Threads not paired
//! are looked at as before, the Wine way, with its quiet time after
//! exceptions.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, RtlLookupFunctionEntry,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

use super::super::MAX_DEPTH;
use super::super::mach::{self, Look, RUNNING};
use super::super::report::{Header, Kind, Scale};
use super::super::walk::{self, Copied};
use super::{MAX_GAP_US, Pending, Sampler, State, read};
use crate::metal::bridge::{self, Bridge, Call, MachLookArgs, MachMatchArgs, MachNameArgs, MachPollArgs, MachWant};

/// Unix addresses named at most (each new one costs a `dladdr`).
const NAMES_MOST: usize = 1 << 16;

/// A unix address's image, its `image!symbol` and `image!symbol+offset`.
type Named = (String, String, String);

/// The bridge, and the sums of the Mach view.
pub(in crate::profile) struct Side {
    bridge: Bridge,
    look: Box<MachLookArgs>,
    /// The PE images as sorted `[from, to)` pairs, and the module list they
    /// were made from.
    ranges: Vec<u64>,
    ranges_of: Option<Instant>,
    /// `KiUserExceptionDispatcher`'s code.
    dispatcher: (u64, u64),
    names: HashMap<u64, Option<Named>>,
    pub(super) totals: mach::Totals,
    /// The round's poll: the ports (0: not paired, or ended), and each
    /// one's run state and CPU time.
    ports: Vec<u64>,
    polled: Vec<[u64; 2]>,
}

/// What a look through Mach found: the sample's frames and function, the
/// PE frames and function, where the thread was, its unix place, whether
/// it was in a file read, and its own instruction pointer.
pub(in crate::profile) struct Last {
    frames: [u64; MAX_DEPTH],
    depth: usize,
    function: u64,
    pe: [u64; MAX_DEPTH],
    n_pe: usize,
    place: mach::Where,
    unix: Option<String>,
    pe_function: u64,
    io: bool,
    raw: u64,
}

impl Side {
    /// Loads the bridge, checks its ABI, and runs a look's code once with
    /// nothing stopped (`copy`: the sampler's stack copy, `stack` bytes).
    pub(super) fn new(copy: *mut u8, stack: usize) -> Result<Side, String> {
        let bridge = Bridge::load()?;
        let abi = bridge.library_abi();
        if abi != bridge::ABI {
            return Err(format!(
                "the Metal bridge has ABI {abi} and victory.exe {}: build the bridge again (docs/USAGE.md)",
                bridge::ABI
            ));
        }
        let mut side = Side {
            bridge,
            look: Box::default(),
            ranges: Vec::new(),
            ranges_of: None,
            dispatcher: dispatcher(),
            names: HashMap::new(),
            totals: mach::Totals::default(),
            ports: Vec::new(),
            polled: Vec::new(),
        };
        // Under Rosetta the bridge's code is translated when first run, and
        // a thread stopped while it holds the translator would hold up that
        // first look: run it on our own stack first.
        for _ in 0..3 {
            *side.look = MachLookArgs {
                copy: copy as u64,
                room: stack as u64,
                ..MachLookArgs::default()
            };
            // SAFETY: the entry's struct; port 0 stops nothing, and the copy
            // has room for `stack` bytes (4 KiB at most are written).
            unsafe { side.bridge.call(Call::MachLook, &mut *side.look) };
        }
        // The copy is zero past what a look copies.
        // SAFETY: inside the copy.
        unsafe { copy.write_bytes(0, stack.min(4096)) };
        Ok(side)
    }

    /// `image!symbol+offset` for a unix address named before.
    pub(super) fn name(&self, at: u64) -> Option<String> {
        self.names.get(&at)?.as_ref().map(|n| n.2.clone())
    }

    /// Names unix address `at` (once; `None` if `dladdr` knows nothing of it
    /// or too many were named).
    fn resolve(&mut self, at: u64) -> Option<&Named> {
        if !self.names.contains_key(&at) {
            if self.names.len() >= NAMES_MOST {
                return None;
            }
            let mut args = MachNameArgs {
                at,
                ok: 0,
                offset: 0,
                image: [0; 64],
                symbol: [0; 128],
            };
            // SAFETY: the entry's struct; no thread of ours is stopped.
            unsafe { self.bridge.call(Call::MachName, &mut args) };
            let named = (args.ok != 0).then(|| {
                let image = bridge::text(&args.image);
                let symbol = bridge::text(&args.symbol);
                let key = if symbol.is_empty() { image.clone() } else { format!("{image}!{symbol}") };
                let full = format!("{key}+{:#x}", args.offset);
                (image, key, full)
            });
            self.names.insert(at, named);
        }
        self.names.get(&at)?.as_ref()
    }
}

/// `KiUserExceptionDispatcher`'s code, by its unwind data (else 256 bytes).
fn dispatcher() -> (u64, u64) {
    // SAFETY: plain loader queries with NUL-ended names.
    let at = unsafe {
        let ntdll = GetModuleHandleW([110u16, 116, 100, 108, 108, 0].as_ptr());
        GetProcAddress(ntdll, c"KiUserExceptionDispatcher".as_ptr().cast())
    };
    let Some(at) = at else {
        return (0, 0);
    };
    let at = at as usize as u64;
    let mut image = 0;
    // SAFETY: a lookup in ntdll's table.
    let entry = unsafe { RtlLookupFunctionEntry(at, &mut image, std::ptr::null_mut()) };
    if entry.is_null() {
        (at, at + 256)
    } else {
        // SAFETY: the image's own table entry.
        let e = unsafe { *entry };
        (image + u64::from(e.BeginAddress), image + u64::from(e.EndAddress))
    }
}

impl Sampler {
    /// Pairs watched threads not paired yet with their Mach threads.
    pub(super) fn pair_mach(&mut self) {
        let Some(side) = self.mach.as_mut() else {
            return;
        };
        let mut wants = Vec::new();
        let mut index = Vec::new();
        for (i, t) in self.threads.iter().enumerate() {
            if t.port != 0 || t.ended.is_some() || t.teb == 0 {
                continue;
            }
            // The stack's base and limit, from the thread's block (read
            // through a call that fails rather than faults if it is gone).
            let Some(bytes) = read(t.teb as u64 + 8, 16) else {
                continue;
            };
            let word = |k: usize| u64::from_le_bytes(bytes[k..k + 8].try_into().unwrap_or([0; 8]));
            wants.push(MachWant {
                teb: t.teb as u64,
                high: word(0),
                low: word(8),
                ..MachWant::default()
            });
            index.push(i);
        }
        if !wants.is_empty() {
            let mut args = MachMatchArgs {
                wants: wants.as_mut_ptr() as u64,
                count: wants.len() as u64,
                ..MachMatchArgs::default()
            };
            // SAFETY: the entry's struct, `count` wants behind it.
            unsafe { side.bridge.call(Call::MachMatch, &mut args) };
            for (w, &i) in wants.iter().zip(&index) {
                if w.port != 0 {
                    // The group: its Mach base priority and where it started.
                    let started = match self.modules.find(self.threads[i].start).map(|m| m.kind) {
                        Some(Kind::Title) => mach::STARTED_TITLE,
                        Some(Kind::Runtime) => mach::STARTED_RUNTIME,
                        Some(Kind::System) => mach::STARTED_SYSTEM,
                        None => mach::STARTED_UNKNOWN,
                    };
                    let t = &mut self.threads[i];
                    t.port = w.port;
                    t.group = mach::group(w.priority, started);
                    side.totals.paired[(w.how as usize).min(2)] += 1;
                    tracing::debug!(thread = t.id, name = t.name.as_str(), how = w.how, priority = w.priority, "profile: paired with its Mach thread");
                }
            }
        }
        side.totals.unpaired = self
            .threads
            .iter()
            .filter(|t| t.port == 0 && t.ended.is_none())
            .count() as u64;
    }

    /// Looks at paired thread `i` through Mach: its sample, or `None` if
    /// the look failed.
    pub(super) fn look_mach(&mut self, i: usize, waiting: bool, idle: u64, depth: usize) -> Option<Pending> {
        // Not runnable, and no CPU time since its last look: it has not run
        // since, and stands where that look found it.
        if let Some(&[state, cpu]) = self.mach.as_ref()?.polled.get(i)
            && state != 0
            && state != RUNNING
            && self.threads[i].cpu_first.is_some()
            && cpu == self.threads[i].cpu_last
            && let Some(last) = self.threads[i].mach_last.take()
        {
            self.mach.as_mut()?.totals.repeats += 1;
            return self.finish_mach(i, last, state, cpu, waiting, idle);
        }
        let (port, teb) = (self.threads[i].port, self.threads[i].teb as u64);
        let (high, low) = match read(teb + 8, 16) {
            Some(b) => (
                u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8])),
                u64::from_le_bytes(b[8..16].try_into().unwrap_or([0; 8])),
            ),
            None => (0, 0),
        };
        if self.mach.as_ref().is_some_and(|m| m.ranges_of != self.modules_at) {
            let mut ranges: Vec<u64> = self.modules.iter().flat_map(|m| [m.base, m.base + m.size]).collect();
            // Sorted by start, as the bridge searches them.
            let mut pairs: Vec<[u64; 2]> = ranges.chunks(2).map(|c| [c[0], c[1]]).collect();
            pairs.sort_unstable();
            ranges = pairs.concat();
            let side = self.mach.as_mut()?;
            side.ranges = ranges;
            side.ranges_of = self.modules_at;
        }
        let side = self.mach.as_mut()?;
        let a = &mut *side.look;
        *a = MachLookArgs {
            port,
            low,
            high,
            copy: self.copy as u64,
            room: self.config.stack as u64,
            ranges: side.ranges.as_ptr() as u64,
            nranges: side.ranges.len() as u64 / 2,
            ..MachLookArgs::default()
        };
        // SAFETY: the entry's struct; the copy has room for `room` bytes
        // after 15 of offset, the ranges are ours and outlive the call.
        unsafe { side.bridge.call(Call::MachLook, a) };
        let unix_ret = a.unix_ret;
        let (ok, found, run_state, raw, raw_rsp, user, got, offset) = (
            a.ok != 0,
            a.found,
            a.run_state,
            a.regs[16],
            a.regs[7],
            a.user,
            a.got as usize,
            a.offset as usize,
        );
        let cpu = a.user_ns + a.system_ns;
        side.totals.looks += 1;
        side.totals.held_ns += a.held_ns;
        side.totals.held_max_ns = side.totals.held_max_ns.max(a.held_ns);
        for (k, limit) in [1_000_000, 10_000_000, 100_000_000].into_iter().enumerate() {
            side.totals.held_over[k] += u64::from(a.held_ns > limit);
        }
        if !ok {
            side.totals.failed += 1;
            self.failed += 1;
            self.threads[i].failures += 1;
            if self.threads[i].failures >= 3 {
                self.check_ended(i, false);
            }
            return None;
        }
        side.totals.found[(found as usize).min(2)] += 1;
        let off_stack = !(raw_rsp >= low && raw_rsp < high);
        if found == 0 && off_stack {
            side.totals.lost_context += 1;
        }
        // What an earlier, longer copy left behind it.
        let end = offset + got;
        if end < self.dirty {
            // SAFETY: inside the copy.
            unsafe { self.copy.add(end).write_bytes(0, self.dirty - end) };
        }
        self.dirty = end;
        (self.low, self.high, self.offset) = (low as usize, high as usize, offset);

        let raw_pe = self.modules.find(raw).map(|m| m.kind);
        // A signal context is the thread's only with `_sigtramp` below it;
        // otherwise an earlier signal left it on the stack (the first runs
        // with unix callers found 177 ms a frame of the pool's waits in
        // NtWaitForSingleObject so taken for a signal handler's).
        let found = if found == 1 && raw_pe.is_none() && !self.under_sigtramp(raw, &unix_ret)? {
            self.mach.as_mut()?.totals.stale_signal += 1;
            0
        } else {
            found
        };
        // The PE context: walked when it is one (found on the stack, or the
        // thread's own in PE code).
        let mut pe = [0u64; MAX_DEPTH];
        let mut n_pe = 0;
        if found != 0 || raw_pe.is_some() {
            let c = &mut self.context.0;
            c.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
            (c.Rax, c.Rbx, c.Rcx, c.Rdx, c.Rdi, c.Rsi, c.Rbp, c.Rsp) =
                (user[0], user[1], user[2], user[3], user[4], user[5], user[6], user[7]);
            (c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15) =
                (user[8], user[9], user[10], user[11], user[12], user[13], user[14], user[15]);
            c.Rip = user[16];
            c.EFlags = user[17] as u32;
            let copied = Copied {
                base: self.copy as usize,
                room: self.room,
                offset,
                got,
            };
            // SAFETY: the copy is ours, with zeroes after what was copied.
            n_pe = unsafe { walk::walk(c, &copied, self.low, self.high, &mut pe[..depth]) };
        }
        // The sample's frames: the unix instruction pointer, then the PE ones.
        let mut frames = [0u64; MAX_DEPTH];
        let mut n = 0;
        if raw_pe.is_none() {
            frames[0] = raw;
            n = 1;
        }
        let take = n_pe.min(depth - n);
        frames[n..n + take].copy_from_slice(&pe[..take]);
        n += take;

        let (d0, d1) = self.mach.as_ref()?.dispatcher;
        let dispatch = pe[..n_pe].iter().any(|&f| f >= d0 && f < d1);
        let named = if raw_pe.is_none() { self.mach.as_mut()?.resolve(raw).cloned() } else { None };
        let place = mach::classify(found, dispatch, raw_pe, named.as_ref().map_or("", |n| n.0.as_str()));
        let unix = match named {
            Some(n) => Some(self.unix_chain(n, &unix_ret)?),
            None => None,
        };
        let function = self.function_of(frames[0]);
        let pe_function = if raw_pe.is_some() { function } else { 0 };
        let last = Box::new(Last {
            frames,
            depth: n,
            function,
            pe,
            n_pe,
            place,
            unix,
            pe_function,
            io: n_pe > 0 && self.io.iter().any(|&(from, to)| pe[0] >= from && pe[0] < to),
            raw,
        });
        self.finish_mach(i, last, run_state, cpu, waiting, idle)
    }

    /// Whether the thread's unix instruction pointer, or a return address
    /// of its unix callers, is in `_sigtramp` (`None`: no Mach side).
    fn under_sigtramp(&mut self, raw: u64, ret: &[u64; 8]) -> Option<bool> {
        let side = self.mach.as_mut()?;
        for at in std::iter::once(raw).chain(ret.iter().copied()) {
            if at == 0 || self.modules.find(at).is_some() {
                continue;
            }
            if side.resolve(at).is_some_and(|n| n.1.ends_with("!_sigtramp")) {
                return Some(true);
            }
        }
        Some(false)
    }

    /// A unix place with what called it: `image!symbol`, then up to three
    /// callers named in unix images, as `<- image!symbol`. The word at the
    /// stack pointer is taken as a return address only under a system
    /// call's stub (a leaf, with no frame of its own); the chain stops at
    /// the first address no unix image has (PE code, or no frame).
    fn unix_chain(&mut self, named: Named, ret: &[u64; 8]) -> Option<String> {
        let mut chain = named.1;
        let leaf = named.0.starts_with("libsystem_kernel");
        let mut callers = 0;
        let mut last = String::new();
        for (k, &at) in ret.iter().enumerate() {
            if (k == 0 && !leaf) || at == 0 || callers == 3 {
                continue;
            }
            if self.modules.find(at).is_some() {
                break;
            }
            let Some(n) = self.mach.as_mut()?.resolve(at) else {
                break;
            };
            // A leaf's caller is often the frame's own function again.
            if n.1 == last {
                continue;
            }
            last.clone_from(&n.1);
            chain.push_str(" <- ");
            chain.push_str(&n.1);
            callers += 1;
        }
        Some(chain)
    }

    /// Every paired thread's run state and CPU time, one call, nothing
    /// stopped (for [`Sampler::look_mach`]).
    pub(super) fn poll_mach(&mut self) {
        let Some(side) = self.mach.as_mut() else {
            return;
        };
        side.ports.clear();
        side.ports.extend(self.threads.iter().map(|t| if t.ended.is_none() { t.port } else { 0 }));
        side.polled.clear();
        side.polled.resize(side.ports.len(), [0; 2]);
        if side.ports.iter().all(|&p| p == 0) {
            return;
        }
        let mut args = MachPollArgs {
            ports: side.ports.as_ptr() as u64,
            count: side.ports.len() as u64,
            out: side.polled.as_mut_ptr() as u64,
            ok: 0,
        };
        // SAFETY: the entry's struct; `count` ports in and two words out
        // for each, both ours.
        unsafe { side.bridge.call(Call::MachPoll, &mut args) };
        side.totals.polls += 1;
    }

    /// The sample of a look (`last`, what it found), or of a round the
    /// thread did not run in (its last look's, again), and the thread's
    /// bookkeeping.
    fn finish_mach(&mut self, i: usize, last: Box<Last>, run_state: u64, cpu: u64, waiting: bool, idle: u64) -> Option<Pending> {
        let state = if run_state == RUNNING {
            State::Running
        } else if last.io {
            State::Io
        } else {
            State::Waiting
        };
        let at = self.us();
        let fallback = self.period_us * if waiting { idle } else { 1 };
        let t = &mut self.threads[i];
        t.same_rip = if last.raw == t.last_rip { t.same_rip.saturating_add(1) } else { 0 };
        t.last_rip = last.raw;
        t.failures = 0;
        t.unseen_last = false;
        t.looks += 1;
        t.looked_us = at;
        t.cpu_first.get_or_insert(cpu);
        t.cpu_last = cpu;
        let us = match at.checked_sub(t.last_us) {
            Some(gap) if t.last_us != 0 && gap <= MAX_GAP_US => gap,
            _ => fallback,
        };
        t.last_us = at;
        t.waits_in_row = if state == State::Waiting { t.waits_in_row.saturating_add(1) } else { 0 };
        let (id, group) = (t.id, t.group);
        self.mach.as_mut()?.totals.add(&Look {
            thread: id,
            group,
            state: run_state,
            us,
            place: last.place,
            unix: last.unix.as_deref(),
            function: last.pe_function,
            frames: &last.pe[..last.n_pe],
        });
        let pending = Pending {
            thread: i,
            us,
            state,
            function: last.function,
            depth: last.depth,
            frames: last.frames,
        };
        self.threads[i].mach_last = Some(last);
        Some(pending)
    }

    /// The Mach view, for the end of the report.
    pub(super) fn render_mach(&self, header: &Header) -> String {
        let Some(side) = self.mach.as_ref() else {
            return String::new();
        };
        let mut cpu: BTreeMap<u64, u64> = BTreeMap::new();
        for t in &self.threads {
            if let Some(first) = t.cpu_first {
                *cpu.entry(t.group).or_default() += t.cpu_last.saturating_sub(first);
            }
        }
        let scale = Scale {
            frames: header.frames,
            seconds: header.seconds,
        };
        side.totals.render(scale, header.seconds, &cpu, &|at| self.name(at), &|f| {
            if f == 0 { "(no unwind data)".to_string() } else { self.name(f) }
        })
    }
}
