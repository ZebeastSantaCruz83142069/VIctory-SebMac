//! mac: conservative rasterization for the draws of pulled mesh programs
//! (`Options::mesh_pull`): a vertex program that draws, for each triangle of
//! the title's, a four-sided area that holds the centres of all the pixels the
//! title's touches. Apple GPUs have no conservative rasterization. The title
//! asks for it where it draws overhead wires, which are thinner than a pixel:
//! it leaves their thinness to the pixel program, which drops pixels by an
//! opacity, so a wire whose missed pixels are missing besides falls apart into
//! dashes.
//!
//! A pixel is touched where its square reaches the triangle. Its centre then
//! lies within the triangle's three sides, each moved out by how far the
//! square reaches along the side's normal. Beyond a sharp corner those meet
//! only far away, so the fourth side is a cut across the sharpest one, as far
//! out as the square reaches there ([`enclose`]). What else lies within the
//! four is right beside the corners: the exact area has up to three sides more
//! there. (Clip distances of all seven lines cover it exactly, but the GPU then
//! clips triangle by triangle: 130 ns each on an M1 Max where these take 9 and
//! the title's own 6, up to 20 ms a frame where wires hang close by.)
//!
//! At a centre outside the triangle the pixel program gets what the console's
//! rasterizer gives it: the values of the triangle's own plane there. So the
//! corners drawn are points of that plane, with the attributes it has there,
//! and what the hardware interpolates between them is the same.
//!
//! A sliver seen along its edge has a plane that may pass the horizon within a
//! pixel of it, where its values mean nothing: over such a one its own values
//! are stretched, from its sides to those of the box around its pixels. A
//! triangle that reaches behind the camera and one without an area are drawn as
//! they are: by their pixels' centres, as every triangle was before.

use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::container::SigElement;
use super::root::{Param, ParamKind, RootLayout, Visibility};
use super::shader::{PULL_INDEX_BYTES, PULL_RECORD, PULL_RING, ROOT_CBV_SPACE, Shader, USER_DATA_SPACE};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

/// The root signature [`touched_vertex`]'s program binds by, as the bridge
/// lays its 32 bytes out (`metal-bridge.sh` `PULL_DRAW`): the address of the
/// scratch ring, which is all that the plain vertex program takes, that of the
/// draw's record, then half the viewport's width and height in pixels, as
/// floats, and nothing twice.
pub fn touched_root() -> RootLayout {
    let srv = |slot: u8| Param {
        kind: ParamKind::Srv,
        register: u32::from(slot),
        space: ROOT_CBV_SPACE,
        visibility: Visibility::Vertex,
    };
    let viewport = Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: USER_DATA_SPACE, visibility: Visibility::Vertex };
    RootLayout { params: vec![srv(PULL_RING), srv(PULL_RECORD), viewport], samplers: Vec::new(), flags: RootLayout::flags_for(false) }
}

/// The dword of a pulled draw's record that says where its indices are in the
/// ring, in bytes.
const RECORD_INDICES: u32 = 1;

/// Up to how high, in pixels, a triangle with two sharp corners is enclosed:
/// by the box around it, which on a higher one would cover too much. (Such a
/// one is drawn as it is. The strips that wires are made of have none.)
const FLAT: f32 = 1.0;

/// Arithmetic for [`enclose`]: of numbers in the tests, of shader values in
/// the program.
trait Ops {
    type F: Copy;
    type B: Copy;
    fn num(&mut self, v: f32) -> Self::F;
    fn add(&mut self, a: Self::F, b: Self::F) -> Self::F;
    fn sub(&mut self, a: Self::F, b: Self::F) -> Self::F;
    fn mul(&mut self, a: Self::F, b: Self::F) -> Self::F;
    fn div(&mut self, a: Self::F, b: Self::F) -> Self::F;
    fn abs(&mut self, a: Self::F) -> Self::F;
    fn sqrt(&mut self, a: Self::F) -> Self::F;
    fn min(&mut self, a: Self::F, b: Self::F) -> Self::F;
    /// `a > b`; false where either is not a number.
    fn above(&mut self, a: Self::F, b: Self::F) -> Self::B;
    fn both(&mut self, a: Self::B, b: Self::B) -> Self::B;
    fn either(&mut self, a: Self::B, b: Self::B) -> Self::B;
    fn differ(&mut self, a: Self::B, b: Self::B) -> Self::B;
    fn pick(&mut self, c: Self::B, yes: Self::F, no: Self::F) -> Self::F;

    /// `a * b + c * d`.
    fn dot(&mut self, a: Self::F, b: Self::F, c: Self::F, d: Self::F) -> Self::F {
        let x = self.mul(a, b);
        let y = self.mul(c, d);
        self.add(x, y)
    }

    /// How far a pixel's square reaches from its centre along `(x, y)`.
    fn reach(&mut self, x: Self::F, y: Self::F) -> Self::F {
        let (x, y) = (self.abs(x), self.abs(y));
        let sum = self.add(x, y);
        let half = self.num(0.5);
        self.mul(sum, half)
    }
}

/// One corner of the area drawn for a triangle of the title's.
struct Corner<F, B> {
    /// Whether the title's triangle is enclosed. Else it is to be drawn as it
    /// is.
    enclosed: B,
    /// Whether its values are those of the triangle's plane; else they are
    /// stretched.
    #[cfg_attr(not(test), allow(dead_code))]
    extended: B,
    /// The corner as a sum of the title's three corners (the weights' sum is
    /// one): of their clip-space positions and of their attributes alike.
    weights: [F; 3],
    /// Its clip-space x, y and w.
    at: [F; 3],
}

/// Corner 0 to 3 of the strip of two triangles drawn for the one with the
/// clip-space corners `p`, in a viewport of twice `half` pixels: `odd` and
/// `upper` are the two bits of its number.
fn enclose<O: Ops>(o: &mut O, p: [[O::F; 4]; 3], half: [O::F; 2], odd: O::B, upper: O::B) -> Corner<O::F, O::B> {
    let (zero, one) = (o.num(0.0), o.num(1.0));
    let behind = o.num(1.0e-6);
    let ahead = p.map(|c| o.above(c[3], behind));
    // The corners in pixels from the viewport's middle, y up, and 1 / w, which
    // is linear on the screen.
    let depth = p.map(|c| o.div(one, c[3]));
    let mut screen = [[zero; 3]; 2];
    for (axis, s) in screen.iter_mut().enumerate() {
        for k in 0..3 {
            let v = o.mul(p[k][axis], depth[k]);
            s[k] = o.mul(v, half[axis]);
        }
    }
    // The longest side becomes the one from A to B, in the title's order.
    let mut length = |i: usize, j: usize| {
        let (x, y) = (o.sub(screen[0][j], screen[0][i]), o.sub(screen[1][j], screen[1][i]));
        o.dot(x, x, y, y)
    };
    let (d01, d12, d20) = (length(0, 1), length(1, 2), length(2, 0));
    let (x, y) = (o.above(d12, d01), o.above(d12, d20));
    let from1 = o.both(x, y);
    let from2 = o.above(d20, d01);
    let mut turned = |v: [O::F; 3]| -> [O::F; 3] {
        [0, 1, 2].map(|k| {
            let x = o.pick(from2, v[(k + 2) % 3], v[k]);
            o.pick(from1, v[(k + 1) % 3], x)
        })
    };
    let ([ax, bx, cx], [ay, by, cy], [ad, bd, cd]) = (turned(screen[0]), turned(screen[1]), turned(depth));
    // A frame of its own: `u` along AB, `v` across it towards C, which is
    // `rise` away from the side, `foot` along it.
    let (ux, uy) = (o.sub(bx, ax), o.sub(by, ay));
    let long = o.dot(ux, ux, uy, uy);
    let long = o.sqrt(long);
    let (ux, uy) = (o.div(ux, long), o.div(uy, long));
    let (ox, oy) = (o.sub(cx, ax), o.sub(cy, ay));
    let left = o.sub(zero, uy);
    let across = o.dot(left, ox, ux, oy);
    let right = o.above(zero, across);
    let minus = o.sub(zero, one);
    let side = o.pick(right, minus, one);
    let (vx, vy) = (o.mul(left, side), o.mul(ux, side));
    let rise = o.abs(across);
    let foot = o.dot(ux, ox, uy, oy);
    let foot_part = o.div(foot, long);
    // How 1 / w changes along AB, and across it from the side to C's height.
    let d_long = o.sub(bd, ad);
    let d_rise = o.sub(cd, ad);
    let skew = o.mul(d_long, foot_part);
    let d_rise = o.sub(d_rise, skew);
    // The sharper of A and B is the tip, the other one the end: C's foot is
    // `broad` from the tip and `short` from the end. From here a place is how
    // far along AB from the tip it is, and how far across.
    let past = o.sub(long, foot);
    let from_b = o.above(past, foot);
    let (broad, short) = (o.pick(from_b, past, foot), o.pick(from_b, foot, past));
    let turn = o.pick(from_b, minus, one);
    let (sx, sy) = (o.mul(ux, turn), o.mul(uy, turn));
    // How far a pixel's square reaches along AB, which is how far it reaches
    // across too; and across the sides from the tip to C (`slope`) and from C
    // to the end (`close`), those two times the side's length.
    let reach = o.reach(ux, uy);
    let fall = o.sub(zero, rise);
    let (x, y) = (o.dot(vx, broad, sx, fall), o.dot(vy, broad, sy, fall));
    let slope = o.reach(x, y);
    let (x, y) = (o.dot(vx, short, sx, rise), o.dot(vy, short, sy, rise));
    let close = o.reach(x, y);
    // Where the four sides meet: AB's and the cut, AB's and the end's, the
    // end's and the slope (beside C, where the triangle is never sharp), the
    // slope and the cut. With a sharp end the box around it all.
    let flat = o.above(short, rise);
    let near = o.sub(zero, reach);
    let (far, top) = (o.add(long, reach), o.add(rise, reach));
    let x = o.mul(short, reach);
    let x = o.add(close, x);
    let x = o.div(x, rise);
    let end_low = o.add(long, x);
    let (x, y) = (o.mul(broad, close), o.mul(short, slope));
    let (x, y) = (o.sub(x, y), o.mul(long, rise));
    let x = o.div(x, y);
    let end_high = o.add(broad, x);
    let x = o.add(close, slope);
    let x = o.div(x, long);
    let peak = o.add(rise, x);
    let x = o.mul(rise, reach);
    let x = o.sub(slope, x);
    let tip_high = o.div(x, broad);
    let (end_low, end_high) = (o.pick(flat, far, end_low), o.pick(flat, far, end_high));
    let (peak, tip_high) = (o.pick(flat, top, peak), o.pick(flat, top, tip_high));
    // A place as parts of the triangle's length and height, the first from A:
    // its own, and stretched over the box.
    let twice = o.add(reach, reach);
    let (whole_long, whole_rise) = (o.add(long, twice), o.add(rise, twice));
    let mut from_a = |s: O::F| {
        let x = o.sub(long, s);
        o.pick(from_b, x, s)
    };
    let around = [[near, near], [end_low, near], [end_high, peak], [near, tip_high]].map(|[s, n]| [from_a(s), n]);
    let own_parts = |o: &mut O, [t, n]: [O::F; 2]| [o.div(t, long), o.div(n, rise)];
    let stretched_parts = |o: &mut O, [t, n]: [O::F; 2]| {
        let (t, n) = (o.add(t, reach), o.add(n, reach));
        [o.div(t, whole_long), o.div(n, whole_rise)]
    };
    let depth_at = |o: &mut O, [t, n]: [O::F; 2]| {
        let d = o.dot(d_long, t, d_rise, n);
        o.add(ad, d)
    };
    // Whether all of it is this side of the horizon, by its own parts and
    // stretched: where 1 / w is least is one of the four corners.
    let mut lows = [zero; 2];
    for (k, &place) in around.iter().enumerate() {
        let (own, stretched) = (own_parts(o, place), stretched_parts(o, place));
        for (low, parts) in lows.iter_mut().zip([own, stretched]) {
            let d = depth_at(o, parts);
            *low = if k == 0 { d } else { o.min(*low, d) };
        }
    }
    let x = o.min(ad, bd);
    let least = o.min(x, cd);
    let sixteenth = o.num(1.0 / 16.0);
    let least = o.mul(least, sixteenth);
    let (extended, stretched) = (o.above(lows[0], least), o.above(lows[1], least));
    // Whether it can be: before the camera, with an area (that of a sliver a
    // thousandth of a pixel high counts), not so long that its numbers say
    // nothing of a pixel, and this side of the horizon.
    let (small, longest, flattest) = (o.num(1.0 / 16384.0), o.num(65536.0), o.num(FLAT));
    let area = o.mul(long, rise);
    let highest = o.pick(flat, flattest, longest);
    let conditions = [
        ahead[1],
        ahead[2],
        o.either(extended, stretched),
        o.above(area, small),
        o.above(longest, long),
        o.above(highest, rise),
    ];
    let enclosed = conditions.into_iter().fold(ahead[0], |a, b| o.both(a, b));
    // The strip goes 0, 1, 3, 2 around the four, and the other way round from
    // B: its two triangles turn as the title's does.
    let x = o.differ(odd, upper);
    let swap = o.both(from_b, x);
    let (at_end, high) = (o.differ(odd, swap), o.differ(upper, swap));
    let [t, n] = [0, 1].map(|axis| {
        let low = o.pick(at_end, around[1][axis], around[0][axis]);
        let up = o.pick(at_end, around[2][axis], around[3][axis]);
        o.pick(high, up, low)
    });
    // The corner's place on the screen, its w and its weights.
    let (own, stretched) = (own_parts(o, [t, n]), stretched_parts(o, [t, n]));
    let [t_part, n_part] = [0, 1].map(|k| o.pick(extended, own[k], stretched[k]));
    let d = depth_at(o, [t_part, n_part]);
    let w = o.div(one, d);
    let (x, y) = (o.dot(ux, t, vx, n), o.dot(uy, t, vy, n));
    let (x, y) = (o.add(ax, x), o.add(ay, y));
    let (clip_x, clip_y) = (o.div(x, half[0]), o.div(y, half[1]));
    let at = [o.mul(clip_x, w), o.mul(clip_y, w), w];
    let of_c = n_part;
    let skew = o.mul(foot_part, of_c);
    let of_b = o.sub(t_part, skew);
    let of_a = o.sub(one, of_b);
    let of_a = o.sub(of_a, of_c);
    let mut weight = |part: O::F, depth: O::F| {
        let x = o.mul(part, depth);
        o.mul(x, w)
    };
    let v = [weight(of_a, ad), weight(of_b, bd), weight(of_c, cd)];
    // (Back from A, B, C to the title's corners.)
    let weights = [0, 1, 2].map(|k| {
        let x = o.pick(from2, v[(k + 1) % 3], v[k]);
        o.pick(from1, v[(k + 2) % 3], x)
    });
    Corner { enclosed, extended, weights, at }
}

/// [`Ops`] of a program's values, in its one block.
struct Program<'a> {
    s: &'a mut Shader,
    b: usize,
}

impl Program<'_> {
    fn unary(&mut self, op: u32, a: V) -> V {
        self.s.op(self.b, "unary.f32", Attr::ReadNone, self.s.t.f32, op, &[a])
    }
    fn binary(&mut self, op: u32, a: V, b: V) -> V {
        self.s.op(self.b, "binary.f32", Attr::ReadNone, self.s.t.f32, op, &[a, b])
    }
}

impl Ops for Program<'_> {
    type F = V;
    type B = V;
    fn num(&mut self, v: f32) -> V {
        self.s.m.f32(v.to_bits())
    }
    fn add(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::Add, a, b)
    }
    fn sub(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::Sub, a, b)
    }
    fn mul(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::Mul, a, b)
    }
    fn div(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::SDiv, a, b)
    }
    fn abs(&mut self, a: V) -> V {
        self.unary(6, a)
    }
    fn sqrt(&mut self, a: V) -> V {
        self.unary(24, a)
    }
    fn min(&mut self, a: V, b: V) -> V {
        self.binary(36, a, b)
    }
    fn above(&mut self, a: V, b: V) -> V {
        self.s.m.cmp(self.b, pred::OGT, a, b)
    }
    fn both(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::And, a, b)
    }
    fn either(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::Or, a, b)
    }
    fn differ(&mut self, a: V, b: V) -> V {
        self.s.m.bin(self.b, Bin::Xor, a, b)
    }
    fn pick(&mut self, c: V, yes: V, no: V) -> V {
        self.s.m.select(self.b, c, yes, no)
    }
}

/// Whether the title's pixel program in `container` reads where a pixel is in
/// its triangle by itself, and not only to interpolate, which the host does
/// for it. (Its translation has the barycentrics among its inputs wherever the
/// console loads them, so that does not say.) A program that cannot be read
/// counts as one that does.
pub fn reads_barycentrics(container: &[u8]) -> bool {
    super::prepare_for(container, false, super::Strips::default(), false, false, None)
        .map_or(true, |p| p.io.reads_barycentrics(&p.p, p.native.wave64))
}

/// `SV_Barycentrics` among the semantic kinds.
const BARYCENTRICS: u8 = 28;

/// How the pixel program `ps` (a container) reads its inputs: (semantic kind,
/// first row, first column, columns, DXIL interpolation mode) of each input
/// with a register, from its pipeline state validation; `None` where that
/// cannot be read.
pub(super) fn read_inputs(ps: &[u8]) -> Option<Vec<(u8, u8, u8, u8, u8)>> {
    let c = Container::parse(ps).ok()?;
    let d = c.part(FourCC::PSV0)?.data;
    let word = |at: usize| Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?) as usize);
    // The runtime info, the resources, the strings and the indices, each after
    // its size, then the elements: the inputs first.
    let info = word(0)?;
    let inputs = usize::from(*d.get(4 + 28).filter(|_| info > 28)?);
    let mut at = 4 + info;
    let resources = word(at)?;
    at += 4;
    if resources > 0 {
        at += 4 + resources * word(at)?;
    }
    at += 4 + word(at)?;
    at += 4 + 4 * word(at)?;
    if inputs == 0 {
        return Some(Vec::new());
    }
    let size = word(at)?;
    at += 4;
    (0..inputs)
        .map(|i| {
            let e = d.get(at + i * size..at + (i + 1) * size)?;
            let (row, cols) = (*e.get(9)?, *e.get(10)?);
            Some((*e.get(11)?, row, cols >> 4 & 3, cols & 15, *e.get(13)?))
        })
        .collect()
}

/// The vertex program that stands in for `vertex`, the one that comes with a
/// pulled mesh program ([`super::pull_parts`]), in draws whose rasterizer
/// state is conservative, before the pixel program `pixel`. It draws without
/// indices, an instance a primitive, each a strip of four vertices: the
/// primitive's three indices are in the ring where the draw's record says. It
/// binds by [`touched_root`]. An error for a program with clip distances of
/// its own, which no draw of these has had, and for a pixel program that reads
/// where it is in its triangle, which is another one here: `barycentrics` says
/// that the title's does ([`reads_barycentrics`]).
pub fn touched_vertex(vertex: &[u8], pixel: Option<&[u8]>, barycentrics: bool) -> Result<Vec<u8>, ShaderError> {
    let c = Container::parse(vertex)?;
    let part = c.part(FourCC::OSG1).ok_or(ShaderError::Malformed("a vertex program without outputs"))?;
    let mut elements = super::signature(part.data)?;
    elements.retain(|e| e.row.is_some());
    for e in &mut elements {
        e.usage = (1 << e.cols) - 1;
    }
    if elements.iter().any(|e| !matches!(e.kind, 0 | 3)) {
        return Err(ShaderError::Unsupported { offset: 0, what: "conservative rasterization of a program with clip distances" });
    }
    let position = elements
        .iter()
        .position(|e| e.kind == 3 && e.cols == 4 && e.comp == 9)
        .ok_or(ShaderError::Malformed("a vertex program without a whole position"))?;
    // What the pixel program reads flat it gets from a triangle's first
    // corner. So every corner has what the title's first one has.
    let inputs = match pixel {
        Some(ps) => read_inputs(ps).ok_or(ShaderError::Malformed("a pixel program without its inputs"))?,
        None => Vec::new(),
    };
    if barycentrics && inputs.iter().any(|i| i.0 == BARYCENTRICS) {
        return Err(ShaderError::Unsupported { offset: 0, what: "conservative rasterization for a pixel program that reads barycentrics" });
    }
    let flat = |e: &SigElement| {
        inputs.iter().any(|&(kind, row, col, cols, mode)| {
            kind == 0 && mode == 1 && Some(u32::from(row)) == e.row && col < e.col + e.cols && e.col < col + cols
        })
    };
    let (places, stride) = super::lower::mesh::pull_layout(&elements);
    let mut s = Shader::new(false);
    for (row, name, kind) in [(0, "SV_VertexID", 1), (1, "SV_InstanceID", 2)] {
        s.inputs.push(SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 5,
            interp: 0,
            row: Some(row),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
    }
    let b = s.entry;
    let (f32t, i32t, void) = (s.t.f32, s.t.i32, s.t.void);
    let undef = s.m.undef(i32t);
    let (zero, one, two) = (s.m.i32(0), s.m.i32(1), s.m.i32(2));
    let (ring, record) = (s.root_srv_handle(PULL_RING), s.root_srv_handle(PULL_RECORD));
    // `cols` dwords of `buffer` from byte `at`, as floats or integers.
    let load = |s: &mut Shader, buffer: V, at: V, cols: u8, float: bool| -> Vec<V> {
        let (name, ret) = if float { ("rawBufferLoad.f32", s.t.res_ret) } else { ("rawBufferLoad.i32", s.t.res_ret_i32) };
        let (mask, align) = (s.m.i8((1 << cols) - 1), s.m.i32(4));
        let loaded = s.op(b, name, Attr::ReadOnly, ret, 139, &[buffer, at, undef, mask, align]);
        (0..cols).map(|c| s.m.extract(b, loaded, u32::from(c))).collect()
    };
    // The corner, by the two bits of the vertex's number, and the primitive,
    // the instance's. (The draw's first ones are 0.)
    let [vertex, primitive] = [zero, one].map(|input| {
        let args = [input, zero, s.m.i8(0), undef];
        s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &args)
    });
    let low = s.m.bin(b, Bin::And, vertex, one);
    let (odd, upper) = (s.m.cmp(b, pred::NE, low, zero), s.m.cmp(b, pred::IUGE, vertex, two));
    // The primitive's indices, and where its vertices start.
    let at = s.m.i32(4 * RECORD_INDICES);
    let indices_at = load(&mut s, record, at, 1, false)[0];
    let bytes = s.m.i32(PULL_INDEX_BYTES);
    let at = s.m.bin(b, Bin::Mul, primitive, bytes);
    let at = s.m.bin(b, Bin::Add, indices_at, at);
    let indices = load(&mut s, ring, at, 3, false);
    let bytes = s.m.i32(stride);
    let starts = [0, 1, 2].map(|k| s.m.bin(b, Bin::Mul, indices[k], bytes));
    let element = |s: &mut Shader, start: V, e: &SigElement, place: u32| {
        let place = s.m.i32(place);
        let at = s.m.bin(b, Bin::Add, start, place);
        load(s, ring, at, e.cols, e.comp == 9)
    };
    let place = |id: usize| places[id].expect("a register");
    let corners = starts.map(|start| -> [V; 4] {
        element(&mut s, start, &elements[position], place(position)).try_into().expect("four columns")
    });
    // Half the viewport.
    s.user_data = 2;
    let table = s.user_data_handle();
    let row = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[table, zero]);
    let half = [0, 1].map(|c| {
        let bits = s.m.extract(b, row, c);
        s.m.cast(b, Cast::Bitcast, bits, f32t)
    });
    let drawn = enclose(&mut Program { s: &mut s, b }, corners, half, odd, upper);
    // The title's own triangle as a strip: its last corner twice.
    let own = |o: &mut Program, v: [V; 3]| {
        let x = o.pick(odd, v[1], v[0]);
        o.pick(upper, v[2], x)
    };
    // A value of the title's three corners, at the corner drawn: as the change
    // from the first, so that one they share stays as it is.
    let at_corner = |s: &mut Shader, v: [V; 3]| {
        let o = &mut Program { s, b };
        let (x, y) = (o.sub(v[1], v[0]), o.sub(v[2], v[0]));
        let change = o.dot(x, drawn.weights[1], y, drawn.weights[2]);
        let blended = o.add(v[0], change);
        let plain = own(o, v);
        o.pick(drawn.enclosed, blended, plain)
    };
    // Every value first, then the stores, side by side (`Lower::export` has
    // why).
    let mut values: Vec<Vec<V>> = Vec::with_capacity(elements.len());
    for (id, e) in elements.iter().enumerate() {
        values.push(if id == position {
            let z = at_corner(&mut s, corners.map(|c| c[2]));
            let o = &mut Program { s: &mut s, b };
            let mut place = |axis: usize, drawn_at: V| {
                let plain = own(o, corners.map(|c| c[axis]));
                o.pick(drawn.enclosed, drawn_at, plain)
            };
            vec![place(0, drawn.at[0]), place(1, drawn.at[1]), z, place(3, drawn.at[2])]
        } else if e.comp != 9 || flat(e) {
            element(&mut s, starts[0], e, place(id))
        } else {
            let of = starts.map(|start| element(&mut s, start, e, place(id)));
            (0..usize::from(e.cols)).map(|c| at_corner(&mut s, [of[0][c], of[1][c], of[2][c]])).collect()
        });
    }
    for (id, (e, v)) in elements.iter().zip(&values).enumerate() {
        let name = if e.comp == 9 { "storeOutput.f32" } else { "storeOutput.i32" };
        for (c, &x) in v.iter().enumerate() {
            let args = [s.m.i32(id as u32), zero, s.m.i8(c as u8), x];
            s.op(b, name, Attr::NoUnwind, void, 5, &args);
        }
    }
    s.outputs = elements;
    s.m.terminate(b, Term::Ret);
    Ok(s.finish())
}

/// What the tests here and on the GPU compare with: the pixels a triangle
/// touches by the shapes themselves, and a plane's values in doubles.
#[cfg(any(test, feature = "test-programs"))]
pub mod reference {
    use super::{Corner, Ops, enclose};

    /// [`Ops`] of plain numbers.
    struct Plain;

    impl Ops for Plain {
        type F = f32;
        type B = bool;
        fn num(&mut self, v: f32) -> f32 {
            v
        }
        fn add(&mut self, a: f32, b: f32) -> f32 {
            a + b
        }
        fn sub(&mut self, a: f32, b: f32) -> f32 {
            a - b
        }
        fn mul(&mut self, a: f32, b: f32) -> f32 {
            a * b
        }
        fn div(&mut self, a: f32, b: f32) -> f32 {
            a / b
        }
        fn abs(&mut self, a: f32) -> f32 {
            a.abs()
        }
        fn sqrt(&mut self, a: f32) -> f32 {
            a.sqrt()
        }
        fn min(&mut self, a: f32, b: f32) -> f32 {
            a.min(b)
        }
        fn above(&mut self, a: f32, b: f32) -> bool {
            a > b
        }
        fn both(&mut self, a: bool, b: bool) -> bool {
            a && b
        }
        fn either(&mut self, a: bool, b: bool) -> bool {
            a || b
        }
        fn differ(&mut self, a: bool, b: bool) -> bool {
            a != b
        }
        fn pick(&mut self, c: bool, yes: f32, no: f32) -> f32 {
            if c { yes } else { no }
        }
    }

    /// The viewport, in pixels.
    pub const WIDTH: usize = 48;
    pub const HEIGHT: usize = 32;

    /// The four corners of the strip drawn for `p`.
    pub(super) fn drawn(p: [[f32; 4]; 3]) -> [Corner<f32, bool>; 4] {
        [(false, false), (true, false), (false, true), (true, true)]
            .map(|(odd, upper)| enclose(&mut Plain, p, [WIDTH as f32 / 2.0, HEIGHT as f32 / 2.0], odd, upper))
    }

    /// How far inside the area drawn for the triangle with the clip-space
    /// corners `p` the place `at` is, in pixels; below zero outside.
    pub fn within(p: [[f32; 4]; 3], at: [f64; 2]) -> f64 {
        let d = drawn(p);
        let around = [0, 1, 3, 2].map(|k| pixels(d[k].at[0], d[k].at[1], d[k].at[2]));
        let turning = area([around[0], around[1], around[2]]).signum();
        (0..4)
            .map(|k| {
                let (a, b) = (around[k], around[(k + 1) % 4]);
                turning * area([a, b, at]) / (b[0] - a[0]).hypot(b[1] - a[1])
            })
            .fold(f64::MAX, f64::min)
    }

    /// How the triangle with the clip-space corners `p` is drawn: enclosed with
    /// the values of its plane (`Some(true)`), enclosed with its own values
    /// stretched, or as it is.
    pub fn how(p: [[f32; 4]; 3]) -> Option<bool> {
        let first = &drawn(p)[0];
        first.enclosed.then_some(first.extended)
    }

    /// The centre of pixel (`x`, `y`), counted from the viewport's upper left,
    /// in pixels from its middle, y up.
    pub fn centre(x: usize, y: usize) -> [f64; 2] {
        [x as f64 + 0.5 - WIDTH as f64 / 2.0, HEIGHT as f64 / 2.0 - (y as f64 + 0.5)]
    }

    /// Clip-space corners' places in pixels from the viewport's middle, y up.
    pub fn places(p: [[f32; 4]; 3]) -> [[f64; 2]; 3] {
        p.map(|c| pixels(c[0], c[1], c[3]))
    }

    /// At `at`, what the plane of the triangle with the clip-space corners `p`
    /// has of an attribute with the values `v` at them, and of the depth.
    pub fn plane(p: [[f32; 4]; 3], v: [f32; 3], at: [f64; 2]) -> [f64; 2] {
        let own = places(p);
        let whole = area(own);
        let part = [0, 1, 2].map(|k| {
            let mut t = own;
            t[k] = at;
            area(t) / whole / f64::from(p[k][3])
        });
        let of = |v: [f32; 3]| (0..3).map(|k| part[k] * f64::from(v[k])).sum::<f64>();
        [of(v) / of([1.0; 3]), of(p.map(|c| c[2]))]
    }

    /// Clip-space x, y, w to pixels from the viewport's middle, y up.
    pub(super) fn pixels(x: f32, y: f32, w: f32) -> [f64; 2] {
        [f64::from(x) / f64::from(w) * (WIDTH as f64 / 2.0), f64::from(y) / f64::from(w) * (HEIGHT as f64 / 2.0)]
    }

    pub(super) fn area(t: [[f64; 2]; 3]) -> f64 {
        (t[1][0] - t[0][0]) * (t[2][1] - t[0][1]) - (t[1][1] - t[0][1]) * (t[2][0] - t[0][0])
    }

    /// How deep the square of half-width a half around `at` reaches into
    /// triangle `t` (below zero: how far it stays away), by the separating
    /// axes of the two: the square's sides' and the triangle's.
    pub fn reaches(t: [[f64; 2]; 3], at: [f64; 2]) -> f64 {
        let mut axes = vec![[1.0, 0.0], [0.0, 1.0]];
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            let (x, y) = (b[0] - a[0], b[1] - a[1]);
            let size = x.hypot(y);
            axes.push([-y / size, x / size]);
        }
        axes.into_iter()
            .map(|n| {
                let along = |p: [f64; 2]| p[0] * n[0] + p[1] * n[1];
                let of = t.map(along);
                let (low, high) = (of.iter().copied().fold(f64::MAX, f64::min), of.iter().copied().fold(f64::MIN, f64::max));
                let (centre, half) = (along(at), 0.5 * (n[0].abs() + n[1].abs()));
                (high - (centre - half)).min((centre + half) - low)
            })
            .fold(f64::MAX, f64::min)
    }

    pub struct Random(pub u64);

    impl Random {
        /// From 0 up to 1.
        pub fn part(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
        pub fn between(&mut self, low: f32, high: f32) -> f32 {
            low + (high - low) * self.part()
        }
    }

    /// A triangle of the kinds the title draws: slivers from a thousandth of a
    /// pixel to some pixels high (`thin`), or any; corners at different depths,
    /// its sides in any order, both turnings.
    pub fn triangle(r: &mut Random, thin: bool) -> [[f32; 4]; 3] {
        let (half_w, half_h) = (WIDTH as f32 / 2.0, HEIGHT as f32 / 2.0);
        let mut xy = [[0.0; 2]; 3];
        for p in &mut xy {
            *p = [r.between(-1.2 * half_w, 1.2 * half_w), r.between(-1.2 * half_h, 1.2 * half_h)];
        }
        if thin {
            // C beside the line AB, at a height of 2^-10 to 2^2 pixels.
            let high = 2.0f32.powf(r.between(-10.0, 2.0)) * if r.part() < 0.5 { -1.0 } else { 1.0 };
            let (x, y) = (xy[1][0] - xy[0][0], xy[1][1] - xy[0][1]);
            let size = x.hypot(y).max(0.5);
            let part = [0.0, 1.0, r.part()][(r.part() * 3.0) as usize % 3];
            xy[2] = [xy[0][0] + x * part - y / size * high, xy[0][1] + y * part + x / size * high];
        }
        let near = 2.0f32.powf(r.between(-2.0, 8.0));
        let order = (r.part() * 3.0) as usize % 3;
        let mut out = [[0.0; 4]; 3];
        for (k, p) in xy.iter().enumerate() {
            let w = near * r.between(1.0, 1.6);
            out[(k + order) % 3] = [p[0] / half_w * w, p[1] / half_h * w, 0.1, w];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::reference::*;
    use super::*;

    /// The area drawn holds the centres of all the pixels the triangle touches
    /// and of few others, right beside its corners; it turns as the triangle
    /// does, is before the camera, and its two triangles have no pixel twice.
    #[test]
    fn it_covers_the_pixels_a_triangle_touches() {
        let counts = std::thread::scope(|scope| {
            let parts: Vec<_> = (1..=4u64).map(|k| scope.spawn(move || covered(0x9E37_79B9_7F4A_7C15 ^ k, 1500))).collect();
            parts.into_iter().map(|p| p.join().expect("a part")).fold([0; 6], |a, b| std::array::from_fn(|i| a[i] + b[i]))
        });
        let [enclosed, extended, high, touched, centres, beside] = counts;
        println!("{enclosed} of 6000 enclosed, {extended} in their planes; {high} too high; {touched} pixels touched, {centres} by their centres, {beside} beside");
        assert!(enclosed + high > 5700, "{enclosed} of 6000 triangles enclosed, {high} with two sharp corners too high for it");
        assert!((enclosed / 2..enclosed - 500).contains(&extended), "{extended} of {enclosed} in their planes, the others stretched");
        assert!(touched > centres + 50_000, "{touched} pixels touched, {centres} by their centres");
        assert!(beside * 25 < touched, "{beside} pixels beside the {touched} touched");
    }

    /// Triangles enclosed, extended, and left alone for their height; pixels
    /// touched, touched at their centres, and covered but not touched.
    fn covered(seed: u64, rounds: usize) -> [usize; 6] {
        let mut r = Random(seed);
        let (mut enclosed, mut extended, mut high, mut touched, mut centres, mut beside) = (0, 0, 0, 0, 0, 0);
        for round in 0..rounds {
            let p = triangle(&mut r, round % 4 != 0);
            let own = places(p);
            let d = drawn(p);
            assert!(d.iter().all(|c| c.enclosed == d[0].enclosed), "one decision a triangle");
            let sharp = {
                let side = |k: usize| (own[(k + 1) % 3][0] - own[k][0]).hypot(own[(k + 1) % 3][1] - own[k][1]);
                let mut sides = [side(0), side(1), side(2)];
                sides.sort_by(f64::total_cmp);
                let rise = area(own).abs() / sides[2];
                // (The shorter side's part of the longest one.)
                (rise, (sides[0] * sides[0] - rise * rise).max(0.0).sqrt() > rise)
            };
            if !d[0].enclosed {
                high += usize::from(sharp.0 > 0.99 && sharp.1);
                continue;
            }
            assert!(!sharp.1 || sharp.0 < 1.01, "{p:?}: a box around one {} high", sharp.0);
            enclosed += 1;
            extended += usize::from(d[0].extended);
            assert!(d.iter().all(|c| c.at[2] > 0.0), "{p:?}: a corner behind the camera");
            let outer = d.each_ref().map(|c| pixels(c.at[0], c.at[1], c.at[2]));
            let strip = [[0, 1, 2], [1, 3, 2]].map(|t| t.map(|k| outer[k]));
            for t in strip {
                assert_eq!(area(t) > 0.0, area(own) > 0.0, "{p:?}: it turns the other way");
            }
            let holds = |t: [[f64; 2]; 3], at: [f64; 2]| {
                (0..3).all(|k| {
                    let mut part = t;
                    part[k] = at;
                    area(part) / area(t) > 0.0
                })
            };
            for (x, y) in (0..WIDTH * HEIGHT).map(|k| (k % WIDTH, k / WIDTH)) {
                let at = centre(x, y);
                let near = reaches(own, at);
                let inside = strip.map(|t| holds(t, at));
                assert!(!(inside[0] && inside[1]), "{p:?}: pixel {x}, {y} twice");
                let inside = inside[0] || inside[1];
                let deep = within(p, at);
                if near.abs() < 0.004 || deep.abs() < 0.004 {
                    continue; // as good as on an edge
                }
                assert_eq!(inside, deep > 0.0, "{p:?}: pixel {x}, {y}, {deep} within");
                assert!(inside || near < 0.0, "{p:?}: pixel {x}, {y} is missing, which it reaches into by {near}");
                assert!(!inside || near > -1.25, "{p:?}: pixel {x}, {y}, {near} away from it");
                touched += usize::from(near > 0.0);
                beside += usize::from(inside && near < 0.0);
                centres += usize::from(holds(own, at));
            }
        }
        [enclosed, extended, high, touched, centres, beside]
    }

    /// Position, depth and attributes of the area drawn are those of the
    /// title's triangle's plane: at every place both have, and beyond.
    #[test]
    fn it_lies_in_the_triangles_plane() {
        let mut r = Random(0x1234_5678_9ABC_DEF1);
        let mut checked = 0;
        for round in 0..4000 {
            let mut p = triangle(&mut r, round % 4 != 0);
            for c in &mut p {
                c[2] = r.between(0.0, 1.0) * c[3];
            }
            let d = drawn(p);
            if !d[0].enclosed {
                continue;
            }
            for c in &d {
                let [a, b, e] = c.weights.map(f64::from);
                // The error of a weight is the numbers' own, times how far out
                // the corner is in the triangle's heights.
                let size = a.abs() + b.abs() + e.abs();
                let near = |x: f64, y: f64, scale: f64, what: &str| {
                    assert!((x - y).abs() <= 1.0e-5 * scale * (1.0 + size * size), "{p:?}: {what}: {x}, {y}");
                };
                near(a + b + e, 1.0, 1.0, "the weights' sum");
                let of = |axis: usize| (0..3).map(|k| f64::from(c.weights[k]) * f64::from(p[k][axis])).sum::<f64>();
                let scale = f64::from(p.iter().map(|q| q[3]).fold(0.0, f32::max));
                near(of(3), f64::from(c.at[2]), scale, "w");
                if c.extended {
                    near(of(0), f64::from(c.at[0]), scale, "x");
                    near(of(1), f64::from(c.at[1]), scale, "y");
                    checked += 1;
                }
            }
        }
        assert!(checked > 6000, "{checked}");
    }

    /// A corner behind the camera, no area, numbers that are none: the title's
    /// own corners are drawn.
    #[test]
    fn what_cannot_be_enclosed_is_left_alone() {
        let good = [[-0.5, -0.5, 0.1, 1.0], [0.5, -0.5, 0.1, 1.0], [0.0, 0.5, 0.1, 1.0]];
        assert!(drawn(good).iter().all(|c| c.enclosed));
        for (corner, with) in [
            (0, [-0.5, -0.5, 0.1, -1.0]),
            (1, [0.5, -0.5, 0.1, 0.0]),
            (2, [-0.5, -0.5, 0.1, 1.0]),
            (2, [f32::NAN, 0.5, 0.1, 1.0]),
            (0, [f32::INFINITY, 0.5, 0.1, 1.0]),
            (1, [0.5, -0.5, 0.1, f32::NAN]),
        ] {
            let mut p = good;
            p[corner] = with;
            assert!(drawn(p).iter().all(|c| !c.enclosed), "{with:?}");
        }
        // All three indices one vertex: how a culled primitive comes.
        assert!(drawn([good[0]; 3]).iter().all(|c| !c.enclosed));
        // A sliver to the horizon: its far corner a million times as far off.
        let to_the_horizon = [[-0.5, 0.0, 0.1, 1.0], [-0.5, 0.001, 0.1, 1.0], [0.5e6, 0.0, 0.1, 1.0e6]];
        let d = drawn(to_the_horizon);
        assert!(d.iter().all(|c| !c.enclosed || c.at[2] > 0.0));
    }

    fn element(name: &str, kind: u8, comp: u8, interp: u8, row: u32, cols: u8) -> SigElement {
        SigElement { name: name.into(), index: row, kind, comp, interp, row: Some(row), col: 0, cols, usage: (1 << cols) - 1, half: false }
    }

    fn pixel(inputs: Vec<SigElement>) -> Vec<u8> {
        let mut s = Shader::new(true);
        let b = s.entry;
        s.inputs = inputs;
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    /// The program has the plain one's outputs; one with clip distances has no
    /// such form.
    #[test]
    fn the_program_has_the_plain_ones_outputs() {
        let outputs = [element("SV_Position", 3, 9, 4, 0, 4), element("TEXCOORD", 0, 9, 2, 1, 4), element("TEXCOORD", 0, 5, 1, 2, 2)];
        let vertex = super::super::lower::mesh::pull_vertex(&outputs);
        let ps = pixel(outputs.to_vec());
        let made = touched_vertex(&vertex, Some(&ps), true).expect("a program");
        let c = Container::parse(&made).expect("a container");
        let of = super::super::signature(c.part(FourCC::OSG1).expect("outputs").data).expect("elements");
        let of: Vec<_> = of.iter().map(|e| (e.kind, e.index, e.row, e.cols, e.comp)).collect();
        assert_eq!(of, [(3, 0, Some(0), 4, 9), (0, 1, Some(1), 4, 9), (0, 2, Some(2), 2, 5)]);
        let clipped = [element("SV_Position", 3, 9, 4, 0, 4), element("SV_ClipDistance", 6, 9, 2, 1, 1)];
        assert!(touched_vertex(&super::super::lower::mesh::pull_vertex(&clipped), None, true).is_err());
        // Barycentrics among the inputs: read, or left there by the console.
        let mut inputs = outputs.to_vec();
        inputs.push(SigElement { row: None, cols: 3, usage: 6, ..element("SV_Barycentrics", BARYCENTRICS, 9, 2, 0, 3) });
        let ps = pixel(inputs);
        assert!(touched_vertex(&vertex, Some(&ps), true).is_err());
        assert_eq!(touched_vertex(&vertex, Some(&ps), false).as_ref(), Ok(&made));
        assert!(reads_barycentrics(b"no container"));
    }

    /// What the pixel program says of its inputs.
    #[test]
    fn the_pixel_programs_inputs_are_read() {
        let ps = pixel(vec![element("SV_Position", 3, 9, 4, 0, 4), element("TEXCOORD", 0, 9, 2, 1, 3), element("TEXCOORD", 0, 9, 1, 2, 2)]);
        assert_eq!(read_inputs(&ps), Some(vec![(3, 0, 0, 4, 4), (0, 1, 0, 3, 2), (0, 2, 0, 2, 1)]));
        assert_eq!(read_inputs(&pixel(Vec::new())), Some(Vec::new()));
        assert_eq!(read_inputs(b"no container"), None);
    }
}
