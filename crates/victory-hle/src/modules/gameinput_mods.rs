//! Session-only mod menu. The hub samples it once per host poll, before
//! scripted input is copied to a pad. It never injects events or pauses play.

use super::{A, KeyState, LEFT_STICK, PADS, PadState};

pub(super) const F7: u8 = 0x76;
const ESC: u8 = 0x1b;
const ENTER: u8 = 0x0d;
const LEFT: u8 = 0x25;
const UP: u8 = 0x26;
const RIGHT: u8 = 0x27;
const DOWN: u8 = 0x28;

#[path = "gameinput_race.rs"]
mod race;

pub(super) const F8: u8 = 0x77;
pub(super) const F9: u8 = 0x78;
const TAB: u8 = 9;
const BACK: u8 = 8;
// ABI 53. Row order is for navigation. Picture values keep their original
// bit positions for MVFG, the direct path, the FPS counter and QHD.
// Zero-length entries are actions. Setup displays the matching preset.
const PAGES: [usize; 5] = [0, 5, 12, 18, 23];
const LENGTHS: [u8; 28] = [
    4, 3, 4, 0, 0,
    4, 4, 4, 4, 4, 4, 4,
    2, 2, 5, 4, 2, 2,
    2, 2, 2, 4, 4,
    9, 6, 5, 3, 0,
];
const SHIFTS: [u8; 28] = [
    47, 49, 51, 0, 0,
    35, 41, 30, 37, 43, 32, 39,
    22, 54, 24, 45, 55, 27,
    34, 28, 29, 12, 16,
    0, 4, 8, 20, 0,
];
const ROWS: usize = LENGTHS.len();
const HUD: usize = 0;
const SETUP: usize = 2;
const CLEAR_TIMES: usize = 3;
const RESET_DRIVE: usize = 4;
const WHEEL: usize = 5;
const WHEEL_RISE: usize = 6;
const STEER: usize = 7;
const GAS: usize = 8;
const GAS_RISE: usize = 9;
const THROTTLE: usize = 10;
const BRAKE: usize = 11;
const FIRST_PERSON: usize = 12;
const NO_CAMERA: u64 = 1 << 23;
const VIEW_KEYS: usize = 13;
const CAMERA: usize = 14;
const PITCH: usize = 15;
const FLIP_X: usize = 16;
const INVERT: usize = 17;
const SWAP: usize = 18;
const SPRINT: usize = 19;
const JUMP: usize = 20;
const RESET: usize = ROWS - 1;
const SETUPS: [[u8; 7]; 4] = [
    [0; 7], // Stock
    [1, 0, 0, 1, 0, 0, 1], // Circuit, analog pad
    [0, 2, 0, 0, 2, 0, 0], // Keyboard
    [2, 0, 0, 2, 0, 3, 1], // Wet practice, 85% throttle
];
// Each convenience key mirrors a single physical button while held. The
// game owns its camera, phone and settings. Never sequence or latch buttons.
const VIEW_BUTTONS: [(u8, u32); 5] = [
    (b'U', super::UP),
    (b'O', super::B),
    (b'N', super::VIEW),
    (b'G', super::DOWN),
    (b'T', super::RIGHT_STICK),
];
const OPEN: u64 = 1 << 63;
const JUMP_HALF_US: u64 = 125_000;

/// Virtual keys are bytes. A timed key can be in both lists in the same
/// poll and still produces only one rising edge.
#[derive(Clone, Copy, Default)]
struct Keys([u64; 4]);

impl Keys {
    fn sample(keys: &[KeyState], scripted: &[KeyState]) -> Self {
        let mut down = Self::default();
        for key in keys.iter().chain(scripted) {
            down.insert(key.virtual_key);
        }
        down
    }

    fn has(self, vk: u8) -> bool {
        let vk = usize::from(vk);
        self.0[vk / 64] & (1 << (vk % 64)) != 0
    }

    fn insert(&mut self, vk: u8) {
        let vk = usize::from(vk);
        self.0[vk / 64] |= 1 << (vk % 64);
    }

    fn command_shift(self) -> bool {
        (self.has(0x5b) || self.has(0x5c)) && (self.has(0xa0) || self.has(0xa1) || self.has(0x10))
    }

    fn remember_chord(&mut self, raw: Self) {
        self.insert(b'M');
        for vk in MODIFIERS {
            if raw.has(vk) {
                self.insert(vk);
            }
        }
    }

    fn system_modifier(self) -> bool {
        [0x5b, 0x5c, 0xa2, 0xa3, 0xa4, 0xa5].into_iter().any(|vk| self.has(vk))
    }

    fn without_held(mut self, held: &mut Self) -> Self {
        for (down, ignored) in self.0.iter_mut().zip(&mut held.0) {
            *ignored &= *down;
            *down &= !*ignored;
        }
        self
    }
}

pub(super) fn refocus_enabled() -> bool {
    std::env::var("VICTORY_INPUT_REFOCUS")
        .is_ok_and(|v| !matches!(v.trim(), "" | "0" | "off"))
}

const MODIFIERS: [u8; 5] = [0x5b, 0x5c, 0x10, 0xa0, 0xa1];

/// Refocus can hide one or both modifiers before the menu sees this poll.
/// Keep a chord that used a suppressed modifier out of play until release.
#[cfg(any(windows, test))]
pub(super) fn refocus_chord(held: &[u8], ignored: &mut Vec<u8>) {
    if !held.contains(&b'M') || !ignored.iter().any(|vk| MODIFIERS.contains(vk)) {
        return;
    }
    let mut raw = Keys::default();
    for &vk in held {
        raw.insert(vk);
    }
    if raw.command_shift() {
        for &vk in held {
            if (vk == b'M' || MODIFIERS.contains(&vk)) && !ignored.contains(&vk) {
                ignored.push(vk);
            }
        }
    }
}

/// Captured controls must return to rest independently. A held trigger
/// cannot fire on close, and a resting stick's noise cannot block buttons.
#[derive(Default)]
struct Guard {
    buttons: u32,
    left_trigger: bool,
    right_trigger: bool,
    left_stick: bool,
    right_stick: bool,
}

impl Guard {
    fn filter(&mut self, pad: &mut PadState, capture: bool, stick_rest: f32) {
        if capture {
            self.buttons = pad.buttons;
        }
        self.buttons &= pad.buttons;
        pad.buttons &= !self.buttons;
        for (held, trigger) in [
            (&mut self.left_trigger, &mut pad.left_trigger),
            (&mut self.right_trigger, &mut pad.right_trigger),
        ] {
            if capture || *held {
                *held = *trigger > 0.03;
                *trigger = 0.0;
            }
        }
        for (held, x, y) in [
            (&mut self.left_stick, &mut pad.left_x, &mut pad.left_y),
            (&mut self.right_stick, &mut pad.right_x, &mut pad.right_y),
        ] {
            if capture || *held {
                *held = x.abs().max(y.abs()) > stick_rest;
                *x = 0.0;
                *y = 0.0;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct PadSources {
    pub(super) synthetic: [bool; PADS],
    pub(super) hid: [Option<u64>; PADS],
}

/// A real sample may be hidden by capture before the title ever sees a pad.
#[derive(Default)]
struct PadGuard {
    present: bool,
    rearm: bool,
    held: Guard,
}

impl PadGuard {
    fn missing(&mut self, capture: bool) {
        self.rearm |= self.present && capture;
        self.present = false;
    }

    fn sample(&mut self, pad: &mut PadState, capture: bool, stick_rest: f32) {
        self.present = true;
        let rearm = std::mem::take(&mut self.rearm);
        if *pad == PadState::default() {
            self.held = Guard::default();
        } else {
            self.held.filter(pad, capture || rearm, stick_rest);
        }
    }
}

#[derive(Default)]
pub(super) struct Menu {
    values: [u8; ROWS],
    camera_unavailable: bool,
    handling: [race::Handling; PADS + 1],
    timer: race::Timer,
    native_buttons: u32,
    input_sample: Option<u64>,
    last_race: [u64; 3],
    notice: Option<(u64, u64)>,
    row: usize,
    open: bool,
    away: bool,
    capture: bool,
    resume_keys: bool,
    returning: bool,
    // The opener may release M before the modifiers, or vice versa.
    open_chord: Keys,
    previous: Keys,
    held: Keys,
    // XInput owns a stable slot. HID may move when XInput comes back.
    // Jump repeat still belongs to the logical pad after merging.
    xinput: [PadGuard; PADS],
    hid: [(Option<u64>, PadGuard); PADS],
    mouse: Guard,
    feedback: u64,
    feedback_at: Option<u64>,
    last_poll: Option<u64>,
    mouse_rearm: bool,
    jump_since: [Option<u64>; PADS + 1],
    jump_gap: [bool; PADS + 1],
}

impl Menu {
    pub(super) fn from_env() -> Option<Self> {
        let mut menu = Self::configured(std::env::var("VICTORY_MOD_MENU").ok().as_deref())?;
        menu.resume_keys = !refocus_enabled();
        menu.camera_unavailable = !victory_loader::cockpit::available();
        Some(menu)
    }

    fn configured(value: Option<&str>) -> Option<Self> {
        (value == Some("1")).then(Self::default)
    }

    /// A missing or stalled compositor must never keep an invisible panel in
    /// control of the pad. Use the input clock only, independent of Metal time.
    pub(super) fn panel_ready(&mut self, feedback: u64, at_us: u64) -> bool {
        const LEASE_US: u64 = 2_000_000;
        let gap = self
            .last_poll
            .replace(at_us)
            .is_some_and(|last| at_us.saturating_sub(last) >= LEASE_US);
        if gap {
            // A ticket first observed after a suspended input thread can be
            // arbitrarily old. Wait for a subsequent presentation.
            self.feedback = self.feedback.max(feedback);
            self.feedback_at = None;
        } else if feedback > self.feedback {
            self.feedback = feedback;
            self.feedback_at = Some(at_us);
        }
        self.feedback & 1 != 0
            && self
                .feedback_at
                .is_some_and(|t| at_us.saturating_sub(t) < LEASE_US)
    }

    pub(super) fn capturing(&self) -> bool {
        self.capture
    }

    pub(super) fn first_person(&self) -> bool {
        !self.camera_unavailable && self.values[FIRST_PERSON] != 0
    }

    fn word(&self) -> u64 {
        if self.away {
            return 0;
        }
        let mut word = (self.row as u64) << 56;
        if self.open {
            if self.camera_unavailable {
                word |= NO_CAMERA;
            }
            word |= OPEN | (self.notice.map_or(0, |(code, _)| code) << 61);
        }
        for (i, &value) in self.values.iter().enumerate() {
            let v = if i == SETUP { self.setup() } else { value };
            word |= u64::from(v) << SHIFTS[i];
        }
        word
    }

    fn setup(&self) -> u8 {
        SETUPS.iter().position(|p| self.values[WHEEL..=BRAKE] == *p)
            .map_or(4, |n| n as u8)
    }

    fn set_setup(&mut self, n: usize) {
        self.values[WHEEL..=BRAKE].copy_from_slice(&SETUPS[n]);
        self.handling.fill(race::Handling::default());
    }

    fn timed(&self) -> bool {
        matches!(self.values[HUD], 1 | 2)
    }

    fn reset(&mut self) {
        self.values.fill(0);
        self.timer = race::Timer::default();
        self.handling.fill(race::Handling::default());
        self.native_buttons = 0;
    }

    /// Called after all the logical devices have been sampled. Use only the
    /// first active device, including the merged or keyboard pad when present.
    pub(super) fn race_sample(&mut self) -> Option<[u64; 3]> {
        let snapshot = if self.away || self.values[HUD] == 0 {
            [0; 3]
        } else {
            let (clock, stats) = self.timer.read(self.last_poll.unwrap_or(0));
            [clock, stats, self.input_sample.unwrap_or(0)]
        };
        if snapshot == self.last_race {
            return None;
        }
        self.last_race = snapshot;
        Some(snapshot)
    }

    fn confirm(&mut self, action: u64) {
        self.notice = self.last_poll.map(|t| (action, t.saturating_add(1_500_000)));
    }

    fn step(&mut self, down: Keys) {
        let pressed = |vk| down.has(vk) && !self.previous.has(vk);
        let now = self.last_poll.unwrap_or(0);
        if self.notice.is_some_and(|(_, until)| now >= until)
            || [ESC, F7, LEFT, RIGHT, UP, DOWN, TAB, BACK, ENTER, b'1', b'2', b'3', b'4', b'5'].into_iter().any(pressed) {
            self.notice = None;
        }
        if pressed(F7) || (down.command_shift() && pressed(b'M')) {
            self.open = !self.open;
            if self.open {
                self.timer.suspend(now);
            }
        } else if self.open {
            if pressed(ESC) {
                self.open = false;
            } else if pressed(b'R') || (self.row == RESET && pressed(ENTER)) {
                self.reset();
                self.confirm(3);
            } else if let Some(n) = (b'1'..=b'5').position(pressed) {
                self.row = PAGES[n];
            } else if pressed(TAB) {
                let page = PAGES.partition_point(|&i| i <= self.row) - 1;
                let back = down.has(0xa0) || down.has(0xa1) || down.has(0x10);
                self.row = PAGES[(page + if back { PAGES.len() - 1 } else { 1 }) % PAGES.len()];
            } else if pressed(UP) {
                self.row = (self.row + ROWS - 1) % ROWS;
            } else if pressed(DOWN) {
                self.row = (self.row + 1) % ROWS;
            } else if self.row == CLEAR_TIMES && pressed(ENTER) {
                self.timer = race::Timer::default();
                self.confirm(1);
            } else if (self.row == RESET_DRIVE && pressed(ENTER)) || (self.row == SETUP && pressed(BACK)) {
                self.set_setup(0);
                self.confirm(2);
            } else if LENGTHS[self.row] != 0 && (self.row != FIRST_PERSON || !self.camera_unavailable) {
                let n = LENGTHS[self.row];
                let old = if self.row == SETUP { self.setup() } else { self.values[self.row] };
                let next = if pressed(BACK) {
                    0
                } else if pressed(LEFT) {
                    (old + n - 1) % n
                } else if pressed(RIGHT) || pressed(ENTER) {
                    if old >= n { 0 } else { (old + 1) % n }
                } else {
                    return;
                };
                if self.row == SETUP {
                    self.set_setup(next as usize);
                } else {
                    self.values[self.row] = next;
                }
            }
        } else if self.timed() && !down.system_modifier() {
            if pressed(F8) || pressed(b'7') {
                self.timer.split(now);
            } else if pressed(F9) || pressed(b'8') {
                self.timer.pause(now);
            }
        }
    }

    /// Capture the whole closing sample, then only keys still held from it.
    /// Background polls cannot prove a release. The host preference controls
    /// ordinary keys on return. Keep captured menu keys out of both lists.
    pub(super) fn keys(
        &mut self,
        foreground: bool,
        panel_ready: bool,
        keys: &mut Vec<KeyState>,
        scripted: &mut Vec<KeyState>,
    ) -> Option<u64> {
        let old = self.word();
        self.input_sample = None;
        self.native_buttons = 0;
        let was_open = self.open;
        let raw = Keys::sample(keys, scripted);
        self.returning = foreground && self.away;
        let focus_change = !foreground || self.returning;
        if self.returning {
            for vk in [F8, F9, b'7', b'8', b'U', b'O', b'N', b'G', b'T'] {
                if raw.has(vk) && ((self.timed() && matches!(vk, F8 | F9 | b'7' | b'8'))
                    || (self.values[VIEW_KEYS] != 0 && VIEW_BUTTONS.iter().any(|p| p.0 == vk))) {
                    self.held.insert(vk);
                }
            }
        }
        let down = if foreground {
            raw.without_held(&mut self.held)
        } else {
            if was_open {
                for vk in [F7, ESC, ENTER, LEFT, UP, RIGHT, DOWN, b'R', BACK, TAB, b'1', b'2', b'3', b'4', b'5'] {
                    if self.previous.has(vk) {
                        self.held.insert(vk);
                    }
                }
                for (held, chord) in self.held.0.iter_mut().zip(self.open_chord.0) {
                    *held |= chord;
                }
            }
            Keys::default()
        };
        // Losing the renderer clears all settings. A held throttle must
        // not jump from a capped value to full input on that transition.
        let reset_controls = !panel_ready
            && (self.values[WHEEL..FIRST_PERSON].iter().any(|&v| v != 0)
                || self.values[VIEW_KEYS..=JUMP].iter().any(|&v| v != 0));
        if !panel_ready {
            self.notice = None;
            self.open = false;
            self.row = 0;
            self.reset();
        } else if focus_change {
            self.notice = None;
            self.timer.suspend(self.last_poll.unwrap_or(0));
            self.open = false;
        } else {
            self.step(down);
        }
        if self.open {
            // Remember the chord separately so a fresh M with the same
            // modifiers still closes the panel without a second Win press.
            if raw.command_shift() && raw.has(b'M') {
                self.open_chord.remember_chord(raw);
            }
            for (held, current) in self.open_chord.0.iter_mut().zip(raw.0) {
                *held &= current;
            }
        } else {
            self.open_chord = Keys::default();
        }
        self.previous = down;
        self.away = !foreground;
        self.capture = !foreground
            || (self.returning && !self.resume_keys)
            || was_open
            || self.open
            || reset_controls;
        if self.capture {
            if foreground && !self.open {
                self.held = raw;
            }
            keys.clear();
            scripted.clear();
        } else {
            if self.returning {
                // A held F7, chord or background diagnostic key is not a
                // fresh action. Ordinary physical keys may resume immediately.
                if raw.has(F7) {
                    self.held.insert(F7);
                }
                for key in scripted.iter() {
                    self.held.insert(key.virtual_key);
                }
            }
            // Preserve the ready panel's prefix shortcut. With no panel,
            // reserve only a complete chord, including its release.
            let shortcut = raw.command_shift() && (panel_ready || raw.has(b'M'));
            if shortcut && raw.has(b'M') {
                self.held.remember_chord(raw);
            }
            let native = self.values[VIEW_KEYS] != 0 && !self.returning;
            if native && raw.system_modifier() {
                for (vk, _) in VIEW_BUTTONS {
                    if raw.has(vk) {
                        self.held.insert(vk);
                    }
                }
            }
            if native {
                for (vk, button) in VIEW_BUTTONS {
                    if down.has(vk) && !self.held.has(vk) {
                        self.native_buttons |= button;
                    }
                }
            }
            let keep = |k: &KeyState| {
                if (native && VIEW_BUTTONS.iter().any(|p| p.0 == k.virtual_key))
                    || (self.timed() && matches!(k.virtual_key, F8 | F9 | b'7' | b'8')) {
                    return false;
                }
                !self.held.has(k.virtual_key) && !(shortcut && MODIFIERS.contains(&k.virtual_key))
            };
            keys.retain(keep);
            scripted.retain(keep);
        }
        if self.open != was_open {
            tracing::info!(
                open = self.open,
                "mod menu: gameplay continues while controls are captured"
            );
        }
        let new = self.word();
        (new != old).then_some(new)
    }

    pub(super) fn guard_pads(
        &mut self,
        pads: &mut [Option<PadState>; PADS],
        sources: PadSources,
        filtered: bool,
    ) {
        let capture = self.capture || self.returning;
        // The configured radial dead zone already maps true rest to zero.
        // Keep the noise allowance for unfiltered sticks and the mouse.
        let stick_rest = if filtered { 0.0 } else { 0.15 };
        // Move existing HID guards first. An absent connection keeps its
        // last guard until a real report, even if XInput occupies that slot.
        for (slot, &id) in sources.hid.iter().enumerate() {
            if id.is_some()
                && self.hid[slot].0 != id
                && let Some(old) = self.hid.iter().position(|(owner, _)| *owner == id)
            {
                self.hid.swap(slot, old);
            }
        }
        for (slot, sample) in pads.iter_mut().enumerate() {
            let xinput = &mut self.xinput[slot];
            let (owner, hid) = &mut self.hid[slot];
            if let (Some(id), Some(pad)) = (sources.hid[slot], sample.as_mut()) {
                xinput.missing(capture);
                // Keep guards on this HID slot if reconnect assigned a new ID.
                *owner = Some(id);
                hid.sample(pad, capture, stick_rest);
                continue;
            }
            hid.missing(capture);
            match sample {
                None => xinput.missing(capture),
                Some(pad) if sources.synthetic[slot] => {
                    // A watchdog zero is neither a release nor a disconnect.
                    xinput.rearm |= capture;
                    *pad = PadState::default();
                }
                Some(pad) => xinput.sample(pad, capture, stick_rest),
            }
        }
    }

    pub(super) fn block_wheel(&self) -> bool {
        self.capture || self.mouse_rearm || self.mouse.left_trigger
    }

    pub(super) fn guard_mouse(&mut self, sample: Option<PadState>) -> PadState {
        let capture = self.capture || self.returning;
        let Some(mut mouse) = sample else {
            self.mouse_rearm |= capture;
            return PadState::default();
        };
        let rearm = std::mem::take(&mut self.mouse_rearm);
        self.mouse.filter(&mut mouse, capture || rearm, 0.15);
        mouse
    }

    pub(super) fn release(&mut self, slot: usize) {
        self.handling[slot] = race::Handling::default();
        self.jump_since[slot] = None;
        self.jump_gap[slot] = false;
    }

    /// The stick swap precedes the settings for each logical stick. Work
    /// only on supplied values. In particular the throttle is a ceiling,
    /// and jumping can suppress part of a held A but never press it.
    pub(super) fn apply(
        &mut self,
        slot: usize,
        pad: &mut PadState,
        raw_buttons: u32,
        driving: bool,
        now: u64,
    ) {
        if self.values[SWAP] != 0 {
            std::mem::swap(&mut pad.left_x, &mut pad.right_x);
            std::mem::swap(&mut pad.left_y, &mut pad.right_y);
        }
        pad.buttons |= std::mem::take(&mut self.native_buttons);
        if driving {
            self.handling[slot].shape(pad, now, [
                self.values[WHEEL], self.values[GAS], self.values[BRAKE],
                self.values[WHEEL_RISE], self.values[GAS_RISE], self.values[PITCH],
            ]);
            if self.values[FLIP_X] != 0 && pad.right_x != 0.0 {
                pad.right_x = -pad.right_x;
            }
        } else {
            self.handling[slot] = race::Handling::default();
        }
        if self.values[CAMERA] != 0 {
            let speed = [1.0, 0.4, 0.7, 1.5, 2.0][usize::from(self.values[CAMERA])];
            pad.right_x = (pad.right_x * speed).clamp(-1.0, 1.0);
            pad.right_y = (pad.right_y * speed).clamp(-1.0, 1.0);
        }
        if self.values[INVERT] != 0 && pad.right_y != 0.0 {
            pad.right_y = -pad.right_y;
        }
        if driving {
            if self.values[STEER] != 0 && pad.left_x != 0.0 {
                let scale = [1.0, 0.5, 1.5, -1.0][usize::from(self.values[STEER])];
                pad.left_x = (pad.left_x * scale).clamp(-1.0, 1.0);
            }
            if self.values[THROTTLE] != 0 && pad.right_trigger > 0.0 {
                let max = [1.0, 0.35, 0.60, 0.85][usize::from(self.values[THROTTLE])];
                pad.right_trigger = pad.right_trigger.min(max);
            }
        } else if self.values[SPRINT] != 0 && pad.left_y >= 0.8 {
            pad.buttons |= LEFT_STICK;
        }
        if self.values[HUD] != 0 && self.input_sample.is_none() {
            let percent = |v: f32| (v.clamp(0.0, 1.0) * 100.0).round() as u64;
            self.input_sample = Some(
                percent(pad.right_trigger)
                | (percent(pad.left_trigger) << 8)
                | (((pad.left_x.clamp(-1.0, 1.0) * 100.0).round() as i32 + 100) as u64) << 16
                | (u64::from(driving) << 24)
                | (1 << 25)
            );
        }
        if !driving && self.values[JUMP] != 0 && raw_buttons & A != 0 {
            let start = *self.jump_since[slot].get_or_insert(now);
            self.jump_gap[slot] = (now.saturating_sub(start) / JUMP_HALF_US) & 1 != 0;
        } else {
            self.jump_since[slot] = None;
            // A release in a repeat gap can leave A set in the 15 ms
            // latch. Keep that old A masked until it falls or a fresh
            // physical press starts. Ordinary short taps still latch.
            if pad.buttons & A == 0 || raw_buttons & A != 0 {
                self.jump_gap[slot] = false;
            }
        }
        if self.jump_gap[slot] {
            pad.buttons &= !A;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{B, RIGHT_SHOULDER, virtual_key};
    use super::*;

    fn sample(vks: &[u8]) -> Vec<KeyState> {
        vks.iter()
            .map(|&virtual_key| KeyState {
                virtual_key,
                ..Default::default()
            })
            .collect()
    }

    fn consumed(menu: &mut Menu, foreground: bool, physical: &[u8], script: &[u8]) -> Option<u64> {
        let mut keys = sample(physical);
        let mut scripted = sample(script);
        let word = menu.keys(foreground, true, &mut keys, &mut scripted);
        assert!(
            keys.is_empty() && scripted.is_empty(),
            "{keys:?} {scripted:?}"
        );
        word
    }

    fn tap(menu: &mut Menu, vk: u8) {
        let old = menu.word();
        let change = consumed(menu, true, &[vk], &[]);
        assert_eq!(change, (menu.word() != old).then_some(menu.word()));
        assert_eq!(consumed(menu, true, &[vk], &[]), None);
        assert_eq!(consumed(menu, true, &[], &[]), None);
    }

    #[test]
    fn exact_opt_in_and_session_defaults() {
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some(" 1"),
            Some("01"),
        ] {
            assert!(Menu::configured(value).is_none());
        }
        let mut menu = Menu::configured(Some("1")).unwrap();
        assert_eq!(menu.word(), 0);
        assert_eq!(virtual_key("F7"), Some(0x76));
        assert_eq!(virtual_key("F70"), None);
        tap(&mut menu, F7);
        tap(&mut menu, RIGHT);
        assert_eq!(menu.word(), OPEN | (1 << SHIFTS[HUD]));
        assert_eq!(Menu::configured(Some("1")).unwrap().word(), 0);
    }

    #[test]
    fn only_fresh_successful_presentations_allow_menu_capture() {
        let mut m = Menu::default();
        assert!(!m.panel_ready(0, 0));
        assert!(m.panel_ready(3, 500));
        assert!(m.panel_ready(3, 2_000_499));
        assert!(!m.panel_ready(3, 2_000_500));
        assert!(!m.panel_ready(2, 2_000_501));
        assert!(m.panel_ready(5, 2_000_502));
        assert!(!m.panel_ready(6, 2_000_503));
        assert!(!m.panel_ready(5, 2_000_504));
        assert!(m.panel_ready(9, 2_000_505));
    }

    #[test]
    fn a_ticket_seen_after_a_long_poll_gap_needs_a_successor() {
        let mut m = Menu::default();
        assert!(m.panel_ready(3, 100));
        assert!(!m.panel_ready(5, 2_000_100));
        assert!(!m.panel_ready(5, 2_008_100));
        assert!(m.panel_ready(7, 2_016_100));
    }

    #[test]
    fn unavailable_chord_cannot_become_map_sprint_or_handbrake() {
        let mut menu = Menu::default();
        let chord = [0x5b, 0xa0, b'M'];
        let mut prefix = sample(&[0x5b, 0xa0, b'W']);
        assert_eq!(menu.keys(true, false, &mut prefix, &mut vec![]), None);
        assert_eq!(prefix, sample(&[0x5b, 0xa0, b'W']));
        let mut keys = sample(&[0x5b, 0xa0, b'M', b'W', ENTER]);
        let mut script = sample(&[b'M', b'W']);
        assert_eq!(menu.keys(true, false, &mut keys, &mut script), None);
        assert!(!menu.capturing());
        assert_eq!(keys, sample(&[b'W', ENTER]));
        assert_eq!(script, sample(&[b'W']));
        // Feedback returning mid-hold must neither open nor leak a partial release.
        assert_eq!(consumed(&mut menu, true, &chord, &[]), None);
        assert_eq!(consumed(&mut menu, true, &[0xa0, b'M'], &[]), None);
        assert_eq!(consumed(&mut menu, true, &[0xa0], &[]), None);
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        let mut ordinary = sample(&[0xa0, b'M', b'W']);
        assert_eq!(menu.keys(true, true, &mut ordinary, &mut vec![]), None);
        assert_eq!(ordinary, sample(&[0xa0, b'M', b'W']));
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        assert_eq!(consumed(&mut menu, true, &chord, &[]), Some(OPEN));
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        // Explicit Enter can still advance once, even when both lists report it.
        assert_eq!(consumed(&mut menu, true, &[ENTER], &[ENTER]), Some(OPEN | (1 << SHIFTS[HUD])));
        assert_eq!(consumed(&mut menu, true, &[ENTER], &[]), None);
    }

    #[test]
    fn losing_feedback_does_not_release_shortcut_modifiers_as_map() {
        let mut m = Menu::default();
        let chord = [0x5b, 0xa0, b'M'];
        assert_eq!(consumed(&mut m, true, &chord, &[]), Some(OPEN));
        let mut prefix = sample(&chord[..2]);
        assert_eq!(m.keys(true, false, &mut prefix, &mut vec![]), Some(0));
        let mut keys = sample(&chord);
        let mut scripted = sample(&[b'M']);
        assert_eq!(m.keys(true, false, &mut keys, &mut scripted), None);
        assert!(keys.is_empty() && scripted.is_empty());
    }

    #[test]
    fn a_new_control_held_during_a_disconnect_needs_release() {
        let mut m = Menu::default();
        tap(&mut m, F7);
        let mut connected = [Some(PadState::default()); PADS];
        m.guard_pads(&mut connected, PadSources::default(), false);
        connected[0] = None;
        m.guard_pads(&mut connected, PadSources::default(), false);
        tap(&mut m, F7);
        let input = PadState {
            right_trigger: 1.0,
            ..Default::default()
        };
        let mut pads = [None; PADS];
        for _ in 0..2 {
            pads[0] = Some(input);
            m.guard_pads(&mut pads, PadSources::default(), false);
            assert_eq!(pads[0], Some(PadState::default()));
        }
        pads[0] = Some(PadState::default());
        m.guard_pads(&mut pads, PadSources::default(), false);
        pads[0] = Some(input);
        m.guard_pads(&mut pads, PadSources::default(), false);
        assert_eq!(pads[0], Some(input));
    }

    #[test]
    fn a_missing_panel_cannot_capture_controls_or_leave_effects_behind() {
        let mut menu = Menu::default();
        let mut keys = sample(&[F7, ENTER]);
        assert_eq!(menu.keys(true, false, &mut keys, &mut vec![]), None);
        assert_eq!(keys.len(), 2);
        assert!(!menu.capturing());
        assert_eq!(menu.keys(true, true, &mut vec![], &mut vec![]), None);
        tap(&mut menu, F7);
        tap(&mut menu, DOWN);
        tap(&mut menu, RIGHT);
        assert!(menu.open);
        assert_eq!(menu.keys(true, false, &mut vec![], &mut vec![]), Some(0));
        assert!(!menu.open);
        let mut keys = sample(&[ENTER]);
        assert_eq!(menu.keys(true, false, &mut keys, &mut vec![]), None);
        assert_eq!(keys.len(), 1);
        assert!(!menu.capturing());
    }

    #[test]
    fn stale_controls_need_release_even_with_the_panel_closed() {
        let mut m = Menu::default();
        m.values[THROTTLE] = 1;
        let input = PadState {
            right_trigger: 1.0,
            ..Default::default()
        };
        let mut shown = input;
        m.apply(0, &mut shown, 0, true, 0);
        assert_eq!(shown.right_trigger, 0.35);
        let mut pads = [None; PADS];
        for (first, ready) in [(true, false), (false, false), (false, true)] {
            let mut keys = sample(&[b'W']);
            let change = m.keys(true, ready, &mut keys, &mut vec![]);
            assert_eq!(change, first.then_some(0));
            assert_eq!(m.capturing(), first);
            assert!(keys.is_empty());
            pads[0] = Some(input);
            m.guard_pads(&mut pads, PadSources::default(), false);
            assert_eq!(pads[0], Some(PadState::default()));
        }
        let _ = m.keys(true, true, &mut vec![], &mut vec![]);
        pads[0] = Some(PadState::default());
        m.guard_pads(&mut pads, PadSources::default(), false);
        let mut keys = sample(&[b'W']);
        let _ = m.keys(true, true, &mut keys, &mut vec![]);
        assert_eq!(keys.len(), 1);
        pads[0] = Some(input);
        m.guard_pads(&mut pads, PadSources::default(), false);
        assert_eq!(pads[0], Some(input));
    }

    #[test]
    fn loss_of_picture_only_options_keeps_controls_live() {
        let mut m = Menu::default();
        m.values[PAGES[4]] = 1;
        let mut keys = sample(&[b'W']);
        assert_eq!(m.keys(true, false, &mut keys, &mut vec![]), Some(0));
        assert!(!m.capturing());
        assert_eq!(keys.len(), 1);
    }

    #[test]
    fn all_rows_wrap_pack_and_reset_without_reserved_bits() {
        let mut m = Menu::default();
        tap(&mut m, F7);
        let mut occupied = 0;
        for (row, &n) in LENGTHS.iter().enumerate() {
            assert_eq!(m.row, row);
            if n > 0 {
                let mask: u64 = if row == SETUP { 7 } else { u64::from(n.next_power_of_two() - 1) };
                let bits = mask << SHIFTS[row];
                assert_eq!(bits & occupied, 0);
                occupied |= bits;
                tap(&mut m, LEFT);
                assert_eq!((m.word() & bits) >> SHIFTS[row], u64::from(n - 1));
                tap(&mut m, ENTER);
                assert_eq!(m.word() & bits, 0);
                for v in 1..n {
                    tap(&mut m, RIGHT);
                    assert_eq!((m.word() & bits) >> SHIFTS[row], u64::from(v));
                }
                tap(&mut m, BACK);
                assert_eq!(m.word() & bits, 0);
            }
            tap(&mut m, DOWN);
        }
        assert_eq!(occupied >> 56, 0);
        assert_eq!(m.word(), OPEN);
        tap(&mut m, UP);
        assert_eq!(m.row, RESET);
        tap(&mut m, DOWN);
        tap(&mut m, RIGHT);
        tap(&mut m, UP);
        tap(&mut m, ENTER);
        assert_eq!(m.word(), OPEN | ((RESET as u64) << 56));
        tap(&mut m, b'5');
        tap(&mut m, RIGHT);
        tap(&mut m, ESC);
        assert_eq!(m.word(), ((PAGES[4] as u64) << 56) | 1);
        tap(&mut m, F7);
        tap(&mut m, b'R');
        assert_eq!(m.word(), OPEN | ((PAGES[4] as u64) << 56));
    }

    #[test]
    fn a_third_m_with_held_shortcut_modifiers_never_becomes_map() {
        let mut menu = Menu::default();
        let chord = [0x5b, 0xa0, b'M'];
        let prefix = &chord[..2];
        assert_eq!(consumed(&mut menu, true, &chord, &[]), Some(OPEN));
        assert_eq!(consumed(&mut menu, true, prefix, &[]), None);
        assert_eq!(consumed(&mut menu, true, &chord, &[]), Some(0));
        assert_eq!(consumed(&mut menu, true, prefix, &[]), None);
        assert_eq!(consumed(&mut menu, true, &chord, &[b'M']), None);
        assert_eq!(consumed(&mut menu, true, &[b'M'], &[]), None);
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        assert_eq!(consumed(&mut menu, true, &chord, &[]), Some(OPEN));
    }

    #[test]
    fn a_release_during_a_repeat_gap_does_not_restore_latched_a() {
        let mut menu = Menu::default();
        menu.values[JUMP] = 1;
        let held = PadState {
            buttons: A | B,
            ..Default::default()
        };
        assert_eq!(apply(&mut menu, 0, held, false, 0), held);
        assert_eq!(apply(&mut menu, 0, held, false, 128_000).buttons, B);
        let mut shown = held;
        menu.apply(0, &mut shown, B, false, 136_000);
        assert_eq!(shown.buttons, B);
        assert_eq!(apply(&mut menu, 0, held, false, 144_000), held);
    }

    #[test]
    fn chord_and_close_consume_both_lists_through_release() {
        for (win, shift) in [(0x5b, 0xa0), (0x5c, 0xa1), (0x5b, 0x10)] {
            let mut menu = Menu::default();
            assert_eq!(consumed(&mut menu, true, &[win, shift], &[]), None);
            let chord = [win, shift, b'M'];
            assert_eq!(consumed(&mut menu, true, &chord, &[]), Some(OPEN));
            assert_eq!(consumed(&mut menu, true, &chord, &[]), None);
            assert_eq!(consumed(&mut menu, true, &[win, shift], &[]), None);
            assert_eq!(consumed(&mut menu, true, &chord, &[b'M']), Some(0));
            assert_eq!(consumed(&mut menu, true, &[b'M', shift], &[b'M']), None);
            assert_eq!(consumed(&mut menu, true, &[b'M'], &[]), None);
            assert_eq!(consumed(&mut menu, true, &[], &[]), None);
            let mut keys = sample(&[b'M', ESC, ENTER, UP, b'R', b'V']);
            let expected = keys.clone();
            let mut script = sample(&[RIGHT]);
            assert_eq!(menu.keys(true, true, &mut keys, &mut script), None);
            assert_eq!(keys, expected);
            assert_eq!(script, sample(&[RIGHT]));
        }
    }

    #[test]
    fn scripted_edges_do_not_double_count_or_replay_actions() {
        let mut menu = Menu::default();
        assert_eq!(consumed(&mut menu, true, &[], &[F7]), Some(OPEN));
        assert_eq!(consumed(&mut menu, true, &[F7], &[F7]), None);
        assert_eq!(
            consumed(&mut menu, true, &[RIGHT], &[RIGHT]),
            Some(OPEN | (1 << SHIFTS[HUD]))
        );
        assert_eq!(consumed(&mut menu, true, &[], &[RIGHT]), None);
        let held = [ESC, ENTER, RIGHT, b'R', b'V', b'W'];
        assert_eq!(consumed(&mut menu, true, &held, &held), Some(1 << SHIFTS[HUD]));
        assert_eq!(consumed(&mut menu, true, &held[1..], &held[1..]), None);
        let mut keys = sample(&[b'W', b'D']);
        assert_eq!(menu.keys(true, true, &mut keys, &mut Vec::new()), None);
        assert_eq!(keys, sample(&[b'D']));
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        tap(&mut menu, F7);
        tap(&mut menu, F7);
        assert_eq!(menu.word(), 1 << SHIFTS[HUD]);
    }

    #[test]
    fn refocus_preference_applies_to_play_keys_only() {
        for resume in [false, true] {
            let mut m = Menu { resume_keys: resume, ..Default::default() };
            let mut moving = sample(&[b'W']);
            assert_eq!(m.keys(true, true, &mut moving, &mut vec![]), None);
            assert_eq!(moving, sample(&[b'W']));
            assert_eq!(consumed(&mut m, false, &[], &[]), None);
            for _ in 0..2 {
                let mut keys = sample(&[F7, 0x5b, 0xa0, b'M', b'W']);
                assert_eq!(m.keys(true, true, &mut keys, &mut vec![]), None);
                assert_eq!(keys, if resume { sample(&[b'W']) } else { Vec::new() });
                assert!(!m.open);
                // Neither mouse nor gamepad follows a keyboard opt-out.
                let held = PadState { right_trigger: 1.0, ..Default::default() };
                let mut pads = [Some(held), None, None, None];
                m.guard_pads(&mut pads, PadSources::default(), false);
                assert_eq!(pads[0], Some(PadState::default()));
                assert_eq!(m.guard_mouse(Some(held)), PadState::default());
            }
            assert_eq!(consumed(&mut m, true, &[b'M'], &[]), None);
            assert_eq!(consumed(&mut m, true, &[], &[]), None);
            let mut keys = sample(&[b'M', b'W', 0xa0, ENTER]);
            let original = keys.clone();
            assert_eq!(m.keys(true, true, &mut keys, &mut vec![]), None);
            assert_eq!(keys, original);
        }
    }

    #[test]
    fn focus_gap_is_not_a_release_of_menu_keys_or_a_partial_chord() {
        let mut m = Menu { resume_keys: true, ..Default::default() };
        assert_eq!(consumed(&mut m, true, &[0x5b, 0xa0, b'M'], &[]), Some(OPEN));
        assert_eq!(
            consumed(&mut m, true, &[0xa0, b'M', DOWN, b'W'], &[]),
            Some(OPEN | (1 << 56))
        );
        assert_eq!(consumed(&mut m, false, &[], &[]), Some(0));
        assert_eq!(consumed(&mut m, false, &[], &[]), None);
        for _ in 0..2 {
            let mut keys = sample(&[0xa0, b'M', DOWN, b'W']);
            let mut script = sample(&[ENTER]);
            let _ = m.keys(true, true, &mut keys, &mut script);
            assert_eq!(keys, sample(&[b'W']));
            assert!(script.is_empty());
            assert!(!m.open);
        }
        let _ = consumed(&mut m, true, &[], &[]);
        let mut play = sample(&[0xa0, b'M', DOWN, ENTER]);
        let expected = play.clone();
        let _ = m.keys(true, true, &mut play, &mut vec![]);
        assert_eq!(play, expected);
    }

    #[test]
    fn losing_focus_closes_and_requires_release_before_refocusing() {
        let mut menu = Menu::default();
        tap(&mut menu, F7);
        tap(&mut menu, RIGHT);
        assert_eq!(consumed(&mut menu, false, &[], &[F7, ENTER]), Some(0));
        assert!(menu.capturing() && !menu.open);
        assert_eq!(consumed(&mut menu, false, &[], &[DOWN]), None);
        let held = [F7, 0x5b, 0xa0, b'M', b'W'];
        assert_eq!(consumed(&mut menu, true, &held, &[F7]), Some(1 << SHIFTS[HUD]));
        assert_eq!(consumed(&mut menu, true, &held, &[F7]), None);
        assert!(!menu.capturing() && !menu.open);
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        tap(&mut menu, F7);
        assert_eq!(menu.word(), OPEN | (1 << SHIFTS[HUD]));
    }

    fn apply(menu: &mut Menu, slot: usize, mut pad: PadState, driving: bool, now: u64) -> PadState {
        let buttons = pad.buttons;
        menu.apply(slot, &mut pad, buttons, driving, now);
        pad
    }

    #[test]
    fn neutral_stays_neutral_and_defaults_are_identity() {
        let mut menu = Menu::default();
        let input = PadState {
            buttons: A | B | RIGHT_SHOULDER,
            left_x: -0.6,
            left_y: 0.9,
            right_x: 0.7,
            right_y: -0.1,
            left_trigger: 0.8,
            right_trigger: 0.9,
        };
        for driving in [false, true] {
            assert_eq!(apply(&mut menu, 0, input, driving, 0), input);
        }
        menu.values = LENGTHS.map(|n| n.saturating_sub(1));
        for driving in [false, true] {
            for time in [0, JUMP_HALF_US, 2 * JUMP_HALF_US] {
                assert_eq!(
                    apply(&mut menu, 0, PadState::default(), driving, time),
                    PadState::default()
                );
            }
        }
    }

    #[test]
    fn camera_and_swap_use_logical_axes_and_clamp() {
        let mut menu = Menu::default();
        let input = PadState {
            left_x: -0.25,
            left_y: 0.5,
            right_x: 0.5,
            right_y: -1.0,
            ..Default::default()
        };
        for (i, (x, y)) in [
            (0.5, -1.0),
            (0.2, -0.4),
            (0.35, -0.7),
            (0.75, -1.0),
            (1.0, -1.0),
        ]
        .into_iter()
        .enumerate()
        {
            menu.values[CAMERA] = i as u8;
            let p = apply(&mut menu, 0, input, false, 0);
            assert_eq!(
                p,
                PadState {
                    right_x: x,
                    right_y: y,
                    ..input
                }
            );
        }
        menu.values[SWAP] = 1;
        menu.values[INVERT] = 1;
        let p = apply(&mut menu, 0, input, true, 0);
        assert_eq!(
            (p.left_x, p.left_y, p.right_x, p.right_y),
            (0.5, -1.0, -0.5, -1.0)
        );
    }

    #[test]
    fn steering_and_throttle_are_driving_only_and_never_add_gas() {
        let mut menu = Menu::default();
        let input = PadState {
            buttons: A | RIGHT_SHOULDER,
            left_x: 0.8,
            left_y: 1.0,
            left_trigger: 0.9,
            right_trigger: 1.0,
            ..Default::default()
        };
        menu.values[SPRINT] = 1;
        menu.values[JUMP] = 1;
        for (i, (x, gas)) in [(0.8, 1.0), (0.4, 0.35), (1.0, 0.6), (-0.8, 0.85)]
            .into_iter()
            .enumerate()
        {
            menu.values[STEER] = i as u8;
            menu.values[THROTTLE] = i as u8;
            let foot = apply(&mut menu, 1, input, false, 0);
            assert_eq!(
                foot,
                PadState {
                    buttons: input.buttons | LEFT_STICK,
                    ..input
                }
            );
            let car = apply(&mut menu, 1, input, true, JUMP_HALF_US);
            assert_eq!(
                car,
                PadState {
                    left_x: x,
                    right_trigger: gas,
                    ..input
                }
            );
            let light = PadState {
                right_trigger: 0.2,
                ..Default::default()
            };
            assert_eq!(apply(&mut menu, 1, light, true, 0), light);
        }
    }

    #[test]
    fn sprint_needs_forward_intent_and_jump_needs_a_per_device_hold() {
        let mut menu = Menu::default();
        menu.values[SPRINT] = 1;
        menu.values[JUMP] = 1;
        for y in [-1.0, 0.0, 0.79, 0.8, 1.0] {
            let input = PadState {
                left_y: y,
                buttons: B,
                ..Default::default()
            };
            let p = apply(&mut menu, 0, input, false, 0);
            assert_eq!(p.buttons, if y >= 0.8 { B | LEFT_STICK } else { B });
        }
        let held = PadState {
            buttons: A | B,
            ..Default::default()
        };
        let half = JUMP_HALF_US;
        for (at, buttons) in [
            (0, A | B),
            (half - 1, A | B),
            (half, B),
            (half, B),
            (2 * half, A | B),
        ] {
            assert_eq!(apply(&mut menu, 0, held, false, at).buttons, buttons);
        }
        assert_eq!(apply(&mut menu, 0, held, false, 3 * half).buttons, B);
        assert_eq!(apply(&mut menu, 1, held, false, 3 * half), held);
        menu.release(0);
        assert_eq!(apply(&mut menu, 0, held, false, 3 * half), held);
        assert_eq!(apply(&mut menu, 0, held, false, 4 * half).buttons, B);
        assert_eq!(
            apply(&mut menu, 0, PadState::default(), false, 4 * half),
            PadState::default()
        );
        assert_eq!(apply(&mut menu, 0, held, false, 4 * half), held);
    }

    #[test]
    fn pages_presets_custom_and_individual_reset_work_without_touching_other_options() {
        let mut m = Menu::default();
        tap(&mut m, F7);
        for &page in &PAGES[1..] {
            tap(&mut m, TAB);
            assert_eq!(m.row, page);
        }
        tap(&mut m, TAB);
        assert_eq!(m.row, 0);
        consumed(&mut m, true, &[0xa0, TAB], &[]);
        assert_eq!(m.row, PAGES[4]);
        consumed(&mut m, true, &[], &[]);
        tap(&mut m, RIGHT);
        tap(&mut m, b'1');
        tap(&mut m, DOWN);
        tap(&mut m, DOWN);
        tap(&mut m, RIGHT);
        assert_eq!(&m.values[WHEEL..=BRAKE], &SETUPS[1]);
        tap(&mut m, b'2');
        tap(&mut m, BACK);
        assert_eq!(m.setup(), 4);
        assert_eq!(m.values[WHEEL], 0);
        assert_eq!(m.values[GAS], 1);
        assert_eq!(m.values[PAGES[4]], 1);
        tap(&mut m, UP);
        tap(&mut m, ENTER);
        assert_eq!(m.setup(), 0);
        assert_eq!(m.values[PAGES[4]], 1);
        tap(&mut m, b'R');
        assert_eq!(m.values, [0; ROWS]);
    }

    #[test]
    fn input_readout_and_driving_setup_operate_only_on_the_final_driving_pad() {
        let mut m = Menu::default();
        m.set_setup(3);
        m.values[HUD] = 1;
        m.values[PITCH] = 2;
        m.values[FLIP_X] = 1;
        m.values[INVERT] = 1;
        let raw = PadState { left_x: -0.5, right_x: 0.3, right_y: 0.8, left_trigger: 0.5, right_trigger: 1., ..Default::default() };
        let shown = apply(&mut m, 0, raw, true, 0);
        assert_eq!((shown.left_x, shown.right_trigger, shown.left_trigger), (-0.25, 0.85, 0.375));
        assert_eq!((shown.right_x, shown.right_y), (-0.3, -0.2));
        let _ = apply(&mut m, 1, PadState::default(), true, 0);
        assert_eq!(m.race_sample(), Some([0,0,85 | (38 << 8) | (75 << 16) | (3 << 24)]));
        assert_eq!(m.race_sample(), None);
        assert_eq!(apply(&mut m, 0, raw, false, 0), PadState { right_y: -0.8, ..raw });
        m.reset();
        assert_eq!(m.race_sample(), Some([0; 3]));
        assert_eq!(apply(&mut m, 0, raw, true, 1), raw);
    }

    #[test]
    fn native_view_keys_are_one_to_one_while_held_and_never_replay() {
        let mut m = Menu::default();
        let mut keys = sample(b"UONTG");
        m.keys(true, true, &mut keys, &mut vec![]);
        assert_eq!(keys, sample(b"UONTG"));
        assert_eq!(apply(&mut m, 0, PadState::default(), true, 0).buttons, 0);
        consumed(&mut m, true, &[], &[]);
        tap(&mut m, F7);
        tap(&mut m, b'3');
        tap(&mut m, DOWN); // Native view keys, below the camera itself.
        tap(&mut m, RIGHT);
        tap(&mut m, ESC);
        for (vk, bit) in VIEW_BUTTONS {
            for driving in [false, true] {
                for t in 0..3 {
                    consumed(&mut m, true, &[vk], &[vk]);
                    assert_eq!(apply(&mut m, 0, PadState::default(), driving, t).buttons, bit);
                    assert_eq!(apply(&mut m, 1, PadState::default(), driving, t).buttons, 0);
                }
                consumed(&mut m, true, &[], &[]);
                assert_eq!(apply(&mut m, 0, PadState::default(), driving, 8).buttons, 0);
            }
        }
        m.resume_keys = true;
        consumed(&mut m, false, &[b'U'], &[]);
        for _ in 0..3 {
            consumed(&mut m, true, &[b'U'], &[]);
            assert_eq!(m.native_buttons, 0);
        }
        consumed(&mut m, true, &[], &[]);
        consumed(&mut m, true, &[b'U'], &[]);
        assert_eq!(m.native_buttons, super::super::UP);
        consumed(&mut m, true, &[F7,b'U'], &[]);
        assert_eq!(m.native_buttons, 0);
        tap(&mut m, b'R');
        tap(&mut m, ESC);
        let mut keys = sample(&[b'U']);
        m.keys(true, true, &mut keys, &mut vec![]);
        assert_eq!(keys, sample(&[b'U']));
        assert_eq!(m.native_buttons, 0);
    }

    #[test]
    fn laps_are_opt_in_edge_triggered_and_can_be_cleared_independently() {
        let mut m = Menu::default();
        let mut forwarded = sample(&[F8, F9, b'7', b'8']);
        m.keys(true, true, &mut forwarded, &mut vec![]);
        assert_eq!(forwarded.len(), 4);
        consumed(&mut m, true, &[], &[]);
        tap(&mut m, F7);
        tap(&mut m, RIGHT);
        tap(&mut m, ESC);
        let at = |m: &mut Menu, now: u64, keys: &[u8]| {
            m.last_poll = Some(now);
            consumed(m, true, keys, &[]);
        };
        at(&mut m, 0, &[F8]);
        at(&mut m, 2_000_000, &[F8]);
        assert_eq!(m.timer.read(2_000_000).1, 0);
        at(&mut m, 2_000_001, &[]);
        at(&mut m, 3_000_000, &[b'7']);
        assert_eq!(m.timer.read(3_000_000).1 & 4095, 1);
        at(&mut m, 4_000_000, &[F9]);
        assert_eq!(m.timer.read(9_000_000).0 & 0xfffff, 100);
        at(&mut m, 9_000_000, &[b'8']);
        at(&mut m, 10_000_000, &[F7]);
        assert_eq!(m.timer.read(11_000_000).0 & 0xfffff, 200);
        assert_eq!(m.timer.read(11_000_000).0 >> 60, 2);
        tap(&mut m, DOWN);
        tap(&mut m, DOWN);
        tap(&mut m, DOWN);
        tap(&mut m, ENTER);
        assert_eq!(m.timer.read(20_000_000), (0, 0));
        assert!(m.timed());
        tap(&mut m, ESC);
        at(&mut m, 21_000_000, &[F8]);
        m.last_poll = Some(22_000_000);
        consumed(&mut m, false, &[], &[]);
        assert_eq!(m.timer.read(23_000_000).0 >> 60, 2);
        m.keys(true, false, &mut vec![], &mut vec![]);
        assert_eq!(m.timer.read(23_000_000), (0, 0));
    }

    #[test]
    fn short_confirmation_never_touches_settings_and_system_chords_do_not_become_view_actions() {
        let mut m = Menu { last_poll: Some(10), ..Default::default() };
        tap(&mut m, F7);
        tap(&mut m, b'R');
        assert_eq!(m.word(), OPEN | (3 << 61));
        m.last_poll = Some(1_500_010);
        assert_eq!(consumed(&mut m, true, &[], &[]), Some(OPEN));
        tap(&mut m, b'3');
        tap(&mut m, DOWN); // Native view keys, below the camera itself.
        tap(&mut m, ENTER);
        tap(&mut m, F7);
        let mut keys = sample(&[0x5b, b'T']);
        m.keys(true, true, &mut keys, &mut vec![]);
        assert_eq!(m.native_buttons, 0);
        consumed(&mut m, true, &[b'T'], &[]);
        assert_eq!(m.native_buttons, 0);
        consumed(&mut m, true, &[], &[]);
        consumed(&mut m, true, &[b'T'], &[]);
        assert_eq!(m.native_buttons, super::super::RIGHT_STICK);
    }

    #[test]
    fn native_view_stays_on_when_closed_and_does_not_synthesize_any_input() {
        let mut m = Menu::default();
        assert!(!m.first_person());
        tap(&mut m, F7);
        tap(&mut m, b'3');
        assert_eq!(m.row, FIRST_PERSON);
        tap(&mut m, ENTER);
        assert!(m.first_person());
        tap(&mut m, ESC);
        assert!(!m.capturing());
        assert!(m.first_person());
        assert_eq!(m.word() & 0x3f_ffff, 0);
        assert_eq!(m.word() & (1 << 22), 1 << 22);
        let pad = PadState { left_x: -0.55, right_x: 0.2, right_y: -0.3, right_trigger: 0.8, ..Default::default() };
        for drive in [true, false] {
            assert_eq!(apply(&mut m, 0, pad, drive, 180), pad);
            assert_eq!(m.native_buttons, 0);
        }
        consumed(&mut m, false, &[], &[]);
        assert!(m.first_person());
        consumed(&mut m, true, &[], &[]);
        tap(&mut m, F7);
        tap(&mut m, BACK);
        assert!(!m.first_person());
        tap(&mut m, LEFT);
        assert!(m.first_person());
        tap(&mut m, b'R');
        assert!(!m.first_person());
        tap(&mut m, RIGHT);
        assert!(m.first_person());
        assert_eq!(m.keys(true, false, &mut vec![], &mut vec![]),Some(0));
        assert!(!m.first_person());
    }

    #[test]
    fn losing_the_panel_while_away_cancels_the_camera_request() {
        let mut menu = Menu::default();
        tap(&mut menu, F7);
        tap(&mut menu, b'3');
        tap(&mut menu, ENTER);
        tap(&mut menu, ESC);
        consumed(&mut menu, false, &[], &[]);
        assert!(menu.first_person());
        assert_eq!(menu.keys(false, false, &mut vec![], &mut vec![]), None);
        assert!(!menu.first_person());
        assert_eq!(menu.word(), 0);
    }

    #[test]
    fn unsupported_build_cannot_enable_camera_and_still_has_the_view_shortcuts() {
        let mut m = Menu { camera_unavailable: true, ..Default::default() };
        tap(&mut m, F7);
        tap(&mut m, b'3');
        assert_ne!(m.word() & NO_CAMERA, 0);
        for k in [ENTER, RIGHT, LEFT, BACK] {
            tap(&mut m, k);
            assert!(!m.first_person());
            assert_eq!(m.values[FIRST_PERSON], 0);
        }
        tap(&mut m, DOWN);
        tap(&mut m, RIGHT);
        assert_eq!(m.values[VIEW_KEYS], 1);
        tap(&mut m, F7);
        assert_eq!(m.word() & NO_CAMERA, 0);
    }
}
