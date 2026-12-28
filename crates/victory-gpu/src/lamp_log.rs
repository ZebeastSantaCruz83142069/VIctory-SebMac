//! mac: `VICTORY_LAMP_LOG=1` (off by default, Metal), log only: how strong
//! the title makes the lamps of its vehicles, frame by frame.
//!
//! A lamp (`standard_vehicle_emissive_layer`) shines as its material's
//! strength times a light of a table (24 bytes: strength, colour, where its
//! pattern is, its pictures). Which light is told by the record of the
//! vehicle (48 bytes, in its fifth word), and which vehicle by the draw's own
//! record. The light meter found brake lamps lit in every second frame of the
//! title's; the line of a frame says where the tables were, whether the
//! heap's own copy names them there, which lamps changed since the frame
//! before, and where the light tables of the two frames differ.

// Reached from the Metal lists, which only the Windows build has.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const NAME: &str = "VICTORY_LAMP_LOG";
/// The lamps' pixel programs, of skinned and of still meshes, as `shader
/// translated` lines print them.
const PROGRAMS: [&str; 2] = ["06299eb2cb91ad6f", "50a325a709584876"];
/// A light's bytes, and how many of a table are compared.
pub(crate) const LIGHT: usize = 24;
pub(crate) const LIGHTS: usize = 4096;
/// The most lamps a line names.
const NAMED: usize = 14;
/// Every so many frames a line has every lamp.
const ALL: u64 = 128;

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
}

impl Lamp {
    /// The lamp's strength as the program has it, without its pictures.
    fn shines(&self) -> f32 {
        let [day, night, dark] = self.strength;
        let own = if night < 0.0 { day } else { day + (night - day) * dark };
        own * f32::from_bits(self.light[0])
    }

    fn text(&self, before: Option<&Self>) -> String {
        let mut s = format!("{}/{} {:.3}", self.object, self.entry, self.shines());
        let Some(b) = before else { return s };
        s += &format!(" was {}/{} {:.3}", b.object, b.entry, b.shines());
        for (name, now, was) in [
            ("record", &self.record[..], &b.record[..]),
            ("light", &self.light[..], &b.light[..]),
            ("pictures", &self.pictures[..], &b.pictures[..]),
        ] {
            let words: Vec<String> = (now.iter().zip(was).enumerate())
                .filter(|(_, (n, w))| n != w)
                .take(3)
                .map(|(i, (n, w))| format!("{i}:{w:x}>{n:x}"))
                .collect();
            if !words.is_empty() {
                s += &format!(" {name} {}", words.join(" "));
            }
        }
        if self.strength != b.strength {
            s += &format!(" strength {:?}>{:?}", b.strength, self.strength);
        }
        s
    }
}

/// Where a table lies: address and bytes.
pub(crate) type Table = (u64, u64);

/// The tables of a draw: lights, objects, the draws' pictures, the draw's record.
pub(crate) type Tables = [Table; 4];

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
    tables: Tables,
    before: Tables,
    lights: Vec<u8>,
    lights_before: Vec<u8>,
    /// Every lamp by its object and material, as last seen.
    lamps: HashMap<(u32, u64), (u64, Lamp)>,
    changed: Vec<String>,
    changes: u64,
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
            let lights = if self.lights_before.is_empty() || self.tables[0].0 == self.before[0].0 {
                "same table".to_owned()
            } else {
                let (n, first) = differing(&self.lights_before, &self.lights);
                let first: Vec<String> = first
                    .iter()
                    .map(|(i, a, b)| format!("{i}:{:.3},{:x}>{:.3},{:x}", f32::from_bits(a[0]), a[1], f32::from_bits(b[0]), b[1]))
                    .collect();
                format!("{n} differ {}", first.join(" "))
            };
            format!(
                "lamp log: frame {} draws {} unread {}; named there {} waits {} elsewhere {}; lights {} objects {} pictures {}; {lights}; copies {} {:x?}; changed {}: {}",
                self.frame,
                self.draws,
                self.unread,
                self.named[0],
                self.named[1],
                self.named[2],
                hex(self.tables[0]),
                hex(self.tables[1]),
                hex(self.tables[2]),
                self.copied,
                self.copies,
                self.changes,
                self.changed.join(" | "),
            )
        });
        let old = std::mem::take(self);
        *self = Self {
            frame,
            before: old.tables,
            tables: old.tables,
            lights_before: old.lights,
            lamps: old.lamps,
            ..Self::default()
        };
        if self.lamps.len() > 4096 {
            self.lamps.retain(|_, (seen, _)| *seen + 64 > frame);
        }
        line
    }

    fn lamp(&mut self, material: u64, lamp: Lamp) {
        self.draws += 1;
        let before = self.lamps.insert((lamp.object, material), (self.frame, lamp));
        let all = self.frame.is_multiple_of(ALL);
        let changed = matches!(before, Some((_, b)) if b != lamp);
        self.changes += u64::from(changed);
        if (changed || all) && self.changed.len() < if all { 4 * NAMED } else { NAMED } {
            self.changed.push(lamp.text(before.as_ref().filter(|_| changed).map(|(_, b)| b)));
        }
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

/// A draw of lamps: its tables, how the heap's own copy names the lights',
/// what it is given (`None`: not to be read), its material's address, and
/// the light table's bytes, asked for once a frame.
pub(crate) fn drawn(tables: Tables, named: Named, lamp: Option<Lamp>, material: u64, lights: impl FnOnce() -> Vec<u8>) {
    let mut l = log();
    if let Some(line) = l.turn(crate::frame::current()) {
        tracing::info!("{line}");
    }
    if l.draws == 0 {
        l.tables = tables;
        l.lights = lights();
    }
    l.named[named as usize] += 1;
    match lamp {
        Some(lamp) => l.lamp(material, lamp),
        None => l.unread += 1,
    }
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
    fn a_line_names_the_lamps_that_changed_since_the_frame_before() {
        let mut l = Log::default();
        assert_eq!(l.turn(1), None, "nothing drawn yet");
        l.lamp(7, lamp(5, 1.0));
        l.lamp(7, lamp(6, 1.0));
        let line = l.turn(2).expect("two draws");
        assert!(line.contains("frame 1 draws 2") && line.contains("changed 0"), "{line}");
        l.lamp(7, lamp(5, 4.0));
        l.lamp(7, lamp(6, 1.0));
        let line = l.turn(3).expect("two draws");
        assert!(line.contains("changed 1: 5/3 8.000 was 5/3 2.000 light 0:3f800000>40800000"), "{line}");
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
