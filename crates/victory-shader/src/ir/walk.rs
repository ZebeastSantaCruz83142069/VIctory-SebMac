//! A program with some of its skips left out, so that every lane walks the
//! code they skipped (`emit::walk`, `emit::Options::halves_walk`;
//! `notes/ray-tracing-plan.md`, "Tiled sun-shadow programs").
//!
//! The console's compiler puts `s_cbranch_execz` around code no lane of the
//! wave is left for: an `if` body, or the rest of the program (the
//! early-out `if (!inside) return;`). The per-lane form (`structure`) turns
//! it into a branch on the lane's own bit, so the lanes outside EXEC go
//! round the code and the blocks in it are run by some lanes only. A console
//! wave64 that runs as two host waves can hand a value across its halves
//! only in a block every lane runs (`emit::lower::exchange`: the hand-over
//! needs a group barrier), so a lane mask counted inside such code got each
//! half's own answer.
//!
//! Here the branch is left out and the code goes on into the skipped
//! region: a lane outside EXEC walks it with its EXEC bit clear, as it does
//! on the console whenever some other lane of its wave is inside. Vector
//! instructions are masked by EXEC there as everywhere (the per-lane form
//! gives each a guard where reaching it no longer proves the bit), so the
//! lane changes no register and no memory; what it gains is that it arrives
//! at the region's barriers.
//!
//! Which branches ([`skip`]):
//!
//! * `s_cbranch_execz` to a block that only ends the program, and its long
//!   form for a program whose end the 16-bit branch offset does not reach,
//!   `s_cbranch_execnz` over a far jump to such a block: the early-out;
//! * `s_cbranch_execz` over a region with one way in (the branch) and one
//!   way out (the branch's target), no end of the program inside and no way
//!   back to the branch, where the target merges no scalar register or SCC
//!   that the region changed with the value from before. A lane that went
//!   round arrived there with the old scalars; now it arrives with the
//!   region's, and nothing after can tell. With
//!   `emit::Options::halves_walk_copies` a scalar moved away and put back is
//!   no change ([`Roots`]).
//!
//! Only the skips around the blocks asked for are left out
//! ([`walked`]): every other region is still gone round, so a lane walks no
//! more than the way to the hand-overs.
//!
//! What the caller still has to check, with the lane masks of the new
//! program ([`Skip`]): that no vector instruction of a region runs in a lane
//! outside the EXEC the branch tested, and that such a lane leaves the
//! region outside EXEC. Then each lane does in the new program what it did
//! in the old one.
//!
//! The idea is hyphennn's (fxceless/victory-fork 578d459, `without_early_outs`
//! and `without_skips`) with avatarmanz 4fd34fdd's far early-out; the code
//! here is new: chosen skips only, the stricter rule for a region (no
//! scalar followed through copies, no join left unread), and the EXEC
//! values a caller needs for the check.


use super::*;
use crate::structure::Map;

/// A branch [`walked`] left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skip {
    /// The block that ended in it.
    pub at: usize,
    /// The blocks it went round, which every lane arriving at `at` now
    /// walks: for an early-out, all the code after it.
    pub inside: Vec<bool>,
    /// EXEC (its low dword's value in the new program) as the branch
    /// tested it.
    pub exec: Value,
    /// For a region with a join where EXEC is still read: each block of the
    /// region that leaves for the join, with EXEC at its end.
    pub leaves: Vec<(usize, Value)>,
    /// The block where the region's way out joins the code that went round
    /// it; none for an early-out (mac: `emit::walk`, whole-wave code).
    pub join: Option<usize>,
    /// Whether it can be left out only because copies of scalars were
    /// followed ([`Roots`]).
    pub copies: bool,
}

/// The VGPRs `inst` reads as operands: its reads without the old values of
/// the VGPRs it writes, which [`Inst::reads`] holds as well (lanes outside
/// EXEC keep them). `None` where the instruction is not one the IR keeps.
/// Mac: `emit::walk` follows what whole-wave code leaves in a register.
pub(crate) fn operand_vgprs(inst: &Inst, wave64: bool) -> Option<Vec<u8>> {
    let lanes = if wave64 { 2 } else { 1 };
    let (reads, _) = super::effects_with(
        &inst.machine,
        &inst.fields,
        inst.name(),
        lanes,
        256,
        None,
        false,
    )
    .ok()??;
    Some(
        reads
            .into_iter()
            .filter_map(|(reg, _)| match reg {
                Reg::V(v) => Some(v),
                _ => None,
            })
            .collect(),
    )
}

/// Whether block `b` only ends the program.
fn ends_program(p: &Program, b: usize) -> bool {
    p.blocks[b].exit == Exit::End
        && p.blocks[b]
            .insts
            .iter()
            .all(|i| matches!(i.fields, Fields::Sopp { .. }))
}

/// Whether block `b` is the far jump of a branch whose target the branch's
/// 16-bit offset does not reach (`s_getpc_b64`, an offset added to it,
/// `s_setpc_b64`), to a block that only ends the program.
fn far_jump_to_end(p: &Program, b: usize) -> bool {
    let block = &p.blocks[b];
    matches!(block.exit, Exit::Jump(t) if ends_program(p, t))
        && block.insts.iter().all(|i| {
            matches!(
                i.name(),
                "s_getpc_b64" | "s_add_u32" | "s_addc_u32" | "s_setpc_b64"
            )
        })
}

/// A tiled shadow program can move a scalar out of the way and put it
/// back inside a skip. Its new SSA name still denotes the same dword.
/// Build this table once per program, only on the first name mismatch.
/// Only ordinary SGPRs take part. EXEC, VCC and SCC keep their own rules.
#[derive(Default)]
struct Copies(Map<Value, Value>);

fn sgpr(reg: Reg) -> bool {
    matches!(reg, Reg::S(c) if c < VCC)
}

impl Copies {
    fn new(p: &Program, restored: &Map<Value, Value>) -> Self {
        let mut copies = Self::default();
        let mut joins = Vec::new();
        let mut spilled = std::collections::HashSet::new();
        if !restored.is_empty() {
            for inst in p.blocks.iter().flat_map(|b| &b.insts) {
                if inst.name() == "v_writelane_b32" {
                    for &(r, v) in &inst.reads {
                        if sgpr(r) {
                            spilled.insert(v);
                        }
                    }
                }
            }
        }
        for block in &p.blocks {
            joins.extend(block.phis.iter().filter(|f| sgpr(f.reg)));
            for i in &block.insts {
                let width = match i.name() {
                    "s_mov_b32" => 1,
                    "s_mov_b64" => 2,
                    // The structure pass proved the same SGPR was parked
                    // in this fixed VGPR lane on every incoming path.
                    "v_readlane_b32" => {
                        if let &[(r, v)] = i.writes.as_slice()
                            && sgpr(r)
                            && let Some(&source) = restored.get(&v)
                            && spilled.contains(&source)
                        {
                            copies.0.insert(v, source);
                        }
                        continue;
                    }
                    _ => continue,
                };
                if i.reads.len() == width
                    && i.writes.len() == width
                    && i.reads.iter().chain(&i.writes).all(|&(r, _)| sgpr(r))
                {
                    for (&(_, dst), &(_, src)) in i.writes.iter().zip(&i.reads) {
                        copies.0.insert(dst, src);
                    }
                }
            }
        }
        // A loop may carry the incoming value around unchanged. A join
        // still needs an actual input, and every other path must agree.
        // Bound both searches. A missed proof leaves the branch in place.
        for _ in 0..8 {
            let mut changed = false;
            for &f in &joins {
                if !copies.0.contains_key(&f.value)
                    && let Some(v) = copies.join(f)
                {
                    copies.0.insert(f.value, v);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        copies
    }

    fn root(&self, mut v: Value) -> Option<Value> {
        for _ in 0..64 {
            let Some(&next) = self.0.get(&v) else {
                return Some(v);
            };
            v = next;
        }
        None
    }

    fn join(&self, f: &Phi) -> Option<Value> {
        let mut input = None;
        for &arg in &f.args {
            let v = self.root(arg)?;
            if v != f.value {
                if input.is_some_and(|old| old != v) {
                    return None;
                }
                input = Some(v);
            }
        }
        input
    }
}

/// The skip block `b` ends in, if it is one that can be left out (the
/// module notes): where the code goes on, the region, and the region's join
/// (none for an early-out), and whether a scalar copy proof was needed.
fn skip(
    p: &Program,
    b: usize,
    restored: Option<&Map<Value, Value>>,
    copies: &mut Option<Copies>,
) -> Option<(usize, Vec<bool>, Option<usize>, bool)> {
    let Exit::Branch { taken, not_taken } = p.blocks[b].exit else {
        return None;
    };
    let (next, join) = match p.blocks[b].insts.last()?.name() {
        "s_cbranch_execz" if ends_program(p, taken) => (not_taken, None),
        "s_cbranch_execnz" if far_jump_to_end(p, not_taken) => (taken, None),
        "s_cbranch_execz" => (not_taken, Some(taken)),
        _ => return None,
    };
    let mut inside = vec![false; p.blocks.len()];
    let mut stack = vec![next];
    while let Some(x) = stack.pop() {
        if Some(x) == join || inside[x] {
            continue;
        }
        if ends_program(p, x) {
            if join.is_some() {
                return None; // the region ends the program
            }
            continue;
        }
        if x == b {
            return None; // a way back to the branch
        }
        inside[x] = true;
        match p.blocks[x].exit {
            Exit::Indirect => return None,
            Exit::End if join.is_some() => return None,
            exit => stack.extend(exit.successors()),
        }
    }
    let Some(j) = join else {
        return Some((next, inside, None, false));
    };
    // One way in.
    let side = |x: usize| p.blocks[x].preds.iter().any(|&q| q != b && !inside[q]);
    if (0..inside.len()).any(|x| inside[x] && side(x)) {
        return None;
    }
    // The join merges no scalar the region changed.
    let join = &p.blocks[j];
    let mut through = false;
    for phi in &join.phis {
        let scalar = match phi.reg {
            Reg::S(c) => c != EXEC && c != EXEC + 1,
            Reg::Scc => true,
            Reg::V(_) => false,
        };
        if !scalar {
            continue;
        }
        let args = || join.preds.iter().zip(&phi.args);
        let before: Vec<Value> = args().filter(|a| *a.0 == b).map(|a| *a.1).collect();
        for (q, a) in args() {
            if inside[*q] && !before.contains(a) {
                if !sgpr(phi.reg) {
                    return None;
                }
                let restored = restored?;
                through = true;
                let proof = copies.get_or_insert_with(|| Copies::new(p, restored));
                let root = proof.root(*a)?;
                if !before.iter().any(|&v| proof.root(v) == Some(root)) {
                    return None;
                }
            }
        }
    }
    Some((next, inside, Some(j), through))
}

/// `p` without the skips ([`skip`]) that go round a block of `wanted`, and
/// those skips; `None` if there is none, or the control flow that is left
/// would need blocks copied.
#[cfg(test)]
pub(crate) fn walked(p: &Program, wanted: &[bool]) -> Option<(Program, Vec<Skip>)> {
    walked_with(p, wanted, None, false)
}

/// [`walked`]; with `restored` (`emit::Options::halves_walk_copies`: the
/// SGPRs the structure pass found parked in VGPR lanes and read back) copies
/// of a scalar are followed; or with `keep` (mac, `emit::Options::halves_group_skip`):
/// the same skips found and checked, but each branch kept where it is, so
/// that the caller can lower it as one the whole thread group takes
/// together (`emit::walk`, "Group skips"): the program is then `p` with
/// its values named anew, and each [`Skip`]'s `exec` is the EXEC its kept
/// branch tests.
pub(crate) fn walked_with(
    p: &Program,
    wanted: &[bool],
    restored: Option<&Map<Value, Value>>,
    keep: bool,
) -> Option<(Program, Vec<Skip>)> {
    let n = p.blocks.len();
    let mut blocks = p.blocks.clone();
    let mut left = Vec::new();
    let mut copies = None;
    for b in 0..n {
        if let Some((next, inside, join, copies)) = skip(p, b, restored, &mut copies)
            && inside.iter().zip(wanted).any(|(i, w)| *i && *w)
        {
            // (the branch instruction stays until its EXEC has its new name)
            if !keep {
                blocks[b].exit = Exit::Jump(next);
            }
            left.push((b, inside, join, copies));
        }
    }
    if left.is_empty() {
        return None;
    }
    // What nothing reaches any more (the far jump of an early-out) is empty.
    let mut reached = vec![false; n];
    let mut stack = vec![0];
    while let Some(b) = stack.pop() {
        if !std::mem::replace(&mut reached[b], true) {
            stack.extend(blocks[b].exit.successors());
        }
    }
    for (block, _) in blocks.iter_mut().zip(&reached).filter(|(_, r)| !**r) {
        block.insts.clear();
        block.exit = Exit::End;
    }
    for block in &mut blocks {
        block.phis.clear();
    }
    link(&mut blocks);
    split_irreducible(&mut blocks).ok()?;
    if blocks.len() != n {
        return None;
    }
    let mut q = rename(blocks, p.wave64);
    // The lanes a dispatch counted in threads launches stay what they were.
    q.thread_counts = p.thread_counts;
    let mut tested = Vec::new();
    for &(b, ..) in &left {
        let branch = if keep {
            q.blocks[b].insts.last()?.clone()
        } else {
            q.blocks[b].insts.pop()?
        };
        tested.push(branch.read(Reg::S(EXEC))?);
    }
    let order = reverse_postorder(&q.blocks);
    let (live_in, _) = liveness(&q.blocks, &order);
    let mut skips = Vec::new();
    for ((at, inside, join, copies), exec) in left.into_iter().zip(tested) {
        let mut leaves = Vec::new();
        if let Some(j) = join
            && contains(&live_in[j], Reg::S(EXEC))
        {
            for &x in q.blocks[j].preds.iter().filter(|x| inside[**x]) {
                leaves.push((x, exec_at_end(&q, x)?));
            }
        }
        skips.push(Skip {
            at,
            inside,
            exec,
            leaves,
            join,
            copies,
        });
    }
    Some((q, skips))
}

/// The [`Skip`] the branch at the end of block `at` is, still in its place
/// in `p` (`emit::lockstep`; from WinMac, its `ir/walk.rs`); `restored` as
/// [`walked_with`] takes it.
pub(crate) fn kept_skip(p: &Program, at: usize, restored: Option<&Map<Value, Value>>) -> Option<Skip> {
    let (_, inside, join, copies) = skip(p, at, restored, &mut None)?;
    let exec = p.blocks[at].insts.last()?.read(Reg::S(EXEC))?;
    let order = reverse_postorder(&p.blocks);
    let (live_in, _) = liveness(&p.blocks, &order);
    let mut leaves = Vec::new();
    if let Some(j) = join
        && contains(&live_in[j], Reg::S(EXEC))
    {
        for &x in p.blocks[j].preds.iter().filter(|x| inside[**x]) {
            leaves.push((x, exec_at_end(p, x)?));
        }
    }
    Some(Skip {
        at,
        inside,
        exec,
        leaves,
        join,
        copies,
    })
}

/// EXEC's low dword at the end of block `b`, where it is live: the block's
/// last write of it, else its join there, else what the block before it
/// left (without a join every way in brings the same value).
pub(crate) fn exec_at_end(p: &Program, mut b: usize) -> Option<Value> {
    for _ in 0..p.blocks.len() {
        let block = &p.blocks[b];
        if let Some(v) = block
            .insts
            .iter()
            .rev()
            .find_map(|i| i.write(Reg::S(EXEC)))
        {
            return Some(v);
        }
        if let Some(phi) = block.phis.iter().find(|f| f.reg == Reg::S(EXEC)) {
            return Some(phi.value);
        }
        match block.preds.first() {
            Some(&q) => b = q,
            None => return p.inputs.iter().find(|i| i.0 == Reg::S(EXEC)).map(|i| i.1),
        }
    }
    None
}

/// Names the values of `blocks` (linked, without phis) anew: the second
/// half of [`build_bounded`], which this copies so that the build itself
/// stays as it is (the test below holds the two together).
fn rename(mut blocks: Vec<Block>, wave64: bool) -> Program {
    let order = reverse_postorder(&blocks);
    let (live_in, live_out) = liveness(&blocks, &order);
    let mut values = 0u32;
    let mut new_value = || {
        values += 1;
        Value(values - 1)
    };
    let mut inputs = Vec::new();
    let mut outs: Vec<Vec<(Reg, Value)>> = vec![Vec::new(); blocks.len()];
    let mut current = [NONE; REGS];
    for &b in &order {
        current.fill(NONE);
        let block = &mut blocks[b];
        for reg in members(&live_in[b]) {
            current[index(reg)] = match block.preds[..] {
                [] => {
                    let v = new_value();
                    inputs.push((reg, v));
                    v
                }
                [p] => lookup(&outs[p], reg),
                _ => {
                    let value = new_value();
                    block.phis.push(Phi {
                        reg,
                        value,
                        args: Vec::new(),
                    });
                    value
                }
            };
        }
        for inst in &mut block.insts {
            for (reg, v) in &mut inst.reads {
                *v = current[index(*reg)];
            }
            for (reg, v) in &mut inst.writes {
                *v = new_value();
                current[index(*reg)] = *v;
            }
        }
        outs[b] = members(&live_out[b])
            .map(|reg| (reg, current[index(reg)]))
            .collect();
    }
    for block in &mut blocks {
        for phi in &mut block.phis {
            phi.args = block
                .preds
                .iter()
                .map(|&p| lookup(&outs[p], phi.reg))
                .collect();
        }
    }
    remove_trivial_phis_steps(&mut blocks, values);
    Program {
        wave64,
        blocks,
        inputs,
        thread_counts: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S_ENDPGM: u32 = 0xBF81_0000;
    /// `s_mov_b64 s[2:3], exec`, `s_mov_b64 exec, s[2:3]`.
    const SAVE: u32 = 0xBE82_047E;
    const RESTORE: u32 = 0xBEFE_0402;
    /// `v_cmpx_ne_u32 exec, 5, v0`.
    const CMPX: u32 = 0x7DAA_0085;
    /// `s_cbranch_execz` over `n` words.
    const fn execz(n: u32) -> u32 {
        0xBF88_0000 | n
    }

    fn build_words(words: &[u32]) -> Program {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        build(&code, true, 16).unwrap()
    }

    fn all(p: &Program) -> Vec<bool> {
        vec![true; p.blocks.len()]
    }

    /// An `if` whose body writes `v1`, then the end.
    fn an_if(body: &[u32]) -> Vec<u32> {
        let mut w = vec![SAVE, CMPX, execz(body.len() as u32)];
        w.extend(body);
        w.extend([RESTORE, 0x7E04_0301, S_ENDPGM]); // v_mov_b32 v2, v1
        w
    }

    /// The copy of the renaming is the build's: a program whose values are
    /// named anew is the program.
    #[test]
    fn naming_the_values_anew_gives_the_build() {
        for words in [
            an_if(&[0x7E02_0280]),
            an_if(&[0xBE84_0380, 0x7E02_0204]),
            vec![SAVE, CMPX, execz(2), 0x7E02_0280, 0x7E04_0301, S_ENDPGM],
        ] {
            let p = build_words(&words);
            let mut blocks = p.blocks.clone();
            for b in &mut blocks {
                b.phis.clear();
            }
            assert_eq!(rename(blocks, p.wave64), p);
        }
    }

    /// An `if` is walked: its branch is gone, the body follows, and the
    /// skip names the body and the EXEC the branch tested (what `v_cmpx`
    /// wrote).
    #[test]
    fn an_if_around_a_wanted_block_is_walked() {
        let p = build_words(&an_if(&[0x7E02_0280])); // v_mov_b32 v1, 0
        assert!(matches!(p.blocks[0].exit, Exit::Branch { taken: 2, not_taken: 1 }));
        let (q, skips) = walked(&p, &all(&p)).expect("walked");
        assert_eq!(q.blocks[0].exit, Exit::Jump(1));
        assert_eq!(q.blocks[0].insts.last().unwrap().name(), "v_cmpx_ne_u32");
        assert_eq!(q.blocks[2].preds, [1]);
        assert!(q.blocks.iter().all(|b| b.phis.is_empty()));
        let [skip] = &skips[..] else {
            panic!("{skips:?}")
        };
        assert_eq!((skip.at, &skip.inside[..]), (0, &[false, true, false][..]));
        assert_eq!(
            Some(skip.exec),
            q.blocks[0].insts[1].write(Reg::S(EXEC)),
            "{q:?}"
        );
        // EXEC is restored at the join before anything reads it.
        assert!(skip.leaves.is_empty());
        // Nothing asked for inside: nothing changes.
        assert!(walked(&p, &[true, false, true]).is_none());
    }

    /// An `else` reads EXEC at the join (`s_andn2_b64 exec, s[2:3], exec`):
    /// the skip says what EXEC the body leaves with.
    #[test]
    fn a_join_that_reads_exec_is_named() {
        let p = build_words(&[
            SAVE,
            CMPX,
            execz(1),
            0x7E02_0280, // v_mov_b32 v1, 0
            0x8AFE_7E02, // s_andn2_b64 exec, s[2:3], exec
            0x7E04_0301, // v_mov_b32 v2, v1
            S_ENDPGM,
        ]);
        let (q, skips) = walked(&p, &all(&p)).expect("walked");
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].leaves, [(1, skips[0].exec)], "{q:?}");
    }

    /// A body that sets a scalar the code after the join reads is not
    /// walked: a lane that went round it had the old one.
    #[test]
    fn a_region_that_changes_a_scalar_read_later_stays_skipped() {
        // s4 is 1 before; the body sets it to 0; v2 takes it after the join.
        let p = build_words(&[
            0xBE84_0381, // s_mov_b32 s4, 1
            SAVE,
            CMPX,
            execz(1),
            0xBE84_0380, // s_mov_b32 s4, 0
            RESTORE,
            0x7E04_0204, // v_mov_b32 v2, s4
            S_ENDPGM,
        ]);
        assert!(p.blocks[2].phis.iter().any(|f| f.reg == Reg::S(4)));
        assert!(walked(&p, &all(&p)).is_none());
        // Set and used inside only: walked.
        let p = build_words(&an_if(&[0xBE84_0380, 0x7E02_0204]));
        assert!(walked(&p, &all(&p)).is_some());
    }

    /// The scalar at this join is read after EXEC has been restored.
    fn scalar_if(body: &[u32]) -> Program {
        let mut words = vec![
            0xBE84_0381, // s_mov_b32 s4, 1
            0xBE85_0382, // s_mov_b32 s5, 2
            SAVE,
            CMPX,
            execz(body.len() as u32),
        ];
        words.extend_from_slice(body);
        words.extend([RESTORE, 0x7E04_0204, S_ENDPGM]); // v_mov_b32 v2, s4
        let p = build_words(&words);
        assert!(p.blocks.last().unwrap().phis.iter().any(|f| f.reg == Reg::S(4)));
        p
    }

    #[test]
    fn scalar_copy_must_restore_the_original_on_every_path() {
        for keep in [false, true] {
            for (body, ok) in [
                // Save s4 in s6, clobber s4 and copy it back.
                (&[0xBE86_0304u32, 0xBE84_0380, 0xBE84_0306] as &[u32], true),
                // The same for s[4:5] via s[6:7].
                (&[0xBE86_0404, 0xBE84_0380, 0xBE84_0406], true),
                // A skip on VCC leaves either of two copies in s6.
                (&[0xBE86_0304, 0xBF86_0001, 0xBE86_0304, 0xBE84_0306], true),
                // One predecessor supplies s5 instead.
                (&[0xBE86_0304, 0xBF86_0001, 0xBE86_0305, 0xBE84_0306], false),
                (&[0xBE84_0305], false), // another SGPR
                (&[0xBE84_0381], false), // an immediate, even the same literal
                (&[0xBE84_037E], false), // EXEC
            ] {
                let p = scalar_if(body);
                let result = walked_with(&p, &all(&p), Some(&Map::default()), keep);
                assert_eq!(result.is_some(), ok, "body={body:x?} keep={keep}");
            }
        }
    }

    #[test]
    fn scalar_copy_requires_a_proven_lane_restore() {
        let p = scalar_if(&[
            0xD761_0005, 0x0001_5004, // v_writelane_b32 v5, s4, 40
            0xBE84_0380,              // s_mov_b32 s4, 0
            0xD760_0004, 0x0001_5105, // v_readlane_b32 s4, v5, 40
        ]);
        let st = crate::structure::structure(&p).unwrap();
        assert_eq!(st.restored.len(), 1);
        for keep in [false, true] {
            assert!(walked_with(&p, &all(&p), Some(&Map::default()), keep).is_none());
            assert!(walked_with(&p, &all(&p), Some(&st.restored), keep).is_some());
        }
    }

    #[test]
    fn scalar_copy_loops_need_one_unchanged_input() {
        let mut proof = Copies::default();
        let phi = |args| Phi { reg: Reg::S(4), value: Value(4), args };
        assert_eq!(proof.join(&phi(vec![Value(4)])), None);
        assert_eq!(proof.join(&phi(vec![Value(5), Value(4)])), Some(Value(5)));
        assert_eq!(proof.join(&phi(vec![Value(5), Value(4), Value(6)])), None);
        proof.0.insert(Value(5), Value(6));
        proof.0.insert(Value(6), Value(5));
        assert_eq!(proof.join(&phi(vec![Value(5), Value(4)])), None);
    }

    /// A scalar the region moves through another register and puts back (the
    /// register allocator's swaps) is not changed: the region is walked. One
    /// that comes back with another value is (WinMac a8574df's test).
    #[test]
    fn a_scalar_moved_and_put_back_is_not_changed() {
        let moved = |first: u32| {
            build_words(&[
                0xBE84_0381, // s_mov_b32 s4, 1
                SAVE,
                CMPX,
                execz(2),
                first,
                0xBE84_0305, // s_mov_b32 s4, s5
                RESTORE,
                0x7E04_0204, // v_mov_b32 v2, s4
                S_ENDPGM,
            ])
        };
        let through = |p: &Program| walked_with(p, &all(p), Some(&Map::default()), false).is_some();
        let p = moved(0xBE85_0304); // s_mov_b32 s5, s4
        assert!(p.blocks[2].phis.iter().any(|f| f.reg == Reg::S(4)));
        assert!(through(&p));
        assert!(walked(&p, &all(&p)).is_none(), "without the switch it is refused as before");
        let p = moved(0xBE85_0380); // s_mov_b32 s5, 0
        assert!(!through(&p));
    }

    /// Put back on one way through the region only: it is changed on the
    /// other.
    #[test]
    fn a_scalar_put_back_on_one_way_only_is_changed() {
        let body = |other: u32| {
            build_words(&[
                0xBE84_0381, // s_mov_b32 s4, 1
                SAVE,
                CMPX,
                execz(6),
                0xBE85_0304, // s_mov_b32 s5, s4
                0xBF06_8006, // s_cmp_eq_u32 s6, 0
                0xBF84_0002, // s_cbranch_scc0 +2
                0xBE84_0305, // s_mov_b32 s4, s5
                0xBF82_0001, // s_branch +1
                other,
                RESTORE,
                0x7E04_0204, // v_mov_b32 v2, s4
                S_ENDPGM,
            ])
        };
        let through = |p: &Program| walked_with(p, &all(p), Some(&Map::default()), false).is_some();
        assert!(through(&body(0xBE84_0305))); // s_mov_b32 s4, s5: on both ways
        assert!(!through(&body(0xBE84_0380))); // s_mov_b32 s4, 0: on one another value
    }

    /// In a loop that counts s4: the region puts back this round's value from
    /// its copy (walked), the value of the round before from a copy that
    /// copy was moved to (a change), or a copy taken before this round's
    /// count (a change).
    #[test]
    fn a_value_of_the_round_before_is_a_change() {
        let round = |after: u32, back: u32| {
            build_words(&[
                0xBE84_0381, // s_mov_b32 s4, 1
                0xBE85_0380, // s_mov_b32 s5, 0
                0xBE86_0305, // s_mov_b32 s6, s5 (the loop)
                0xBE85_0304, // s_mov_b32 s5, s4
                after,
                SAVE,
                CMPX,
                execz(1),
                back,
                RESTORE,
                0x7E04_0204, // v_mov_b32 v2, s4
                0x8004_8104, // s_add_u32 s4, s4, 1
                0xBF0A_8A04, // s_cmp_lt_u32 s4, 10
                0xBF85_FFF4, // s_cbranch_scc1 -12
                S_ENDPGM,
            ])
        };
        const NOP: u32 = 0xBF80_0000;
        let through = |p: &Program| walked_with(p, &all(p), Some(&Map::default()), false).is_some();
        let p = round(NOP, 0xBE84_0305); // s_mov_b32 s4, s5
        assert!(p.blocks.iter().any(|b| b.preds.len() == 2 && b.phis.iter().any(|f| f.reg == Reg::S(6) || f.reg == Reg::S(5))), "a loop");
        assert!(through(&p));
        assert!(!through(&round(NOP, 0xBE84_0306))); // s_mov_b32 s4, s6
        assert!(!through(&round(0x8004_8104, 0xBE84_0305))); // counted after the copy was taken
    }

    /// A scalar parked in a VGPR lane and read back is not changed, by what
    /// the structure pass says of the lane; one read from another lane is.
    #[test]
    fn a_scalar_parked_in_a_vgpr_lane_and_read_back_is_not_changed() {
        let parked = |lane: u32| {
            build_words(&[
                0xBE84_0381, // s_mov_b32 s4, 1
                SAVE,
                CMPX,
                execz(5),
                0xD761_0005,
                0x0001_0604, // v_writelane_b32 v5, s4, 3
                0xBE84_0380, // s_mov_b32 s4, 0
                0xD760_0004,
                0x0001_0105 | lane << 9, // v_readlane_b32 s4, v5, <lane>
                RESTORE,
                0x7E04_0204, // v_mov_b32 v2, s4
                S_ENDPGM,
            ])
        };
        let p = parked(3);
        let restored = crate::structure::structure(&p).unwrap().restored;
        assert_eq!(restored.len(), 1);
        let (_, skips) = walked_with(&p, &all(&p), Some(&restored), false).expect("walked");
        assert!(skips[0].copies);
        assert!(walked_with(&p, &all(&p), Some(&Map::default()), false).is_none());
        let p = parked(2);
        let restored = crate::structure::structure(&p).unwrap().restored;
        assert!(walked_with(&p, &all(&p), Some(&restored), false).is_none());
    }

    /// The early-out: the branch to the end is left out and the lanes that
    /// would have left walk the rest.
    #[test]
    fn an_early_out_is_walked() {
        let p = build_words(&[
            CMPX,
            execz(2),
            0x7E02_0280, // v_mov_b32 v1, 0
            0x7E04_0301, // v_mov_b32 v2, v1
            S_ENDPGM,
        ]);
        assert!(matches!(p.blocks[0].exit, Exit::Branch { taken: 2, not_taken: 1 }));
        let (q, skips) = walked(&p, &all(&p)).expect("walked");
        assert_eq!(q.blocks[0].exit, Exit::Jump(1));
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].inside, [false, true, false]);
        assert!(skips[0].leaves.is_empty());
    }

    /// Other branches stay: on VCC, on SCC, and a skip with a second way
    /// out.
    #[test]
    fn other_branches_are_kept() {
        // v_cmp_ne_u32 vcc, 5, v0; s_cbranch_vccz +1
        let p = build_words(&[0x7D8A_0085, 0xBF86_0001, 0x7E02_0280, 0x7E04_0301, S_ENDPGM]);
        assert!(matches!(p.blocks[0].exit, Exit::Branch { .. }));
        assert!(walked(&p, &all(&p)).is_none());
        // An `if` with an early-out inside: its region ends the program.
        let p = build_words(&[
            SAVE,
            CMPX,
            execz(3),
            CMPX,
            execz(3), // to the end
            0x7E02_0280,
            RESTORE,
            0x7E04_0301,
            S_ENDPGM,
        ]);
        let (q, skips) = walked(&p, &all(&p)).expect("the inner early-out");
        assert_eq!(skips.len(), 1, "{q:?}");
        assert_eq!(skips[0].at, 1);
        assert!(matches!(q.blocks[0].exit, Exit::Branch { .. }));
    }
}
