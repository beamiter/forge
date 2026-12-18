use gtk4::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) fn ctrl_only_modifiers(state: gtk4::gdk::ModifierType) -> bool {
    use gtk4::gdk::ModifierType as M;
    state.contains(M::CONTROL_MASK)
        && !state
            .intersects(M::SHIFT_MASK | M::ALT_MASK | M::SUPER_MASK | M::HYPER_MASK | M::META_MASK)
}

fn ctrl_state_after_key(
    state: gtk4::gdk::ModifierType,
    keyval: gtk4::gdk::Key,
    pressed: bool,
) -> gtk4::gdk::ModifierType {
    use gtk4::gdk::{Key, ModifierType as M};
    if matches!(keyval, Key::Control_L | Key::Control_R) {
        if pressed {
            state | M::CONTROL_MASK
        } else {
            state - M::CONTROL_MASK
        }
    } else {
        state
    }
}

/// Keep native drag selection available. Activation requires a release over
/// the same target, on the same widget, without crossing the drag threshold.
pub(crate) fn install<T: PartialEq + 'static>(
    widget: &impl IsA<gtk4::Widget>,
    hit: impl Fn(f64, f64) -> Option<T> + 'static,
    activate: impl Fn(T) + 'static,
) {
    let gesture = gtk4::GestureClick::new();
    gesture.set_button(1);
    gesture.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let pending = Rc::new(RefCell::new(None));
    let hit = Rc::new(hit);
    let press = pending.clone();
    let press_hit = hit.clone();
    gesture.connect_pressed(move |gesture, count, x, y| {
        let ctrl = ctrl_only_modifiers(gesture.current_event_state());
        let target = (count == 1 && ctrl).then(|| press_hit(x, y)).flatten();
        gesture.set_state(if target.is_some() {
            gtk4::EventSequenceState::Claimed
        } else {
            gtk4::EventSequenceState::Denied
        });
        *press.borrow_mut() = target.map(|target| (x, y, target));
    });
    let stopped = pending.clone();
    gesture.connect_stopped(move |_| {
        stopped.borrow_mut().take();
    });
    let cancelled = pending.clone();
    gesture.connect_cancel(move |_, _| {
        cancelled.borrow_mut().take();
    });
    gesture.connect_released(move |gesture, count, x, y| {
        let Some((px, py, target)) = pending.borrow_mut().take() else {
            return;
        };
        if count == 1
            && (x - px).hypot(y - py) <= 4.0
            && hit(x, y).is_some_and(|current| current == target)
        {
            activate(target);
            gesture.set_state(gtk4::EventSequenceState::Claimed);
        }
    });
    widget.add_controller(gesture);
}

/// Show a pointer cursor and preview hint only while Ctrl is held over a
/// previewable file reference. Plain hover never alters the terminal cursor.
pub(crate) fn install_ctrl_hover(
    widget: &impl IsA<gtk4::Widget>,
    hit: impl Fn(f64, f64) -> Option<(gtk4::Widget, String)> + 'static,
) {
    use gtk4::gdk::{EventType, KeyEvent};

    struct HoverState {
        widget: gtk4::glib::WeakRef<gtk4::Widget>,
        previous_tooltip: Option<gtk4::glib::GString>,
        label: String,
    }

    let clear_hover = |active: &RefCell<Option<HoverState>>| {
        if let Some(prev) = active.borrow_mut().take() {
            if let Some(w) = prev.widget.upgrade() {
                w.set_cursor_from_name(None);
                w.set_tooltip_text(prev.previous_tooltip.as_deref());
            }
        }
    };

    let observer = gtk4::EventControllerLegacy::new();
    observer.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let root = widget.as_ref().downgrade();
    let last_point = std::cell::Cell::new(None::<(f64, f64)>);
    let active = RefCell::new(None::<HoverState>);
    let hit = Rc::new(hit);
    observer.connect_event(move |_, event| {
        let update = |ctrl_only: bool, pt: Option<(f64, f64)>| {
            let matched = ctrl_only
                .then_some(pt)
                .flatten()
                .and_then(|(x, y)| hit(x, y));
            match matched {
                Some((target, label)) => {
                    let same = active.borrow().as_ref().is_some_and(|state| {
                        state.widget.upgrade().as_ref() == Some(&target) && state.label == label
                    });
                    if !same {
                        clear_hover(&active);
                        let previous_tooltip = target.tooltip_text();
                        target.set_cursor_from_name(Some("pointer"));
                        target.set_tooltip_text(Some(&format!("Ctrl+Click to preview {label}")));
                        *active.borrow_mut() = Some(HoverState {
                            widget: target.downgrade(),
                            previous_tooltip,
                            label,
                        });
                    }
                }
                None => clear_hover(&active),
            }
        };
        match event.event_type() {
            EventType::MotionNotify => {
                let pt = root.upgrade().and_then(|root| event_point(&root, event));
                last_point.set(pt);
                update(ctrl_only_modifiers(event.modifier_state()), pt);
            }
            EventType::KeyPress | EventType::KeyRelease => {
                if let Some(key) = event.downcast_ref::<KeyEvent>() {
                    let pressed = event.event_type() == EventType::KeyPress;
                    let next_state =
                        ctrl_state_after_key(event.modifier_state(), key.keyval(), pressed);
                    update(ctrl_only_modifiers(next_state), last_point.get());
                }
            }
            EventType::LeaveNotify | EventType::GrabBroken | EventType::FocusChange => {
                last_point.set(None);
                clear_hover(&active);
            }
            _ => {}
        }
        gtk4::glib::Propagation::Proceed
    });
    widget.add_controller(observer);
}

pub(crate) fn event_point(widget: &gtk4::Widget, event: &gtk4::gdk::Event) -> Option<(f64, f64)> {
    let (x, y) = event.position()?;
    let native = widget.native()?;
    if event.surface() != native.surface() {
        return None;
    }
    let (dx, dy) = native.surface_transform();
    native
        .dynamic_cast::<gtk4::Widget>()
        .ok()?
        .compute_point(
            widget,
            &gtk4::graphene::Point::new((x - dx) as f32, (y - dy) as f32),
        )
        .map(|point| (f64::from(point.x()), f64::from(point.y())))
}

#[cfg(test)]
mod ctrl_hover_tests {
    use super::{ctrl_only_modifiers, ctrl_state_after_key};
    use gtk4::gdk::{Key, ModifierType as M};

    #[test]
    fn preview_requires_ctrl_only_modifiers() {
        assert!(!ctrl_only_modifiers(M::empty()));
        assert!(ctrl_only_modifiers(M::CONTROL_MASK));
        assert!(!ctrl_only_modifiers(M::CONTROL_MASK | M::SHIFT_MASK));
        assert!(!ctrl_only_modifiers(M::CONTROL_MASK | M::ALT_MASK));
        assert!(!ctrl_only_modifiers(M::SHIFT_MASK));
    }

    #[test]
    fn ctrl_key_transitions_toggle_hover_modifier_state() {
        let held = ctrl_state_after_key(M::empty(), Key::Control_L, true);
        assert!(ctrl_only_modifiers(held));
        let released = ctrl_state_after_key(held, Key::Control_L, false);
        assert!(!ctrl_only_modifiers(released));
        let other = ctrl_state_after_key(M::empty(), Key::a, true);
        assert!(!ctrl_only_modifiers(other));
    }
}
