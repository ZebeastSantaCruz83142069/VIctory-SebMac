//! Session-only mod menu. The hub samples it once per host poll, before
//! scripted input is copied to a pad. It never injects events or pauses play.

use super::{A, KeyState, LEFT_STICK, PADS, PadState};

pub(super) const F6: u8 = 0x75;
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
// ABI 54. Row order is for navigation. Picture values keep their original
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

/// What one press asks of the open panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Close,
    ResetAll,
    Page(usize),
    Next,
    Prior,
    Up,
    Down,
    Default,
    Less,
    More,
    Apply,
}

/// Only the input that moved the selection may keep it moving.
/// A button on a different device can already be held at panel open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowInput {
    Key(u8),
    Pad { slot: usize, owner: Option<u64>, button: u32 },
}

/// The key and the pad's button for each. The first match wins, so two in one
/// poll never change two things. A pad resets everything only by its row: no
/// button for it that a thumb could find by accident.
static ACTS: [(u8, u32, Act); 15] = [
    (ESC, super::B, Act::Close),
    (b'R', 0, Act::ResetAll),
    (b'1', 0, Act::Page(0)),
    (b'2', 0, Act::Page(1)),
    (b'3', 0, Act::Page(2)),
    (b'4', 0, Act::Page(3)),
    (b'5', 0, Act::Page(4)),
    (TAB, super::RIGHT_SHOULDER, Act::Next),
    (0, super::LEFT_SHOULDER, Act::Prior),
    (UP, super::UP, Act::Up),
    (DOWN, super::DOWN, Act::Down),
    (BACK, super::X, Act::Default),
    (LEFT, super::LEFT, Act::Less),
    (RIGHT, super::RIGHT, Act::More),
    (ENTER, super::A, Act::Apply),
];
/// Held Up and Down run on through the rows. A value never does.
const REPEAT_AFTER_US: u64 = 400_000;
const REPEAT_US: u64 = 100_000;

/// What was just done, for a line on the screen (`Menu::extra`).
const TIMES_CLEARED: u64 = 1;
const STOCK_HANDLING: u64 = 2;
const ALL_RESET: u64 = 3;
const VIEW_ON: u64 = 4;
const VIEW_OFF: u64 = 5;
const VIEW_PENDING: u64 = 6;

/// First person as asked for here and as the title's own camera code has it.
#[derive(Clone, Copy, Default)]
enum Camera {
    #[default]
    Off,
    /// The title's count when it was asked for, and when that was.
    Asked(u32, u64),
    Taken,
}
/// How long the title may take before the menu says it is waited for.
const CAMERA_US: u64 = 1_000_000;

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

/// What became of the newest pictures, as far as the menu goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Panel {
    /// One reached the screen lately, with the menu's layer on it.
    Shown,
    /// None has: another app, Space or window is in front, a long load, a lost picture.
    Hidden,
    /// They are made, but the menu's layer cannot be drawn on them.
    Broken,
}

/// How long a picture on the screen vouches for the menu, and how long one
/// that cannot be drawn is waited for before the choices are given up.
const LEASE_US: u64 = 2_000_000;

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
    broken_since: Option<u64>,
    last_poll: Option<u64>,
    mouse_rearm: bool,
    jump_since: [Option<u64>; PADS + 1],
    jump_gap: [bool; PADS + 1],
    camera: Camera,
    /// Whose pad a slot's was, and the buttons seen up on it since it came.
    /// Only those can be pressed afresh.
    pad_up: [(Option<u64>, u32); PADS],
    pad_down: [u32; PADS],
    pad_fresh: [u32; PADS],
    /// Key signs to show: 0 the keyboard's, 1 Xbox, 2 PlayStation.
    signs: u8,
    repeat: Option<(Act, RowInput, u64)>,
    last_extra: u64,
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
    pub(super) fn panel(&mut self, feedback: u64, at_us: u64) -> Panel {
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
        let fresh = self
            .feedback_at
            .is_some_and(|t| at_us.saturating_sub(t) < LEASE_US);
        match self.feedback & 3 {
            1 if fresh => Panel::Shown,
            2 if fresh => Panel::Broken,
            _ => Panel::Hidden,
        }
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
            word |= OPEN;
        }
        for (i, &value) in self.values.iter().enumerate() {
            let v = if i == SETUP { self.setup() } else { value };
            word |= u64::from(v) << SHIFTS[i];
        }
        word
    }

    /// What the menu says beyond the choices. Bits 0 to 2 are what was just
    /// done, 3 and 4 the key signs, 5 a long camera wait, 6 a new request.
    fn extra(&self) -> u64 {
        if self.away {
            return 0;
        }
        let now = self.last_poll.unwrap_or(0);
        let waiting = matches!(self.camera, Camera::Asked(_, t) if now.saturating_sub(t) >= CAMERA_US);
        let pending = matches!(self.camera, Camera::Asked(..)) && !waiting;
        let code = match self.notice {
            Some((VIEW_ON, _)) if !matches!(self.camera, Camera::Taken) => VIEW_PENDING,
            Some((code, _)) => code,
            None => 0,
        };
        code | u64::from(self.signs) << 3 | u64::from(waiting) << 5 | u64::from(pending) << 6
    }

    pub(super) fn extra_sample(&mut self) -> Option<u64> {
        let extra = self.extra();
        (std::mem::replace(&mut self.last_extra, extra) != extra).then_some(extra)
    }

    /// `taken` moves when the title's camera code takes the choice up. Sample
    /// it before the request goes out, or a quick answer would be missed.
    pub(super) fn camera(&mut self, taken: u32) {
        self.camera = match self.camera {
            _ if !self.first_person() => Camera::Off,
            Camera::Off => Camera::Asked(taken, self.last_poll.unwrap_or(0)),
            Camera::Asked(was, _) if was != taken => Camera::Taken,
            asked_or_taken => asked_or_taken,
        };
    }

    /// The pads as the host has them, every poll and before anything guards
    /// them. A button held since before the panel opened, or since its pad
    /// came, is no press.
    pub(super) fn buttons(&mut self, pads: &[Option<PadState>; PADS], sources: &PadSources) {
        (self.pad_down, self.pad_fresh) = ([0; PADS], [0; PADS]);
        for (slot, pad) in pads.iter().enumerate() {
            let (owner, up) = &mut self.pad_up[slot];
            let Some(pad) = pad else {
                *up = 0;
                continue;
            };
            if sources.synthetic[slot] {
                continue; // a watchdog's zero is no release
            }
            if *owner != sources.hid[slot] {
                (*owner, *up) = (sources.hid[slot], 0);
            }
            self.pad_down[slot] = pad.buttons;
            self.pad_fresh[slot] = pad.buttons & *up;
            *up = !pad.buttons;
        }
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
        // The open panel shows the laps itself, with the display on or off.
        let snapshot = if self.away || (self.values[HUD] == 0 && !self.open) {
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

    fn step(&mut self, down: Keys, shown: bool) {
        let pressed = |vk| down.has(vk) && !self.previous.has(vk);
        let now = self.last_poll.unwrap_or(0);
        let toggle = shown && (pressed(F7) || (down.command_shift() && pressed(b'M')));
        let view = shown && !self.camera_unavailable && !down.system_modifier() && pressed(F6);
        let mark = pressed(F8) || pressed(b'7');
        let pause = pressed(F9) || pressed(b'8');
        let act = if self.open && !toggle && !view { self.act(down, now) } else { None };
        if toggle || act.is_some() || self.notice.is_some_and(|(_, until)| now >= until) {
            self.notice = None;
        }
        // These shortcuts bypass act. They take over the prompts and
        // interrupt held row movement just like a fresh keyboard action.
        if toggle || view {
            self.signs = 0;
            self.repeat = None;
        }
        if toggle {
            self.open = !self.open;
            if self.open {
                self.timer.suspend(now);
            }
        } else if view {
            // From the seat, with no panel and no control taken.
            self.values[FIRST_PERSON] ^= 1;
            self.confirm(if self.first_person() { VIEW_ON } else { VIEW_OFF });
        } else if let Some(act) = act {
            self.perform(act);
        } else if !self.open && self.timed() && !down.system_modifier() {
            // A host clock: a mark counts even while the picture is late.
            if mark {
                self.timer.split(now);
            } else if pause {
                self.timer.pause(now);
            }
        }
    }

    /// At most one action a poll, the keyboard's before the pad's.
    fn act(&mut self, down: Keys, now: u64) -> Option<Act> {
        let key = ACTS.iter().find(|a| a.0 != 0 && down.has(a.0) && !self.previous.has(a.0));
        let fresh = if let Some(&(vk, _, act)) = key {
            self.signs = 0;
            let back = down.has(0xa0) || down.has(0xa1) || down.has(0x10);
            Some((if act == Act::Next && back { Act::Prior } else { act }, RowInput::Key(vk)))
        } else {
            // Resolve action priority first, just as for a single pad.
            ACTS.iter().find_map(|&(_, button, act)| {
                let slot = self.pad_fresh.iter().position(|bits| bits & button != 0)?;
                let owner = self.pad_up[slot].0;
                self.signs = if owner.is_some() { 2 } else { 1 };
                Some((act, RowInput::Pad { slot, owner, button }))
            })
        };
        if let Some((act, source)) = fresh {
            self.repeat = matches!(act, Act::Up | Act::Down)
                .then(|| (act, source, now.saturating_add(REPEAT_AFTER_US)));
            return Some(act);
        }
        let (held, source, at) = self.repeat?;
        let still = match source {
            RowInput::Key(vk) => down.has(vk),
            RowInput::Pad { slot, owner, button } => {
                self.pad_up[slot].0 == owner && self.pad_down[slot] & button != 0
            }
        };
        if !still {
            self.repeat = None;
        } else if now >= at {
            self.repeat = Some((held, source, now.saturating_add(REPEAT_US)));
            return Some(held);
        }
        None
    }

    fn perform(&mut self, act: Act) {
        let page = PAGES.partition_point(|&i| i <= self.row) - 1;
        match (act, self.row) {
            (Act::Close, _) => self.open = false,
            (Act::ResetAll, _) | (Act::Apply, RESET) => {
                self.reset();
                self.confirm(ALL_RESET);
            }
            (Act::Page(n), _) => self.row = PAGES[n],
            (Act::Next, _) => self.row = PAGES[(page + 1) % PAGES.len()],
            (Act::Prior, _) => self.row = PAGES[(page + PAGES.len() - 1) % PAGES.len()],
            (Act::Up, row) => self.row = (row + ROWS - 1) % ROWS,
            (Act::Down, row) => self.row = (row + 1) % ROWS,
            (Act::Apply, CLEAR_TIMES) => {
                self.timer = race::Timer::default();
                self.confirm(TIMES_CLEARED);
            }
            (Act::Apply, RESET_DRIVE) | (Act::Default, SETUP) => {
                self.set_setup(0);
                self.confirm(STOCK_HANDLING);
            }
            (_, FIRST_PERSON) if self.camera_unavailable => {}
            (_, row) if LENGTHS[row] == 0 => {}
            (_, row) => {
                let n = LENGTHS[row];
                let old = if row == SETUP { self.setup() } else { self.values[row] };
                let next = match act {
                    Act::Default => 0,
                    Act::Less => (old + n - 1) % n,
                    // On from Custom, which no press can choose, to Stock.
                    _ if old >= n => 0,
                    _ => (old + 1) % n,
                };
                if row == SETUP {
                    self.set_setup(next as usize);
                } else {
                    self.values[row] = next;
                }
            }
        }
    }

    /// Capture the whole closing sample, then only keys still held from it.
    /// Background polls cannot prove a release. The host preference controls
    /// ordinary keys on return. Keep captured menu keys out of both lists.
    pub(super) fn keys(
        &mut self,
        foreground: bool,
        panel: Panel,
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
            for vk in [F6, F8, F9, b'7', b'8', b'U', b'O', b'N', b'G', b'T'] {
                if raw.has(vk) && ((self.timed() && matches!(vk, F8 | F9 | b'7' | b'8'))
                    || (vk == F6 && !self.camera_unavailable)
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
        // The choices are the player's, first person included. They outlast
        // every picture that is hidden, late or lost. Give them up only in
        // front of pictures that go on without the menu's layer: nothing
        // could switch them off again.
        let shown = panel == Panel::Shown;
        let now = self.last_poll.unwrap_or(0);
        let mut give_up = false;
        if foreground && panel == Panel::Broken {
            let since = *self.broken_since.get_or_insert(now);
            give_up = now.saturating_sub(since) >= LEASE_US && self.values != [0; ROWS];
        } else {
            self.broken_since = None;
        }
        // A held throttle must not jump from a capped value to full input.
        let reset_controls = give_up
            && (self.values[WHEEL..FIRST_PERSON].iter().any(|&v| v != 0)
                || self.values[VIEW_KEYS..=JUMP].iter().any(|&v| v != 0));
        if give_up {
            // These belonged to the lap timer up to this poll. Releasing
            // them is the only way to start a new press in the game.
            if self.timed() {
                for vk in [F8, F9, b'7', b'8'] {
                    if raw.has(vk) {
                        self.held.insert(vk);
                    }
                }
            }
            tracing::warn!("mod menu: cannot be drawn, every choice is back to the launch profile");
            self.reset();
            self.row = 0;
        }
        if focus_change {
            self.timer.suspend(now);
        }
        if focus_change || !shown {
            self.notice = None;
            self.repeat = None;
            self.open = false;
        }
        // The poll that takes an open panel away still belongs to it.
        if !focus_change && (shown || !was_open) {
            self.step(down, shown);
        }
        self.pad_fresh = [0; PADS]; // a press is good for one poll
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
            let shortcut = raw.command_shift() && (shown || raw.has(b'M'));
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
                if (k.virtual_key == F6 && !self.camera_unavailable)
                    || (native && VIEW_BUTTONS.iter().any(|p| p.0 == k.virtual_key))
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
        let word = menu.keys(foreground, Panel::Shown, &mut keys, &mut scripted);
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
        assert_eq!(virtual_key("F6"), Some(F6));
        assert_eq!(virtual_key("F7"), Some(0x76));
        assert_eq!(virtual_key("F70"), None);
        tap(&mut menu, F7);
        tap(&mut menu, RIGHT);
        assert_eq!(menu.word(), OPEN | (1 << SHIFTS[HUD]));
        assert_eq!(Menu::configured(Some("1")).unwrap().word(), 0);
    }

    #[test]
    fn only_fresh_successful_presentations_allow_menu_capture() {
        use Panel::{Broken, Hidden, Shown};
        let mut m = Menu::default();
        for (feedback, at, panel) in [
            (0, 0, Hidden),
            (5, 500, Shown),
            (5, 2_000_499, Shown),
            (5, 2_000_500, Hidden),
            (4, 2_000_501, Hidden),
            (9, 2_000_502, Shown),
            (12, 2_000_503, Hidden), // a lost picture revokes at once
            (9, 2_000_504, Hidden),  // and an older ticket says nothing new
            (17, 2_000_505, Shown),
            (22, 2_000_506, Broken),
            (22, 4_000_505, Broken),
            (22, 4_000_506, Hidden), // silence is no proof of a broken menu
            (25, 4_000_507, Shown),
        ] {
            assert_eq!(m.panel(feedback, at), panel, "{feedback} at {at}");
        }
    }

    #[test]
    fn a_ticket_seen_after_a_long_poll_gap_needs_a_successor() {
        let mut m = Menu::default();
        assert_eq!(m.panel(5, 100), Panel::Shown);
        assert_eq!(m.panel(9, 2_000_100), Panel::Hidden);
        assert_eq!(m.panel(9, 2_008_100), Panel::Hidden);
        assert_eq!(m.panel(13, 2_016_100), Panel::Shown);
    }

    #[test]
    fn unavailable_chord_cannot_become_map_sprint_or_handbrake() {
        let mut menu = Menu::default();
        let chord = [0x5b, 0xa0, b'M'];
        let mut prefix = sample(&[0x5b, 0xa0, b'W']);
        assert_eq!(menu.keys(true, Panel::Hidden, &mut prefix, &mut vec![]), None);
        assert_eq!(prefix, sample(&[0x5b, 0xa0, b'W']));
        let mut keys = sample(&[0x5b, 0xa0, b'M', b'W', ENTER]);
        let mut script = sample(&[b'M', b'W']);
        assert_eq!(menu.keys(true, Panel::Hidden, &mut keys, &mut script), None);
        assert!(!menu.capturing());
        assert_eq!(keys, sample(&[b'W', ENTER]));
        assert_eq!(script, sample(&[b'W']));
        // Feedback returning mid-hold must neither open nor leak a partial release.
        assert_eq!(consumed(&mut menu, true, &chord, &[]), None);
        assert_eq!(consumed(&mut menu, true, &[0xa0, b'M'], &[]), None);
        assert_eq!(consumed(&mut menu, true, &[0xa0], &[]), None);
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        let mut ordinary = sample(&[0xa0, b'M', b'W']);
        assert_eq!(menu.keys(true, Panel::Shown, &mut ordinary, &mut vec![]), None);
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
        assert_eq!(m.keys(true, Panel::Hidden, &mut prefix, &mut vec![]), Some(0));
        let mut keys = sample(&chord);
        let mut scripted = sample(&[b'M']);
        assert_eq!(m.keys(true, Panel::Hidden, &mut keys, &mut scripted), None);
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
    fn a_missing_panel_cannot_capture_controls_and_loses_no_choice() {
        let mut menu = Menu::default();
        let mut keys = sample(&[F7, ENTER]);
        assert_eq!(menu.keys(true, Panel::Hidden, &mut keys, &mut vec![]), None);
        assert_eq!(keys.len(), 2);
        assert!(!menu.capturing());
        assert_eq!(menu.keys(true, Panel::Shown, &mut vec![], &mut vec![]), None);
        tap(&mut menu, F7);
        tap(&mut menu, DOWN);
        tap(&mut menu, RIGHT);
        assert!(menu.open);
        let chosen = (1 << 56) | (1 << SHIFTS[1]);
        for panel in [Panel::Hidden, Panel::Broken] {
            let mut keys = sample(&[ENTER]);
            assert_eq!(menu.keys(true, panel, &mut keys, &mut vec![]), Some(chosen));
            assert!(keys.is_empty() && !menu.open);
            // Return belonged to the panel until it is let go. Then it is the game's.
            let mut keys = sample(&[ENTER]);
            assert_eq!(menu.keys(true, panel, &mut keys, &mut vec![]), None);
            assert!(keys.is_empty() && !menu.capturing());
            assert_eq!(menu.keys(true, panel, &mut vec![], &mut vec![]), None);
            let mut keys = sample(&[ENTER]);
            assert_eq!(menu.keys(true, panel, &mut keys, &mut vec![]), None);
            assert_eq!(keys.len(), 1);
            assert_eq!(menu.keys(true, Panel::Shown, &mut vec![], &mut vec![]), None);
            tap(&mut menu, F7);
            assert_eq!(menu.word(), OPEN | chosen);
        }
    }

    /// As in a real session: the game kept drawing for two minutes and
    /// nothing reached the screen, then it came back.
    #[test]
    fn choices_first_person_and_the_lap_outlast_a_picture_nobody_can_see() {
        for foreground in [false, true] {
            let mut m = Menu::default();
            m.values[HUD] = 1;
            m.values[THROTTLE] = 2;
            m.values[FIRST_PERSON] = 1;
            m.values[PAGES[4]] = 1;
            let chosen = m.values;
            let word = m.word();
            let mut feedback = 5;
            let mut at = 0;
            let mut poll = |m: &mut Menu, front: bool, feedback: u64, held: &[u8]| {
                at += 8000;
                let panel = m.panel(feedback, at);
                let mut keys = sample(held);
                m.keys(front, panel, &mut keys, &mut vec![]);
                (panel, keys.len())
            };
            assert_eq!(poll(&mut m, true, feedback, &[]).0, Panel::Shown);
            poll(&mut m, true, feedback, &[F8]);
            poll(&mut m, true, feedback, &[]);
            let mut last = Panel::Shown;
            for _ in 0..121 * 125 {
                last = poll(&mut m, foreground, feedback, &[]).0;
                assert!(m.first_person());
            }
            assert_eq!(last, Panel::Hidden);
            assert_eq!(m.values, chosen);
            // A host clock: paused by leaving the game, not by a late picture.
            let running = m.timer.read(m.last_poll.unwrap()).0;
            assert_eq!(running >> 60, if foreground { 1 } else { 2 });
            assert_eq!(running & 0xfffff, if foreground { 12_100 } else { 1 });
            // A mark counts even before the next picture is up.
            poll(&mut m, true, feedback, &[]);
            assert_eq!(poll(&mut m, true, feedback, &[b'7']), (Panel::Hidden, 0));
            assert_eq!(m.timer.read(m.last_poll.unwrap()).1 & 4095, u64::from(foreground));
            feedback += 4;
            assert_eq!(poll(&mut m, true, feedback, &[]).0, Panel::Shown);
            assert_eq!(m.word(), word);
            // One lost picture with the panel open closes it, and no more.
            poll(&mut m, true, feedback, &[F7]);
            assert!(m.open);
            poll(&mut m, true, feedback + 3, &[]);
            assert!(!m.open && m.first_person());
            assert_eq!(m.values, chosen);
        }
    }

    #[test]
    fn a_menu_that_cannot_be_drawn_gives_every_choice_up_with_the_controls_at_rest() {
        let mut m = Menu::default();
        m.values[THROTTLE] = 1;
        m.values[FIRST_PERSON] = 1;
        let input = PadState {
            right_trigger: 1.0,
            ..Default::default()
        };
        let mut shown = input;
        m.apply(0, &mut shown, 0, true, 0);
        assert_eq!(shown.right_trigger, 0.35);
        let mut pads = [None; PADS];
        // When, what the display says, given up by then, and whether what
        // is held still plays.
        for (at, panel, gone, plays) in [
            (0, Panel::Broken, false, true),
            (1_999_999, Panel::Broken, false, true),
            (2_000_000, Panel::Shown, false, true), // it was only a moment
            (3_000_000, Panel::Broken, false, true),
            (4_999_999, Panel::Broken, false, true),
            (5_000_000, Panel::Broken, true, false),
            (5_008_000, Panel::Broken, true, false),
            (5_016_000, Panel::Shown, true, false),
        ] {
            m.last_poll = Some(at);
            let before = m.values;
            let mut keys = sample(&[b'W']);
            let change = m.keys(true, panel, &mut keys, &mut vec![]);
            assert_eq!(m.values == [0; ROWS], gone, "at {at}");
            assert_eq!(change, (before != m.values).then_some(0));
            assert_eq!(keys.len(), usize::from(plays));
            pads[0] = Some(input);
            m.guard_pads(&mut pads, PadSources::default(), false);
            assert_eq!(pads[0], Some(if plays { input } else { PadState::default() }));
        }
        assert!(!m.first_person());
        let _ = m.keys(true, Panel::Shown, &mut vec![], &mut vec![]);
        pads[0] = Some(PadState::default());
        m.guard_pads(&mut pads, PadSources::default(), false);
        let mut keys = sample(&[b'W']);
        let _ = m.keys(true, Panel::Shown, &mut keys, &mut vec![]);
        assert_eq!(keys.len(), 1);
        pads[0] = Some(input);
        m.guard_pads(&mut pads, PadSources::default(), false);
        assert_eq!(pads[0], Some(input));
        // Another window in front is no reason, however long.
        m.values[FIRST_PERSON] = 1;
        for at in [6_000_000, 9_000_000, 90_000_000] {
            m.last_poll = Some(at);
            let _ = m.keys(false, Panel::Broken, &mut vec![], &mut vec![]);
        }
        assert!(m.first_person());
    }

    #[test]
    fn giving_up_picture_only_options_keeps_controls_live() {
        let mut m = Menu::default();
        m.values[PAGES[4]] = 1;
        for (at, change) in [(0, None), (2_000_000, Some(0)), (2_008_000, None)] {
            m.last_poll = Some(at);
            let mut keys = sample(&[b'W']);
            assert_eq!(m.keys(true, Panel::Broken, &mut keys, &mut vec![]), change);
            assert!(!m.capturing());
            assert_eq!(keys.len(), 1);
        }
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
            assert_eq!(menu.keys(true, Panel::Shown, &mut keys, &mut script), None);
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
        assert_eq!(menu.keys(true, Panel::Shown, &mut keys, &mut Vec::new()), None);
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
            assert_eq!(m.keys(true, Panel::Shown, &mut moving, &mut vec![]), None);
            assert_eq!(moving, sample(&[b'W']));
            assert_eq!(consumed(&mut m, false, &[], &[]), None);
            for _ in 0..2 {
                let mut keys = sample(&[F7, 0x5b, 0xa0, b'M', b'W']);
                assert_eq!(m.keys(true, Panel::Shown, &mut keys, &mut vec![]), None);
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
            assert_eq!(m.keys(true, Panel::Shown, &mut keys, &mut vec![]), None);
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
            let _ = m.keys(true, Panel::Shown, &mut keys, &mut script);
            assert_eq!(keys, sample(&[b'W']));
            assert!(script.is_empty());
            assert!(!m.open);
        }
        let _ = consumed(&mut m, true, &[], &[]);
        let mut play = sample(&[0xa0, b'M', DOWN, ENTER]);
        let expected = play.clone();
        let _ = m.keys(true, Panel::Shown, &mut play, &mut vec![]);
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
        m.keys(true, Panel::Shown, &mut keys, &mut vec![]);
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
        m.keys(true, Panel::Shown, &mut keys, &mut vec![]);
        assert_eq!(keys, sample(&[b'U']));
        assert_eq!(m.native_buttons, 0);
    }

    #[test]
    fn a_lost_hud_keeps_lap_keys_until_release_without_stopping_the_car() {
        for mode in [1, 2] {
            let mut m = Menu::default();
            m.values[HUD] = mode;
            for now in [0, LEASE_US - 1, LEASE_US, LEASE_US + 1] {
                m.last_poll = Some(now);
                let mut physical = sample(&[F8, F9, b'7', b'8', b'W']);
                let mut script = sample(&[F8, F9, b'7', b'8', b'A']);
                m.keys(true, Panel::Broken, &mut physical, &mut script);
                assert_eq!(m.timed(), now < LEASE_US);
                assert_eq!(physical, sample(&[b'W']));
                assert_eq!(script, sample(&[b'A']));
            }
            let mut physical = sample(&[b'7', F9]);
            let mut script = sample(&[F8, b'8']);
            m.keys(true, Panel::Shown, &mut physical, &mut script);
            assert!(physical.is_empty() && script.is_empty());
            consumed(&mut m, true, &[], &[]);
            let keys = sample(&[F8, F9, b'7', b'8']);
            let (mut physical, mut script) = (keys.clone(), keys.clone());
            m.keys(true, Panel::Shown, &mut physical, &mut script);
            assert_eq!(physical, keys);
            assert_eq!(script, keys);
        }
    }

    #[test]
    fn laps_are_opt_in_edge_triggered_and_can_be_cleared_independently() {
        let mut m = Menu::default();
        let mut forwarded = sample(&[F8, F9, b'7', b'8']);
        m.keys(true, Panel::Shown, &mut forwarded, &mut vec![]);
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
        m.keys(true, Panel::Hidden, &mut vec![], &mut vec![]);
        assert_eq!(m.timer.read(23_000_000).0 >> 60, 2);
    }

    #[test]
    fn short_confirmation_never_touches_settings_and_system_chords_do_not_become_view_actions() {
        let mut m = Menu { last_poll: Some(10), ..Default::default() };
        tap(&mut m, F7);
        tap(&mut m, b'R');
        assert_eq!((m.word(), m.extra_sample()), (OPEN, Some(ALL_RESET)));
        assert_eq!(m.extra_sample(), None);
        m.last_poll = Some(1_500_010);
        assert_eq!(consumed(&mut m, true, &[], &[]), None);
        assert_eq!((m.word(), m.extra_sample()), (OPEN, Some(0)));
        tap(&mut m, b'3');
        tap(&mut m, DOWN); // Native view keys, below the camera itself.
        tap(&mut m, ENTER);
        tap(&mut m, F7);
        let mut keys = sample(&[0x5b, b'T']);
        m.keys(true, Panel::Shown, &mut keys, &mut vec![]);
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
        let closed = m.word() & !OPEN;
        assert_eq!(m.keys(true, Panel::Hidden, &mut vec![], &mut vec![]), Some(closed));
        assert!(m.first_person());
    }

    #[test]
    fn f6_switches_first_person_from_the_seat_and_never_reaches_the_game() {
        let mut m = Menu { last_poll: Some(0), ..Default::default() };
        let poll = |m: &mut Menu, front, panel, held: &[u8]| {
            let mut keys = sample(held);
            let _ = m.keys(front, panel, &mut keys, &mut vec![]);
            keys
        };
        // Held it is still one press, and the car stays under control.
        for _ in 0..3 {
            assert_eq!(poll(&mut m, true, Panel::Shown, &[F6, b'W']), sample(&[b'W']));
            assert!(m.first_person() && !m.open && !m.capturing());
        }
        assert_eq!(m.extra(), VIEW_PENDING);
        m.camera(8);
        assert_eq!(m.extra(), VIEW_PENDING | (1 << 6));
        m.last_poll = Some(CAMERA_US);
        m.camera(8);
        assert_eq!(m.extra(), VIEW_PENDING | (1 << 5));
        m.camera(9);
        assert_eq!(m.extra(), VIEW_ON);
        m.last_poll = Some(1_500_000);
        poll(&mut m, true, Panel::Shown, &[]);
        assert_eq!(m.extra(), 0);
        poll(&mut m, true, Panel::Shown, &[F6]);
        assert!(!m.first_person());
        assert_eq!(m.extra(), VIEW_OFF);
        poll(&mut m, true, Panel::Shown, &[]);
        // Not with a system chord, and not while no picture shows the change.
        for modifier in [0x5b, 0x5c, 0xa2, 0xa3, 0xa4, 0xa5] {
            assert_eq!(poll(&mut m, true, Panel::Shown, &[modifier, F6]), sample(&[modifier]));
            poll(&mut m, true, Panel::Shown, &[]);
        }
        for panel in [Panel::Hidden, Panel::Broken] {
            assert!(poll(&mut m, true, panel, &[F6]).is_empty());
            assert!(poll(&mut m, true, Panel::Shown, &[F6]).is_empty());
            poll(&mut m, true, Panel::Shown, &[]);
        }
        assert!(!m.first_person());
        // Held on the way back from another app it is no press either.
        for resume in [false, true] {
            m.resume_keys = resume;
            assert!(poll(&mut m, false, Panel::Shown, &[]).is_empty());
            for _ in 0..3 {
                assert!(poll(&mut m, true, Panel::Shown, &[F6]).is_empty());
                assert!(!m.first_person());
            }
            poll(&mut m, true, Panel::Shown, &[]);
        }
        // With the panel open the row follows and the selection stays.
        tap(&mut m, F7);
        tap(&mut m, DOWN);
        tap(&mut m, F6);
        assert!(m.open && m.first_person());
        assert_eq!(m.word(), OPEN | (1 << 56) | (1 << SHIFTS[FIRST_PERSON]));
        tap(&mut m, ESC);
        // A build without the camera has no use for the key.
        let mut m = Menu { camera_unavailable: true, ..Default::default() };
        assert_eq!(poll(&mut m, true, Panel::Shown, &[F6]), sample(&[F6]));
        assert!(!m.first_person() && m.extra() == 0);
    }

    #[test]
    fn a_camera_the_title_has_not_taken_up_yet_is_waited_for() {
        let mut m = Menu::default();
        let waited = |m: &mut Menu, now, taken| {
            m.last_poll = Some(now);
            m.camera(taken);
            m.extra() & (1 << 5) != 0
        };
        for on in [1_000, 200_000_000] {
            assert!(!waited(&mut m, on - 1, 7));
            m.values[FIRST_PERSON] = 1;
            assert!(!waited(&mut m, on, 7));
            assert!(!waited(&mut m, on + CAMERA_US - 1, 7));
            assert!(waited(&mut m, on + CAMERA_US, 7));
            assert!(waited(&mut m, on + 60_000_000, 7));
            assert!(!waited(&mut m, on + 60_008_000, 8));
            // Taken up once is enough. A long load later is not a refusal.
            assert!(!waited(&mut m, on + 120_000_000, 8));
            m.values[FIRST_PERSON] = 0;
            assert!(!waited(&mut m, on + 120_008_000, 8));
        }
        // Nothing is said over another app.
        m.values[FIRST_PERSON] = 1;
        waited(&mut m, 400_000_000, 8);
        assert!(waited(&mut m, 402_000_000, 8));
        consumed(&mut m, false, &[], &[]);
        assert_eq!(m.extra(), 0);
    }

    /// One poll of a pad: what the title gets of it.
    fn pad_poll(m: &mut Menu, slot: usize, buttons: u32, sources: PadSources) -> u32 {
        let mut pads = [None; PADS];
        pads[slot] = Some(PadState { buttons, ..Default::default() });
        m.buttons(&pads, &sources);
        let _ = m.keys(true, Panel::Shown, &mut vec![], &mut vec![]);
        m.guard_pads(&mut pads, sources, false);
        pads[slot].unwrap().buttons
    }

    #[test]
    fn any_pad_works_the_open_panel_and_no_press_reaches_the_game() {
        for slot in 0..PADS {
            let mut m = Menu::default();
            let sources = PadSources::default();
            let press = |m: &mut Menu, button| {
                for held in [button, button, 0] {
                    assert_eq!(pad_poll(m, slot, held, sources), 0);
                }
            };
            // Closed, the pad is the game's alone.
            pad_poll(&mut m, slot, 0, sources);
            assert_eq!(pad_poll(&mut m, slot, super::super::DOWN, sources), super::super::DOWN);
            assert_eq!(m.word(), 0);
            // Held as the panel opens, and long after, it is no press.
            let _ = m.keys(true, Panel::Shown, &mut sample(&[F7]), &mut vec![]);
            for _ in 0..3 {
                assert_eq!(pad_poll(&mut m, slot, super::super::DOWN, sources), 0);
            }
            assert_eq!((m.word(), m.signs), (OPEN, 0));
            pad_poll(&mut m, slot, 0, sources);
            press(&mut m, super::super::DOWN);
            assert_eq!((m.row, m.signs), (1, 1));
            press(&mut m, super::super::UP);
            press(&mut m, super::super::RIGHT);
            press(&mut m, super::super::RIGHT);
            press(&mut m, super::super::LEFT);
            assert_eq!(m.word(), OPEN | (1 << SHIFTS[HUD]));
            press(&mut m, A);
            assert_eq!(m.values[HUD], 2);
            press(&mut m, super::super::X);
            assert_eq!(m.word(), OPEN);
            press(&mut m, RIGHT_SHOULDER);
            press(&mut m, RIGHT_SHOULDER);
            assert_eq!(m.row, FIRST_PERSON);
            press(&mut m, A);
            assert!(m.first_person());
            press(&mut m, super::super::LEFT_SHOULDER);
            press(&mut m, super::super::LEFT_SHOULDER);
            press(&mut m, super::super::LEFT_SHOULDER);
            press(&mut m, super::super::UP);
            assert_eq!(m.row, PAGES[4] - 1);
            // Two at once are one action, and the rest is not saved for later.
            press(&mut m, super::super::DOWN | super::super::RIGHT);
            assert_eq!((m.row, m.values[PAGES[4]]), (PAGES[4], 0));
            press(&mut m, super::super::UP);
            tap(&mut m, UP);
            assert_eq!(m.signs, 0);
            // B closes, and stays the panel's until it is let go.
            press(&mut m, B);
            assert!(!m.open && m.first_person());
            assert_eq!(pad_poll(&mut m, slot, B, sources), B);
        }
    }

    #[test]
    fn a_pad_that_comes_or_falls_silent_with_a_button_down_presses_nothing() {
        let mut m = Menu::default();
        tap(&mut m, F7);
        let down = super::super::DOWN;
        let plain = PadSources::default();
        let quiet = PadSources { synthetic: [true; PADS], ..plain };
        let hid = |id| PadSources { hid: [Some(id), None, None, None], ..plain };
        pad_poll(&mut m, 0, down, plain); // it comes with the button held
        pad_poll(&mut m, 0, 0, quiet); // a watchdog's zero
        pad_poll(&mut m, 0, down, plain);
        assert_eq!(m.row, 0);
        pad_poll(&mut m, 0, 0, plain);
        pad_poll(&mut m, 0, down, plain);
        assert_eq!((m.row, m.signs), (1, 1));
        // Another pad takes the slot over, then leaves and comes back.
        for (id, row) in [(5, 2), (6, 3)] {
            pad_poll(&mut m, 0, down, hid(id));
            assert_eq!(m.row, row - 1);
            pad_poll(&mut m, 0, 0, hid(id));
            pad_poll(&mut m, 0, down, hid(id));
            assert_eq!((m.row, m.signs), (row, 2));
        }
        m.buttons(&[None; PADS], &plain);
        pad_poll(&mut m, 0, down, hid(6));
        assert_eq!(m.row, 3);
    }

    #[test]
    fn reopening_by_keyboard_restores_the_keyboard_prompts() {
        for owner in [None, Some(5)] {
            let mut sources = PadSources::default();
            sources.hid[0] = owner;
            let mut m = Menu::default();
            tap(&mut m, F7);
            assert_eq!(pad_poll(&mut m, 0, 0, sources), 0);
            assert_eq!(pad_poll(&mut m, 0, B, sources), 0);
            assert!(!m.open && m.signs != 0);
            assert_eq!(pad_poll(&mut m, 0, 0, sources), 0);
            tap(&mut m, F7);
            assert!(m.open);
            assert_eq!((m.extra() >> 3) & 3, 0);
        }
    }

    #[test]
    fn a_view_shortcut_interrupts_held_pad_navigation() {
        let down = super::super::DOWN;
        let sources = PadSources::default();
        let mut m = Menu::default();
        tap(&mut m, F7);
        assert_eq!(pad_poll(&mut m, 0, 0, sources), 0);
        assert_eq!(pad_poll(&mut m, 0, down, sources), 0);
        assert_eq!((m.row, m.signs), (1, 1));
        tap(&mut m, F6);
        assert!(m.first_person() && m.open);
        m.last_poll = Some(REPEAT_AFTER_US);
        assert_eq!(pad_poll(&mut m, 0, down, sources), 0);
        assert_eq!((m.row, m.signs, m.repeat), (1, 0, None));
        assert_eq!(pad_poll(&mut m, 0, 0, sources), 0);
        assert_eq!(pad_poll(&mut m, 0, down, sources), 0);
        assert_eq!((m.row, m.signs), (2, 1));
    }

    #[test]
    fn menu_repeat_belongs_to_the_fresh_input() {
        let d = super::super::DOWN;
        // A pad held on connection cannot continue a keyboard tap.
        let mut m = Menu::default();
        pad_poll(&mut m, 0, d, PadSources::default());
        tap(&mut m, F7);
        consumed(&mut m, true, &[DOWN], &[]);
        assert_eq!(m.row, 1);
        m.last_poll = Some(REPEAT_AFTER_US);
        pad_poll(&mut m, 0, d, PadSources::default());
        assert_eq!((m.row, m.repeat), (1, None));

        // A held key cannot resume a later, released pad movement.
        let mut m = Menu::default();
        tap(&mut m, F7);
        let mut pads = [None; PADS];
        pads[0] = Some(PadState::default());
        m.buttons(&pads, &PadSources::default());
        consumed(&mut m, true, &[DOWN], &[]);
        pads[0].as_mut().unwrap().buttons = d;
        m.buttons(&pads, &PadSources::default());
        consumed(&mut m, true, &[DOWN], &[]);
        assert_eq!((m.row, m.signs), (2, 1));
        m.last_poll = Some(REPEAT_AFTER_US);
        pads[0].as_mut().unwrap().buttons = 0;
        m.buttons(&pads, &PadSources::default());
        consumed(&mut m, true, &[DOWN], &[]);
        assert_eq!((m.row, m.repeat), (2, None));

        // Neither a second held slot nor a new owner of the same slot
        // may inherit an armed repeat. A fresh press must still work.
        for other_slot in [true, false] {
            let mut m = Menu::default();
            tap(&mut m, F7);
            let mut sources = PadSources::default();
            sources.hid[0] = Some(5);
            let mut pads = [None; PADS];
            pads[0] = Some(PadState::default());
            pads[1] = Some(PadState { buttons: d, ..Default::default() });
            m.buttons(&pads, &sources);
            consumed(&mut m, true, &[], &[]);
            pads[0].as_mut().unwrap().buttons = d;
            m.buttons(&pads, &sources);
            consumed(&mut m, true, &[], &[]);
            assert_eq!((m.row, m.signs), (1, 2));
            if other_slot {
                pads[0].as_mut().unwrap().buttons = 0;
            } else {
                sources.hid[0] = Some(6);
            }
            m.last_poll = Some(REPEAT_AFTER_US);
            m.buttons(&pads, &sources);
            consumed(&mut m, true, &[], &[]);
            assert_eq!((m.row, m.repeat), (1, None));
            pad_poll(&mut m, 0, 0, sources);
            pad_poll(&mut m, 0, d, sources);
            assert_eq!(m.row, 2);
        }
    }

    #[test]
    fn only_moving_between_rows_repeats_while_held() {
        for by_pad in [false, true] {
            let mut m = Menu::default();
            tap(&mut m, F7);
            pad_poll(&mut m, 0, 0, PadSources::default());
            let hold = |m: &mut Menu, at, vk, button| {
                m.last_poll = Some(at);
                if by_pad {
                    pad_poll(m, 0, button, PadSources::default());
                } else {
                    consumed(m, true, if vk == 0 { &[] } else { std::slice::from_ref(&vk) }, &[]);
                }
                m.row
            };
            for (at, row) in [
                (0, 1), (8_000, 1), (399_999, 1), (400_000, 2), (408_000, 2), (499_999, 2), (500_000, 3),
                // A stall is one step, not all the ones it slept through.
                (3_000_000, 4), (3_099_999, 4), (3_100_000, 5),
            ] {
                assert_eq!(hold(&mut m, at, DOWN, super::super::DOWN), row, "at {at}");
            }
            assert_eq!(hold(&mut m, 3_108_000, 0, 0), 5);
            assert_eq!(hold(&mut m, 9_000_000, 0, 0), 5);
            assert_eq!(hold(&mut m, 9_008_000, UP, super::super::UP), 4);
            assert_eq!(hold(&mut m, 9_408_000, UP, super::super::UP), 3);
            hold(&mut m, 9_416_000, 0, 0);
            m.row = WHEEL;
            for at in 0..500 {
                hold(&mut m, 10_000_000 + at * 8_000, RIGHT, super::super::RIGHT);
            }
            assert_eq!((m.row, m.values[WHEEL]), (WHEEL, 1));
            // Closing in the middle of a run ends it.
            hold(&mut m, 20_000_000, 0, 0);
            hold(&mut m, 20_008_000, DOWN, super::super::DOWN);
            tap(&mut m, ESC);
            tap(&mut m, F7);
            m.last_poll = Some(21_000_000);
            consumed(&mut m, true, &[], &[]);
            assert_eq!((m.row, m.repeat), (WHEEL + 1, None));
        }
    }

    #[test]
    fn the_open_panel_has_the_laps_with_the_display_off() {
        let mut m = Menu { last_poll: Some(90_000_000), ..Default::default() };
        m.timer.split(0);
        m.timer.split(60_000_000);
        assert_eq!(m.race_sample(), None);
        tap(&mut m, F7);
        let [clock, stats, input] = m.race_sample().unwrap();
        assert_eq!((clock & 0xfffff, (clock >> 20) & 0xfffff, clock >> 60), (3000, 6000, 2));
        assert_eq!((stats & 4095, input), (1, 0));
        // Paused: no new words, and so no new panel, while it stays open.
        m.last_poll = Some(91_000_000);
        assert_eq!(m.race_sample(), None);
        tap(&mut m, ESC);
        assert_eq!(m.race_sample(), Some([0; 3]));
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
