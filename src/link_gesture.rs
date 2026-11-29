use gtk4::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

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
        use gtk4::gdk::ModifierType as M;
        let state = gesture.current_event_state();
        let ctrl = state.contains(M::CONTROL_MASK)
            && !state.intersects(
                M::SHIFT_MASK | M::ALT_MASK | M::SUPER_MASK | M::HYPER_MASK | M::META_MASK,
            );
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

/// Observe a plain click without claiming the event sequence from the text view.
pub(crate) fn observe_plain_click<T: PartialEq + 'static>(
    widget: &impl IsA<gtk4::Widget>,
    hit: impl Fn(f64, f64) -> Option<T> + 'static,
    activate: impl Fn(T) + 'static,
) {
    use gtk4::gdk::{ButtonEvent, EventType, ModifierType as M, BUTTON_PRIMARY};

    let observer = gtk4::EventControllerLegacy::new();
    observer.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let root = widget.as_ref().downgrade();
    let pending = RefCell::new(None);
    observer.connect_event(move |_, event| {
        let plain = !event.modifier_state().intersects(
            M::CONTROL_MASK
                | M::SHIFT_MASK
                | M::ALT_MASK
                | M::SUPER_MASK
                | M::HYPER_MASK
                | M::META_MASK,
        );
        let primary = || {
            event
                .downcast_ref::<ButtonEvent>()
                .is_some_and(|button| button.button() == BUTTON_PRIMARY)
        };
        let point = || event_point(&root.upgrade()?, event);
        let nearby = |x: f64, y: f64, px: f64, py: f64| (x - px).hypot(y - py) <= 4.0;
        match event.event_type() {
            EventType::ButtonPress if primary() => {
                pending.replace(
                    plain
                        .then(point)
                        .flatten()
                        .and_then(|(x, y)| hit(x, y).map(|target| (x, y, target))),
                );
            }
            EventType::MotionNotify => {
                let moved = pending.borrow().as_ref().is_some_and(|(px, py, _)| {
                    point().is_none_or(|(x, y)| !nearby(x, y, *px, *py))
                });
                if moved {
                    pending.take();
                }
            }
            EventType::ButtonRelease if primary() => {
                if let Some((px, py, target)) = pending.take() {
                    if plain
                        && point().is_some_and(|(x, y)| {
                            nearby(x, y, px, py)
                                && hit(x, y).is_some_and(|current| current == target)
                        })
                    {
                        activate(target);
                    }
                }
            }
            EventType::LeaveNotify | EventType::GrabBroken => {
                pending.take();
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
