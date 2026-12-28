//! mac: `VICTORY_LAMP_LOG=1` (off by default, Metal), log only: how strong
//! the title makes the lamps of its vehicles, frame by frame.
//!
//! A lamp (`standard_vehicle_emissive_layer`) shines as its material's
//! strength times a light of a table (24 bytes: strength, colour, where its
//! pattern is, its pictures). Which light is told by the record of the
//! vehicle (48 bytes, in its fifth word), and which vehicle by the draw's own
//! record. The light meter found brake lamps lit in every second frame of the
//! title's; the line of a frame says where the tables were, whether the
//! heap's own copy names them there, every lamp's strength as it was when
//! the list was recorded, and which lights differ from the frame before.
//!
//! The lamp's light is then scaled by the exposure, which a program of the
//! title's writes on the GPU (its register 104, 16 bytes). The GPU reads the
//! light table and the exposure later than the list was recorded, in the
//! title's own memory. A thread of ours looks at both every half a
//! millisecond and says each change with its time. It also looks at what the
//! first lit lamps of each frame were given, in the title's memory, for
//! [`HELD`] from when their list was recorded: a word that the title writes
//! anew before the GPU has drawn that frame is the wrong one there.

// Reached from the Metal lists, which only the Windows build has.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

const NAME: &str = "VICTORY_LAMP_LOG";
/// The lamps' pixel programs, of skinned and of still meshes, as `shader
/// translated` lines print them.
const PROGRAMS: [&str; 2] = ["06299eb2cb91ad6f", "50a325a709584876"];
// Console shader pairs with repeated material-4 changes during motion.
// Keep these separate from PROGRAMS. They do not share its lamp tables.
const SURFACES: [(&str, &str); 3] = [
    ("34e0f5531559039d", "632920c79f26d5cc"),
    ("3225bca27ebe64b1", "95a280f62e6feedf"),
    ("076da542c20f01b2", "86b7d1912899c047"),
];

pub(crate) fn surface_pair(a: &str, b: &str) -> bool {
    let key = if a <= b { (a, b) } else { (b, a) };
    SURFACES.contains(&key)
}

#[cfg(test)]
#[test]
fn vehicle_surface_pairs_are_exact_and_order_independent() {
    for (a, b) in SURFACES {
        assert!(surface_pair(a, b) && surface_pair(b, a));
        assert!(!surface_pair(a, a) && !surface_pair(b, b));
        assert!(!follows(a) && !follows(b));
    }
}

/// A light's bytes, and how many of a table are compared.
pub(crate) const LIGHT: usize = 24;
pub(crate) const LIGHTS: usize = 4096;
/// The most different lamps a line names.
const NAMED: usize = 48;
/// How often the table is looked at, and the most changes a line names.
const LOOK: std::time::Duration = std::time::Duration::from_micros(500);
const CHANGES: usize = 12;
/// How long what a lamp was given is looked at, and how many lamps a frame.
const HELD: std::time::Duration = std::time::Duration::from_millis(400);
const HELD_LAMPS: u32 = 3;
/// A lamp that shines, not one that is out (a brake lamp has 3000).
const LIT: f32 = 100.0;

/// VICTORY_LAMP_MATH=1 isolates the two lamp materials where taking a
/// logarithm of zero before a legacy multiply can feed nonfinite light
/// into a coverage quad. Use the ordinary exact zero test. Both settings
/// already participate in shader and linked-pair cache keys.
pub(crate) fn material_options(hash: &str, options: &mut victory_shader::emit::Options) {
    if !follows(hash) {
        return;
    }
    static MODE: OnceLock<String> = OnceLock::new();
    let mode = MODE.get_or_init(|| std::env::var("VICTORY_LAMP_MATH").unwrap_or_default());
    if mode == "quad" {
        // Compare native horizontal/vertical quad swaps to lane-index
        // selection for helper pixels. Independent of legacy multiply.
        static REPORT: std::sync::Once = std::sync::Once::new();
        REPORT.call_once(|| tracing::info!("vehicle lamps use native quad permutations"));
        options.quad_swap = true;
    } else if mode == "1" {
        static REPORT: std::sync::Once = std::sync::Once::new();
        REPORT.call_once(|| tracing::info!("vehicle lamps use the exact legacy product"));
        options.plain_legacy_mul = false;
        options.min_legacy_mul = false;
    }
}

/// Whether the switch is on, read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on(NAME))
}

/// Whether the program with this hash is one to log (asked with the switch on).
pub(crate) fn follows(hash: &str) -> bool {
    PROGRAMS.contains(&hash)
}

/// What a draw is given.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Lamp {
    pub(crate) object: u32,
    /// The object's record.
    pub(crate) record: [u32; 12],
    /// Which light, and the light.
    pub(crate) entry: u32,
    pub(crate) light: [u32; 6],
    /// The material's strength by day and by night, and how much night it is.
    pub(crate) strength: [f32; 3],
    /// The draw's record: its pictures by index.
    pub(crate) pictures: [u32; 8],
    /// The exposure's words.
    pub(crate) exposure: [u32; 4],
}

impl Lamp {
    /// The lamp's strength as the program has it, without its pictures.
    fn shines(&self) -> f32 {
        let [day, night, dark] = self.strength;
        let own = if night < 0.0 { day } else { day + (night - day) * dark };
        own * f32::from_bits(self.light[0])
    }
}

/// Where a table lies: address and bytes.
pub(crate) type Table = (u64, u64);

/// The tables of a draw: lights, objects, the draws' pictures, the exposure.
pub(crate) type Tables = [Table; 4];

/// What a lamp was given, by name, in the order of [`Given`].
pub(crate) const PARTS: [&str; 7] = ["light", "object", "draw", "picture", "material", "frame", "exposure"];

/// Where each of [`PARTS`] lies, how many bytes of it, and how the heap's own
/// copy names its table.
pub(crate) type Given = [((u64, usize), Named); 7];

/// Something a lamp of `frame` was given, as it was when its list was recorded.
struct Held {
    frame: u64,
    part: usize,
    at: u64,
    was: Vec<u8>,
    since: std::time::Instant,
}

static WATCHED: Mutex<Vec<Held>> = Mutex::new(Vec::new());

/// How the heap's own copy names a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Named {
    There,
    /// The slot is still to be made.
    Waits,
    Elsewhere,
}

/// The lights that differ between two tables: how many, and the first few
/// (which, strength and colour in each).
type Differ = (usize, Vec<(usize, [u32; 2], [u32; 2])>);

fn differing(a: &[u8], b: &[u8]) -> Differ {
    let mut out = (0, Vec::new());
    let word = |l: &[u8], i: usize| u32::from_le_bytes([l[i], l[i + 1], l[i + 2], l[i + 3]]);
    for (i, (x, y)) in a.chunks_exact(LIGHT).zip(b.chunks_exact(LIGHT)).enumerate() {
        if x != y {
            out.0 += 1;
            if out.1.len() < 6 {
                out.1.push((i, [word(x, 0), word(x, 4)], [word(y, 0), word(y, 4)]));
            }
        }
    }
    out
}

#[derive(Default)]
struct Log {
    frame: u64,
    draws: u64,
    /// Draws whose tables could not be read.
    unread: u64,
    named: [u64; 3],
    /// Draws where the heap's own copy names a part's table elsewhere, and
    /// lamps of the frame that are watched.
    elsewhere: [u64; 7],
    watched: u32,
    tables: Tables,
    before: Tables,
    lights: Vec<u8>,
    lights_before: Vec<u8>,
    /// The lamps drawn, by material, light and strength, and how often.
    lamps: BTreeMap<(u32, u32, u32), u32>,
    /// The exposure of the frame's first lamp, and how many draws had another.
    exposure: Option<(u64, [u32; 4])>,
    others: u64,
    /// Copies the title's lists make into the tables: which, where, how much.
    copies: Vec<(usize, u64, u64)>,
    copied: u64,
}

impl Log {
    /// The line of the frame that ends as `frame` begins.
    fn turn(&mut self, frame: u64) -> Option<String> {
        if frame == self.frame {
            return None;
        }
        let line = (self.draws + self.unread != 0).then(|| {
            let hex = |t: Table| format!("{:x}+{:x}", t.0, t.1);
            let lights = if self.lights_before.is_empty() {
                "first".to_owned()
            } else {
                let (n, first) = differing(&self.lights_before, &self.lights);
                let first: Vec<String> = first
                    .iter()
                    .map(|(i, a, b)| format!("{i}:{:.3},{:x}>{:.3},{:x}", f32::from_bits(a[0]), a[1], f32::from_bits(b[0]), b[1]))
                    .collect();
                format!("{} {n} differ {}", if self.tables[0].0 == self.before[0].0 { "same table" } else { "another table" }, first.join(" "))
            };
            format!(
                "lamp log: frame {} draws {} unread {}; named there {} waits {} elsewhere {} {:?}; lights {} objects {} pictures {}; {lights}; copies {} {:x?}; exposure {:x} {:?} others {}; lamps {}",
                self.frame,
                self.draws,
                self.unread,
                self.named[0],
                self.named[1],
                self.named[2],
                self.elsewhere,
                hex(self.tables[0]),
                hex(self.tables[1]),
                hex(self.tables[2]),
                self.copied,
                self.copies,
                self.exposure.map_or(0, |e| e.0),
                self.exposure.map_or([0.0; 4], |e| e.1.map(f32::from_bits)),
                self.others,
                (self.lamps.iter().take(NAMED))
                    .map(|((m, e, s), n)| format!("{m:x}/{e}/{}{}", f32::from_bits(*s), if *n > 1 { format!("x{n}") } else { String::new() }))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        });
        let old = std::mem::take(self);
        *self = Self {
            frame,
            before: old.tables,
            tables: old.tables,
            lights_before: old.lights,
            ..Self::default()
        };
        line
    }

    fn lamp(&mut self, material: u64, lamp: Lamp) {
        self.draws += 1;
        *self.lamps.entry((material as u32, lamp.entry, lamp.shines().to_bits())).or_default() += 1;
        let exposure = (self.tables[3].0, lamp.exposure);
        self.others += u64::from(*self.exposure.get_or_insert(exposure) != exposure);
    }

    /// A list's copy to `at`.
    fn copy(&mut self, at: u64, len: u64) {
        for (i, (table, bytes)) in self.tables.iter().take(3).enumerate() {
            if *bytes != 0 && at < table + bytes && *table < at + len {
                self.copied += 1;
                if self.copies.len() < 8 {
                    self.copies.push((i, at.wrapping_sub(*table), len));
                }
            }
        }
    }
}

fn log() -> std::sync::MutexGuard<'static, Log> {
    static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
    LOG.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// A draw of lamps: its tables, where each part of it lies and how the heap's
/// own copy names that, what it is given (`None`: not to be read), its
/// material's address, and the light table's bytes, asked for once a frame.
pub(crate) fn drawn(tables: Tables, given: Given, lamp: Option<Lamp>, material: u64, lights: impl FnOnce() -> Vec<u8>) {
    let mut l = log();
    if let Some(line) = l.turn(crate::frame::current()) {
        tracing::info!("{line}");
    }
    if l.draws == 0 {
        l.tables = tables;
        l.lights = lights();
        watch(tables[0]);
    }
    seen(tables[3].0);
    l.tables[3] = tables[3];
    l.named[given[0].1 as usize] += 1;
    for (n, (_, named)) in l.elsewhere.iter_mut().zip(&given) {
        *n += u64::from(*named == Named::Elsewhere);
    }
    match lamp {
        Some(lamp) => {
            if lamp.shines() > LIT && l.watched < HELD_LAMPS {
                l.watched += 1;
                hold(l.frame, &given);
            }
            l.lamp(material, lamp);
        }
        None => l.unread += 1,
    }
}

/// Has the thread look at what a lamp was given.
fn hold(frame: u64, given: &Given) {
    let since = std::time::Instant::now();
    let mut held = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    for (part, &((at, bytes), _)) in given.iter().enumerate() {
        if at != 0 && !held.iter().any(|h| (h.frame, h.at) == (frame, at)) {
            held.push(Held { frame, part, at, was: look(at, bytes), since });
        }
    }
}

/// Those that changed since they were held, as lines, and how many of each
/// part stood for the whole of [`HELD`]; both leave the list.
fn held_changes(held: &mut Vec<Held>, now: std::time::Instant, stood: &mut [u64; 7], read: impl Fn(u64, usize) -> Vec<u8>) -> Vec<String> {
    let mut lines = Vec::new();
    held.retain(|h| {
        let after = now.saturating_duration_since(h.since);
        let is = read(h.at, h.was.len());
        if is != h.was {
            let word = |b: &[u8], i: usize| b.get(i * 4..i * 4 + 4).map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
            let words: Vec<String> = (0..h.was.len() / 4)
                .filter(|&i| word(&h.was, i) != word(&is, i))
                .take(4)
                .map(|i| format!("{i}:{:x}>{:x}", word(&h.was, i), word(&is, i)))
                .collect();
            lines.push(format!("{} of frame {} written anew after {:.1} ms: {}", PARTS[h.part], h.frame, after.as_secs_f64() * 1e3, words.join(" ")));
            return false;
        }
        if after >= HELD {
            stood[h.part] += 1;
            return false;
        }
        true
    });
    lines
}

/// Where exposures were read from, the first eight places.
static EXPOSURES: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn seen(place: u64) {
    let mut places = EXPOSURES.lock().unwrap_or_else(|e| e.into_inner());
    if place != 0 && places.len() < 8 && !places.contains(&place) {
        places.push(place);
    }
}

/// Starts the thread that looks at the light table, once.
fn watch((at, bytes): Table) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let bytes = (bytes as usize).min(LIGHT * LIGHTS) / LIGHT * LIGHT;
    if at == 0 || bytes == 0 {
        return;
    }
    STARTED.call_once(|| {
        let looks = move || {
            let began = std::time::Instant::now();
            let mut before = look(at, bytes);
            let mut exposures: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            let (mut stood, mut said) = ([0u64; 7], began);
            loop {
                std::thread::sleep(LOOK);
                let now = std::time::Instant::now();
                let lines = held_changes(&mut WATCHED.lock().unwrap_or_else(|e| e.into_inner()), now, &mut stood, look);
                for line in lines {
                    tracing::info!("lamp log: {line}; now frame {}", crate::frame::current());
                }
                if now.saturating_duration_since(said).as_secs() >= 5 {
                    let counts: Vec<String> = PARTS.iter().zip(&stood).map(|(p, n)| format!("{p} {n}")).collect();
                    tracing::info!("lamp log: stood for {} ms (5 s): {}", HELD.as_millis(), counts.join(" "));
                    (stood, said) = ([0; 7], now);
                }
                let places = EXPOSURES.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for place in places {
                    let now = look(place, 16);
                    if exposures.insert(place, now.clone()).is_none_or(|before| before != now) {
                        let words: Vec<f32> = now.chunks_exact(4).map(|w| f32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
                        tracing::info!("lamp log: exposure {place:x} at {:.2} ms, frame {}: {words:?}", began.elapsed().as_secs_f64() * 1e3, crate::frame::current());
                    }
                }
                let now = look(at, bytes);
                if let Some(text) = changes(&before, &now) {
                    tracing::info!("lamp log: table at {:.2} ms, frame {}: {text}", began.elapsed().as_secs_f64() * 1e3, crate::frame::current());
                }
                before = now;
            }
        };
        let _ = std::thread::Builder::new().name("lamp log".to_owned()).spawn(looks);
    });
}

/// The table's bytes now (empty: not to be read).
fn look(at: u64, bytes: usize) -> Vec<u8> {
    if !crate::texture::committed(at as *const u8, bytes) {
        return Vec::new();
    }
    // SAFETY: committed bytes of title memory; the title may be writing them, and any mix of old and new is told as it is.
    (0..bytes).map(|i| unsafe { (at as *const u8).add(i).read_volatile() }).collect()
}

/// The strengths and colours that changed, by light.
fn changes(before: &[u8], now: &[u8]) -> Option<String> {
    if before == now {
        return None;
    }
    let word = |l: &[u8], i: usize| u32::from_le_bytes([l[i], l[i + 1], l[i + 2], l[i + 3]]);
    let mut n = 0;
    let mut text = Vec::new();
    for (i, (b, l)) in before.chunks_exact(LIGHT).zip(now.chunks_exact(LIGHT)).enumerate() {
        if b != l {
            n += 1;
            if text.len() < CHANGES {
                text.push(format!("{i}:{}>{}", f32::from_bits(word(b, 0)), f32::from_bits(word(l, 0))));
            }
        }
    }
    Some(format!("{n} lights {}", text.join(" ")))
}

/// A list copies `len` bytes to `at` in title memory.
pub(crate) fn copied(at: u64, len: u64) {
    if on() {
        log().copy(at, len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lamp(object: u32, strength: f32) -> Lamp {
        Lamp { object, entry: 3, light: [strength.to_bits(), 0xffff_ffff, 0, 0, 0, 0], strength: [2.0, -1.0, 0.0], ..Lamp::default() }
    }

    #[test]
    fn a_line_names_every_lamp_of_the_frame_with_its_strength() {
        let mut l = Log::default();
        assert_eq!(l.turn(1), None, "nothing drawn yet");
        l.lamp(0x7, lamp(5, 1.0));
        l.lamp(0x7, lamp(6, 1.0));
        l.lamp(0x9, lamp(6, 4.0));
        let line = l.turn(2).expect("three draws");
        assert!(line.contains("frame 1 draws 3") && line.ends_with("lamps 7/3/2x2 9/3/8"), "{line}");
        l.lamp(0x7, lamp(5, 4.0));
        let line = l.turn(3).expect("a draw");
        assert!(line.ends_with("lamps 7/3/8"), "{line}");
    }

    #[test]
    fn what_a_lamp_was_given_is_told_when_it_is_written_anew() {
        let since = std::time::Instant::now();
        let held = |part, at| Held { frame: 7, part, at, was: vec![1, 0, 0, 0, 2, 0, 0, 0], since };
        let mut all = vec![held(0, 100), held(1, 200)];
        let mut stood = [0; 7];
        let read = |at: u64, _: usize| if at == 200 { vec![1, 0, 0, 0, 9, 0, 0, 0] } else { vec![1, 0, 0, 0, 2, 0, 0, 0] };
        let lines = held_changes(&mut all, since + std::time::Duration::from_millis(30), &mut stood, read);
        assert_eq!(lines, ["object of frame 7 written anew after 30.0 ms: 1:2>9"]);
        assert_eq!((all.len(), stood), (1, [0; 7]), "the other is looked at further");
        assert!(held_changes(&mut all, since + HELD, &mut stood, read).is_empty());
        assert_eq!((all.len(), stood[0]), (0, 1), "it stood for the whole time");
    }

    #[test]
    fn a_change_of_the_table_is_told_by_light() {
        let mut a = vec![0u8; LIGHT * 3];
        let b = a.clone();
        assert_eq!(changes(&a, &b), None);
        a[LIGHT..LIGHT + 4].copy_from_slice(&1.5f32.to_le_bytes());
        assert_eq!(changes(&a, &b).as_deref(), Some("1 lights 1:1.5>0"));
    }

    #[test]
    fn the_strength_by_night_is_mixed_in_where_there_is_one() {
        let mut l = lamp(1, 1.0);
        assert_eq!(l.shines(), 2.0);
        l.strength = [2.0, 6.0, 0.5];
        assert_eq!(l.shines(), 4.0);
    }

    #[test]
    fn light_tables_are_compared_light_by_light() {
        let a = vec![0u8; LIGHT * 4];
        let mut b = a.clone();
        b[LIGHT * 2] = 9;
        b[LIGHT * 3 + 20] = 1;
        assert_eq!(differing(&a, &b), (2, vec![(2, [0, 0], [9, 0]), (3, [0, 0], [0, 0])]));
    }

    #[test]
    fn copies_into_the_tables_are_told_by_table_and_place() {
        let mut l = Log { tables: [(1000, 100), (2000, 50), (0, 0), (0, 0)], ..Log::default() };
        l.copy(1010, 4);
        l.copy(2049, 400);
        l.copy(2050, 400);
        l.copy(900, 100);
        assert_eq!((l.copied, l.copies), (2, vec![(0, 10, 4), (1, 49, 400)]));
    }

    #[test]
    fn nothing_is_read_with_the_switch_off() {
        assert!(!on());
        assert!(follows(PROGRAMS[0]) && !follows("0000000000000000"));
    }
}
