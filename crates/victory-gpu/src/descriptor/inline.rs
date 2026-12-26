//! mac: views named whole in their records, after fxceless's fork
//! (`VICTORY_VIEW_INLINE`, 578d459c there; `crate::mac_switches::view_inline`,
//! off by default).
//!
//! A record is the tag and two words, `i` and `generation`. Without the
//! switch both name an entry of the view table (`super::VIEWS`). The title
//! writes some 14,000 constant buffer views a frame, each at the address its
//! constants have that frame, and nothing releases a view without a
//! resource object, so the table and its index grow for the run (the fork:
//! 2.45 million entries, 1 GB after four minutes; 64bitMango: ~0.28 GB a
//! minute, and ~40 ms a frame of waits for the table's lock, which every
//! new view takes alone). With the switch the top two bits of `generation`
//! say what the other 62 bits are: [`CONSTANT`], a constant buffer view,
//! whole; [`PLACED`] (`=all` only), a view of placed memory: its address and
//! the number of its shape (the view without its address: as many as the
//! title has kinds of textures and buffers, however often it moves them).
//! Table generations stay below those bits ([`GENERATIONS`]). Records of
//! either kind never go stale: they name no resource object.

// The readers are Windows and test code (`super::view_at`, the heap sync).
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use super::View;
use std::sync::OnceLock;

/// Where the kind sits in a record's `generation` word.
pub(super) const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
pub(super) const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
/// A constant buffer view, whole.
pub(super) const CONSTANT: u32 = 1;
/// A view of placed memory: its address and shape number.
pub(super) const PLACED: u32 = 2;
/// `VICTORY_MIPS_ON_CARD`: a view of a mip handle (`crate::mips`), whose bit
/// 62 a placed record's 40 address bits cannot hold: the handle's generation
/// and index where a placed view has its address (`crate::mips::to_record`),
/// and the shape number. Named whole whatever `VICTORY_VIEW_INLINE` says:
/// nothing would release its table entry, and every handle is another view.
pub(super) const MIP: u32 = 3;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, the resource description, and the view's words but the two that
/// hold the address (10 and 11).
type Shape = (bool, [u32; 14], [u32; 14]);

/// Shape numbers never change or get reused. Publish their descriptions
/// once so parallel heap workers can decode records without taking the
/// index lock per view. Fixed pages keep the descriptions in place while
/// a writer adds shapes. No resource references or addresses live here.
const SHAPES_PER_PAGE: usize = 1024;
type ShapePage = OnceLock<Box<[OnceLock<Shape>]>>;
static BY_NUMBER: [ShapePage; SHAPES / SHAPES_PER_PAGE] = [const { OnceLock::new() }; SHAPES / SHAPES_PER_PAGE];

fn shape_at(at: usize) -> Option<&'static Shape> {
    let page = BY_NUMBER.get(at / SHAPES_PER_PAGE)?.get()?;
    page[at % SHAPES_PER_PAGE].get()
}

/// The shapes of placed views named whole, and where each is. A lock of its
/// own: nearly every placed view has a shape seen before, so it is taken
/// shared, apart from the table's.
struct Shapes {
    count: usize,
    index: std::collections::BTreeMap<Shape, u32>,
    /// mac: the same index as a hash map, looked up with
    /// `VICTORY_FAST_KEYS=1` (`crate::fast_keys`); both are kept.
    hashed: ShapeMap,
}

type ShapeMap =
    std::collections::HashMap<Shape, u32, std::hash::BuildHasherDefault<crate::fast_keys::WordHash>>;

static SHAPE_TABLE: std::sync::RwLock<Shapes> = std::sync::RwLock::new(Shapes {
    count: 0,
    index: std::collections::BTreeMap::new(),
    hashed: ShapeMap::with_hasher(std::hash::BuildHasherDefault::new()),
});

thread_local! {
    /// mac (`VICTORY_FAST_KEYS=1`): this thread's last shape and its number.
    /// A number is never given to another shape, so it cannot go stale.
    static LAST_SHAPE: std::cell::Cell<Option<(Shape, u32)>> = const { std::cell::Cell::new(None) };
}

/// The kind a record's `generation` word says (0: a table entry).
pub(super) fn kind(generation: u32) -> u32 {
    generation >> KIND_SHIFT
}

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

/// The 62 bits two record words carry beside their kind.
fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(i: u32, generation: u32) -> View {
    let payload = payload(i, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// mac (`VICTORY_VIEW_SHAPE_PADDING`, off by default): what of a placed
/// view's shape is made 0 ([`shape_of_as`]): `=1` (any value but 0 and 2)
/// its padding words, `=2` those and every word nothing reads. Read once;
/// said once.
fn padding_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = match std::env::var("VICTORY_VIEW_SHAPE_PADDING") {
            Ok(v) if v.trim() == "2" => 2,
            _ if crate::switch::on("VICTORY_VIEW_SHAPE_PADDING") => 1,
            _ => 0,
        };
        match level {
            1 => tracing::info!("VICTORY_VIEW_SHAPE_PADDING=1: the padding words of placed view shapes are 0"),
            2 => tracing::info!(
                "VICTORY_VIEW_SHAPE_PADDING=2: the padding words of placed view shapes are 0, and every word \
                 nothing reads (a buffer's resource but its width, the view's unused union words, its last four)"
            ),
            _ => {}
        }
        level
    })
}

/// mac (`VICTORY_SLOT_NULLS`): whether the title's placed views have few
/// shapes, as with `VICTORY_VIEW_SHAPE_PADDING=2`; without it nearly every
/// view of a buffer is a shape of its own.
#[cfg(windows)]
pub(super) fn shapes_are_few() -> bool {
    padding_level() >= 2
}

/// A placed view's shape and its address.
fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    shape_of_as(unordered, resource, desc, padding_level())
}

/// [`shape_of`]; at `level` 1 or 2 the words of the two descriptions that
/// are padding between their fields are 0 in the shape. The title fills its
/// descriptions field by field on its stack, so those words hold whatever
/// was there, and nearly every view of a buffer is a shape of its own,
/// kept for the run (the WinMac port, a96774a, 10 December, GPL-3.0: 2.36
/// million shapes after six minutes). The padding: word 1 of the resource
/// description (after its dimension, before the 8-byte alignment) and its
/// last word (after the flags); word 3 of a shader view's description
/// (before its union, of 8-byte fields); word 9 of a buffer view's, shader
/// or unordered (after the buffer member's flags). Nothing reads them: the
/// first ten words are taken as the D3D12 structure where they are used.
///
/// At `level` 2 also every word nothing reads (the WinMac port's #149,
/// GPL-3.0): of a buffer's resource description all but its dimension and
/// width (words 0, 4, 5: a placed buffer view reads those alone; a
/// texture's keeps every field); the view description's last four words
/// (12..16: nothing past the address reads them); and the words of the
/// view's union past its member for the view's dimension (a shader view's
/// union starts at word 4, an unordered view's at word 2; D3D12's layouts).
fn shape_of_as(unordered: bool, resource: &[u32; 14], desc: &[u32; 16], level: u8) -> (Shape, u64) {
    let mut rest = [0u32; 14];
    rest[..10].copy_from_slice(&desc[..10]);
    rest[10..].copy_from_slice(&desc[12..]);
    let mut resource = *resource;
    if level >= 2 {
        if resource[0] == 1 {
            resource = [1, 0, 0, 0, resource[4], resource[5], 0, 0, 0, 0, 0, 0, 0, 0];
        }
        rest[10..14].fill(0);
        if !unordered {
            match rest[1] {
                // Buffer, 1D array, cube array: word 9; 1D, 3D, cube: 7..10;
                // 2D: 8..10; 2D array: none; 2D MS: 4..10; 2D MS array,
                // acceleration structure: 6..10.
                1 | 3 | 10 => rest[9] = 0,
                2 | 8 | 9 => rest[7..10].fill(0),
                4 => rest[8..10].fill(0),
                6 => rest[4..10].fill(0),
                7 | 11 => rest[6..10].fill(0),
                _ => {}
            }
        } else {
            match rest[1] {
                // Buffer: word 9; 1D: 3..10; 1D array, 3D: 5..10; 2D, 2D MS
                // array: 4..10; 2D array: 6..10; 2D MS: 2..10.
                1 => rest[9] = 0,
                2 => rest[3..10].fill(0),
                3 | 8 => rest[5..10].fill(0),
                4 | 7 => rest[4..10].fill(0),
                5 => rest[6..10].fill(0),
                6 => rest[2..10].fill(0),
                _ => {}
            }
        }
    }
    if level >= 1 {
        (resource[1], resource[13]) = (0, 0);
        if !unordered {
            rest[3] = 0;
        }
        // The view dimension: buffer (1) for shader and unordered views alike.
        if rest[1] == 1 {
            rest[9] = 0;
        }
    }
    ((unordered, resource, rest), u64::from(desc[10]) | u64::from(desc[11]) << 32)
}

/// The number of `shape`, a new one if it is not there yet; `None` when the
/// shapes are full (the view is then a table entry).
fn shape_number(shape: Shape) -> Option<u32> {
    shape_number_in(shape, crate::fast_keys::on())
}

/// [`shape_number`], looked up the quick way (`fast`) or through the tree.
fn shape_number_in(shape: Shape, fast: bool) -> Option<u32> {
    if fast {
        if let Some((last, at)) = LAST_SHAPE.get()
            && last == shape
        {
            return Some(at);
        }
        let found = SHAPE_TABLE.read().unwrap_or_else(|e| e.into_inner()).hashed.get(&shape).copied();
        if let Some(at) = found {
            LAST_SHAPE.set(Some((shape, at)));
            return Some(at);
        }
    } else if let Some(&at) = SHAPE_TABLE.read().unwrap_or_else(|e| e.into_inner()).index.get(&shape) {
        return Some(at);
    }
    let mut shapes = SHAPE_TABLE.write().unwrap_or_else(|e| e.into_inner());
    let at = match shapes.index.get(&shape) {
        Some(&at) => at,
        None if shapes.count >= SHAPES => return None,
        None => {
            let at = shapes.count as u32;
            let page = BY_NUMBER[shapes.count / SHAPES_PER_PAGE]
                .get_or_init(|| std::iter::repeat_with(OnceLock::new).take(SHAPES_PER_PAGE).collect());
            shapes.index.insert(shape, at);
            shapes.hashed.insert(shape, at);
            // Only this writer assigns numbers. Publish the complete shape
            // before the new number can leave the index lock.
            assert!(page[shapes.count % SHAPES_PER_PAGE].set(shape).is_ok());
            shapes.count += 1;
            at
        }
    };
    drop(shapes);
    if fast {
        LAST_SHAPE.set(Some((shape, at)));
    }
    Some(at)
}

/// The record words that name `view` whole, if `placed` (`=all`) allows its
/// kind and it fits; `None`: the view is a table entry, as without the
/// switch.
pub(super) fn words(view: &View, placed: bool) -> Option<[u32; 2]> {
    match view {
        View::Constant(address, size) => constant_words(*address, *size),
        View::Placed(unordered, resource, desc) if crate::mips::is_handle(u64::from(desc[11]) << 32) => {
            let (shape, handle) = shape_of(*unordered, resource, desc);
            let shape = shape_number(shape)?;
            Some(kind_words(MIP, u64::from(shape) << PLACED_ADDRESS_BITS | crate::mips::to_record(handle)))
        }
        View::Placed(unordered, resource, desc) if placed => {
            let (shape, address) = shape_of(*unordered, resource, desc);
            if address >> PLACED_ADDRESS_BITS != 0 {
                return None;
            }
            let shape = shape_number(shape)?;
            Some(kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address))
        }
        _ => None,
    }
}

/// The view the record words `i` and `generation` of kind [`CONSTANT`],
/// [`PLACED`] or [`MIP`] name; `None` for another kind, or a shape not made here.
pub(super) fn view_of(i: u32, generation: u32) -> Option<View> {
    match kind(generation) {
        CONSTANT => Some(constant_of(i, generation)),
        kind @ (PLACED | MIP) => {
            let payload = payload(i, generation);
            let address = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
            let address = if kind == MIP { crate::mips::from_record(address) } else { address };
            let &(unordered, resource, rest) = shape_at((payload >> PLACED_ADDRESS_BITS) as usize)?;
            let mut desc = [0u32; 16];
            desc[..10].copy_from_slice(&rest[..10]);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            desc[12..].copy_from_slice(&rest[10..]);
            Some(View::Placed(unordered, resource, desc))
        }
        _ => None,
    }
}

/// mac (`VICTORY_SLOT_NULLS`): the address and the shape's number of the
/// placed view the record words name, if they are of kind [`PLACED`] (a
/// view of a mip handle, [`MIP`], is not).
#[cfg(windows)]
pub(super) fn placed(i: u32, generation: u32) -> Option<(u64, usize)> {
    (kind(generation) == PLACED).then(|| {
        let payload = payload(i, generation);
        (payload & ((1 << PLACED_ADDRESS_BITS) - 1), (payload >> PLACED_ADDRESS_BITS) as usize)
    })
}

/// mac (`VICTORY_SLOT_NULLS`): shape number `number` as a placed view at
/// `address` (what [`view_of`] makes of a [`PLACED`] record), if there is
/// such a shape.
#[cfg(windows)]
pub(super) fn placed_view(number: usize, address: u64) -> Option<View> {
    let &(unordered, resource, rest) = shape_at(number)?;
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&rest[..10]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    desc[12..].copy_from_slice(&rest[10..]);
    Some(View::Placed(unordered, resource, desc))
}

/// Whether the record words of an inline kind name a view (what
/// [`view_of`] would find): constant views always, placed views when their
/// shape is there.
pub(super) fn current(i: u32, generation: u32) -> bool {
    match kind(generation) {
        CONSTANT => true,
        PLACED | MIP => {
            let shape = (payload(i, generation) >> PLACED_ADDRESS_BITS) as usize;
            shape_at(shape).is_some()
        }
        _ => false,
    }
}

/// The shapes of placed views kept (for the views line).
#[cfg(windows)]
pub(super) fn shapes() -> usize {
    SHAPE_TABLE.read().unwrap_or_else(|e| e.into_inner()).count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `VICTORY_VIEW_SHAPE_PADDING`: views that differ in padding alone are
    /// one shape with it, two without; the other words and the address stay.
    #[test]
    fn padding_alone_makes_no_new_shape_with_the_switch() {
        let resource: [u32; 14] = std::array::from_fn(|i| 100 + i as u32);
        let mut buffer: [u32; 16] = std::array::from_fn(|i| 200 + i as u32);
        buffer[1] = 1; // a buffer view
        let mut texture = buffer;
        texture[1] = 4; // a 2D texture view
        let mut dirty_resource = resource;
        (dirty_resource[1], dirty_resource[13]) = (0xdead, 0xbeef);
        let mut dirty_buffer = buffer;
        (dirty_buffer[3], dirty_buffer[9]) = (0xdead, 0xbeef);
        for unordered in [false, true] {
            let (a, at) = shape_of_as(unordered, &resource, &buffer, 1);
            let (b, bt) = shape_of_as(unordered, &dirty_resource, &dirty_buffer, 1);
            assert_eq!(at, bt);
            assert_eq!(at, 210 | 211 << 32);
            // Word 3 is padding in a shader view only: an unordered view's
            // buffer member starts at word 2.
            assert_eq!(a == b, !unordered, "unordered {unordered}");
            let clean = shape_of_as(unordered, &resource, &buffer, 0).0;
            assert_ne!(clean, shape_of_as(unordered, &dirty_resource, &dirty_buffer, 0).0, "without the switch, as before");
        }
        let (a, _) = shape_of_as(false, &resource, &buffer, 1);
        assert_eq!((a.1[1], a.1[13], a.2[3], a.2[9]), (0, 0, 0, 0));
        assert_eq!((a.1[0], a.1[12], a.2[2], a.2[8]), (100, 112, 202, 208), "the fields stay");
        // A texture view's word 9 is a field: kept.
        let mut other = texture;
        other[9] = 7;
        assert_ne!(shape_of_as(false, &resource, &texture, 1).0, shape_of_as(false, &resource, &other, 1).0);
    }

    /// `VICTORY_MIPS_ON_CARD`: a view of a mip handle is named whole whatever
    /// `VICTORY_VIEW_INLINE` says, and gives the handle back with its words, at
    /// every `VICTORY_VIEW_SHAPE_PADDING` (the handle is no word of the shape);
    /// two handles' views are of one shape, and no placed memory's.
    #[test]
    fn a_view_of_a_mip_handle_is_named_whole() {
        let resource: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 1 | 9 << 16, 71, 1, 0, 0, 0, 0];
        let handle = |index: u64| crate::mips::HANDLE | 0xBEEF << 24 | index;
        let view = |address: u64| {
            let mut desc: [u32; 16] = [71, 4, 0x1688, 0, 3, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, resource, desc)
        };
        let mut shapes = Vec::new();
        for index in [0, 0x12_3456, (1 << 24) - 1] {
            for placed in [false, true] {
                let [i, generation] = words(&view(handle(index)), placed).expect("named whole");
                assert_eq!(kind(generation), MIP);
                assert!(current(i, generation));
                assert_eq!(view_of(i, generation), Some(view(handle(index))));
                shapes.push(payload(i, generation) >> PLACED_ADDRESS_BITS);
            }
        }
        assert!(shapes.iter().all(|&s| s == shapes[0]));
        for level in 0..3 {
            let View::Placed(_, _, desc) = view(handle(7)) else { unreachable!() };
            let ((_, _, rest), at) = shape_of_as(false, &resource, &desc, level);
            assert_eq!((at, rest[..8].to_vec()), (handle(7), desc[..8].to_vec()), "level {level}");
        }
        // Memory of the same shape is another kind, and only where placed views are named whole.
        assert!(words(&view(0xd_4950_0000), false).is_none());
        let [_, generation] = words(&view(0xd_4950_0000), true).expect("named whole");
        assert_eq!(kind(generation), PLACED);
    }

    /// `VICTORY_VIEW_SHAPE_PADDING=2`: the words nothing reads make no new
    /// shape (a buffer's resource but its width, the view's last four, its
    /// union past the member), the fields do; level 1 keeps them.
    #[test]
    fn words_nothing_reads_make_no_new_shape_at_level_2() {
        let buffer: [u32; 14] = [1, 0, 0, 0, 0x1234_0000, 0x2, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut dirty_buffer = buffer;
        dirty_buffer[2..4].fill(0xaaaa);
        dirty_buffer[6..14].fill(0xcccc_dddd);
        let view: [u32; 16] = [0x27, 1, 0x1688, 0, 0, 0, 0x11, 0, 1, 0, 0x4980_0000, 0xd, 0, 0, 0, 0];
        let mut dirty_view = view;
        dirty_view[12..16].fill(0xdead_beef);
        let shape = |u, r: &[u32; 14], d: &[u32; 16], level| shape_of_as(u, r, d, level).0;
        assert_eq!(shape(false, &dirty_buffer, &dirty_view, 2), shape(false, &buffer, &view, 2));
        assert_ne!(shape(false, &dirty_buffer, &dirty_view, 1), shape(false, &buffer, &view, 1), "level 1 keeps them");
        let mut wider = buffer;
        wider[5] = 3;
        assert_ne!(shape(false, &wider, &view, 2), shape(false, &buffer, &view, 2), "the width is read");
        let texture: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 1 | 1 << 16, 28, 1, 0, 0, 0, 0];
        let mut flagged = texture;
        flagged[12] = 4;
        assert_ne!(shape(false, &flagged, &view, 2), shape(false, &texture, &view, 2), "a texture keeps its fields");
        // Shader views: a 2D one reads words 4..8 (8, 9 unused); a 2D array
        // one all of 4..10.
        let mut srv_2d = view;
        srv_2d[1] = 4;
        let mut unused = srv_2d;
        (unused[8], unused[9]) = (5, 7);
        assert_eq!(shape(false, &texture, &unused, 2), shape(false, &texture, &srv_2d, 2));
        let mut clamp = srv_2d;
        clamp[7] = 3;
        assert_ne!(shape(false, &texture, &clamp, 2), shape(false, &texture, &srv_2d, 2), "ResourceMinLODClamp");
        let mut srv_array = view;
        srv_array[1] = 5;
        let mut array_clamp = srv_array;
        array_clamp[9] = 7;
        assert_ne!(shape(false, &texture, &array_clamp, 2), shape(false, &texture, &srv_array, 2));
        // Unordered views: a 1D one reads word 2 alone; a 2D one words 2, 3.
        let uav_1d: [u32; 16] = [28, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0x4980_0000, 0xd, 0, 0, 0, 0];
        let mut uav_1d_dirty = uav_1d;
        uav_1d_dirty[3..10].fill(0x5555);
        assert_eq!(shape(true, &texture, &uav_1d_dirty, 2), shape(true, &texture, &uav_1d, 2));
        let mut uav_1d_mip = uav_1d;
        uav_1d_mip[2] = 2;
        assert_ne!(shape(true, &texture, &uav_1d_mip, 2), shape(true, &texture, &uav_1d, 2), "MipSlice");
        let uav_2d: [u32; 16] = [28, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0x4980_0000, 0xd, 0, 0, 0, 0];
        let mut uav_2d_dirty = uav_2d;
        uav_2d_dirty[4..10].fill(0x4444);
        assert_eq!(shape(true, &texture, &uav_2d_dirty, 2), shape(true, &texture, &uav_2d, 2));
        let mut uav_2d_plane = uav_2d;
        uav_2d_plane[3] = 0;
        assert_ne!(shape(true, &texture, &uav_2d_plane, 2), shape(true, &texture, &uav_2d, 2), "PlaneSlice");
        // The address is the view's, at every level.
        assert_eq!(shape_of_as(false, &dirty_buffer, &dirty_view, 2).1, 0xd_4980_0000);
    }

    /// Constant buffer views are named whole in their records: any address
    /// a program can have, any size below 16 KiB, multiples of 256 bytes up
    /// to 4 MiB; what does not fit says so (the fork's test).
    #[test]
    fn constant_views_fit_their_records() {
        let top = (1u64 << CONSTANT_ADDRESS_BITS) - 1;
        for address in [0u64, 0x100, 0x2602_0000, 0xd_6b60_0000, 0x7ffd_a34f_0000, top] {
            for size in [0u32, 1, 255, 256, 4000, (1 << 14) - 1, 1 << 14, 65536, (1 << 22) - 256] {
                let [i, generation] = constant_words(address, size).expect("fits");
                assert_eq!(kind(generation), CONSTANT);
                assert!(current(i, generation));
                assert_eq!(view_of(i, generation), Some(View::Constant(address, size)), "{address:#x} {size}");
            }
        }
        assert_eq!(constant_words(top + 1, 256), None, "an address past 47 bits");
        assert_eq!(constant_words(0x1000, (1 << 14) + 1), None, "16 KiB or more, no multiple of 256");
        assert_eq!(constant_words(0x1000, 1 << 22), None, "4 MiB");
        // Different views never share their words.
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1000, 512));
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1100, 256));
        assert_ne!(constant_words(0x1000, 1 << 14), constant_words(0x1000, 64));
    }

    /// Placed views are named whole only with `=all`; one shape stands for
    /// the views alike at any address below 1 TiB, unordered ones are
    /// another; memory past 1 TiB is a table entry.
    #[test]
    fn placed_views_share_a_shape() {
        // (Padding 0, as `VICTORY_VIEW_SHAPE_PADDING=1` reads it back: the test holds with it or without.)
        let mut resource: [u32; 14] = std::array::from_fn(|k| 0x5ee1_0000 + k as u32);
        (resource[1], resource[13]) = (0, 0);
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a71_0000 + k as u32);
        desc[3] = 0;
        desc[12..16].fill(0);
        // (An address of title memory: the made-up word 11 had bit 62, a mip handle's.)
        (desc[10], desc[11]) = (0x4940_0000, 0xd);
        let view = |unordered, desc: [u32; 16]| View::Placed(unordered, resource, desc);
        assert_eq!(words(&view(false, desc), false), None, "not without =all");
        let mut seen = None;
        for n in 0..1000u64 {
            let address = 0xd_4940_0000 + n * 0x1_0000;
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            let [i, generation] = words(&view(false, desc), true).expect("fits");
            assert_eq!(kind(generation), PLACED);
            assert!(current(i, generation));
            assert_eq!(view_of(i, generation), Some(view(false, desc)));
            let shape = payload(i, generation) >> PLACED_ADDRESS_BITS;
            assert_eq!(*seen.get_or_insert(shape), shape, "one shape");
        }
        let [i, generation] = words(&view(true, desc), true).expect("fits");
        assert_ne!(payload(i, generation) >> PLACED_ADDRESS_BITS, seen.unwrap(), "unordered: another shape");
        assert_eq!(view_of(i, generation), Some(view(true, desc)));
        (desc[10], desc[11]) = (0, 0x100);
        assert_eq!(words(&view(false, desc), true), None, "past 1 TiB");
    }

    /// mac (`VICTORY_FAST_KEYS=1`): the quick lookup (the thread's last
    /// shape, then the hash map) gives every shape the number the tree
    /// gives, whichever way it was first numbered, from any thread.
    #[test]
    fn quick_shape_lookups_agree_with_the_tree() {
        let shape = |n: u32, unordered| (unordered, std::array::from_fn(|k| 0x5ee3_0000 + n + k as u32), [n; 14]);
        let mut numbers = Vec::new();
        for n in 0..300 {
            // Numbered one way, then looked up the other, twice (the
            // second quick lookup is the cache's).
            let fast_first = n % 2 == 0;
            let at = shape_number_in(shape(n, n % 3 == 0), fast_first).expect("room");
            for _ in 0..2 {
                assert_eq!(shape_number_in(shape(n, n % 3 == 0), !fast_first), Some(at));
                assert_eq!(shape_number_in(shape(n, n % 3 == 0), true), Some(at));
            }
            numbers.push(at);
        }
        let mut sorted = numbers.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), numbers.len(), "every shape its own number");
        // Another thread, whose cache holds nothing yet, finds them too.
        let again = std::thread::spawn(move || {
            (0..300).map(|n| shape_number_in(shape(n, n % 3 == 0), true).unwrap()).collect::<Vec<_>>()
        })
        .join()
        .unwrap();
        assert_eq!(again, numbers);
        // A shape after a cached one is not taken for it.
        assert_eq!(shape_number_in(shape(7, false), true), shape_number_in(shape(7, false), false));
        assert_ne!(shape_number_in(shape(7, false), true), shape_number_in(shape(7, true), true));
    }

    #[test]
    fn published_shapes_stay_readable_during_page_growth() {
        let (send, recv) = std::sync::mpsc::sync_channel(16);
        let writer = std::thread::spawn(move || {
            for n in 0..=SHAPES_PER_PAGE as u32 {
                let shape = (n % 3 == 0, [0x51dd_0000 + n; 14], [n; 14]);
                let at = shape_number_in(shape, n % 2 == 0).unwrap();
                send.send((at as usize, shape)).unwrap();
            }
        });
        let mut first = None;
        for (at, shape) in recv {
            assert_eq!(shape_at(at), Some(&shape));
            let (old, expected) = *first.get_or_insert((at, shape));
            assert_eq!(shape_at(old), Some(&expected));
            let [i, generation] = kind_words(PLACED, (at as u64) << PLACED_ADDRESS_BITS);
            assert!(current(i, generation));
            assert!(matches!(view_of(i, generation), Some(View::Placed(u, r, _)) if (u, r) == (shape.0, shape.1)));
        }
        writer.join().unwrap();
        assert!(shape_at(SHAPES).is_none());
    }

    /// Other views are never named whole, and a table record's words read
    /// as no inline kind.
    #[test]
    fn other_views_stay_entries() {
        assert_eq!(words(&View::Shader(0x1000, None), true), None);
        assert_eq!(words(&View::Sampler([1; 13]), true), None);
        assert_eq!(kind(GENERATIONS), 0);
        assert!(!current(5, 1));
        assert_eq!(view_of(5, 1), None);
    }
}
