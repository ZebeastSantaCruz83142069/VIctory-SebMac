//! Levels that did not arrive ([`super::gap`]): what a change is asked to bring once a growth before it has failed, and what
//! the handle shows after it. From larp 09574128 and 35829100 (`crates/larp-gpu/src/mips/gap_tests.rs`, GPL-3.0-or-later),
//! changed for our textures.
//!
//! The front end and the storage queue are played by [`Texture`]: it opens the changes of the title's growths and drops,
//! with the texture each would get described and never made, and says which pieces each read brought where [`landed`] has the
//! detiling say it. The reads and the detiling themselves: `gpu_tests::the_growth_after_a_failed_one_shows_every_level`.

use super::gap::{AGAIN, AGAIN_FAILED, AGAIN_TRIES, Counts, DROPPED, FILLED, FOUND, NOW, SHORTS, moved};
use super::*;

/// One slice of 128 by 128 texels, four bytes each, with 8 levels.
const KEY: [u32; 14] = [3, 0, 0, 0, 128, 0, 128, 1 | (8 << 16), 28, 1, 0, 0, 0, 0];
/// Two such slices.
const ARRAY: [u32; 14] = [3, 0, 0, 0, 128, 0, 128, 2 | (8 << 16), 28, 1, 0, 0, 0, 0];
/// A volume of 32 by 16 by 12 texels with 3 levels.
const VOLUME: [u32; 14] = [4, 0, 0, 0, 32, 0, 16, 12 | (3 << 16), 28, 1, 0, 0x109, 0, 0];
const LEVELS: u32 = 8;
const CONTENT: Content = Content { path: 9, index: 4 };

fn name(first: u32) -> Name {
    Name { path: CONTENT.path, index: CONTENT.index, first }
}

/// The pieces of the levels `levels` of the slices `slices`.
fn pieces(levels: std::ops::Range<u32>, slices: std::ops::Range<u32>) -> Vec<(u32, u32)> {
    levels.flat_map(|level| slices.clone().map(move |slice| (level, slice))).collect()
}

/// A texture of `shape`, never made; `refused`: Metal was asked for it and made none.
fn described(shape: &Shape, refused: bool) -> Option<Arc<Hosted>> {
    let hosted = Hosted::for_handle(shape)?;
    if refused {
        hosted.refuse_for_test();
    }
    Some(hosted)
}

/// Another handle's whole texture of [`CONTENT`] from level 1 on, in `store`.
fn anothers_from_level_1(store: &mut Store) -> Arc<Hosted> {
    let shape = mipcard::handle_shape(&KEY, 1).expect("the layout library knows the description");
    let other = described(&shape, false).expect("a texture's description");
    assert!(store.enter(name(1), KEY, &other, None));
    other
}

/// One in-place handle's record with the store it uses, and what the title, the front end and the storage queue do with it.
struct Texture {
    store: Store,
    r: Record,
    counts: Counts,
    /// Each texture shown since the hand-out: its first level, and the pieces copied into it from the one shown before it.
    shown: Vec<(u32, usize)>,
    /// Metal makes no texture for the next change.
    refuse: bool,
}

impl Texture {
    /// An in-place handle of description `key` handed out with the levels from `first` on: its change is number 0, with one
    /// read asked for.
    fn handed_out(key: [u32; 14], first: u32, content: Option<Content>, refuse: bool) -> Self {
        let range = Range { kind: Kind::InPlace, texinfo: 0, class: 0, desc: key, first, size: 0, cpu_read: false, shifted: false, content };
        let r = Record {
            range,
            key: mipcard::desc_key(&key),
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            target: first,
            changes: VecDeque::new(),
            next_change: 0,
            gap: gap::Gap { on: true, requested: first, short: false, again_failed: 0 },
            cpu_slices: BTreeMap::new(),
            cpu_image: None,
            loaded: None,
        };
        let counts = std::array::from_fn(|_| AtomicU64::new(0));
        let mut t = Texture { store: Store::default(), r, counts, shown: Vec::new(), refuse: false };
        let (new, shape) = first_shape(&t.r);
        assert!(new.1 > first, "the layout library knows the description and its levels");
        open_change_with(&mut t.store, &mut t.r, new, shape, |shape| described(shape, refuse));
        t.asked(1);
        t
    }

    /// The front end asked for `reads` reads of the change last opened and issued it.
    fn asked(&mut self, reads: u32) {
        let c = self.r.changes.back_mut().expect("a change was opened");
        c.open = reads;
        c.issued = true;
        self.advance();
    }

    /// The title grows or drops the handle to the levels from `first` on, and the front end asks for `reads` reads of the
    /// levels the change brings: the change's number, where the levels read end (the level the title held, or the one the
    /// layer asked for), and whether the layer asked.
    fn levels(&mut self, first: u32, reads: u32) -> (u64, u32, bool) {
        let title = self.r.gap.requested.max(first);
        let refuse = std::mem::take(&mut self.refuse);
        let asked = set_levels_in(&mut self.store, &mut self.r, first, |shape| described(shape, refuse));
        let id = self.r.next_change - 1;
        self.asked(reads);
        (id, asked.unwrap_or(title), asked.is_some())
    }

    /// A read of change `id` landed and `pieces` were detiled from it.
    fn lands(&mut self, id: u64, pieces: Vec<(u32, u32)>) {
        let c = self.r.changes.iter_mut().find(|c| c.id == id).expect("the change is open");
        c.done.extend(pieces);
        c.open -= 1;
        self.advance();
    }

    /// A read of change `id` failed, or brought none of its levels.
    fn fails(&mut self, id: u64) {
        let c = self.r.changes.iter_mut().find(|c| c.id == id).expect("the change is open");
        c.lost = true;
        c.open -= 1;
        self.advance();
    }

    fn advance(&mut self) {
        let shown = &mut self.shown;
        let mut show = |_: u64, _: &Record, first: u32, _: Arc<Shape>, _: (Arc<Hosted>, bool), _: Option<std::time::Instant>, ops: Option<Op>| {
            let copied = ops.iter().map(|op| if let Op::Copy { pieces, .. } = op { pieces.len() } else { 0 }).sum();
            shown.push((first, copied));
        };
        advance_with(&mut self.store, HANDLE, &mut self.r, &mut show, &self.counts);
    }

    /// The first level of the texture the handle shows, and whether that texture holds every piece of its levels.
    fn shows(&self) -> Option<(u32, bool)> {
        self.r.shown.as_ref().map(|(first, ..)| (*first, self.r.shown_whole))
    }

    /// The counts of this handle: found short, filled, ended by a drop, asked again, asked again in vain, short now.
    fn counted(&self) -> [u64; SHORTS] {
        [FOUND, FILLED, DROPPED, AGAIN, AGAIN_FAILED, NOW].map(|i| self.counts[i].load(Relaxed))
    }

    /// A handle that shows the levels from 5 on whole, and whose growth to level 3 then lost its read: the title counts
    /// levels 3 and 4 as held.
    fn short_of_levels_3_and_4(key: [u32; 14], content: Option<Content>) -> Self {
        let mut t = Texture::handed_out(key, 5, content, false);
        t.lands(0, pieces(5..LEVELS, 0..1));
        assert_eq!(t.shows(), Some((5, true)));
        let (id, end, again) = t.levels(3, 1);
        assert_eq!((end, again), (5, false), "nothing is missing yet: the title's levels alone");
        t.fails(id);
        assert_eq!(t.shows(), Some((5, true)), "a growth that lost its read does not replace the whole texture");
        assert!(t.r.gap.short);
        assert_eq!(t.counted(), [1, 0, 0, 0, 0, 1]);
        t
    }
}

#[test]
fn the_growth_after_a_failed_one_brings_the_missing_levels_too() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    // The title reads levels 1 and 2 for its growth to level 1; the front end reads what the layer asks for.
    let (id, end, again) = t.levels(1, 1);
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)), "the texture has the levels the title grew it to");
    assert_eq!((end, again), (5, true), "levels 3 and 4 were asked again with levels 1 and 2");
    assert_eq!(t.shown.last(), Some(&(1, 3)), "levels 5, 6 and 7 come from the texture shown before");
    assert!(!t.r.gap.short);
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
    // From here on the title's levels alone again.
    let (id, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (1, false));
    t.lands(id, pieces(0..1, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!(t.shown.last(), Some(&(0, 7)));
}

#[test]
fn the_same_levels_asked_again_bring_what_is_missing_and_nothing_when_nothing_is() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    let (id, end, again) = t.levels(3, 1);
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!((end, again), (5, true));
    assert_eq!(t.shown.last(), Some(&(3, 3)));
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
    // The whole texture is not replaced, read or copied again.
    let shown = t.shown.len();
    let (_, end, again) = t.levels(3, 0);
    assert_eq!((end, again), (3, false));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!(t.shown.len(), shown);
    assert!(t.r.changes.is_empty());
}

#[test]
fn a_first_texture_with_pieces_missing_is_read_whole_by_the_next_growth() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.fails(0);
    assert_eq!(t.shows(), Some((5, false)), "with no texture before it, the first one is shown as it is");
    assert!(t.r.gap.short);
    assert_eq!(t.r.shown_name, None);
    assert!(t.store.by_name.is_empty(), "a texture with pieces missing has no name in the store");
    let (id, end, again) = t.levels(3, 1);
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!((end, again), (LEVELS, true), "no level of the texture shown is counted on");
    assert_eq!(t.shown.last(), Some(&(3, 0)), "and none is copied from it");
    assert_eq!(t.r.shown_name, Some(name(3)));
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn a_growth_opened_behind_one_that_fails_later_is_made_good_by_the_next() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, ..) = t.levels(3, 1);
    // Opened while the first growth's read is on its way: counted on.
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (3, false));
    t.fails(a);
    t.lands(b, pieces(1..3, 0..1));
    assert_eq!(t.shows(), Some((5, true)), "levels 1 and 2 alone, with 3 and 4 missing, are not shown");
    assert!(t.r.gap.short);
    let (c, end, again) = t.levels(0, 1);
    t.lands(c, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!((end, again), (5, true));
    assert_eq!(t.shown.last(), Some(&(0, 3)));
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn a_growth_opened_behind_one_that_lost_a_read_already_does_not_count_on_it() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    // Two reads, one a level: that of level 4 fails, that of level 3 is still on its way when the title grows again.
    let (a, ..) = t.levels(3, 2);
    t.fails(a);
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (5, true));
    t.lands(a, pieces(3..4, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    t.lands(b, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!(t.shown.last(), Some(&(1, 3)));
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn an_open_growth_whose_texture_was_not_made_is_not_counted_on() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    t.refuse = true;
    let (a, ..) = t.levels(3, 1);
    let (b, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (5, true));
    t.lands(a, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    t.lands(b, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
}

#[test]
fn a_complete_partial_change_waiting_behind_an_earlier_one_is_not_counted_on() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, ..) = t.levels(3, 1);
    let (b, ..) = t.levels(1, 1);
    // A read of one whole level did not bring the other: no read is lost, but the change lacks level 2.
    t.lands(b, pieces(1..2, 0..1));
    let (c, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (3, true));
    t.lands(a, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    t.lands(c, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
}

/// A growth answered from the store waits behind one that still reads, and Metal makes no texture for the store's meanwhile
/// (another handle's upload asked for it): it holds no level. The whole texture before it stays, and the next growth reads
/// what that one lacks.
#[test]
fn a_texture_of_the_store_not_made_while_it_waits_is_not_counted_on() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (a, ..) = t.levels(3, 1);
    let other = anothers_from_level_1(&mut t.store);
    let (_, end, again) = t.levels(1, 0);
    assert_eq!((end, again), (3, false));
    other.refuse_for_test();
    let (c, end, again) = t.levels(0, 1);
    assert_eq!((end, again), (3, true), "only the whole texture that will be shown is counted on");
    t.lands(a, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!(t.r.shown_name, Some(name(3)));
    assert_eq!(t.store.by_name[&name(3)].users, 1);
    assert_eq!(t.store.by_name[&name(1)].users, 1, "the failed change let its own hold go alone");
    assert!(t.r.gap.short);
    t.lands(c, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!(t.shown.last(), Some(&(0, (LEVELS - 3) as usize)), "the levels kept are copied");
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn attempts_on_their_way_count_among_the_tries_too() {
    let mut t = Texture::handed_out(KEY, 7, None, false);
    t.lands(0, pieces(7..LEVELS, 0..1));
    let (lost, ..) = t.levels(6, 1);
    t.fails(lost);
    let (a, end, again) = t.levels(5, 2);
    assert_eq!((end, again), (7, true));
    t.fails(a);
    let (b, end, again) = t.levels(4, 2);
    assert_eq!((end, again), (7, true));
    t.fails(b);
    assert_eq!(t.r.gap.again_failed, 0, "both attempts still have a read on the way");
    let (c, end, again) = t.levels(3, 1);
    assert_eq!((end, again), (4, false));
    t.lands(a, pieces(5..6, 0..1));
    t.lands(b, pieces(4..5, 0..1));
    t.lands(c, pieces(3..4, 0..1));
    assert_eq!(t.shows(), Some((7, true)));
    assert_eq!(t.r.gap.again_failed, AGAIN_TRIES);
    assert_eq!(t.counted(), [1, 0, 0, 2, 2, 1]);
}

#[test]
fn a_drop_between_the_missing_levels_changes_nothing_and_one_to_the_levels_shown_ends_it() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    let shown = t.shown.len();
    // A drop reads nothing: level 4 is still missing.
    let (_, end, again) = t.levels(4, 0);
    assert_eq!((end, again), (4, false));
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.shown.len(), shown, "no texture with level 4 missing is shown");
    assert!(t.r.gap.short);
    assert_eq!(t.counted(), [1, 0, 0, 0, 0, 1]);
    // The title drops to what the texture shown holds.
    let (_, end, again) = t.levels(5, 0);
    assert_eq!((end, again), (5, false));
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.shown.len(), shown);
    assert!(!t.r.gap.short);
    assert_eq!(t.counted(), [1, 0, 1, 0, 0, 0]);
    // And its next growth is an ordinary one.
    let (id, end, again) = t.levels(4, 1);
    assert_eq!((end, again), (5, false));
    t.lands(id, pieces(4..5, 0..1));
    assert_eq!(t.shows(), Some((4, true)));
    assert_eq!(t.shown.last(), Some(&(4, 3)));
}

#[test]
fn a_drop_past_the_levels_shown_copies_them_and_ends_the_shortfall() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    let (_, end, again) = t.levels(6, 0);
    assert_eq!((end, again), (6, false));
    assert_eq!(t.shows(), Some((6, true)));
    assert_eq!(t.shown.last(), Some(&(6, 2)));
    assert!(!t.r.gap.short);
    assert_eq!(t.counted(), [1, 0, 1, 0, 0, 0]);
}

#[test]
fn the_store_names_whole_textures_only_and_one_of_its_fills_a_shortfall() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, Some(CONTENT));
    assert_eq!(t.r.shown_name, Some(name(5)));
    assert!(!t.store.by_name.contains_key(&name(3)), "the growth that failed left no texture under its name");
    // The title's growth to level 1 is answered from the store: no read, and nothing asked again.
    let other = anothers_from_level_1(&mut t.store);
    let (_, end, again) = t.levels(1, 0);
    assert_eq!((end, again), (3, false));
    assert_eq!(t.shows(), Some((1, true)));
    assert!(Arc::ptr_eq(&t.r.shown.as_ref().expect("a texture is shown").2, &other));
    assert_eq!(t.r.shown_name, Some(name(1)));
    assert_eq!(t.store.by_name[&name(1)].users, 2);
    assert!(!t.r.gap.short);
    assert_eq!(t.counted(), [1, 1, 0, 0, 0, 0]);
}

#[test]
fn the_texture_that_fills_a_shortfall_is_named_and_the_coarse_one_let_go() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, Some(CONTENT));
    let (id, end, _) = t.levels(1, 1);
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!(t.r.shown_name, Some(name(1)));
    assert_eq!(t.store.by_name[&name(1)].users, 1);
    assert!(!t.store.by_name.contains_key(&name(3)));
    assert_eq!(t.store.by_name.get(&name(5)).map_or(0, |s| s.users), 0, "no handle shows it: kept at most");
}

#[test]
fn every_slice_of_the_missing_levels_has_to_arrive() {
    let mut t = Texture::handed_out(ARRAY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..2));
    // A read a slice: the second slice's fails.
    let (id, ..) = t.levels(3, 2);
    t.lands(id, pieces(3..5, 0..1));
    t.fails(id);
    assert_eq!(t.shows(), Some((5, true)));
    assert!(t.r.gap.short);
    let (id, end, again) = t.levels(1, 2);
    assert_eq!((end, again), (5, true));
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((5, true)), "the change waits for the other slice's read");
    t.lands(id, pieces(1..end, 1..2));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!(t.shown.last(), Some(&(1, 6)), "levels 5, 6 and 7 of both slices are copied");
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn a_volume_is_asked_again_only_by_a_growth_to_level_0() {
    let mut t = Texture::handed_out(VOLUME, 2, None, false);
    t.lands(0, pieces(2..3, 0..1));
    assert_eq!(t.shows(), Some((2, true)));
    let (id, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (2, false));
    t.fails(id);
    assert!(t.r.gap.short);
    // A read of levels 1 and 2 is no read of the whole image: not asked.
    let (_, end, again) = t.levels(1, 0);
    assert_eq!((end, again), (1, false));
    assert_eq!(t.shows(), Some((2, true)));
    assert_eq!(t.r.gap.again_failed, 0);
    // The growth to level 0 from no level reads the whole image.
    let (id, end, again) = t.levels(0, 1);
    t.lands(id, pieces(0..end, 0..1));
    assert_eq!(t.shows(), Some((0, true)));
    assert_eq!((end, again), (3, true));
    assert_eq!(t.shown.last(), Some(&(0, 0)));
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn levels_asked_again_in_vain_are_not_asked_for_ever() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, None);
    for failed in 1..=AGAIN_TRIES {
        let (id, end, again) = t.levels(3, 1);
        assert_eq!((end, again), (5, true));
        t.fails(id);
        assert_eq!(t.r.gap.again_failed, failed);
    }
    let (_, end, again) = t.levels(3, 0);
    assert_eq!((end, again), (3, false), "the reads are the title's again");
    assert_eq!(t.shows(), Some((5, true)));
    let tries = u64::from(AGAIN_TRIES);
    assert_eq!(t.counted(), [1, 0, 0, tries, tries, 1]);
    // Once the handle shows what the title counts, the count starts anew.
    t.levels(5, 0);
    assert!(!t.r.gap.short);
    assert_eq!(t.r.gap.again_failed, 0);
    let (id, ..) = t.levels(3, 1);
    t.fails(id);
    let (_, end, again) = t.levels(3, 1);
    assert_eq!((end, again), (5, true));
}

#[test]
fn a_texture_that_was_not_made_holds_no_level_to_count_on() {
    // The first texture of a handle, not made: all its pieces arrived, and the handle shows nothing of them.
    let mut t = Texture::handed_out(KEY, 5, None, true);
    t.lands(0, pieces(5..LEVELS, 0..1));
    assert!(t.r.gap.short);
    let (id, end, again) = t.levels(3, 1);
    t.lands(id, pieces(3..end, 0..1));
    assert_eq!(t.shows(), Some((3, true)));
    assert_eq!((end, again), (LEVELS, true));
    assert_eq!(t.shown.last(), Some(&(3, 0)), "no level is copied from a texture that was never made");
    assert!(!t.r.gap.short);
    // A growth's texture, not made before the growth is complete: the whole texture shown stays, and the next growth brings
    // the levels again.
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    t.refuse = true;
    let (id, ..) = t.levels(3, 1);
    t.lands(id, pieces(3..5, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    assert!(t.r.gap.short);
    let (id, end, again) = t.levels(1, 1);
    t.lands(id, pieces(1..end, 0..1));
    assert_eq!(t.shows(), Some((1, true)));
    assert_eq!((end, again), (5, true));
    assert_eq!(t.counted(), [1, 1, 0, 1, 0, 0]);
}

#[test]
fn a_drop_whose_new_texture_is_not_made_keeps_the_whole_one_before() {
    let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
    t.lands(0, pieces(5..LEVELS, 0..1));
    let old = t.r.shown.as_ref().unwrap().2.clone();
    let shown = t.shown.len();
    t.refuse = true;
    t.levels(6, 0);
    assert_eq!(t.shows(), Some((5, true)), "it has every level asked for, and one more");
    assert_eq!(t.r.target, 6);
    assert!(Arc::ptr_eq(&t.r.shown.as_ref().unwrap().2, &old));
    assert_eq!(t.r.shown_name, Some(name(5)));
    assert_eq!(t.store.by_name[&name(5)].users, 1);
    assert!(!t.store.by_name.contains_key(&name(6)));
    assert_eq!(t.shown.len(), shown);
    assert!(!t.r.gap.short);
}

#[test]
fn a_texture_of_the_store_not_made_before_the_change_is_issued_lets_its_own_hold_go() {
    let mut t = Texture::short_of_levels_3_and_4(KEY, Some(CONTENT));
    let old = t.r.shown.as_ref().unwrap().2.clone();
    let pending = anothers_from_level_1(&mut t.store);
    assert_eq!(set_levels_in(&mut t.store, &mut t.r, 1, |_| panic!("the store has it")), None);
    assert_eq!(t.store.by_name[&name(1)].users, 2);
    pending.refuse_for_test();
    let shown = t.shown.len();
    t.asked(0);
    assert_eq!(t.shows(), Some((5, true)));
    assert!(Arc::ptr_eq(&t.r.shown.as_ref().unwrap().2, &old));
    assert_eq!(t.r.shown_name, Some(name(5)));
    assert_eq!(t.store.by_name[&name(5)].users, 1);
    assert_eq!(t.store.by_name[&name(1)].users, 1, "the other handle's hold remains");
    assert!(t.store.find(name(1), &KEY, 0).is_none());
    assert_eq!(t.shown.len(), shown);
    assert!(t.r.gap.short);
    t.store.release(name(1), &pending);
    assert!(!t.store.by_name.contains_key(&name(1)));
    assert_eq!(t.store.kept_bytes, 0);
}

/// A late failed copy may already have several consumers. Its permanent
/// failure must not hide a recorded tail or the successful replacement.
#[test]
fn an_unmade_exact_chain_cannot_hide_a_recovered_cache_entry() {
    let mut key = KEY;
    key[8] = 71;
    key[11] = 0x109;
    let make = |first, failed| described(&mipcard::handle_shape(&key, first).unwrap(), failed).unwrap();
    let mut store = Store::default();
    let finer = make(1, false);
    finer.recorded.store(true, Ordering::Release);
    let exact = make(3, false);
    let good = make(3, false);
    assert!(store.enter(name(1), key, &finer, None));
    assert!(store.enter(name(3), key, &exact, None));
    let held = store.find(name(3), &key, 0).unwrap().0;
    assert!(store.finer_source(name(3), &key).is_none());
    assert!(!store.enter(name(3), key, &good, None), "normal duplicates keep their owner");
    exact.refuse_for_test();
    assert!(store.find(name(3), &key, 0).is_none());
    assert!(Arc::ptr_eq(&store.finer_source(name(3), &key).unwrap(), &finer));
    assert!(!store.enter(name(3), key, &make(3, true), None));
    let wrong = described(&mipcard::handle_shape(&KEY, 3).unwrap(), false).unwrap();
    assert!(!store.enter(name(3), KEY, &wrong, None));
    assert!(store.enter(name(3), key, &good, None));
    store.release(name(3), &exact);
    store.release(name(3), &held);
    assert_eq!(store.by_name[&name(3)].users, 1);
    assert!(Arc::ptr_eq(&store.find(name(3), &key, 0).unwrap().0, &good));
    assert!(store.finer_source(name(3), &key).is_none());
    assert_eq!(store.kept_bytes, 0);
    assert!(store.kept.is_empty());
}

/// The control of the tests above: nothing is asked again of a handle whose growths and drops all arrive, whatever their
/// order, and it shows the same as without the switch.
#[test]
fn a_handle_with_nothing_missing_is_as_without_the_switch() {
    for on in [true, false] {
        let mut t = Texture::handed_out(KEY, 5, Some(CONTENT), false);
        t.r.gap.on = on;
        t.lands(0, pieces(5..LEVELS, 0..1));
        let (a, end, again) = t.levels(3, 1);
        assert_eq!((end, again), (5, false));
        let (b, end, again) = t.levels(1, 1);
        assert_eq!((end, again), (3, false));
        t.lands(a, pieces(3..5, 0..1));
        t.lands(b, pieces(1..3, 0..1));
        let (_, end, again) = t.levels(4, 0);
        assert_eq!((end, again), (4, false));
        let (c, end, again) = t.levels(0, 1);
        assert_eq!((end, again), (4, false));
        t.lands(c, pieces(0..4, 0..1));
        assert_eq!(t.shows(), Some((0, true)));
        assert_eq!(t.shown, [(5, 0), (3, 3), (1, 5), (4, 4), (0, 4)], "switch {on}");
        assert!(!t.r.gap.short);
        assert_eq!(t.counted(), [0; SHORTS]);
    }
}

/// Local behavior without the explicit repair switch. A coarse resident
/// texture survives both rejected uploads. No new reads are requested.
#[test]
fn without_explicit_repair_incomplete_uploads_keep_the_coarse_residency() {
    let mut t = Texture::handed_out(KEY, 5, None, false);
    t.r.gap.on = false;
    t.lands(0, pieces(5..LEVELS, 0..1));
    let (id, ..) = t.levels(3, 1);
    t.fails(id);
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.r.target, 5);
    assert_eq!(t.r.gap.requested, 3);
    let (id, end, again) = t.levels(1, 1);
    assert_eq!((end, again), (3, false));
    t.lands(id, pieces(1..3, 0..1));
    assert_eq!(t.shows(), Some((5, true)));
    assert_eq!(t.shown, [(5, 0)]);
    assert_eq!(t.counted(), [0; SHORTS]);
}

/// The line is written again when a short handle is released, which moves the count of handles short now and no other.
#[test]
fn the_line_is_said_when_any_count_moved_and_not_twice_for_the_same() {
    let said: Counts = std::array::from_fn(|_| AtomicU64::new(0));
    assert!(!moved(&said, [0; SHORTS]));
    assert!(moved(&said, [2, 1, 0, 1, 0, 1]));
    assert!(!moved(&said, [2, 1, 0, 1, 0, 1]));
    assert!(moved(&said, [2, 1, 0, 1, 0, 0]), "the short handle was released");
    assert!(!moved(&said, [2, 1, 0, 1, 0, 0]));
}
