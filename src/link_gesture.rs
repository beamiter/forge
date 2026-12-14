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
    let last_press = std::cell::Cell::new(None);
    let generation = Rc::new(std::cell::Cell::new(0u64));
    let hit = Rc::new(hit);
    let activate = Rc::new(activate);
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
        let settings = gtk4::Settings::default();
        let interval = settings
            .as_ref()
            .map_or(250, |s| s.gtk_double_click_time())
            .max(1) as u32;
        let distance = settings
            .as_ref()
            .map_or(5, |s| s.gtk_double_click_distance())
            .max(1) as f64;
        match event.event_type() {
            EventType::ButtonPress if primary() => {
                generation.set(generation.get().wrapping_add(1));
                let current = point().map(|(x, y)| (event.time(), x, y));
                let repeated = current.is_some_and(|current| {
                    click_continues_sequence(last_press.get(), current, interval, distance)
                });
                last_press.set(current);
                pending.replace(
                    (plain && !repeated)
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
                    generation.set(generation.get().wrapping_add(1));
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
                        // Wait out the desktop's double-click interval. A
                        // subsequent press invalidates this single click before
                        // preview activation can take focus from word selection.
                        let token = generation.get();
                        let generation = generation.clone();
                        let root = root.clone();
                        let hit = hit.clone();
                        let activate = activate.clone();
                        gtk4::glib::timeout_add_local_once(
                            std::time::Duration::from_millis(u64::from(interval) + 1),
                            move || {
                                if generation.get() == token
                                    && root.upgrade().is_some_and(|root| root.is_mapped())
                                    && hit(px, py).is_some_and(|current| current == target)
                                {
                                    activate(target);
                                }
                            },
                        );
                    }
                }
            }
            EventType::LeaveNotify | EventType::GrabBroken => {
                pending.take();
                generation.set(generation.get().wrapping_add(1));
            }
            _ => {}
        }
        gtk4::glib::Propagation::Proceed
    });
    widget.add_controller(observer);
}

fn click_continues_sequence(
    previous: Option<(u32, f64, f64)>,
    current: (u32, f64, f64),
    interval: u32,
    distance: f64,
) -> bool {
    previous.is_some_and(|(time, x, y)| {
        current.0.wrapping_sub(time) <= interval
            && (current.1 - x).abs() <= distance
            && (current.2 - y).abs() <= distance
    })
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
mod plain_click_tests {
    use super::click_continues_sequence;
    #[test]
    fn repeated_click_cancels_preview_without_delaying_unrelated_clicks() {
        let start = Some((1000, 20.0, 30.0));
        assert!(click_continues_sequence(
            start,
            (1100, 21.0, 31.0),
            250,
            5.0
        ));
        assert!(!click_continues_sequence(
            start,
            (1300, 21.0, 31.0),
            250,
            5.0
        ));
        assert!(!click_continues_sequence(
            start,
            (1100, 30.0, 30.0),
            250,
            5.0
        ));
        assert!(!click_continues_sequence(
            None,
            (1100, 20.0, 30.0),
            250,
            5.0
        ));
        assert!(click_continues_sequence(
            Some((u32::MAX - 20, 1.0, 1.0)),
            (20, 1.0, 1.0),
            250,
            5.0
        ));
    }
}
