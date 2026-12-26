//! mac: `VICTORY_ARGS_PLAN=1` (off by default): what binding one stage of a
//! pipeline takes is worked out once ([`StagePlan`]), after WinMac's #627
//! (mattvicemusic, GPL-3.0-or-later): where each of its root arguments comes
//! from (a root constant, a root view, a table of ours) and which slots of
//! the title's tables it reads. All of that follows from the pipeline's
//! layout and the program, which never change; a draw or dispatch then only
//! fetches the values ([`Recording::arguments_by_plan`]). Without the switch
//! every call walks the root signature and, for each of its parameters, the
//! stage's bindings ([`Recording::arguments_as_usual`]). Here by way of
//! ZverDVD M1 Max v0.5.0 (25588283).
//!
//! Taken of #627: the plan and its use. Not taken: its changed slots brought
//! up to date once a draw (here once a stage, as before), its shortcut of
//! the open pass, its counts of draws by list, its streams' spare memory.
//!
//! A list's arguments are made one way from its Reset to its Close: which is
//! asked once, at its start ([`now`]). With `VICTORY_METAL_AB=args_plan` it is
//! on for the lists begun in half B of those halves alone.
//!
//! `=check`: every call's arguments are made the usual way, which is what the
//! list gets, and by the plan too, and the bytes and the fixes are compared;
//! differences are counted. Not compared: the slots the two look at (the
//! usual way has made them by then). It has no halves.
//!
//! Tests run with `VICTORY_ARGS_PLAN` set compare every call, and fail at a
//! difference.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_shader::emit::UserData;
use victory_shader::emit::root::{ParamKind, Visibility};
use victory_shader::native::RootType;

use super::{ArgFixes, Recording, Root, root_view_note};
use crate::metal::stream::ArgFix;
use crate::pipeline::metal::MetalPipeline;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    On,
    /// On for the lists begun in half B of `VICTORY_METAL_AB=args_plan`.
    Halves,
    Check,
}

fn rule(value: Option<&str>, halves: bool) -> Mode {
    match value.map(str::trim) {
        Some("check") => Mode::Check,
        Some("1") if halves => Mode::Halves,
        Some("1") => Mode::On,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("VICTORY_ARGS_PLAN").ok();
        let mode = rule(value.as_deref(), crate::ab_frames::names("args_plan"));
        if mode != Mode::Off {
            tracing::info!(?mode, "VICTORY_ARGS_PLAN: what binding a pipeline takes is worked out once (the \"arguments by plan\" line after the frame summary)");
        }
        mode
    })
}

/// How a list makes its arguments, from its start to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Now {
    Usual,
    Plan,
    Check,
}

impl Default for Now {
    /// A list that did not start by Reset (a test's) goes by the switch too.
    fn default() -> Now {
        if cfg!(test) { now() } else { Now::Usual }
    }
}

/// For a list that starts now.
pub(super) fn now() -> Now {
    match mode() {
        Mode::Off => Now::Usual,
        Mode::On => Now::Plan,
        Mode::Check => Now::Check,
        Mode::Halves if crate::frame::half_b(crate::frame::current()) => Now::Plan,
        Mode::Halves => Now::Usual,
    }
}

/// Where a root parameter's address comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Address {
    /// The root view the title set at this parameter of its own, as this kind.
    View { slot: u8, kind: ParamKind },
    /// The view heap's view-stride table (root SRV `t255`).
    Strides,
    /// Title memory's page table, the bitmap of written pages, the view
    /// addresses, and the view marks' pair (`crate::metal::pages`).
    PageTable,
    Bitmap,
    ViewAddresses,
    Marks,
    ViewWrites,
    /// 0: nothing of ours or the title's, or what the bridge writes there (a
    /// merged draw's table, a pull variant's record and ring).
    Nothing,
}

/// One of the user data's dwords, or a run of root constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum User {
    /// `count` dwords from `dword` on of the constants at the title's
    /// parameter `slot`, for dwords `index` on.
    Constants { slot: u8, dword: u32, index: u32, count: u32 },
    /// Any other.
    Entry(UserData),
}

/// A root parameter the stage sees.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// `dwords` root constants: the user data (`user`), else zeros.
    Constants { dwords: u32, user: Box<[User]> },
    Address(Address),
}

pub(crate) struct StagePlan {
    steps: Box<[Step]>,
    /// The bytes of its arguments at most, padding included.
    room: usize,
    /// Whether the address of its static samplers' table follows them.
    samplers: bool,
    /// The slots it reads of the title's tables: the table's root parameter
    /// and the slot's byte offset in it, each once, in the program's order.
    tables: Box<[(u8, u64)]>,
}

/// A pipeline's plans, one for each of its `stages`, none worked out yet.
pub(crate) fn unplanned(stages: usize) -> Vec<OnceLock<StagePlan>> {
    (0..stages).map(|_| OnceLock::new()).collect()
}

/// The plan of stage `stage` of `p`, worked out at its first call; `None`
/// where its program has no translation.
fn plan_of(p: &MetalPipeline, stage: usize) -> Option<&StagePlan> {
    let place = p.plans.get(stage)?;
    if let Some(plan) = place.get() {
        return Some(plan);
    }
    let plan = StagePlan::new(p, stage)?;
    Some(place.get_or_init(|| plan))
}

impl StagePlan {
    fn new(p: &MetalPipeline, stage: usize) -> Option<StagePlan> {
        let (shader, visibility) = &p.stages[stage];
        let translated = shader.translated()?;
        let binding = &p.layout.stages[stage];
        // Each stage's container carries `layout.root.for_stage(*visibility)`,
        // so its argument buffer holds only parameters visible to this stage
        // (or all stages), in order from offset 0.
        let seen = |v: Visibility| v == *visibility || v == Visibility::All;
        let mut steps = Vec::new();
        let mut room = 16;
        for (index, param) in p.layout.root.params.iter().enumerate().filter(|(_, param)| seen(param.visibility)) {
            let index = index as u32;
            if let ParamKind::Constants { dwords } = param.kind {
                let ours = binding.user_data.is_some_and(|(at, _)| at == index);
                let user = if ours { user_data(&translated.host.user_data, dwords) } else { Box::default() };
                steps.push(Step::Constants { dwords, user });
                room += dwords as usize * 4;
                continue;
            }
            room += 16;
            let title_slot =
                binding.root_cbvs.iter().chain(&binding.root_srvs).chain(&binding.root_uavs).find(|(_, at)| *at == index).map(|(slot, _)| *slot);
            use victory_shader::emit::{DRAW_TABLE, PULL_RECORD, PULL_RING, VIEW_STRIDES};
            steps.push(Step::Address(match (title_slot, param.kind) {
                (Some(VIEW_STRIDES), ParamKind::Srv) => Address::Strides,
                (Some(DRAW_TABLE | PULL_RECORD), ParamKind::Srv) | (Some(PULL_RING), ParamKind::Uav) => Address::Nothing,
                (Some(slot), kind) => Address::View { slot, kind },
                (None, _) if binding.memory == Some(index) => Address::PageTable,
                (None, _) if binding.memory_dirty == Some(index) => Address::Bitmap,
                (None, _) if binding.view_addresses == Some(index) => Address::ViewAddresses,
                (None, _) if p.layout.marks.is_some_and(|(marks, _)| marks == index) => Address::Marks,
                (None, _) if p.layout.marks.is_some_and(|(_, writes)| writes == index) => Address::ViewWrites,
                (None, _) => Address::Nothing,
            }));
        }
        let mut tables: Vec<(u8, u64)> = Vec::new();
        for u in translated.used.iter().filter(|u| u.root == RootType::Table) {
            let slot = (u.slot, u64::from(u.table_offset_dwords) * 4);
            if !tables.contains(&slot) {
                tables.push(slot);
            }
        }
        let samplers = p.layout.root.samplers.iter().any(|s| seen(s.visibility));
        Some(StagePlan { steps: steps.into(), room, samplers, tables: tables.into() })
    }
}

/// The user data `list` fills `dwords` root constants with: constants that
/// follow each other as one run.
fn user_data(list: &[UserData], dwords: u32) -> Box<[User]> {
    let mut out: Vec<User> = Vec::new();
    for &u in list {
        if u.root != RootType::Constants {
            out.push(User::Entry(u));
            continue;
        }
        // (Nothing takes it.)
        if u.index >= dwords {
            continue;
        }
        if let Some(User::Constants { slot, dword, index, count }) = out.last_mut()
            && *slot == u.slot
            && *dword + *count == u.dword
            && *index + *count == u.index
        {
            *count += 1;
            continue;
        }
        out.push(User::Constants { slot: u.slot, dword: u.dword, index: u.index, count: 1 });
    }
    out.into()
}

impl Recording {
    /// Stage `stage`'s root arguments into `out` and `arg_fixes` by the
    /// pipeline's plan, as [`Recording::arguments_as_usual`] makes them, and
    /// the slots it reads brought up to date (`slots`; the check leaves them,
    /// made by the usual way just before). `None`: there is no plan.
    pub(super) fn arguments_by_plan(
        &mut self,
        p: &MetalPipeline,
        stage: usize,
        compute: bool,
        out: &mut Vec<u8>,
        arg_fixes: &mut ArgFixes,
        slots: bool,
    ) -> Option<bool> {
        let plan = plan_of(p, stage)?;
        let hash = &p.stages[stage].0.hash;
        let roots_i = usize::from(compute);
        out.clear();
        arg_fixes.clear();
        out.reserve(plan.room);
        // (The heaps bound do not change inside a call.)
        let twin = self.view_twin();
        for step in &plan.steps {
            let address = match step {
                Step::Constants { dwords, user } => {
                    if !self.plan_constants(*dwords, user, compute, twin.and_then(|t| t.pair_first()), out, arg_fixes) {
                        return Some(false);
                    }
                    continue;
                }
                Step::Address(address) => *address,
            };
            let mut fix = None;
            let gpu = match address {
                Address::View { slot, kind } => {
                    let nothing = || crate::metal::pages::no_memory(kind == ParamKind::Uav).unwrap_or(0);
                    match self.roots[roots_i].get(usize::from(slot)) {
                        Some(&Root::View(address)) if address != 0 => {
                            let (fallback, cap): (u64, u64) = if kind == ParamKind::Cbv { (1 << 16, 1 << 16) } else { (1 << 20, 256 << 20) };
                            let len = crate::shadow::buffer_holding(address, 1)
                                .map_or(fallback, |(start, len)| (start + len - address).clamp(4, cap));
                            crate::metal::pages::name_holding(address, len);
                            // Resolved again at submission (below).
                            fix = Some((address, len));
                            match self.translate_cached(address, len) {
                                Some(place) => {
                                    if (place.left as u64) < len {
                                        root_view_note(hash, 1, address, len, place.left as u64);
                                    }
                                    place.gpu
                                }
                                None => {
                                    root_view_note(hash, 0, address, len, 0);
                                    nothing()
                                }
                            }
                        }
                        // A null root view (address 0, or never set): ours, rather than GPU address 0.
                        _ => {
                            root_view_note(hash, 2, 0, 0, 0);
                            nothing()
                        }
                    }
                }
                Address::Strides => twin.and_then(|t| t.strides()).unwrap_or(0),
                Address::PageTable => twin.and_then(|t| t.memory()).map_or(0, |(table, _)| table),
                Address::Bitmap => crate::metal::pages::bitmap().unwrap_or(0),
                Address::ViewAddresses => twin.and_then(|t| t.memory()).map_or(0, |(_, addresses)| addresses),
                Address::Marks => twin.and_then(|t| t.marks()).unwrap_or(0),
                Address::ViewWrites => crate::metal::pages::view_writes().unwrap_or(0),
                Address::Nothing => 0,
            };
            // 8-byte entries at 8-byte offsets, as the converter lays them out after an odd count of constants.
            out.resize(out.len().next_multiple_of(8), 0);
            if let Some((va, len)) = fix {
                arg_fixes.push(ArgFix::Gpu { byte: out.len(), va, len });
            }
            out.extend_from_slice(&gpu.to_le_bytes());
        }
        // The stage's static samplers' table, after its parameters (`descriptor::metal::static_sampler_table`).
        if plan.samplers {
            out.resize(out.len().next_multiple_of(8), 0);
            out.extend_from_slice(&p.static_samplers.get(stage).copied().unwrap_or(0).to_le_bytes());
        }
        if slots {
            self.plan_slots(&plan.tables, compute);
        }
        Some(true)
    }

    /// One parameter of root constants: `dwords` of them, filled by `user`.
    /// `false`: a value could not be made, as the usual way gives up there.
    fn plan_constants(
        &mut self,
        dwords: u32,
        user: &[User],
        compute: bool,
        pair_first: Option<u32>,
        out: &mut Vec<u8>,
        arg_fixes: &mut ArgFixes,
    ) -> bool {
        use victory_shader::emit::{ROOT_SRV_VIEW, ROOT_UAV_VIEW, ROOT_VIEW_OFFSET};
        let roots_i = usize::from(compute);
        let base = out.len();
        out.resize(base + dwords as usize * 4, 0);
        // The places found for this parameter's root views, in the recording's buffer.
        let mut places = std::mem::take(&mut self.plan_places);
        places.clear();
        let mut ok = true;
        for user in user {
            let u = match *user {
                User::Constants { slot, dword, index, count } => {
                    let from = match self.roots[roots_i].get(usize::from(slot)) {
                        Some(Root::Constants(c)) => c.get(dword as usize..).unwrap_or_default(),
                        _ => &[],
                    };
                    let at = base + index as usize * 4;
                    for (k, to) in out[at..at + count as usize * 4].chunks_exact_mut(4).enumerate() {
                        to.copy_from_slice(&from.get(k).copied().unwrap_or(0).to_le_bytes());
                    }
                    continue;
                }
                User::Entry(u) => u,
            };
            let root_address = match self.roots[roots_i].get(usize::from(u.slot)) {
                Some(&Root::View(address))
                    if address != 0
                        && u.root == RootType::Descriptor
                        && matches!(u.dword, ROOT_SRV_VIEW | ROOT_UAV_VIEW | ROOT_VIEW_OFFSET) =>
                {
                    Some(address)
                }
                _ => None,
            };
            let value = match root_address {
                Some(address) => {
                    let place = match places.iter().find(|&&(a, _)| a == address) {
                        Some(&(_, place)) => place,
                        None => {
                            crate::metal::pages::name_holding(address, 1);
                            let place = self.translate_root_view_cached(address);
                            places.push((address, place));
                            place
                        }
                    };
                    self.root_view_value(u.dword, place)
                }
                None => self.user_value(compute, u.slot, u.root, u.dword),
            };
            if u.index >= dwords {
                continue;
            }
            let Some(value) = value else {
                ok = false;
                break;
            };
            let byte = base + u.index as usize * 4;
            out[byte..byte + 4].copy_from_slice(&value.to_le_bytes());
            let Some(va) = root_address else { continue };
            if u.dword == ROOT_VIEW_OFFSET {
                arg_fixes.push(ArgFix::WrapOffset { byte, va });
            } else if let Some(first) = pair_first {
                arg_fixes.push(ArgFix::PairIndex { byte, va, first, uav: u.dword == ROOT_UAV_VIEW });
            }
        }
        self.plan_places = places;
        ok
    }

    /// The slots of the title's tables a stage reads: those the title wrote
    /// since are made, and the depth twins and copy-back textures of all are
    /// noted, and for a dispatch the pictures, as
    /// [`Recording::arguments_as_usual`] does.
    fn plan_slots(&mut self, tables: &[(u8, u64)], compute: bool) {
        let roots_i = usize::from(compute);
        /// A table's handle, and which heap holds it: its place among the two, start, end, step and twin.
        type Found = (u64, usize, u64, u64, u64, &'static crate::descriptor::metal::MetalHeap);
        let mut last: Option<(u8, Option<Found>)> = None;
        let mut changed = std::mem::take(&mut self.plan_changed);
        for &(slot, offset) in tables {
            let found = match last {
                Some((known, found)) if known == slot => found,
                _ => {
                    let found = match self.roots[roots_i].get(usize::from(slot)) {
                        Some(&Root::Table(handle)) => self.heap_spans.iter().enumerate().find_map(|(which, span)| {
                            let (start, end, step, twin) = (*span)?;
                            (handle >= start && handle < end).then_some((handle, which, start, end, step, twin))
                        }),
                        _ => None,
                    };
                    last = Some((slot, found));
                    found
                }
            };
            let Some((handle, which, start, end, step, twin)) = found else { continue };
            let at = handle + offset;
            if at < start || at >= end {
                continue;
            }
            let index = ((at - start) / step) as u32;
            if twin.needs_mirror(index, at) {
                changed[which].push((index, at));
                continue;
            }
            if let Some(depth) = twin.depth_at(index) {
                self.pending_twin_uses.push(depth);
            }
            if let Some(resource) = twin.texback_at(index) {
                self.note_texback(resource);
            }
            if compute && let Some(picture) = twin.picture_at(index) {
                self.note_picture(picture);
            }
        }
        for (which, slots) in changed.iter_mut().enumerate() {
            if !slots.is_empty() {
                if let Some((_, _, _, twin)) = self.heap_spans[which] {
                    self.mirror_slots(twin, slots, compute);
                }
                slots.clear();
            }
        }
        self.plan_changed = changed;
    }

    /// The check: the usual way made `usual` (whether it could, the bytes,
    /// the fixes) of this call; the plan's are made beside it and compared.
    pub(super) fn check_plan(&mut self, p: &MetalPipeline, stage: usize, compute: bool, usual: (bool, &[u8], &ArgFixes)) {
        let (mut bytes, mut fixes) = (Vec::new(), ArgFixes::new());
        // (No plan: the usual way could not make the arguments either.)
        let ok = self.arguments_by_plan(p, stage, compute, &mut bytes, &mut fixes, false).unwrap_or(false);
        CHECKED[0].fetch_add(1, Ordering::Relaxed);
        if ok == usual.0 && (!ok || (bytes == usual.1 && same_fixes(&fixes, usual.2))) {
            return;
        }
        CHECKED[1].fetch_add(1, Ordering::Relaxed);
        if CHECKED[2].fetch_add(1, Ordering::Relaxed) < 8 {
            let first = bytes.iter().zip(usual.1).position(|(a, b)| a != b);
            tracing::warn!(
                hash = %p.stages[stage].0.hash,
                stage,
                made = ?(ok, usual.0),
                bytes = ?(bytes.len(), usual.1.len()),
                ?first,
                fixes = ?(fixes.len(), usual.2.len()),
                "VICTORY_ARGS_PLAN=check: the plan's arguments are not the usual way's"
            );
        }
        #[cfg(test)]
        assert_eq!((ok, &bytes[..], format!("{fixes:?}")), (usual.0, usual.1, format!("{:?}", usual.2)), "VICTORY_ARGS_PLAN: a call's arguments differ");
    }
}

fn same_fixes(a: &ArgFixes, b: &ArgFixes) -> bool {
    let words = |fix: &ArgFix| match *fix {
        ArgFix::Gpu { byte, va, len } => (0u8, byte, va, len, false),
        ArgFix::PairIndex { byte, va, first, uav } => (1, byte, va, u64::from(first), uav),
        ArgFix::WrapOffset { byte, va } => (2, byte, va, 0, false),
    };
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| words(a) == words(b))
}

/// Since the last line: calls made by the plan; with the check, calls
/// compared and those that differed, and those that differed since the start.
static CALLS: AtomicU64 = AtomicU64::new(0);
static CHECKED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A list that closes made `calls` calls by the plan.
pub(super) fn count(calls: u32) {
    if calls != 0 {
        CALLS.fetch_add(u64::from(calls), Ordering::Relaxed);
    }
}

fn text(mode: Mode, frames: f64, calls: u64, checked: [u64; 3]) -> String {
    match mode {
        Mode::Check => format!(
            "arguments by plan (VICTORY_ARGS_PLAN=check): {:.0} calls a frame made the usual way and by the plan and compared, \
             {} of them not the same ({} since the start)",
            checked[0] as f64 / frames,
            checked[1],
            checked[2]
        ),
        Mode::Halves => format!(
            "arguments by plan (VICTORY_ARGS_PLAN=1, VICTORY_METAL_AB=args_plan): {:.0} calls a frame, all in the frames of half B",
            calls as f64 / frames
        ),
        _ => format!("arguments by plan (VICTORY_ARGS_PLAN=1): {:.0} calls a frame", calls as f64 / frames),
    }
}

/// The line for every frame summary, over its `frames` frames; `None`
/// without the switch.
pub(crate) fn line(frames: f64) -> Option<String> {
    let mode = mode();
    if mode == Mode::Off {
        return None;
    }
    let checked = [CHECKED[0].swap(0, Ordering::Relaxed), CHECKED[1].swap(0, Ordering::Relaxed), CHECKED[2].load(Ordering::Relaxed)];
    Some(text(mode, frames.max(1.0), CALLS.swap(0, Ordering::Relaxed), checked))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_its_halves_and_its_check() {
        for (value, halves, want) in [
            (None, true, Mode::Off),
            (Some("0"), false, Mode::Off),
            (Some(" 1 "), false, Mode::On),
            (Some("1"), true, Mode::Halves),
            (Some("check"), true, Mode::Check),
        ] {
            assert_eq!(rule(value, halves), want, "{value:?} {halves}");
        }
    }

    #[test]
    fn the_line_says_how_many_calls_went_by_the_plan() {
        assert!(text(Mode::Halves, 100.0, 400_000, [0; 3]).ends_with(": 4000 calls a frame, all in the frames of half B"));
        assert!(text(Mode::On, 100.0, 400_000, [0; 3]).ends_with(": 4000 calls a frame"));
        assert!(text(Mode::Check, 100.0, 0, [800_000, 1, 2]).contains(": 8000 calls a frame made the usual way and by the plan and compared, 1 of them"));
    }

    /// From WinMac's #627.
    #[test]
    fn constants_that_follow_each_other_are_one_run() {
        let c = |index, slot, dword| UserData { index, slot, root: RootType::Constants, dword };
        let table = UserData { index: 7, slot: 3, root: RootType::Table, dword: 0 };
        let list = [
            c(0, 2, 4),
            c(1, 2, 5),
            c(2, 2, 6),
            // Another parameter, a gap in the constants, a gap in the dwords.
            c(3, 1, 7),
            c(4, 1, 9),
            c(6, 1, 10),
            table,
            c(8, 1, 11),
            // Past the constants there are: nothing takes it.
            c(16, 1, 12),
        ];
        let run = |slot, dword, index, count| User::Constants { slot, dword, index, count };
        assert_eq!(
            user_data(&list, 16)[..],
            [run(2, 4, 0, 3), run(1, 7, 3, 1), run(1, 9, 4, 1), run(1, 10, 6, 1), User::Entry(table), run(1, 11, 8, 1)]
        );
    }
}
