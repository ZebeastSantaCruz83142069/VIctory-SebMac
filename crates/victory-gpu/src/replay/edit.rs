//! Changes to a list's commands: the experiments of a replay, and lists cut
//! into pieces that are timed one by one.

use std::collections::{HashMap, HashSet};

use super::wire::{Barrier, Cmd, Loc, NONE};

/// Drops what runs a pipeline of `psos`; how many commands that were.
pub fn skip_pipelines(cmds: Vec<Cmd>, psos: &HashSet<u32>) -> (Vec<Cmd>, u32) {
    let mut bound = NONE;
    let mut dropped = 0;
    let out = cmds
        .into_iter()
        .filter(|c| {
            if let Cmd::Pipeline { pso } = c {
                bound = *pso;
            }
            let drop = c.runs_shaders() && psos.contains(&bound);
            dropped += u32::from(drop);
            !drop
        })
        .collect();
    (out, dropped)
}

/// Drops the barriers of the resources `of` names (transitions; waits for
/// unordered access, of all resources where one names none); how many.
pub fn drop_barriers(cmds: Vec<Cmd>, of: impl Fn(u32) -> bool) -> (Vec<Cmd>, u32) {
    let mut dropped = 0;
    let out = cmds
        .into_iter()
        .filter_map(|c| match c {
            Cmd::Barriers { mut all } => {
                let n = all.len();
                all.retain(|b| match b {
                    Barrier::Transition { res, .. } | Barrier::Uav { res, .. } => !of(*res),
                    Barrier::Alias { .. } => true,
                });
                dropped += (n - all.len()) as u32;
                (!all.is_empty()).then_some(Cmd::Barriers { all })
            }
            c => Some(c),
        })
        .collect();
    (out, dropped)
}

/// A buffer of the replayer's own that commands may name: the results of
/// the argument clamps, kept from a run that made them ([`keep_clamped`]).
pub const RESULTS: u32 = u32::MAX - 1;

/// The root parameters of the host layer's clamp pass (`crate::indirect`):
/// its constants (kind, stride, records, flags; on this line a fifth, the
/// widest dispatch) and its view of where the clamped arguments go.
const CONSTANTS: u32 = 0;
const DEST: u32 = 3;
const COMMON: i32 = super::states::COMMON as i32;
const UAV: i32 = super::states::UNORDERED_ACCESS as i32;
const INDIRECT: i32 = 0x200; // D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT

/// Where the host layer's argument clamps of a frame write, from list to
/// list in the frame's order (a list of clamps alone may come before the
/// lists whose calls they serve), and how much of [`RESULTS`] is taken.
#[derive(Clone, Debug, Default)]
pub struct Clamped {
    /// By buffer and offset a clamp wrote to last: its place in
    /// [`RESULTS`] (several calls may read what one clamp wrote).
    places: HashMap<u32, HashMap<u64, u64>>,
    pub next: u64,
}

/// The host layer's argument clamps in a list: before a call that reads its
/// arguments from a buffer, a pass of the host layer's own copies them, cut
/// to what is safe, into an argument buffer of the list's, which the call
/// then reads. `clamps` are that pass's pipelines. Every clamp gets a place
/// of its own in [`RESULTS`]: by command, the place of each clamp's
/// dispatch and of each call that reads what a clamp wrote.
fn clamped(
    cmds: &[Cmd],
    clamps: &HashSet<u32>,
    state: &mut Clamped,
) -> HashMap<usize, u64> {
    let mut out = HashMap::new();
    let mut bound = NONE;
    // What the compute side has bound: where the pass writes, and how much.
    let mut dest = None;
    let mut bytes = 0;
    for (i, c) in cmds.iter().enumerate() {
        match c {
            Cmd::Pipeline { pso } => bound = *pso,
            Cmd::RootSignature {
                graphics: false, ..
            } => dest = None,
            Cmd::Constants {
                graphics: false,
                param: CONSTANTS,
                offset: 0,
                values,
            } if values.len() >= 4 => bytes = u64::from(values[1]) * u64::from(values[2].max(1)),
            Cmd::RootView {
                graphics: false,
                kind: super::wire::slot::UAV,
                param: DEST,
                va: super::wire::Va::At { res, offset },
            } => dest = Some((*res, *offset)),
            Cmd::Barriers { all } => {
                // A new run can reuse the same buffer and offsets for a batch.
                // Forget the previous run at its next write, never between
                // the list of clamps and the list of draws.
                for b in all {
                    if let Barrier::Transition { res, before: COMMON, after: UAV, .. } = b {
                        state.places.remove(res);
                    }
                }
            }
            Cmd::Dispatch { .. } if clamps.contains(&bound) => {
                if let Some((res, at)) = dest {
                    state.places.entry(res).or_default().insert(at, state.next);
                    out.insert(i, state.next);
                    state.next += bytes.next_multiple_of(16);
                }
            }
            Cmd::Indirect { args, at, .. } => {
                if let Some(place) = state.places.get(args).and_then(|places| places.get(at)) {
                    out.insert(i, *place);
                }
            }
            _ => {}
        }
    }
    out
}

/// The retained buffer starts in COMMON. Return it there after each use
/// in the preparation run, independent of list and submission boundaries.
/// The captured transitions still refer to the original argument buffer.
fn results_transition(before: i32, after: i32) -> Cmd {
    Cmd::Barriers {
        all: vec![Barrier::Transition {
            flags: 0,
            res: RESULTS,
            sub: super::wire::ALL,
            before,
            after,
        }],
    }
}

/// The list with every clamp writing to its place in [`RESULTS`], and the
/// calls reading there: a run of it keeps what [`skip_clamped`]'s calls
/// read. (No copies of what the clamps wrote where they do: a copy with no
/// barriers of its own is not sure to run where it stands.) The frame's
/// lists in order, with one `state`.
pub fn keep_clamped(cmds: Vec<Cmd>, clamps: &HashSet<u32>, state: &mut Clamped) -> Vec<Cmd> {
    let found = clamped(&cmds, clamps, state);
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    for (i, c) in cmds.into_iter().enumerate() {
        let Some(&place) = found.get(&i) else {
            out.push(c);
            continue;
        };
        let access = if matches!(c, Cmd::Indirect { .. }) { INDIRECT } else { UAV };
        out.push(results_transition(COMMON, access));
        match c {
            Cmd::Indirect {
                signature,
                most,
                count,
                count_at,
                ..
            } => out.push(Cmd::Indirect {
                signature,
                most,
                args: RESULTS,
                at: place,
                count,
                count_at,
            }),
            c => {
                // The clamp's dispatch: the view it writes through, set
                // last, becomes one of its place.
                if let Some(Cmd::RootView { va, .. }) = out.iter_mut().rev().find(|c| {
                    matches!(
                        c,
                        Cmd::RootView {
                            graphics: false,
                            param: DEST,
                            ..
                        }
                    )
                }) {
                    *va = super::wire::Va::At {
                        res: RESULTS,
                        offset: place,
                    };
                }
                out.push(c);
            }
        }
        out.push(results_transition(access, COMMON));
    }
    out
}

// Only indirect::bound surrounds an in-place clamp with these exact
// barrier groups. Hoisted clamps can share a buffer with a batch that
// stays, including when its draws are in the next list.
fn in_place_barriers(cmds: &[Cmd], found: &HashMap<usize, u64>) -> HashSet<usize> {
    let transition = |i: usize, res, before, after| {
        let Some(Cmd::Barriers { all }) = cmds.get(i) else { return false };
        let b = match all.as_slice() {
            [Barrier::Uav { flags: 0, res: NONE }, b] => b,
            [b] if after == COMMON => b,
            _ => return false,
        };
        *b == Barrier::Transition { flags: 0, res, sub: super::wire::ALL, before, after }
    };
    let mut omit = HashSet::new();
    let (mut first, mut second) = (None, None);
    for (i, c) in cmds.iter().enumerate() {
        if matches!(c, Cmd::Barriers { .. }) {
            (first, second) = (second, Some(i));
        } else if let Cmd::Indirect { args, .. } = c
            && let (Some(open), Some(read)) = (first, second)
            && found.contains_key(&i)
            && found.contains_key(&(read - 1))
            && matches!(cmds[read - 1], Cmd::Dispatch { .. })
            && transition(open, *args, COMMON, UAV)
            && transition(read, *args, UAV, INDIRECT)
            && transition(i + 1, *args, INDIRECT, COMMON)
            && !cmds[open + 1..read - 1].iter().any(Cmd::works)
            && !cmds[read + 1..i].iter().any(Cmd::works)
        {
            omit.extend([open, read, i + 1]);
        }
    }
    omit
}

/// The list without its argument clamps: the clamp passes (with what binds
/// them, and only their private in-place barriers) are left out, and the
/// calls they served read the arguments kept in [`RESULTS`]. How many
/// passes and how many barriers were left out. The frame's lists in order,
/// with one `state`.
pub fn skip_clamped(
    cmds: Vec<Cmd>,
    clamps: &HashSet<u32>,
    roots: &HashSet<u32>,
    state: &mut Clamped,
) -> (Vec<Cmd>, u32, u32) {
    let found = clamped(&cmds, clamps, state);
    let omit = in_place_barriers(&cmds, &found);
    let (mut passes, mut barriers) = (0, 0);
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    // Where the binding of a clamp pass began, if one is being bound.
    let mut binding: Option<usize> = None;
    let mut bound = NONE;
    for (i, c) in cmds.into_iter().enumerate() {
        match &c {
            Cmd::RootSignature {
                graphics: false,
                root,
            } => binding = roots.contains(root).then_some(out.len()),
            Cmd::Pipeline { pso } => {
                bound = *pso;
                if !clamps.contains(pso) {
                    binding = None;
                }
            }
            Cmd::Constants { graphics: false, .. } | Cmd::RootView { graphics: false, .. } => {}
            Cmd::Dispatch { .. } if clamps.contains(&bound) && found.contains_key(&i) => {
                // The pass and what bound it.
                if let Some(from) = binding.take() {
                    out.truncate(from);
                }
                passes += 1;
                continue;
            }
            Cmd::Barriers { all } if omit.contains(&i) => {
                binding = None;
                barriers += all.len() as u32;
                continue;
            }
            _ => binding = None,
        }
        if let Some(&from) = found.get(&i)
            && let Cmd::Indirect {
                signature,
                most,
                count,
                count_at,
                ..
            } = &c
        {
            out.push(Cmd::Indirect {
                signature: *signature,
                most: *most,
                args: RESULTS,
                at: from,
                count: *count,
                count_at: *count_at,
            });
            continue;
        }
        out.push(c);
    }
    (out, passes, barriers)
}

/// The list with every scissor rectangle one texel: draws cover next to
/// nothing, and what is left of their time is not the pixels'.
pub fn one_texel(cmds: Vec<Cmd>) -> Vec<Cmd> {
    cmds.into_iter()
        .map(|c| match c {
            Cmd::Scissors { all } => Cmd::Scissors {
                all: all.iter().map(|r| [r[0], r[1], r[0] + 1, r[1] + 1]).collect(),
            },
            c => c,
        })
        .collect()
}

/// The list with every dispatch of one thread group.
pub fn one_group(cmds: Vec<Cmd>) -> Vec<Cmd> {
    cmds.into_iter()
        .map(|c| match c {
            Cmd::Dispatch { .. } => Cmd::Dispatch { groups: [1, 1, 1] },
            c => c,
        })
        .collect()
}

/// The list without the commands that work: what it binds and its barriers.
pub fn binds_only(cmds: Vec<Cmd>) -> Vec<Cmd> {
    cmds.into_iter().filter(|c| !c.works()).collect()
}

/// What a command that works is counted as.
pub fn kind(c: &Cmd, dispatches: &HashSet<u32>, mesh: &HashSet<u32>, bound: u32) -> &'static str {
    match c {
        Cmd::Barriers { .. } => "barriers",
        Cmd::Dispatch { .. } => "dispatches",
        Cmd::Indirect { signature, .. } if dispatches.contains(signature) => "indirect dispatches",
        Cmd::Indirect { .. } if mesh.contains(&bound) => "indirect mesh draws",
        Cmd::Indirect { .. } => "indirect draws",
        Cmd::DispatchMesh { .. } => "mesh draws",
        Cmd::Draw { .. } | Cmd::DrawIndexed { .. } => "draws",
        Cmd::ClearDepth { .. }
        | Cmd::ClearTarget { .. }
        | Cmd::ClearUnordered { .. }
        | Cmd::Discard { .. } => "clears",
        Cmd::Resolve { .. } | Cmd::ResolveRegion { .. } => "resolves",
        Cmd::CopyBuffer { .. } => "copies of buffers",
        Cmd::CopyTexture {
            dst: Loc::Placed { .. },
            ..
        } => "copies of textures to buffers",
        Cmd::CopyTexture {
            src: Loc::Placed { .. },
            ..
        } => "copies of buffers to textures",
        Cmd::CopyTexture { .. } => "copies of textures",
        Cmd::CopyResource { .. } => "copies of whole resources",
        _ => "other",
    }
}

/// What a list has bound: the commands that bind it again, in an order that
/// holds (heaps, then root signatures before their arguments).
#[derive(Clone, Debug, Default)]
pub struct Bound {
    heaps: Option<Cmd>,
    rest: Vec<Cmd>,
}

impl Bound {
    /// Takes note of a command; false for one that binds nothing (it works,
    /// or changes resources' states).
    pub fn note(&mut self, c: &Cmd) -> bool {
        // What a command stands in the place of: an earlier one of its key.
        let same = |a: &Cmd, b: &Cmd| match (a, b) {
            (Cmd::Pipeline { .. }, Cmd::Pipeline { .. })
            | (Cmd::Topology { .. }, Cmd::Topology { .. })
            | (Cmd::Viewports { .. }, Cmd::Viewports { .. })
            | (Cmd::Scissors { .. }, Cmd::Scissors { .. })
            | (Cmd::BlendFactor { .. }, Cmd::BlendFactor { .. })
            | (Cmd::StencilRef { .. }, Cmd::StencilRef { .. })
            | (Cmd::DepthBounds { .. }, Cmd::DepthBounds { .. })
            | (Cmd::IndexBuffer { .. }, Cmd::IndexBuffer { .. })
            | (Cmd::Targets { .. }, Cmd::Targets { .. }) => true,
            (
                Cmd::RootSignature { graphics: a, .. },
                Cmd::RootSignature { graphics: b, .. },
            ) => a == b,
            (
                Cmd::Table {
                    graphics: a,
                    param: p,
                    ..
                },
                Cmd::Table {
                    graphics: b,
                    param: q,
                    ..
                },
            )
            | (
                Cmd::RootView {
                    graphics: a,
                    param: p,
                    ..
                },
                Cmd::RootView {
                    graphics: b,
                    param: q,
                    ..
                },
            ) => (a, p) == (b, q),
            (
                Cmd::Constants {
                    graphics: a,
                    param: p,
                    offset: o,
                    values: v,
                },
                Cmd::Constants {
                    graphics: b,
                    param: q,
                    offset: n,
                    values: w,
                },
            ) => (a, p, o, v.len()) == (b, q, n, w.len()),
            (
                Cmd::VertexBuffers {
                    start: a, count: n, ..
                },
                Cmd::VertexBuffers {
                    start: b, count: m, ..
                },
            ) => (a, n) == (b, m),
            _ => false,
        };
        match c {
            Cmd::Heaps { .. } => self.heaps = Some(c.clone()),
            Cmd::RootSignature { graphics, .. } => {
                // A new root signature has no arguments yet.
                self.rest.retain(|old| {
                    !matches!(
                        old,
                        Cmd::RootSignature { graphics: g, .. }
                        | Cmd::Table { graphics: g, .. }
                        | Cmd::Constants { graphics: g, .. }
                        | Cmd::RootView { graphics: g, .. } if g == graphics
                    )
                });
                self.rest.push(c.clone());
            }
            Cmd::Pipeline { .. }
            | Cmd::Topology { .. }
            | Cmd::Viewports { .. }
            | Cmd::Scissors { .. }
            | Cmd::BlendFactor { .. }
            | Cmd::StencilRef { .. }
            | Cmd::DepthBounds { .. }
            | Cmd::IndexBuffer { .. }
            | Cmd::Targets { .. }
            | Cmd::Table { .. }
            | Cmd::RootView { .. }
            | Cmd::Constants { .. }
            | Cmd::VertexBuffers { .. } => {
                self.rest.retain(|old| !same(old, c));
                self.rest.push(c.clone());
            }
            _ => return false,
        }
        true
    }

    /// The commands that bind again what is bound.
    pub fn again(&self) -> impl Iterator<Item = &Cmd> {
        self.heaps.iter().chain(&self.rest)
    }
}

/// A piece of a list: commands that can run as a list of their own.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub cmds: Vec<Cmd>,
    /// What its work is counted as, and the pipeline it runs ([`NONE`] for
    /// work that runs none).
    pub kind: &'static str,
    pub pso: u32,
    /// Its commands that work.
    pub works: u32,
}

/// Cuts a list into pieces: each holds the commands that work of one kind
/// with one pipeline bound, one after the other, with what is bound at its
/// start bound again in front and the barriers and bindings between them
/// in their places. Run in order, the pieces do what the list does.
pub fn pieces(cmds: &[Cmd], dispatches: &HashSet<u32>, mesh: &HashSet<u32>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut bound = Bound::default();
    let mut pso = NONE;
    // What came since the last command that works, and what was bound
    // before it.
    let mut since: Vec<Cmd> = Vec::new();
    let mut before = bound.clone();
    for c in cmds {
        if let Cmd::Pipeline { pso: p } = c {
            pso = *p;
        }
        let works = c.works();
        if !works {
            bound.note(c);
            since.push(c.clone());
            continue;
        }
        let runs = if c.runs_shaders() { pso } else { NONE };
        let k = kind(c, dispatches, mesh, pso);
        match out.last_mut() {
            Some(last) if last.kind == k && last.pso == runs => {
                last.cmds.append(&mut since);
                last.cmds.push(c.clone());
                last.works += 1;
            }
            _ => {
                let mut all: Vec<Cmd> = before.again().cloned().collect();
                all.append(&mut since);
                all.push(c.clone());
                out.push(Piece {
                    cmds: all,
                    kind: k,
                    pso: runs,
                    works: 1,
                });
            }
        }
        before = bound.clone();
    }
    // What follows the last work (barriers, mostly) still has to run.
    if !since.is_empty() {
        match out.last_mut() {
            Some(last) => last.cmds.append(&mut since),
            None => out.push(Piece {
                cmds: since,
                kind: "other",
                pso: NONE,
                works: 0,
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::wire::{Va, slot};

    fn pipeline(pso: u32) -> Cmd {
        Cmd::Pipeline { pso }
    }

    fn draw(n: u32) -> Cmd {
        Cmd::Draw {
            vertices: n,
            instances: 1,
            first: 0,
            first_instance: 0,
        }
    }

    fn barrier(res: u32) -> Cmd {
        Cmd::Barriers {
            all: vec![Barrier::Uav { flags: 0, res }],
        }
    }

    fn root(graphics: bool, root: u32) -> Cmd {
        Cmd::RootSignature { graphics, root }
    }

    fn table(graphics: bool, param: u32, slot: u32) -> Cmd {
        Cmd::Table {
            graphics,
            param,
            heap: 1,
            slot,
        }
    }

    #[test]
    fn pipelines_are_skipped() {
        let copy = Cmd::CopyResource { dst: 1, src: 2 };
        let cmds = vec![
            pipeline(1),
            draw(3),
            pipeline(2),
            draw(4),
            copy.clone(),
            Cmd::Dispatch { groups: [1, 1, 1] },
            pipeline(1),
            draw(5),
        ];
        let (left, dropped) = skip_pipelines(cmds, &HashSet::from([2]));
        assert_eq!(dropped, 2);
        assert_eq!(
            left,
            [pipeline(1), draw(3), pipeline(2), copy, pipeline(1), draw(5)]
        );
    }

    #[test]
    fn barriers_are_dropped() {
        let transition = |res| Barrier::Transition {
            flags: 0,
            res,
            sub: 0,
            before: 0,
            after: 8,
        };
        let cmds = vec![
            Cmd::Barriers {
                all: vec![transition(1), transition(2), Barrier::Uav { flags: 0, res: 1 }],
            },
            draw(3),
            barrier(1),
            Cmd::Barriers {
                all: vec![Barrier::Alias {
                    flags: 0,
                    before: 1,
                    after: 2,
                }],
            },
        ];
        let (left, dropped) = drop_barriers(cmds.clone(), |id| id == 1);
        assert_eq!(dropped, 3);
        assert_eq!(
            left,
            [
                Cmd::Barriers {
                    all: vec![transition(2)]
                },
                draw(3),
                cmds[3].clone()
            ]
        );
        assert_eq!(drop_barriers(cmds, |_| true).1, 4);
    }

    #[test]
    fn clamps_are_kept_and_skipped() {
        let (clamp, clamp_root) = (9, 8);
        let view = |param, res, offset| Cmd::RootView {
            graphics: false,
            kind: slot::UAV,
            param,
            va: Va::At { res, offset },
        };
        // Two records of 12 bytes.
        let constants = Cmd::Constants {
            graphics: false,
            param: 0,
            offset: 0,
            values: vec![2, 12, 2, 0],
        };
        let transition = |res, before, after| Cmd::Barriers {
            all: vec![
                Barrier::Uav { flags: 0, res: NONE },
                Barrier::Transition {
                    flags: 0,
                    res,
                    sub: u32::MAX,
                    before,
                    after,
                },
            ],
        };
        let call = |args, at| Cmd::Indirect {
            signature: 5,
            most: 2,
            args,
            at,
            count: NONE,
            count_at: 0,
        };
        let dispatch = Cmd::Dispatch { groups: [1, 1, 1] };
        let cmds = vec![
            // The title's own pass, and a call it feeds unclamped.
            root(false, 1),
            pipeline(1),
            view(3, 40, 0),
            dispatch.clone(),
            call(40, 0),
            // A clamped call.
            transition(50, 0, 8),
            root(false, clamp_root),
            pipeline(clamp),
            constants.clone(),
            view(2, 70, 0),
            view(3, 50, 16),
            dispatch.clone(),
            transition(50, 8, 0x200),
            root(false, 1),
            pipeline(1),
            call(50, 16),
            transition(50, 0x200, 0),
            // Another call that reads what that clamp wrote.
            call(50, 16),
        ];
        let clamps = HashSet::from([clamp]);
        let mut state = Clamped {
            next: 96,
            ..Default::default()
        };
        // Kept: the clamp writes to its place, and its calls read there.
        let kept = keep_clamped(cmds.clone(), &clamps, &mut state);
        assert_eq!(state.next, 128);
        let mut expected = cmds.clone();
        expected[10] = view(3, RESULTS, 96);
        expected[15] = call(RESULTS, 96);
        expected[17] = call(RESULTS, 96);
        for (i, access) in [(17, INDIRECT), (15, INDIRECT), (11, UAV)] {
            expected.insert(i + 1, results_transition(access, COMMON));
            expected.insert(i, results_transition(COMMON, access));
        }
        assert_eq!(kept, expected);
        let mut state = Clamped {
            next: 96,
            ..Default::default()
        };
        let roots = HashSet::from([clamp_root]);
        let (left, passes, barriers) = skip_clamped(cmds.clone(), &clamps, &roots, &mut state);
        assert_eq!((passes, barriers, state.next), (1, 6, 128));
        assert_eq!(
            left,
            [
                cmds[0].clone(),
                cmds[1].clone(),
                cmds[2].clone(),
                dispatch.clone(),
                call(40, 0),
                root(false, 1),
                pipeline(1),
                call(RESULTS, 96),
                call(RESULTS, 96),
            ]
        );
        // A different pass between the transitions must keep its ordering.
        let mut interleaved = cmds.clone();
        interleaved.insert(15, draw(3));
        let (left, passes, barriers) = skip_clamped(interleaved, &clamps, &roots, &mut Clamped::default());
        assert_eq!((passes, barriers), (1, 0));
        assert!(left.contains(&draw(3)));
        // A list of clamps alone, and the calls they serve in the next one;
        // a place written twice is read as it was written last.
        let ahead: Vec<Cmd> = [0, 24, 0]
            .into_iter()
            .flat_map(|at| {
                [
                    root(false, clamp_root),
                    pipeline(clamp),
                    constants.clone(),
                    view(3, 60, at),
                    dispatch.clone(),
                ]
            })
            .collect();
        let calls = vec![call(60, 24), call(60, 0), call(60, 48)];
        let mut state = Clamped::default();
        let first = keep_clamped(ahead.clone(), &clamps, &mut state);
        assert_eq!(first[3], view(3, RESULTS, 0));
        assert_eq!(first[10], view(3, RESULTS, 32));
        assert_eq!(first[17], view(3, RESULTS, 64));
        let second = keep_clamped(calls.clone(), &clamps, &mut state);
        assert_eq!(
            second,
            [
                results_transition(COMMON, INDIRECT),
                call(RESULTS, 32),
                results_transition(INDIRECT, COMMON),
                results_transition(COMMON, INDIRECT),
                call(RESULTS, 64),
                results_transition(INDIRECT, COMMON),
                call(60, 48),
            ]
        );
        let mut state = Clamped::default();
        let (first, passes, _) = skip_clamped(ahead, &clamps, &roots, &mut state);
        assert_eq!((first.len(), passes), (0, 3));
        let (second, _, _) = skip_clamped(calls, &clamps, &roots, &mut state);
        assert_eq!(second, [call(RESULTS, 32), call(RESULTS, 64), call(60, 48)]);
    }

    #[test]
    fn hoisted_batches_keep_their_transitions_and_reused_offsets() {
        let clamps = HashSet::from([9]);
        let roots = HashSet::from([8]);
        let view = |param, res, offset| Cmd::RootView {
            graphics: false,
            kind: slot::UAV,
            param,
            va: Va::At { res, offset },
        };
        let transition = |before, after| Cmd::Barriers {
            all: vec![Barrier::Transition { flags: 0, res: 50, sub: u32::MAX, before, after }],
        };
        let call = |args, at| Cmd::Indirect { signature: 5, most: 1, args, at, count: NONE, count_at: 0 };
        let dispatch = Cmd::Dispatch { groups: [1, 1, 1] };
        let batch = [barrier(NONE), root(false, 11), pipeline(12), view(6, 50, 0), dispatch.clone()];
        let mut kept = Clamped::default();
        let mut skipped = Clamped::default();
        // Two batch calls and one standalone call in the same buffer. On
        // reuse the old standalone offset belongs to the batch instead.
        for (solo, result) in [(32, 0), (0, 16)] {
            let mut before = vec![transition(0, 8)];
            let mut after = vec![transition(8, 0x200)];
            if solo == 32 {
                before.extend(batch.clone());
            } else {
                after.splice(..0, batch.clone());
            }
            before.push(barrier(NONE));
            let mut setup = vec![
                root(false, 8),
                pipeline(9),
                Cmd::Constants { graphics: false, param: 0, offset: 0, values: vec![1, 16, 1, 0, 0] },
                view(3, 50, solo),
            ];
            let mut list = before.clone();
            list.extend(setup.clone());
            list.push(dispatch.clone());
            list.extend(after.clone());
            setup[3] = view(3, RESULTS, result);
            let mut expected = before.clone();
            expected.extend(setup);
            expected.extend([results_transition(0, 8), dispatch.clone(), results_transition(8, 0)]);
            expected.extend(after.clone());
            assert_eq!(keep_clamped(list.clone(), &clamps, &mut kept), expected);
            before.extend(after);
            assert_eq!(skip_clamped(list, &clamps, &roots, &mut skipped), (before, 1, 0));

            let mut calls = vec![call(50, 0), call(50, 16), call(50, 32), transition(0x200, 0)];
            let saved = keep_clamped(calls.clone(), &clamps, &mut kept);
            let left = skip_clamped(calls.clone(), &clamps, &roots, &mut skipped);
            let i = (solo / 16) as usize;
            calls[i] = call(RESULTS, result);
            assert_eq!(left, (calls.clone(), 0, 0));
            calls.insert(i + 1, results_transition(0x200, 0));
            calls.insert(i, results_transition(0, 0x200));
            assert_eq!(saved, calls);
        }
    }

    #[test]
    fn skipping_a_dispatch_does_not_truncate_other_bindings_or_barriers() {
        let mut cmds = vec![
            root(false, 8),
            pipeline(9),
            Cmd::Constants { graphics: false, param: 0, offset: 0, values: vec![1, 16, 1, 0] },
            Cmd::RootView { graphics: false, kind: slot::UAV, param: 3, va: Va::At { res: 50, offset: 0 } },
            table(true, 2, 7),
            Cmd::Barriers {
                all: vec![Barrier::Uav { flags: 0, res: NONE }, Barrier::Alias { flags: 0, before: 42, after: 55 }],
            },
            Cmd::Dispatch { groups: [1, 1, 1] },
        ];
        let left = skip_clamped(cmds.clone(), &HashSet::from([9]), &HashSet::from([8]), &mut Clamped::default());
        cmds.pop();
        assert_eq!(left, (cmds, 1, 0));
    }

    #[test]
    fn draws_without_pixels_and_lists_without_work() {
        let cmds = vec![
            Cmd::Scissors {
                all: vec![[10, 20, 300, 400]],
            },
            pipeline(1),
            draw(3),
            barrier(1),
        ];
        assert_eq!(
            one_texel(cmds.clone())[0],
            Cmd::Scissors {
                all: vec![[10, 20, 11, 21]]
            }
        );
        assert_eq!(
            binds_only(cmds.clone()),
            [cmds[0].clone(), pipeline(1), barrier(1)]
        );
    }

    #[test]
    fn what_is_bound_is_bound_again_in_order() {
        let mut b = Bound::default();
        let heaps = Cmd::Heaps { heaps: vec![1, 2] };
        let constants = |offset, values: Vec<u32>| Cmd::Constants {
            graphics: true,
            param: 2,
            offset,
            values,
        };
        let view = |param, offset| Cmd::RootView {
            graphics: false,
            kind: slot::CBV,
            param,
            va: Va::At { res: 3, offset },
        };
        for c in [
            root(true, 1),
            table(true, 0, 10),
            pipeline(7),
            heaps.clone(),
            table(true, 0, 11),
            table(true, 1, 12),
            constants(0, vec![1, 2]),
            constants(2, vec![3]),
            constants(0, vec![4, 5]),
            root(false, 2),
            view(0, 64),
            view(0, 128),
            pipeline(8),
        ] {
            assert!(b.note(&c));
        }
        assert!(!b.note(&draw(3)) && !b.note(&barrier(1)));
        let again: Vec<Cmd> = b.again().cloned().collect();
        assert_eq!(
            again,
            [
                heaps,
                root(true, 1),
                table(true, 0, 11),
                table(true, 1, 12),
                constants(2, vec![3]),
                constants(0, vec![4, 5]),
                root(false, 2),
                view(0, 128),
                pipeline(8),
            ]
        );
        // A new root signature drops its side's arguments, and only those.
        b.note(&root(true, 3));
        let again: Vec<Cmd> = b.again().cloned().collect();
        assert_eq!(
            again[1..],
            [root(false, 2), view(0, 128), pipeline(8), root(true, 3)]
        );
    }

    #[test]
    fn a_list_in_pieces_does_what_the_list_does() {
        let none = HashSet::new();
        let copy = Cmd::CopyResource { dst: 1, src: 2 };
        let cmds = vec![
            root(true, 1),
            pipeline(1),
            table(true, 0, 5),
            draw(1),
            table(true, 0, 6),
            draw(2),
            barrier(9),
            pipeline(2),
            draw(3),
            copy.clone(),
            draw(4),
            barrier(8),
        ];
        let all = pieces(&cmds, &none, &none);
        let shape: Vec<(&str, u32, u32)> = all.iter().map(|p| (p.kind, p.pso, p.works)).collect();
        assert_eq!(
            shape,
            [
                ("draws", 1, 2),
                ("draws", 2, 1),
                ("copies of whole resources", NONE, 1),
                ("draws", 2, 1)
            ]
        );
        assert_eq!(all[0].cmds, cmds[..6]);
        // The second starts with what the first had bound at its end; the
        // barrier and the new pipeline stand where they stood.
        assert_eq!(
            all[1].cmds,
            [
                root(true, 1),
                pipeline(1),
                table(true, 0, 6),
                barrier(9),
                pipeline(2),
                draw(3)
            ]
        );
        assert_eq!(
            all[2].cmds,
            [root(true, 1), table(true, 0, 6), pipeline(2), copy]
        );
        // What follows the last work stays with it.
        assert_eq!(all[3].cmds.last(), Some(&barrier(8)));
        // Every command that works or changes states is there once, in order.
        let once = |all: &[Cmd]| -> Vec<Cmd> {
            all.iter()
                .filter(|c| c.works() || matches!(c, Cmd::Barriers { .. }))
                .cloned()
                .collect()
        };
        let joined: Vec<Cmd> = all.iter().flat_map(|p| p.cmds.clone()).collect();
        assert_eq!(once(&joined), once(&cmds));
        // A list of barriers alone is one piece.
        let only = pieces(&[barrier(1)], &none, &none);
        assert_eq!((only.len(), only[0].works), (1, 0));
        assert!(pieces(&[], &none, &none).is_empty());
    }
}
