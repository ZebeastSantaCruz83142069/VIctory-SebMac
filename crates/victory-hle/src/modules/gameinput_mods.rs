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

// Rows 0..=5 are display options. Each value occupies one nibble in the
// bridge word. The final row is an action and never occupies a nibble.
const LENGTHS: [u8; 13] = [9, 6, 5, 4, 4, 3, 5, 2, 2, 2, 4, 4, 2];
const RESET: usize = LENGTHS.len();
const ROWS: usize = RESET + 1;
const CAMERA: usize = 6;
const INVERT: usize = 7;
const SPRINT: usize = 8;
const JUMP: usize = 9;
const STEER: usize = 10;
const THROTTLE: usize = 11;
const SWAP: usize = 12;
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
    values: [u8; RESET],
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

    fn word(&self) -> u64 {
        if self.away {
            return 0;
        }
        let mut word = (self.row as u64) << 56;
        if self.open {
            word |= OPEN;
        }
        for (i, &value) in self.values.iter().enumerate() {
            word |= u64::from(value) << (4 * i);
        }
        word
    }

    fn step(&mut self, down: Keys) {
        let pressed = |vk| down.has(vk) && !self.previous.has(vk);
        if pressed(F7) || (down.command_shift() && pressed(b'M')) {
            self.open = !self.open;
        } else if self.open {
            if pressed(ESC) {
                self.open = false;
            } else if pressed(b'R') || (self.row == RESET && pressed(ENTER)) {
                self.values.fill(0);
            } else if pressed(UP) {
                self.row = (self.row + ROWS - 1) % ROWS;
            } else if pressed(DOWN) {
                self.row = (self.row + 1) % ROWS;
            } else if self.row != RESET {
                let n = LENGTHS[self.row];
                let value = &mut self.values[self.row];
                if pressed(LEFT) {
                    *value = (*value + n - 1) % n;
                } else if pressed(RIGHT) || pressed(ENTER) {
                    *value = (*value + 1) % n;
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
        panel_ready: bool,
        keys: &mut Vec<KeyState>,
        scripted: &mut Vec<KeyState>,
    ) -> Option<u64> {
        let old = self.word();
        let was_open = self.open;
        let raw = Keys::sample(keys, scripted);
        self.returning = foreground && self.away;
        let focus_change = !foreground || self.returning;
        let down = if foreground {
            raw.without_held(&mut self.held)
        } else {
            if was_open {
                for vk in [F7, ESC, ENTER, LEFT, UP, RIGHT, DOWN, b'R'] {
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
        let reset_controls = !panel_ready && self.values[CAMERA..].iter().any(|&v| v != 0);
        if !panel_ready {
            self.open = false;
            self.row = 0;
            self.values.fill(0);
        } else if focus_change {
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
            let keep = |k: &KeyState| {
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
        assert_eq!(menu.word(), 0x8000_0000_0000_0001);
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
        assert_eq!(consumed(&mut menu, true, &[ENTER], &[ENTER]), Some(OPEN | 1));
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
        m.values[0] = 1;
        let mut keys = sample(&[b'W']);
        assert_eq!(m.keys(true, false, &mut keys, &mut vec![]), Some(0));
        assert!(!m.capturing());
        assert_eq!(keys.len(), 1);
    }

    #[test]
    fn all_rows_wrap_pack_and_reset_without_reserved_bits() {
        let mut menu = Menu::default();
        tap(&mut menu, F7);
        let mut values = 0_u64;
        for (row, count) in [9_u64, 6, 5, 4, 4, 3, 5, 2, 2, 2, 4, 4, 2]
            .into_iter()
            .enumerate()
        {
            let header = (1_u64 << 63) | ((row as u64) << 56);
            assert_eq!(menu.word(), header | values);
            tap(&mut menu, LEFT);
            let last = (count - 1) << (4 * row);
            assert_eq!(menu.word(), header | values | last);
            tap(&mut menu, ENTER);
            assert_eq!(menu.word(), header | values);
            for v in 1..count {
                tap(&mut menu, RIGHT);
                assert_eq!(menu.word(), header | values | (v << (4 * row)));
            }
            values |= last;
            tap(&mut menu, DOWN);
        }
        assert_eq!(menu.word(), 0x8d00_0000_0000_0000 | values);
        tap(&mut menu, RIGHT);
        tap(&mut menu, LEFT);
        assert_eq!(menu.word(), 0x8d00_0000_0000_0000 | values);
        tap(&mut menu, DOWN);
        assert_eq!(menu.word(), OPEN | values);
        tap(&mut menu, UP);
        tap(&mut menu, ENTER);
        assert_eq!(menu.word(), 0x8d00_0000_0000_0000);
        tap(&mut menu, UP);
        tap(&mut menu, ENTER);
        tap(&mut menu, UP);
        tap(&mut menu, RIGHT);
        tap(&mut menu, ESC);
        assert_eq!(menu.word(), (11_u64 << 56) | (1 << 48) | (1 << 44));
        tap(&mut menu, F7);
        tap(&mut menu, b'R');
        assert_eq!(menu.word(), OPEN | (11_u64 << 56));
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
            Some(OPEN | 1)
        );
        assert_eq!(consumed(&mut menu, true, &[], &[RIGHT]), None);
        let held = [ESC, ENTER, RIGHT, b'R', b'V', b'W'];
        assert_eq!(consumed(&mut menu, true, &held, &held), Some(1));
        assert_eq!(consumed(&mut menu, true, &held[1..], &held[1..]), None);
        let mut keys = sample(&[b'W', b'D']);
        assert_eq!(menu.keys(true, true, &mut keys, &mut Vec::new()), None);
        assert_eq!(keys, sample(&[b'D']));
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        tap(&mut menu, F7);
        tap(&mut menu, F7);
        assert_eq!(menu.word(), 1);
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
        assert_eq!(consumed(&mut menu, true, &held, &[F7]), Some(1));
        assert_eq!(consumed(&mut menu, true, &held, &[F7]), None);
        assert!(!menu.capturing() && !menu.open);
        assert_eq!(consumed(&mut menu, true, &[], &[]), None);
        tap(&mut menu, F7);
        assert_eq!(menu.word(), OPEN | 1);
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
        menu.values = LENGTHS.map(|n| n - 1);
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
}
