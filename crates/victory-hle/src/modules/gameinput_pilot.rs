//! macOS port, for the lab: walks and drives by the player's place
//! (`VICTORY_PILOT=<file>`; off by default). A child of `gameinput`.
//!
//! Why: timed keys do not repeat. Of 30 starts with one list of keys 21 sat
//! in the car, and the same list steered 66 to 103 degrees apart on the way
//! out of the lot, so no unattended run ever stayed on a road (22 December
//! 2026). The faults that only driving brings (streaming at speed, long
//! frames, memory given away and taken again) need minutes of it.
//!
//! Put `# require-fresh-frames` on the first line to require a live player and
//! advancing title frames. On loss the pilot releases the controls for the
//! rest of the run. Each position report includes the latest title frame.
//!
//! The file is a list of steps, one a line (`#` starts a comment):
//! - `at <s>`: nothing until so many seconds after the world came up;
//! - `wait <s>`;
//! - `press <button> [<s>]`: `A B X Y Menu View Up Down Left Right LB RB LS RS`;
//! - `pad <axis>=<v>... <s>`: `lx ly rx ry` from -1 to 1, `lt rt` from 0 to 1;
//! - `walk <x> <y> [<m>]`: on foot to a place, to within so many metres;
//! - `board`: gets into the vehicle at hand, until reversing moves it;
//! - `car`: walks to the nearest vehicle that stands and gets in, or into the
//!   next if that one does not move;
//! - `speed <m/s>`, `side <m>`: for the roads below; to the right of the line;
//! - `lanes <-m> <m>`: how far left and right of the line it may pass others
//!   on the roads below (7 m each way unless said);
//! - `road <x>,<y> <x>,<y> ...`: drives along the line; lines in a row are one.
//!   It keeps behind others and passes those that stand or crawl;
//! - `pools`: logs the title's pools once; `near <pool>`: the entries of one
//!   within 60 m, once a second;
//! - `things <m>`: logs what the title keeps within so many metres, by class,
//!   and what of it moves (a pass over memory; it takes a second or two).
//!
//! The file is read again when it changes: its steps then take the place of
//! those left, at once, so a run can be led from outside. The pilot is
//! merged into the keyboard's stand-in pad; nothing goes to the desktop.
//!
//! Places are metres east and north; angles are clockwise from north.

use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

use super::PadState;

#[path = "gameinput_traffic.rs"]
mod traffic;
use traffic::Traffic;

type Point = (f32, f32);
/// How far to the left (negative) and to the right of the line there is road
/// to pass on.
type Lanes = (f32, f32);
const ANY_LANE: Lanes = (-7.0, 7.0);

#[derive(Clone, Debug, PartialEq)]
enum Step {
    At(f64),
    Hold(PadState, f64),
    Walk(Point, f32),
    Board,
    Car,
    Drive { line: Vec<Point>, speed: f32, side: f32, lanes: Lanes },
    Pools,
    Near(u32),
    Things(f32),
}

/// Pad button names of the file.
const BUTTONS: [(&str, u32); 14] = [
    ("Menu", super::MENU),
    ("View", super::VIEW),
    ("A", super::A),
    ("B", super::B),
    ("X", super::X),
    ("Y", super::Y),
    ("Up", super::UP),
    ("Down", super::DOWN),
    ("Left", super::LEFT),
    ("Right", super::RIGHT),
    ("LB", super::LEFT_SHOULDER),
    ("RB", super::RIGHT_SHOULDER),
    ("LS", super::LEFT_STICK),
    ("RS", super::RIGHT_STICK),
];

/// The steps of a file; a line that does not parse is told and left out.
fn parse(text: &str) -> (Vec<Step>, Vec<String>) {
    let (mut steps, mut bad) = (Vec::new(), Vec::new());
    let (mut speed, mut side, mut lanes) = (18.0, 0.0, ANY_LANE);
    // Whether the last line was a road, so that this one goes on with it.
    let mut road = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let number = |n: usize| words.get(n).and_then(|w| w.parse::<f32>().ok()).filter(|v| v.is_finite());
        let on = std::mem::take(&mut road);
        let step = match (words[0], number(1)) {
            ("at", Some(t)) => Some(Step::At(f64::from(t))),
            ("wait", Some(t)) => Some(Step::Hold(PadState::default(), f64::from(t))),
            ("press", _) => words.get(1).and_then(|name| {
                let &(_, buttons) = BUTTONS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name))?;
                Some(Step::Hold(PadState { buttons, ..Default::default() }, f64::from(number(2).unwrap_or(0.3))))
            }),
            ("pad", _) => pad_of(&words[1..]).map(|(pad, s)| Step::Hold(pad, s)),
            ("walk", Some(x)) => number(2).map(|y| Step::Walk((x, y), number(3).unwrap_or(1.5))),
            ("board", _) => Some(Step::Board),
            ("car", _) => Some(Step::Car),
            ("pools", _) => Some(Step::Pools),
            ("near", _) => words
                .get(1)
                .and_then(|w| u32::from_str_radix(w.trim_start_matches("0x"), 16).ok())
                .map(Step::Near),
            ("things", Some(reach)) if reach > 0.0 => Some(Step::Things(reach.min(500.0))),
            ("speed", Some(v)) if v > 0.0 => {
                speed = v;
                continue;
            }
            ("side", Some(v)) => {
                side = v;
                continue;
            }
            ("lanes", Some(left)) if left <= 0.0 && number(2).is_some_and(|right| right >= 0.0) => {
                lanes = (left, number(2).unwrap_or(0.0));
                continue;
            }
            ("road", _) => {
                let points: Option<Vec<Point>> = words[1..]
                    .iter()
                    .map(|w| {
                        let (x, y) = w.split_once(',')?;
                        Some((x.parse().ok()?, y.parse().ok()?))
                    })
                    .collect();
                road = points.is_some();
                match (points, steps.last_mut()) {
                    (Some(more), Some(Step::Drive { line, speed: v, side: s, lanes: l })) if on && (*v, *s, *l) == (speed, side, lanes) => {
                        line.extend(more);
                        continue;
                    }
                    (Some(line), _) => Some(Step::Drive { line, speed, side, lanes }),
                    (None, _) => None,
                }
            }
            _ => None,
        };
        match step {
            Some(step) => steps.push(step),
            None => bad.push(line.to_owned()),
        }
    }
    (steps, bad)
}

/// `lx=0.3 rt=1 1.5`: a pad and how long it is held.
fn pad_of(words: &[&str]) -> Option<(PadState, f64)> {
    let mut pad = PadState::default();
    let (seconds, axes) = words.split_last()?;
    for axis in axes {
        let (name, v) = axis.split_once('=')?;
        let v: f32 = v.parse().ok().filter(|v: &f32| v.is_finite())?;
        *match name {
            "lx" => &mut pad.left_x,
            "ly" => &mut pad.left_y,
            "rx" => &mut pad.right_x,
            "ry" => &mut pad.right_y,
            "lt" => &mut pad.left_trigger,
            "rt" => &mut pad.right_trigger,
            _ => return None,
        } = v.clamp(-1.0, 1.0);
    }
    Some((pad, seconds.parse().ok()?))
}

/// An angle between -pi and pi.
fn turn(a: f32) -> f32 {
    (a + PI).rem_euclid(TAU) - PI
}

/// The direction of a move, clockwise from north.
fn direction((x, y): Point) -> f32 {
    x.atan2(y)
}

fn minus(a: Point, b: Point) -> Point {
    (a.0 - b.0, a.1 - b.1)
}

fn length((x, y): Point) -> f32 {
    x.hypot(y)
}

/// What the title says of the player.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sample {
    place: [f32; 3],
    rows: [[f32; 3]; 3],
}

/// A stopped frame or the last remembered position cannot certify a drive.
#[derive(Default)]
struct FreshFrames {
    last: Option<(u64, f64)>,
    lost: bool,
}

impl FreshFrames {
    /// Err is reported once. Until the first valid sample, give the world up
    /// to eight seconds to load. Sample timing is independent of player speed.
    fn accept(&mut self, t: f64, frame: u64, sample: Option<&Sample>) -> Result<bool, ()> {
        if self.lost {
            return Ok(false);
        }
        if self.last.is_none() && sample.is_none() && t <= 8.0 {
            return Ok(false);
        }
        let valid = sample.is_some_and(|s| {
            s.place.iter().chain(s.rows.iter().flatten()).all(|x| x.is_finite())
        });
        if !valid || frame == 0 || !t.is_finite() || self.last.is_some_and(|(old, at)| {
            frame < old || t < at || t - at > 1.5
        }) {
            self.lost = true;
            return Err(());
        }
        if self.last.is_none_or(|(old, _)| frame > old) {
            self.last = Some((frame, t));
        }
        Ok(true)
    }
}

/// Where the player was lately, and which of the entity's rows points ahead.
#[derive(Default)]
struct Motion {
    /// The places of the last seconds, each with the time it was first seen:
    /// the title moves the player once a frame, we look far more often.
    seen: VecDeque<(f64, Point)>,
    rows: [[f32; 3]; 3],
    /// How often each row, and each turned round, lay along the way made.
    votes: [[u32; 2]; 3],
}

impl Motion {
    fn note(&mut self, t: f64, sample: &Sample) {
        self.rows = sample.rows;
        let place = (sample.place[0], sample.place[1]);
        if self.seen.back().is_none_or(|&(_, last)| length(minus(place, last)) > 0.004) {
            // A jump is the title putting the player somewhere: no way made.
            if self.seen.back().is_some_and(|&(_, last)| length(minus(place, last)) > 25.0) {
                self.seen.clear();
            }
            self.seen.push_back((t, place));
        }
        while self.seen.front().is_some_and(|&(at, _)| t - at > 4.0) && self.seen.len() > 1 {
            self.seen.pop_front();
        }
    }

    fn place(&self) -> Option<Point> {
        self.seen.back().map(|&(_, p)| p)
    }

    /// The way made per second over the last `span` seconds of motion; none
    /// once the player has stood still for 0.4 s.
    fn velocity(&self, t: f64, span: f64) -> Point {
        let Some(&(last, to)) = self.seen.back().filter(|&&(last, _)| t - last < 0.4) else { return (0.0, 0.0) };
        let Some(&(first, from)) = self.seen.iter().rev().take_while(|&&(at, _)| last - at <= span).last() else {
            return (0.0, 0.0);
        };
        let dt = (last - first) as f32;
        let way = minus(to, from);
        if dt < 0.04 { (0.0, 0.0) } else { (way.0 / dt, way.1 / dt) }
    }

    /// How far the player is from where they were `span` seconds ago.
    fn moved(&self, t: f64, span: f64) -> f32 {
        let (Some(&(_, to)), Some(&(_, from))) =
            (self.seen.back(), self.seen.iter().rev().find(|&&(at, _)| t - at >= span).or(self.seen.front()))
        else {
            return 0.0;
        };
        length(minus(to, from))
    }

    /// Learns which row points ahead, while the player surely moves forward.
    fn learn(&mut self, t: f64) {
        let v = self.velocity(t, 0.4);
        if length(v) < 1.2 {
            return;
        }
        for (row, votes) in self.rows.iter().zip(&mut self.votes) {
            let flat = (row[0], row[1]);
            if (0.8..1.2).contains(&length(flat)) {
                let off = turn(direction(flat) - direction(v)).abs();
                votes[0] += u32::from(off < 0.25);
                votes[1] += u32::from(PI - off < 0.25);
            }
        }
    }

    /// Where the player faces, by the row that has pointed ahead most.
    fn facing(&self) -> Option<f32> {
        let of = |n: usize| [(self.votes[n][0], n, 0.0), (self.votes[n][1], n, PI)];
        let (votes, n, round) = (0..3).flat_map(of).max_by_key(|&(votes, ..)| votes)?;
        (votes >= 40).then(|| turn(direction((self.rows[n][0], self.rows[n][1])) + round))
    }
}

/// A line of places with the way along it.
struct Line {
    points: Vec<Point>,
    along: Vec<f32>,
}

impl Line {
    fn new(points: &[Point]) -> Line {
        let mut points = points.to_vec();
        points.dedup_by(|a, b| length(minus(*a, *b)) < 0.05);
        let mut along = Vec::with_capacity(points.len());
        let mut s = 0.0;
        for (n, &p) in points.iter().enumerate() {
            if n > 0 {
                s += length(minus(p, points[n - 1]));
            }
            along.push(s);
        }
        Line { points, along }
    }

    fn length(&self) -> f32 {
        self.along.last().copied().unwrap_or(0.0)
    }

    /// The place `s` metres along; past an end, straight on.
    fn at(&self, s: f32) -> Point {
        let n = self.points.len();
        if n < 2 {
            return self.points.first().copied().unwrap_or_default();
        }
        let k = self.along.partition_point(|&a| a <= s).clamp(1, n - 1);
        let (a, b) = (self.points[k - 1], self.points[k]);
        let f = (s - self.along[k - 1]) / (self.along[k] - self.along[k - 1]);
        (a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f)
    }

    /// The line's direction `s` metres along, over 6 m.
    fn heading(&self, s: f32) -> f32 {
        direction(minus(self.at(s + 3.0), self.at(s - 3.0)))
    }

    /// The place `s` metres along, `side` metres to the right of the line.
    fn beside(&self, s: f32, side: f32) -> Point {
        let ((x, y), h) = (self.at(s), self.heading(s) + PI / 2.0);
        (x + side * h.sin(), y + side * h.cos())
    }

    /// How sharply the line bends there: radians a metre, over 12 m.
    fn bend(&self, s: f32) -> f32 {
        turn(self.heading(s + 6.0) - self.heading(s - 6.0)).abs() / 12.0
    }

    /// The nearest place of the line between `from` and `to` metres: how far
    /// along, and how far `p` lies to its right.
    fn nearest(&self, p: Point, from: f32, to: f32) -> (f32, f32) {
        let mut best = (f32::MAX, from);
        let mut s = from;
        while s <= to {
            let d = length(minus(p, self.at(s)));
            if d < best.0 {
                best = (d, s);
            }
            s += 0.5;
        }
        let way = minus(p, self.at(best.1));
        let off = turn(direction(way) - self.heading(best.1));
        (best.1, if off >= 0.0 { best.0 } else { -best.0 })
    }
}

/// Braking and turning the pilot asks of a car, m/s^2: well inside what a
/// family car on a dry road gives.
const BRAKE: f32 = 4.0;
const SIDEWAYS: f32 = 4.0;

/// Along a road.
struct Drive {
    line: Line,
    speed: f32,
    side: f32,
    lanes: Lanes,
    along: f32,
    /// Where and since when the car has been within a metre.
    anchor: Option<(f64, Point)>,
    /// Backing off until then, with this on the stick.
    back: Option<(f64, f32)>,
    /// Where along the road it got stuck last, how often there, and the way
    /// aside taken for it.
    stuck: (f32, u32),
    aside: f32,
    /// Times in a row that neither way moved the car.
    dead: u32,
    /// Behind someone who stands or crawls since then, and until when to go
    /// on as if nobody were there.
    behind: Option<f64>,
    push: f64,
    said: (f32, f32, f32),
    ahead: Option<traffic::Ahead>,
}

/// What a step does now, and whether it is over.
struct Move {
    pad: PadState,
    over: bool,
    say: Option<String>,
}

impl Move {
    fn go(pad: PadState) -> Move {
        Move { pad, over: false, say: None }
    }
    fn end(say: Option<String>) -> Move {
        Move { pad: PadState::default(), over: true, say }
    }
}

/// Past the title's dead zone of the stick, so that a small turn turns.
fn stick(v: f32) -> f32 {
    const START: f32 = 0.16;
    if v.abs() < 0.01 { 0.0 } else { (START + (1.0 - START) * v.abs().min(1.0)).copysign(v) }
}

impl Drive {
    fn new(line: &[Point], speed: f32, side: f32, lanes: Lanes) -> Drive {
        Drive {
            line: Line::new(line),
            speed,
            side,
            lanes,
            along: 0.0,
            anchor: None,
            back: None,
            stuck: (f32::MIN, 0),
            aside: 0.0,
            dead: 0,
            behind: None,
            push: 0.0,
            said: Default::default(),
            ahead: None,
        }
    }

    /// How long to wait behind someone who stands (a red light turns green)
    /// and behind one who crawls, before passing.
    const STANDS: f64 = 24.0;
    const CRAWLS: f64 = 5.0;
    /// Nobody waits longer than this: whoever it is, on.
    const PATIENCE: f64 = 45.0;

    /// The speed the others leave us, of `wanted`, `off` metres beside the
    /// line; passes one that stands or crawls when a side is free. Says so.
    fn among(&mut self, t: f64, others: &Traffic, off: f32, speed: f32, wanted: f32) -> (f32, Option<String>) {
        let side = self.side + self.aside;
        // On the way to another lane, the one straight ahead still counts.
        let wanted = if (off - side).abs() > 1.0 && t >= self.push {
            others.ahead(&self.line, self.along, off, 25.0).map_or(wanted, |a| a.allows_out().min(wanted))
        } else {
            wanted
        };
        self.ahead = others.ahead(&self.line, self.along, side, 25.0 + speed * 3.0);
        // Back from the side taken, once there is room.
        if self.aside != 0.0 && self.along > self.stuck.0 + 45.0 && others.free(&self.line, self.along, self.side, speed) {
            self.aside = 0.0;
        }
        let Some(ahead) = self.ahead.filter(|_| t >= self.push) else {
            self.behind = None;
            return (wanted, None);
        };
        let left = ahead.allows(speed).min(wanted);
        if ahead.speed > 0.55 * wanted || left > 0.7 * wanted {
            self.behind = None;
            return (left, None);
        }
        let waited = t - *self.behind.get_or_insert(t);
        // One we touch will not go first, and one that is parked not at all.
        let enough = match ahead {
            a if a.parked => 0.0,
            a if a.speed < 1.0 && a.gap > 6.5 => Self::STANDS,
            _ => Self::CRAWLS,
        };
        if waited > Self::PATIENCE {
            (self.push, self.behind) = (t + 6.0, None);
            return (wanted, Some(format!("behind one at {:.0} m/s for {waited:.0} s: on, whoever it is", ahead.speed)));
        }
        if waited > enough {
            // Out to the left first, as one passes here; two lanes over only
            // when nothing else came free.
            let ways = [-3.5, 3.5, 7.0, -7.0].map(|way| way + self.aside);
            let known = if waited > Self::PATIENCE - 8.0 { 4 } else { 2 };
            // Only where there is road: past a tree on the median, a run ended.
            let road = |way: f32| (self.lanes.0..=self.lanes.1).contains(&way);
            if let Some(&way) = ways[..known].iter().find(|&&way| way != self.aside && road(way) && others.free(&self.line, self.along, self.side + way, speed)) {
                (self.aside, self.stuck, self.behind) = (way, (self.along, 0), None);
                // Too close to get out in one go: back a little first, with
                // the nose turned to that side.
                if ahead.gap < 15.0 && speed < 1.5 && others.room_behind(&self.line, self.along, off) {
                    self.back = Some((t + 2.1, 1f32.copysign(-way)));
                }
                let say = format!("behind one at {:.0} m/s, {:.0} m ahead, for {waited:.0} s: passing {way:+.1} m", ahead.speed, ahead.gap);
                return (left.max(3.0), Some(say));
            }
        }
        (left, None)
    }

    /// The speed the road allows here: the least of what each bend ahead
    /// allows, with the way to brake for it.
    fn allowed(&self) -> f32 {
        let bends = (0..16).map(|n| {
            let ahead = n as f32 * 6.0;
            let bend = self.line.bend(self.along + ahead).max(1e-4);
            (SIDEWAYS / bend + 2.0 * BRAKE * (ahead - 4.0).max(0.0)).sqrt()
        });
        bends.fold(self.speed, f32::min).max(3.0)
    }

    fn step(&mut self, t: f64, motion: &Motion, others: &Traffic, last: bool) -> Move {
        let Some(place) = motion.place() else { return Move::go(PadState::default()) };
        let v = motion.velocity(t, 0.5);
        let speed = length(v);
        // Look a little back and well ahead, so that another stretch of the
        // same road close by is not taken for this one.
        let first = self.anchor.is_none();
        let reach = if first { self.line.length() } else { self.along + 45.0 };
        let (along, off) = self.line.nearest(place, (self.along - 8.0).max(0.0), reach.min(self.line.length()));
        self.along = along;
        if along >= self.line.length() - 3.0 - speed * 0.3 {
            return Move::end(Some(format!("the road's end after {:.0} m", self.line.length())));
        }
        let look = (5.0 + speed * 0.9).min(42.0);
        let to = minus(self.line.beside(along + look, self.side + self.aside), place);
        let heading = motion.facing().unwrap_or_else(|| if speed > 1.0 { direction(v) } else { self.line.heading(along) });
        let alpha = turn(direction(to) - heading);
        // The bend that leads through the point ahead, and the sharpest the
        // stick gives at this speed.
        let bend = 2.0 * alpha.sin() / length(to).max(4.0);
        let sharpest = (8.0 / (speed * speed).max(0.1)).min(0.2);
        let wheel = if alpha.abs() > 1.7 { 1f32.copysign(alpha) } else { (bend / sharpest).clamp(-1.0, 1.0) };
        // No faster than the turn now asked for lets it, either.
        let turning = (1.2 * SIDEWAYS / bend.abs().max(1e-4)).sqrt();
        let wanted = if alpha.abs() > 1.0 { 4.0 } else { self.allowed().min(turning).max(3.5) };
        let (wanted, say) = if self.back.is_none() { self.among(t, others, off, speed, wanted) } else { (wanted, None) };
        self.said = (off, speed, wanted);

        if let Some((until, wheel)) = self.back {
            // Far enough is enough: a car gets fast backwards as well.
            let near = self.anchor.is_none_or(|(_, at)| length(minus(place, at)) < 5.0);
            if t < until && near {
                return Move { pad: PadState { left_trigger: 1.0, left_x: stick(wheel), ..Default::default() }, over: false, say };
            }
            self.back = None;
            let gone = self.anchor.is_some_and(|(_, at)| length(minus(place, at)) > 0.8);
            self.dead = if gone { 0 } else { self.dead + 1 };
            self.anchor = Some((t, place));
            if self.dead >= 5 {
                return Move::end(Some("the car moves neither way".into()));
            }
        }
        let (since, at) = *self.anchor.get_or_insert((t, place));
        // A blocked lane change can ask for 1.2 m/s indefinitely. This
        // still applies throttle. Give it more time than a normal start,
        // but keep waiting for traffic in the target lane or behind us.
        let merging = wanted < 2.0;
        let wait = merging
            && (wanted < 0.8 || self.ahead.is_some() || speed >= 0.3 || (off - self.side - self.aside).abs() <= 1.0);
        if length(minus(place, at)) > 1.0 || wait {
            self.anchor = Some((t, place));
        } else if t - since > (if merging { 6.0 } else { 2.5 })
            && (!merging || others.room_behind(&self.line, along, off))
        {
            let again = (along - self.stuck.0).abs() < 25.0;
            self.stuck = (along, if again { self.stuck.1 + 1 } else { 1 });
            // Past it on one side, then the other, then well beyond.
            self.aside = match self.stuck.1 % 4 {
                1 => 0.0,
                2 => 4.0,
                3 => -4.0,
                _ => {
                    self.along = (along + 20.0).min(self.line.length());
                    7.0
                }
            };
            self.anchor = Some((t, place));
            // Backwards, a wheel to the left turns the nose to the right:
            // towards the side it is to pass on.
            let nose = if self.aside == 0.0 { alpha } else { self.aside };
            self.back = Some((t + 2.1, -1f32.copysign(nose)));
            let say = format!("stuck {:.0} m along, time {} there: backing off", along, self.stuck.1);
            return Move { pad: PadState::default(), over: false, say: Some(say) };
        }
        let mut pad = PadState { left_x: stick(wheel), ..Default::default() };
        let ends = last && along > self.line.length() - 5.0 - speed * speed / (2.0 * BRAKE);
        let wanted = if ends { 2.0 } else { wanted };
        let ahead = v.0 * heading.sin() + v.1 * heading.cos();
        if ahead < -0.7 {
            // Still rolling backwards: only the accelerator stops that, the
            // brake is the reverse gear; and the wheel works the other way.
            pad.right_trigger = 1.0;
            pad.left_x = stick(-wheel);
        } else if wanted < 0.8 && speed < 1.2 {
            // The brake would be the reverse gear: the handbrake holds it.
            pad.buttons = super::RIGHT_SHOULDER;
        } else if speed > wanted + 1.0 {
            pad.left_trigger = ((speed - wanted) * 0.2).clamp(0.0, 1.0);
        } else {
            pad.right_trigger = (0.3 + (wanted - speed) * 0.25).clamp(0.0, 1.0);
        }
        Move { pad, over: false, say }
    }
}

/// On foot to a place: the stick is meant from the camera, whose direction
/// is read off the way made with the stick held one way.
struct Walk {
    since: f64,
    camera: Option<f32>,
    /// The stick's direction in the last moments, with their times.
    held: VecDeque<(f64, f32)>,
    /// Round something in the way until then, this far to the side.
    round: Option<(f64, f32)>,
    last_round: f64,
    side: f32,
}

impl Walk {
    fn new(t: f64) -> Walk {
        Walk { since: t, camera: None, held: VecDeque::new(), round: None, last_round: t, side: 1.0 }
    }

    fn step(&mut self, t: f64, motion: &Motion, to: Point, within: f32) -> Move {
        let Some(place) = motion.place() else { return Move::go(PadState::default()) };
        let way = minus(to, place);
        let far = length(way);
        if far <= within {
            return Move::end(Some(format!("there after {:.1} s, {far:.1} m off", t - self.since)));
        }
        if t - self.since > 45.0 {
            return Move::end(Some(format!("not there after 45 s, {far:.1} m off")));
        }
        // The way made over the last 0.45 s belongs to the stick held then.
        let v = motion.velocity(t, 0.45);
        let steady = self.held.iter().filter(|&&(at, _)| t - at < 0.6);
        let held: Vec<f32> = steady.map(|&(_, a)| a).collect();
        if let Some(&now) = held.last()
            && length(v) > 0.7
            && self.held.front().is_some_and(|&(at, _)| t - at >= 0.55)
            && held.iter().all(|&a| turn(a - now).abs() < 0.5)
        {
            let seen = turn(direction(v) - now);
            self.camera = Some(match self.camera {
                Some(camera) => turn(camera + turn(seen - camera) * 0.06),
                None => seen,
            });
        }
        let straight = self.camera.map_or(0.0, |camera| turn(direction(way) - camera));
        // Nothing moves for a second and a half: round it, each side in turn.
        if self.round.is_none() && t - self.last_round > 1.5 && motion.moved(t, 1.2) < 0.25 {
            self.round = Some((t + 0.9, 1.6 * self.side));
            self.side = -self.side;
        }
        let mut angle = straight;
        if let Some((until, aside)) = self.round {
            if t < until {
                angle = turn(straight + aside);
            } else {
                self.round = None;
                self.last_round = t;
            }
        }
        self.held.push_back((t, angle));
        while self.held.front().is_some_and(|&(at, _)| t - at > 0.7) {
            self.held.pop_front();
        }
        let push = if far > 3.0 { 1.0 } else { 0.6 };
        Move::go(PadState { left_x: angle.sin() * push, left_y: angle.cos() * push, ..Default::default() })
    }
}

/// Into the vehicle at hand: the button, time to get in, then a pull back
/// that moves a vehicle and nobody on foot.
struct Board {
    tries: u32,
    since: f64,
    from: Option<Point>,
}

impl Board {
    const PRESS: f64 = 0.6;
    const SIT: f64 = 7.5;
    /// An old car's engine takes three seconds to start.
    const PULL: f64 = 5.0;

    fn step(&mut self, t: f64, motion: &Motion) -> Move {
        let dt = t - self.since;
        if dt < Self::PRESS {
            self.from = None;
            return Move::go(PadState { buttons: super::Y, ..Default::default() });
        }
        if dt < Self::SIT {
            return Move::go(PadState::default());
        }
        let Some(place) = motion.place() else { return Move::go(PadState::default()) };
        let from = *self.from.get_or_insert(place);
        let moved = length(minus(place, from));
        if moved > 0.7 {
            return Move::end(Some(format!("seated: reversing moved {moved:.1} m, try {}", self.tries + 1)));
        }
        if dt < Self::SIT + Self::PULL {
            return Move::go(PadState { left_trigger: 1.0, ..Default::default() });
        }
        self.tries += 1;
        self.since = t;
        if self.tries >= 4 {
            return Move::end(Some("no vehicle moved after 4 tries".into()));
        }
        Move { pad: PadState::default(), over: false, say: Some(format!("not seated, try {}", self.tries + 1)) }
    }
}

/// Into the nearest vehicle that will move.
#[derive(Default)]
struct Car {
    to: Option<Point>,
    walk: Option<Walk>,
    board: Option<Board>,
    /// Those that did not move, or were not reached.
    not: Vec<Point>,
}

impl Car {
    fn step(&mut self, t: f64, motion: &Motion, others: &Traffic) -> Move {
        let Some(place) = motion.place() else { return Move::go(PadState::default()) };
        if let Some(board) = &mut self.board {
            let mut now = board.step(t, motion);
            // Two tries with each.
            if board.tries < 2 && !(now.over && now.say.as_ref().is_some_and(|s| !s.contains("seated"))) {
                return now;
            }
            now.over = false;
            self.not.extend(self.to.take());
            (self.walk, self.board) = (None, None);
            return Move { pad: PadState::default(), over: self.not.len() > 6, say: Some("not this one".into()) };
        }
        let Some(to) = self.to.or_else(|| others.parked(place, &self.not)) else {
            return Move::go(PadState::default());
        };
        if self.to.is_none() {
            self.to = Some(to);
            self.walk = Some(Walk::new(t));
            return Move { pad: PadState::default(), over: false, say: Some(format!("to the vehicle at {:.1},{:.1}", to.0, to.1)) };
        }
        let Some(walk) = &mut self.walk else { return Move::go(PadState::default()) };
        let now = walk.step(t, motion, to, 2.9);
        if !now.over {
            return now;
        }
        if length(minus(place, to)) > 5.0 {
            self.not.extend(self.to.take());
            self.walk = None;
        } else {
            self.board = Some(Board { tries: 0, since: t, from: None });
        }
        Move { pad: PadState::default(), over: false, say: now.say }
    }
}

/// The step under way.
enum Doing {
    Hold,
    Walk(Walk),
    Board(Board),
    Car(Car),
    Drive(Box<Drive>),
}

/// What only the host can do for a step.
#[derive(Debug, PartialEq)]
enum Ask {
    Pools,
    Near(u32),
    Things(f32),
}

#[derive(Default)]
struct Pilot {
    steps: VecDeque<Step>,
    doing: Option<(f64, Doing)>,
    motion: Motion,
    traffic: Traffic,
    /// Steps begun, for the log.
    begun: u32,
    /// Lines for the log, and what the host is asked for.
    say: Vec<String>,
    ask: Vec<Ask>,
    said: f64,
}

impl Pilot {
    /// New steps take the place of those left.
    fn load(&mut self, text: &str) {
        let (steps, bad) = parse(text);
        self.say.push(format!("{} steps", steps.len()));
        self.say.extend(bad.iter().map(|line| format!("not a step, left out: {line}")));
        self.steps = steps.into();
        self.doing = None;
    }

    /// The pad at `t` seconds of the route's clock.
    fn pad(&mut self, t: f64, sample: Option<Sample>) -> PadState {
        if let Some(sample) = sample {
            self.motion.note(t, &sample);
        }
        // Steps that take no time are gone through at once.
        for _ in 0..8 {
            let Some(step) = self.steps.front() else { return PadState::default() };
            if self.doing.is_none() {
                self.begun += 1;
                let doing = match step {
                    Step::Walk(..) => Doing::Walk(Walk::new(t)),
                    Step::Board => Doing::Board(Board { tries: 0, since: t, from: None }),
                    Step::Car => Doing::Car(Car::default()),
                    Step::Drive { line, speed, side, lanes } => Doing::Drive(Box::new(Drive::new(line, *speed, *side, *lanes))),
                    _ => Doing::Hold,
                };
                self.doing = Some((t, doing));
            }
            let Some((since, doing)) = self.doing.as_mut() else { return PadState::default() };
            let now = match (step, doing) {
                (Step::At(at), _) if t < *at => Move::go(PadState::default()),
                (Step::At(_), _) => Move::end(None),
                (Step::Hold(pad, seconds), _) if t - *since < *seconds => Move::go(*pad),
                (Step::Hold(..), _) => Move::end(None),
                (Step::Pools, _) => {
                    self.ask.push(Ask::Pools);
                    Move::end(None)
                }
                (&Step::Near(pool), _) => {
                    self.ask.push(Ask::Near(pool));
                    Move::end(None)
                }
                (&Step::Things(reach), _) => {
                    self.ask.push(Ask::Things(reach));
                    Move::end(None)
                }
                (&Step::Walk(to, within), Doing::Walk(walk)) => {
                    self.motion.learn(t);
                    walk.step(t, &self.motion, to, within)
                }
                (Step::Board, Doing::Board(board)) => board.step(t, &self.motion),
                (Step::Car, Doing::Car(car)) => {
                    self.motion.learn(t);
                    car.step(t, &self.motion, &self.traffic)
                }
                (Step::Drive { .. }, Doing::Drive(drive)) => {
                    if drive.back.is_none() && drive.anchor.is_some_and(|(at, _)| t - at < 0.5) && drive.said.1 > 4.0 {
                        self.motion.learn(t);
                    }
                    let last = !matches!(self.steps.get(1), Some(Step::Drive { .. }));
                    drive.step(t, &self.motion, &self.traffic, last)
                }
                _ => Move::end(None),
            };
            self.say.extend(now.say.map(|say| format!("step {}: {say}", self.begun)));
            if !now.over {
                self.tell(t, &now.pad);
                return now.pad;
            }
            // A failed reverse is not a waypoint. Do not steer towards
            // later roads when neither direction moves the car.
            if matches!(&self.doing, Some((_, Doing::Drive(d))) if d.dead >= 5) {
                self.steps.clear();
                self.doing = None;
                self.say.push("route stopped without reaching the goal".into());
                return PadState::default();
            }
            self.steps.pop_front();
            self.doing = None;
            if self.steps.is_empty() {
                self.say.push("the last step is done".into());
            }
        }
        PadState::default()
    }

    /// Where the player is, twice a second.
    fn tell(&mut self, t: f64, pad: &PadState) {
        if t - self.said < 0.5 {
            return;
        }
        self.said = t;
        let Some((x, y)) = self.motion.place() else { return };
        let v = length(self.motion.velocity(t, 0.5));
        let facing = self.motion.facing().map_or("?".into(), |h| format!("{:.0}", h.to_degrees().rem_euclid(360.0)));
        let what = match &self.doing {
            Some((_, Doing::Drive(d))) => format!(
                "drive {:.0}/{:.0} m, {:+.1} m off, wanted {:.1} m/s{}",
                d.along,
                d.line.length(),
                d.said.0,
                d.said.2,
                d.ahead.map_or(String::new(), |a| format!(", {:.0} m behind one at {:.0} m/s", a.gap, a.speed))
            ),
            Some((_, Doing::Walk(w))) => {
                format!("walk, camera {}", w.camera.map_or("?".into(), |c| format!("{:.0}", c.to_degrees().rem_euclid(360.0))))
            }
            Some((_, Doing::Board(_))) => "board".into(),
            Some((_, Doing::Car(car))) => match (car.to, &car.board) {
                (_, Some(_)) => "car, boarding".into(),
                (Some(to), _) => format!("car, {:.1} m to it", length(minus(to, (x, y)))),
                _ => "car, none seen yet".into(),
            },
            _ => "hold".into(),
        };
        self.say.push(format!(
            "t {t:.1} at {x:.1},{y:.1} {v:.1} m/s facing {facing} step {}: {what}; stick {:.2},{:.2} triggers {:.2},{:.2}",
            self.begun, pad.left_x, pad.left_y, pad.left_trigger, pad.right_trigger
        ));
    }
}

/// The pilot's part of the stand-in pad; nothing unless `VICTORY_PILOT` is set.
#[cfg(windows)]
pub(super) fn pad() -> PadState {
    host::pad()
}

#[cfg(windows)]
mod host {
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};

    use super::{Ask, PadState, Pilot, Sample, length, minus};
    use victory_loader::player;

    /// The image's data, where the title's pointers to its pools lie.
    const DATA: (u32, u32) = (0x0610_0000, 0x0b90_0000);

    struct Live {
        file: String,
        text: String,
        read: Instant,
        /// When the world came up: the first frame with thousands of draws,
        /// as `VICTORY_KEYS_FROM_WORLD` has it.
        world: Option<Instant>,
        pilot: Pilot,
        near: Option<(u32, Instant)>,
        /// When the others' places were last read.
        round: Instant,
        freshness: Option<super::FreshFrames>,
    }

    /// The title's pools of vehicles and of people (`pools`, and `things` for
    /// the addresses, told which: 22 December 2026). What `things` alone
    /// finds has ghosts, entries given back that still look alive.
    const VEHICLES: u32 = 0x0abb_e7d0;
    const PEOPLE: u32 = 0x0abb_e7d8;
    /// How far round the player the others count, in metres, and how far
    /// above and below: neither the birds nor the boats under a bridge.
    const ROUND: f32 = 170.0;
    const ABOVE: f32 = 5.0;

    /// The vehicles and people round `here`.
    fn others(here: [f32; 3]) -> Vec<(usize, super::Point, bool)> {
        let of = |pool: u32, walks: bool| player::places(pool).into_iter().map(move |(at, place)| (at, place, walks));
        of(VEHICLES, false)
            .chain(of(PEOPLE, true))
            .filter(|(_, p, _)| (p[2] - here[2]).abs() < ABOVE && length(minus((p[0], p[1]), (here[0], here[1]))) < ROUND)
            .map(|(at, p, walks)| (at, (p[0], p[1]), walks))
            .collect()
    }

    static LIVE: LazyLock<Option<Mutex<Live>>> = LazyLock::new(|| {
        let file = std::env::var("VICTORY_PILOT").ok().filter(|f| !f.trim().is_empty())?;
        tracing::info!(file, "VICTORY_PILOT: walks and drives by the steps of this file");
        let read = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
        Some(Mutex::new(Live {
            file, text: String::new(), read, world: None, pilot: Pilot::default(), near: None, round: read,
            freshness: None,
        }))
    });

    pub(super) fn pad() -> PadState {
        LIVE.as_ref().map_or_else(PadState::default, |live| super::super::lock(live).pad())
    }

    /// Logs what the title keeps within `reach` metres of the player, by
    /// class, and how far each moved in a second.
    fn things(reach: f32) {
        let started = Instant::now();
        let Some(here) = player::player() else { return };
        let all = player::things(here.entity, here.place, reach);
        let took = started.elapsed();
        std::thread::sleep(Duration::from_secs(1));
        let mut classes = std::collections::BTreeMap::<u32, Vec<(f32, player::Thing)>>::new();
        let now = player::places_now(all.iter().map(|t| (t.at, t.class)));
        for (thing, now) in all.iter().zip(now) {
            let moved = now.map_or(-1.0, |now| length(minus((now[0], now[1]), (thing.place[0], thing.place[1]))));
            classes.entry(thing.class).or_default().push((moved, *thing));
        }
        tracing::info!(
            "pilot: {} things of {} classes within {reach} m of {:.1},{:.1},{:.1} ({:#x}), in {:.2} s",
            all.len(), classes.len(), here.place[0], here.place[1], here.place[2], here.entity, took.as_secs_f32()
        );
        for (class, mut things) in classes {
            things.sort_by(|a, b| b.0.total_cmp(&a.0));
            let text: Vec<String> = things
                .iter()
                .take(10)
                .map(|(moved, t)| {
                    let far = length((t.place[0] - here.place[0], t.place[1] - here.place[1]));
                    format!("{:x} {:.1},{:.1},{:.1} ({far:.0} m, moved {moved:.1})", t.at, t.place[0], t.place[1], t.place[2])
                })
                .collect();
            tracing::info!("pilot: class {class:#x}: {} ({} moved): {}", things.len(), things.iter().filter(|t| t.0 > 0.5).count(), text.join("; "));
        }
    }

    impl Live {
        fn pad(&mut self) -> PadState {
            if self.world.is_none() {
                if victory_gpu::queue::last_presented().1 < 2000 {
                    return PadState::default();
                }
                self.world = Some(Instant::now());
            }
            if self.read.elapsed() >= Duration::from_millis(250) {
                self.read = Instant::now();
                if let Ok(text) = std::fs::read_to_string(&self.file)
                    && text != self.text
                {
                    self.pilot.load(&text);
                    if text.lines().next() == Some("# require-fresh-frames") {
                        self.freshness.get_or_insert_with(super::FreshFrames::default);
                    }
                    self.text = text;
                }
            }
            let t = self.world.map_or(0.0, |w| w.elapsed().as_secs_f64());
            let frame = if self.freshness.is_some() { victory_gpu::queue::last_presented().0 } else { 0 };
            let sample = player::player().map(|p| Sample { place: p.place, rows: p.rows });
            if let Some(fresh) = self.freshness.as_mut()
                && !self.pilot.steps.is_empty()
            {
                match fresh.accept(t, frame, sample.as_ref()) {
                    Ok(true) => {}
                    Ok(false) => return PadState::default(),
                    Err(()) => {
                        tracing::warn!("pilot: paired source lost");
                        return PadState::default();
                    }
                }
            }
            // The title moves them once a frame, of 40 ms and more.
            if let Some(here) = sample.filter(|_| self.round.elapsed() >= Duration::from_millis(25)) {
                self.round = Instant::now();
                self.pilot.traffic.note(t, (here.place[0], here.place[1]), others(here.place));
            }
            let pad = self.pilot.pad(t, sample);
            for line in self.pilot.say.drain(..) {
                if self.freshness.is_some() && line.starts_with("t ") {
                    tracing::info!("pilot: {line} paired_frame={frame}");
                } else {
                    tracing::info!("pilot: {line}");
                }
            }
            for ask in std::mem::take(&mut self.pilot.ask) {
                match ask {
                    Ask::Pools => {
                        std::thread::spawn(|| {
                            let started = Instant::now();
                            let all = player::pools(DATA.0, DATA.1);
                            tracing::info!(pools = all.len(), seconds = started.elapsed().as_secs_f32(), "pilot: the title's pools");
                            for p in all {
                                tracing::info!("pilot: pool {:#x}: {} of {} entries of {:#x} bytes", p.at, p.used, p.capacity, p.size);
                            }
                        });
                    }
                    Ask::Near(pool) => self.near = Some((pool, Instant::now())),
                    Ask::Things(reach) => drop(std::thread::spawn(move || things(reach))),
                }
            }
            if let Some((pool, since)) = &mut self.near
                && since.elapsed() >= Duration::from_secs(1)
                && let Some(here) = self.pilot.motion.place()
            {
                *since = Instant::now();
                let mut all: Vec<_> = player::places(*pool)
                    .into_iter()
                    .map(|(entity, [x, y, z])| (length(minus((x, y), here)), entity, x, y, z))
                    .filter(|&(far, ..)| far < 60.0)
                    .collect();
                all.sort_by(|a, b| a.0.total_cmp(&b.0));
                let text: Vec<String> =
                    all.iter().take(12).map(|&(far, e, x, y, z)| format!("{e:x} {x:.1},{y:.1},{z:.1} ({far:.0} m)")).collect();
                tracing::info!("pilot: {} entries of pool {pool:#x} within 60 m: {}", all.len(), text.join("; "));
            }
            pad
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_samples_allow_still_positions_but_not_stale_frames() {
        let mut watch = FreshFrames::default();
        let s = Some(&Sample::default());
        assert_eq!(watch.accept(1.0, 8, None), Ok(false));
        assert_eq!(watch.accept(1.5, 8, s), Ok(true));
        assert_eq!(watch.accept(2.5, 8, s), Ok(true));
        assert_eq!(watch.accept(2.8, 10, s), Ok(true));
        assert_eq!(watch.accept(4.0, 10, s), Ok(true));
        assert_eq!(watch.accept(4.4, 10, s), Err(()));
        assert_eq!(watch.accept(4.5, 11, s), Ok(false));
    }

    #[test]
    fn strict_samples_reject_loss_time_gaps_and_bad_player_values() {
        let good = Sample::default();
        let mut bad = good;
        bad.rows[0][1] = f32::NAN;
        for (time, frame, sample) in [
            (1.2, 20, None),
            (1.3, 21, Some(&bad)),
            (1.4, 19, Some(&good)),
            (3.0, 22, Some(&good)),
            (0.9, 23, Some(&good)),
        ] {
            let mut watch = FreshFrames::default();
            assert_eq!(watch.accept(1.0, 20, Some(&good)), Ok(true));
            assert_eq!(watch.accept(time, frame, sample), Err(()));
            assert!(watch.lost);
        }
        assert_eq!(FreshFrames::default().accept(8.1, 25, None), Err(()));
    }

    #[test]
    fn a_file_is_read_as_steps() {
        let text = "# to the car\nat 24\nwalk -10.5 20 1.2\nboard\npress y 0.6\npad rt=1 lx=-0.5 1.5\nspeed 20\nside 1.5\n\
                    road 0,0 10,0\nroad 20,5\nwait 2\nroad 30,5 40,5\nnear 0xabc\nthings 80\ncar\nnonsense\npress Q\nroad 1;2\n";
        let (steps, bad) = parse(text);
        assert_eq!(steps[0], Step::At(24.0));
        assert_eq!(steps[1], Step::Walk((-10.5, 20.0), 1.2));
        assert_eq!(steps[2], Step::Board);
        assert_eq!(steps[3], Step::Hold(PadState { buttons: super::super::Y, ..Default::default() }, f64::from(0.6f32)));
        let Step::Hold(pad, seconds) = &steps[4] else { panic!("{:?}", steps[4]) };
        assert_eq!((pad.right_trigger, pad.left_x, *seconds), (1.0, -0.5, 1.5));
        assert_eq!(steps[5], Step::Drive { line: vec![(0.0, 0.0), (10.0, 0.0), (20.0, 5.0)], speed: 20.0, side: 1.5, lanes: ANY_LANE });
        assert_eq!(steps[7], Step::Drive { line: vec![(30.0, 5.0), (40.0, 5.0)], speed: 20.0, side: 1.5, lanes: ANY_LANE });
        assert_eq!(steps[8], Step::Near(0xabc));
        assert_eq!(steps[9], Step::Things(80.0));
        assert_eq!(steps[10], Step::Car);
        assert_eq!(steps.len(), 11);
        assert_eq!(bad, ["nonsense", "press Q", "road 1;2"]);
        // Lanes are a road's own: another range starts another drive.
        let (steps, bad) = parse("lanes -3.6 0\nroad 0,0 9,0\nlanes 0 3.6\nroad 9,0 20,0\nlanes 2 3\nlanes -1");
        assert_eq!(bad, ["lanes 2 3", "lanes -1"]);
        let lanes: Vec<Lanes> = steps.iter().filter_map(|s| if let Step::Drive { lanes, .. } = s { Some(*lanes) } else { None }).collect();
        assert_eq!(lanes, [(-3.6, 0.0), (0.0, 3.6)]);
    }

    #[test]
    fn a_line_knows_its_places() {
        let line = Line::new(&[(0.0, 0.0), (0.0, 0.0), (0.0, 100.0), (100.0, 100.0)]);
        assert_eq!(line.length(), 200.0);
        assert_eq!(line.at(50.0), (0.0, 50.0));
        assert_eq!(line.at(150.0), (50.0, 100.0));
        assert_eq!(line.at(210.0), (110.0, 100.0), "straight on past the end");
        // North, so the right is east.
        let (x, y) = line.beside(50.0, 2.0);
        assert!((x - 2.0).abs() < 1e-3 && (y - 50.0).abs() < 1e-3, "{x} {y}");
        let (s, off) = line.nearest((3.0, 40.0), 0.0, 100.0);
        assert!((s - 40.0).abs() < 0.6 && (off - 3.0).abs() < 0.1, "{s} {off}");
        assert!(line.nearest((-3.0, 40.0), 0.0, 100.0).1 < 0.0);
        assert!(line.bend(50.0) < 1e-3 && line.bend(100.0) > 0.1);
    }

    /// A car as the pilot sees it: a frame every 70 ms, the pad read once a
    /// frame, the wheels turning at a limited rate, and the entity's rows.
    struct Car {
        at: Point,
        heading: f32,
        speed: f32,
        wheel: f32,
        pad: PadState,
        /// Nothing passes here: a wall as a circle.
        wall: Option<(Point, f32)>,
    }

    impl Car {
        fn frame(&mut self, pad: PadState, dt: f32) {
            // One frame late, as the title reads it.
            let pad = std::mem::replace(&mut self.pad, pad);
            let push = if pad.right_trigger > 0.0 { pad.right_trigger * 6.0 } else { 0.0 };
            let pull = if pad.left_trigger > 0.0 { pad.left_trigger * if self.speed > 0.3 { 8.0 } else { 3.0 } } else { 0.0 };
            self.speed += (push - pull - 0.02 * self.speed * self.speed.abs().max(1.0) * 0.3) * dt;
            self.speed = self.speed.max(-14.0);
            let stick = if pad.left_x.abs() < 0.14 { 0.0 } else { (pad.left_x.abs() - 0.14).copysign(pad.left_x) / 0.86 };
            self.wheel += (stick - self.wheel).clamp(-3.0 * dt, 3.0 * dt);
            // A car that turns a third less than the pilot believes.
            let sharpest = (5.5 / (self.speed * self.speed).max(0.1)).min(0.16);
            self.heading = turn(self.heading + self.speed * self.wheel * sharpest * dt);
            let to = (self.at.0 + self.heading.sin() * self.speed * dt, self.at.1 + self.heading.cos() * self.speed * dt);
            let (inside, before) = match self.wall {
                Some((wall, r)) => (length(minus(to, wall)) < r, length(minus(self.at, wall)) < length(minus(to, wall))),
                None => (false, true),
            };
            if inside && !before {
                // Slowed at once, and pushed along rather than through it.
                self.speed *= 0.2;
            } else {
                self.at = to;
            }
        }

        fn sample(&self) -> Sample {
            let (s, c) = self.heading.sin_cos();
            // Right, ahead, up: the pilot finds out by itself which is which.
            Sample { place: [self.at.0, self.at.1, 0.0], rows: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]] }
        }
    }

    /// Runs the pilot in a car for at most `seconds`: how far off the line
    /// it came at speed at the worst, its top speed, and when it was done.
    fn drive(car: &mut Car, pilot: &mut Pilot, line: &Line, seconds: f64) -> (f32, f32, Option<f64>) {
        let (mut worst, mut top, mut pad) = (0f32, 0f32, PadState::default());
        for n in 0..(seconds / 0.01) as u64 {
            let t = n as f64 * 0.01;
            if n % 7 == 0 {
                car.frame(pad, 0.07);
            }
            pad = pilot.pad(t, Some(car.sample()));
            if pilot.steps.is_empty() {
                return (worst, top, Some(t));
            }
            if std::env::var_os("PILOT_SHOW").is_some() && n % 50 == 0 {
                let (s, off) = line.nearest(car.at, 0.0, line.length());
                eprintln!("{t:6.1} s {:7.1},{:7.1} v {:5.1} along {s:6.1} off {off:5.1} h {:4.0} wheel {:5.2} pad {:5.2} rt {:4.2} lt {:4.2} {:?}", car.at.0, car.at.1, car.speed, car.heading.to_degrees(), car.wheel, pad.left_x, pad.right_trigger, pad.left_trigger, pilot.say.last().filter(|s| s.contains("stuck")));
            }
            top = top.max(car.speed);
            if car.speed > 5.0 {
                worst = worst.max(line.nearest(car.at, 0.0, line.length()).1.abs());
            }
        }
        (worst, top, None)
    }

    fn road() -> Vec<Point> {
        // Out of a lot, a sharp right, a long bend and a straight of 700 m.
        let mut points: Vec<Point> = (0..=4).map(|n| (0.0, n as f32 * 8.0)).collect();
        points.extend((1..=6).map(|n| (n as f32 * 10.0, 32.0)));
        for n in 1..=30 {
            let a = n as f32 * 0.03;
            points.push((60.0 + 300.0 * a.sin(), 32.0 - 300.0 * (1.0 - a.cos())));
        }
        let (a, b) = (points[points.len() - 2], points[points.len() - 1]);
        let d = minus(b, a);
        points.extend((1..=78).map(|n| (b.0 + d.0 * n as f32, b.1 + d.1 * n as f32)));
        points
    }

    fn car(at: Point) -> Car {
        Car { at, heading: 0.3, speed: 0.0, wheel: 0.0, pad: PadState::default(), wall: None }
    }

    #[test]
    fn a_road_is_driven_to_its_end() {
        let points = road();
        let mut pilot = Pilot::default();
        pilot.steps = vec![Step::Drive { line: points.clone(), speed: 24.0, side: 0.0, lanes: ANY_LANE }].into();
        let line = Line::new(&points);
        let (worst, top, done) = drive(&mut car((1.0, -2.0)), &mut pilot, &line, 150.0);
        let done = done.expect("the end of the road");
        assert!(worst < 4.0, "{worst:.1} m off the line at the worst");
        assert!(top > 20.0, "no faster than {top:.1} m/s");
        assert!(done < 100.0, "{done:.0} s for {:.0} m", line.length());
        assert_eq!(pilot.motion.facing().map(|h| turn(h - 0.0).abs() < TAU), Some(true), "the row that points ahead is known");
    }

    #[test]
    fn a_car_against_a_wall_gets_round_it() {
        let points: Vec<Point> = (0..=20).map(|n| (0.0, n as f32 * 10.0)).collect();
        let mut pilot = Pilot::default();
        pilot.steps = vec![Step::Drive { line: points.clone(), speed: 15.0, side: 0.0, lanes: ANY_LANE }].into();
        let mut car = car((0.2, 0.0));
        car.wall = Some(((0.0, 80.0), 2.5));
        let (_, _, done) = drive(&mut car, &mut pilot, &Line::new(&points), 120.0);
        assert!(pilot.say.iter().any(|s| s.contains("stuck")), "it did meet the wall");
        assert!(done.is_some(), "still at {:?}", car.at);
    }

    /// A straight road of 600 m among others, each a place, a speed at a
    /// time and nothing else: the nearest the car came to one, how long it
    /// stood, and when it was at the end.
    fn among(others: &[(Point, fn(f64) -> Point)], seconds: f64) -> (f32, f64, Option<f64>, Pilot) {
        let points: Vec<Point> = (0..=60).map(|n| (0.0, n as f32 * 10.0)).collect();
        let mut pilot = Pilot::default();
        pilot.steps = vec![Step::Drive { line: points, speed: 18.0, side: 0.0, lanes: ANY_LANE }].into();
        let mut car = Car { at: (0.0, 1.0), heading: 0.0, speed: 0.0, wheel: 0.0, pad: PadState::default(), wall: None };
        let mut them: Vec<Point> = others.iter().map(|o| o.0).collect();
        let (mut nearest, mut stood, mut pad) = (f32::MAX, 0.0, PadState::default());
        for n in 0..(seconds / 0.01) as u64 {
            let t = n as f64 * 0.01;
            if n % 7 == 0 {
                car.frame(pad, 0.07);
                if pad.buttons & super::super::RIGHT_SHOULDER != 0 {
                    car.speed = 0.0;
                }
                for (at, (_, speed)) in them.iter_mut().zip(others) {
                    let v = speed(t);
                    *at = (at.0 + v.0 * 0.07, at.1 + v.1 * 0.07);
                    // As boxes 2 m wide and 5 m long.
                    let way = minus(*at, car.at);
                    nearest = nearest.min((way.0.abs() - 2.0).max(way.1.abs() - 5.0));
                }
                stood += if car.speed.abs() < 0.5 { 0.07 } else { 0.0 };
                let seen = them.iter().enumerate().map(|(k, &at)| (k + 1, at, false));
                pilot.traffic.note(t, car.at, seen.chain([(0, car.at, false)]));
            }
            pad = pilot.pad(t, Some(car.sample()));
            if pilot.steps.is_empty() {
                return (nearest, stood, Some(t), pilot);
            }
        }
        (nearest, stood, None, pilot)
    }

    #[test]
    fn a_lane_change_at_crawl_speed_can_still_get_stuck() {
        // The planned lane is clear but a vehicle in the current lane
        // limits allows_out() to 1.2 m/s. The car must actually travel.
        for (rolling, blocked, recover) in [(false, false, true), (true, false, false), (false, true, false)] {
            let mut drive = Drive::new(&[(0.0, 0.0), (0.0, 300.0)], 30.0, 0.0, ANY_LANE);
            let mut motion = Motion::default();
            let mut traffic = Traffic::default();
            for n in 0..=100 {
                let t = n as f64 / 10.0;
                let y = 100.0 + if rolling { t as f32 * 0.5 } else { 0.0 };
                let at = (3.1, y);
                motion.seen.push_back((t, at));
                let front = (1, (3.1, 107.0), false);
                let rear = (2, (3.1, 94.0), false);
                traffic.note(t, at, [front].into_iter().chain(blocked.then_some(rear)));
                let now = drive.step(t, &motion, &traffic, false);
                if n == 20 {
                    assert!((drive.said.2 - 1.2).abs() < 0.01);
                    assert!(now.pad.right_trigger > 0.0);
                }
                if drive.back.is_some() {
                    assert!(t >= 6.0);
                    break;
                }
            }
            assert_eq!(drive.back.is_some(), recover, "rolling {rolling}, blocked {blocked}");
        }
    }

    #[test]
    fn a_car_that_cannot_move_never_skips_to_a_later_road() {
        let mut pilot = Pilot::default();
        pilot.load("road 0,0 0,300\nroad 0,300 100,300");
        for n in 0..400 {
            let t = n as f64 / 10.0;
            pilot.motion.seen.push_back((t, (0.0, 15.0)));
            pilot.pad(t, None);
        }
        assert_eq!(pilot.begun, 1);
        assert!(pilot.steps.is_empty());
        assert!(pilot.say.iter().any(|s| s.contains("route stopped")));
        assert_eq!(pilot.pad(50.0, None), PadState::default());
    }

    #[test]
    fn a_red_light_is_waited_out_behind_others() {
        // Two stand for 20 s, then go on at 15 m/s; more come the other way.
        let go = |t: f64| if t < 20.0 { (0.0, 0.0) } else { (0.0, 15.0) };
        let (nearest, stood, done, pilot) =
            among(&[((0.0, 150.0), go), ((0.2, 158.0), go), ((-3.6, 400.0), |_| (0.0, -14.0))], 120.0);
        assert!(nearest > 0.0, "touched one: {nearest:.1} m, {:?}", pilot.say.iter().filter(|s| !s.starts_with('t')).collect::<Vec<_>>());
        assert!(stood > 5.0 && done.is_some(), "stood {stood:.0} s, done {done:?}");
        assert!(!pilot.say.iter().any(|s| s.contains("passing") || s.contains("stuck")), "{:?}", pilot.say.iter().filter(|s| s.contains("step")).next());
    }

    #[test]
    fn one_that_never_goes_is_passed_when_the_other_lane_is_free() {
        // One is parked on the right, and one comes the other way just when
        // the wait is over.
        let (nearest, _, done, pilot) =
            among(&[((0.0, 150.0), |_| (0.0, 0.0)), ((3.6, 148.0), |_| (0.0, 0.0)), ((-3.6, 700.0), |_| (0.0, -14.0))], 150.0);
        assert!(nearest > 0.0, "touched one: {nearest:.1} m");
        assert!(pilot.say.iter().any(|s| s.contains("passing -3.5")), "{:?}", pilot.say.iter().filter(|s| !s.starts_with('t')).collect::<Vec<_>>());
        assert!(done.is_some_and(|t| t < 90.0), "{done:?}");
    }

    #[test]
    fn one_parked_at_the_edge_is_passed_without_a_stop() {
        let (nearest, stood, done, _) = among(&[((1.7, 150.0), |_| (0.0, 0.0)), ((1.5, 320.0), |_| (0.0, 0.0))], 100.0);
        assert!(nearest > 0.0 && stood < 1.0 && done.is_some_and(|t| t < 50.0), "{nearest:.1} m, stood {stood:.0} s, {done:?}");
    }

    #[test]
    fn one_that_crawls_is_passed_soon() {
        let (nearest, stood, done, _) = among(&[((0.0, 60.0), |_| (0.0, 4.0))], 100.0);
        assert!(nearest > 0.0 && stood < 3.0 && done.is_some_and(|t| t < 60.0), "{nearest:.1} m, stood {stood:.0} s, {done:?}");
    }

    #[test]
    fn a_walk_finds_the_camera_and_the_place() {
        // The camera looks 2 radians off and turns slowly after the player.
        let (mut at, mut heading, mut camera) = ((5.0f32, 5.0f32), 0.0f32, 2.0f32);
        let mut pilot = Pilot::default();
        pilot.steps = vec![Step::Walk((-14.0, 21.0), 1.5)].into();
        let mut pad = PadState::default();
        for n in 0..4000 {
            let t = n as f64 * 0.01;
            if n % 7 == 0 {
                let push = pad.left_x.hypot(pad.left_y);
                if push > 0.2 {
                    let to = camera + pad.left_x.atan2(pad.left_y);
                    heading += turn(to - heading).clamp(-0.4, 0.4);
                    at = (at.0 + heading.sin() * push * 1.6 * 0.07, at.1 + heading.cos() * push * 1.6 * 0.07);
                }
                camera += turn(heading - camera) * 0.01;
            }
            let (s, c) = heading.sin_cos();
            let rows = [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]];
            pad = pilot.pad(t, Some(Sample { place: [at.0, at.1, 1.0], rows }));
            if pilot.steps.is_empty() {
                assert!(length(minus(at, (-14.0, 21.0))) < 1.6);
                assert!(t < 32.0, "{t:.0} s for 25 m at 1.6 m/s");
                return;
            }
        }
        panic!("still at {at:?}, {:?}", pilot.say.last());
    }

    #[test]
    fn boarding_is_told_by_reversing() {
        let mut pilot = Pilot::default();
        pilot.steps = vec![Step::Board].into();
        // The first press misses the car, the second gets in.
        let (mut y, mut presses, mut held) = (0.0f32, 0, false);
        for n in 0..6000 {
            let t = n as f64 * 0.01;
            let pad = pilot.pad(t, Some(Sample { place: [0.0, y, 0.0], ..Default::default() }));
            let down = pad.buttons & super::super::Y != 0;
            presses += u32::from(down && !held);
            held = down;
            if presses >= 2 && pad.left_trigger > 0.0 {
                y -= 0.02;
            }
            if pilot.steps.is_empty() {
                assert_eq!(presses, 2);
                assert!(pilot.say.iter().any(|s| s.contains("seated") && s.contains("try 2")), "{:?}", pilot.say);
                return;
            }
        }
        panic!("never seated: {:?}", pilot.say.last());
    }

    #[test]
    fn the_nearest_car_that_moves_is_taken() {
        // Locked ones at 6 and 12 m, a good one at 15 m.
        let cars = [(6.0, 0.0), (0.0, 12.0), (-14.0, 5.0)];
        let (mut at, mut heading) = ((0.0f32, 0.0f32), 0.0f32);
        let mut pilot = Pilot::default();
        pilot.steps = vec![Step::Car].into();
        let (mut pad, mut seated) = (PadState::default(), None);
        for n in 0..14_000 {
            let t = n as f64 * 0.01;
            if n % 7 == 0 {
                let push = pad.left_x.hypot(pad.left_y);
                if push > 0.2 && seated.is_none() {
                    heading += turn(pad.left_x.atan2(pad.left_y) - heading).clamp(-0.4, 0.4);
                    at = (at.0 + heading.sin() * push * 1.6 * 0.07, at.1 + heading.cos() * push * 1.6 * 0.07);
                }
                if pad.buttons & super::super::Y != 0 && length(minus(at, cars[2])) < 3.5 {
                    seated = Some(());
                }
                if seated.is_some() && pad.left_trigger > 0.0 {
                    at.1 -= 0.1;
                }
                pilot.traffic.note(t, at, cars.iter().enumerate().map(|(k, &c)| (k, c, false)));
            }
            let (s, c) = heading.sin_cos();
            pad = pilot.pad(t, Some(Sample { place: [at.0, at.1, 1.0], rows: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]] }));
            if pilot.steps.is_empty() {
                assert!(seated.is_some() && pilot.say.iter().filter(|s| s.contains("not this one")).count() == 2, "{:?}", pilot.say);
                return;
            }
        }
        panic!("never seated: {:?}", pilot.say.iter().filter(|s| s.starts_with("step")).collect::<Vec<_>>());
    }

    #[test]
    fn a_new_file_takes_over_at_once() {
        let mut pilot = Pilot::default();
        pilot.load("wait 100\npress A");
        assert_eq!(pilot.pad(0.0, None), PadState::default());
        pilot.load("pad rt=0.5 1\nwait 1");
        assert_eq!(pilot.pad(0.1, None).right_trigger, 0.5);
        assert_eq!(pilot.pad(1.2, None), PadState::default());
    }
}
