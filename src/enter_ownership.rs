//! Physical key ownership for Enter confirmations and picker shortcuts.
//!
//! GTK does not label repeated key presses. Hold each confirming key until
//! its real release so repeats cannot reach the next focused widget.
//! Enter also stays protected across window deactivation. A missed release
//! can cost a fresh press, keeping text in the prompt until confirmation.

use gtk::prelude::*;
use gtk4 as gtk;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum KeyId {
    Hardware(u32),
    Main,
    Keypad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnterKind {
    Main,
    Keypad,
}

impl EnterKind {
    fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::Keypad => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Release {
    key: KeyId,
    kind: EnterKind,
    serial: u64,
    focus_epoch: u64,
    time: u32,
}

struct Presses {
    // A closing shortcut can repeat as ordinary text once Alt is lifted.
    // These physical keys never participate in the Enter uncertainty state.
    shortcuts: HashSet<KeyId>,
    pressed: HashSet<KeyId>,
    kinds: HashMap<KeyId, EnterKind>,
    // A press may be an inherited repeat; only release proves this kind is up.
    uncertain: [bool; 2],
    // Armed only by explicit UI actions, never by ordinary focus/typing alone.
    unseen_owned: [bool; 2],
    owned: HashSet<KeyId>,
    pending: HashMap<KeyId, Release>,
    serial: u64,
    focus_epoch: u64,
}

impl Default for Presses {
    fn default() -> Self {
        Self {
            shortcuts: HashSet::new(),
            pressed: HashSet::new(),
            kinds: HashMap::new(),
            owned: HashSet::new(),
            pending: HashMap::new(),
            serial: 0,
            focus_epoch: 0,
            uncertain: [true; 2],
            unseen_owned: [false; 2],
        }
    }
}

impl Presses {
    fn press(&mut self, key: KeyId, kind: EnterKind) -> bool {
        self.pending.remove(&key);
        self.pressed.insert(key);
        let kind = *self.kinds.entry(key).or_insert(kind);
        if self.unseen_owned[kind.index()] {
            self.owned.insert(key);
        }
        self.owned.contains(&key)
    }
    fn claim_pressed(&mut self) {
        self.owned.extend(self.pressed.iter().copied());
    }
    fn claimed_release_pending(&self) -> bool {
        self.pending.keys().any(|key| self.owned.contains(key))
    }
    fn claim(&mut self) {
        self.claim_pressed();
        // GTK may omit keys pressed outside the window when focus returns.
        // Until a real release proves a kind is up, a UI action must also own
        // an unseen held Enter. This is deliberately backend-independent.
        for (owned, uncertain) in self.unseen_owned.iter_mut().zip(self.uncertain) {
            *owned |= uncertain;
        }
    }
    fn release(&mut self, key: KeyId, kind: Option<EnterKind>, time: u32) -> Option<Release> {
        self.shortcuts.remove(&key);
        let kind = self.kinds.get(&key).copied().or(kind)?;
        if !self.pressed.contains(&key)
            && !self.owned.contains(&key)
            && !self.uncertain[kind.index()]
            && !self.unseen_owned[kind.index()]
        {
            return None;
        }
        self.serial = self.serial.wrapping_add(1);
        let release = Release {
            key,
            kind,
            serial: self.serial,
            focus_epoch: self.focus_epoch,
            time,
        };
        self.pending.insert(key, release);
        Some(release)
    }
    fn settle_before_text(&mut self, key: KeyId, time: u32) {
        // A busy main loop can dispatch release, text and a fresh Enter
        // before idle. Only a later, distinct physical key proves separation.
        // GDK milliseconds wrap, and zero means the time is unknown.
        if time == 0 || !matches!(key, KeyId::Hardware(_)) {
            return;
        }
        let earlier: Vec<_> = self
            .pending
            .values()
            .copied()
            .filter(|release| {
                matches!(release.key, KeyId::Hardware(_))
                    && release.key != key
                    && release.time != 0
                    && (time.wrapping_sub(release.time) as i32) > 0
            })
            .collect();
        for release in earlier {
            self.settle_release(release);
        }
    }
    fn settle_release(&mut self, release: Release) {
        if self.focus_epoch == release.focus_epoch
            && self.pending.get(&release.key) == Some(&release)
        {
            self.pending.remove(&release.key);
            self.pressed.remove(&release.key);
            self.owned.remove(&release.key);
            self.kinds.remove(&release.key);
            self.uncertain[release.kind.index()] = false;
            self.unseen_owned[release.kind.index()] = false;
        }
    }
    fn blur(&mut self) {
        // A release outside this application must not eat the next letter.
        self.shortcuts.clear();
        self.focus_epoch = self.focus_epoch.wrapping_add(1);
        self.pending.clear();
        self.uncertain = [true; 2];
    }
}

thread_local! {
    static PRESSES: RefCell<Presses> = RefCell::new(Presses::default());
}

fn enter_kind(key: gtk::gdk::Key) -> Option<EnterKind> {
    match key {
        gtk::gdk::Key::KP_Enter => Some(EnterKind::Keypad),
        gtk::gdk::Key::Return | gtk::gdk::Key::ISO_Enter => Some(EnterKind::Main),
        _ => None,
    }
}

fn is_enter(key: gtk::gdk::Key) -> bool {
    enter_kind(key).is_some()
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    PRESSES.with(|state| {
        let epoch = state.borrow().focus_epoch.wrapping_add(1);
        *state.borrow_mut() = Presses {
            focus_epoch: epoch,
            ..Presses::default()
        };
    });
}

fn key_id(key: gtk::gdk::Key, code: u32) -> Option<KeyId> {
    if code != 0 {
        Some(KeyId::Hardware(code))
    } else if key == gtk::gdk::Key::KP_Enter {
        Some(KeyId::Keypad)
    } else if is_enter(key) {
        Some(KeyId::Main)
    } else {
        None
    }
}

/// Suppress repeats of this exact physical shortcut until its real release.
/// Synthetic activations without a keycode must never reserve a later key.
pub(crate) fn claim_shortcut(code: u32) {
    if code != 0 {
        PRESSES.with(|state| {
            state.borrow_mut().shortcuts.insert(KeyId::Hardware(code));
        });
    }
}

pub(crate) const RELEASE_HINT: &str = "Release Enter, then press it again.";

/// Copying to the clipboard does not edit the prompt. Stop a confirming
/// key's auto-repeat without swallowing a fresh Enter after a mouse click.
pub(crate) fn claim_pressed() {
    PRESSES.with(|state| state.borrow_mut().claim_pressed());
}

/// True only while a real release of an owned Enter awaits idle settlement.
pub(crate) fn claimed_release_pending() -> bool {
    PRESSES.with(|state| state.borrow().claimed_release_pending())
}

pub(crate) fn claim_held() {
    PRESSES.with(|state| state.borrow_mut().claim());
}

/// Install before action handlers on the same capture controller. Multiple
/// scopes observing one physical event are idempotent and share ownership.
pub(crate) fn install_controller(controller: &gtk::EventControllerKey) {
    install_controller_with_hint(controller, || {});
}

pub(crate) fn install_controller_with_hint(
    controller: &gtk::EventControllerKey,
    hint: impl Fn() + 'static,
) {
    controller.connect_key_pressed(move |controller, key, code, modifiers| {
        let Some(id) = key_id(key, code) else {
            return gtk::glib::Propagation::Proceed;
        };
        let (owned, unseen) = PRESSES.with(|state| {
            let mut state = state.borrow_mut();
            if state.shortcuts.contains(&id) {
                return (true, false);
            }
            let kind = state.kinds.get(&id).copied().or_else(|| enter_kind(key));
            if kind.is_none()
                && !state.pending.is_empty()
                && !modifiers.intersects(
                    gtk::accelerator_get_default_mod_mask() - gtk::gdk::ModifierType::SHIFT_MASK,
                )
                && key.to_unicode().is_some_and(|ch| !ch.is_control())
            {
                state.settle_before_text(id, controller.current_event_time());
            }
            let unseen = kind
                .is_some_and(|kind| state.unseen_owned[kind.index()] && !state.owned.contains(&id));
            (kind.is_some_and(|kind| state.press(id, kind)), unseen)
        });
        if unseen {
            hint();
        }
        if owned {
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    controller.connect_key_released(|controller, key, code, _| {
        // Controller reset/focus cleanup may emit key-released without a real
        // key event. Such a release is not evidence that the finger came up.
        if controller
            .current_event()
            .is_none_or(|event| event.event_type() != gtk::gdk::EventType::KeyRelease)
        {
            return;
        }
        let Some(id) = key_id(key, code) else {
            return;
        };
        if let Some(release) = PRESSES.with(|state| {
            state
                .borrow_mut()
                .release(id, enter_kind(key), controller.current_event_time())
        }) {
            // Defer lifting ownership past same-turn focus loss and repeat
            // events. A new press or blur invalidates this release token.
            gtk::glib::idle_add_local_once(move || {
                PRESSES.with(|state| state.borrow_mut().settle_release(release))
            });
        }
    });
}

pub(crate) fn install_widget(widget: &impl IsA<gtk::Widget>) {
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    install_controller(&controller);
    widget.add_controller(controller);
}

pub(crate) fn watch_window(window: &impl IsA<gtk::Window>) {
    window.connect_is_active_notify(|window| {
        if !window.is_active() {
            PRESSES.with(|state| state.borrow_mut().blur());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menu_dismissal_can_wait_for_a_claimed_release_without_releasing_held_keys() {
        let mut state = Presses::default();
        let main = KeyId::Hardware(36);
        let keypad = KeyId::Hardware(104);
        assert!(!state.press(main, EnterKind::Main));
        assert!(!state.press(keypad, EnterKind::Keypad));
        // GtkButton can emit clicked while dispatching KeyRelease.
        let release = state.release(main, Some(EnterKind::Main), 0).unwrap();
        assert!(!state.claimed_release_pending());
        state.claim_pressed();
        assert!(state.claimed_release_pending());
        state.settle_release(release);
        assert!(!state.claimed_release_pending());
        state.blur();
        assert!(!state.press(main, EnterKind::Main));
        assert!(state.press(keypad, EnterKind::Keypad));
    }

    #[test]
    fn clipboard_confirmation_only_owns_observed_keys() {
        let mut state = Presses::default();
        state.claim_pressed();
        assert!(!state.press(KeyId::Main, EnterKind::Main));
        state.claim_pressed();
        assert!(state.press(KeyId::Main, EnterKind::Main));
        assert!(!state.press(KeyId::Keypad, EnterKind::Keypad));
        let release = state
            .release(KeyId::Main, Some(EnterKind::Main), 0)
            .unwrap();
        state.settle_release(release);
        assert!(!state.press(KeyId::Main, EnterKind::Main));
    }

    #[test]
    fn picker_shortcuts_end_on_their_own_release_or_window_blur() {
        reset_for_test();
        claim_shortcut(0);
        claim_shortcut(57);
        claim_shortcut(10);
        PRESSES.with(|state| {
            let mut state = state.borrow_mut();
            assert_eq!(state.shortcuts.len(), 2);
            state.release(KeyId::Hardware(64), None, 0); // Alt released first
            assert!(state.shortcuts.contains(&KeyId::Hardware(57)));
            state.release(KeyId::Hardware(57), None, 0);
            assert!(!state.shortcuts.contains(&KeyId::Hardware(57)));
            assert!(state.shortcuts.contains(&KeyId::Hardware(10)));
            assert!(!state.press(KeyId::Hardware(36), EnterKind::Main));
            state.blur();
            assert!(state.shortcuts.is_empty());
        });
        reset_for_test();
    }

    #[test]
    fn confirming_press_stays_owned_across_repeats_until_release_settles() {
        let mut state = Presses::default();
        let key = KeyId::Hardware(36);
        assert!(!state.press(key, EnterKind::Main));
        state.claim();
        assert!(state.press(key, EnterKind::Main));
        assert!(state.press(key, EnterKind::Main));
        let release = state.release(key, Some(EnterKind::Main), 0).unwrap();
        state.settle_release(release);
        assert!(!state.press(key, EnterKind::Main));
    }
    #[test]
    fn later_text_separates_a_fresh_enter_before_idle_but_not_a_held_key() {
        let mut state = Presses::default();
        let main = KeyId::Hardware(36);
        let keypad = KeyId::Hardware(104);
        let text = KeyId::Hardware(53);
        state.press(main, EnterKind::Main);
        state.press(keypad, EnterKind::Keypad);
        state.claim_pressed();
        let release = state.release(main, Some(EnterKind::Main), 100).unwrap();
        state.settle_before_text(text, 101);
        assert!(!state.press(main, EnterKind::Main));
        assert!(state.press(keypad, EnterKind::Keypad));
        state.claim_pressed();
        state.settle_release(release);
        assert!(state.press(main, EnterKind::Main));
    }

    #[test]
    fn ambiguous_text_or_focus_changes_cannot_end_enter_ownership() {
        let enter = KeyId::Hardware(36);
        let text = KeyId::Hardware(53);
        for (key, released, typed, blur) in [
            (enter, 100, 101, false),
            (KeyId::Main, 100, 101, false),
            (text, 0, 101, false),
            (text, 100, 0, false),
            (text, 100, 100, false),
            (text, 100, 99, false),
            (text, 100, 101, true),
        ] {
            let mut state = Presses::default();
            state.press(enter, EnterKind::Main);
            state.claim_pressed();
            state
                .release(enter, Some(EnterKind::Main), released)
                .unwrap();
            if blur {
                state.blur();
            }
            state.settle_before_text(key, typed);
            assert!(state.press(enter, EnterKind::Main));
        }
    }

    #[test]
    fn blur_or_new_press_invalidates_an_ambiguous_release() {
        let mut state = Presses::default();
        let key = KeyId::Main;
        state.press(key, EnterKind::Main);
        state.claim();
        let release = state.release(key, Some(EnterKind::Main), 0).unwrap();
        state.blur();
        assert!(!state.claimed_release_pending());
        state.settle_release(release);
        assert!(state.press(key, EnterKind::Main));
        let release = state.release(key, Some(EnterKind::Main), 0).unwrap();
        state.press(key, EnterKind::Main);
        assert!(!state.claimed_release_pending());
        state.settle_release(release);
        assert!(state.owned.contains(&key));
        let release = state.release(key, Some(EnterKind::Main), 0).unwrap();
        state.settle_release(release);
        assert!(!state.press(key, EnterKind::Main));
    }
    #[test]
    fn passive_presses_are_claimed_at_dispatch_and_main_keypad_are_independent() {
        let mut state = Presses::default();
        state.press(KeyId::Main, EnterKind::Main);
        state.press(KeyId::Keypad, EnterKind::Keypad);
        state.claim();
        let release = state
            .release(KeyId::Main, Some(EnterKind::Main), 0)
            .unwrap();
        state.settle_release(release);
        assert!(!state.press(KeyId::Main, EnterKind::Main));
        assert!(state.press(KeyId::Keypad, EnterKind::Keypad));
    }

    #[test]
    fn unseen_focus_keys_are_owned_independently_until_real_release() {
        let mut state = Presses::default();
        state.claim();
        assert!(state.press(KeyId::Hardware(36), EnterKind::Main));
        assert!(state.press(KeyId::Hardware(104), EnterKind::Keypad));
        let release = state
            .release(KeyId::Hardware(36), Some(EnterKind::Main), 0)
            .unwrap();
        state.settle_release(release);
        assert!(!state.press(KeyId::Hardware(36), EnterKind::Main));
        assert!(state.press(KeyId::Hardware(104), EnterKind::Keypad));
        let release = state
            .release(KeyId::Hardware(104), Some(EnterKind::Keypad), 0)
            .unwrap();
        state.settle_release(release);
        assert!(!state.press(KeyId::Hardware(104), EnterKind::Keypad));
    }

    #[test]
    fn physical_identity_keeps_its_kind_if_event_labels_change_while_held() {
        let mut state = Presses::default();
        state.claim();
        assert!(state.press(KeyId::Hardware(104), EnterKind::Keypad));
        assert!(state.press(KeyId::Hardware(36), EnterKind::Main));
        assert!(state.press(KeyId::Hardware(104), EnterKind::Main));
        let release = state
            .release(KeyId::Hardware(104), Some(EnterKind::Main), 0)
            .unwrap();
        state.settle_release(release);
        assert!(state.press(KeyId::Hardware(36), EnterKind::Main));
        assert!(!state.press(KeyId::Hardware(104), EnterKind::Keypad));
    }

    #[test]
    fn uncertain_focus_does_not_block_ordinary_enter_or_rearm_known_released_kind() {
        let mut state = Presses::default();
        for _ in 0..3 {
            assert!(!state.press(KeyId::Main, EnterKind::Main));
        }
        let release = state
            .release(KeyId::Main, Some(EnterKind::Main), 0)
            .unwrap();
        state.settle_release(release);
        state.claim();
        assert!(!state.press(KeyId::Main, EnterKind::Main));
        let release = state
            .release(KeyId::Main, Some(EnterKind::Main), 0)
            .unwrap();
        state.blur();
        state.settle_release(release);
        state.claim();
        assert!(state.press(KeyId::Main, EnterKind::Main));
    }
}
