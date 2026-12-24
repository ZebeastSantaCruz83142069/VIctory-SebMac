//! macOS port, for the lab: the others on the road, for the pilot
//! (`gameinput_pilot.rs`, whose child this is).
//!
//! Why: without it the pilot ran into the back of whatever stood at a red
//! light, and wrecked its car within one to two kilometres (two runs of
//! 22 December 2026). It follows a car ahead, waits behind one that stands,
//! and passes on a side that is free when it has waited long enough.

use std::collections::{HashMap, VecDeque};

use super::{Line, Point, length, minus};

/// Sideways, from middle to middle: nearer than this is in the way. Lanes
/// are 3.3 m and more, a lorry is 2.6 m wide.
const WIDTH: f32 = 2.4;
const WALKER: f32 = 1.6;
/// From middle to middle along the road, standing behind another.
const GAP: f32 = 9.5;
/// Braking behind another, m/s^2.
const BRAKE: f32 = 3.0;

/// Another vehicle, or someone on foot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Other {
    pub at: Point,
    pub speed: Point,
    pub walks: bool,
    /// Has stood in one place for as long as we have seen it.
    pub parked: bool,
}

/// Where one was lately: each place with the time it was first seen.
struct Track {
    seen: VecDeque<(f64, Point)>,
    walks: bool,
    first: (f64, Point),
    went: bool,
}

impl Track {
    fn other(&self, t: f64) -> Option<Other> {
        let &(last, at) = self.seen.back()?;
        let speed = match self.seen.front() {
            // No frame of the title's takes half a second.
            Some(&(first, from)) if last > first && t - last < 0.5 => {
                let (way, dt) = (minus(at, from), (last - first) as f32);
                (way.0 / dt, way.1 / dt)
            }
            _ => (0.0, 0.0),
        };
        Some(Other { at, speed, walks: self.walks, parked: !self.went && t - self.first.0 > 1.0 })
    }
}

/// Everything else on the road.
#[derive(Default)]
pub(super) struct Traffic {
    tracks: HashMap<usize, Track>,
    now: Vec<Other>,
    /// The vehicle the player sits in or stands beside.
    beside: Option<Other>,
}

/// What is in the way first: how far ahead, and its speed along the road.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ahead {
    pub gap: f32,
    pub speed: f32,
    /// Parked at the edge of our lane: not one who waits at a red light.
    pub parked: bool,
}

impl Traffic {
    /// Who is where at `t`: a number for each, its place, and whether it is
    /// on foot. Those not named are gone. `me` is the player's place: their
    /// own car, the one nearest to it, is left out.
    pub(super) fn note(&mut self, t: f64, me: Point, others: impl IntoIterator<Item = (usize, Point, bool)>) {
        let mut gone = std::mem::take(&mut self.tracks);
        for (who, place, walks) in others {
            let mut track = gone.remove(&who).unwrap_or(Track { seen: VecDeque::new(), walks, first: (t, place), went: false });
            let last = track.seen.back().map(|&(_, at)| at);
            if last.is_some_and(|last| length(minus(place, last)) > 12.0) {
                // The title gave the entry to another.
                track.seen.clear();
                (track.first, track.went) = ((t, place), false);
            }
            track.went |= length(minus(place, track.first.1)) > 0.5;
            if last.is_none_or(|last| length(minus(place, last)) > 0.01) || track.seen.is_empty() {
                track.seen.push_back((t, place));
            }
            while track.seen.len() > 1 && t - track.seen[0].0 > 0.5 {
                track.seen.pop_front();
            }
            self.tracks.insert(who, track);
        }
        self.now.clear();
        self.now.extend(self.tracks.values().filter_map(|track| track.other(t)));
        let far = |o: &Other| length(minus(o.at, me));
        let mine = (0..self.now.len()).min_by(|&a, &b| far(&self.now[a]).total_cmp(&far(&self.now[b])));
        self.beside = None;
        if let Some(mine) = mine.filter(|&n| far(&self.now[n]) < 2.4) {
            self.beside = Some(self.now.swap_remove(mine)).filter(|o| !o.walks);
            // And whoever sits in it.
            self.now.retain(|o| !o.walks || far(o) > 2.0);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.now.len()
    }

    /// The vehicle that stands nearest to `me`, but for those at `not`.
    pub(super) fn parked(&self, me: Point, not: &[Point]) -> Option<Point> {
        self.now
            .iter()
            .chain(&self.beside)
            .filter(|o| !o.walks && length(o.speed) < 0.3 && not.iter().all(|&at| length(minus(at, o.at)) > 1.0))
            .map(|o| o.at)
            .min_by(|&a, &b| length(minus(a, me)).total_cmp(&length(minus(b, me))))
    }

    /// Everyone near the road from `back` metres behind to `on` ahead: how
    /// far along from us, how far beside the line, the speed along it, and
    /// who.
    fn near(&self, line: &Line, along: f32, back: f32, on: f32) -> impl Iterator<Item = (f32, f32, f32, &Other)> {
        let (middle, reach) = (line.at(along + (on - back) / 2.0), (on + back) / 2.0 + 15.0);
        self.now.iter().filter(move |o| length(minus(o.at, middle)) < reach).filter_map(move |o| {
            // Straight on before the line's start and past its end.
            let (s, off) = line.nearest(o.at, along - back, along + on);
            let h = line.heading(s);
            let inside = s > along - back && s < along + on;
            inside.then_some((s - along, off, o.speed.0 * h.sin() + o.speed.1 * h.cos(), o))
        })
    }

    /// The first in the way of a car that goes `side` metres beside the line.
    pub(super) fn ahead(&self, line: &Line, along: f32, side: f32, on: f32) -> Option<Ahead> {
        self.near(line, along, 0.0, on)
            .filter(|&(gap, off, _, o)| gap > 1.5 && (off - side).abs() < if o.walks { WALKER } else { WIDTH })
            .map(|(gap, off, speed, o)| Ahead { gap: if o.walks { gap + 3.5 } else { gap }, speed, parked: o.parked && (off - side).abs() > 1.2 })
            .min_by(|a, b| a.gap.total_cmp(&b.gap))
    }

    /// Whether there is room to back off a few metres.
    pub(super) fn room_behind(&self, line: &Line, along: f32, side: f32) -> bool {
        self.near(line, along, 30.0, 0.0).all(|(gap, off, v, _)| (off - side).abs() >= WIDTH || gap > -1.0 || gap < -13.0 - 2.0 * v.max(0.0))
    }

    /// Whether a car at `speed` can go on `side` metres beside the line:
    /// nobody beside it or shortly ahead, nobody coming up faster from
    /// behind, and nobody coming the other way soon.
    pub(super) fn free(&self, line: &Line, along: f32, side: f32, speed: f32) -> bool {
        self.near(line, along, 40.0, 130.0).all(|(gap, off, v, o)| {
            if (off - side).abs() >= if o.walks { WALKER } else { WIDTH + 0.2 } {
                return true;
            }
            let clear = if v < -1.5 { 30.0 + 5.0 * (speed.max(8.0) - v) } else { 26.0 };
            gap > clear || gap < -9.0 - 3.0 * (v - speed).max(0.0)
        })
    }
}

impl Ahead {
    /// The fastest a car may go that is about to leave its lane behind it.
    pub(super) fn allows_out(&self) -> f32 {
        self.speed.max(0.0) + ((self.gap - 6.5) * 0.5).clamp(1.2, 30.0)
    }

    /// The fastest a car at `speed` may go behind it.
    pub(super) fn allows(&self, speed: f32) -> f32 {
        // One that comes towards us is as good as a wall that comes nearer.
        let (theirs, gap) = (self.speed.max(0.0), self.gap + self.speed.min(0.0) * 1.5);
        let free = gap - GAP - 0.3 * speed;
        if free <= 0.0 { (theirs - 1.5).max(0.0) } else { (theirs * theirs + 2.0 * BRAKE * free).sqrt() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn straight() -> Line {
        Line::new(&[(0.0, 0.0), (0.0, 500.0)])
    }

    /// `others` as seen over half a second, by their places and speeds.
    fn seen(others: &[(Point, Point, bool)]) -> Traffic {
        let mut traffic = Traffic::default();
        for n in 0..6 {
            let t = f64::from(n) * 0.08;
            let at = |(p, v, _): &(Point, Point, bool)| (p.0 + v.0 * t as f32, p.1 + v.1 * t as f32);
            traffic.note(t, (0.0, 100.0), others.iter().enumerate().map(|(k, o)| (k, at(o), o.2)));
        }
        traffic
    }

    #[test]
    fn the_first_in_the_way_counts() {
        let t = seen(&[
            ((0.4, 100.5), (0.0, 0.1), false), // our own
            ((0.3, 130.0), (0.0, 8.0), false),
            ((3.5, 115.0), (0.0, 0.0), false), // the next lane
            ((0.0, 160.0), (0.0, 0.0), false),
        ]);
        let ahead = t.ahead(&straight(), 100.0, 0.0, 80.0).expect("a car");
        assert!((ahead.gap - 33.2).abs() < 0.6 && (ahead.speed - 8.0).abs() < 0.2, "{ahead:?}");
        assert!(t.ahead(&straight(), 100.0, 3.5, 80.0).expect("the standing one").speed < 0.1);
        assert_eq!(t.ahead(&straight(), 100.0, -3.5, 80.0), None);
        assert_eq!(t.len(), 3);
        // On foot: the nearest that stands, whichever it is.
        assert_eq!(t.parked((0.0, 100.0), &[]).map(|p| p.0), Some(0.4));
        assert_eq!(t.parked((0.0, 100.0), &[(0.4, 100.5)]), Some((3.5, 115.0)));
    }

    #[test]
    fn a_side_is_free_or_not() {
        let line = straight();
        let free = |o: &[(Point, Point, bool)], side: f32| seen(o).free(&line, 100.0, side, 5.0);
        let standing = ((0.0, 112.0), (0.0, 0.0), false);
        assert!(free(&[standing], -3.5));
        assert!(!free(&[standing, ((-3.4, 104.0), (0.0, 1.0), false)], -3.5), "beside us");
        assert!(!free(&[standing, ((-3.4, 75.0), (0.0, 20.0), false)], -3.5), "comes up fast");
        assert!(free(&[standing, ((-3.4, 75.0), (0.0, 4.0), false)], -3.5), "stays behind");
        assert!(!free(&[standing, ((-3.4, 200.0), (0.0, -15.0), false)], -3.5), "comes towards us");
        assert!(free(&[standing, ((-7.5, 200.0), (0.0, -15.0), false)], -3.5), "in its own lane");
        assert!(seen(&[standing]).room_behind(&line, 100.0, 0.0));
        assert!(!seen(&[standing, ((0.2, 91.0), (0.0, 0.0), false)]).room_behind(&line, 100.0, 0.0));
    }

    #[test]
    fn speed_falls_with_the_gap() {
        let standing = |gap| Ahead { gap, speed: 0.0, parked: false }.allows(10.0);
        assert_eq!(standing(9.0), 0.0);
        assert!(standing(60.0) > 14.0 && standing(30.0) < 11.0 && standing(16.0) < 5.0);
        assert!(Ahead { gap: 20.0, speed: 15.0, parked: false }.allows(15.0) > 15.0, "behind one as fast");
        assert!(Ahead { gap: 60.0, speed: -15.0, parked: false }.allows(10.0) < Ahead { gap: 60.0, speed: 0.0, parked: false }.allows(10.0));
    }
}
