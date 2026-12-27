//! Frame-clock motion for the retained Block/Chat transcript canvas.
use gtk::glib;
use gtk::prelude::*;
use gtk::ScrolledWindow;
use gtk4 as gtk;
use jterm_core::transcript_canvas::CanvasMotion;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SCROLL_EPSILON_PX: f64 = 0.5;
const BOTTOM_STABLE_FRAMES: u8 = 4;
/// Wheel distance is independent of window height. Surface deltas are already
/// logical pixels and must never be converted into page-sized wheel notches.
const WHEEL_DISTANCE_PX: f64 = 54.0;
const COAST_FRICTION: f64 = 8.0;

fn scroll_value_changed(current: f64, target: f64) -> bool {
    (current - target).abs() > SCROLL_EPSILON_PX
}

/// Animation settling tolerates half a pixel; reader input must not. Reusing
/// that tolerance here lets a small precision gesture be reclaimed by output,
/// or lets an active wheel animation overwrite a fractional scrollbar move.
fn reader_position_changed(current: f64, target: f64) -> bool {
    (current - target).abs() > 1.0e-7
}

fn bottom_value(adjustment: &gtk::Adjustment) -> f64 {
    (adjustment.upper() - adjustment.page_size()).max(adjustment.lower())
}

pub(crate) fn user_scroll_intent(value: f64, bottom: f64) -> bool {
    reader_position_changed(value, bottom)
}

pub(crate) fn next_scroll_lock(prev: bool, holder_visible: bool, value: f64, bottom: f64) -> bool {
    !holder_visible || (prev && reader_position_changed(value, bottom))
}

fn next_stable_frame_count(last_target: Option<f64>, target: f64, current: u8) -> u8 {
    match last_target {
        Some(last) if !scroll_value_changed(last, target) => current.saturating_add(1),
        _ => 0,
    }
}

fn request_bottom_pin(user_scrolled: bool, active: &Cell<bool>, generation: &Cell<u64>) -> bool {
    if user_scrolled {
        return false;
    }
    generation.set(generation.get().wrapping_add(1));
    !active.replace(true)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CanvasDrive {
    #[default]
    Idle,
    Follow,
    Wheel,
    Coast,
}

#[derive(Clone)]
struct ReaderAnchor {
    lookup: Rc<dyn Fn() -> Option<gtk::Widget>>,
    viewport_y: f64,
}

#[derive(Clone)]
enum ReaderSnapshot {
    Reading(ReaderAnchor),
    Follow,
}

/// Last geometry observed by the live-output path only. Other causes of
/// scrolling (new cards, tab activation, wheel and drag) retain their own
/// scheduling, even if they happen to have the same size.
#[cfg(any(test, forge_shared_terminal))]
#[derive(Clone, Copy, PartialEq)]
pub(super) struct OutputExtent {
    state: super::BlockState,
    live_height: i32,
    viewport: (i32, i32),
    upper: f64,
    page: f64,
}

#[cfg(any(test, forge_shared_terminal))]
impl OutputExtent {
    fn needs_pin(last: &Cell<Option<Self>>, next: Option<Self>, at_bottom: bool) -> bool {
        let previous = last.replace(next);
        !at_bottom || next.is_none() || previous != next
    }
}

/// One controller belongs to one pane's persistent scroller. PTY output only
/// retargets this controller; it never writes an abrupt adjustment value.
/// Native pointer/scrollbar moves interrupt it, precision input is direct, and
/// frame time (rather than a 16 ms timer) drives wheel/follow presentation.
#[derive(Clone)]
pub(crate) struct ScrollDebouncer {
    pub(crate) user_scrolled_up: Rc<Cell<bool>>,
    pub(crate) programmatic_scroll: Rc<Cell<bool>>,
    bottom_pin_active: Rc<Cell<bool>>,
    bottom_pin_generation: Rc<Cell<u64>>,
    motion: Rc<RefCell<CanvasMotion>>,
    drive: Rc<Cell<CanvasDrive>>,
    tick: Rc<RefCell<Option<gtk::TickCallbackId>>>,
    coast_velocity: Rc<Cell<f64>>,
    precision_forwarded: Rc<Cell<bool>>,
    immediate_follow: Rc<Cell<bool>>,
    reader_anchor: Rc<RefCell<Option<ReaderSnapshot>>>,
    reader_restoring: Rc<Cell<bool>>,
    reader_generation: Rc<Cell<u64>>,
    reader_tick: Rc<RefCell<Option<gtk::TickCallbackId>>>,
}

impl ScrollDebouncer {
    pub(crate) fn reference_state(&self) -> serde_json::Value {
        let motion = self.motion.borrow();
        serde_json::json!({"reading":self.user_scrolled_up.get(),"programmatic":self.programmatic_scroll.get(),
            "drive":format!("{:?}",self.drive.get()),"position":motion.position(),"target":motion.target(),
            "animating":motion.is_animating(),"pin_active":self.bottom_pin_active.get(),"immediate_follow":self.immediate_follow.get()})
    }

    pub(crate) fn with_scroll_lock(
        user_scrolled_up: Rc<Cell<bool>>,
        programmatic_scroll: Rc<Cell<bool>>,
    ) -> Self {
        Self {
            user_scrolled_up,
            programmatic_scroll,
            bottom_pin_active: Rc::new(Cell::new(false)),
            bottom_pin_generation: Rc::new(Cell::new(0)),
            motion: Rc::new(RefCell::new(CanvasMotion::default())),
            drive: Rc::new(Cell::new(CanvasDrive::Idle)),
            tick: Rc::new(RefCell::new(None)),
            coast_velocity: Rc::new(Cell::new(0.0)),
            precision_forwarded: Rc::new(Cell::new(false)),
            immediate_follow: Rc::new(Cell::new(false)),
            reader_anchor: Rc::default(),
            reader_restoring: Rc::new(Cell::new(false)),
            reader_generation: Rc::new(Cell::new(0)),
            reader_tick: Rc::default(),
        }
    }

    /// A growing history can shrink again as GTK allocates its cards.
    /// The synchronous bottom clamp belongs to an active follow animation.
    /// A subsequent prefix eviction can move the value before the idle probe,
    /// making that probe mistake the clamp for someone reading old output.
    pub(super) fn following_bottom_clamp(&self, value: f64, bottom: f64) -> bool {
        self.drive.get() == CanvasDrive::Follow
            && !self.user_scrolled_up.get()
            && !user_scroll_intent(value, bottom)
    }

    /// Layout clamps while retained cards are hidden are not user navigation.
    pub(crate) fn preserving_reader(&self) -> bool {
        self.reader_anchor.borrow().is_some()
    }

    pub(crate) fn suspend_reader(
        &self,
        scroll: &ScrolledWindow,
        lookup: Rc<dyn Fn() -> Option<gtk::Widget>>,
    ) {
        self.stop_motion();
        self.reader_restoring.set(false);
        self.stop_reader_tick();
        if self.preserving_reader() {
            return;
        }
        if !self.user_scrolled_up.get() {
            self.reader_anchor.replace(Some(ReaderSnapshot::Follow));
            return;
        }
        if let Some(widget) = lookup() {
            if let Some(bounds) = widget.compute_bounds(scroll) {
                self.reader_anchor
                    .replace(Some(ReaderSnapshot::Reading(ReaderAnchor {
                        lookup,
                        viewport_y: f64::from(bounds.y()),
                    })));
            }
        }
    }

    pub(crate) fn restore_reader(&self, scroll: &ScrolledWindow) {
        if !self.preserving_reader() {
            return;
        }
        self.user_scrolled_up.set(matches!(
            *self.reader_anchor.borrow(),
            Some(ReaderSnapshot::Reading(_))
        ));
        self.reader_restoring.set(true);
        self.start_reader_tick(scroll);
    }

    fn stop_reader_tick(&self) {
        self.reader_generation
            .set(self.reader_generation.get().wrapping_add(1));
        let tick = self.reader_tick.borrow_mut().take();
        if let Some(tick) = tick {
            tick.remove();
        }
    }

    fn cancel_reader(&self) {
        self.reader_anchor.borrow_mut().take();
        self.reader_restoring.set(false);
        self.stop_reader_tick();
    }

    fn cancel_active_reader_restore(&self) {
        if self.reader_restoring.get() {
            self.cancel_reader();
        }
    }

    fn start_reader_tick(&self, scroll: &ScrolledWindow) {
        if !scroll.is_mapped() || self.reader_tick.borrow().is_some() {
            return;
        }
        let this = self.clone();
        let generation = self.reader_generation.get();
        let started = std::time::Instant::now();
        let previous = Cell::new(None::<(f64, f64, f64)>);
        let stable = Cell::new(0u8);
        let id = scroll.add_tick_callback(move |scroll, _| {
            let finish = || {
                this.reader_tick.borrow_mut().take();
                this.reader_anchor.borrow_mut().take();
                this.reader_restoring.set(false);
                glib::ControlFlow::Break
            };
            if this.reader_generation.get() != generation || !this.reader_restoring.get() {
                return glib::ControlFlow::Break;
            }
            let saved = this.reader_anchor.borrow().clone();
            let Some(snapshot) = saved else {
                return finish();
            };
            let adjustment = scroll.vadjustment();
            let desired = match snapshot {
                ReaderSnapshot::Follow => Some(bottom_value(&adjustment)),
                ReaderSnapshot::Reading(anchor) => {
                    // A recycled widget or evicted id cannot inherit a restore.
                    let Some(widget) = (anchor.lookup)()
                        .filter(|widget| widget.is_visible() && widget.is_ancestor(scroll))
                    else {
                        return finish();
                    };
                    widget
                        .compute_bounds(scroll)
                        .filter(|_| widget.height() > 1)
                        .map(|bounds| {
                            adjustment.value() + f64::from(bounds.y()) - anchor.viewport_y
                        })
                }
            };
            if let Some(desired) = desired {
                let adj = adjustment;
                let target = desired.clamp(adj.lower(), bottom_value(&adj));
                let geometry = (adj.upper(), adj.page_size(), target);
                let same = previous.get().is_some_and(|old| {
                    (old.0 - geometry.0).abs() < 0.5
                        && (old.1 - geometry.1).abs() < 0.5
                        && (old.2 - geometry.2).abs() < 0.5
                });
                stable.set(if same {
                    stable.get().saturating_add(1)
                } else {
                    0
                });
                previous.set(Some(geometry));
                let was = this.programmatic_scroll.replace(true);
                adj.set_value(target);
                this.programmatic_scroll.set(was);
                let mut motion = this.motion.borrow_mut();
                motion.set_bounds(adj.lower(), bottom_value(&adj));
                motion.jump_to(adj.value());
                if stable.get() >= BOTTOM_STABLE_FRAMES && started.elapsed().as_millis() >= 150 {
                    return finish();
                }
            }
            if started.elapsed().as_secs_f64() > 1.5 {
                finish()
            } else {
                glib::ControlFlow::Continue
            }
        });
        self.reader_tick.replace(Some(id));
    }

    pub(crate) fn install(&self, scroll: &ScrolledWindow, content: &gtk::Box) {
        scroll.set_kinetic_scrolling(true);
        scroll.set_overlay_scrolling(true);
        // A hidden tab must not retain a clock callback, a strong widget, or a
        // fling that resumes unexpectedly when the tab becomes visible again.
        let this = self.clone();
        scroll.connect_unmap(move |_| {
            this.stop_motion();
            this.stop_reader_tick();
        });
        let this = self.clone();
        scroll.connect_map(move |scroll| {
            if this.reader_restoring.get() {
                this.start_reader_tick(scroll);
            }
            if !this.user_scrolled_up.get() {
                // A tab returning after background output starts at its current
                // live edge; do not animate through unseen restored history.
                this.immediate_follow.set(true);
                this.pin_to_bottom_deferred(scroll);
            }
        });
        let drag = gtk::GestureClick::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let this = self.clone();
        drag.connect_pressed(move |_, _, _, _| this.cancel_active_reader_restore());
        scroll.vscrollbar().add_controller(drag);
        // Descendant VTE controllers claim their own scrollback first. At the
        // content's bubble phase the remaining header/gap events share the same
        // outer canvas as events forwarded at a terminal's boundary.
        let controller = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        self.watch_gesture(&controller, scroll);
        let outer = scroll.downgrade();
        let this = self.clone();
        controller.connect_scroll(move |controller, _, dy| {
            let Some(outer) = outer.upgrade() else {
                return glib::Propagation::Proceed;
            };
            this.scroll_wheel(
                &outer,
                dy,
                controller.unit() == gtk::gdk::ScrollUnit::Surface,
            );
            glib::Propagation::Stop
        });
        content.add_controller(controller);
    }

    /// Register before the consumer's scroll callback. Only the last event
    /// actually handed to the outer canvas may coast; an inner VTE consuming
    /// the final event clears that ownership, avoiding a second scroll surface.
    pub(crate) fn watch_gesture(
        &self,
        controller: &gtk::EventControllerScroll,
        scroll: &ScrolledWindow,
    ) {
        controller.set_flags(controller.flags() | gtk::EventControllerScrollFlags::KINETIC);
        let this = self.clone();
        controller.connect_scroll_begin(move |_| {
            this.cancel_active_reader_restore();
            this.stop_motion();
        });
        let forwarded = self.precision_forwarded.clone();
        controller.connect_scroll(move |_, _, _| {
            forwarded.set(false);
            glib::Propagation::Proceed
        });
        let this = self.clone();
        let outer = scroll.downgrade();
        controller.connect_decelerate(move |_, _, velocity| {
            if !this.precision_forwarded.replace(false)
                || !velocity.is_finite()
                || velocity.abs() < 0.02
            {
                return;
            }
            let Some(outer) = outer.upgrade().filter(|outer| outer.is_mapped()) else {
                return;
            };
            if !animations_enabled(&outer) {
                return;
            }
            this.drive.set(CanvasDrive::Coast);
            // GTK's decelerate velocity is in pixels/ms. Integrate its bounded
            // exponential tail on the display clock; never add another spring
            // to precision deltas while the user's fingers are moving.
            this.coast_velocity
                .set((velocity * 1000.0).clamp(-12_000.0, 12_000.0));
            this.start_clock(&outer);
        });
    }

    pub(crate) fn mark_dirty(&self, scroll: &ScrolledWindow) {
        self.pin_to_bottom_deferred(scroll);
    }

    #[cfg(any(test, forge_shared_terminal))]
    pub(super) fn follow_output(
        &self,
        scroll: &ScrolledWindow,
        last: &Cell<Option<OutputExtent>>,
        live: Option<(super::BlockState, i32)>,
    ) {
        let adjustment = scroll.vadjustment();
        let extent =
            live.filter(|(_, h)| *h > 0 && scroll.is_mapped())
                .map(|(state, live_height)| OutputExtent {
                    state,
                    live_height,
                    viewport: (scroll.width(), scroll.height()),
                    upper: adjustment.upper(),
                    page: adjustment.page_size(),
                });
        let at_bottom = !reader_position_changed(adjustment.value(), bottom_value(&adjustment));
        // A new GTK height request precedes the updated adjustment, so an
        // unchanged value alone is not sufficient. Never interrupt an
        // already running tick: it can still discover a deferred allocation.
        if OutputExtent::needs_pin(last, extent, at_bottom) {
            self.pin_to_bottom_deferred(scroll);
        }
    }

    pub(crate) fn pin_to_bottom_deferred(&self, scroll: &ScrolledWindow) {
        if self.preserving_reader() || self.user_scrolled_up.get() || !scroll.is_mapped() {
            return;
        }
        let starting =
            request_bottom_pin(false, &self.bottom_pin_active, &self.bottom_pin_generation);
        let adjustment = scroll.vadjustment();
        {
            let mut motion = self.motion.borrow_mut();
            motion.set_bounds(adjustment.lower(), bottom_value(&adjustment));
            if starting || self.drive.get() != CanvasDrive::Follow {
                motion.jump_to(adjustment.value());
            }
            motion.set_reduced_motion(!animations_enabled(scroll));
            motion.set_target(bottom_value(&adjustment));
        }
        self.drive.set(CanvasDrive::Follow);
        if !animations_enabled(scroll) {
            let position = self.motion.borrow().position();
            self.programmatic_scroll.set(true);
            adjustment.set_value(position);
            self.programmatic_scroll.set(false);
        }
        self.start_clock(scroll);
    }

    pub(crate) fn scroll_pixels(&self, scroll: &ScrolledWindow, delta: f64) {
        self.scroll_wheel(scroll, delta / WHEEL_DISTANCE_PX, false);
    }

    pub(crate) fn scroll_wheel(&self, scroll: &ScrolledWindow, delta: f64, surface: bool) {
        if !delta.is_finite() || delta == 0.0 {
            return;
        }
        self.cancel_active_reader_restore();
        let adjustment = scroll.vadjustment();
        let (position, target) = {
            let mut motion = self.motion.borrow_mut();
            motion.set_bounds(adjustment.lower(), bottom_value(&adjustment));
            motion.set_reduced_motion(!animations_enabled(scroll));
            if self.drive.get() != CanvasDrive::Wheel
                || reader_position_changed(motion.position(), adjustment.value())
            {
                motion.jump_to(adjustment.value());
            }
            if surface {
                motion.jump_to(adjustment.value() + delta);
            } else {
                motion.scroll_by(delta * WHEEL_DISTANCE_PX);
            }
            (motion.position(), motion.target())
        };
        self.drive.set(CanvasDrive::Wheel);
        self.coast_velocity.set(0.0);
        self.precision_forwarded.set(surface);
        // Keep ownership until the presented position reaches the live edge,
        // not merely until a wheel destination points there. Otherwise an
        // output batch can replace an in-flight wheel target with a newer edge.
        let bottom = bottom_value(&adjustment);
        self.user_scrolled_up.set(
            reader_position_changed(position, bottom) || reader_position_changed(target, bottom),
        );
        if surface || !animations_enabled(scroll) {
            adjustment.set_value(position);
            self.record_wheel_intent(scroll);
        } else {
            self.start_clock(scroll);
        }
    }

    fn start_clock(&self, scroll: &ScrolledWindow) {
        if self.tick.borrow().is_some() || !scroll.is_mapped() {
            return;
        }
        self.bottom_pin_active.set(true);
        let this = self.clone();
        let last_time = Cell::new(None::<i64>);
        let last_target = Cell::new(None::<f64>);
        let stable_frames = Cell::new(0u8);
        let observed_generation = Cell::new(this.bottom_pin_generation.get());
        let settling_elapsed = Cell::new(0.0f64);
        let id = scroll.add_tick_callback(move |scroll, clock| {
            let finish = || {
                this.tick.borrow_mut().take();
                this.bottom_pin_active.set(false);
                this.drive.set(CanvasDrive::Idle);
                this.immediate_follow.set(false);
                this.motion.borrow_mut().cancel();
                glib::ControlFlow::Break
            };
            let drive = this.drive.get();
            if !scroll.is_mapped()
                || drive == CanvasDrive::Idle
                || (drive == CanvasDrive::Follow && this.user_scrolled_up.get())
            {
                return finish();
            }
            let adjustment = scroll.vadjustment();
            let now = clock.frame_time();
            let dt = last_time
                .replace(Some(now))
                .map(|last| ((now - last) as f64 / 1_000_000.0).clamp(0.0, 0.05))
                .unwrap_or(0.0);
            if observed_generation.replace(this.bottom_pin_generation.get())
                != this.bottom_pin_generation.get()
            {
                settling_elapsed.set(0.0);
                stable_frames.set(0);
            }
            settling_elapsed.set(settling_elapsed.get() + dt);
            let (position, animating, target) = {
                let mut motion = this.motion.borrow_mut();
                motion.set_bounds(adjustment.lower(), bottom_value(&adjustment));
                // Scrollbar drag, keyboard navigation, selection autoscroll and
                // native searches own their actual adjustment immediately.
                if reader_position_changed(motion.position(), adjustment.value()) {
                    drop(motion);
                    return finish();
                }
                motion.set_reduced_motion(!animations_enabled(scroll));
                if drive == CanvasDrive::Follow {
                    motion.set_target(bottom_value(&adjustment));
                    if adjustment.page_size() > 0.0 && this.immediate_follow.replace(false) {
                        motion.jump_to(bottom_value(&adjustment));
                    }
                }
                let position = if drive == CanvasDrive::Coast {
                    let velocity = this.coast_velocity.get();
                    let decay = (-COAST_FRICTION * dt).exp();
                    this.coast_velocity.set(velocity * decay);
                    let distance = velocity * (1.0 - decay) / COAST_FRICTION;
                    let old = motion.position();
                    motion.jump_to(old + distance);
                    motion.position()
                } else {
                    motion.advance(dt)
                };
                (position, motion.is_animating(), motion.target())
            };
            this.programmatic_scroll.set(drive == CanvasDrive::Follow);
            adjustment.set_value(position);
            this.programmatic_scroll.set(false);
            let stable = next_stable_frame_count(last_target.get(), target, stable_frames.get());
            last_target.set(Some(target));
            stable_frames.set(stable);
            let done = match drive {
                CanvasDrive::Follow => {
                    (!animating && stable >= BOTTOM_STABLE_FRAMES) || settling_elapsed.get() > 1.5
                }
                CanvasDrive::Coast => {
                    this.coast_velocity.get().abs() < 8.0
                        || (position <= adjustment.lower() && this.coast_velocity.get() < 0.0)
                        || (position >= bottom_value(&adjustment)
                            && this.coast_velocity.get() > 0.0)
                        || !animations_enabled(scroll)
                }
                CanvasDrive::Wheel => !animating,
                CanvasDrive::Idle => true,
            };
            if done {
                finish()
            } else {
                glib::ControlFlow::Continue
            }
        });
        *self.tick.borrow_mut() = Some(id);
    }

    fn stop_motion(&self) {
        // Take outside the RefCell borrow: removing a GTK callback can release
        // closures synchronously, including another clone of this controller.
        let tick = self.tick.borrow_mut().take();
        if let Some(tick) = tick {
            tick.remove();
        }
        self.bottom_pin_active.set(false);
        self.drive.set(CanvasDrive::Idle);
        self.immediate_follow.set(false);
        self.coast_velocity.set(0.0);
        self.precision_forwarded.set(false);
        self.motion.borrow_mut().cancel();
    }

    pub(crate) fn record_wheel_intent(&self, scroll: &ScrolledWindow) {
        let adjustment = scroll.vadjustment();
        self.user_scrolled_up.set(reader_position_changed(
            adjustment.value(),
            bottom_value(&adjustment),
        ));
    }

    pub(crate) fn reset_scroll_lock(&self) {
        self.cancel_reader();
        self.user_scrolled_up.set(false);
    }
}

/// Preserve the document coordinate of surviving content when bounded history
/// retires an old prefix. Measure actual GTK origins before detaching anything;
/// widget estimates may differ after wrapping, font changes or virtualization.
pub(crate) struct PrefixRebase {
    adjustment: gtk::Adjustment,
    removed_height: f64,
    motion: CanvasMotion,
    previous_programmatic: bool,
    controller: ScrollDebouncer,
}

impl PrefixRebase {
    pub(crate) fn capture(
        first: &gtk::Widget,
        last: &gtk::Widget,
        controller: &ScrollDebouncer,
    ) -> Option<Self> {
        let scroll = first
            .ancestor(ScrolledWindow::static_type())?
            .downcast::<ScrolledWindow>()
            .ok()?;
        if !scroll.is_mapped() {
            return None;
        }
        let mut next = last.next_sibling();
        while next.as_ref().is_some_and(|widget| !widget.is_visible()) {
            next = next?.next_sibling();
        }
        let after = next?;
        let removed_height =
            f64::from(after.compute_bounds(&scroll)?.y() - first.compute_bounds(&scroll)?.y());
        if !removed_height.is_finite() || removed_height <= 0.0 {
            return None;
        }
        // Capture before GTK can clamp the adjustment while the prefix is
        // detached. Rebasing an already-clamped coordinate subtracts the
        // removed height twice near the old live edge.
        let adjustment = scroll.vadjustment();
        let mut motion = controller.motion.borrow().clone();
        motion.set_bounds(adjustment.lower(), bottom_value(&adjustment));
        if reader_position_changed(motion.position(), adjustment.value()) {
            motion.jump_to(adjustment.value());
        }
        Some(Self {
            adjustment,
            removed_height,
            motion,
            // Layout-triggered adjustment clamps are not reader input. Keep
            // their synchronous/idle observers inside the same transaction.
            previous_programmatic: controller.programmatic_scroll.replace(true),
            controller: controller.clone(),
        })
    }

    pub(crate) fn apply(mut self) {
        self.motion.rebase(
            self.adjustment.lower(),
            bottom_value(&self.adjustment),
            -self.removed_height,
        );
        let position = self.motion.position();
        *self.controller.motion.borrow_mut() = self.motion.clone();
        self.adjustment.set_value(position);
    }
}

impl Drop for PrefixRebase {
    fn drop(&mut self) {
        self.controller
            .programmatic_scroll
            .set(self.previous_programmatic);
    }
}

fn animations_enabled(scroll: &ScrolledWindow) -> bool {
    scroll.settings().is_gtk_enable_animations()
}

#[cfg(test)]
mod canvas_native_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn spin_for(milliseconds: u64) {
        let deadline = Instant::now() + Duration::from_millis(milliseconds);
        let context = glib::MainContext::default();
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "requires a GTK display and frame clock; run with test-gtk-display.sh"]
    fn fullscreen_reader_restores_retained_anchor_and_yields_to_new_navigation() {
        gtk::init().expect("GTK display");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let cards: Vec<_> = (0..3)
            .map(|i| {
                let card = gtk::Label::new(Some(&format!("retained {i}")));
                card.set_height_request(400);
                content.append(&card);
                card
            })
            .collect();
        let scroll = gtk::ScrolledWindow::builder().child(&content).build();
        if let Some(viewport) = scroll.child().and_downcast::<gtk::Viewport>() {
            viewport.set_scroll_to_focus(false);
        }
        let window = gtk::Window::builder()
            .default_width(500)
            .default_height(300)
            .child(&scroll)
            .build();
        let reading = Rc::new(Cell::new(true));
        let controller =
            ScrollDebouncer::with_scroll_lock(reading.clone(), Rc::new(Cell::new(false)));
        controller.install(&scroll, &content);
        window.present();
        spin_for(150);
        let adjustment = scroll.vadjustment();
        adjustment.set_value(450.0);
        spin_for(80);
        let expected = cards[1].compute_bounds(&scroll).unwrap().y();
        let retained = Rc::new(RefCell::new(Some(cards[1].clone().upcast::<gtk::Widget>())));
        let lookup: Rc<dyn Fn() -> Option<gtk::Widget>> = {
            let retained = retained.clone();
            Rc::new(move || retained.borrow().clone())
        };
        controller.suspend_reader(&scroll, lookup.clone());
        for card in &cards {
            card.set_visible(false);
        }
        spin_for(80);
        assert!(
            adjustment.value() < 1.0,
            "hidden cards must actually clamp the adjustment"
        );
        for card in &cards {
            card.set_visible(true);
        }
        controller.restore_reader(&scroll);
        spin_for(450);
        assert!((cards[1].compute_bounds(&scroll).unwrap().y() - expected).abs() < 0.5);
        assert!(reading.get());
        assert!(!controller.preserving_reader());
        // A new native navigation owns the canvas before a delayed restore.
        controller.suspend_reader(&scroll, lookup.clone());
        for card in &cards {
            card.set_visible(false);
        }
        spin_for(50);
        for card in &cards {
            card.set_visible(true);
        }
        controller.restore_reader(&scroll);
        controller.scroll_pixels(&scroll, -40.0);
        spin_for(350);
        assert!(!controller.preserving_reader());
        assert!(adjustment.value() < 1.0);
        // An evicted/recycled record must not be revived by an old callback.
        adjustment.set_value(450.0);
        reading.set(true);
        controller.suspend_reader(&scroll, lookup.clone());
        for card in &cards {
            card.set_visible(false);
        }
        spin_for(50);
        for card in &cards {
            card.set_visible(true);
        }
        controller.restore_reader(&scroll);
        retained.borrow_mut().take();
        spin_for(100);
        assert!(!controller.preserving_reader());
        let position = adjustment.value();
        retained.replace(Some(cards[2].clone().upcast()));
        spin_for(200);
        assert_eq!(adjustment.value(), position);
        // A tail follower must return to the current tail, not a saved offset.
        reading.set(false);
        controller.suspend_reader(&scroll, lookup);
        for card in &cards {
            card.set_visible(false);
        }
        spin_for(50);
        for card in &cards {
            card.set_visible(true);
        }
        controller.restore_reader(&scroll);
        spin_for(450);
        assert!(!reading.get());
        assert!((adjustment.value() - bottom_value(&adjustment)).abs() < 0.5);
        window.close();
        spin_for(50);
    }

    #[test]
    #[ignore = "requires a GTK display and frame clock; run with test-gtk-display.sh"]
    fn capped_output_hands_remaining_pixels_to_retained_canvas() {
        gtk::init().expect("GTK display");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let retained = gtk::Label::new(Some("Retained history"));
        retained.set_height_request(2000);
        content.append(&retained);
        let scroll = gtk::ScrolledWindow::builder().child(&content).build();
        let window = gtk::Window::builder()
            .default_width(640)
            .default_height(400)
            .child(&scroll)
            .build();
        let controller =
            ScrollDebouncer::with_scroll_lock(Rc::new(Cell::new(true)), Rc::new(Cell::new(false)));
        controller.install(&scroll, &content);
        window.present();
        spin_for(150);
        let outer = scroll.vadjustment();
        assert!(
            bottom_value(&outer) > 1000.0,
            "fixture must have a real scroll range"
        );
        outer.set_value(200.0);
        let inner = gtk::Adjustment::new(99.5, 0.0, 120.0, 1.0, 10.0, 20.0);
        let remaining = super::super::blocks::scroll_adjustment_by_input(&inner, 50.0, true, 20.0);
        assert_eq!(inner.value(), 100.0);
        assert_eq!(remaining, 40.0);
        controller.scroll_wheel(&scroll, remaining, true);
        assert_eq!(
            outer.value(),
            240.0,
            "the same event must cross the output boundary"
        );
        assert!(controller.user_scrolled_up.get());
        assert!(
            retained.is_mapped(),
            "handoff must retain the existing history widget"
        );
        assert!(
            controller.tick.borrow().is_none(),
            "precision deltas must not start a second easing loop"
        );

        inner.set_value(0.25);
        let remaining = super::super::blocks::scroll_adjustment_by_input(&inner, -12.5, true, 20.0);
        assert_eq!(inner.value(), 0.0);
        assert_eq!(remaining, -7.5);
        controller.scroll_wheel(&scroll, remaining, true);
        assert_eq!(
            outer.value(),
            232.5,
            "reverse handoff must retain subpixel position"
        );
        inner.set_value(50.0);
        assert_eq!(
            super::super::blocks::scroll_adjustment_by_input(&inner, 4.0, true, 20.0),
            0.0
        );
        assert_eq!(
            outer.value(),
            232.5,
            "inner consumption must not move the outer canvas too"
        );
        window.close();
        spin_for(30);
        assert!(controller.tick.borrow().is_none());
    }

    #[test]
    #[ignore = "requires a GTK display and frame clock; run with test-gtk-display.sh"]
    fn retained_canvas_scrolls_through_frames_and_yields_to_reading() {
        gtk::init().expect("GTK display");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let retained = gtk::Label::new(Some("Retained command and output"));
        retained.set_height_request(1200);
        let stream = gtk::Label::new(Some("stream grows in place"));
        stream.set_height_request(160);
        let retired_prefix = gtk::Label::new(Some("Old bounded history"));
        retired_prefix.set_height_request(500);
        content.append(&retired_prefix);
        content.append(&retained);
        content.append(&stream);
        let scroll = gtk::ScrolledWindow::builder().child(&content).build();
        let window = gtk::Window::builder()
            .default_width(640)
            .default_height(400)
            .child(&scroll)
            .build();
        let controller =
            ScrollDebouncer::with_scroll_lock(Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        controller.install(&scroll, &content);
        let settings = scroll.settings();
        let animations = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(true);
        let samples = Rc::new(RefCell::new(Vec::<f64>::new()));
        let values = samples.clone();
        let user = controller.user_scrolled_up.clone();
        let programmatic = controller.programmatic_scroll.clone();
        scroll
            .vadjustment()
            .connect_value_changed(move |adjustment| {
                values.borrow_mut().push(adjustment.value());
                if !programmatic.get() {
                    user.set(reader_position_changed(
                        adjustment.value(),
                        bottom_value(adjustment),
                    ));
                }
            });
        window.present();
        spin_for(650);
        let adjustment = scroll.vadjustment();
        assert!((adjustment.value() - bottom_value(&adjustment)).abs() < 0.5);
        assert!(
            controller.tick.borrow().is_none(),
            "settled canvas must stop waking frames"
        );
        let last = Cell::new(None);
        let state = super::super::BlockState::CollectingOutput;
        controller.follow_output(&scroll, &last, Some((state, 160)));
        spin_for(300);
        let generation = controller.bottom_pin_generation.get();
        for _ in 0..100 {
            controller.follow_output(&scroll, &last, Some((state, 160)));
        }
        assert_eq!(controller.bottom_pin_generation.get(), generation);
        assert!(
            controller.tick.borrow().is_none(),
            "stationary output must stay idle"
        );

        let before = adjustment.value();
        samples.borrow_mut().clear();
        stream.set_height_request(460);
        controller.follow_output(&scroll, &last, Some((state, 460)));
        assert!(
            controller.tick.borrow().is_some(),
            "deferred growth must be followed"
        );
        assert_eq!(
            adjustment.value(),
            before,
            "output must not synchronously jump"
        );
        spin_for(650);
        let target = bottom_value(&adjustment);
        assert!(target > before + 250.0);
        let values = samples.borrow();
        assert!(
            values
                .iter()
                .filter(|&&value| value > before + 0.5 && value < target - 0.5)
                .count()
                >= 4,
            "growth must be presented over real intermediate frames: {values:?}"
        );
        assert!(
            values.windows(2).all(|pair| pair[1] + 0.5 >= pair[0]),
            "follow must be monotonic"
        );
        drop(values);
        assert!((adjustment.value() - target).abs() < 0.5);
        assert_eq!(
            retired_prefix.next_sibling().as_ref(),
            Some(retained.upcast_ref()),
            "updates retain the same history widget"
        );

        // A tiny touchpad movement is exact, independent of page height, and
        // immediately revokes follow even while output continues below it.
        controller.scroll_wheel(&scroll, -0.375, true);
        assert!((adjustment.value() - (target - 0.375)).abs() < 0.0001);
        assert!(
            controller.user_scrolled_up.get(),
            "fractional input owns the viewport"
        );
        assert!(
            next_scroll_lock(true, true, adjustment.value(), target),
            "the deferred geometry probe must not discard fractional reading intent"
        );
        let reading = adjustment.value();
        stream.set_height_request(700);
        controller.mark_dirty(&scroll);
        spin_for(250);
        assert!(
            (adjustment.value() - reading).abs() < 0.0001,
            "stream must not pull a reader down"
        );
        assert!(controller.user_scrolled_up.get());

        // Discrete input moves over multiple frames and an external scrollbar
        // move interrupts that motion instead of being overwritten next frame.
        controller.scroll_wheel(&scroll, -2.0, false);
        assert_eq!(adjustment.value(), reading);
        spin_for(35);
        assert!(adjustment.value() < reading);
        let manual = adjustment.value() - 0.375;
        adjustment.set_value(manual);
        spin_for(150);
        assert!((adjustment.value() - manual).abs() < 0.0001);
        assert!(controller.tick.borrow().is_none());

        // A wheel destination at the current edge is not arrival. New output
        // while the wheel is still travelling must not seize its destination.
        let old_edge = bottom_value(&adjustment);
        adjustment.set_value(old_edge - 20.0);
        controller.scroll_wheel(&scroll, 2.0, false);
        assert_eq!(controller.motion.borrow().target(), old_edge);
        assert!(controller.user_scrolled_up.get());
        stream.set_height_request(900);
        controller.mark_dirty(&scroll);
        assert_eq!(controller.drive.get(), CanvasDrive::Wheel);
        spin_for(650);
        assert!((adjustment.value() - old_edge).abs() < 0.5);
        assert!(bottom_value(&adjustment) > old_edge + 100.0);
        assert!(controller.user_scrolled_up.get());

        // Read near the old end: a synchronous layout clamp on prefix
        // retirement must not subtract that height a second time.
        adjustment.set_value((bottom_value(&adjustment) - 20.0).max(0.0));
        spin_for(20);
        let retained_y = retained
            .compute_bounds(&scroll)
            .expect("retained card bounds")
            .y();
        let rebase = PrefixRebase::capture(
            retired_prefix.upcast_ref(),
            retired_prefix.upcast_ref(),
            &controller,
        )
        .expect("measured prefix");
        let shortened_upper = adjustment.upper() - rebase.removed_height;
        content.remove(&retired_prefix);
        // Force the GTK layout ordering that exposed the bug: the adjustment
        // publishes its shorter range before our preservation transaction.
        assert!(controller.user_scrolled_up.get());
        assert!(controller.programmatic_scroll.get());
        adjustment.set_upper(shortened_upper);
        assert!(
            controller.user_scrolled_up.get(),
            "layout clamp is not user input"
        );
        rebase.apply();
        assert!(!controller.programmatic_scroll.get());
        spin_for(80);
        assert!(
            (retained.compute_bounds(&scroll).unwrap().y() - retained_y).abs() < 0.5,
            "retiring old history keeps surviving content under the same screen pixel"
        );
        assert!(controller.user_scrolled_up.get());

        controller.scroll_wheel(&scroll, -2.0, false);
        assert!(controller.tick.borrow().is_some());
        window.set_visible(false);
        assert!(
            controller.tick.borrow().is_none(),
            "unmapping retires the display callback synchronously"
        );
        let hidden = adjustment.value();
        spin_for(80);
        window.present();
        spin_for(100);
        assert!(
            (adjustment.value() - hidden).abs() < 0.0001,
            "remap preserves the reader's position"
        );

        settings.set_gtk_enable_animations(false);
        controller.reset_scroll_lock();
        controller.pin_to_bottom_deferred(&scroll);
        spin_for(100);
        assert!(
            (adjustment.value() - bottom_value(&adjustment)).abs() < 0.5,
            "reduced motion still reaches live output"
        );
        assert!(controller.tick.borrow().is_none());
        settings.set_gtk_enable_animations(animations);
        window.close();
        spin_for(20);
    }
}

// ─── Virtual Scrolling ────────────────────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct ViewportState {
    pub(crate) first_visible: usize,
    pub(crate) last_visible: usize,
}

impl ViewportState {
    /// A valid viewport with no finished-card intersection (for example while
    /// reading a tall live output). This is distinct from unusable tab geometry,
    /// where callers retain the previous range instead of applying a new one.
    pub(crate) fn empty() -> Self {
        Self {
            first_visible: 1,
            last_visible: 0,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.first_visible > self.last_visible
    }
}

pub(crate) struct WidgetPool {
    pub(crate) available: Vec<gtk::Box>,
    pub(crate) max_pool_size: usize,
}

impl WidgetPool {
    pub(crate) fn new() -> Self {
        Self {
            available: Vec::new(),
            max_pool_size: 20,
        }
    }

    pub(crate) fn acquire(&mut self) -> Option<gtk::Box> {
        self.available.pop()
    }

    pub(super) fn teardown(widget: &gtk::Box) {
        // Pool only the lightweight outer shell. A completed card's child tree
        // owns two VTEs and their private scrollback; retaining up to twenty of
        // those here would put evicted output outside the completed-block memory
        // ledger and make long-session RSS depend on old pool contents.
        // Clear the text as well as the enable bit. Merely disabling tooltips
        // leaves the previous card's string stored on a shell that can later be
        // enabled again.
        widget.set_tooltip_text(None);
        // Card-local action groups capture the old pane and block identity.
        // Pooled shells must never retain or activate a retired card's menu.
        widget.insert_action_group("block", None::<&gtk4::gio::SimpleActionGroup>);
        while let Some(child) = widget.first_child() {
            widget.remove(&child);
        }

        // Finished-block controllers capture the old block id, action handles
        // and sometimes the old VTEs. Tear them down even when the pool is full
        // and this outer shell will be dropped instead of recycled.
        let controllers = widget.observe_controllers();
        while let Some(controller) = controllers.item(0) {
            let Ok(controller) = controller.downcast::<gtk::EventController>() else {
                break;
            };
            widget.remove_controller(&controller);
        }
    }

    pub(crate) fn release(&mut self, widget: gtk::Box) {
        Self::teardown(&widget);
        if self.available.len() < self.max_pool_size {
            self.available.push(widget);
        }
    }
}

// ─── TermView ─────────────────────────────────────────────────────────────────

/// Shared lists of observer callbacks, keyed by the payload they receive.
pub(crate) type StrCallbacks = Rc<RefCell<Vec<Box<dyn Fn(&str)>>>>;
pub(crate) type ExitCallbacks = Rc<RefCell<Vec<Box<dyn Fn(jterm_core::exit_status::PtyExit)>>>>;
pub(crate) type VoidCallbacks = Rc<RefCell<Vec<Box<dyn Fn()>>>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_repeated_settled_output_extent_can_skip_the_clock() {
        let last = Cell::new(None);
        let mut extent = OutputExtent {
            state: super::super::BlockState::RawFallback,
            live_height: 200,
            viewport: (800, 600),
            upper: 900.0,
            page: 600.0,
        };
        let request = |next, at_bottom| OutputExtent::needs_pin(&last, next, at_bottom);
        assert!(request(Some(extent), true));
        assert!(!request(Some(extent), true));
        assert!(request(Some(extent), false));
        extent.live_height += 1;
        assert!(request(Some(extent), true));
        extent.upper += 1.0;
        assert!(request(Some(extent), true));
        extent.page += 1.0;
        assert!(request(Some(extent), true));
        extent.viewport.0 += 1;
        assert!(request(Some(extent), true));
        extent.state = super::super::BlockState::CollectingOutput;
        assert!(request(Some(extent), true));
        assert!(request(None, true));
        assert!(request(None, true));
        assert!(request(Some(extent), true));
    }

    #[test]
    fn fractional_reader_input_is_not_animation_settling_noise() {
        for bottom in [0.0, 100.0, 5000.0, 1_000_000.0] {
            for delta in [0.001, 0.125, 0.375, 0.5] {
                assert!(reader_position_changed(bottom - delta, bottom));
                assert!(next_scroll_lock(true, true, bottom - delta, bottom));
                assert!(!next_scroll_lock(false, true, bottom - delta, bottom));
            }
            assert!(!reader_position_changed(bottom, bottom));
            assert!(!next_scroll_lock(true, true, bottom, bottom));
        }
        // Keep the existing animation/layout coalescing tolerance independent.
        assert!(!scroll_value_changed(100.0, 100.375));
    }

    /// Every card mount path installs a fresh child tree and controller set on
    /// the outer box. Recycling only that lightweight shell keeps stale VTE
    /// scrollback out of both the pool and the completed-block memory budget.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn widget_pool_releases_heavy_children_and_stale_controllers() {
        gtk::init().expect("gtk init");
        let mut pool = WidgetPool::new();
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&gtk::Label::new(Some("heavy child stand-in")));
        widget.set_tooltip_text(Some("stale lifecycle warning"));
        let actions = gtk4::gio::SimpleActionGroup::new();
        let action = gtk4::gio::SimpleAction::new("show-menu", None);
        let activated = Rc::new(Cell::new(0));
        let observed = activated.clone();
        action.connect_activate(move |_, _| observed.set(observed.get() + 1));
        actions.add_action(&action);
        widget.insert_action_group("block", Some(&actions));
        widget.activate_action("block.show-menu", None).unwrap();
        assert_eq!(activated.get(), 1);
        let right_click = gtk::GestureClick::new();
        right_click.set_button(3);
        widget.add_controller(right_click);
        widget.add_controller(gtk::EventControllerMotion::new());
        assert!(widget.first_child().is_some());
        assert_eq!(widget.observe_controllers().n_items(), 2);

        pool.release(widget);
        let reused = pool.acquire().expect("the released box is available again");

        assert!(reused.first_child().is_none());
        assert!(reused.activate_action("block.show-menu", None).is_err());
        assert_eq!(
            activated.get(),
            1,
            "pool reuse cannot activate a retired menu"
        );
        assert!(
            !reused.has_tooltip(),
            "a recycled card must not inherit the previous card's lifecycle warning"
        );
        assert_eq!(reused.tooltip_text(), None);
        assert_eq!(
            reused.observe_controllers().n_items(),
            0,
            "a recycled card box must not carry the previous card's controllers"
        );

        // Teardown is unconditional: reaching the pool limit must not leave a
        // dropped shell's heavy descendants alive until some unrelated owner
        // happens to disappear.
        let dropped = gtk::Box::new(gtk::Orientation::Vertical, 0);
        dropped.append(&gtk::Label::new(Some("full-pool child stand-in")));
        dropped.add_controller(gtk::GestureClick::new());
        let dropped_probe = dropped.clone();
        pool.max_pool_size = 0;
        pool.release(dropped);
        assert!(dropped_probe.first_child().is_none());
        assert_eq!(dropped_probe.observe_controllers().n_items(), 0);
        assert!(pool.acquire().is_none());

        // Use a real completed card as the ownership proof. Once its child tree
        // and closures are gone, the output VTE's weak reference must expire.
        // Hide it through the same pane-filter path that exposed the stale GTK
        // visibility bug, then rebuild a matching card from that exact shell.
        let mut card_pool = WidgetPool::new();
        let config = crate::config::Config::safe_defaults();
        let block = crate::block_view::FinishedBlock::new(
            77,
            "$ ",
            "printf test",
            None,
            "test\n",
            Some(0),
            &config,
            Some(1),
            None,
            None,
            80,
        );
        assert!(block.set_filtered_out(true));
        assert!(!block.widget().is_visible());
        let output_vte = block.output_vte_for_test().downgrade();
        let outer = block.widget.clone();
        block.connect_scroll_forwarding(
            &gtk::ScrolledWindow::new(),
            &ScrollDebouncer::with_scroll_lock(
                Rc::new(Cell::new(false)),
                Rc::new(Cell::new(false)),
            ),
        );
        drop(block);
        card_pool.release(outer);
        assert!(output_vte.upgrade().is_none());

        let recycled = card_pool
            .acquire()
            .expect("the hidden finished-card shell is available again");
        assert!(!recycled.is_visible());
        let rebuilt = crate::block_view::FinishedBlock::new_with_pool(
            78,
            "$ ",
            "printf rebuilt",
            None,
            "rebuilt\n",
            Some(0),
            &config,
            Some(1),
            None,
            None,
            80,
            &[],
            "rebuilt\n".len(),
            Some(recycled),
            crate::block_view::FinishedBlockPrecomputed::default(),
        );
        assert!(
            rebuilt.widget().is_visible(),
            "a fresh card must not inherit its pooled shell's hidden state"
        );
        assert!(
            !rebuilt.set_filtered_out(false),
            "a card matching the active pane filter already has fresh false model state"
        );
        assert!(
            rebuilt.widget().is_visible(),
            "the matching-filter no-op must agree with the recycled GTK property"
        );
    }

    #[test]
    fn only_a_live_follow_at_the_clamped_bottom_owns_the_adjustment() {
        let controller =
            ScrollDebouncer::with_scroll_lock(Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        assert!(!controller.following_bottom_clamp(17486.0, 17486.0));
        controller.drive.set(CanvasDrive::Follow);
        assert!(controller.following_bottom_clamp(17486.0, 17486.0));
        assert!(!controller.following_bottom_clamp(17485.99, 17486.0));
        controller.user_scrolled_up.set(true);
        assert!(!controller.following_bottom_clamp(17486.0, 17486.0));
    }

    #[test]
    fn ignores_subpixel_scroll_churn() {
        assert!(!scroll_value_changed(100.0, 100.4));
        assert!(scroll_value_changed(100.0, 100.6));
    }

    #[test]
    fn stable_frame_count_resets_when_layout_moves() {
        assert_eq!(next_stable_frame_count(None, 100.0, 3), 0);
        assert_eq!(next_stable_frame_count(Some(100.0), 100.2, 2), 3);
        assert_eq!(next_stable_frame_count(Some(100.0), 101.0, 3), 0);
    }

    #[test]
    fn bottom_pin_coalesces_and_refreshes_overlapping_requests() {
        let active = Cell::new(false);
        let generation = Cell::new(0u64);

        assert!(request_bottom_pin(false, &active, &generation));
        assert!(active.get());
        assert_eq!(generation.get(), 1);

        assert!(!request_bottom_pin(false, &active, &generation));
        assert!(active.get());
        assert_eq!(generation.get(), 2);

        active.set(false);
        assert!(!request_bottom_pin(true, &active, &generation));
        assert!(!active.get());
        assert_eq!(generation.get(), 2);
    }

    #[test]
    fn cloned_controller_shares_one_bottom_pin_generation() {
        let controller =
            ScrollDebouncer::with_scroll_lock(Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let activation = controller.clone();

        assert!(request_bottom_pin(
            false,
            &controller.bottom_pin_active,
            &controller.bottom_pin_generation,
        ));
        assert!(!request_bottom_pin(
            false,
            &activation.bottom_pin_active,
            &activation.bottom_pin_generation,
        ));
        assert_eq!(controller.bottom_pin_generation.get(), 2);
        assert_eq!(activation.bottom_pin_generation.get(), 2);
    }

    #[test]
    fn a_user_scroll_short_of_a_card_height_keeps_the_scroll_lock() {
        let bottom = 5_000.0;
        // Scrollbar drag / find jump 200px up with the live card still visible.
        assert!(user_scroll_intent(bottom - 200.0, bottom));
        assert!(next_scroll_lock(true, true, bottom - 200.0, bottom));
        // The same geometry without a recorded intent is drift, not a request.
        assert!(!next_scroll_lock(false, true, bottom - 200.0, bottom));
        // Back at the bottom the lock clears, whatever was recorded.
        assert!(!user_scroll_intent(bottom, bottom));
        assert!(!next_scroll_lock(true, true, bottom, bottom));
        // A card that left the viewport locks, as it always has.
        assert!(next_scroll_lock(false, false, bottom, bottom));

        // And the follow-bottom pin stands down for the kept lock.
        let controller =
            ScrollDebouncer::with_scroll_lock(Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let lock = next_scroll_lock(true, true, bottom - 200.0, bottom);
        assert!(!request_bottom_pin(
            lock,
            &controller.bottom_pin_active,
            &controller.bottom_pin_generation,
        ));
    }

    #[test]
    fn activation_clone_resets_the_shared_user_scroll_lock() {
        let user_scrolled = Rc::new(Cell::new(true));
        let controller =
            ScrollDebouncer::with_scroll_lock(user_scrolled.clone(), Rc::new(Cell::new(false)));
        let activation = controller.clone();

        activation.reset_scroll_lock();

        assert!(!user_scrolled.get());
        assert!(!controller.user_scrolled_up.get());
    }
}
