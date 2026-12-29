//! Mac, tests only: what a pass of the newer switches did to a program of the
//! title, judged on whole groups of threads ([`super::group`]).
//!
//! The clean-up's own check ([`super::check`]) runs before and after the
//! clean-up; these passes come after it, each behind a switch of its own, and
//! are proven on made-up programs. Here `Shader::finish` runs the program
//! before and after each on made-up inputs when [`arm`] asked for it: every
//! thread must have the same effects, in the same order, with the same values.
//! A pixel program is run as two waves of 32 lanes whose inputs differ, by lanes
//! alone, by fours, or not at all.
//!
//! How much of a program such a run sees is asked, too: the program is changed on
//! purpose at places the pass made or changed, one at a time, and the
//! run should tell.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use super::super::{Module, Op, TypeDef};
use super::check::{SMALL, ssa};
use super::group::{Did, From, Group, KEPT, WATCHED, differs};

/// What was found of one pass over one program.
#[derive(Debug, Clone, Default)]
pub(crate) struct Judged {
    pub pass: u32,
    /// Inputs run, and those of them on which the program ran at all before
    /// the pass, and that ended by themselves.
    pub inputs: usize,
    pub ran: usize,
    pub ended: usize,
    /// And whose reads gave more than 0 ([`Did::saw`]): with none of these the
    /// pass is not checked, whatever [`Judged::differs`] says.
    pub saw: usize,
    /// Of each run that came to a lamp: how many its lanes did, together.
    pub bodies: Vec<u32>,
    /// Why it did not run, the first time.
    pub fault: Option<String>,
    /// How it did something else after the pass.
    pub differs: Option<String>,
    /// Changes made on purpose, and those a run told.
    pub spoiled: usize,
    pub told: usize,
    /// Those of them nothing told, and how many zeros that stand for what was
    /// not worked out were changed ([`idle`]) and told.
    pub missed: Vec<String>,
    pub idle: usize,
    pub idle_told: usize,
    /// The choices compared one by one ([`choices`]), and those of them some
    /// thread came to: of the others nothing is said.
    pub choices: usize,
    pub come_to: usize,
    /// Those a run from the program's beginning came to.
    pub far: usize,
    /// How many places runs began at just before a choice.
    pub near: usize,
    /// All the places there were to change, of which [`Judged::spoiled`] were.
    pub places: usize,
}

/// Whether `side` of `i` is a 0 joined with numbers (a pass puts one of either
/// kind): it stands for what was not worked out, which nothing is to read, so
/// changed it must not be told. (One the program had itself is among them too,
/// so that an idle place told is not yet a fault of the pass.)
fn idle(m: &Module, zeros: [super::super::V; 2], (i, side): (u32, usize)) -> bool {
    matches!(&m.insts[i as usize].op, Op::Phi(ways) if zeros.contains(&ways[side].0))
}

/// `VICTORY_JUDGE_SEEDS=30`: so many more inputs for every pass.
fn more_seeds() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_JUDGE_SEEDS").map_or(0, |v| v.parse().expect("a number")))
}

thread_local! {
    /// The changes on purpose to try for each pass; nothing is judged without.
    static ARMED: Cell<Option<usize>> = const { Cell::new(None) };
    static FOUND: RefCell<Vec<Judged>> = const { RefCell::new(Vec::new()) };
    static SPOILED: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    static IDLE: Cell<bool> = const { Cell::new(false) };
    static WHAT: Cell<String> = const { Cell::new(String::new()) };
    static KEEP: Cell<bool> = const { Cell::new(false) };
    static DROP: Cell<Option<usize>> = const { Cell::new(None) };
    static LOWERED: Cell<Option<(Module, [u32; 3])>> = const { Cell::new(None) };
}

/// Translate with one of the pass's places changed on purpose, the `n`th of
/// `of` spread over them, for another judge (the GPU's); `None`: as ever.
/// With `idle`, of the places nothing should read, and else of the others.
pub(crate) fn spoil_one(which: Option<(usize, usize)>, idle: bool) {
    SPOILED.set(which);
    IDLE.set(idle);
}

/// What the last change on purpose was.
pub(crate) fn what() -> String {
    WHAT.take()
}

/// Judge what this thread translates from now on.
pub(crate) fn arm(spoils: Option<usize>) {
    ARMED.set(spoils);
    FOUND.take();
}

/// What was found since [`arm`] or the last call.
pub(crate) fn take() -> Vec<Judged> {
    FOUND.take()
}

/// Blocks a wave runs at most.
const MOST: u32 = 12_000;

/// Inputs: the seed (mostly small numbers, or any), and whether the waves run
/// last to first.
const INPUTS: [(u64, bool); 6] = [(3 | SMALL, false), (5 | SMALL, true), (7, false), (9 | SMALL, true), (10 | SMALL, false), (11, true)];

/// One run: where it begins (of the list of [`From`]; `None`: the program's
/// beginning), its input, and for how many blocks of a wave.
#[derive(Clone, Copy)]
struct Start {
    from: Option<usize>,
    seed: u64,
    back: bool,
    most: u32,
}

/// Blocks a wave runs at most from the midst of a program: what is asked is near.
const NEAR: u32 = 400;

impl Start {
    /// The runs from the program's beginning, or from before a loop over lamps.
    fn all(from: Option<usize>) -> impl Iterator<Item = Start> {
        // (Two of three with small numbers, as those above.)
        let more = (0..more_seeds()).map(|n| (100 + n | if n % 3 == 2 { 0 } else { SMALL }, n % 2 == 1));
        INPUTS.iter().copied().chain(more).map(move |(seed, back)| Start { from, seed, back, most: MOST })
    }

    /// Those from just before a choice, and more where these do not tell.
    fn near(from: usize) -> impl Iterator<Item = Start> {
        INPUTS.iter().map(move |&(seed, back)| Start { from: Some(from), seed, back, most: NEAR })
    }
    fn nearer(from: usize) -> impl Iterator<Item = Start> {
        (0..30).map(move |n| Start { from: Some(from), seed: 200 + n | if n % 3 == 2 { 0 } else { SMALL }, back: n % 2 == 1, most: NEAR })
    }

    fn run(self, m: &Module, size: Option<[u32; 3]>, from: &[From]) -> Did {
        Group::judged(m, self.seed, size.unwrap_or([32, 2, 1]), self.back, size.is_none(), self.most, self.from.map(|f| &from[f]))
    }
}

/// `run` over `m`, a compute program of groups of `size` or a pixel program,
/// judged if this thread is armed and it did something.
pub(crate) fn judged(m: &mut Module, size: Option<[u32; 3]>, pass: u32, run: impl FnOnce(&mut Module) -> usize) -> usize {
    if let Some((n, of)) = SPOILED.get() {
        let before = m.clone();
        let found = run(m);
        let mut places = if found == 0 { Vec::new() } else { places_of(pass, &before, m) };
        let zeros = [m.i32(0), m.f32(0)];
        places.retain(|&p| idle(m, zeros, p) == IDLE.get());
        // (Each place once where there are fewer.)
        let at = if places.len() <= of { n } else { n * places.len() / of };
        if let Some(&(i, side)) = places.get(at) {
            let block = m.blocks.iter().position(|b| b.body.contains(&i) || b.phis.contains(&i));
            let was = format!("%{i} of block {block:?}, place {at}.{side} of {}: {:?}", places.len(), m.insts[i as usize].op);
            spoil_of(pass, m, (i, side));
            WHAT.set(format!("{was} became {:?}", m.insts[i as usize].op));
        }
        return found;
    }
    let Some(spoils) = ARMED.get() else {
        return run(m);
    };
    let before = m.clone();
    let found = run(m);
    if found == 0 {
        return 0;
    }
    // (Only for the pass they are of; four loops at most.)
    let loops = if pass == crate::emit::switched::OWN_LAMPS { before.lamp_loops() } else { Vec::new() };
    let mut from: Vec<From> = loops.into_iter().take(4).collect();
    WATCHED.set(pass & (crate::emit::switched::FIRST_CASCADE | crate::emit::switched::LAST_STEP) != 0);
    use crate::emit::switched::{DECIDED_SELECTS, GUARDED_WORK, JOINT_GUARDS};
    let kept = if pass & (DECIDED_SELECTS | GUARDED_WORK | JOINT_GUARDS) != 0 { choices(&before, m) } else { Default::default() };
    KEPT.set(kept.clone());
    let mut starts: Vec<Start> = [None].into_iter().chain((0..from.len()).map(Some)).flat_map(Start::all).collect();
    // (And from just before each choice: few inputs lead to all of them, and
    // both ways.)
    let whole = starts.len();
    let blocks = before.before_choices(&kept, pass == DECIDED_SELECTS);
    let mut near: std::collections::BTreeMap<usize, usize> = blocks.values().map(|&b| (b, 0)).collect();
    for (&b, n) in &mut near {
        *n = from.len();
        from.push(From::at(b));
        starts.extend(Start::near(*n));
    }
    let was: Vec<Did> = starts.iter().map(|s| s.run(&before, size, &from)).collect();
    let mut said = Judged {
        pass,
        inputs: was.len(),
        ran: was.iter().filter(|d| d.fault.is_none()).count(),
        saw: was.iter().filter(|d| d.fault.is_none() && d.saw()).count(),
        ended: was.iter().filter(|d| d.fault.is_none() && !d.cut).count(),
        bodies: was.iter().map(|d| d.bodies).filter(|&n| n != 0).collect(),
        fault: was.iter().find_map(|d| d.fault.clone()),
        near: near.len(),
        choices: kept.len(),
        come_to: was.iter().filter(|d| d.fault.is_none()).flat_map(|d| d.values.keys().map(|k| k.0)).collect::<std::collections::HashSet<_>>().len(),
        far: was[..whole].iter().filter(|d| d.fault.is_none()).flat_map(|d| d.values.keys().map(|k| k.0)).collect::<std::collections::HashSet<_>>().len(),
        ..Judged::default()
    };
    // One run after the other, until one tells: of the start `first` before the rest.
    let other = |m: &Module, first: Option<usize>| {
        let near = |k: &usize| starts[*k].from.is_some() && starts[*k].from == first;
        let order = (0..starts.len()).filter(near).chain((0..starts.len()).filter(|k| !near(k)));
        order.map(|k| (k, differs(&was[k], &starts[k].run(m, size, &from)))).find_map(|(k, d)| Some(format!("input {k}{}: {}", if k < whole { "" } else { " near by" }, d?)))
    };
    said.differs = ssa(m).err().or_else(|| other(m, None));
    let zeros = [m.i32(0), m.f32(0)];
    let (rest, live): (Vec<_>, Vec<_>) = places_of(pass, &before, m).into_iter().partition(|&p| idle(m, zeros, p));
    said.places = live.len();
    let mut more: HashMap<usize, Vec<(Start, Did)>> = HashMap::new();
    for (places, live, most) in [(live, true, spoils), (rest, false, spoils.min(16))] {
        let step = places.len().div_ceil(most.max(1)).max(1);
        for &i in places.iter().step_by(step).take(most) {
            let mut bad = m.clone();
            spoil_of(pass, &mut bad, i);
            let first = blocks.get(&i.0).map(|b| near[b]);
            let mut told = other(&bad, first).is_some();
            if !live {
                said.idle += 1;
                said.idle_told += usize::from(told);
                continue;
            }
            if !told && let Some(first) = first {
                let runs = more.entry(first).or_insert_with(|| {
                    let runs: Vec<(Start, Did)> = Start::nearer(first).map(|s| (s, s.run(&before, size, &from))).collect();
                    let other = runs.iter().find_map(|(s, was)| differs(was, &s.run(m, size, &from)));
                    said.differs = said.differs.take().or(other.map(|d| format!("nearer by: {d}")));
                    runs
                });
                told = runs.iter().any(|(s, was)| differs(was, &s.run(&bad, size, &from)).is_some());
            }
            said.spoiled += 1;
            said.told += usize::from(told);
            if !told {
                said.missed.push(format!("%{}.{} {:?}", i.0, i.1, m.insts[i.0 as usize].op));
            }
        }
    }
    WATCHED.set(false);
    KEPT.take();
    FOUND.with_borrow_mut(|f| f.push(said));
    found
}

/// Keep the next modules this thread lowers, one after the other ([`lowered`]);
/// with `drop`, leave out so manyth mark of each block's.
pub(crate) fn keep_lowered(on: bool, drop: Option<usize>) {
    KEEP.set(on);
    DROP.set(drop);
    LOWERED.take();
}

/// The mark a block's end leaves out on purpose.
pub(crate) fn dropped() -> Option<usize> {
    DROP.get()
}

/// `m`, just lowered, a compute program of groups of `size`.
pub(crate) fn lowered(m: &Module, size: Option<[u32; 3]>) {
    if KEEP.get()
        && let Some(size) = size
    {
        LOWERED.set(Some((m.clone(), size)));
    }
}

/// The last of them.
pub(crate) fn take_lowered() -> Option<(Module, [u32; 3])> {
    LOWERED.take()
}

/// What two forms of a program that place its reads' marks otherwise did.
#[derive(Debug, Default)]
pub(crate) struct Marked {
    pub inputs: usize,
    /// Those whose reads gave more than 0 ([`Did::saw`]).
    pub saw: usize,
    /// Of the first form: those that came to an end, the marks its threads
    /// made in all of them, and the threads that made some.
    pub ended: usize,
    pub marks: usize,
    pub threads: usize,
    pub fault: Option<String>,
    /// Inputs on which the first form by itself does otherwise where its waves,
    /// or a wave's lanes that part, run in the other order: nothing is said of the second there.
    pub races: usize,
    pub differs: Option<String>,
}

/// Of each made-up input the judges use, whether the reads of a program just
/// lowered give more than 0 ([`Did::saw`]).
pub(crate) fn inputs_seen((m, size): &(Module, [u32; 3])) -> Vec<bool> {
    let seeds = INPUTS.iter().map(|i| i.0).chain(super::check::group_seeds());
    seeds.map(|seed| Group::run(m, seed, *size, false)).map(|d| d.read.0 != 0 && d.saw()).collect()
}

/// Runs both on `seeds` inputs, and on up to `most` until `seeds` marks were
/// made: the same effects in the same order, and in each thread the same bits
/// set.
pub(crate) fn same_marks((old, size): &(Module, [u32; 3]), (new, _): &(Module, [u32; 3]), seeds: u64, most: u64) -> Marked {
    let mut said = Marked { differs: ssa(new).err(), ..Marked::default() };
    for n in 1..=most {
        if n > seeds && said.marks as u64 >= seeds {
            break;
        }
        // (What is read is mostly small: else no page is ever missing.)
        let seed = super::check::hash(n, &[21]) | super::check::SMALL;
        let [a, b] = [old, new].map(|m| Group::marking(m, seed, *size, n % 2 == 0, false, MOST));
        said.inputs += 1;
        said.saw += usize::from(a.fault.is_none() && a.saw());
        if a.fault.is_some() {
            said.fault = a.fault;
            continue;
        }
        said.ended += usize::from(!a.cut);
        said.marks += a.marks.iter().map(std::collections::BTreeSet::len).sum::<usize>();
        said.threads += a.marks.iter().filter(|m| !m.is_empty()).count();
        let marks = || a.marks.iter().zip(&b.marks).position(|(a, b)| a != b).map(|t| format!("thread {t} marked {:?}, then {:?}", a.marks[t], b.marks[t]));
        // (A run cut short stops the two at other blocks.)
        let other = differs(&a, &b).or_else(|| if a.cut || b.cut { None } else { marks() });
        if other.is_some() {
            let other_way = |back, turned| {
                let c = Group::marking(old, seed, *size, back, turned, MOST);
                c.fault.is_some() || differs(&a, &c).is_some() || a.marks != c.marks
            };
            if other_way(n % 2 != 0, false) || other_way(n % 2 == 0, true) {
                said.races += 1;
                continue;
            }
        }
        said.differs = said.differs.or_else(|| Some(format!("input {n}: {}", other?)));
    }
    said
}

/// The choices of `before` that `after` has otherwise, or as joins: each still
/// gives what it gave.
fn choices(before: &Module, after: &Module) -> std::collections::HashSet<u32> {
    let live = after.live();
    let of = after.blocks.iter().flat_map(|b| b.phis.iter().chain(&b.body)).copied().filter(|&i| live[i as usize]);
    of.filter(|&i| {
        before.insts.get(i as usize).is_some_and(|old| matches!(old.op, Op::Select(..)) && format!("{:?}", old.op) != format!("{:?}", after.insts[i as usize].op))
    })
    .collect()
}

/// The live sums of whole numbers in `after` that `before` has not, or has
/// otherwise, and the joins of numbers it has not: each with a side of the
/// sum, or a way of the join, to change. And the conditions put together
/// otherwise: one of them left out.
fn places(before: &Module, after: &Module) -> Vec<(u32, usize)> {
    let live = after.live();
    let body = after.blocks.iter().flat_map(|b| b.phis.iter().chain(&b.body)).copied().filter(|&i| live[i as usize]);
    body.flat_map(|i| {
        let inst = &after.insts[i as usize];
        let whole = after.int_bits(inst.ty) == Some(32);
        let sides = match &inst.op {
            Op::Bin(..) if (whole || after.int_bits(inst.ty) == Some(1)) && before.insts.get(i as usize).is_none_or(|old| format!("{:?}", old.op) != format!("{:?}", inst.op)) => 1,
            Op::Phi(ways) if before.insts.get(i as usize).is_none_or(|old| matches!(old.op, Op::Select(..))) && (whole || after.types[inst.ty.0 as usize] == TypeDef::Float) => ways.len(),
            _ => 0,
        };
        (0..sides).map(move |n| (i, n))
    })
    .collect()
}

/// Two of the clean-up's passes, judged as the switches' are ([`clean`]): bits no switch has.
pub(crate) const CLEAN_FIRST: u32 = 1 << 30;
pub(crate) const CLEAN_TABLES: u32 = 1 << 31;

/// The name of a pass: its switch's, or the clean-up's bit.
pub(crate) fn name(pass: u32) -> &'static str {
    match pass {
        CLEAN_FIRST => "CLEAN_FIRST",
        CLEAN_TABLES => "CLEAN_TABLES",
        _ => crate::emit::switched::NAMES[pass.trailing_zeros() as usize],
    }
}

/// `Module::optimise(passes)` of a program, with [`FIRST`](super::FIRST) and [`TABLES`](super::TABLES) each judged
/// by itself, if this thread judges at all or changes a place on purpose. In the order `optimise` has them.
pub(crate) fn clean(m: &mut Module, size: Option<[u32; 3]>, passes: u32) {
    use super::{FIRST, MEET, SKIPS, TABLES};
    let asked = ARMED.get().is_some() || SPOILED.get().is_some();
    if !asked || passes & (FIRST | TABLES) == 0 {
        return m.optimise(passes);
    }
    if passes & MEET != 0 {
        m.meet(passes & SKIPS != 0);
    }
    if passes & FIRST != 0 {
        judged(m, size, CLEAN_FIRST, Module::own_first_lanes);
    }
    if passes & TABLES != 0 {
        judged(m, size, CLEAN_TABLES, Module::share_host_tables);
    }
    m.optimise(passes & !(MEET | SKIPS | FIRST | TABLES));
}

/// [`places`] of the switches' passes. Those of the clean-up only have an instruction read another value: each
/// operand they changed.
fn places_of(pass: u32, before: &Module, after: &Module) -> Vec<(u32, usize)> {
    if pass & (CLEAN_FIRST | CLEAN_TABLES) == 0 {
        return places(before, after);
    }
    let live = after.live();
    let read = |m: &Module, i: u32| {
        let (mut op, mut of) = (m.insts[i as usize].op.clone(), Vec::new());
        super::map_operands(&mut op, |v| {
            of.push(v);
            v
        });
        of
    };
    let body = after.blocks.iter().flat_map(|b| b.phis.iter().chain(&b.body)).copied().filter(|&i| live[i as usize]);
    let mut out = Vec::new();
    for i in body {
        let (was, is) = (read(before, i), read(after, i));
        out.extend((0..is.len()).filter(|&k| was.get(k) != Some(&is[k]) && spoilt(after, i, is[k])).map(|k| (i, k)));
    }
    out
}

/// Whether [`spoil_of`] can give instruction `i` something else than `v`: a number, or a number of its own where
/// `v` is what a read of several gave.
fn spoilt(m: &Module, i: u32, v: super::super::V) -> bool {
    let number = |ty: super::super::Ty| matches!(m.int_bits(ty), Some(1 | 32)) || m.types[ty.0 as usize] == TypeDef::Float;
    number(m.type_of(v)) || matches!(m.insts[i as usize].op, Op::Extract(..)) && m.int_bits(m.insts[i as usize].ty) == Some(32)
}

/// [`spoil`] of a place [`places_of`] gave for `pass`.
fn spoil_of(pass: u32, m: &mut Module, (i, side): (u32, usize)) {
    if pass & (CLEAN_FIRST | CLEAN_TABLES) == 0 {
        return spoil(m, (i, side));
    }
    let (five, nine) = (m.i32(5), m.i32(9));
    if matches!(m.insts[i as usize].op, Op::Extract(..)) {
        m.insts[i as usize].op = Op::Bin(super::super::Bin::Add, five, nine);
        return;
    }
    let mut op = m.insts[i as usize].op.clone();
    let mut k = 0;
    super::map_operands(&mut op, |v| {
        k += 1;
        if k != side + 1 {
            return v;
        }
        match m.int_bits(m.type_of(v)) {
            Some(1) => m.bool(false),
            Some(_) if v == five => nine,
            Some(_) => five,
            None => m.f32(5.0f32.to_bits()),
        }
    });
    m.insts[i as usize].op = op;
}

/// Another number on one side of the sum at `i`, or from a way of the join.
fn spoil(m: &mut Module, (i, side): (u32, usize)) {
    let other = match m.int_bits(m.insts[i as usize].ty) {
        Some(1) => m.bool(false),
        Some(_) => m.i32(5),
        None => m.f32(5.0f32.to_bits()),
    };
    let nine = m.i32(9);
    match &mut m.insts[i as usize].op {
        Op::Bin(_, _, b) => *b = if *b == other { nine } else { other },
        Op::Phi(ways) => ways[side].0 = other,
        _ => {}
    }
}
