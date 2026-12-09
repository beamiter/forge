//! Bounded, accessible dialogs and palettes for remote, history, search, and settings UI.
use adw::prelude::*;
use gtk4::gdk::Key;
use gtk4::gdk::ModifierType;
use gtk4::glib;
use gtk4::pango::FontDescription;
#[cfg(any(test, forge_legacy_renderer))]
use gtk4::GestureClick;
use gtk4::{Adjustment, Label, ListBox, Orientation, Scale, ScrolledWindow};
use gtk4::{EventControllerKey, SearchEntry};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::Terminal;

use super::*;
use crate::block_view::RecordNavigationResult;
use crate::keybindings::Action;
#[cfg(any(test, forge_legacy_renderer))]
use crate::terminal::open_uri;

/// Weak controls for the currently open settings dialog. External reloads
/// update presentation without turning GTK notifications into new user edits.
pub(crate) struct OrganismSettingsControls {
    enabled: glib::WeakRef<adw::SwitchRow>,
    motion: glib::WeakRef<adw::ComboRow>,
    syncing: Cell<bool>,
    retired: Cell<bool>,
    safe_mode: bool,
}

struct OrganismSettingsSyncGuard<'a>(&'a Cell<bool>);

impl Drop for OrganismSettingsSyncGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl OrganismSettingsControls {
    fn new(enabled: &adw::SwitchRow, motion: &adw::ComboRow, safe_mode: bool) -> Rc<Self> {
        Rc::new(Self {
            enabled: enabled.downgrade(),
            motion: motion.downgrade(),
            syncing: Cell::new(false),
            retired: Cell::new(false),
            safe_mode,
        })
    }

    fn accepts_user_change(&self) -> bool {
        !self.retired.get() && !self.syncing.get()
    }

    fn retire(&self) {
        self.retired.set(true);
    }

    fn sync(&self, enabled: bool, motion: Option<crate::config::OrganismMotion>) {
        if self.retired.get() || self.syncing.get() {
            return;
        }
        let (Some(enabled_row), Some(motion_row)) = (self.enabled.upgrade(), self.motion.upgrade())
        else {
            return;
        };
        self.syncing.set(true);
        let _guard = OrganismSettingsSyncGuard(&self.syncing);
        enabled_row.set_active(enabled);
        enabled_row.set_subtitle(organism_enabled_description(self.safe_mode, enabled));
        motion_row.set_selected(organism_motion_selection(motion));
        motion_row.set_sensitive(!self.safe_mode && enabled);
    }
}

fn organism_enabled_description(safe_mode: bool, enabled: bool) -> &'static str {
    if safe_mode {
        "Unavailable in safe mode; offline preview is still available."
    } else if enabled {
        "Local, no-LLM companion for Block, Unified and traditional VTE panes"
    } else {
        "Off. Offline preview is still available below."
    }
}

fn organism_motion_selection(motion: Option<crate::config::OrganismMotion>) -> u32 {
    match motion {
        None => 0,
        Some(crate::config::OrganismMotion::Full) => 1,
        Some(crate::config::OrganismMotion::Calm) => 2,
        Some(crate::config::OrganismMotion::Static) => 3,
    }
}

/// A settings-only gallery: no terminal, reducer, repository memory, or config
/// writes. All sources use weak references and are removed on hide or close.
mod organism_preview {
    use super::adw;
    use adw::prelude::*;
    use gtk::glib;
    use gtk4 as gtk;
    use jterm_core::organism::sprite_frame_with_context;
    use jterm_core::organism_daily::{GentleInteraction, PreviewPose};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use crate::config::OrganismMotion;

    pub(super) const INTERACTION_HINT: &str = concat!(
        "Traditional VTE shows a neutral companion only; live greetings are unavailable because command and alternate-screen state cannot be verified. Use this offline preview to explore greetings.\n\n",
        "Changes apply to open panes.\n",
        "In Full or Calm, keep the pointer near an idle companion for 600 ms ",
        "for a brief hello (about 2 seconds). Greetings are at least 8 seconds apart; ",
        "move away and return to try again.\n",
        "Typing, running commands and alternate-screen apps take priority. ",
        "Static uses inline cards only, without live hover greetings. ",
        "Clicks and selection stay with your terminal."
    );

    const FRAME_INTERVAL: Duration = Duration::from_millis(100);

    fn motion_for_selection(selected: u32, animations: bool) -> OrganismMotion {
        if crate::eva_companion::shared_mode_requested() {
            return OrganismMotion::Static;
        }
        match selected {
            1 => OrganismMotion::Full,
            2 => OrganismMotion::Calm,
            3 => OrganismMotion::Static,
            _ if animations => OrganismMotion::Full,
            _ => OrganismMotion::Calm,
        }
    }

    fn motion_description(selected: u32, animations: Option<bool>) -> &'static str {
        if crate::eva_companion::shared_mode_requested() {
            return "Shared Eva: static preview only; appearance and motion live in the Eva card.";
        }
        match selected {
            1 => "Full: animated movement and quiet hover greetings.",
            2 => "Calm: still poses and quiet hover greetings.",
            3 => "Static: inline cards only; no live hover greetings.",
            _ => match animations {
                Some(true) => "Automatic (Full): follows desktop animations.",
                Some(false) => "Automatic (Calm): desktop animations are disabled.",
                None => "Automatic (Full): desktop preference unavailable.",
            },
        }
    }

    fn presentation_active(visible: bool, mapped: bool, host_active: Option<bool>) -> bool {
        visible && mapped && host_active == Some(true)
    }

    const DEMO_POSES: [PreviewPose; 5] = [
        PreviewPose::Calm,
        PreviewPose::Working,
        PreviewPose::Concerned,
        PreviewPose::Success,
        PreviewPose::Sleeping,
    ];
    const DEMO_STEP: Duration = Duration::from_secs(2);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct DemoFrame {
        pose: PreviewPose,
        index: usize,
        next_wake: Duration,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DemoAction {
        Play,
        Pause,
        Resume,
        Stop,
    }

    struct PreviewSequence {
        started: Option<Duration>,
        paused_at: Option<Duration>,
        paused_total: Duration,
        revision: Option<u64>,
    }

    impl Default for PreviewSequence {
        fn default() -> Self {
            Self {
                started: None,
                paused_at: None,
                paused_total: Duration::ZERO,
                revision: Some(0),
            }
        }
    }

    impl PreviewSequence {
        fn retire_controls(&mut self) {
            self.revision = self.revision.and_then(|revision| revision.checked_add(1));
        }

        fn start(&mut self, now: Duration) {
            self.started = Some(now);
            self.paused_at = None;
            self.paused_total = Duration::ZERO;
            self.retire_controls();
        }

        fn stop(&mut self) {
            self.started = None;
            self.retire_controls();
            self.paused_at = None;
            self.paused_total = Duration::ZERO;
        }

        fn is_running(&self) -> bool {
            self.started.is_some()
        }

        fn is_paused(&self) -> bool {
            self.paused_at.is_some()
        }

        fn animation_time(&self, now: Duration) -> Duration {
            self.paused_at
                .unwrap_or(now)
                .saturating_sub(self.paused_total)
        }

        /// Controls carry the state revision at which their native widget was
        /// created. An old press cannot toggle a new demo or a different action.
        fn act(&mut self, revision: Option<u64>, action: DemoAction, now: Duration) -> bool {
            // Expiration wins even if the scheduled presentation wake is late.
            self.sample(now);
            if revision.is_none() || self.revision != revision {
                return false;
            }
            match action {
                DemoAction::Play if !self.is_running() => self.start(now),
                DemoAction::Pause if self.is_running() && !self.is_paused() => {
                    self.paused_at = Some(now);
                    self.retire_controls();
                }
                DemoAction::Resume if self.is_paused() => {
                    let pause = now.saturating_sub(self.paused_at.take().unwrap());
                    self.started = self.started.map(|start| start.saturating_add(pause));
                    self.paused_total = self.paused_total.saturating_add(pause);
                    self.retire_controls();
                }
                DemoAction::Stop if self.is_running() => self.stop(),
                _ => return false,
            }
            true
        }

        fn sample(&mut self, now: Duration) -> Option<DemoFrame> {
            let elapsed = self.paused_at.unwrap_or(now).saturating_sub(self.started?);
            if elapsed >= DEMO_STEP * DEMO_POSES.len() as u32 {
                self.stop();
                return None;
            }
            let index = (elapsed.as_secs() / DEMO_STEP.as_secs()) as usize;
            Some(DemoFrame {
                pose: DEMO_POSES[index],
                index,
                next_wake: DEMO_STEP * (index as u32 + 1) - elapsed,
            })
        }
    }

    fn preview_explanation(pose: PreviewPose, greeting: bool) -> &'static str {
        if greeting {
            PreviewPose::Greeting.explanation()
        } else {
            pose.explanation()
        }
    }

    fn selected_pose(index: u32) -> PreviewPose {
        PreviewPose::ALL
            .get(index as usize)
            .copied()
            .unwrap_or(PreviewPose::Calm)
    }

    fn can_greet(pose: PreviewPose) -> bool {
        matches!(
            pose,
            PreviewPose::Calm
                | PreviewPose::Curious
                | PreviewPose::Sleeping
                | PreviewPose::Greeting
        )
    }

    fn frame_index(motion: OrganismMotion, elapsed: Duration) -> u64 {
        if motion == OrganismMotion::Full {
            (elapsed.as_millis() / FRAME_INTERVAL.as_millis()) as u64
        } else {
            0
        }
    }

    /// Base preview wakes cover animation and requested greeting deadlines.
    /// Explicit demo boundaries are merged by refresh into the same source.
    /// Visibility is a hard gate, including during the dialog close animation.
    fn next_wake(
        visible: bool,
        motion: OrganismMotion,
        now: Duration,
        greeting: Option<Duration>,
        last_hello: Option<Duration>,
    ) -> Option<Duration> {
        if !visible {
            return None;
        }
        let animation = (motion == OrganismMotion::Full).then_some(FRAME_INTERVAL);
        let expiry = greeting.and_then(|start| {
            start
                .saturating_add(GentleInteraction::HOLD)
                .checked_sub(now)
        });
        let cooldown = last_hello.and_then(|start| {
            start
                .saturating_add(GentleInteraction::COOLDOWN)
                .checked_sub(now)
        });
        [animation, expiry, cooldown]
            .into_iter()
            .flatten()
            .filter(|delay| !delay.is_zero())
            .min()
            // GLib rounds down to milliseconds; never spin on a sub-ms expiry.
            .map(|delay| delay.max(Duration::from_millis(1)))
    }

    struct Preview {
        group: glib::WeakRef<adw::PreferencesGroup>,
        pose: glib::WeakRef<adw::ComboRow>,
        motion: glib::WeakRef<adw::ComboRow>,
        sample: glib::WeakRef<adw::ActionRow>,
        sprite: glib::WeakRef<gtk::Label>,
        hello: RefCell<glib::WeakRef<gtk::Button>>,
        controls: glib::WeakRef<gtk::Box>,
        demo: RefCell<glib::WeakRef<gtk::Button>>,
        pause: RefCell<glib::WeakRef<gtk::Button>>,
        controls_revision: Cell<Option<Option<u64>>>,
        sequence: RefCell<PreviewSequence>,
        desktop: Option<gtk::Settings>,
        desktop_handler: RefCell<Option<glib::SignalHandlerId>>,
        host_handler: RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        source: RefCell<Option<glib::SourceId>>,
        visible: Cell<bool>,
        epoch: Instant,
        greeting: Cell<Option<Duration>>,
        last_hello: Cell<Option<Duration>>,
        interaction: RefCell<GentleInteraction>,
    }

    impl Preview {
        fn stop_source(&self) {
            if let Some(source) = self.source.borrow_mut().take() {
                source.remove();
            }
        }

        fn cancel_greeting(&self) {
            self.interaction.borrow_mut().cancel();
            self.greeting.set(None);
        }

        fn cancel_transients(&self) {
            self.cancel_greeting();
            self.sequence.borrow_mut().stop();
        }

        fn disconnect_host(&self) {
            let observer = self.host_handler.borrow_mut().take();
            if let Some((host, handler)) = observer {
                if let Some(host) = host.upgrade() {
                    host.disconnect(handler);
                }
            }
        }

        fn bind_host(self: &Rc<Self>, group: &adw::PreferencesGroup) {
            let host = (self.visible.get() && group.is_mapped())
                .then(|| group.root().and_downcast::<gtk::Window>())
                .flatten();
            let previous = self
                .host_handler
                .borrow()
                .as_ref()
                .and_then(|(host, _)| host.upgrade());
            if host.is_some() && previous == host {
                return;
            }
            self.disconnect_host();
            self.cancel_transients();
            if let Some(host) = host {
                let weak = Rc::downgrade(self);
                let handler = host.connect_is_active_notify(move |_| {
                    if let Some(preview) = weak.upgrade() {
                        preview.refresh();
                    }
                });
                *self.host_handler.borrow_mut() = Some((host.downgrade(), handler));
            }
        }

        fn is_active(&self) -> bool {
            if crate::eva_companion::shared_mode_requested() {
                return false;
            }
            self.group.upgrade().is_some_and(|group| {
                presentation_active(
                    self.visible.get(),
                    group.is_mapped(),
                    group
                        .root()
                        .and_downcast::<gtk::Window>()
                        .map(|host| host.is_active()),
                )
            })
        }

        fn hide(&self) {
            self.visible.set(false);
            self.stop_source();
            self.cancel_transients();
            self.disconnect_host();
        }

        fn pose(&self) -> PreviewPose {
            selected_pose(self.pose.upgrade().map_or(0, |row| row.selected()))
        }

        fn sync_demo_controls(self: &Rc<Self>, active: bool) -> Option<gtk::Button> {
            let controls = self.controls.upgrade()?;
            let (revision, running, paused) = {
                let sequence = self.sequence.borrow();
                (
                    sequence.revision,
                    sequence.is_running(),
                    sequence.is_paused(),
                )
            };
            let mut focused_slot = None;
            if self.controls_revision.get() != Some(revision) {
                for (index, slot) in [&self.hello, &self.demo, &self.pause]
                    .into_iter()
                    .enumerate()
                {
                    let old = slot.borrow_mut().upgrade();
                    if let Some(old) = old {
                        if active && old.has_focus() {
                            focused_slot = Some(
                                if index == 1
                                    && old.label().as_deref() == Some("Play demo")
                                    && running
                                {
                                    2
                                } else {
                                    index
                                },
                            );
                        }
                        old.set_sensitive(false);
                        controls.remove(&old);
                    }
                    *slot.borrow_mut() = glib::WeakRef::new();
                }
                let hello = gtk::Button::builder()
                    .label("Say hello")
                    .valign(gtk::Align::Center)
                    .build();
                hello.set_visible(!running);
                hello.set_tooltip_text(Some(
                    "A brief preview-only greeting. Does not send terminal input.",
                ));
                let weak = Rc::downgrade(self);
                hello.connect_clicked(move |_| {
                    let Some(preview) = weak.upgrade() else {
                        return;
                    };
                    if !preview.is_active() || {
                        let sequence = preview.sequence.borrow();
                        revision.is_none() || sequence.revision != revision || sequence.is_running()
                    } {
                        return;
                    }
                    let now = preview.epoch.elapsed();
                    if preview
                        .interaction
                        .borrow_mut()
                        .request(now, preview.pose().context())
                    {
                        preview.sequence.borrow_mut().retire_controls();
                        preview.greeting.set(Some(now));
                        preview.last_hello.set(Some(now));
                    }
                    preview.refresh();
                });
                controls.append(&hello);
                *self.hello.borrow_mut() = hello.downgrade();
                let actions = if running {
                    vec![
                        (
                            if paused {
                                DemoAction::Resume
                            } else {
                                DemoAction::Pause
                            },
                            if paused { "Resume demo" } else { "Pause demo" },
                        ),
                        (DemoAction::Stop, "Stop demo"),
                    ]
                } else {
                    vec![(DemoAction::Play, "Play demo")]
                };
                for (action, label) in actions {
                    let button = gtk::Button::builder()
                        .label(label)
                        .valign(gtk::Align::Center)
                        .build();
                    button.set_tooltip_text(Some(
                        "Offline examples only. Pause freezes the example; leaving cancels it. No commands run.",
                    ));
                    let weak = Rc::downgrade(self);
                    button.connect_clicked(move |_| {
                        if let Some(preview) = weak.upgrade() {
                            if !preview.is_active() {
                                return;
                            }
                            let accepted = preview.sequence.borrow_mut().act(
                                revision,
                                action,
                                preview.epoch.elapsed(),
                            );
                            if accepted && action == DemoAction::Play {
                                preview.cancel_greeting();
                            }
                            preview.refresh();
                        }
                    });
                    controls.append(&button);
                    let slot = if matches!(action, DemoAction::Pause | DemoAction::Resume) {
                        &self.pause
                    } else {
                        &self.demo
                    };
                    *slot.borrow_mut() = button.downgrade();
                }
                self.controls_revision.set(Some(revision));
            }
            for slot in [&self.demo, &self.pause] {
                if let Some(button) = slot.borrow().upgrade() {
                    button.set_sensitive(active && revision.is_some());
                }
            }
            focused_slot.and_then(|slot| match slot {
                0 => self.hello.borrow().upgrade(),
                2 => self
                    .pause
                    .borrow()
                    .upgrade()
                    .or_else(|| self.demo.borrow().upgrade()),
                _ => self.demo.borrow().upgrade(),
            })
        }

        fn refresh(self: &Rc<Self>) {
            self.stop_source();
            let (Some(group), Some(pose_row), Some(motion_row), Some(sample), Some(sprite)) = (
                self.group.upgrade(),
                self.pose.upgrade(),
                self.motion.upgrade(),
                self.sample.upgrade(),
                self.sprite.upgrade(),
            ) else {
                return;
            };
            self.bind_host(&group);
            let active = self.is_active();
            if !active {
                // Keep the absolute cooldown, but never replay a greeting when
                // the actual settings host returns to the foreground.
                self.cancel_transients();
            }
            let now = self.epoch.elapsed();
            let manual_pose = self.pose();
            let (demo, paused, animation_time) = {
                let mut sequence = self.sequence.borrow_mut();
                let demo = sequence.sample(now);
                (demo, sequence.is_paused(), sequence.animation_time(now))
            };
            let pose = demo.map_or(manual_pose, |frame| frame.pose);
            let animations = self
                .desktop
                .as_ref()
                .map(|settings| settings.is_gtk_enable_animations());
            let motion = motion_for_selection(motion_row.selected(), animations.unwrap_or(true));
            let description = motion_description(motion_row.selected(), animations);
            if motion_row.subtitle().as_deref() != Some(description) {
                motion_row.set_subtitle(description);
            }
            let context = self.interaction.borrow_mut().apply(now, pose.context());
            let frame = sprite_frame_with_context(context, frame_index(motion, animation_time));
            if sprite.text().as_str() != frame.as_ref() {
                sprite.set_text(frame.as_ref());
            }
            if pose_row.subtitle().as_deref() != Some(manual_pose.explanation()) {
                pose_row.set_subtitle(manual_pose.explanation());
            }
            let greeting = self
                .greeting
                .get()
                .filter(|start| now.saturating_sub(*start) < GentleInteraction::HOLD);
            self.greeting.set(greeting);
            let cooling_down = self
                .last_hello
                .get()
                .is_some_and(|start| now.saturating_sub(start) < GentleInteraction::COOLDOWN);
            let restore_focus = self.sync_demo_controls(active);
            if let Some(hello) = self.hello.borrow().upgrade() {
                hello.set_sensitive(
                    active
                        && can_greet(pose)
                        && !cooling_down
                        && demo.is_none()
                        && self.sequence.borrow().revision.is_some(),
                );
            }
            if let Some(button) =
                restore_focus.filter(|button| button.is_visible() && button.is_sensitive())
            {
                // Only preserve focus already owned by a retired preview control.
                button.grab_focus();
            }
            let motion_note = match motion {
                OrganismMotion::Full => "Full motion: animated example.",
                OrganismMotion::Calm => "Calm: still poses, with no frame animation.",
                OrganismMotion::Static => {
                    "Static: still example; the live companion uses inline cards only."
                }
            };
            let interaction_note = if demo.is_some() {
                "Offline demo examples only. No commands run and no live state changes."
            } else if greeting.is_some() {
                "Hello! Returning to your chosen pose in a moment."
            } else if !can_greet(pose) {
                "Choose a quiet pose to try a greeting."
            } else if cooling_down {
                "A little rest before another hello."
            } else {
                "Say hello for a brief, local response."
            };
            let motion_title = match motion {
                OrganismMotion::Full => "Full motion",
                OrganismMotion::Calm => "Calm motion",
                OrganismMotion::Static => "Static motion",
            };
            let short_status = if let Some(frame) = demo {
                format!(
                    "Demo {}/5: {} · example{}",
                    frame.index + 1,
                    pose.label(),
                    if paused { " · paused" } else { "" }
                )
            } else if greeting.is_some() {
                "Hello!".to_owned()
            } else if !can_greet(pose) {
                "Let it settle".to_owned()
            } else if cooling_down {
                "Resting…".to_owned()
            } else {
                "Local preview".to_owned()
            };
            let explanation = preview_explanation(pose, greeting.is_some());
            let short_status = format!("{short_status} — Example: {explanation}");
            if sample.title().as_str() != motion_title
                || sample.subtitle().as_deref() != Some(short_status.as_str())
            {
                sample.set_title(motion_title);
                sample.set_subtitle(&short_status);
                sample.set_tooltip_text(Some(&format!(
                    "Example: {explanation}\n{motion_note}\n{interaction_note}"
                )));
            }
            let delay = next_wake(
                active && !paused,
                motion,
                now,
                greeting,
                (demo.is_none() && can_greet(pose))
                    .then(|| self.last_hello.get())
                    .flatten(),
            )
            .into_iter()
            .chain(demo.filter(|_| !paused).map(|frame| frame.next_wake))
            .min();
            if let Some(delay) = delay {
                let weak = Rc::downgrade(self);
                let source = glib::timeout_add_local_once(delay, move || {
                    if let Some(preview) = weak.upgrade() {
                        // The one-shot has fired; never remove a stale source id.
                        preview.source.borrow_mut().take();
                        preview.refresh();
                    }
                });
                *self.source.borrow_mut() = Some(source);
            }
        }
    }

    impl Drop for Preview {
        fn drop(&mut self) {
            self.stop_source();
            self.disconnect_host();
            if let (Some(desktop), Some(handler)) =
                (&self.desktop, self.desktop_handler.borrow_mut().take())
            {
                desktop.disconnect(handler);
            }
        }
    }

    pub(super) fn install(
        group: &adw::PreferencesGroup,
        motion: &adw::ComboRow,
        dialog: &adw::PreferencesDialog,
    ) {
        build(group, motion, dialog);
    }

    fn build(
        group: &adw::PreferencesGroup,
        motion: &adw::ComboRow,
        dialog: &adw::PreferencesDialog,
    ) -> Rc<Preview> {
        group.set_title("Organism Preview");
        group.set_description(Some("Preview eight offline moods, even when your companion is off. This never runs commands or changes its memory."));
        let labels: Vec<_> = PreviewPose::ALL.iter().map(|pose| pose.label()).collect();
        let pose = adw::ComboRow::builder()
            .title("Pose")
            .model(&gtk::StringList::new(&labels))
            .selected(0)
            .build();
        let sprite = gtk::Label::builder()
            .width_chars(10)
            .height_request(76)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .focusable(false)
            .build();
        sprite.add_css_class("monospace");
        sprite.update_property(&[gtk::accessible::Property::Label(
            "ASCII organism pose preview",
        )]);
        let sample = adw::ActionRow::builder().title("Try a greeting").build();
        sample.add_prefix(&sprite);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        sample.add_suffix(&controls);
        group.add(&pose);
        group.add(&sample);
        let preview = Rc::new(Preview {
            group: group.downgrade(),
            pose: pose.downgrade(),
            motion: motion.downgrade(),
            sample: sample.downgrade(),
            sprite: sprite.downgrade(),
            hello: RefCell::new(glib::WeakRef::new()),
            controls: controls.downgrade(),
            demo: RefCell::new(glib::WeakRef::new()),
            pause: RefCell::new(glib::WeakRef::new()),
            controls_revision: Cell::new(None),
            sequence: RefCell::new(PreviewSequence::default()),
            desktop: gtk::Settings::default(),
            desktop_handler: RefCell::new(None),
            host_handler: RefCell::new(None),
            source: RefCell::new(None),
            visible: Cell::new(false),
            epoch: Instant::now(),
            greeting: Cell::new(None),
            last_hello: Cell::new(None),
            interaction: RefCell::new(GentleInteraction::default()),
        });
        pose.connect_selected_notify({
            let preview = preview.clone();
            move |_| {
                preview.cancel_transients();
                preview.refresh();
            }
        });
        group.connect_map({
            let preview = preview.clone();
            move |_| {
                preview.visible.set(true);
                preview.refresh();
            }
        });
        group.connect_root_notify({
            let weak = Rc::downgrade(&preview);
            move |_| {
                if let Some(preview) = weak.upgrade() {
                    preview.refresh();
                }
            }
        });
        group.connect_unmap({
            let preview = preview.clone();
            move |_| preview.hide()
        });
        dialog.connect_closed({
            let preview = preview.clone();
            move |_| preview.hide()
        });
        motion.connect_selected_notify({
            let weak = Rc::downgrade(&preview);
            move |_| {
                if let Some(preview) = weak.upgrade() {
                    preview.refresh();
                }
            }
        });
        if let Some(desktop) = &preview.desktop {
            let weak = Rc::downgrade(&preview);
            let handler = desktop.connect_gtk_enable_animations_notify(move |_| {
                if let Some(preview) = weak.upgrade() {
                    preview.refresh();
                }
            });
            *preview.desktop_handler.borrow_mut() = Some(handler);
        }
        preview.refresh();
        preview
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        #[ignore = "requires DISPLAY"]
        fn preview_lifecycle_keeps_motion_local_and_stops_hidden_sources() {
            gtk::init().expect("GTK display");
            adw::init().expect("Adwaita initialization");
            let desktop = gtk::Settings::default().expect("desktop settings");
            let original_animations = desktop.is_gtk_enable_animations();
            desktop.set_gtk_enable_animations(false);
            let entry = gtk::Entry::new();
            entry.set_text("untouched terminal draft");
            let view = crate::block_view::organism_settings_test_view();
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            content.append(&entry);
            content.append(&view.widget());
            // Use the same dialog-capable Adwaita host as the application.
            // A plain GtkWindow exercises AdwDialog's separate-window fallback.
            let window = adw::ApplicationWindow::builder()
                .default_width(800)
                .default_height(600)
                .content(&content)
                .build();
            window.present();
            let dialog = adw::PreferencesDialog::new();
            dialog.set_title("Settings");
            let page = adw::PreferencesPage::new();
            let group = adw::PreferencesGroup::new();
            // Disabled live controls simulate companion-off or safe mode. The
            // gallery has no enable/config callback and remains usable.
            let motion = adw::ComboRow::builder()
                .model(&gtk::StringList::new(&[
                    "Automatic",
                    "Full",
                    "Calm",
                    "Static",
                ]))
                .selected(1)
                .sensitive(false)
                .build();
            let preview = build(&group, &motion, &dialog);
            page.add(&group);
            dialog.add(&page);
            dialog.present(Some(&window));
            let main = glib::MainContext::default();
            let spin_until = |condition: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(4);
                while !condition() && Instant::now() < deadline {
                    while main.pending() {
                        main.iteration(false);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(condition(), "GTK condition did not settle");
            };
            spin_until(&|| group.is_mapped() && preview.is_active());
            // Discard fixture initialization bytes; the following interactions
            // must never write into this nonexecuting terminal's PTY.
            crate::block_view::organism_settings_test_pty_bytes(&view);
            assert!(group.is_sensitive());
            assert!(preview.source.borrow().is_some());
            // Optional native screenshot capture window; ordinary CI never waits.
            if let Some(pause) = std::env::var("ORGANISM_PREVIEW_SCREENSHOT_PAUSE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
            {
                eprintln!("ORGANISM_PREVIEW_READY");
                let until = Instant::now() + Duration::from_millis(pause.min(30_000));
                while Instant::now() < until {
                    while main.pending() {
                        main.iteration(false);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            let pose = preview.pose.upgrade().unwrap();
            let sprite = preview.sprite.upgrade().unwrap();
            let hello = preview.hello.borrow().upgrade().unwrap();
            assert!(!sprite.can_target());
            assert!(!sprite.is_focusable());

            // External reload notifications refresh both real controls and
            // the existing preview, without becoming persistence requests.
            let enabled = adw::SwitchRow::new();
            let controls = super::super::OrganismSettingsControls::new(&enabled, &motion, false);
            let user_edits = Rc::new(Cell::new(0));
            let controls_for_enabled = controls.clone();
            let enabled_edits = user_edits.clone();
            enabled.connect_active_notify(move |_| {
                if controls_for_enabled.accepts_user_change() {
                    enabled_edits.set(enabled_edits.get() + 1);
                }
            });
            let controls_for_motion = controls.clone();
            let motion_edits = user_edits.clone();
            motion.connect_selected_notify(move |_| {
                if controls_for_motion.accepts_user_change() {
                    motion_edits.set(motion_edits.get() + 1);
                }
            });
            controls.sync(true, Some(OrganismMotion::Calm));
            assert_eq!(
                enabled.subtitle().as_deref(),
                Some(super::super::organism_enabled_description(false, true))
            );
            assert!(enabled.is_active());
            assert_eq!(motion.selected(), 2);
            assert!(motion.is_sensitive());
            assert_eq!(
                motion.subtitle().as_deref(),
                Some(motion_description(2, Some(false)))
            );
            assert_eq!(user_edits.get(), 0);
            controls.sync(false, None);
            assert_eq!(
                enabled.subtitle().as_deref(),
                Some(super::super::organism_enabled_description(false, false))
            );
            assert!(!enabled.is_active());
            assert_eq!(motion.selected(), 0);
            assert!(!motion.is_sensitive());
            assert_eq!(
                motion.subtitle().as_deref(),
                Some(motion_description(0, Some(false)))
            );
            assert_eq!(user_edits.get(), 0);
            enabled.set_active(true);
            motion.set_selected(1);
            assert_eq!(user_edits.get(), 2, "later user changes are not suppressed");
            controls.retire();
            controls.sync(false, Some(OrganismMotion::Static));
            assert!(
                enabled.is_active(),
                "retired dialog controls cannot be changed"
            );
            assert_eq!(motion.selected(), 1);
            let safe_controls =
                super::super::OrganismSettingsControls::new(&enabled, &motion, true);
            safe_controls.sync(false, Some(OrganismMotion::Static));
            assert_eq!(
                enabled.subtitle().as_deref(),
                Some(super::super::organism_enabled_description(true, false))
            );
            assert!(!motion.is_sensitive());
            safe_controls.retire();

            // The following real pose/Hello/Demo controls remain usable even
            // when accepted live-companion controls reflect safe mode/off.
            motion.set_selected(3);
            assert!(preview.source.borrow().is_none());
            for (index, example) in PreviewPose::ALL.into_iter().enumerate() {
                pose.set_selected(index as u32);
                assert_eq!(pose.subtitle().as_deref(), Some(example.explanation()));
                assert_eq!(
                    sprite.text().as_str(),
                    sprite_frame_with_context(example.context(), 0).as_ref()
                );
            }
            pose.set_selected(0);
            pose.grab_focus();
            let focus_before = gtk::prelude::GtkWindowExt::focus(&window);
            assert!(
                focus_before.is_some(),
                "the settings control owns keyboard focus"
            );
            {
                let button = preview.hello.borrow().upgrade().unwrap();
                button.emit_clicked();
            }
            let accepted = preview.greeting.get();
            assert!(accepted.is_some());
            assert!(!preview.hello.borrow().upgrade().unwrap().is_sensitive());
            {
                let button = preview.hello.borrow().upgrade().unwrap();
                button.emit_clicked();
            } // Even a repeated/programmatic click is bounded.
            assert_eq!(preview.greeting.get(), accepted);
            assert_eq!(gtk::prelude::GtkWindowExt::focus(&window), focus_before);
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Greeting.context(), 0).as_ref()
            );
            spin_until(&|| preview.greeting.get().is_none());
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Calm.context(), 0).as_ref()
            );
            assert!(
                preview.source.borrow().is_some(),
                "one cooldown wake remains"
            );
            pose.set_selected(2);
            assert!(preview.greeting.get().is_none());
            assert!(!preview.hello.borrow().upgrade().unwrap().is_sensitive());
            assert!(
                preview.source.borrow().is_none(),
                "busy still poses do not poll a cooldown"
            );
            {
                let button = preview.hello.borrow().upgrade().unwrap();
                button.emit_clicked();
            }
            assert!(preview.greeting.get().is_none());

            motion.set_selected(0);
            assert!(
                preview.source.borrow().is_none(),
                "automatic follows reduced motion"
            );
            desktop.set_gtk_enable_animations(true);
            assert!(
                preview.source.borrow().is_some(),
                "desktop preference updates live"
            );
            desktop.set_gtk_enable_animations(false);
            assert!(preview.source.borrow().is_none());
            motion.set_selected(3);
            let cooldown_before_interruptions = preview.last_hello.get();
            {
                let button = preview.demo.borrow().upgrade().unwrap();
                button.emit_clicked();
            }
            assert!(preview.sequence.borrow().is_running());
            pose.set_selected(1);
            assert!(!preview.sequence.borrow().is_running());
            assert_eq!(
                preview.demo.borrow().upgrade().unwrap().label().as_deref(),
                Some("Play demo")
            );
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Curious.context(), 0).as_ref()
            );
            {
                let button = preview.demo.borrow().upgrade().unwrap();
                button.emit_clicked();
            }
            assert!(preview.sequence.borrow().is_running());
            assert!(preview.source.borrow().is_some());
            group.set_visible(false);
            assert!(preview.source.borrow().is_none());
            assert!(!preview.sequence.borrow().is_running());
            group.set_visible(true);
            spin_until(&|| group.is_mapped() && preview.is_active());
            assert!(
                !preview.sequence.borrow().is_running(),
                "show must not replay demo"
            );
            assert_eq!(
                preview.demo.borrow().upgrade().unwrap().label().as_deref(),
                Some("Play demo")
            );
            assert_eq!(pose.selected(), 1);
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Curious.context(), 0).as_ref()
            );
            assert_eq!(preview.last_hello.get(), cooldown_before_interruptions);
            motion.set_selected(1);
            assert!(preview.source.borrow().is_some());
            dialog.force_close();
            spin_until(&|| !group.is_mapped());
            assert!(preview.source.borrow().is_none());
            // Reopening the same dialog starts exactly one mapped source.
            dialog.present(Some(&window));
            spin_until(&|| group.is_mapped() && preview.is_active());
            assert!(preview.source.borrow().is_some());
            // Drive the real preview controls once in a still mode. This is
            // the existing offline settings fixture, never a terminal event.
            motion.set_selected(3);
            pose.set_selected(1);
            let sample = preview.sample.upgrade().unwrap();
            let cooldown_before_demo = preview.last_hello.get();
            {
                let button = preview.demo.borrow().upgrade().unwrap();
                button.emit_clicked();
            }
            assert!(preview.sequence.borrow().is_running());
            assert_eq!(
                preview.demo.borrow().upgrade().unwrap().label().as_deref(),
                Some("Stop demo")
            );
            assert!(!preview.hello.borrow().upgrade().unwrap().is_sensitive());
            spin_until(&|| {
                sample
                    .subtitle()
                    .is_some_and(|text| text.starts_with("Demo 2/5: Working · example"))
            });
            assert_eq!(pose.selected(), 1, "demo preserves the manual pose");
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Working.context(), 0).as_ref()
            );
            let old_stop = preview.demo.borrow().upgrade().unwrap();
            let old_pause = preview.pause.borrow().upgrade().unwrap();
            motion.set_selected(1);
            old_pause.grab_focus();
            assert!(old_pause.has_focus());
            old_pause.emit_clicked();
            assert!(preview.pause.borrow().upgrade().unwrap().has_focus());
            assert!(preview.sequence.borrow().is_paused());
            assert!(preview.source.borrow().is_none());
            let frozen_sprite = sprite.text();
            preview.refresh();
            assert_eq!(sprite.text(), frozen_sprite);
            assert!(sample.subtitle().unwrap().contains("paused"));
            assert!(sample
                .subtitle()
                .unwrap()
                .contains(PreviewPose::Working.explanation()));
            motion.set_selected(3);
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Working.context(), 0).as_ref()
            );
            motion.set_selected(1);
            assert_eq!(sprite.text(), frozen_sprite);
            assert!(preview.source.borrow().is_none());
            old_stop.emit_clicked();
            old_pause.emit_clicked();
            assert!(
                preview.sequence.borrow().is_paused(),
                "old action widgets are retired"
            );
            let resume = preview.pause.borrow().upgrade().unwrap();
            resume.emit_clicked();
            assert!(preview.pause.borrow().upgrade().unwrap().has_focus());
            assert!(!preview.sequence.borrow().is_paused());
            resume.emit_clicked();
            assert!(preview.sequence.borrow().is_running());
            assert!(preview.source.borrow().is_some());
            assert_eq!(preview.last_hello.get(), cooldown_before_demo);
            motion.set_selected(3);
            {
                let button = preview.demo.borrow().upgrade().unwrap();
                button.emit_clicked();
            }
            assert!(!preview.sequence.borrow().is_running());
            assert_eq!(
                preview.demo.borrow().upgrade().unwrap().label().as_deref(),
                Some("Play demo")
            );
            assert_eq!(preview.last_hello.get(), cooldown_before_demo);
            hello.emit_clicked();
            assert!(
                preview.greeting.get().is_none(),
                "retired Hello cannot act after demo"
            );
            assert_eq!(preview.last_hello.get(), cooldown_before_demo);
            assert_eq!(
                sprite.text().as_str(),
                sprite_frame_with_context(PreviewPose::Curious.context(), 0).as_ref()
            );
            motion.set_selected(1);
            dialog.force_close();
            spin_until(&|| !group.is_mapped());
            assert!(preview.source.borrow().is_none());
            assert_eq!(entry.text().as_str(), "untouched terminal draft");
            assert!(
                crate::block_view::organism_settings_test_pty_bytes(&view).is_empty(),
                "pose preview and greeting must not send terminal input"
            );
            assert_eq!(
                motion.selected(),
                1,
                "preview never edits the motion control"
            );
            desktop.set_gtk_enable_animations(original_animations);
            assert!(
                preview.source.borrow().is_none(),
                "hidden settings callbacks cannot restart a timer"
            );
            window.close();
        }

        #[test]
        fn reload_controls_use_exact_motion_selection_and_scoped_suppression() {
            use super::super::{organism_motion_selection, OrganismSettingsSyncGuard};
            for (motion, selected) in [
                (None, 0),
                (Some(OrganismMotion::Full), 1),
                (Some(OrganismMotion::Calm), 2),
                (Some(OrganismMotion::Static), 3),
            ] {
                assert_eq!(organism_motion_selection(motion), selected);
            }
            let syncing = Cell::new(true);
            {
                let _guard = OrganismSettingsSyncGuard(&syncing);
                assert!(syncing.get());
            }
            assert!(!syncing.get());
        }

        #[test]
        fn reload_controls_are_weak_guarded_and_updated_only_after_config_acceptance() {
            let source = include_str!("dialogs.rs");
            let binding = source.split_once("/// A settings-only gallery:").unwrap().0;
            assert!(binding.contains("glib::WeakRef<adw::SwitchRow>"));
            assert!(binding.contains("glib::WeakRef<adw::ComboRow>"));
            assert!(binding.contains("let _guard = OrganismSettingsSyncGuard(&self.syncing);"));
            let settings = source
                .rsplit_once("pub(crate) fn toggle_settings_panel(&self)")
                .unwrap()
                .1;
            for callback in [
                "ascii_organism_row.connect_active_notify",
                "ascii_organism_motion_row.connect_selected_notify",
            ] {
                let callback = settings
                    .split_once(callback)
                    .unwrap()
                    .1
                    .split_once("});")
                    .unwrap()
                    .0;
                assert!(
                    callback.find("accepts_user_change()").unwrap()
                        < callback.find("ui.config.borrow_mut()").unwrap()
                );
                assert!(callback.contains("ui.persist_config();"));
            }
            assert!(settings.contains("Rc::ptr_eq(controls, &controls_for_close)"));
            assert!(settings.contains("dialog_ref.borrow().as_ref() == Some(closed)"));
            let reload = include_str!("config_apply.rs");
            let accepted = reload
                .split_once("*self.config.borrow_mut() = new_config;")
                .unwrap()
                .1;
            assert!(accepted.contains("self.sync_organism_settings_controls();"));
            assert!(!reload
                .split_once("*self.config.borrow_mut() = new_config;")
                .unwrap()
                .0
                .contains("self.sync_organism_settings_controls();"));
        }

        #[test]
        fn demo_sequence_has_five_bounded_phases_and_never_catches_up() {
            let start = Duration::from_secs(7);
            let mut sequence = PreviewSequence::default();
            assert_eq!(sequence.sample(start), None);
            sequence.start(start);
            for (millis, pose, index, remaining) in [
                (0, PreviewPose::Calm, 0, 2000),
                (1999, PreviewPose::Calm, 0, 1),
                (2000, PreviewPose::Working, 1, 2000),
                (4000, PreviewPose::Concerned, 2, 2000),
                (6000, PreviewPose::Success, 3, 2000),
                (8000, PreviewPose::Sleeping, 4, 2000),
                (9999, PreviewPose::Sleeping, 4, 1),
            ] {
                assert_eq!(
                    sequence.sample(start + Duration::from_millis(millis)),
                    Some(DemoFrame {
                        pose,
                        index,
                        next_wake: Duration::from_millis(remaining),
                    })
                );
            }
            assert_eq!(sequence.sample(start + Duration::from_secs(10)), None);
            assert!(!sequence.is_running());
            assert_eq!(sequence.sample(start), None, "no implicit replay");
            sequence.start(start);
            assert_eq!(sequence.sample(start + Duration::from_secs(60)), None);
            assert!(
                !sequence.is_running(),
                "a delayed frame skips the expired demo"
            );
        }

        #[test]
        fn paused_demo_freezes_phase_frame_and_exact_remaining_time() {
            let mut sequence = PreviewSequence::default();
            let start = Duration::from_secs(7);
            sequence.start(start);
            let pause = start + Duration::from_millis(2750);
            assert!(sequence.act(sequence.revision, DemoAction::Pause, pause));
            let frozen = sequence.sample(pause).unwrap();
            assert_eq!(frozen.pose, PreviewPose::Working);
            assert_eq!(frozen.next_wake, Duration::from_millis(1250));
            let frame = sequence.animation_time(pause);
            let resume = pause + Duration::from_secs(3600);
            assert_eq!(sequence.sample(resume), Some(frozen));
            assert_eq!(sequence.animation_time(resume), frame);
            for motion in [
                OrganismMotion::Full,
                OrganismMotion::Calm,
                OrganismMotion::Static,
            ] {
                assert_eq!(
                    next_wake(!sequence.is_paused(), motion, resume, None, None),
                    None
                );
                assert_eq!(
                    frame_index(motion, sequence.animation_time(resume)),
                    if motion == OrganismMotion::Full {
                        frame_index(motion, frame)
                    } else {
                        0
                    }
                );
            }
            assert!(sequence.act(sequence.revision, DemoAction::Resume, resume));
            assert_eq!(sequence.animation_time(resume), frame);
            assert_eq!(sequence.sample(resume), Some(frozen));
            assert_eq!(
                sequence
                    .sample(resume + Duration::from_millis(1249))
                    .unwrap()
                    .pose,
                PreviewPose::Working
            );
            assert_eq!(
                sequence
                    .sample(resume + Duration::from_millis(1250))
                    .unwrap()
                    .pose,
                PreviewPose::Concerned
            );
            assert_eq!(sequence.sample(resume + Duration::from_millis(7250)), None);
        }

        #[test]
        fn demo_controls_reject_expired_repeated_and_replaced_intents() {
            let mut sequence = PreviewSequence::default();
            let play = sequence.revision;
            assert!(sequence.act(play, DemoAction::Play, Duration::ZERO));
            assert!(!sequence.act(play, DemoAction::Play, Duration::ZERO));
            let running = sequence.revision;
            assert!(sequence.act(running, DemoAction::Pause, Duration::from_secs(1)));
            assert!(!sequence.act(running, DemoAction::Stop, Duration::from_secs(1)));
            let paused = sequence.revision;
            assert!(sequence.act(paused, DemoAction::Resume, Duration::from_secs(30)));
            assert!(!sequence.act(paused, DemoAction::Resume, Duration::from_secs(31)));
            let active = sequence.revision;
            assert!(!sequence.act(active, DemoAction::Pause, Duration::from_secs(39)));
            assert!(!sequence.is_running());
            assert!(!sequence.act(active, DemoAction::Resume, Duration::from_secs(40)));
            assert!(sequence.act(sequence.revision, DemoAction::Play, Duration::from_secs(40)));
            let previous = sequence.revision;
            sequence.stop();
            assert!(sequence.act(sequence.revision, DemoAction::Play, Duration::from_secs(41)));
            assert!(!sequence.act(previous, DemoAction::Stop, Duration::from_secs(41)));
            assert!(sequence.is_running());
            sequence.revision = Some(u64::MAX);
            sequence.stop();
            assert_eq!(sequence.revision, None);
            assert!(!sequence.act(None, DemoAction::Play, Duration::from_secs(42)));
            assert!(!sequence.act(Some(0), DemoAction::Play, Duration::from_secs(42)));
        }

        #[test]
        fn preview_explanation_tracks_displayed_greeting_and_demo_pose() {
            assert_eq!(
                preview_explanation(PreviewPose::Curious, true),
                PreviewPose::Greeting.explanation()
            );
            assert_eq!(
                preview_explanation(PreviewPose::Curious, false),
                PreviewPose::Curious.explanation()
            );
            for pose in DEMO_POSES {
                assert_eq!(preview_explanation(pose, false), pose.explanation());
            }
        }

        #[test]
        fn preview_buttons_capture_revision_and_keep_paused_scheduler_quiet() {
            let source = include_str!("dialogs.rs");
            let runtime = source
                .split_once("    #[cfg(test)]\n    mod tests")
                .unwrap()
                .0;
            let controls = runtime
                .split_once("fn sync_demo_controls")
                .unwrap()
                .1
                .split_once("fn refresh")
                .unwrap()
                .0;
            assert!(controls.contains("controls.remove(&old)"));
            assert!(controls.contains("old.set_sensitive(false)"));
            assert!(controls.contains(
                "revision.is_none() || sequence.revision != revision || sequence.is_running()"
            ));
            assert!(controls.contains("let weak = Rc::downgrade(self)"));
            assert!(runtime.contains("active && !paused"));
            assert!(runtime.contains("demo.filter(|_| !paused).map(|frame| frame.next_wake)"));
            assert!(runtime.contains("frame_index(motion, animation_time)"));
            assert!(runtime.contains("preview_explanation(pose, greeting.is_some())"));
            assert!(runtime.contains("Example: {explanation}"));
        }

        #[test]
        fn cancelling_demo_restores_manual_pose_without_spending_hello_cooldown() {
            let manual = PreviewPose::Curious;
            let mut sequence = PreviewSequence::default();
            let mut interaction = GentleInteraction::default();
            assert!(interaction.request(Duration::ZERO, manual.context()));
            interaction.cancel();
            sequence.start(Duration::from_secs(1));
            assert_eq!(
                sequence.sample(Duration::from_secs(3)).unwrap().pose,
                PreviewPose::Working
            );
            sequence.stop();
            let restored = sequence
                .sample(Duration::from_secs(3))
                .map_or(manual, |frame| frame.pose);
            assert_eq!(restored, manual);
            assert_eq!(sequence.sample(Duration::from_secs(4)), None);
            assert!(!interaction.request(Duration::from_secs(7), manual.context()));
            assert!(interaction.request(Duration::from_secs(8), manual.context()));
        }

        #[test]
        fn demo_deadlines_share_the_existing_wake_and_end_in_still_modes() {
            for motion in [
                OrganismMotion::Full,
                OrganismMotion::Calm,
                OrganismMotion::Static,
            ] {
                let mut sequence = PreviewSequence::default();
                sequence.start(Duration::ZERO);
                let demo = sequence.sample(Duration::ZERO);
                let wake = next_wake(true, motion, Duration::ZERO, None, None)
                    .into_iter()
                    .chain(demo.map(|frame| frame.next_wake))
                    .min();
                assert_eq!(
                    wake,
                    Some(if motion == OrganismMotion::Full {
                        FRAME_INTERVAL
                    } else {
                        DEMO_STEP
                    })
                );
                assert_eq!(sequence.sample(Duration::from_secs(10)), None);
                if motion != OrganismMotion::Full {
                    assert_eq!(
                        next_wake(true, motion, Duration::from_secs(10), None, None),
                        None
                    );
                }
            }
        }

        #[test]
        fn demo_controls_are_preview_only_and_cancel_at_presentation_boundaries() {
            let source = include_str!("dialogs.rs");
            let production = source.split_once("#[cfg(test)]").unwrap().0;
            let click = production
                .split_once("button.connect_clicked(move |_| {")
                .unwrap()
                .1
                .split_once("controls.append(&button)")
                .unwrap()
                .0;
            assert!(click.contains("if !preview.is_active()"));
            assert!(!click.contains(".request("));
            assert!(!click.contains("last_hello.set"));
            assert!(
                click.contains("revision,")
                    && click.contains("action,")
                    && click.contains("preview.epoch.elapsed()")
            );
            assert!(production.contains(
                "revision.is_none() || sequence.revision != revision || sequence.is_running()"
            ));
            assert!(production.contains("let manual_pose = self.pose();"));
            assert!(production.contains("Demo {}/5: {} · example{}"));
            assert!(production.contains("demo.filter(|_| !paused).map(|frame| frame.next_wake)"));
            assert!(production.contains("self.sequence.borrow_mut().stop();"));
            assert!(!production.contains("pose_row.set_selected"));
        }

        #[test]
        fn interaction_help_matches_live_timing_and_settings_binding() {
            assert_eq!(GentleInteraction::HOLD, Duration::from_secs(2));
            assert_eq!(GentleInteraction::COOLDOWN, Duration::from_secs(8));
            let runtime = include_str!("organism.rs");
            assert_eq!(
                jterm_core::organism_live::LiveAttention::<u64>::DWELL,
                Duration::from_millis(600)
            );
            let arm = runtime
                .split_once("    fn arm_pointer_candidate(")
                .unwrap()
                .1
                .split_once("    fn pointer_candidate_fired(")
                .unwrap()
                .0;
            let compact: String = arm.chars().filter(|ch| !ch.is_whitespace()).collect();
            assert!(compact.contains(
                "candidate.deadline.saturating_sub(runtime.presence.attention_epoch.elapsed())"
            ));
            assert!(compact.contains(".max(Duration::from_millis(1))"));
            assert!(compact.contains("timeout_add_local_once(delay,"));
            assert!(runtime.contains("LiveAttentionEvent::CandidateDue { ticket }"));
            assert!(INTERACTION_HINT.contains("600 ms"));
            assert!(INTERACTION_HINT.contains("about 2 seconds"));
            assert!(INTERACTION_HINT.contains("at least 8 seconds"));
            assert!(INTERACTION_HINT.contains("without live hover greetings"));
            let source = include_str!("dialogs.rs");
            let row = source
                .rsplit_once("let ascii_organism_row =")
                .unwrap()
                .1
                .split_once(".build();")
                .unwrap()
                .0;
            assert!(row.contains(".tooltip_text(organism_preview::INTERACTION_HINT)"));
        }

        #[test]
        fn inactive_preview_has_no_wakes_and_cannot_replay_a_greeting() {
            for visible in [false, true] {
                for mapped in [false, true] {
                    for host in [None, Some(false), Some(true)] {
                        let active = presentation_active(visible, mapped, host);
                        assert_eq!(active, visible && mapped && host == Some(true));
                        if !active {
                            for motion in [
                                OrganismMotion::Full,
                                OrganismMotion::Calm,
                                OrganismMotion::Static,
                            ] {
                                assert_eq!(
                                    next_wake(
                                        active,
                                        motion,
                                        Duration::ZERO,
                                        Some(Duration::ZERO),
                                        Some(Duration::ZERO),
                                    ),
                                    None
                                );
                            }
                        }
                    }
                }
            }
            let mut interaction = GentleInteraction::default();
            let context = PreviewPose::Calm.context();
            assert!(interaction.request(Duration::ZERO, context));
            interaction.cancel();
            assert_eq!(interaction.apply(Duration::from_secs(1), context), context);
            assert!(!interaction.request(Duration::from_secs(1), context));
            assert!(interaction.request(GentleInteraction::COOLDOWN, context));
        }

        #[test]
        fn preview_focus_gates_existing_wakes_and_retires_host_handlers() {
            let source = include_str!("dialogs.rs");
            let runtime = source
                .split_once("impl Preview {")
                .unwrap()
                .1
                .split_once("#[cfg(test)]")
                .unwrap()
                .0;
            assert!(runtime.contains("group.root().and_downcast::<gtk::Window>()"));
            assert!(runtime.contains("host.connect_is_active_notify"));
            assert!(runtime.contains("group.connect_root_notify"));
            assert!(runtime.contains("if !preview.is_active()"));
            assert!(runtime
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains("active && can_greet(pose)"));
            assert!(runtime.contains("let active = self.is_active();"));
            let drop = runtime.split_once("impl Drop for Preview").unwrap().1;
            assert!(drop.contains("self.disconnect_host();"));
            assert!(runtime.contains("host.disconnect(handler);"));
        }

        #[test]
        fn motion_description_matches_automatic_and_explicit_resolution() {
            assert_eq!(
                motion_description(0, Some(true)),
                "Automatic (Full): follows desktop animations."
            );
            assert_eq!(
                motion_description(0, Some(false)),
                "Automatic (Calm): desktop animations are disabled."
            );
            assert_eq!(
                motion_description(0, None),
                "Automatic (Full): desktop preference unavailable."
            );
            for selected in 1..=3 {
                assert_eq!(
                    motion_description(selected, Some(true)),
                    motion_description(selected, Some(false))
                );
                assert_eq!(
                    motion_description(selected, None),
                    motion_description(selected, Some(true))
                );
            }
            assert_eq!(
                motion_description(3, Some(true)),
                "Static: inline cards only; no live hover greetings."
            );
            assert_eq!(
                motion_description(u32::MAX, Some(false)),
                motion_description(0, Some(false))
            );
        }

        #[test]
        fn existing_preview_refresh_updates_the_motion_description() {
            let source = include_str!("dialogs.rs");
            let refresh = source
                .split_once("fn refresh(self: &Rc<Self>) {")
                .unwrap()
                .1
                .split_once("impl Drop for Preview")
                .unwrap()
                .0;
            assert!(refresh.contains(
                "motion_for_selection(motion_row.selected(), animations.unwrap_or(true))"
            ));
            assert!(refresh.contains("motion_description(motion_row.selected(), animations)"));
            assert!(refresh.contains("motion_row.set_subtitle(description)"));
        }

        #[test]
        fn automatic_respects_reduced_motion_and_explicit_choices_win() {
            assert_eq!(motion_for_selection(0, false), OrganismMotion::Calm);
            assert_eq!(motion_for_selection(0, true), OrganismMotion::Full);
            assert_eq!(motion_for_selection(1, false), OrganismMotion::Full);
            assert_eq!(motion_for_selection(2, true), OrganismMotion::Calm);
            assert_eq!(motion_for_selection(3, true), OrganismMotion::Static);
        }

        #[test]
        fn still_modes_never_advance_frames_or_keep_an_idle_timer() {
            for motion in [OrganismMotion::Calm, OrganismMotion::Static] {
                assert_eq!(frame_index(motion, Duration::from_secs(9)), 0);
                assert_eq!(next_wake(true, motion, Duration::ZERO, None, None), None);
            }
            assert_eq!(
                frame_index(OrganismMotion::Full, Duration::from_secs(1)),
                10
            );
        }

        #[test]
        fn greeting_expiry_and_cooldown_are_bounded_even_in_static_mode() {
            let start = Duration::ZERO;
            let motion = OrganismMotion::Static;
            assert_eq!(
                next_wake(true, motion, start, Some(start), Some(start)),
                Some(GentleInteraction::HOLD)
            );
            assert_eq!(
                next_wake(
                    true,
                    motion,
                    GentleInteraction::HOLD,
                    Some(start),
                    Some(start)
                ),
                Some(GentleInteraction::COOLDOWN - GentleInteraction::HOLD)
            );
            assert_eq!(
                next_wake(
                    true,
                    motion,
                    GentleInteraction::COOLDOWN,
                    Some(start),
                    Some(start)
                ),
                None
            );
        }

        #[test]
        fn hiding_cancels_every_kind_of_preview_wake() {
            for motion in [
                OrganismMotion::Full,
                OrganismMotion::Calm,
                OrganismMotion::Static,
            ] {
                assert_eq!(
                    next_wake(
                        false,
                        motion,
                        Duration::ZERO,
                        Some(Duration::ZERO),
                        Some(Duration::ZERO)
                    ),
                    None
                );
            }
        }

        #[test]
        fn work_previews_do_not_offer_a_greeting_and_invalid_selection_is_safe() {
            assert_eq!(selected_pose(u32::MAX), PreviewPose::Calm);
            for (index, pose) in PreviewPose::ALL.into_iter().enumerate() {
                assert_eq!(selected_pose(index as u32), pose);
                let mut interaction = GentleInteraction::default();
                assert_eq!(
                    can_greet(pose),
                    interaction.request(Duration::ZERO, pose.context())
                );
            }
        }
    }
}

/// Rebuilds the Remote Hosts rows from the config after it changes. Held in a
/// cell because the handlers that need to call it (delete confirmations, the
/// add/edit dialog) are created by the closure that does the rebuilding.
type RemoteHostsRefresh = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type CrossBlockScheduleRebuild = Rc<dyn Fn(bool)>;
type CrossBlockScheduleRebuildSlot = Rc<RefCell<Option<std::rc::Weak<dyn Fn(bool)>>>>;

/// Which saved host the host dialog is about to overwrite: its index, plus the
/// name it had when the dialog opened. The name is what makes the index safe to
/// act on — the file can be reloaded behind an open dialog, and writing back to
/// a stale index would silently edit a different host.
type RemoteHostEditTarget = (usize, String);

const REMOTE_HOSTS_CHANGED: &str = "Remote hosts changed; close and reopen this dialog.";

/// Commit only against the host list the dialog displayed. A stale edit must
/// neither overwrite a replacement profile nor resurrect a removed profile.
fn apply_remote_host_edit<T: PartialEq>(
    hosts: &mut Vec<T>,
    expected: &[T],
    target: Option<usize>,
    new_host: T,
) -> Result<(), &'static str> {
    if hosts.as_slice() != expected {
        return Err(REMOTE_HOSTS_CHANGED);
    }
    match target {
        Some(index) => {
            *hosts.get_mut(index).ok_or(REMOTE_HOSTS_CHANGED)? = new_host;
        }
        None => hosts.push(new_host),
    }
    Ok(())
}

/// A destructive confirmation belongs to one complete profile snapshot, not
/// its old index or display name. Reordering is safe; ambiguity is not.
fn remove_remote_host_snapshot<T: PartialEq>(hosts: &mut Vec<T>, expected: &T) -> bool {
    let mut matches = hosts
        .iter()
        .enumerate()
        .filter_map(|(index, host)| (host == expected).then_some(index));
    let Some(index) = matches.next() else {
        return false;
    };
    if matches.next().is_some() {
        return false;
    }
    hosts.remove(index);
    true
}

const CROSS_BLOCK_SEARCH_LIMIT: usize = 500;
const CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES: usize = 8 * 1024;
const CROSS_BLOCK_SEARCH_DEBOUNCE: Duration = Duration::from_millis(120);
const CROSS_BLOCK_SEARCH_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const CROSS_BLOCK_SEARCH_PAGE_STEP: usize = 10;
const CROSS_BLOCK_SEARCH_CONTROLS_MARGIN: i32 = 12;
const CROSS_BLOCK_SEARCH_CONTROL_SPACING: i32 = 6;
/// A ListBox owns one widget tree per row; unlike ListView it does not recycle
/// off-screen rows. Keep this palette intentionally small until it moves to a
/// virtualized model, regardless of the much larger on-disk retention limit.
const HISTORY_PALETTE_ROW_LIMIT: usize = 500;
/// The standalone workflow overlay uses the same drawn-row/navigation cap as
/// ember and frost. Forge keeps command-template search enabled because that
/// is its established recall behaviour; the policy is explicit rather than
/// an uncapped `ListBox` built from every on-disk entry.
const WORKFLOW_PALETTE_POLICY: crate::workflows::PickerPolicy =
    crate::workflows::PickerPolicy::new(15, true);
const WORKFLOW_PALETTE_LABEL_BYTES: usize = 256;
const WORKFLOW_PALETTE_PREVIEW_BYTES: usize = 4 * 1024;

fn replace_workflow_picker_library(
    picker: &mut crate::workflows::WorkflowPicker,
    workflows: &[crate::workflows::Workflow],
    query: &str,
    selected: Option<usize>,
) -> usize {
    let path = selected
        .and_then(|index| picker.workflow_at_filtered(index))
        .and_then(|workflow| workflow.source_path.clone());
    let mut next =
        crate::workflows::WorkflowPicker::new(workflows.to_vec(), WORKFLOW_PALETTE_POLICY);
    next.set_query(query);
    let selected = path
        .and_then(|path| {
            next.filtered()
                .iter()
                .position(|workflow| workflow.source_path.as_ref() == Some(&path))
        })
        .unwrap_or(0);
    *picker = next;
    selected
}

fn scroll_dialog_row_into_view(list: &ListBox, row: &gtk4::ListBoxRow) {
    let Some(scroll) = list
        .ancestor(ScrolledWindow::static_type())
        .and_then(|w| w.downcast::<ScrolledWindow>().ok())
    else {
        return;
    };
    let Some(bounds) = row.compute_bounds(list) else {
        return;
    };
    let adj = scroll.vadjustment();
    let top = f64::from(bounds.y());
    let bottom = f64::from(bounds.y() + bounds.height());
    let view_top = adj.value();
    let view_bottom = view_top + adj.page_size();
    if top < view_top {
        adj.set_value(top);
    } else if bottom > view_bottom {
        adj.set_value((bottom - adj.page_size()).max(adj.lower()));
    }
}

pub(super) fn reveal_dialog_selection(list: &ListBox, row: &gtk4::ListBoxRow) {
    scroll_dialog_row_into_view(list, row);

    // GTK ticks run before layout. After filtering, one complete frame
    // gives the selected row its new position without shifting entry focus.
    let selected = row.downgrade();
    let after_first_layout = Cell::new(false);
    list.add_tick_callback(move |list, _| {
        let Some(row) = selected
            .upgrade()
            .filter(|row| row.is_visible() && list.selected_row().as_ref() == Some(row))
        else {
            return glib::ControlFlow::Break;
        };
        if !after_first_layout.replace(true) {
            return glib::ControlFlow::Continue;
        }
        scroll_dialog_row_into_view(list, &row);
        glib::ControlFlow::Break
    });
}

fn substitute_preview_placeholders(template: &str, bindings: &[(&str, &str)]) -> String {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(rel_end) = template[i + 2..].find("}}") {
                    let end = i + 2 + rel_end;
                    let name = template[i + 2..end].trim();
                    if let Some((_, value)) = bindings.iter().find(|(key, _)| *key == name) {
                        out.push_str(value);
                        i = end + 2;
                        continue;
                    }
                    out.push_str(&template[i..end + 2]);
                    i = end + 2;
                    continue;
                }
            } else if let Some(rel_end) = template[i + 1..].find('}') {
                let end = i + 1 + rel_end;
                let name = template[i + 1..end].trim();
                if let Some((_, value)) = bindings.iter().find(|(key, _)| *key == name) {
                    out.push_str(value);
                    i = end + 1;
                    continue;
                }
                out.push_str(&template[i..=end]);
                i = end + 1;
                continue;
            }
        }
        let ch = template[i..].chars().next().expect("UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn workflow_live_preview(form: &crate::workflows::ArgsForm) -> String {
    if let Ok(rendered) = form.render() {
        return jterm_core::review_input::safe_inline_display(&rendered, 4 * 1024);
    }
    let bindings: Vec<(&str, &str)> = form
        .args()
        .iter()
        .enumerate()
        .filter(|(index, _)| form.is_set(*index))
        .map(|(index, arg)| (arg.name.as_str(), form.value(index)))
        .collect();
    let preview = substitute_preview_placeholders(&form.workflow().command, &bindings);
    jterm_core::review_input::safe_inline_display(&preview, 4 * 1024)
}

fn render_workflow_palette_rows(list: &ListBox, workflows: &[crate::workflows::Workflow]) {
    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
    for workflow in workflows {
        let title = jterm_core::review_input::safe_inline_display(
            &workflow.name,
            WORKFLOW_PALETTE_LABEL_BYTES,
        );
        let subtitle = if workflow.description.is_empty() {
            &workflow.command
        } else {
            &workflow.description
        };
        let subtitle =
            jterm_core::review_input::safe_inline_display(subtitle, WORKFLOW_PALETTE_PREVIEW_BYTES);
        let row = adw::ActionRow::builder()
            .title(&title)
            .subtitle(&subtitle)
            .use_markup(false)
            .activatable(true)
            .build();
        if !workflow.args.is_empty() {
            let args_badge = Label::new(Some(&format!(
                "{} {}",
                workflow.args.len(),
                if workflow.args.len() == 1 {
                    "arg"
                } else {
                    "args"
                }
            )));
            args_badge.set_valign(gtk4::Align::Center);
            args_badge.add_css_class("dialog-badge");
            row.add_suffix(&args_badge);
        }
        if let Some(tag) = workflow.tags.first() {
            let tag_text =
                jterm_core::review_input::safe_inline_display(tag, WORKFLOW_PALETTE_LABEL_BYTES);
            let tag_badge = Label::new(Some(&tag_text));
            tag_badge.set_valign(gtk4::Align::Center);
            tag_badge.add_css_class("palette-shortcut");
            row.add_suffix(&tag_badge);
        }
        list.append(&row);
    }
    if let Some(first_row) = list.row_at_index(0) {
        list.select_row(Some(&first_row));
    }
}

/// `AdwPreferencesGroup:title` is rendered as Pango markup. Escape every
/// caller-provided title so ordinary characters such as `&` stay visible and
/// cannot make GTK reject the label as malformed markup.
fn preferences_group_title(title: &str) -> glib::GString {
    glib::markup_escape_text(title)
}

fn remote_picker_guard(safe_mode: bool, host_count: usize) -> Result<(), &'static str> {
    if safe_mode {
        Err("Remote connections are disabled in safe mode.")
    } else if host_count == 0 {
        Err("No remote hosts are configured. Add one in Settings → Remote Hosts.")
    } else {
        Ok(())
    }
}

fn cross_block_search_dialog_title() -> &'static str {
    "Search Blocks"
}

fn cross_block_search_idle_status() -> &'static str {
    "Browse blocks or type to search. F5 refreshes; Ctrl+Shift+B bookmarks; Shift+Enter jumps and advances."
}

fn cross_block_search_pending_status() -> &'static str {
    "Searching blocks…"
}

fn cross_block_search_refresh_status() -> &'static str {
    "Refreshing blocks…"
}

fn cross_block_bookmarked_empty_status(
    reason: crate::block_view::BookmarkedSearchEmptyReason,
) -> &'static str {
    use crate::block_view::BookmarkedSearchEmptyReason as Reason;
    match reason {
        Reason::NoRetainedBookmarks => "No bookmarked blocks in retained history.",
        Reason::MetadataMismatch => "No bookmarked blocks match all selected filters.",
        Reason::NoRetainedTextInScope => "No bookmarked blocks with retained text in this scope.",
        Reason::QueryNoMatches => "No matches in bookmarked blocks.",
    }
}

/// Manual refresh owns only an unmodified F5. Modified function keys remain
/// available to the terminal/application below this capture controller.
fn cross_block_search_is_plain_refresh_key(key: Key, state: ModifierType) -> bool {
    key == Key::F5
        && !state.intersects(
            ModifierType::CONTROL_MASK
                | ModifierType::SHIFT_MASK
                | ModifierType::ALT_MASK
                | ModifierType::SUPER_MASK
                | ModifierType::HYPER_MASK
                | ModifierType::META_MASK,
        )
}

fn cross_block_search_is_bookmark_shortcut(key: Key, state: ModifierType) -> bool {
    matches!(key, Key::b | Key::B)
        && state.contains(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK)
        && !state.intersects(
            ModifierType::ALT_MASK
                | ModifierType::SUPER_MASK
                | ModifierType::HYPER_MASK
                | ModifierType::META_MASK,
        )
}

fn cross_block_bookmark_copy(active: bool) -> (&'static str, &'static str) {
    if active {
        ("★", "Remove bookmark from this block")
    } else {
        ("☆", "Bookmark this block for this running session")
    }
}

fn cross_block_bookmark_confirmation(active: bool) -> &'static str {
    if active {
        "Bookmarked block."
    } else {
        "Removed bookmark."
    }
}

fn cross_block_bookmark_unavailable_status() -> &'static str {
    "That block is no longer retained."
}

fn update_cross_block_bookmark_button(button: &gtk4::ToggleButton, active: bool) {
    let (label, description) = cross_block_bookmark_copy(active);
    button.set_active(active);
    button.set_label(label);
    button.set_tooltip_text(Some(description));
    // Ctrl+Shift+B targets the selected result, which can differ from the
    // suffix button that currently owns keyboard focus. Do not advertise that
    // dialog-level action as a shortcut on this specific button.
    button.update_property(&[gtk4::accessible::Property::Label(description)]);
}

fn update_cross_block_bookmark_buttons(
    buttons: &[(u64, gtk4::ToggleButton)],
    record_id: u64,
    active: bool,
) {
    for (_, button) in buttons.iter().filter(|(id, _)| *id == record_id) {
        update_cross_block_bookmark_button(button, active);
    }
}

/// CSS class for [`hit_outcome_label`]: an interrupt or a stop is neutral, as
/// on its card, and only a real failure is painted bad.
fn hit_outcome_class(exit_code: Option<i32>) -> &'static str {
    match exit_code {
        Some(code)
            if matches!(
                crate::block_view::BlockOutcome::classify_foreground(Some(code)),
                crate::block_view::BlockOutcome::Interrupted(_)
            ) =>
        {
            "block-status-interrupted"
        }
        Some(code) if code != 0 => "block-status-bad",
        _ => "block-status-ok",
    }
}

/// `exit:1 · 2.4s · …/forge` for one hit, or `None` when the record carried
/// none of the three. Uses the same badge text Block cards paint.
fn hit_outcome_label(hit: &crate::block_view::CrossBlockHit) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    match hit.exit_code {
        Some(0) => {}
        Some(code) => parts.push(crate::block_view::record_exit_badge_text(code)),
        None => {}
    }
    if let Some(duration) = hit.duration_ms {
        parts.push(crate::block_view::format_block_duration(duration));
    }
    if let Some(cwd) = hit.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
        parts.push(crate::block_view::shorten_path(cwd));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Palette widgets and bookmark state shared by the initial and continued rows.
struct CrossBlockHitRowContext<'a> {
    list_box: &'a gtk4::ListBox,
    term_view: &'a Rc<crate::block_view::TermView>,
    row_bookmark_buttons: &'a Rc<RefCell<Vec<(u64, gtk4::ToggleButton)>>>,
    status_label: &'a gtk4::Label,
    filter_entry: &'a SearchEntry,
    observed_version: &'a Rc<Cell<crate::block_view::CrossBlockSearchVersion>>,
    schedule_rebuild_slot: &'a CrossBlockScheduleRebuildSlot,
    bookmarked_toggle: &'a gtk4::ToggleButton,
}

/// Append one palette hit row, including the bookmark suffix. Shared by the
/// initial rebuild and `pending_scan_continue` idle slices so continued hits
/// stay bookmarkable (parity with anvil's append_hit_row).
fn append_cross_block_hit_row(
    context: &CrossBlockHitRowContext<'_>,
    hit: &crate::block_view::CrossBlockHit,
    jumpable: &std::collections::HashSet<(u64, bool)>,
) {
    let list_box = context.list_box;
    let term_view = context.term_view;
    let row_bookmark_buttons = context.row_bookmark_buttons;
    let status_label = context.status_label;
    let filter_entry = context.filter_entry;
    let observed_version = context.observed_version;
    let schedule_rebuild_slot = context.schedule_rebuild_slot;
    let bookmarked_toggle = context.bookmarked_toggle;
    let can_jump = jumpable.contains(&(hit.block_id, hit.is_output));
    let surface = if hit.is_output { "out" } else { "cmd" };
    let mut subtitle = format!(
        "{surface} L{}: {}",
        hit.line_no,
        glib::markup_escape_text(&hit.line_text)
    );
    if !can_jump {
        subtitle.push_str(" — location unavailable");
    }
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&hit.cmd_preview).as_str())
        .subtitle(&subtitle)
        .activatable(can_jump)
        .build();
    let bookmark_button = gtk4::ToggleButton::new();
    bookmark_button.add_css_class("flat");
    bookmark_button.set_valign(gtk4::Align::Center);
    update_cross_block_bookmark_button(
        &bookmark_button,
        term_view.is_record_bookmarked(hit.block_id),
    );
    row_bookmark_buttons
        .borrow_mut()
        .push((hit.block_id, bookmark_button.clone()));
    {
        let term_view = term_view.clone();
        let filter_entry = filter_entry.clone();
        let status_label = status_label.clone();
        let observed_version = observed_version.clone();
        let schedule_rebuild_slot = schedule_rebuild_slot.clone();
        let row_bookmark_buttons = row_bookmark_buttons.clone();
        let bookmarked_toggle = bookmarked_toggle.clone();
        let record_id = hit.block_id;
        bookmark_button.connect_clicked(move |button| {
            if let Some(active) = term_view.toggle_record_bookmark(record_id) {
                update_cross_block_bookmark_buttons(
                    &row_bookmark_buttons.borrow(),
                    record_id,
                    active,
                );
                observed_version.set(term_view.cross_block_search_version());
                if bookmarked_toggle.is_active() {
                    if let Some(schedule) = schedule_rebuild_slot
                        .borrow()
                        .as_ref()
                        .and_then(std::rc::Weak::upgrade)
                    {
                        schedule(true);
                    }
                }
                status_label.announce(
                    cross_block_bookmark_confirmation(active),
                    gtk4::AccessibleAnnouncementPriority::Medium,
                );
            } else {
                let active = term_view.is_record_bookmarked(record_id);
                update_cross_block_bookmark_buttons(
                    &row_bookmark_buttons.borrow(),
                    record_id,
                    active,
                );
                // Keep the clicked widget authoritative even if a
                // defensive stale row was not present in the index.
                update_cross_block_bookmark_button(button, active);
                let message = cross_block_bookmark_unavailable_status();
                status_label.set_text(message);
                status_label.announce(message, gtk4::AccessibleAnnouncementPriority::Medium);
            }
            filter_entry.grab_focus();
        });
    }
    row.add_suffix(&bookmark_button);
    // Outcome at a glance: telling the failing `cargo build` from the passing
    // ones should not require visiting each (parity with anvil).
    if let Some(outcome) = hit_outcome_label(hit) {
        let label = gtk4::Label::new(Some(&outcome));
        label.add_css_class(hit_outcome_class(hit.exit_code));
        label.set_valign(gtk4::Align::Center);
        row.add_suffix(&label);
    }
    list_box.append(&row);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockRefreshKeyDecision {
    Refresh,
    SuppressRepeat,
    Propagate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockBookmarkKeyDecision {
    Toggle,
    SuppressRepeat,
    Propagate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockEnterKeyRoute {
    Propagate,
    ConfirmResult,
    Other,
}

/// Only the query and a result row opt into picker-wide confirmation. This
/// allowlist makes every other focusable widget safe by default, including
/// AdwHeaderBar's implicit window Close control and controls added later.
fn cross_block_enter_key_route(key: Key, confirmation_focused: bool) -> CrossBlockEnterKeyRoute {
    if !matches!(key, Key::Return | Key::KP_Enter) {
        CrossBlockEnterKeyRoute::Other
    } else if confirmation_focused {
        CrossBlockEnterKeyRoute::ConfirmResult
    } else {
        CrossBlockEnterKeyRoute::Propagate
    }
}

fn cross_block_focus_confirms_result(
    focused: Option<&gtk4::Widget>,
    query: &gtk4::SearchEntry,
    results: &gtk4::ListBox,
) -> bool {
    let Some(focused) = focused else {
        return false;
    };
    let query = query.upcast_ref::<gtk4::Widget>();
    let results = results.upcast_ref::<gtk4::Widget>();
    focused == query
        || focused.is_ancestor(query)
        || focused == results
        || (focused.is::<gtk4::ListBoxRow>() && focused.is_ancestor(results))
}

/// Claim an action-like physical B press through release. A valid chord toggles
/// once; auto-repeat and modifier-release repeats remain consumed. Plain text B
/// remains fully repeatable in the query entry.
#[derive(Debug, Default)]
struct CrossBlockBookmarkKeyLatch {
    held: Option<(u32, bool)>,
}

impl CrossBlockBookmarkKeyLatch {
    fn press(
        &mut self,
        key: Key,
        keycode: u32,
        state: ModifierType,
    ) -> CrossBlockBookmarkKeyDecision {
        if !matches!(key, Key::b | Key::B) {
            return CrossBlockBookmarkKeyDecision::Propagate;
        }
        if let Some((held_keycode, claimed)) = self.held {
            if held_keycode == keycode {
                return if claimed {
                    CrossBlockBookmarkKeyDecision::SuppressRepeat
                } else {
                    CrossBlockBookmarkKeyDecision::Propagate
                };
            }
        }

        let exact = cross_block_search_is_bookmark_shortcut(key, state);
        // Freeze the first physical press's route. An exact action stays
        // consumed through release; ordinary/invalid text stays pass-through
        // even if its modifiers change later.
        self.held = Some((keycode, exact));
        if exact {
            CrossBlockBookmarkKeyDecision::Toggle
        } else {
            CrossBlockBookmarkKeyDecision::Propagate
        }
    }

    fn release(&mut self, keycode: u32) {
        if self.held.is_some_and(|(held, _)| held == keycode) {
            self.held = None;
        }
    }

    fn reset(&mut self) {
        self.held = None;
    }
}

/// GTK does not expose an auto-repeat flag here, so latch F5 from its first
/// press through its physical release. Every F5 press claims the latch even
/// when modified: releasing the modifier while F5 remains down must not turn a
/// propagated chord into a late manual refresh.
#[derive(Debug, Default)]
struct CrossBlockRefreshKeyLatch {
    f5_held: bool,
}

impl CrossBlockRefreshKeyLatch {
    fn press(&mut self, key: Key, state: ModifierType) -> CrossBlockRefreshKeyDecision {
        if key != Key::F5 {
            return CrossBlockRefreshKeyDecision::Propagate;
        }

        let was_held = self.f5_held;
        self.f5_held = true;
        if !cross_block_search_is_plain_refresh_key(key, state) {
            CrossBlockRefreshKeyDecision::Propagate
        } else if was_held {
            CrossBlockRefreshKeyDecision::SuppressRepeat
        } else {
            CrossBlockRefreshKeyDecision::Refresh
        }
    }

    fn release(&mut self, key: Key) {
        if key == Key::F5 {
            self.f5_held = false;
        }
    }

    fn reset(&mut self) {
        self.f5_held = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockRefreshFrameDecision {
    PaintStatus,
    Rebuild,
}

/// A manual rebuild waits across one complete frame-clock interval. The first
/// tick deliberately does no work, allowing the already-updated status label
/// to paint and be announced; the second tick may perform the synchronous
/// bounded scan without making “Refreshing blocks…” an unobservable transient.
#[derive(Debug, Default)]
struct CrossBlockRefreshFrameGate {
    status_frame_seen: bool,
}

impl CrossBlockRefreshFrameGate {
    fn tick(&mut self) -> CrossBlockRefreshFrameDecision {
        if std::mem::replace(&mut self.status_frame_seen, true) {
            CrossBlockRefreshFrameDecision::Rebuild
        } else {
            CrossBlockRefreshFrameDecision::PaintStatus
        }
    }
}

fn cross_block_search_query_error(query: &str) -> Option<&'static str> {
    (query.len() > CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES)
        .then_some("Query is too long (maximum 8 KiB).")
}

fn cross_block_search_compact_layout(
    matching_row: &gtk4::Box,
    filter_row: &gtk4::Box,
) -> ScrolledWindow {
    // Theme, font, translation and accessibility scaling all change natural
    // widget widths. Never infer reachability from guessed pixels: preserve
    // the two semantic rows and expose any excess width through a real GTK
    // horizontal adjustment; vertical overflow belongs to the result list.
    let compact_controls = gtk4::Box::new(Orientation::Vertical, 4);
    compact_controls.add_css_class("toolbar");
    compact_controls.set_margin_start(CROSS_BLOCK_SEARCH_CONTROLS_MARGIN);
    compact_controls.set_margin_end(CROSS_BLOCK_SEARCH_CONTROLS_MARGIN);
    compact_controls.set_margin_top(4);
    compact_controls.set_margin_bottom(4);
    compact_controls.append(matching_row);
    compact_controls.append(filter_row);

    let compact_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .child(&compact_controls)
        .build();
    compact_scroll.set_propagate_natural_height(true);
    compact_scroll
}

/// Keep the current dialog claimed until its own `closed` signal; callers must
/// not depend on whether `force_close` emits that signal synchronously. This
/// closes the fast close/release/open window for a second instance.
fn cross_block_search_dialog_for_close(
    dialog_ref: &RefCell<Option<adw::Dialog>>,
) -> Option<adw::Dialog> {
    dialog_ref.borrow().clone()
}

fn clear_cross_block_search_dialog_claim<T: PartialEq>(
    dialog_ref: &RefCell<Option<T>>,
    closed: &T,
) -> bool {
    let mut claimed = dialog_ref.borrow_mut();
    if claimed
        .as_ref()
        .is_some_and(|claimed_dialog| claimed_dialog == closed)
    {
        *claimed = None;
        true
    } else {
        false
    }
}

/// History filtering is case-insensitive; delayed notifications for the same
/// effective text must not reset the user's selected visible row.
fn changed_history_query(previous: &str, text: &str) -> Option<String> {
    let query = text.to_lowercase();
    (query != previous).then_some(query)
}

/// Synchronize the effective query without resetting a still-valid selection
/// when SearchEntry later emits its delayed notification for the same text.
fn refresh_workflow_picker_query(
    picker: &mut crate::workflows::WorkflowPicker,
    query: &str,
) -> bool {
    let previous_query = picker.query().to_string();
    let previous_selection = picker.selected();
    picker.set_query(query);
    if picker.query() == previous_query {
        picker.select(previous_selection);
        false
    } else {
        true
    }
}

fn workflow_dialog_closed(dialog: &adw::Dialog) -> Rc<Cell<bool>> {
    let closed = Rc::new(Cell::new(false));
    let flag = closed.clone();
    // Adwaita emits `closed` when closing starts, but retains the dialog's
    // parent during the animation. Parentage alone cannot retire callbacks.
    dialog.connect_closed(move |_| flag.set(true));
    closed
}

fn workflow_dialog_if_open(
    dialog: &glib::WeakRef<adw::Dialog>,
    closed: &Cell<bool>,
) -> Option<adw::Dialog> {
    dialog
        .upgrade()
        .filter(|dialog| !closed.get() && dialog.parent().is_some())
}

/// Retire the argument form only after the original target accepts the text.
/// Acceptance may only enqueue PTY input; it does not acknowledge later I/O.
fn finish_workflow_insertion(insert: impl FnOnce() -> bool, finish: impl FnOnce()) {
    if insert() {
        finish();
    }
}

/// Mirror a user edit into the shared workflow form, but ignore the synchronous
/// `changed` signal emitted while Reset is only bringing the widget back in
/// sync with a state already committed through `ArgsForm::clear`.
fn record_workflow_arg_entry_change(
    form: &mut crate::workflows::ArgsForm,
    index: usize,
    text: &str,
    programmatic_sync: bool,
) {
    if !programmatic_sync {
        form.set(index, text);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CrossBlockSearchMemory {
    query: String,
    options: crate::block_view::CrossBlockSearchOptions,
    scope: crate::block_view::CrossBlockSearchScope,
    failed_only: bool,
    slow_only: bool,
    background_only: bool,
    bookmarked_only: bool,
}

fn cross_block_search_memory(
    query: &str,
    options: crate::block_view::CrossBlockSearchOptions,
    scope: crate::block_view::CrossBlockSearchScope,
    failed_only: bool,
    slow_only: bool,
    background_only: bool,
    bookmarked_only: bool,
) -> CrossBlockSearchMemory {
    CrossBlockSearchMemory {
        // An invalid oversized query stays visible until close, but retaining
        // it would defeat the dialog's explicit memory bound. Reopen clean.
        query: if query.len() <= CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES {
            query.to_string()
        } else {
            String::new()
        },
        options,
        scope,
        failed_only,
        slow_only,
        background_only,
        bookmarked_only,
    }
}

fn cross_block_search_status(
    total: usize,
    selected: Option<usize>,
    scan_incomplete: bool,
) -> String {
    if total == 0 {
        if scan_incomplete {
            "No matches in the scanned prefix — history scan budget reached; narrow the scope or refine the query.".to_string()
        } else {
            "No matches.".to_string()
        }
    } else {
        let noun = if total == 1 {
            "matching line"
        } else {
            "matching lines"
        };
        let position = selected
            .filter(|index| *index < total)
            .map(|index| format!("{} of ", index + 1))
            .unwrap_or_default();
        if total == CROSS_BLOCK_SEARCH_LIMIT {
            format!("{position}{total} {noun} (capped) — refine your query.")
        } else if scan_incomplete {
            format!("{position}{total} {noun} (scan budget reached — later blocks not examined)")
        } else {
            format!("{position}{total} {noun}")
        }
    }
}

fn cross_block_search_status_for_query(
    total: usize,
    selected: Option<usize>,
    scan_incomplete: bool,
    query: &str,
) -> String {
    let status = cross_block_search_status(total, selected, scan_incomplete);
    if query.is_empty() {
        status.replace("matching line", "matching record")
    } else {
        status
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockHighlightPlan {
    NativeHighlightAttempt,
    NavigatedWithoutHighlight,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockHighlightOutcome {
    Highlighted,
    NavigatedWithoutHighlight,
    Unavailable,
}

fn cross_block_results_are_current(
    expected_query: Option<&(String, crate::block_view::CrossBlockSearchOptions)>,
    expected_lease: Option<(u64, crate::block_view::CrossBlockSearchVersion)>,
    query: &str,
    options: crate::block_view::CrossBlockSearchOptions,
    generation: u64,
    version: crate::block_view::CrossBlockSearchVersion,
) -> bool {
    expected_query.is_some_and(|(text, flags)| text == query && *flags == options)
        && expected_lease == Some((generation, version))
}

fn cross_block_highlight_plan(
    kind: crate::block_view::CrossBlockRecordKind,
) -> CrossBlockHighlightPlan {
    match kind {
        crate::block_view::CrossBlockRecordKind::NativeRecord => {
            CrossBlockHighlightPlan::NativeHighlightAttempt
        }
        crate::block_view::CrossBlockRecordKind::MetadataRecord => {
            CrossBlockHighlightPlan::NavigatedWithoutHighlight
        }
        crate::block_view::CrossBlockRecordKind::Missing => CrossBlockHighlightPlan::Unavailable,
    }
}

/// A stale lease must not invoke native highlighting, which changes PRIMARY.
fn cross_block_try_highlight(
    plan: CrossBlockHighlightPlan,
    current: bool,
    highlight: impl FnOnce() -> bool,
) -> CrossBlockHighlightOutcome {
    if !current {
        return CrossBlockHighlightOutcome::Unavailable;
    }
    match plan {
        CrossBlockHighlightPlan::NativeHighlightAttempt if highlight() => {
            CrossBlockHighlightOutcome::Highlighted
        }
        CrossBlockHighlightPlan::NavigatedWithoutHighlight => {
            CrossBlockHighlightOutcome::NavigatedWithoutHighlight
        }
        _ => CrossBlockHighlightOutcome::Unavailable,
    }
}

/// Continue slices share the first rebuild's bookmarked-empty copy so a
/// Bookmarked scan that finishes empty after idle resume does not drop to
/// generic "No matches."
fn overlay_scan_status(
    total: usize,
    selected: Option<usize>,
    scan_incomplete: bool,
    bookmarked_empty: Option<&'static str>,
    query: &str,
) -> String {
    if total == 0 && !scan_incomplete {
        if let Some(message) = bookmarked_empty {
            return message.to_string();
        }
    }
    cross_block_search_status_for_query(total, selected, scan_incomplete, query)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockSelectionMove {
    First,
    Previous,
    Next,
    PagePrevious,
    PageNext,
    Last,
}

fn cross_block_selection_index(
    current: Option<usize>,
    total: usize,
    movement: CrossBlockSelectionMove,
) -> Option<usize> {
    if total == 0 {
        return None;
    }
    let Some(current) = current.filter(|index| *index < total) else {
        return Some(match movement {
            CrossBlockSelectionMove::Previous | CrossBlockSelectionMove::Last => total - 1,
            _ => 0,
        });
    };
    Some(match movement {
        CrossBlockSelectionMove::First => 0,
        CrossBlockSelectionMove::Previous => (current + total - 1) % total,
        CrossBlockSelectionMove::Next => (current + 1) % total,
        CrossBlockSelectionMove::PagePrevious => {
            current.saturating_sub(CROSS_BLOCK_SEARCH_PAGE_STEP)
        }
        CrossBlockSelectionMove::PageNext => current
            .saturating_add(CROSS_BLOCK_SEARCH_PAGE_STEP)
            .min(total - 1),
        CrossBlockSelectionMove::Last => total - 1,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CrossBlockSelectionAnchor {
    hit: crate::block_view::CrossBlockHit,
    index: usize,
}

/// Restore an open picker's highlight after a record-version refresh. Exact
/// stable identity wins; if retention removed that row, keep the nearest
/// surviving rank instead of disorientingly jumping all the way to the top.
/// A new search intent passes no anchor and deliberately starts at row zero.
fn cross_block_refresh_selection_index(
    results: &[crate::block_view::CrossBlockHit],
    anchor: Option<&CrossBlockSelectionAnchor>,
) -> usize {
    if results.is_empty() {
        return 0;
    }
    anchor
        .and_then(|anchor| results.iter().position(|hit| hit == &anchor.hit))
        .or_else(|| anchor.map(|anchor| anchor.index.min(results.len() - 1)))
        .unwrap_or(0)
}

/// Keep keyboard selection visible while focus remains in the query entry.
fn scroll_cross_block_row_into_view(scrolled: &gtk4::ScrolledWindow, row: &impl IsA<gtk4::Widget>) {
    let Some(bounds) = row.compute_bounds(scrolled) else {
        return;
    };
    let adjustment = scrolled.vadjustment();
    let page = adjustment.page_size();
    let top = bounds.y() as f64;
    let bottom = top + bounds.height() as f64;
    let shift = if top < 0.0 {
        top
    } else if bottom > page {
        bottom - page
    } else {
        return;
    };
    let target = (adjustment.value() + shift).clamp(
        adjustment.lower(),
        (adjustment.upper() - page).max(adjustment.lower()),
    );
    adjustment.set_value(target);
}

fn cross_block_search_jump_unavailable_status() -> &'static str {
    "This result is searchable, but its exact terminal location is not available yet."
}

/// What the cross-block palette does with one activated hit. Every arm of
/// [`RecordNavigationResult`] resolves to exactly one of these: a record the
/// view could reach, or could only show a snapshot of, always closes the
/// palette after activation validation; unavailable navigation or highlighting
/// keeps it open with a status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossBlockJumpOutcome {
    Close,
    ShowSnapshot(u64),
    KeepOpen,
}

fn cross_block_jump_outcome(result: RecordNavigationResult) -> CrossBlockJumpOutcome {
    match result {
        RecordNavigationResult::Navigated => CrossBlockJumpOutcome::Close,
        RecordNavigationResult::SnapshotView { record_id } => {
            CrossBlockJumpOutcome::ShowSnapshot(record_id)
        }
        RecordNavigationResult::LocationUnavailable | RecordNavigationResult::NoMatchingRecord => {
            CrossBlockJumpOutcome::KeepOpen
        }
    }
}

fn activate_cross_block_palette_hit(
    current: bool,
    plan: CrossBlockHighlightPlan,
    has_pattern: bool,
    status: &Label,
    entry: &SearchEntry,
    navigate: impl FnOnce() -> RecordNavigationResult,
    highlight: impl FnOnce() -> bool,
) -> CrossBlockJumpOutcome {
    if !current || plan == CrossBlockHighlightPlan::Unavailable {
        status.set_text("Results changed. Refresh the search before opening this result.");
        entry.grab_focus();
        return CrossBlockJumpOutcome::KeepOpen;
    }
    let outcome = cross_block_jump_outcome(navigate());
    match outcome {
        CrossBlockJumpOutcome::Close if has_pattern => {
            if cross_block_try_highlight(plan, true, highlight)
                == CrossBlockHighlightOutcome::Unavailable
            {
                // Native false conflates no-match, unsupported and runtime errors.
                status.set_text("Highlight unavailable. Refresh the search or refine the query.");
                entry.grab_focus();
                return CrossBlockJumpOutcome::KeepOpen;
            }
        }
        CrossBlockJumpOutcome::KeepOpen => {
            status.set_text(cross_block_search_jump_unavailable_status());
            entry.grab_focus();
        }
        _ => {}
    }
    outcome
}

/// Continuous review follows a successful native navigation/highlight attempt.
/// Native success is not proof of an exact regex occurrence.
/// Snapshot-only results still open their snapshot dialog, and unavailable
/// results stay selected with their error status instead of silently moving.
fn cross_block_should_step(outcome: CrossBlockJumpOutcome, requested: bool) -> bool {
    requested && outcome == CrossBlockJumpOutcome::Close
}

fn record_snapshot_dialog_title() -> &'static str {
    "Output Snapshot"
}

fn record_snapshot_unavailable_message() -> &'static str {
    "This record's output snapshot is no longer retained."
}

/// One-line outcome header for the snapshot dialog. Identity and outcome come
/// from the parser-fed completed record, never from a terminal surface.
fn record_snapshot_status_line(view: &crate::block_view::RecordSnapshotView) -> String {
    let mut status = if view.is_background {
        "Background output".to_string()
    } else {
        match view.exit_code {
            Some(code) => format!("Exit code {code}"),
            None => "Exit code unknown (the shell reported none)".to_string(),
        }
    };
    if let Some(duration_ms) = view.duration_ms {
        status.push_str(&format!(
            " · {}",
            crate::block_view::format_block_duration(duration_ms)
        ));
    }
    status
}

fn clear_list_box(list_box: &ListBox) {
    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }
}

impl UiState {
    pub(crate) async fn confirm_close_with_processes(
        window: &adw::ApplicationWindow,
        heading: &str,
        close_label: &str,
        process_info: &str,
    ) -> bool {
        let dialog = adw::MessageDialog::builder()
            .heading(heading)
            .body(format!(
                "The following panes have running work or unverified shell activity:\n\n{}\n\nClosing will terminate them.",
                process_info
            ))
            .transient_for(window)
            .modal(true)
            .build();
        super::reference_shell::style_workspace_dialog(&dialog);

        dialog.add_response("cancel", "Cancel");
        dialog.add_response("close", close_label);
        dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        dialog.choose_future().await == "close"
    }

    pub(crate) async fn confirm_close_tab_with_process(
        window: &adw::ApplicationWindow,
        process_info: &str,
    ) -> bool {
        Self::confirm_close_with_processes(
            window,
            "Close tab with running process?",
            "Close Tab",
            process_info,
        )
        .await
    }

    pub(crate) fn toggle_sidebar(&self) {
        if super::reference_shell::toggle_navigation_drawer_if_compact(self, None) {
            return;
        }
        let visible = if self.window.has_css_class("reference-shell") {
            !self.config.borrow().sidebar_visible
        } else {
            !self.sidebar.is_visible()
        };
        self.set_sidebar_visible(visible, true);
    }

    /// Apply sidebar visibility and optionally persist the user's choice.
    pub(crate) fn set_sidebar_visible(&self, visible: bool, persist: bool) {
        self.invalidate_file_tree_remote_follow();
        self.sidebar.set_visible(visible);
        if persist {
            self.config.borrow_mut().sidebar_visible = visible;
            self.persist_config();
        }
        super::reference_shell::sync_inspector(self, false);
    }

    pub(crate) fn toggle_command_palette(&self) {
        let dialog_to_close = self.command_palette_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        let bound_actions = self.keybinding_map.borrow().all_bound_actions();
        // Include non-keyboard actions at end
        let extra_hints: &[(&str, &str)] = &[
            ("Double-click tab", "Rename tab"),
            ("Ctrl+Click link", "Open hyperlink"),
        ];

        let dialog = adw::Dialog::builder()
            .title("Command Palette")
            .content_width(480)
            .content_height(480)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let header_bar = adw::HeaderBar::new();
        let filter_entry = SearchEntry::new();
        filter_entry.set_placeholder_text(Some("Search commands..."));
        filter_entry.set_hexpand(true);

        let list_box = ListBox::new();
        list_box.set_selection_mode(gtk4::SelectionMode::Single);
        list_box.add_css_class("boxed-list");
        list_box.set_margin_start(12);
        list_box.set_margin_end(12);
        list_box.set_margin_bottom(12);

        // Store action data for filtering and execution
        let actions_data: Rc<Vec<(Option<Action>, String, String)>> = Rc::new(
            bound_actions
                .iter()
                .map(|(action, binding)| {
                    (Some(*action), action.name().to_string(), binding.clone())
                })
                .chain(
                    extra_hints
                        .iter()
                        .map(|(shortcut, desc)| (None, desc.to_string(), shortcut.to_string())),
                )
                .collect(),
        );

        for (_, description, binding) in actions_data.iter() {
            let row = adw::ActionRow::builder()
                .title(description.as_str())
                .activatable(true)
                .build();
            if !binding.is_empty() {
                let key_label = Label::new(Some(binding));
                key_label.add_css_class("dim-label");
                row.add_suffix(&key_label);
            }
            list_box.append(&row);
        }

        // Select the first row by default
        if let Some(first_row) = list_box.row_at_index(0) {
            list_box.select_row(Some(&first_row));
        }

        let scrolled = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list_box)
            .build();

        let search_box = gtk4::Box::new(Orientation::Vertical, 0);
        filter_entry.set_margin_start(12);
        filter_entry.set_margin_end(12);
        filter_entry.set_margin_top(8);
        filter_entry.set_margin_bottom(8);
        search_box.append(&filter_entry);
        search_box.append(&scrolled);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&search_box));
        dialog.set_child(Some(&toolbar_view));

        // Filter rows based on search text
        let list_box_for_filter = list_box.clone();
        let actions_data_for_filter = actions_data.clone();
        filter_entry.connect_search_changed(move |entry| {
            let query = entry.text().to_string().to_lowercase();
            let mut first_visible: Option<gtk4::ListBoxRow> = None;
            for (idx, (_, desc, binding)) in actions_data_for_filter.iter().enumerate() {
                if let Some(row) = list_box_for_filter.row_at_index(idx as i32) {
                    let visible = query.is_empty()
                        || desc.to_lowercase().contains(&query)
                        || binding.to_lowercase().contains(&query);
                    row.set_visible(visible);
                    if visible && first_visible.is_none() {
                        first_visible = Some(row);
                    }
                }
            }
            // Select first visible row
            if let Some(row) = first_visible {
                list_box_for_filter.select_row(Some(&row));
            }
        });

        // Execute action on row activation (double-click or Enter via row activate)
        let ui_for_activate = self.clone();
        let actions_data_for_activate = actions_data.clone();
        let dialog_for_activate = dialog.clone();
        list_box.connect_row_activated(move |_, row| {
            let idx = row.index() as usize;
            if let Some((Some(action), _, _)) = actions_data_for_activate.get(idx) {
                let action = *action;
                dialog_for_activate.force_close();
                ui_for_activate.execute_action(action);
            }
        });

        // Key controller: Escape to close, Enter to execute selected, up/down to navigate
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.command_palette_dialog.clone();
        let ui_for_key = self.clone();
        let list_box_for_key = list_box.clone();
        let actions_data_for_key = actions_data.clone();
        let dialog_for_key = dialog.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, state| {
            if keyval == Key::Escape
                || (matches!(keyval, Key::P | Key::p)
                    && state.contains(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK))
            {
                let dialog_to_close = dialog_ref.borrow_mut().take();
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            if matches!(keyval, Key::Return | Key::KP_Enter) {
                if let Some(row) = list_box_for_key.selected_row() {
                    let idx = row.index() as usize;
                    if let Some((Some(action), _, _)) = actions_data_for_key.get(idx) {
                        let action = *action;
                        dialog_for_key.force_close();
                        ui_for_key.execute_action(action);
                    }
                }
                return true.into();
            }
            // Up/Down arrow navigate the list while keeping focus on the search entry
            if keyval == Key::Down {
                let current = list_box_for_key
                    .selected_row()
                    .map(|r| r.index())
                    .unwrap_or(-1);
                let mut next = current + 1;
                while let Some(row) = list_box_for_key.row_at_index(next) {
                    if row.is_visible() {
                        list_box_for_key.select_row(Some(&row));
                        break;
                    }
                    next += 1;
                }
                return true.into();
            }
            if keyval == Key::Up {
                let current = list_box_for_key
                    .selected_row()
                    .map(|r| r.index())
                    .unwrap_or(0);
                let mut prev = current - 1;
                while prev >= 0 {
                    if let Some(row) = list_box_for_key.row_at_index(prev) {
                        if row.is_visible() {
                            list_box_for_key.select_row(Some(&row));
                            break;
                        }
                    }
                    prev -= 1;
                }
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        // Clear tracking when dialog is closed
        let dialog_ref = self.command_palette_dialog.clone();
        dialog.connect_closed(move |_| {
            *dialog_ref.borrow_mut() = None;
        });

        *self.command_palette_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
        filter_entry.grab_focus();
    }

    /// Fuzzy picker over `config.remote_hosts`. Enter / click connects.
    pub(crate) fn show_remote_picker(&self) {
        // Toggle: a second invocation closes an open picker.
        let dialog_to_close = self.remote_picker_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        // Validate borrowed runtime objects before cloning or deriving any UI
        // text. Row activation owns that same validated clone, so filtering an
        // invalid draft cannot redirect it to another configured host.
        let hosts: Rc<Vec<crate::config::RemoteHost>> = Rc::new(
            self.config
                .borrow()
                .remote_hosts
                .iter()
                .take(crate::config::MAX_REMOTE_HOSTS)
                .filter(|host| crate::config::validate_remote_host(host).is_ok())
                .cloned()
                .collect(),
        );
        if let Err(message) =
            remote_picker_guard(std::env::var_os("FORGE_SAFE_MODE").is_some(), hosts.len())
        {
            log::warn!("[remote] {message}");
            self.toast_overlay.add_toast(adw::Toast::new(message));
            return;
        }

        let dialog = adw::Dialog::builder()
            .title("Connect to Remote Host")
            .content_width(480)
            .content_height(480)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let header_bar = adw::HeaderBar::new();
        let filter_entry = SearchEntry::new();
        filter_entry.set_placeholder_text(Some("Search hosts..."));
        filter_entry.set_hexpand(true);

        let list_box = ListBox::new();
        list_box.set_selection_mode(gtk4::SelectionMode::Single);
        list_box.add_css_class("boxed-list");
        list_box.set_margin_start(12);
        list_box.set_margin_end(12);
        list_box.set_margin_bottom(12);

        // Searchable haystack per row: "name user@host".
        let haystacks: Rc<Vec<String>> = Rc::new(
            hosts
                .iter()
                .map(|h| {
                    let target = match &h.user {
                        Some(u) => format!("{u}@{}", h.host),
                        None => h.host.clone(),
                    };
                    format!("{} {}", h.name, target).to_lowercase()
                })
                .collect(),
        );

        for h in hosts.iter() {
            let target = match &h.user {
                Some(u) => format!("{u}@{}", h.host),
                None => h.host.clone(),
            };
            let name = jterm_core::review_input::safe_inline_display(&h.name, 256);
            let target = jterm_core::review_input::safe_inline_display(&target, 512);
            let row = adw::ActionRow::builder()
                .title(name.as_str())
                .subtitle(target.as_str())
                .use_markup(false)
                .activatable(true)
                .build();
            let transport = if h.docker { "Docker" } else { "SSH" };
            let badge_text = match h.deploy {
                jterm_core::jsh_remote::Deploy::Off => transport.to_string(),
                jterm_core::jsh_remote::Deploy::Persist => format!("{transport} · persist"),
                jterm_core::jsh_remote::Deploy::Incognito => format!("{transport} · incognito"),
            };
            let badge = Label::new(Some(&badge_text));
            badge.set_valign(gtk4::Align::Center);
            badge.add_css_class("dialog-badge");
            if h.docker {
                badge.add_css_class("dialog-badge-docker");
            }
            row.add_suffix(&badge);
            list_box.append(&row);
        }
        if let Some(first_row) = list_box.row_at_index(0) {
            list_box.select_row(Some(&first_row));
        }

        let empty_state = Label::new(Some("No matching remote hosts"));
        empty_state.set_visible(false);
        empty_state.set_halign(gtk4::Align::Center);
        empty_state.set_valign(gtk4::Align::Center);
        empty_state.set_vexpand(true);
        empty_state.set_wrap(true);
        empty_state.add_css_class("dim-label");
        empty_state.add_css_class("dialog-empty-state");

        let scrolled = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list_box)
            .build();

        let footer = gtk4::Box::new(Orientation::Horizontal, 10);
        footer.add_css_class("dialog-footer-hints");
        let nav_hint = Label::new(Some("↑↓ Navigate  ·  ↵ Connect  ·  Esc Close"));
        nav_hint.set_hexpand(true);
        nav_hint.set_xalign(0.0);
        let count_label = Label::new(Some(&match hosts.len() {
            1 => "1 host".to_string(),
            n => format!("{n} hosts"),
        }));
        count_label.set_xalign(1.0);
        count_label.add_css_class("dialog-count");
        footer.append(&nav_hint);
        footer.append(&count_label);

        let search_box = gtk4::Box::new(Orientation::Vertical, 0);
        filter_entry.set_margin_start(12);
        filter_entry.set_margin_end(12);
        filter_entry.set_margin_top(8);
        filter_entry.set_margin_bottom(8);
        search_box.append(&filter_entry);
        search_box.append(&empty_state);
        search_box.append(&scrolled);
        search_box.append(&footer);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&search_box));
        dialog.set_child(Some(&toolbar_view));

        // Substring filter over the haystack.
        let list_box_for_filter = list_box.downgrade();
        let haystacks_for_filter = haystacks.clone();
        let empty_for_filter = empty_state.downgrade();
        let scrolled_for_filter = scrolled.downgrade();
        let count_for_filter = count_label.downgrade();
        let rendered_query = RefCell::new(String::new());
        let refresh = Rc::new(move |query: &str| {
            let query = query.to_lowercase();
            if *rendered_query.borrow() == query {
                return;
            }
            let Some(list_box_for_filter) = list_box_for_filter.upgrade() else {
                return;
            };
            let mut first_visible: Option<gtk4::ListBoxRow> = None;
            let mut visible_count = 0usize;
            for (idx, hay) in haystacks_for_filter.iter().enumerate() {
                if let Some(row) = list_box_for_filter.row_at_index(idx as i32) {
                    let visible = query.is_empty() || hay.contains(&query);
                    row.set_visible(visible);
                    if visible {
                        visible_count += 1;
                        if first_visible.is_none() {
                            first_visible = Some(row);
                        }
                    }
                }
            }
            *rendered_query.borrow_mut() = query;
            if let Some(label) = empty_for_filter.upgrade() {
                label.set_visible(visible_count == 0);
            }
            if let Some(scroll) = scrolled_for_filter.upgrade() {
                scroll.set_visible(visible_count > 0);
            }
            if let Some(label) = count_for_filter.upgrade() {
                label.set_text(&match visible_count {
                    0 => "0 hosts".to_string(),
                    1 => "1 host".to_string(),
                    n => format!("{n} hosts"),
                });
            }
            if let Some(row) = first_visible {
                list_box_for_filter.select_row(Some(&row));
                reveal_dialog_selection(&list_box_for_filter, &row);
            } else {
                // An empty query result has no connection target.
                list_box_for_filter.unselect_all();
            }
        });
        {
            let refresh = refresh.clone();
            filter_entry.connect_search_changed(move |entry| refresh(&entry.text()));
        }

        let connect = {
            let ui = self.clone();
            let hosts = hosts.clone();
            move |idx: usize| {
                if let Some(host) = hosts.get(idx) {
                    ui.connect_remote(host);
                }
            }
        };

        {
            let connect = connect.clone();
            let dialog = dialog.downgrade();
            let filter = filter_entry.downgrade();
            let refresh = refresh.clone();
            list_box.connect_row_activated(move |_, row| {
                let (Some(dialog), Some(filter)) = (dialog.upgrade(), filter.upgrade()) else {
                    return;
                };
                refresh(&filter.text());
                if row.is_visible() {
                    let idx = row.index() as usize;
                    dialog.force_close();
                    connect(idx);
                }
            });
        }

        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.remote_picker_dialog.clone();
        let list_box_for_key = list_box.clone();
        let dialog_for_key = dialog.downgrade();
        let filter_for_key = filter_entry.clone();
        let connect_for_key = connect.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, state| {
            let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
                && !state.intersects(
                    ModifierType::SHIFT_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK,
                );
            if keyval == Key::Escape {
                let dialog_to_close = dialog_ref.borrow_mut().take();
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            if matches!(keyval, Key::Return | Key::KP_Enter) {
                refresh(&filter_for_key.text());
                if let (Some(dialog), Some(row)) = (
                    dialog_for_key.upgrade(),
                    list_box_for_key
                        .selected_row()
                        .filter(|row| row.is_visible()),
                ) {
                    let idx = row.index() as usize;
                    dialog.force_close();
                    connect_for_key(idx);
                }
                return true.into();
            }
            let step_delta = match keyval {
                Key::Down => Some(1i32),
                Key::Up => Some(-1),
                Key::Page_Down => Some(8),
                Key::Page_Up => Some(-8),
                Key::n | Key::N if ctrl_only => Some(1),
                Key::p | Key::P if ctrl_only => Some(-1),
                Key::Home if ctrl_only => Some(i32::MIN),
                Key::End if ctrl_only => Some(i32::MAX),
                _ => None,
            };
            if let Some(delta) = step_delta {
                refresh(&filter_for_key.text());
                let mut visible_rows = Vec::new();
                let mut index = 0i32;
                while let Some(row) = list_box_for_key.row_at_index(index) {
                    if row.is_visible() {
                        visible_rows.push(row);
                    }
                    index += 1;
                }
                if !visible_rows.is_empty() {
                    let current_pos = list_box_for_key
                        .selected_row()
                        .and_then(|sel| visible_rows.iter().position(|r| r == &sel))
                        .unwrap_or(0) as i32;
                    let next_pos = current_pos
                        .saturating_add(delta)
                        .clamp(0, (visible_rows.len() as i32) - 1)
                        as usize;
                    let target = &visible_rows[next_pos];
                    list_box_for_key.select_row(Some(target));
                    reveal_dialog_selection(&list_box_for_key, target);
                }
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        let dialog_ref = self.remote_picker_dialog.clone();
        dialog.connect_closed(move |_| {
            *dialog_ref.borrow_mut() = None;
        });

        *self.remote_picker_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
        filter_entry.grab_focus();
    }

    /// Palette over the active Block tab plus the lightweight cross-session
    /// history index. Enter inserts into either backend without auto-running.
    pub(crate) fn show_history_palette(&self) {
        let dialog_to_close = self.history_palette_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        let Some(pane) = self.current_pane_leaf() else {
            log::debug!("[history] no active terminal pane");
            return;
        };
        let mut history = pane
            .block_view()
            // Probe one extra entry so the status line can say that the
            // widget-backed view reached its display budget. The clone itself
            // is bounded before leaving TermView.
            .map(|view| view.command_history_bounded(HISTORY_PALETTE_ROW_LIMIT + 1))
            .unwrap_or_default();
        let mut display_limited = history.len() > HISTORY_PALETTE_ROW_LIMIT;
        let mut history_read_failed = false;
        history.truncate(HISTORY_PALETTE_ROW_LIMIT);
        let mut seen: std::collections::HashSet<String> = history.iter().cloned().collect();
        {
            let config = self.config.borrow();
            if config.command_history_enabled {
                if let Some(path) = config.command_history_path.as_deref() {
                    let configured_limit = config.command_history_max_entries as usize;
                    let read_limit = configured_limit.min(HISTORY_PALETTE_ROW_LIMIT + 1);
                    match jterm_core::command_history::read_recent_with_status(
                        std::path::Path::new(path),
                        read_limit,
                    ) {
                        Ok(recent) => {
                            display_limited |= recent.tail_truncated;
                            let records = recent.records;
                            if records.len() == read_limit && configured_limit > read_limit {
                                display_limited = true;
                            }
                            for record in records {
                                if !seen.insert(record.command.clone()) {
                                    continue;
                                }
                                if history.len() == HISTORY_PALETTE_ROW_LIMIT {
                                    display_limited = true;
                                    break;
                                }
                                history.push(record.command);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            // A fresh installation has no history file yet.
                            // That is an empty state, not a storage failure.
                        }
                        Err(error) => {
                            history_read_failed = true;
                            let error = jterm_core::review_input::safe_inline_display(
                                &error.to_string(),
                                512,
                            );
                            let toast = adw::Toast::new(&format!(
                                "Command history could not be read: {error}"
                            ));
                            toast.set_timeout(8);
                            self.toast_overlay.add_toast(toast);
                        }
                    }
                }
            }
        }
        let history: Rc<Vec<String>> = Rc::new(history);
        if history.is_empty() {
            log::debug!("[history] no finished commands to show");
            if !history_read_failed {
                let message = if display_limited {
                    "No readable commands in the recent 4 MiB history window."
                } else {
                    "No command history yet."
                };
                let toast = adw::Toast::new(message);
                toast.set_timeout(4);
                self.toast_overlay.add_toast(toast);
            }
            return;
        }

        let dialog = adw::Dialog::builder()
            .title("Command History")
            .content_width(560)
            .content_height(480)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let header_bar = adw::HeaderBar::new();
        let filter_entry = SearchEntry::new();
        filter_entry.set_placeholder_text(Some("Filter history…"));
        filter_entry
            .update_property(&[gtk4::accessible::Property::Label("Filter command history")]);
        filter_entry.set_hexpand(true);

        let initial_status = if display_limited {
            format!("Showing the {HISTORY_PALETTE_ROW_LIMIT} most recent commands (display limit).")
        } else {
            format!("{} recent commands", history.len())
        };
        let status_label = Label::new(Some(&initial_status));
        status_label.add_css_class("dim-label");
        status_label.set_accessible_role(gtk4::AccessibleRole::Status);
        status_label.set_xalign(0.0);
        status_label.set_margin_start(12);
        status_label.set_margin_end(12);
        status_label.set_margin_bottom(6);

        let list_box = ListBox::new();
        list_box.set_selection_mode(gtk4::SelectionMode::Single);
        list_box.add_css_class("boxed-list");
        list_box.set_margin_start(12);
        list_box.set_margin_end(12);
        list_box.set_margin_bottom(12);

        // Lowercase haystack mirrors the displayed list for substring filter.
        let haystacks: Rc<Vec<String>> =
            Rc::new(history.iter().map(|c| c.to_lowercase()).collect());

        for cmd in history.iter() {
            // Long commands wrap inside the row; keep the first line as the
            // title so the palette stays scannable.
            let first_line = cmd.lines().next().unwrap_or(cmd);
            let row = adw::ActionRow::builder()
                .title(first_line)
                .use_markup(false)
                .activatable(true)
                .build();
            row.add_css_class("history-command-row");
            list_box.append(&row);
        }
        if let Some(first_row) = list_box.row_at_index(0) {
            list_box.select_row(Some(&first_row));
        }

        let empty_state = Label::new(Some("No matching commands"));
        empty_state.set_visible(false);
        empty_state.set_halign(gtk4::Align::Center);
        empty_state.set_valign(gtk4::Align::Center);
        empty_state.set_vexpand(true);
        empty_state.set_wrap(true);
        empty_state.add_css_class("dim-label");
        empty_state.add_css_class("dialog-empty-state");

        let scrolled = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list_box)
            .build();

        let footer = gtk4::Box::new(Orientation::Horizontal, 10);
        footer.add_css_class("dialog-footer-hints");
        let nav_hint = Label::new(Some(
            "↑↓ Navigate  ·  PgUp/PgDn Jump  ·  ↵ Fill at prompt  ·  Esc Close",
        ));
        nav_hint.set_hexpand(true);
        nav_hint.set_xalign(0.0);
        let count_label = Label::new(Some(&match history.len() {
            1 => "1 command".to_string(),
            n => format!("{n} commands"),
        }));
        count_label.set_xalign(1.0);
        count_label.add_css_class("dialog-count");
        footer.append(&nav_hint);
        footer.append(&count_label);

        let search_box = gtk4::Box::new(Orientation::Vertical, 0);
        filter_entry.set_margin_start(12);
        filter_entry.set_margin_end(12);
        filter_entry.set_margin_top(8);
        filter_entry.set_margin_bottom(8);
        search_box.append(&filter_entry);
        search_box.append(&status_label);
        search_box.append(&empty_state);
        search_box.append(&scrolled);
        search_box.append(&footer);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&search_box));
        dialog.set_child(Some(&toolbar_view));

        let list_box_for_filter = list_box.clone();
        let haystacks_for_filter = haystacks.clone();
        let status_for_filter = status_label.clone();
        let empty_for_filter = empty_state.downgrade();
        let scrolled_for_filter = scrolled.downgrade();
        let count_for_filter = count_label.downgrade();
        let rendered_query = RefCell::new(String::new());
        let refresh_query = Rc::new(move |text: &str| {
            let Some(query) = changed_history_query(&rendered_query.borrow(), text) else {
                return;
            };
            *rendered_query.borrow_mut() = query.clone();
            let mut first_visible: Option<gtk4::ListBoxRow> = None;
            let mut visible_count = 0usize;
            for (idx, hay) in haystacks_for_filter.iter().enumerate() {
                if let Some(row) = list_box_for_filter.row_at_index(idx as i32) {
                    let visible = query.is_empty() || hay.contains(&query);
                    row.set_visible(visible);
                    if visible && first_visible.is_none() {
                        first_visible = Some(row);
                    }
                    visible_count += usize::from(visible);
                }
            }
            if let Some(label) = empty_for_filter.upgrade() {
                label.set_visible(visible_count == 0);
            }
            if let Some(scroll) = scrolled_for_filter.upgrade() {
                scroll.set_visible(visible_count > 0);
            }
            if let Some(label) = count_for_filter.upgrade() {
                label.set_text(&match visible_count {
                    0 => "0 commands".to_string(),
                    1 => "1 command".to_string(),
                    n => format!("{n} commands"),
                });
            }
            if let Some(row) = first_visible {
                list_box_for_filter.select_row(Some(&row));
                scroll_dialog_row_into_view(&list_box_for_filter, &row);
            } else {
                // Do not leave a now-hidden command selected: Enter must never
                // insert a result the filter says does not exist.
                list_box_for_filter.unselect_all();
            }
            if query.is_empty() {
                let status = if display_limited {
                    format!(
                        "Showing the {HISTORY_PALETTE_ROW_LIMIT} most recent commands (display limit)."
                    )
                } else {
                    format!("{} recent commands", haystacks_for_filter.len())
                };
                status_for_filter.set_text(&status);
            } else if visible_count == 0 {
                if display_limited {
                    status_for_filter.set_text(&format!(
                        "No matches within the {HISTORY_PALETTE_ROW_LIMIT} most recent commands (display limit)."
                    ));
                } else {
                    status_for_filter.set_text("No matching commands.");
                }
            } else {
                let status = if display_limited {
                    format!(
                        "{visible_count} matches within the {HISTORY_PALETTE_ROW_LIMIT} most recent commands (display limit)."
                    )
                } else {
                    format!("{visible_count} matching commands")
                };
                status_for_filter.set_text(&status);
            }
        });

        {
            let refresh_query = refresh_query.clone();
            filter_entry.connect_search_changed(move |entry| refresh_query(entry.text().as_str()));
        }

        // Paste the selected command into the live VTE. Does NOT append a
        // trailing newline — user reviews/edits, then presses Enter — which
        // matches how bash's reverse-i-search behaves.
        let paste = {
            let history = history.clone();
            let pane = pane.clone();
            let ui = self.clone();
            move |idx: usize| {
                if let Some(cmd) = history.get(idx) {
                    ui.insert_review_text(&pane, cmd);
                }
            }
        };

        let paste_for_activate = paste.clone();
        let dialog_for_activate = dialog.clone();
        list_box.connect_row_activated(move |_, row| {
            let idx = row.index() as usize;
            dialog_for_activate.force_close();
            paste_for_activate(idx);
        });

        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.history_palette_dialog.clone();
        let list_box_for_key = list_box.clone();
        let dialog_for_key = dialog.clone();
        let paste_for_key = paste.clone();
        let filter_for_key = filter_entry.clone();
        let refresh_query_for_key = refresh_query.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, state| {
            // Escape, or the same chord that opened the palette, closes it.
            if keyval == Key::Escape
                || (matches!(keyval, Key::H | Key::h)
                    && state.contains(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK))
            {
                let dialog_to_close = dialog_ref.borrow_mut().take();
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            if matches!(keyval, Key::Return | Key::KP_Enter) {
                refresh_query_for_key(filter_for_key.text().as_str());
                if let Some(row) = list_box_for_key
                    .selected_row()
                    .filter(|row| row.is_visible())
                {
                    let idx = row.index() as usize;
                    dialog_for_key.force_close();
                    paste_for_key(idx);
                }
                return true.into();
            }
            if keyval == Key::Down {
                let current = list_box_for_key
                    .selected_row()
                    .map(|r| r.index())
                    .unwrap_or(-1);
                let mut next = current + 1;
                while let Some(row) = list_box_for_key.row_at_index(next) {
                    if row.is_visible() {
                        list_box_for_key.select_row(Some(&row));
                        scroll_dialog_row_into_view(&list_box_for_key, &row);
                        break;
                    }
                    next += 1;
                }
                return true.into();
            }
            if keyval == Key::Up {
                let current = list_box_for_key
                    .selected_row()
                    .map(|r| r.index())
                    .unwrap_or(0);
                let mut prev = current - 1;
                while prev >= 0 {
                    if let Some(row) = list_box_for_key.row_at_index(prev) {
                        if row.is_visible() {
                            list_box_for_key.select_row(Some(&row));
                            scroll_dialog_row_into_view(&list_box_for_key, &row);
                            break;
                        }
                    }
                    prev -= 1;
                }
                return true.into();
            }
            let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
                && !state.intersects(
                    ModifierType::SHIFT_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK,
                );
            let jump_delta = match keyval {
                Key::Page_Down => Some(8i32),
                Key::Page_Up => Some(-8),
                Key::n | Key::N if ctrl_only => Some(1),
                Key::p | Key::P if ctrl_only => Some(-1),
                Key::Home if ctrl_only => Some(i32::MIN),
                Key::End if ctrl_only => Some(i32::MAX),
                _ => None,
            };
            if let Some(delta) = jump_delta {
                let mut visible_rows = Vec::new();
                let mut index = 0i32;
                while let Some(row) = list_box_for_key.row_at_index(index) {
                    if row.is_visible() {
                        visible_rows.push(row);
                    }
                    index += 1;
                }
                if !visible_rows.is_empty() {
                    let current_pos = list_box_for_key
                        .selected_row()
                        .and_then(|sel| visible_rows.iter().position(|r| r == &sel))
                        .unwrap_or(0) as i32;
                    let next_pos = current_pos
                        .saturating_add(delta)
                        .clamp(0, (visible_rows.len() as i32) - 1)
                        as usize;
                    let target = &visible_rows[next_pos];
                    list_box_for_key.select_row(Some(target));
                    scroll_dialog_row_into_view(&list_box_for_key, target);
                }
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        let dialog_ref = self.history_palette_dialog.clone();
        dialog.connect_closed(move |_| {
            *dialog_ref.borrow_mut() = None;
        });

        *self.history_palette_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
        filter_entry.grab_focus();
    }

    /// Cross-block search palette. Debounced search-as-you-type over every
    /// finished block's command line + cached ANSI-stripped output; each hit
    /// gets a flat row (cmd preview as title, "Lnn: snippet" as subtitle).
    /// Enter scrolls the target block into view and lights its VTE search
    /// highlighter on the chord-shifted hit so the user can step further with
    /// the existing find-next chord.
    ///
    /// Default mode is case-insensitive substring; ".*" toggle switches to
    /// regex. Hit count is capped at 500 to keep the palette responsive on
    /// massive scrollbacks (`cargo build` etc.).
    pub(crate) fn close_cross_block_search(&self) -> bool {
        let dialog_to_close = cross_block_search_dialog_for_close(&self.cross_block_search_dialog);
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            true
        } else {
            false
        }
    }

    pub(crate) fn show_cross_block_search(&self) {
        if self.close_cross_block_search() {
            return;
        }

        let Some(term_view) = self.current_term_view() else {
            log::debug!("[xsearch] no active block-mode tab");
            return;
        };
        self.show_cross_block_search_for(term_view);
    }

    pub(super) fn show_cross_block_search_for(&self, term_view: Rc<crate::block_view::TermView>) {
        self.close_cross_block_search();
        let remembered = self.cross_block_search_memory.borrow().clone();

        let dialog = adw::Dialog::builder()
            .title(cross_block_search_dialog_title())
            .content_width(720)
            .content_height(520)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let header_bar = adw::HeaderBar::new();
        let regex_toggle = gtk4::ToggleButton::builder()
            .label(".*")
            .tooltip_text("Treat the query as a regular expression")
            .build();
        let case_toggle = gtk4::ToggleButton::builder()
            .label("Aa")
            .tooltip_text("Match case")
            .build();
        let whole_word_toggle = gtk4::ToggleButton::builder()
            .label("W")
            .tooltip_text("Match whole words")
            .build();
        let scope_dropdown = gtk4::DropDown::from_strings(&["All", "Cmd", "Out"]);
        scope_dropdown.set_tooltip_text(Some("Search all text, commands only, or output only"));
        let refresh_button = gtk4::Button::from_icon_name("view-refresh-symbolic");
        refresh_button.set_tooltip_text(Some("Refresh block search results (F5)"));
        refresh_button.update_property(&[
            gtk4::accessible::Property::Label("Refresh block search results"),
            gtk4::accessible::Property::KeyShortcuts("F5"),
        ]);
        let reset_button = gtk4::Button::with_label("Reset");
        reset_button.set_tooltip_text(Some("Reset query, matching options, scope, and filters"));
        header_bar.pack_start(&refresh_button);
        header_bar.pack_start(&reset_button);
        let failed_toggle = gtk4::ToggleButton::builder()
            .label("Failed")
            .tooltip_text("Only genuinely failed blocks (not user-interrupted commands)")
            .build();
        let slow_toggle = gtk4::ToggleButton::builder()
            .label("Slow")
            .tooltip_text("Only blocks that ran at least as long as the slow-block threshold")
            .build();
        let background_toggle = gtk4::ToggleButton::builder()
            .label("Background")
            .tooltip_text("Only commandless output emitted while the prompt was idle")
            .build();
        let bookmarked_toggle = gtk4::ToggleButton::builder()
            .label("Bookmarked")
            .tooltip_text(
                "Only blocks bookmarked in this pane for this running session; combines with other selected filters",
            )
            .build();
        bookmarked_toggle.update_property(&[
            gtk4::accessible::Property::Label("Bookmarked"),
            gtk4::accessible::Property::Description(
                "Only blocks bookmarked in this pane for this running session; combines with other selected filters",
            ),
        ]);

        // Keep only the two actions beside the title. The previous single-line
        // HeaderBar accumulated controls whose natural width could push targets
        // off-screen. Two compact content rows keep matching/scope and metadata
        // controls in stable Tab order inside actual horizontal overflow.
        let matching_row =
            gtk4::Box::new(Orientation::Horizontal, CROSS_BLOCK_SEARCH_CONTROL_SPACING);
        let matching_label = Label::new(Some("Match"));
        matching_label.add_css_class("dim-label");
        matching_row.append(&matching_label);
        matching_row.append(&case_toggle);
        matching_row.append(&regex_toggle);
        matching_row.append(&whole_word_toggle);
        let scope_label = Label::new(Some("Scope"));
        scope_label.add_css_class("dim-label");
        matching_row.append(&scope_label);
        matching_row.append(&scope_dropdown);

        let filter_row =
            gtk4::Box::new(Orientation::Horizontal, CROSS_BLOCK_SEARCH_CONTROL_SPACING);
        let filter_label = Label::new(Some("Filter"));
        filter_label.add_css_class("dim-label");
        filter_row.append(&filter_label);
        filter_row.append(&failed_toggle);
        filter_row.append(&slow_toggle);
        filter_row.append(&bookmarked_toggle);
        filter_row.append(&background_toggle);
        let compact_scroll = cross_block_search_compact_layout(&matching_row, &filter_row);

        let filter_entry = SearchEntry::new();
        filter_entry.set_placeholder_text(Some("Browse blocks or type to search…"));
        filter_entry.set_hexpand(true);
        case_toggle.set_active(remembered.options.case_sensitive);
        regex_toggle.set_active(remembered.options.regex);
        whole_word_toggle.set_active(remembered.options.whole_word);
        scope_dropdown.set_selected(remembered.scope.index());
        failed_toggle.set_active(remembered.failed_only);
        slow_toggle.set_active(remembered.slow_only);
        background_toggle.set_active(remembered.background_only);
        bookmarked_toggle.set_active(remembered.bookmarked_only);
        filter_entry.set_text(&remembered.query);

        let list_box = ListBox::new();
        list_box.set_selection_mode(gtk4::SelectionMode::Single);
        list_box.add_css_class("boxed-list");
        list_box.set_margin_start(12);
        list_box.set_margin_end(12);
        list_box.set_margin_bottom(12);

        let status_label = Label::new(Some(cross_block_search_idle_status()));
        status_label.add_css_class("dim-label");
        status_label.set_accessible_role(gtk4::AccessibleRole::Status);
        status_label.set_xalign(0.0);
        status_label.set_margin_start(12);
        status_label.set_margin_end(12);
        status_label.set_margin_bottom(6);

        let scrolled = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list_box)
            .build();

        let search_box = gtk4::Box::new(Orientation::Vertical, 0);
        filter_entry.set_margin_start(12);
        filter_entry.set_margin_end(12);
        filter_entry.set_margin_top(8);
        filter_entry.set_margin_bottom(8);
        search_box.append(&filter_entry);
        search_box.append(&status_label);
        search_box.append(&scrolled);

        let xsearch_footer = gtk4::Box::new(Orientation::Horizontal, 8);
        xsearch_footer.add_css_class("dialog-footer-hints");
        let xsearch_hint = Label::new(Some(
            "↑↓ Navigate  ·  ↵ Jump  ·  Shift+↵ Jump & Next  ·  F5 Refresh  ·  Esc Close",
        ));
        xsearch_hint.set_hexpand(true);
        xsearch_hint.set_xalign(0.0);
        xsearch_footer.append(&xsearch_hint);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.add_top_bar(&compact_scroll);
        toolbar_view.set_content(Some(&search_box));
        toolbar_view.add_bottom_bar(&xsearch_footer);
        dialog.set_child(Some(&toolbar_view));

        // Hits live in a RefCell so both the live-filter closure and the
        // activation closure see the current pass; rebuilt on every
        // keystroke / regex-toggle change.
        let hits: Rc<RefCell<Vec<crate::block_view::CrossBlockHit>>> =
            Rc::new(RefCell::new(Vec::new()));
        let scan_incomplete = Rc::new(Cell::new(false));
        let row_bookmark_buttons: Rc<RefCell<Vec<(u64, gtk4::ToggleButton)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let retained_hit: Rc<RefCell<Option<CrossBlockSelectionAnchor>>> =
            Rc::new(RefCell::new(None));
        let pending_rebuild: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let pending_scan_continue: Rc<RefCell<Option<glib::SourceId>>> =
            Rc::new(RefCell::new(None));
        let pending_manual_refresh: Rc<RefCell<Option<gtk4::TickCallbackId>>> =
            Rc::new(RefCell::new(None));
        let search_generation = Rc::new(Cell::new(0u64));
        let observed_version = Rc::new(Cell::new(term_view.cross_block_search_version()));
        let result_lease = Rc::new(Cell::new(None));
        let result_query = Rc::new(RefCell::new(None));
        let schedule_rebuild_slot: CrossBlockScheduleRebuildSlot = Rc::new(RefCell::new(None));

        {
            let hits = hits.clone();
            let scan_incomplete = scan_incomplete.clone();
            let filter_entry = filter_entry.clone();
            let status_label = status_label.clone();
            list_box.connect_row_selected(move |_, row| {
                let total = hits.borrow().len();
                status_label.set_text(&cross_block_search_status_for_query(
                    total,
                    row.map(|row| row.index() as usize),
                    scan_incomplete.get(),
                    filter_entry.text().as_str(),
                ));
            });
        }

        let rebuild = {
            let result_lease = result_lease.clone();
            let result_query = result_query.clone();
            let term_view = term_view.clone();
            let list_box = list_box.clone();
            let hits = hits.clone();
            let scan_incomplete = scan_incomplete.clone();
            let row_bookmark_buttons = row_bookmark_buttons.clone();
            let status_label = status_label.clone();
            let filter_entry = filter_entry.clone();
            let regex_toggle = regex_toggle.clone();
            let case_toggle = case_toggle.clone();
            let whole_word_toggle = whole_word_toggle.clone();
            let scope_dropdown = scope_dropdown.clone();
            let failed_toggle = failed_toggle.clone();
            let slow_toggle = slow_toggle.clone();
            let background_toggle = background_toggle.clone();
            let bookmarked_toggle = bookmarked_toggle.clone();
            let retained_hit = retained_hit.clone();
            let observed_version = observed_version.clone();
            let schedule_rebuild_slot = schedule_rebuild_slot.clone();
            let search_generation = search_generation.clone();
            let pending_scan_continue = pending_scan_continue.clone();
            Rc::new(move || {
                if let Some(source) = pending_scan_continue.borrow_mut().take() {
                    source.remove();
                }
                let generation = search_generation.get();
                let version = term_view.cross_block_search_version();
                result_lease.set(Some((generation, version)));
                let query = filter_entry.text().to_string();
                // Navigation remains available while the short refresh
                // debounce runs. Re-snapshot at execution time so a Down/Up
                // pressed during that window wins over the earlier anchor.
                let retained_hit = retained_hit.borrow_mut().take().map(|scheduled| {
                    list_box
                        .selected_row()
                        .and_then(|row| {
                            let index = row.index() as usize;
                            hits.borrow()
                                .get(index)
                                .cloned()
                                .map(|hit| CrossBlockSelectionAnchor { hit, index })
                        })
                        .unwrap_or(scheduled)
                });
                let options = crate::block_view::CrossBlockSearchOptions {
                    case_sensitive: case_toggle.is_active(),
                    regex: regex_toggle.is_active(),
                    whole_word: whole_word_toggle.is_active(),
                };
                *result_query.borrow_mut() = Some((query.clone(), options));
                let filters = crate::block_view::BlockFilters {
                    failed_only: failed_toggle.is_active(),
                    slow_only: slow_toggle.is_active(),
                    background_only: background_toggle.is_active(),
                    bookmarked_only: bookmarked_toggle.is_active(),
                    slow_threshold_ms: crate::block_view::SLOW_BLOCK_THRESHOLD_MS,
                    ..Default::default()
                };
                clear_list_box(&list_box);
                row_bookmark_buttons.borrow_mut().clear();
                if let Some(message) = cross_block_search_query_error(&query) {
                    hits.borrow_mut().clear();
                    scan_incomplete.set(false);
                    status_label.set_text(message);
                    return;
                }

                let scope =
                    crate::block_view::CrossBlockSearchScope::from_index(scope_dropdown.selected());
                match term_view.cross_block_search_in_scope(
                    &query,
                    options,
                    scope,
                    CROSS_BLOCK_SEARCH_LIMIT,
                    &filters,
                ) {
                    Ok(report) => {
                        let resume = report.resume.clone();
                        let results = report.hits;
                        scan_incomplete.set(report.scan_incomplete);
                        let total = results.len();
                        let status = overlay_scan_status(
                            total,
                            None,
                            report.scan_incomplete,
                            term_view
                                .bookmarked_search_empty_reason(&query, scope, &filters)
                                .map(cross_block_bookmarked_empty_status),
                            &query,
                        );
                        status_label.set_text(&status);
                        let jumpable = term_view.jumpable_search_hits(&results);
                        for hit in results.iter() {
                            append_cross_block_hit_row(
                                &CrossBlockHitRowContext {
                                    list_box: &list_box,
                                    term_view: &term_view,
                                    row_bookmark_buttons: &row_bookmark_buttons,
                                    status_label: &status_label,
                                    filter_entry: &filter_entry,
                                    observed_version: &observed_version,
                                    schedule_rebuild_slot: &schedule_rebuild_slot,
                                    bookmarked_toggle: &bookmarked_toggle,
                                },
                                hit,
                                &jumpable,
                            );
                        }
                        let selected =
                            cross_block_refresh_selection_index(&results, retained_hit.as_ref());
                        *hits.borrow_mut() = results;
                        if let Some(row) = list_box.row_at_index(selected as i32) {
                            list_box.select_row(Some(&row));
                        }

                        if let Some(initial_resume) = resume {
                            let cursor = Rc::new(RefCell::new(Some(initial_resume)));
                            let term_view = term_view.clone();
                            let list_box = list_box.clone();
                            let hits = hits.clone();
                            let scan_incomplete = scan_incomplete.clone();
                            let status_label = status_label.clone();
                            let search_generation = search_generation.clone();
                            let pending_scan_continue = pending_scan_continue.clone();
                            let pending_scan_continue_idle = pending_scan_continue.clone();
                            let row_bookmark_buttons = row_bookmark_buttons.clone();
                            let filter_entry = filter_entry.clone();
                            let observed_version = observed_version.clone();
                            let schedule_rebuild_slot = schedule_rebuild_slot.clone();
                            let bookmarked_toggle = bookmarked_toggle.clone();
                            let query = query.clone();
                            let source = glib::idle_add_local(move || {
                                if !crate::block_view::cross_block_search_continue_is_current(
                                    generation,
                                    search_generation.get(),
                                    cursor.borrow().is_some(),
                                ) {
                                    pending_scan_continue_idle.borrow_mut().take();
                                    return glib::ControlFlow::Break;
                                }
                                if term_view.cross_block_search_version() != version {
                                    pending_scan_continue_idle.borrow_mut().take();
                                    return glib::ControlFlow::Break;
                                }
                                let Some(resume) = cursor.borrow().clone() else {
                                    pending_scan_continue_idle.borrow_mut().take();
                                    return glib::ControlFlow::Break;
                                };
                                let already = hits.borrow().len();
                                if already >= CROSS_BLOCK_SEARCH_LIMIT {
                                    scan_incomplete.set(false);
                                    status_label.set_text(&cross_block_search_status_for_query(
                                        already,
                                        list_box.selected_row().map(|row| row.index() as usize),
                                        false,
                                        &query,
                                    ));
                                    pending_scan_continue_idle.borrow_mut().take();
                                    return glib::ControlFlow::Break;
                                }
                                let remaining = CROSS_BLOCK_SEARCH_LIMIT - already;
                                match term_view.cross_block_search_in_scope_from(
                                    &query,
                                    options,
                                    scope,
                                    remaining,
                                    &filters,
                                    Some(&resume),
                                ) {
                                    Ok(more) => {
                                        let jumpable = term_view.jumpable_search_hits(&more.hits);
                                        for hit in more.hits.iter() {
                                            append_cross_block_hit_row(
                                                &CrossBlockHitRowContext {
                                                    list_box: &list_box,
                                                    term_view: &term_view,
                                                    row_bookmark_buttons: &row_bookmark_buttons,
                                                    status_label: &status_label,
                                                    filter_entry: &filter_entry,
                                                    observed_version: &observed_version,
                                                    schedule_rebuild_slot: &schedule_rebuild_slot,
                                                    bookmarked_toggle: &bookmarked_toggle,
                                                },
                                                hit,
                                                &jumpable,
                                            );
                                        }
                                        hits.borrow_mut().extend(more.hits.iter().cloned());
                                        let total = hits.borrow().len();
                                        scan_incomplete.set(more.scan_incomplete);
                                        status_label.set_text(&overlay_scan_status(
                                            total,
                                            list_box.selected_row().map(|row| row.index() as usize),
                                            more.scan_incomplete,
                                            term_view
                                                .bookmarked_search_empty_reason(
                                                    &query, scope, &filters,
                                                )
                                                .map(cross_block_bookmarked_empty_status),
                                            &query,
                                        ));
                                        *cursor.borrow_mut() = more.resume;
                                        if cursor.borrow().is_some() {
                                            glib::ControlFlow::Continue
                                        } else {
                                            pending_scan_continue_idle.borrow_mut().take();
                                            glib::ControlFlow::Break
                                        }
                                    }
                                    Err(_) => {
                                        pending_scan_continue_idle.borrow_mut().take();
                                        glib::ControlFlow::Break
                                    }
                                }
                            });
                            *pending_scan_continue.borrow_mut() = Some(source);
                        }
                    }
                    Err(e) => {
                        hits.borrow_mut().clear();
                        scan_incomplete.set(false);
                        clear_list_box(&list_box);
                        status_label.set_text(&format!("Bad regex: {e}"));
                    }
                }
            })
        };

        let schedule_rebuild: CrossBlockScheduleRebuild = {
            let pending_rebuild = pending_rebuild.clone();
            let pending_scan_continue = pending_scan_continue.clone();
            let pending_manual_refresh = pending_manual_refresh.clone();
            let search_generation = search_generation.clone();
            let rebuild = rebuild.clone();
            let hits = hits.clone();
            let list_box = list_box.clone();
            let status_label = status_label.clone();
            let filter_entry = filter_entry.clone();
            let retained_hit = retained_hit.clone();
            Rc::new(move |preserve_selection: bool| {
                let generation = search_generation.get().wrapping_add(1);
                search_generation.set(generation);
                if let Some(source) = pending_rebuild.borrow_mut().take() {
                    source.remove();
                }
                if let Some(source) = pending_scan_continue.borrow_mut().take() {
                    source.remove();
                }
                if let Some(tick) = pending_manual_refresh.borrow_mut().take() {
                    tick.remove();
                }

                *retained_hit.borrow_mut() = if preserve_selection {
                    list_box.selected_row().and_then(|row| {
                        let index = row.index() as usize;
                        hits.borrow()
                            .get(index)
                            .cloned()
                            .map(|hit| CrossBlockSelectionAnchor { hit, index })
                    })
                } else {
                    None
                };
                if let Some(message) = cross_block_search_query_error(filter_entry.text().as_str())
                {
                    clear_list_box(&list_box);
                    hits.borrow_mut().clear();
                    status_label.set_text(message);
                    return;
                }
                if preserve_selection {
                    status_label.set_text(cross_block_search_refresh_status());
                } else {
                    clear_list_box(&list_box);
                    hits.borrow_mut().clear();
                    status_label.set_text(cross_block_search_pending_status());
                }

                let pending_rebuild = pending_rebuild.clone();
                let search_generation = search_generation.clone();
                let rebuild = rebuild.clone();
                let pending_rebuild_slot = pending_rebuild.clone();
                let pending_rebuild_clear = pending_rebuild.clone();
                let source = glib::timeout_add_local(CROSS_BLOCK_SEARCH_DEBOUNCE, move || {
                    if search_generation.get() == generation {
                        rebuild();
                        // Only the current generation owns the stored source.
                        // A stale callback must never clear a newer timeout.
                        pending_rebuild_clear.borrow_mut().take();
                    }
                    glib::ControlFlow::Break
                });
                *pending_rebuild_slot.borrow_mut() = Some(source);
            })
        };
        *schedule_rebuild_slot.borrow_mut() = Some(Rc::downgrade(&schedule_rebuild));

        // Initial state.
        status_label.set_text(cross_block_search_idle_status());

        let rebuild_for_change = schedule_rebuild.clone();
        filter_entry.connect_search_changed(move |_| {
            rebuild_for_change(false);
        });

        let rebuild_for_toggle = schedule_rebuild.clone();
        let filter_entry_for_toggle = filter_entry.clone();
        regex_toggle.connect_toggled(move |_| {
            rebuild_for_toggle(false);
            filter_entry_for_toggle.grab_focus();
        });
        let rebuild_for_toggle = schedule_rebuild.clone();
        let filter_entry_for_toggle = filter_entry.clone();
        case_toggle.connect_toggled(move |_| {
            rebuild_for_toggle(false);
            filter_entry_for_toggle.grab_focus();
        });
        let rebuild_for_toggle = schedule_rebuild.clone();
        let filter_entry_for_toggle = filter_entry.clone();
        whole_word_toggle.connect_toggled(move |_| {
            rebuild_for_toggle(false);
            filter_entry_for_toggle.grab_focus();
        });
        let rebuild_for_scope = schedule_rebuild.clone();
        let filter_entry_for_scope = filter_entry.clone();
        scope_dropdown.connect_selected_notify(move |_| {
            rebuild_for_scope(false);
            filter_entry_for_scope.grab_focus();
        });
        let rebuild_for_filter = schedule_rebuild.clone();
        let filter_entry_for_filter = filter_entry.clone();
        failed_toggle.connect_toggled(move |_| {
            rebuild_for_filter(false);
            filter_entry_for_filter.grab_focus();
        });
        let rebuild_for_filter = schedule_rebuild.clone();
        let filter_entry_for_filter = filter_entry.clone();
        slow_toggle.connect_toggled(move |_| {
            rebuild_for_filter(false);
            filter_entry_for_filter.grab_focus();
        });
        let rebuild_for_filter = schedule_rebuild.clone();
        let filter_entry_for_filter = filter_entry.clone();
        background_toggle.connect_toggled(move |_| {
            rebuild_for_filter(false);
            filter_entry_for_filter.grab_focus();
        });
        let rebuild_for_filter = schedule_rebuild.clone();
        let filter_entry_for_filter = filter_entry.clone();
        bookmarked_toggle.connect_toggled(move |_| {
            rebuild_for_filter(false);
            filter_entry_for_filter.grab_focus();
        });

        {
            let filter_entry = filter_entry.clone();
            let case_toggle = case_toggle.clone();
            let regex_toggle = regex_toggle.clone();
            let whole_word_toggle = whole_word_toggle.clone();
            let scope_dropdown = scope_dropdown.clone();
            let failed_toggle = failed_toggle.clone();
            let slow_toggle = slow_toggle.clone();
            let background_toggle = background_toggle.clone();
            let bookmarked_toggle = bookmarked_toggle.clone();
            reset_button.connect_clicked(move |_| {
                filter_entry.set_text("");
                case_toggle.set_active(false);
                regex_toggle.set_active(false);
                whole_word_toggle.set_active(false);
                scope_dropdown.set_selected(crate::block_view::CrossBlockSearchScope::All.index());
                failed_toggle.set_active(false);
                slow_toggle.set_active(false);
                background_toggle.set_active(false);
                bookmarked_toggle.set_active(false);
                filter_entry.grab_focus();
            });
        }

        // Forge/Anvil dialogs are otherwise snapshots of the moment they
        // opened. Probe only the cheap finalized-record identity and keep the
        // selected stable hit while rebuilding after completion/retention
        // churn. Query text and terminal output are not cloned by the probe.
        {
            let term_view = term_view.clone();
            let observed_version = observed_version.clone();
            let pending_rebuild = pending_rebuild.clone();
            let pending_scan_continue = pending_scan_continue.clone();
            let pending_manual_refresh = pending_manual_refresh.clone();
            let search_generation = search_generation.clone();
            let retained_hit = retained_hit.clone();
            let list_box = list_box.clone();
            let hits = hits.clone();
            let status_label = status_label.clone();
            let filter_entry = filter_entry.clone();
            let rebuild = rebuild.clone();
            refresh_button.connect_clicked(move |_| {
                // The button is the single manual-refresh path. Synchronize
                // the cheap probe first, cancel any pending debounced intent,
                // retain the stable row, then cross one painted frame before
                // rebuilding synchronously.
                observed_version.set(term_view.cross_block_search_version());
                search_generation.set(search_generation.get().wrapping_add(1));
                if let Some(source) = pending_rebuild.borrow_mut().take() {
                    source.remove();
                }
                if let Some(source) = pending_scan_continue.borrow_mut().take() {
                    source.remove();
                }
                if let Some(tick) = pending_manual_refresh.borrow_mut().take() {
                    tick.remove();
                }
                *retained_hit.borrow_mut() = list_box.selected_row().and_then(|row| {
                    let index = row.index() as usize;
                    hits.borrow()
                        .get(index)
                        .cloned()
                        .map(|hit| CrossBlockSelectionAnchor { hit, index })
                });
                let refresh_status = cross_block_search_refresh_status();
                status_label.set_text(refresh_status);
                status_label.announce(refresh_status, gtk4::AccessibleAnnouncementPriority::Medium);
                filter_entry.grab_focus();

                // Tick 1 permits the status update above to paint. Tick 2
                // performs the synchronous rebuild; generation and explicit
                // cancellation prevent a delayed manual refresh from racing a
                // newer query/filter intent or a second click.
                let generation = search_generation.get();
                let frame_gate = Rc::new(RefCell::new(CrossBlockRefreshFrameGate::default()));
                let frame_gate_for_tick = frame_gate.clone();
                let pending_clear = pending_manual_refresh.clone();
                let pending_slot = pending_manual_refresh.clone();
                let search_generation_for_tick = search_generation.clone();
                let rebuild_for_tick = rebuild.clone();
                let tick = status_label.add_tick_callback(move |_, _| {
                    match frame_gate_for_tick.borrow_mut().tick() {
                        CrossBlockRefreshFrameDecision::PaintStatus => glib::ControlFlow::Continue,
                        CrossBlockRefreshFrameDecision::Rebuild => {
                            if search_generation_for_tick.get() == generation {
                                rebuild_for_tick();
                            }
                            pending_clear.borrow_mut().take();
                            glib::ControlFlow::Break
                        }
                    }
                });
                *pending_slot.borrow_mut() = Some(tick);
            });
        }
        let refresh_source = {
            let term_view = term_view.clone();
            let observed_version = observed_version.clone();
            let schedule_rebuild = schedule_rebuild.clone();
            glib::timeout_add_local(CROSS_BLOCK_SEARCH_REFRESH_INTERVAL, move || {
                let current = term_view.cross_block_search_version();
                if current != observed_version.get() {
                    observed_version.set(current);
                    schedule_rebuild(true);
                }
                glib::ControlFlow::Continue
            })
        };
        let refresh_source = Rc::new(RefCell::new(Some(refresh_source)));

        // Jump-to-hit: take the target record's best available surface AND
        // turn on its per-VTE search highlight at the matching hit. Plain
        // activation closes; Shift+Enter can keep a successful live jump open.
        let jump = {
            let result_lease = result_lease.clone();
            let result_query = result_query.clone();
            let search_generation = search_generation.clone();
            let term_view = term_view.clone();
            let hits = hits.clone();
            let filter_entry = filter_entry.clone();
            let regex_toggle = regex_toggle.clone();
            let case_toggle = case_toggle.clone();
            let whole_word_toggle = whole_word_toggle.clone();
            let status_label = status_label.clone();
            move |idx: usize| -> CrossBlockJumpOutcome {
                let pattern = filter_entry.text().to_string();
                let options = crate::block_view::CrossBlockSearchOptions {
                    case_sensitive: case_toggle.is_active(),
                    regex: regex_toggle.is_active(),
                    whole_word: whole_word_toggle.is_active(),
                };
                let hit = match hits.borrow().get(idx) {
                    Some(h) => h.clone(),
                    None => return CrossBlockJumpOutcome::KeepOpen,
                };
                let current = cross_block_results_are_current(
                    result_query.borrow().as_ref(),
                    result_lease.get(),
                    &pattern,
                    options,
                    search_generation.get(),
                    term_view.cross_block_search_version(),
                );
                activate_cross_block_palette_hit(
                    current,
                    cross_block_highlight_plan(term_view.cross_block_record_kind(hit.block_id)),
                    !pattern.is_empty(),
                    &status_label,
                    &filter_entry,
                    || term_view.navigate_to_record_id(hit.block_id, hit.is_output),
                    || {
                        term_view.focus_match_in_block(
                            hit.block_id,
                            &pattern,
                            options,
                            hit.is_output,
                            hit.occurrence,
                        )
                    },
                )
            }
        };

        // The snapshot view replaces this palette rather than stacking over
        // it, so the close always precedes the present.
        let apply_jump_outcome = {
            let ui = self.clone();
            let dialog = dialog.clone();
            let term_view = term_view.clone();
            Rc::new(move |outcome: CrossBlockJumpOutcome| match outcome {
                CrossBlockJumpOutcome::Close => dialog.force_close(),
                CrossBlockJumpOutcome::ShowSnapshot(record_id) => {
                    dialog.force_close();
                    ui.show_record_snapshot_dialog_for(&term_view, record_id);
                }
                CrossBlockJumpOutcome::KeepOpen => {}
            })
        };

        let jump_for_activate = jump.clone();
        let apply_for_activate = apply_jump_outcome.clone();
        list_box.connect_row_activated(move |_, row| {
            let idx = row.index() as usize;
            apply_for_activate(jump_for_activate(idx));
        });

        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.cross_block_search_dialog.clone();
        let list_box_for_key = list_box.clone();
        let scrolled_for_key = scrolled.clone();
        let hits_for_key = hits.clone();
        let row_bookmark_buttons_for_key = row_bookmark_buttons.clone();
        let filter_entry_for_key = filter_entry.clone();
        let jump_for_key = jump.clone();
        let apply_for_key = apply_jump_outcome.clone();
        let case_toggle_for_key = case_toggle.clone();
        let regex_toggle_for_key = regex_toggle.clone();
        let whole_word_toggle_for_key = whole_word_toggle.clone();
        let scope_dropdown_for_key = scope_dropdown.clone();
        let reset_button_for_key = reset_button.clone();
        let refresh_button_for_key = refresh_button.clone();
        let term_view_for_key = term_view.clone();
        let status_label_for_key = status_label.clone();
        let observed_version_for_key = observed_version.clone();
        let schedule_rebuild_for_key = schedule_rebuild.clone();
        let bookmarked_toggle_for_key = bookmarked_toggle.clone();
        let toggle_key_latch_for_press = self.cross_block_search_toggle_latch.clone();
        let keybinding_map_for_key = self.keybinding_map.clone();
        let refresh_key_latch = Rc::new(RefCell::new(CrossBlockRefreshKeyLatch::default()));
        let refresh_key_latch_for_press = refresh_key_latch.clone();
        let bookmark_key_latch = Rc::new(RefCell::new(CrossBlockBookmarkKeyLatch::default()));
        let bookmark_key_latch_for_press = bookmark_key_latch.clone();
        key_controller.connect_key_pressed(move |_, keyval, keycode, state| {
            let is_toggle = crate::app::chord_from_gdk(keyval, state).is_some_and(|chord| {
                keybinding_map_for_key.borrow().lookup(&chord) == Some(Action::CrossBlockSearch)
            });
            // Normally the ancestor window controller gets here first. If a
            // platform routes directly to the overlay, query the same physical
            // latch on every press: a held opener stays consumed even after its
            // modifiers are released and its current chord becomes plain text.
            match toggle_key_latch_for_press
                .borrow_mut()
                .press(keycode, is_toggle, true)
            {
                CrossBlockSearchToggleRoute::Close => {
                    let dialog_to_close = cross_block_search_dialog_for_close(&dialog_ref);
                    if let Some(d) = dialog_to_close {
                        d.force_close();
                    }
                    return true.into();
                }
                CrossBlockSearchToggleRoute::Open => return true.into(),
                CrossBlockSearchToggleRoute::SuppressRepeat => return true.into(),
                CrossBlockSearchToggleRoute::Proceed => {}
            }
            if keyval == Key::Escape {
                let dialog_to_close = cross_block_search_dialog_for_close(&dialog_ref);
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            if keyval == Key::F5 {
                let decision = refresh_key_latch_for_press
                    .borrow_mut()
                    .press(keyval, state);
                return match decision {
                    CrossBlockRefreshKeyDecision::Refresh => {
                        refresh_button_for_key.emit_clicked();
                        true.into()
                    }
                    CrossBlockRefreshKeyDecision::SuppressRepeat => true.into(),
                    CrossBlockRefreshKeyDecision::Propagate => false.into(),
                };
            }
            match bookmark_key_latch_for_press
                .borrow_mut()
                .press(keyval, keycode, state)
            {
                CrossBlockBookmarkKeyDecision::Toggle => {
                    if let Some(hit) = list_box_for_key
                        .selected_row()
                        .and_then(|row| hits_for_key.borrow().get(row.index() as usize).cloned())
                    {
                        match term_view_for_key.toggle_record_bookmark(hit.block_id) {
                            Some(active) => {
                                update_cross_block_bookmark_buttons(
                                    &row_bookmark_buttons_for_key.borrow(),
                                    hit.block_id,
                                    active,
                                );
                                observed_version_for_key
                                    .set(term_view_for_key.cross_block_search_version());
                                if bookmarked_toggle_for_key.is_active() {
                                    schedule_rebuild_for_key(true);
                                }
                                status_label_for_key.announce(
                                    cross_block_bookmark_confirmation(active),
                                    gtk4::AccessibleAnnouncementPriority::Medium,
                                );
                            }
                            None => {
                                update_cross_block_bookmark_buttons(
                                    &row_bookmark_buttons_for_key.borrow(),
                                    hit.block_id,
                                    term_view_for_key.is_record_bookmarked(hit.block_id),
                                );
                                let message = cross_block_bookmark_unavailable_status();
                                status_label_for_key.set_text(message);
                                status_label_for_key.announce(
                                    message,
                                    gtk4::AccessibleAnnouncementPriority::Medium,
                                );
                            }
                        }
                    }
                    filter_entry_for_key.grab_focus();
                    return true.into();
                }
                CrossBlockBookmarkKeyDecision::SuppressRepeat => return true.into(),
                CrossBlockBookmarkKeyDecision::Propagate => {}
            }
            if state.contains(ModifierType::CONTROL_MASK) {
                if matches!(keyval, Key::u | Key::U) {
                    if state.contains(ModifierType::SHIFT_MASK) {
                        reset_button_for_key.emit_clicked();
                    } else {
                        filter_entry_for_key.set_text("");
                        filter_entry_for_key.grab_focus();
                    }
                    return true.into();
                }
                let toggle = match keyval {
                    Key::i | Key::I => Some(&case_toggle_for_key),
                    Key::r | Key::R => Some(&regex_toggle_for_key),
                    Key::w | Key::W => Some(&whole_word_toggle_for_key),
                    _ => None,
                };
                if let Some(toggle) = toggle {
                    toggle.set_active(!toggle.is_active());
                    return true.into();
                }
                if matches!(keyval, Key::o | Key::O) {
                    let scope = crate::block_view::CrossBlockSearchScope::from_index(
                        scope_dropdown_for_key.selected(),
                    );
                    scope_dropdown_for_key.set_selected(scope.cycled().index());
                    return true.into();
                }
            }
            let focused = filter_entry_for_key.root().and_then(|root| root.focus());
            let confirmation_focused = cross_block_focus_confirms_result(
                focused.as_ref(),
                &filter_entry_for_key,
                &list_box_for_key,
            );
            match cross_block_enter_key_route(keyval, confirmation_focused) {
                CrossBlockEnterKeyRoute::Propagate => return false.into(),
                CrossBlockEnterKeyRoute::ConfirmResult => {
                    if let Some(row) = list_box_for_key.selected_row() {
                        let idx = row.index() as usize;
                        let outcome = jump_for_key(idx);
                        if cross_block_should_step(
                            outcome,
                            state.contains(ModifierType::SHIFT_MASK),
                        ) {
                            if let Some(next) = cross_block_selection_index(
                                Some(idx),
                                hits_for_key.borrow().len(),
                                CrossBlockSelectionMove::Next,
                            ) {
                                if let Some(next_row) = list_box_for_key.row_at_index(next as i32) {
                                    list_box_for_key.select_row(Some(&next_row));
                                    scroll_cross_block_row_into_view(&scrolled_for_key, &next_row);
                                }
                            }
                            filter_entry_for_key.grab_focus();
                        } else {
                            apply_for_key(outcome);
                        }
                    }
                    return true.into();
                }
                CrossBlockEnterKeyRoute::Other => {}
            }
            let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
                && !state.intersects(
                    ModifierType::SHIFT_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK,
                );
            let movement = match keyval {
                Key::Home | Key::KP_Home => CrossBlockSelectionMove::First,
                Key::Up => CrossBlockSelectionMove::Previous,
                Key::Down => CrossBlockSelectionMove::Next,
                Key::p | Key::P if ctrl_only => CrossBlockSelectionMove::Previous,
                Key::n | Key::N if ctrl_only => CrossBlockSelectionMove::Next,
                Key::Page_Up => CrossBlockSelectionMove::PagePrevious,
                Key::Page_Down => CrossBlockSelectionMove::PageNext,
                Key::End | Key::KP_End => CrossBlockSelectionMove::Last,
                _ => return false.into(),
            };
            let current = list_box_for_key
                .selected_row()
                .map(|row| row.index() as usize);
            if let Some(next) =
                cross_block_selection_index(current, hits_for_key.borrow().len(), movement)
            {
                if let Some(row) = list_box_for_key.row_at_index(next as i32) {
                    list_box_for_key.select_row(Some(&row));
                    scroll_cross_block_row_into_view(&scrolled_for_key, &row);
                }
            }
            true.into()
        });
        let refresh_key_latch_for_release = refresh_key_latch.clone();
        let bookmark_key_latch_for_release = bookmark_key_latch.clone();
        let toggle_key_latch_for_release = self.cross_block_search_toggle_latch.clone();
        key_controller.connect_key_released(move |_, keyval, keycode, _| {
            refresh_key_latch_for_release.borrow_mut().release(keyval);
            bookmark_key_latch_for_release.borrow_mut().release(keycode);
            toggle_key_latch_for_release.borrow_mut().release(keycode);
        });
        dialog.add_controller(key_controller);
        let refresh_focus = gtk4::EventControllerFocus::new();
        let refresh_key_latch_for_focus = refresh_key_latch.clone();
        let bookmark_key_latch_for_focus = bookmark_key_latch.clone();
        refresh_focus.connect_leave(move |_| {
            // Window-manager deactivation can drop the physical key-release
            // event. Do not strand this dialog in the repeat-suppressed state.
            refresh_key_latch_for_focus.borrow_mut().reset();
            bookmark_key_latch_for_focus.borrow_mut().reset();
        });
        dialog.add_controller(refresh_focus);

        let dialog_ref = self.cross_block_search_dialog.clone();
        let pending_rebuild_for_close = pending_rebuild.clone();
        let pending_scan_continue_for_close = pending_scan_continue.clone();
        let pending_manual_refresh_for_close = pending_manual_refresh.clone();
        let refresh_source_for_close = refresh_source.clone();
        let search_generation_for_close = search_generation.clone();
        let memory_for_close = self.cross_block_search_memory.clone();
        let filter_entry_for_close = filter_entry.clone();
        let case_toggle_for_close = case_toggle.clone();
        let regex_toggle_for_close = regex_toggle.clone();
        let whole_word_toggle_for_close = whole_word_toggle.clone();
        let scope_dropdown_for_close = scope_dropdown.clone();
        let failed_toggle_for_close = failed_toggle.clone();
        let slow_toggle_for_close = slow_toggle.clone();
        let background_toggle_for_close = background_toggle.clone();
        let bookmarked_toggle_for_close = bookmarked_toggle.clone();
        dialog.connect_closed(move |closed_dialog| {
            search_generation_for_close.set(search_generation_for_close.get().wrapping_add(1));
            if let Some(source) = refresh_source_for_close.borrow_mut().take() {
                source.remove();
            }
            if let Some(source) = pending_rebuild_for_close.borrow_mut().take() {
                source.remove();
            }
            if let Some(source) = pending_scan_continue_for_close.borrow_mut().take() {
                source.remove();
            }
            if let Some(tick) = pending_manual_refresh_for_close.borrow_mut().take() {
                tick.remove();
            }
            // Only the dialog that still owns the slot may persist intent.
            // A defensive stale callback must neither clear a replacement nor
            // overwrite its eventual memory with old controls.
            if clear_cross_block_search_dialog_claim(&dialog_ref, closed_dialog) {
                *memory_for_close.borrow_mut() = cross_block_search_memory(
                    filter_entry_for_close.text().as_str(),
                    crate::block_view::CrossBlockSearchOptions {
                        case_sensitive: case_toggle_for_close.is_active(),
                        regex: regex_toggle_for_close.is_active(),
                        whole_word: whole_word_toggle_for_close.is_active(),
                    },
                    crate::block_view::CrossBlockSearchScope::from_index(
                        scope_dropdown_for_close.selected(),
                    ),
                    failed_toggle_for_close.is_active(),
                    slow_toggle_for_close.is_active(),
                    background_toggle_for_close.is_active(),
                    bookmarked_toggle_for_close.is_active(),
                );
            }
        });

        *self.cross_block_search_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
        schedule_rebuild(false);
        filter_entry.grab_focus();
    }

    pub(crate) fn toggle_debug_dashboard(&self) {
        let dialog_to_close = self.debug_dashboard_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        let dialog = adw::Dialog::builder()
            .title("Debug Dashboard")
            .content_width(480)
            .content_height(560)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let header_bar = adw::HeaderBar::new();
        let refresh_btn = gtk4::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.set_tooltip_text(Some("Refresh"));
        refresh_btn.update_property(&[gtk4::accessible::Property::Label(
            "Refresh debug information",
        )]);
        header_bar.pack_start(&refresh_btn);
        let copy_btn = gtk4::Button::with_label("Copy");
        copy_btn.set_tooltip_text(Some("Copy all diagnostics as plain text"));
        copy_btn.add_css_class("flat");
        header_bar.pack_end(&copy_btn);
        let summary_text = Rc::new(RefCell::new(String::new()));
        {
            let summary_text = summary_text.clone();
            let copy_generation = Rc::new(Cell::new(0u64));
            copy_btn.connect_clicked(move |button| {
                let text = summary_text.borrow().clone();
                if text.is_empty() {
                    return;
                }
                button.clipboard().set_text(&text);
                let generation = copy_generation.get().wrapping_add(1);
                copy_generation.set(generation);
                button.set_label("Copied ✓");
                button.add_css_class("dialog-copied-feedback");
                let weak = button.downgrade();
                let gen_ref = copy_generation.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(1600), move || {
                    if gen_ref.get() == generation {
                        if let Some(btn) = weak.upgrade() {
                            btn.set_label("Copy");
                            btn.remove_css_class("dialog-copied-feedback");
                        }
                    }
                });
            });
        }

        let content = gtk4::Box::new(Orientation::Vertical, 18);
        content.set_margin_start(12);
        content.set_margin_end(12);
        content.set_margin_top(12);
        content.set_margin_bottom(12);

        // Populate application/session diagnostics plus the active Block
        // backend's PTY/viewport snapshot. The app-level sections remain useful
        // in conventional VTE mode instead of presenting an empty dashboard.
        let ui_for_populate = self.clone();
        let summary_for_populate = summary_text.clone();
        let populate = Rc::new(move |content: &gtk4::Box| {
            while let Some(child) = content.first_child() {
                content.remove(&child);
            }
            let tab_count = ui_for_populate.notebook.n_pages();
            let total_panes: usize = (0..tab_count)
                .filter_map(|index| ui_for_populate.notebook.nth_page(Some(index)))
                .map(|page| {
                    PaneNode::from_widget(&page)
                        .map(|node| node.leaves().len())
                        .unwrap_or(1)
                })
                .sum();
            let active_page = ui_for_populate.notebook.current_page();
            let active_widget =
                active_page.and_then(|index| ui_for_populate.notebook.nth_page(Some(index)));
            let active_title = active_widget
                .as_ref()
                .and_then(|page| tab_display_title(&ui_for_populate.notebook, page))
                .unwrap_or_default();
            let active_panes = active_widget
                .as_ref()
                .and_then(PaneNode::from_widget)
                .map(|node| node.leaves().len())
                .unwrap_or(0);
            let config = ui_for_populate.config.borrow();
            let mut sections = vec![
                (
                    "Session".to_string(),
                    vec![
                        ("Tabs".to_string(), tab_count.to_string()),
                        ("Total panes".to_string(), total_panes.to_string()),
                        ("Active tab".to_string(), active_title),
                        ("Panes in active tab".to_string(), active_panes.to_string()),
                        (
                            "Zoomed".to_string(),
                            ui_for_populate.zoom_state.borrow().is_some().to_string(),
                        ),
                    ],
                ),
                (
                    "Appearance".to_string(),
                    vec![
                        ("Theme".to_string(), config.theme_name.clone()),
                        ("Font".to_string(), config.font_desc.clone()),
                        (
                            "Font scale".to_string(),
                            format!("{:.3}", ui_for_populate.font_scale.get()),
                        ),
                        (
                            "Opacity".to_string(),
                            format!("{:.2}", ui_for_populate.window_opacity.get()),
                        ),
                        (
                            "Terminal mode".to_string(),
                            config.terminal_mode.presentation_label().to_string(),
                        ),
                        (
                            "Scrollback".to_string(),
                            config.terminal_scrollback_lines.to_string(),
                        ),
                    ],
                ),
                (
                    "Config".to_string(),
                    vec![
                        (
                            "Keybindings".to_string(),
                            ui_for_populate
                                .keybinding_map
                                .borrow()
                                .bindings
                                .len()
                                .to_string(),
                        ),
                        (
                            "Remote hosts".to_string(),
                            config.remote_hosts.len().to_string(),
                        ),
                        (
                            "Startup commands".to_string(),
                            config.startup_commands.clone().unwrap_or_default(),
                        ),
                    ],
                ),
            ];
            drop(config);
            if let Some(term_view) = ui_for_populate.current_term_view() {
                sections.extend(
                    term_view
                        .debug_info()
                        .into_iter()
                        .map(|(section, rows)| (format!("Block · {section}"), rows)),
                );
            } else {
                sections.push((
                    "Backend".to_string(),
                    vec![(
                        "Block diagnostics".to_string(),
                        "not available for a VTE pane".to_string(),
                    )],
                ));
            };
            let mut plain = String::new();
            for (section, rows) in sections {
                if !plain.is_empty() {
                    plain.push('\n');
                }
                plain.push_str(&format!("[{section}]\n"));
                let group = adw::PreferencesGroup::new();
                group.set_title(preferences_group_title(&section).as_str());
                for (key, value) in rows {
                    plain.push_str(&format!("{key}: {value}\n"));
                    let row = adw::ActionRow::builder().title(key.as_str()).build();
                    let value_label = Label::new(Some(&value));
                    value_label.add_css_class("dim-label");
                    value_label.add_css_class("debug-value-mono");
                    value_label.set_selectable(true);
                    value_label.set_xalign(1.0);
                    row.add_suffix(&value_label);
                    group.add(&row);
                }
                content.append(&group);
            }
            *summary_for_populate.borrow_mut() = plain;
        });
        populate(&content);

        let content_for_refresh = content.clone();
        let populate_for_refresh = populate.clone();
        refresh_btn.connect_clicked(move |_| {
            populate_for_refresh(&content_for_refresh);
        });

        let scrolled = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&content)
            .build();

        let footer = gtk4::Box::new(Orientation::Horizontal, 8);
        footer.add_css_class("dialog-footer-hints");
        let hint = Label::new(Some("F12 / Esc Close  ·  Values are selectable"));
        hint.set_hexpand(true);
        hint.set_xalign(0.0);
        footer.append(&hint);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&scrolled));
        toolbar_view.add_bottom_bar(&footer);
        dialog.set_child(Some(&toolbar_view));

        // Escape or F12 closes the dashboard.
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.debug_dashboard_dialog.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == Key::Escape || keyval == Key::F12 {
                let dialog_to_close = dialog_ref.borrow_mut().take();
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        let dialog_ref = self.debug_dashboard_dialog.clone();
        dialog.connect_closed(move |_| {
            *dialog_ref.borrow_mut() = None;
        });

        *self.debug_dashboard_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
    }

    pub(crate) fn sync_organism_settings_controls(&self) {
        let controls = self.organism_settings_controls.borrow().clone();
        let values = {
            let config = self.config.borrow();
            (config.ascii_organism_enabled, config.ascii_organism_motion)
        };
        if let Some(controls) = controls {
            controls.sync(values.0, values.1);
        }
    }

    pub(crate) fn toggle_settings_panel(&self) {
        let dialog_to_close = self.settings_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        let dialog = adw::PreferencesDialog::new();

        super::reference_shell::style_workspace_dialog(&dialog);
        dialog.set_title("Settings");

        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        group.set_title(preferences_group_title("Appearance").as_str());

        let config = self.config.borrow();

        // --- Theme ---
        let theme_names: Vec<String> = self
            .available_themes
            .iter()
            .map(|t| t.name.clone())
            .collect();
        let theme_model =
            gtk4::StringList::new(&theme_names.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        let theme_row = adw::ComboRow::builder()
            .title("Theme")
            .model(&theme_model)
            .build();
        let current_theme_idx = self
            .available_themes
            .iter()
            .position(|t| t.name == config.theme_name)
            .unwrap_or(0);
        theme_row.set_selected(current_theme_idx as u32);
        group.add(&theme_row);

        // --- Font (monospace fonts from Pango) ---
        let pango_ctx = self.window.pango_context();
        let families = pango_ctx.list_families();
        let mut mono_fonts: Vec<String> = families
            .iter()
            .filter(|f| f.is_monospace())
            .map(|f| f.name().to_string())
            .collect();
        mono_fonts.sort_by_key(|a| a.to_lowercase());

        let current_font_desc = FontDescription::from_string(&config.font_desc);
        let current_family = current_font_desc
            .family()
            .map(|f| f.to_string())
            .unwrap_or_default();

        let font_model =
            gtk4::StringList::new(&mono_fonts.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        let font_row = adw::ComboRow::builder()
            .title("Font")
            .model(&font_model)
            .build();
        let current_font_idx = mono_fonts
            .iter()
            .position(|f| f == &current_family)
            .unwrap_or(0);
        font_row.set_selected(current_font_idx as u32);
        group.add(&font_row);

        // --- Font Size ---
        let current_size = current_font_desc.size() as f64 / gtk4::pango::SCALE as f64;
        let font_size_adj = Adjustment::new(current_size, 6.0, 72.0, 0.25, 4.0, 0.0);
        let font_size_row = adw::SpinRow::new(Some(&font_size_adj), 0.25, 2);
        font_size_row.set_title("Main Content Font Size");
        font_size_row.set_subtitle(if current_font_desc.is_size_absolute() {
            "Pixels"
        } else {
            "Points"
        });
        group.add(&font_size_row);

        // --- Font Scale ---
        let font_scale_adj = Adjustment::new(self.font_scale.get(), 0.1, 10.0, 0.025, 0.1, 0.0);
        let font_scale_row = adw::SpinRow::new(Some(&font_scale_adj), 0.025, 3);
        font_scale_row.set_title("Main Content Font Scale");
        group.add(&font_scale_row);

        let chrome_desc = FontDescription::from_string(&config.chrome_font_size);
        let chrome_size = f64::from(chrome_desc.size()) / f64::from(gtk4::pango::SCALE);
        let chrome_size_adj = Adjustment::new(chrome_size, 6.0, 72.0, 0.25, 4.0, 0.0);
        let chrome_size_row = adw::SpinRow::new(Some(&chrome_size_adj), 0.25, 2);
        chrome_size_row.set_use_markup(false);
        chrome_size_row.set_title("Sidebar & Top Bar Font Size");
        chrome_size_row.set_subtitle(if chrome_desc.is_size_absolute() {
            "Pixels"
        } else {
            "Points"
        });
        group.add(&chrome_size_row);
        let chrome_scale_adj =
            Adjustment::new(config.chrome_font_scale, 0.1, 10.0, 0.025, 0.1, 0.0);
        let chrome_scale_row = adw::SpinRow::new(Some(&chrome_scale_adj), 0.025, 3);
        chrome_scale_row.set_use_markup(false);
        chrome_scale_row.set_title("Sidebar & Top Bar Font Scale");
        group.add(&chrome_scale_row);

        // --- Opacity ---
        let opacity_row = adw::ActionRow::builder().title("Opacity").build();
        let opacity_scale = Scale::with_range(Orientation::Horizontal, 0.01, 1.0, 0.025);
        opacity_scale.set_value(self.window_opacity.get());
        opacity_scale.set_hexpand(true);
        opacity_scale.set_draw_value(true);
        opacity_scale.set_value_pos(gtk4::PositionType::Left);
        opacity_scale.set_format_value_func(|_, value| format!("{:.0}%", value * 100.0));
        opacity_row.add_suffix(&opacity_scale);
        group.add(&opacity_row);

        // --- Scrollback ---
        let scrollback_adj = Adjustment::new(
            config.terminal_scrollback_lines as f64,
            0.0,
            1_000_000.0,
            100.0,
            1000.0,
            0.0,
        );
        let scrollback_row = adw::SpinRow::new(Some(&scrollback_adj), 100.0, 0);
        scrollback_row.set_title("Scrollback Lines");
        group.add(&scrollback_row);

        let terminal_group = adw::PreferencesGroup::new();
        terminal_group.set_title(preferences_group_title("Terminal & Blocks").as_str());
        let terminal_mode_model = gtk4::StringList::new(&["Block", "Chat"]);
        let terminal_mode_row = adw::ComboRow::builder()
            .title("Terminal Presentation")
            .subtitle("Applies to new and restored local panes")
            .model(&terminal_mode_model)
            .selected(match config.terminal_mode {
                crate::config::TerminalMode::Chat => 1,
                _ => 0,
            })
            .build();
        let safe_mode = std::env::var_os("FORGE_SAFE_MODE").is_some();
        terminal_mode_row.set_sensitive(!safe_mode);
        terminal_group.add(&terminal_mode_row);

        let block_compact_row = adw::SwitchRow::builder()
            .title("Compact Block Layout")
            .subtitle("Use denser spacing in new Block panes")
            .active(config.block_compact)
            .build();
        block_compact_row.set_sensitive(!safe_mode);
        terminal_group.add(&block_compact_row);

        let command_history_row = adw::SwitchRow::builder()
            .title("Command History Index")
            .subtitle("Store commands, cwd and status; never terminal output")
            .active(config.command_history_enabled)
            .build();
        command_history_row.set_sensitive(!safe_mode);
        terminal_group.add(&command_history_row);

        let eva_row = adw::SwitchRow::builder()
            .title("Shared Eva Companion")
            .subtitle("One Eva across applications. Restart required; daemon must be running.")
            .active(config.eva_companion_enabled)
            .build();
        eva_row.set_sensitive(!safe_mode);
        terminal_group.add(&eva_row);
        {
            let ui = self.clone();
            eva_row.connect_active_notify(move |row| {
                ui.config.borrow_mut().eva_companion_enabled = row.is_active();
                ui.persist_config();
            });
        }
        let ascii_organism_row = adw::SwitchRow::builder()
            .title("ASCII Organism")
            .subtitle(organism_enabled_description(
                safe_mode,
                config.ascii_organism_enabled,
            ))
            .tooltip_text(organism_preview::INTERACTION_HINT)
            .active(config.ascii_organism_enabled)
            .build();
        ascii_organism_row.set_sensitive(!safe_mode);
        terminal_group.add(&ascii_organism_row);

        let ascii_organism_motion_model =
            gtk4::StringList::new(&["Automatic", "Full", "Calm", "Static"]);
        let ascii_organism_motion_row = adw::ComboRow::builder()
            .title("Organism Motion")
            .subtitle("Automatic follows the desktop animation preference")
            .model(&ascii_organism_motion_model)
            .selected(organism_motion_selection(config.ascii_organism_motion))
            .build();
        ascii_organism_motion_row.set_sensitive(!safe_mode && config.ascii_organism_enabled);
        terminal_group.add(&ascii_organism_motion_row);
        let organism_controls = OrganismSettingsControls::new(
            &ascii_organism_row,
            &ascii_organism_motion_row,
            safe_mode,
        );

        let organism_preview_group = adw::PreferencesGroup::new();
        organism_preview::install(&organism_preview_group, &ascii_organism_motion_row, &dialog);

        let privacy_group = adw::PreferencesGroup::new();
        privacy_group.set_title(preferences_group_title("Features & Privacy").as_str());
        let notifications_row = adw::SwitchRow::builder()
            .title("Long-command Notifications")
            .active(config.notify_long_blocks)
            .build();
        notifications_row.set_sensitive(!safe_mode);
        privacy_group.add(&notifications_row);

        let remote_clipboard_row = adw::SwitchRow::builder()
            .title("Allow OSC 52 Clipboard Writes")
            .subtitle("Enable only for trusted local and remote programs")
            .active(config.allow_remote_clipboard_write)
            .build();
        remote_clipboard_row.set_sensitive(!safe_mode);
        privacy_group.add(&remote_clipboard_row);

        let ai_group = adw::PreferencesGroup::new();
        ai_group.set_title(preferences_group_title("AI & Agent").as_str());
        ai_group.set_description(Some(
            "Environment variables take priority. Keys entered here are stored in a private ai.key file, never in config.toml",
        ));
        let ai_enabled_row = adw::SwitchRow::builder()
            .title("Enable AI Features")
            .active(config.ai_enabled)
            .build();
        ai_enabled_row.set_sensitive(!safe_mode);
        ai_group.add(&ai_enabled_row);

        let ai_panel_visible_row = adw::SwitchRow::builder()
            .title("Show AI Chats at Startup")
            .subtitle("Keep the persistent right-side chat panel open")
            .active(config.ai_panel_visible)
            .build();
        ai_panel_visible_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&ai_panel_visible_row);

        let ai_panel_width_adj =
            Adjustment::new(config.ai_panel_width as f64, 240.0, 1200.0, 10.0, 50.0, 0.0);
        let ai_panel_width_row = adw::SpinRow::new(Some(&ai_panel_width_adj), 10.0, 0);
        ai_panel_width_row.set_title("AI Chats Width");
        ai_panel_width_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&ai_panel_width_row);

        let agent_enabled_row = adw::SwitchRow::builder()
            .title("Enable Approval-gated Agent")
            .subtitle("Every proposed command remains editable and requires approval")
            .active(config.agent_enabled)
            .build();
        agent_enabled_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&agent_enabled_row);

        let agent_auto_row = adw::SwitchRow::builder()
            .title("Automatic Agent Execution Retired")
            .subtitle(
                "Every proposal requires explicit approval; command text cannot prove what aliases, helpers, or flags will execute",
            )
            .active(false)
            .build();
        agent_auto_row.set_sensitive(false);
        ai_group.add(&agent_auto_row);

        let correction_enabled_row = adw::SwitchRow::builder()
            .title("Correct Mistyped Block Commands")
            .subtitle(
                "Offer an editable correction after typo-like failures; never run automatically",
            )
            .active(config.command_correction_enabled)
            .build();
        correction_enabled_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&correction_enabled_row);

        let provider_model = gtk4::StringList::new(&["Anthropic", "OpenAI-compatible", "Ollama"]);
        let provider_row = adw::ComboRow::builder()
            .title("Provider")
            .model(&provider_model)
            .selected(match config.ai_provider.as_str() {
                "openai-compatible" => 1,
                "ollama" => 2,
                _ => 0,
            })
            .build();
        provider_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&provider_row);

        let model_row = adw::EntryRow::new();
        model_row.set_title("Model");
        model_row.set_text(&config.ai_model);
        model_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&model_row);

        let base_url_row = adw::EntryRow::new();
        base_url_row.set_title("Base URL");
        base_url_row.set_text(&config.ai_base_url);
        base_url_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&base_url_row);

        let api_key_row = adw::PasswordEntryRow::builder()
            .title("API Key — enter a new value and press Apply")
            .show_apply_button(true)
            .build();
        api_key_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&api_key_row);

        let max_tokens_adj = Adjustment::new(
            config.ai_max_tokens as f64,
            64.0,
            32_768.0,
            64.0,
            512.0,
            0.0,
        );
        let max_tokens_row = adw::SpinRow::new(Some(&max_tokens_adj), 64.0, 0);
        max_tokens_row.set_title("Maximum Response Tokens");
        max_tokens_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&max_tokens_row);

        let agent_turns_adj =
            Adjustment::new(config.agent_max_turns as f64, 1.0, 100.0, 1.0, 5.0, 0.0);
        let agent_turns_row = adw::SpinRow::new(Some(&agent_turns_adj), 1.0, 0);
        agent_turns_row.set_title("Agent Turn Limit");
        agent_turns_row.set_sensitive(!safe_mode && config.ai_enabled && config.agent_enabled);
        ai_group.add(&agent_turns_row);

        let stream_row = adw::SwitchRow::builder()
            .title("Stream Chat Responses")
            .subtitle("Show AI chat replies incrementally while they are generated")
            .active(config.ai_stream)
            .build();
        stream_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&stream_row);

        let redact_row = adw::SwitchRow::builder()
            .title("Redact Common Secrets")
            .subtitle("Apply before terminal context is sent to a provider")
            .active(config.ai_redact_secrets)
            .build();
        redact_row.set_sensitive(!safe_mode && config.ai_enabled);
        ai_group.add(&redact_row);

        let remote_group = adw::PreferencesGroup::new();
        remote_group.set_title(preferences_group_title("Remote Hosts").as_str());
        remote_group.set_description(Some(
            "Targets for the Ctrl+Shift+S picker. Advanced fields (ssh_args, session, deploy_artifact) are edited in config.toml",
        ));
        let add_host_btn = gtk4::Button::from_icon_name("list-add-symbolic");
        add_host_btn.set_tooltip_text(Some("Add Remote Host"));
        add_host_btn.update_property(&[gtk4::accessible::Property::Label("Add remote host")]);
        add_host_btn.add_css_class("flat");
        add_host_btn.set_valign(gtk4::Align::Center);
        remote_group.set_header_suffix(Some(&add_host_btn));
        remote_group.set_sensitive(!safe_mode);

        page.add(&group);
        page.add(&terminal_group);
        page.add(&organism_preview_group);
        page.add(&privacy_group);
        page.add(&ai_group);
        page.add(&remote_group);
        dialog.add(&page);

        drop(config);

        // --- Signal: Theme ---
        let ui = self.clone();
        let themes = self.available_themes.clone();
        theme_row.connect_notify_local(Some("selected"), move |row, _| {
            let idx = row.selected() as usize;
            if let Some(theme) = themes.get(idx) {
                ui.apply_theme(theme);
                ui.persist_config();
            }
        });

        // --- Signal: Font ---
        let ui = self.clone();
        let mono_fonts_clone = mono_fonts.clone();
        font_row.connect_notify_local(Some("selected"), move |row, _| {
            let idx = row.selected() as usize;
            if let Some(family) = mono_fonts_clone.get(idx) {
                let new_desc = crate::font::font_description_with_family(
                    &ui.config.borrow().font_desc,
                    family,
                );
                ui.config.borrow_mut().font_desc = new_desc;
                ui.apply_font_all();
                ui.persist_config();
            }
        });

        // --- Signal: Font Size ---
        let ui = self.clone();
        font_size_row.connect_notify_local(Some("value"), move |row, _| {
            let new_desc =
                crate::font::font_description_with_size(&ui.config.borrow().font_desc, row.value());
            ui.config.borrow_mut().font_desc = new_desc;
            ui.apply_font_all();
            ui.persist_config();
        });

        // --- Signal: Font Scale ---
        let ui = self.clone();
        font_scale_row.connect_notify_local(Some("value"), move |row, _| {
            ui.apply_font_scale(row.value());
        });

        let ui = self.clone();
        // Chrome size has its own fixed base, independent of the main font description.
        let chrome_absolute = chrome_desc.is_size_absolute();
        chrome_size_row.connect_notify_local(Some("value"), move |row, _| {
            let unit = if chrome_absolute { "px" } else { "" };
            ui.config.borrow_mut().chrome_font_size = format!("{}{unit}", row.value());
            ui.apply_dynamic_css();
            ui.persist_config();
        });
        let ui = self.clone();
        chrome_scale_row.connect_notify_local(Some("value"), move |row, _| {
            ui.apply_font_group_scale(crate::font_zoom::FontGroup::Chrome, row.value());
        });

        // --- Signal: Opacity ---
        let ui = self.clone();
        opacity_scale.connect_value_changed(move |scale| {
            let val = scale.value();
            ui.window_opacity.set(val);
            ui.window.set_opacity(val);
            ui.config.borrow_mut().window_opacity = val;
            ui.persist_config();
        });

        // --- Signal: Scrollback ---
        let ui = self.clone();
        scrollback_row.connect_notify_local(Some("value"), move |row, _| {
            let val = row.value() as u32;
            ui.config.borrow_mut().terminal_scrollback_lines = val;
            ui.apply_scrollback_all();
            ui.persist_config();
        });

        let ui = self.clone();
        block_compact_row.connect_active_notify(move |row| {
            ui.config.borrow_mut().block_compact = row.is_active();
            ui.sync_block_configs();
            ui.persist_config();
        });

        let ui = self.clone();
        terminal_mode_row.connect_selected_notify(move |row| {
            ui.config
                .borrow_mut()
                .set_terminal_mode(match row.selected() {
                    1 => crate::config::TerminalMode::Chat,
                    _ => crate::config::TerminalMode::Block,
                });
            ui.persist_config();
        });

        let ui = self.clone();
        command_history_row.connect_active_notify(move |row| {
            let enabled = row.is_active();
            let mut config = ui.config.borrow_mut();
            config.command_history_enabled = enabled;
            if enabled && config.command_history_path.is_none() {
                config.command_history_path = crate::config::default_command_history_path();
            }
            drop(config);
            ui.sync_block_configs();
            ui.persist_config();
        });

        let motion_for_enabled = ascii_organism_motion_row.clone();
        let ui = self.clone();
        let controls_for_enabled = organism_controls.clone();
        ascii_organism_row.connect_active_notify(move |row| {
            if !controls_for_enabled.accepts_user_change() {
                return;
            }
            let enabled = row.is_active();
            row.set_subtitle(organism_enabled_description(
                controls_for_enabled.safe_mode,
                enabled,
            ));
            ui.config.borrow_mut().ascii_organism_enabled = enabled;
            motion_for_enabled.set_sensitive(enabled);
            ui.sync_ascii_organism_settings();
            ui.persist_config();
        });

        let ui = self.clone();
        let controls_for_motion = organism_controls.clone();
        ascii_organism_motion_row.connect_selected_notify(move |row| {
            if !controls_for_motion.accepts_user_change() {
                return;
            }
            ui.config.borrow_mut().ascii_organism_motion = match row.selected() {
                1 => Some(crate::config::OrganismMotion::Full),
                2 => Some(crate::config::OrganismMotion::Calm),
                3 => Some(crate::config::OrganismMotion::Static),
                _ => None,
            };
            ui.sync_ascii_organism_settings();
            ui.persist_config();
        });

        let ui = self.clone();
        notifications_row.connect_active_notify(move |row| {
            ui.config.borrow_mut().notify_long_blocks = row.is_active();
            ui.sync_block_configs();
            ui.persist_config();
        });

        let ui = self.clone();
        remote_clipboard_row.connect_active_notify(move |row| {
            ui.config.borrow_mut().allow_remote_clipboard_write = row.is_active();
            ui.sync_block_configs();
            ui.persist_config();
        });

        let dependent_rows: Vec<gtk4::Widget> = vec![
            ai_panel_visible_row.clone().upcast(),
            ai_panel_width_row.clone().upcast(),
            agent_enabled_row.clone().upcast(),
            correction_enabled_row.clone().upcast(),
            provider_row.clone().upcast(),
            model_row.clone().upcast(),
            base_url_row.clone().upcast(),
            api_key_row.clone().upcast(),
            max_tokens_row.clone().upcast(),
            stream_row.clone().upcast(),
            redact_row.clone().upcast(),
        ];
        let agent_turns_for_ai = agent_turns_row.clone();
        let agent_enabled_for_ai = agent_enabled_row.clone();
        let ai_panel_visible_for_ai = ai_panel_visible_row.clone();
        let ui = self.clone();
        ai_enabled_row.connect_active_notify(move |row| {
            let enabled = row.is_active();
            ui.config.borrow_mut().ai_enabled = enabled;
            for dependent in &dependent_rows {
                dependent.set_sensitive(!safe_mode && enabled);
            }
            agent_turns_for_ai
                .set_sensitive(!safe_mode && enabled && agent_enabled_for_ai.is_active());
            if !enabled {
                ai_panel_visible_for_ai.set_active(false);
                ui.set_ai_panel_visible(false, false);
            }
            ui.sync_agent_toggle();
            ui.persist_config();
        });

        let ui = self.clone();
        ai_panel_visible_row.connect_active_notify(move |row| {
            ui.set_ai_panel_visible(row.is_active(), true);
        });

        let ui = self.clone();
        ai_panel_width_row.connect_value_notify(move |row| {
            let width = (row.value().round() as u32).clamp(240, 1200);
            let changed = ui.config.borrow().ai_panel_width != width;
            ui.config.borrow_mut().ai_panel_width = width;
            if ui.ai_panel_visible.get() {
                ui.restore_ai_panel_width();
            }
            if changed {
                ui.persist_config();
            }
        });

        let turns_for_agent = agent_turns_row.clone();
        let ui = self.clone();
        agent_enabled_row.connect_active_notify(move |row| {
            let enabled = row.is_active();
            ui.config.borrow_mut().agent_enabled = enabled;
            turns_for_agent.set_sensitive(enabled);
            ui.sync_agent_toggle();
            ui.persist_config();
        });

        let ui = self.clone();
        correction_enabled_row.connect_active_notify(move |row| {
            ui.config.borrow_mut().command_correction_enabled = row.is_active();
            ui.persist_config();
        });

        // `Editable::set_text()` may emit `changed` for the intermediate empty
        // value while it replaces the old contents.  Provider changes update
        // these two rows programmatically, so suppress their ordinary edit
        // handlers until the matching Config fields have been replaced as one
        // coherent set.  Otherwise the intermediate empty model is validated
        // and produces a spurious "Settings were not saved" error.
        let syncing_ai_defaults = Rc::new(Cell::new(false));
        let model_for_provider = model_row.clone();
        let base_for_provider = base_url_row.clone();
        let syncing_for_provider = syncing_ai_defaults.clone();
        let ui = self.clone();
        provider_row.connect_selected_notify(move |row| {
            let provider = match row.selected() {
                1 => crate::ai::Provider::OpenAiCompatible,
                2 => crate::ai::Provider::Ollama,
                _ => crate::ai::Provider::Anthropic,
            };
            syncing_for_provider.set(true);
            model_for_provider.set_text(provider.default_model());
            base_for_provider.set_text(provider.default_base_url());
            let mut config = ui.config.borrow_mut();
            config.ai_provider = provider.as_config_value().to_string();
            config.ai_model = provider.default_model().to_string();
            config.ai_base_url = provider.default_base_url().to_string();
            drop(config);
            syncing_for_provider.set(false);
            ui.persist_config();
        });

        let syncing_for_model = syncing_ai_defaults.clone();
        let ui = self.clone();
        model_row.connect_changed(move |row| {
            if syncing_for_model.get() {
                return;
            }
            ui.config.borrow_mut().ai_model = row.text().to_string();
            ui.persist_config();
        });

        let syncing_for_base = syncing_ai_defaults;
        let ui = self.clone();
        base_url_row.connect_changed(move |row| {
            if syncing_for_base.get() {
                return;
            }
            ui.config.borrow_mut().ai_base_url = row.text().to_string();
            ui.persist_config();
        });

        let ui = self.clone();
        api_key_row.connect_apply(move |row| {
            let path = ui
                .config
                .borrow()
                .ai_api_key_file_configured
                .clone()
                .or_else(crate::config::default_ai_api_key_path);
            let Some(path) = path else {
                ui.show_config_error(
                    "API Key was not saved",
                    "No usable default API key path; configure an absolute UTF-8 key file path.",
                );
                return;
            };
            if let Err(error) = crate::ai::write_api_key_file(&path, row.text().as_str()) {
                ui.show_config_error("API Key was not saved", &error.to_string());
                return;
            }
            row.set_text("");
            row.set_title("API Key stored — enter a new value to replace it");
            let mut config = ui.config.borrow_mut();
            config.ai_api_key_file_configured = Some(path.clone());
            if crate::config::ai_api_key_file_env_override().is_none() {
                config.ai_api_key_file = Some(path);
            }
            drop(config);
            ui.ai_panel.refresh_config_display();
            ui.persist_config();
        });

        let ui = self.clone();
        max_tokens_row.connect_value_notify(move |row| {
            ui.config.borrow_mut().ai_max_tokens = row.value() as u32;
            ui.persist_config();
        });

        let ui = self.clone();
        agent_turns_row.connect_value_notify(move |row| {
            ui.config.borrow_mut().agent_max_turns = row.value() as u32;
            ui.persist_config();
        });

        let ui = self.clone();
        stream_row.connect_active_notify(move |row| {
            ui.config.borrow_mut().ai_stream = row.is_active();
            ui.persist_config();
        });

        let ui = self.clone();
        redact_row.connect_active_notify(move |row| {
            ui.config.borrow_mut().ai_redact_secrets = row.is_active();
            ui.ai_panel.refresh_persisted_privacy();
            ui.persist_config();
        });

        // --- Remote hosts: rows rebuilt from the model after every change ---
        let host_rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));
        let populate_cell: RemoteHostsRefresh = Rc::new(RefCell::new(None));
        let ui_for_hosts = self.clone();
        let group_for_hosts = remote_group.clone();
        let rows_for_hosts = host_rows.clone();
        let populate_for_delete = populate_cell.clone();
        let populate_hosts: Rc<dyn Fn()> = Rc::new(move || {
            for row in rows_for_hosts.borrow_mut().drain(..) {
                group_for_hosts.remove(&row);
            }
            let hosts = ui_for_hosts.config.borrow().remote_hosts.clone();
            if hosts.is_empty() {
                let row = adw::ActionRow::builder()
                    .title("No remote hosts configured")
                    .subtitle("Add an ssh destination or a running container")
                    .build();
                row.set_use_markup(false);
                row.set_sensitive(false);
                group_for_hosts.add(&row);
                rows_for_hosts.borrow_mut().push(row);
                return;
            }
            for (index, host) in hosts.into_iter().enumerate() {
                let host_display = jterm_core::review_input::safe_inline_display(&host.name, 1024);
                let transport = if host.docker { "docker" } else { "ssh" };
                let target = match &host.user {
                    Some(user) => format!("{user}@{}", host.host),
                    None => host.host.clone(),
                };
                let mut subtitle =
                    format!("{transport} · {target} · deploy {}", host.deploy.as_str());
                // The dialog has no widget for these, so say they are there
                // rather than let an edit look like it silently dropped them.
                if !host.ssh_args.is_empty() {
                    subtitle.push_str(&format!(" · ssh_args {}", host.ssh_args.join(" ")));
                }
                let row = adw::ActionRow::builder()
                    .title(&host_display)
                    .subtitle(jterm_core::review_input::safe_inline_display(
                        &subtitle,
                        4 * 1024,
                    ))
                    .build();
                row.set_use_markup(false);
                let edit_btn = gtk4::Button::from_icon_name("document-edit-symbolic");
                edit_btn.add_css_class("flat");
                edit_btn.set_valign(gtk4::Align::Center);
                edit_btn.set_tooltip_text(Some("Edit Host"));
                edit_btn.update_property(&[gtk4::accessible::Property::Label(&format!(
                    "Edit remote host {host_display}"
                ))]);
                row.add_suffix(&edit_btn);
                let delete_btn = gtk4::Button::from_icon_name("user-trash-symbolic");
                delete_btn.add_css_class("flat");
                delete_btn.set_valign(gtk4::Align::Center);
                delete_btn.set_tooltip_text(Some("Remove Host"));
                delete_btn.update_property(&[gtk4::accessible::Property::Label(&format!(
                    "Remove remote host {host_display}"
                ))]);
                row.add_suffix(&delete_btn);

                let ui_for_edit = ui_for_hosts.clone();
                let populate_for_edit = populate_for_delete.clone();
                let edit_name = host.name.clone();
                edit_btn.connect_clicked(move |_| {
                    ui_for_edit.present_remote_host_dialog(
                        Some((index, edit_name.clone())),
                        populate_for_edit.clone(),
                    );
                });

                let ui = ui_for_hosts.clone();
                let populate_ref = populate_for_delete.clone();
                let expected_host = host.clone();
                delete_btn.connect_clicked(move |_| {
                    let display = jterm_core::review_input::safe_inline_display(&expected_host.name, 1024);
                    let dialog = adw::AlertDialog::new(
                        Some("Remove this host?"),
                        Some(&format!(
                            "“{display}” will be removed from config.toml. Nothing on the destination is touched."
                        )),
                    );
                    super::reference_shell::style_workspace_dialog(&dialog);
                    dialog.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
                    let ui_for_response = ui.clone();
                    let populate_ref = populate_ref.clone();
                    let expected_host = expected_host.clone();
                    dialog.connect_response(None, move |_, response| {
                        if response != "remove" {
                            return;
                        }
                        let previous_hosts = {
                            let mut config = ui_for_response.config.borrow_mut();
                            let previous_hosts = config.remote_hosts.clone();
                            remove_remote_host_snapshot(&mut config.remote_hosts, &expected_host)
                                .then_some(previous_hosts)
                        };
                        if let Some(previous_hosts) = previous_hosts {
                            ui_for_response.reconcile_file_tree_remote_hosts(&previous_hosts);
                            ui_for_response.persist_config();
                        } else {
                            ui_for_response.toast_overlay.add_toast(adw::Toast::new(
                                "Remote host changed, disappeared or is duplicated. Nothing was removed; review the refreshed list.",
                            ));
                        }
                        let populate = populate_ref.borrow().clone();
                        if let Some(populate) = populate {
                            populate();
                        }
                    });
                    dialog.present(Some(&ui.window));
                });
                group_for_hosts.add(&row);
                rows_for_hosts.borrow_mut().push(row);
            }
        });
        *populate_cell.borrow_mut() = Some(populate_hosts.clone());
        populate_hosts();

        let ui_for_add = self.clone();
        let populate_for_add = populate_cell;
        add_host_btn.connect_clicked(move |_| {
            ui_for_add.present_remote_host_dialog(None, populate_for_add.clone());
        });

        // Key controller: Ctrl+Shift+O to close
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.settings_dialog.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, state| {
            if matches!(keyval, Key::O | Key::o)
                && state.contains(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK)
            {
                let dialog_to_close = dialog_ref.borrow_mut().take();
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        let dialog_ref = self.settings_dialog.clone();
        let controls_slot = self.organism_settings_controls.clone();
        let controls_for_close = organism_controls.clone();
        dialog.connect_closed(move |closed| {
            controls_for_close.retire();
            let is_current = controls_slot
                .borrow()
                .as_ref()
                .is_some_and(|controls| Rc::ptr_eq(controls, &controls_for_close));
            if is_current {
                controls_slot.borrow_mut().take();
            }
            let is_current = dialog_ref.borrow().as_ref() == Some(closed);
            if is_current {
                dialog_ref.borrow_mut().take();
            }
        });

        *self.organism_settings_controls.borrow_mut() = Some(organism_controls);
        *self.settings_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
    }

    /// The Add/Edit Remote Host dialog. One dialog for both so the accepted
    /// grammar is stated once: a rule enforced on add but not on edit is a rule
    /// the next config load quietly deletes the host over.
    ///
    /// `editing` names the saved host to overwrite; `None` appends a new one.
    fn present_remote_host_dialog(
        &self,
        editing: Option<RemoteHostEditTarget>,
        populate: RemoteHostsRefresh,
    ) {
        // Fields the dialog cannot show — ssh_args, session, remote_shell,
        // login_shell, multiplex, deploy_artifact — are read here and written
        // back untouched. Rebuilding an entry from the visible rows alone would
        // drop a `-p 2222` or a pinned session the moment someone corrected a
        // typo in the name, and nothing on screen would show it happened.
        let expected_hosts = self.config.borrow().remote_hosts.clone();
        let existing = editing.as_ref().and_then(|(index, name)| {
            let resolved = match expected_hosts.get(*index) {
                Some(host) if &host.name == name => Some(*index),
                // The file can be reloaded behind an open panel; fall back to
                // matching the name before displaying the current edit form.
                _ => expected_hosts.iter().position(|h| &h.name == name),
            };
            resolved.map(|index| (index, expected_hosts[index].clone()))
        });

        let dialog = adw::Dialog::builder()
            .title(if editing.is_some() {
                "Edit Remote Host"
            } else {
                "Add Remote Host"
            })
            .content_width(420)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let name_row = adw::EntryRow::new();
        name_row.set_title("Name (optional)");
        let host_row = adw::EntryRow::new();
        host_row.set_title("Host / container");
        let user_row = adw::EntryRow::new();
        user_row.set_title("User (optional)");
        let docker_row = adw::SwitchRow::builder()
            .title("Docker Container")
            .subtitle("Attach to a running container with docker exec instead of ssh")
            .build();
        let deploy_model = gtk4::StringList::new(&["Off", "Persist", "Incognito"]);
        let deploy_row = adw::ComboRow::builder()
            .title("Deploy jsh")
            .subtitle("Put a jsh on the destination for the life of the session")
            .model(&deploy_model)
            .build();

        if let Some((_, host)) = &existing {
            name_row.set_text(&host.name);
            host_row.set_text(&host.host);
            user_row.set_text(host.user.as_deref().unwrap_or(""));
            docker_row.set_active(host.docker);
            deploy_row.set_selected(match host.deploy {
                jterm_core::jsh_remote::Deploy::Persist => 1,
                jterm_core::jsh_remote::Deploy::Incognito => 2,
                _ => 0,
            });
        }

        let list = ListBox::new();
        list.set_selection_mode(gtk4::SelectionMode::None);
        list.add_css_class("boxed-list");
        list.append(&name_row);
        list.append(&host_row);
        list.append(&user_row);
        list.append(&docker_row);
        list.append(&deploy_row);

        let error_label = Label::new(None);
        error_label.add_css_class("error");
        error_label.set_wrap(true);
        error_label.set_xalign(0.0);
        error_label.set_visible(false);

        let content = gtk4::Box::new(Orientation::Vertical, 12);
        content.set_margin_start(12);
        content.set_margin_end(12);
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.append(&list);

        // Advanced fields survive an edit, but saying so beats hoping the user
        // trusts it: this is the panel where they would expect to lose them.
        if let Some((_, host)) = &existing {
            let mut kept = Vec::new();
            if !host.ssh_args.is_empty() {
                kept.push(format!("ssh_args = {:?}", host.ssh_args));
            }
            if let Some(session) = &host.session {
                kept.push(format!("session = {session:?}"));
            }
            if host.remote_shell != "jsh" {
                kept.push(format!("remote_shell = {:?}", host.remote_shell));
            }
            if !host.login_shell {
                kept.push("login_shell = false".to_string());
            }
            if !host.multiplex {
                kept.push("multiplex = false".to_string());
            }
            if let Some(artifact) = &host.deploy_artifact {
                kept.push(format!("deploy_artifact = {artifact:?}"));
            }
            if !kept.is_empty() {
                let note = Label::new(Some(&jterm_core::review_input::safe_inline_display(
                    &format!("Kept as configured: {}", kept.join(", ")),
                    4 * 1024,
                )));
                note.add_css_class("dim-label");
                note.set_wrap(true);
                note.set_xalign(0.0);
                content.append(&note);
            }
        }
        content.append(&error_label);

        let header = adw::HeaderBar::new();
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(false);
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let confirm_btn = gtk4::Button::with_label(if editing.is_some() { "Save" } else { "Add" });
        confirm_btn.add_css_class("suggested-action");
        header.pack_start(&cancel_btn);
        header.pack_end(&confirm_btn);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header);
        toolbar_view.set_content(Some(&content));
        dialog.set_child(Some(&toolbar_view));

        let dialog_for_cancel = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dialog_for_cancel.close();
        });

        let ui = self.clone();
        let dialog_for_confirm = dialog.clone();
        let was_editing = editing.is_some();
        confirm_btn.connect_clicked(move |_| {
            let name = name_row.text().trim().to_string();
            let host = host_row.text().trim().to_string();
            let user = user_row.text().trim().to_string();
            // Mirrors parse_remote_hosts so a host accepted here always
            // survives a reload of the saved file.
            let result: Result<(Option<usize>, crate::config::RemoteHost), &'static str> = (|| {
                if ui.config.borrow().remote_hosts != expected_hosts {
                    return Err(REMOTE_HOSTS_CHANGED);
                }
                if was_editing && existing.is_none() {
                    return Err("This host is no longer in the configuration.");
                }
                if host.is_empty() {
                    return Err("Host is required.");
                }
                if !crate::config::remote_field_is_safe(&host)
                    || host.starts_with('-')
                    || host.chars().any(char::is_whitespace)
                {
                    return Err(
                        "Host must not begin with '-' or contain whitespace or control characters.",
                    );
                }
                let user = if user.is_empty() {
                    None
                } else {
                    if !crate::config::remote_field_is_safe(&user)
                        || user.contains('@')
                        || user.chars().any(char::is_whitespace)
                    {
                        return Err("User must not contain '@', whitespace or control characters.");
                    }
                    Some(user.clone())
                };
                if !name.is_empty() && !crate::config::remote_field_is_safe(&name) {
                    return Err("Name must not contain control characters.");
                }
                let display = if name.is_empty() {
                    host.clone()
                } else {
                    name.clone()
                };
                let target = existing.as_ref().map(|(index, _)| *index);
                let config = ui.config.borrow();
                if target.is_none() && config.remote_hosts.len() >= crate::config::MAX_REMOTE_HOSTS
                {
                    return Err("The remote host limit is reached.");
                }
                // The host being edited is not its own duplicate; without the
                // index test no edit that keeps the name could be saved.
                if config
                    .remote_hosts
                    .iter()
                    .enumerate()
                    .any(|(index, h)| h.name == display && Some(index) != target)
                {
                    return Err("A host with this name already exists.");
                }
                drop(config);
                let previous = existing.as_ref().map(|(_, host)| host);
                Ok((
                    target,
                    crate::config::RemoteHost {
                        name: display,
                        host: host.clone(),
                        user,
                        docker: docker_row.is_active(),
                        deploy_artifact: previous.and_then(|h| h.deploy_artifact.clone()),
                        remote_shell: previous
                            .map(|h| h.remote_shell.clone())
                            .unwrap_or_else(|| "jsh".into()),
                        session: previous.and_then(|h| h.session.clone()),
                        ssh_args: previous.map(|h| h.ssh_args.clone()).unwrap_or_default(),
                        login_shell: previous.is_none_or(|h| h.login_shell),
                        multiplex: previous.is_none_or(|h| h.multiplex),
                        deploy: match deploy_row.selected() {
                            1 => jterm_core::jsh_remote::Deploy::Persist,
                            2 => jterm_core::jsh_remote::Deploy::Incognito,
                            _ => jterm_core::jsh_remote::Deploy::Off,
                        },
                    },
                ))
            })(
            );
            match result {
                Err(message) => {
                    error_label.set_text(message);
                    error_label.set_visible(true);
                }
                Ok((target, new_host)) => {
                    let committed = {
                        let mut config = ui.config.borrow_mut();
                        let previous_hosts = config.remote_hosts.clone();
                        apply_remote_host_edit(
                            &mut config.remote_hosts,
                            &expected_hosts,
                            target,
                            new_host,
                        )
                        .map(|()| previous_hosts)
                    };
                    let previous_hosts = match committed {
                        Ok(previous) => previous,
                        Err(message) => {
                            error_label.set_text(message);
                            error_label.set_visible(true);
                            return;
                        }
                    };
                    ui.reconcile_file_tree_remote_hosts(&previous_hosts);
                    ui.persist_config();
                    let populate = populate.borrow().clone();
                    if let Some(populate) = populate {
                        populate();
                    }
                    dialog_for_confirm.close();
                }
            }
        });

        dialog.present(Some(&self.window));
    }

    /// Set up right-click context menu for a terminal.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) fn setup_context_menu(&self, terminal: &Terminal) {
        let right_click = GestureClick::new();
        right_click.set_button(3); // Right mouse button

        let ui = self.clone();
        let term = terminal.clone();
        right_click.connect_pressed(move |gesture, _n_press, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);

            // Plain Popover + Buttons: the GAction-based PopoverMenu dispatch does
            // not fire in this GTK build, so direct connect_clicked closures are used.
            let remote_hosts: Vec<_> = ui
                .config
                .borrow()
                .remote_hosts
                .iter()
                .take(crate::config::MAX_REMOTE_HOSTS)
                .filter(|host| crate::config::validate_remote_host(host).is_ok())
                .cloned()
                .collect();
            let link_uri: Option<String> = crate::terminal::openable_link_at(&term, x, y);

            let popover = gtk4::Popover::new();
            popover.add_css_class("forge-popup");
            popover.add_css_class("terminal-context-menu");
            popover.set_parent(&term);
            popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.set_has_arrow(false);

            let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            vbox.add_css_class("menu");

            let make_item = |label: &str| -> gtk4::Button {
                let btn = gtk4::Button::with_label(label);
                btn.set_has_frame(false);
                btn.set_halign(gtk4::Align::Fill);
                if let Some(child) = btn.child() {
                    child.set_halign(gtk4::Align::Start);
                }
                btn.add_css_class("flat");
                btn
            };

            // Copy
            {
                let item = make_item("Copy");
                let popover_c = popover.clone();
                let term_copy = term.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    crate::vte_reference::copy_selection(&term_copy);
                });
                vbox.append(&item);
            }

            // Paste
            {
                let item = make_item("Paste");
                crate::block_view::shortcut_hints::decorate_with_map(
                    &item,
                    &ui.keybinding_map.borrow(),
                    Action::Paste,
                );
                let popover_c = popover.clone();
                let ui_paste = ui.clone();
                let term_paste_target = term.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    // In block mode the visible VTE is not attached to the shell
                    // PTY.  Use the same view-aware path as Ctrl+Shift+V so
                    // multiline and bracketed paste reach the real session. Focus
                    // the clicked surface first so VTE split panes keep their
                    // existing "paste into this pane" behavior.
                    term_paste_target.grab_focus();
                    ui_paste.execute_action(Action::Paste);
                });
                vbox.append(&item);
            }

            // Split Right
            {
                let item = make_item("Split Right");
                crate::block_view::shortcut_hints::decorate_with_map(
                    &item,
                    &ui.keybinding_map.borrow(),
                    Action::SplitHorizontal,
                );
                let popover_c = popover.clone();
                let ui_split_h = ui.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_split_h.split_current(Orientation::Horizontal);
                });
                vbox.append(&item);
            }

            // Split Down
            {
                let item = make_item("Split Down");
                crate::block_view::shortcut_hints::decorate_with_map(
                    &item,
                    &ui.keybinding_map.borrow(),
                    Action::SplitVertical,
                );
                let popover_c = popover.clone();
                let ui_split_v = ui.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_split_v.split_current(Orientation::Vertical);
                });
                vbox.append(&item);
            }

            // New Tab
            {
                let item = make_item("New Tab");
                crate::block_view::shortcut_hints::decorate_with_map(
                    &item,
                    &ui.keybinding_map.borrow(),
                    Action::NewTab,
                );
                let popover_c = popover.clone();
                let ui_new_tab = ui.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_new_tab.execute_action(Action::NewTab);
                });
                vbox.append(&item);
            }

            // Close Pane
            {
                let item = make_item("Close Pane");
                crate::block_view::shortcut_hints::decorate_with_map(
                    &item,
                    &ui.keybinding_map.borrow(),
                    Action::ClosePaneOrTab,
                );
                let popover_c = popover.clone();
                let ui_close = ui.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_close.execute_action(Action::ClosePaneOrTab);
                });
                vbox.append(&item);
            }

            // Remote connect items
            for h in &remote_hosts {
                let name = jterm_core::review_input::safe_inline_display(&h.name, 256);
                let item = make_item(&format!("Connect: {name}"));
                let popover_c = popover.clone();
                let ui_remote = ui.clone();
                let host = h.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_remote.connect_remote(&host);
                });
                vbox.append(&item);
            }

            // Open Link (only when a hyperlink is under the cursor)
            if let Some(uri) = link_uri {
                let item = make_item("Open Link");
                let popover_c = popover.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    open_uri(&uri);
                });
                vbox.append(&item);
            }

            popover.set_child(Some(&vbox));

            popover.connect_closed(move |p| {
                p.unparent();
            });

            popover.popup();
        });

        terminal.add_controller(right_click);
    }

    /// Workflows palette — fuzzy-filterable list of saved command
    /// templates from `~/.config/forge/workflows/`. Enter on a row
    /// either writes the command directly (no args) or opens an
    /// args-entry dialog. Same toggle-to-close model as the other
    /// palettes: re-pressing Ctrl+Shift+M with the palette open closes it.
    pub(crate) fn show_workflows_palette(&self) {
        let dialog_to_close = self.workflows_palette_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        let Some(pane) = self.current_pane_leaf() else {
            log::debug!("[workflows] no active terminal pane");
            return;
        };

        let library = self.workflow_library.snapshot().value;
        self.refresh_workflow_library();

        let dialog = adw::Dialog::builder()
            .title("Workflows")
            .content_width(620)
            .content_height(480)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);

        let header_bar = adw::HeaderBar::new();
        let filter_entry = SearchEntry::new();
        filter_entry.set_placeholder_text(Some("Filter workflows…"));
        filter_entry.set_hexpand(true);

        let list_box = ListBox::new();
        list_box.set_selection_mode(gtk4::SelectionMode::Single);
        list_box.add_css_class("boxed-list");
        list_box.set_margin_start(12);
        list_box.set_margin_end(12);
        list_box.set_margin_bottom(12);

        let picker = Rc::new(RefCell::new(crate::workflows::WorkflowPicker::new(
            library.as_ref().clone(),
            WORKFLOW_PALETTE_POLICY,
        )));
        let visible: Vec<_> = picker.borrow().filtered().into_iter().cloned().collect();
        render_workflow_palette_rows(&list_box, &visible);

        let empty_state = Label::new(Some("No matching workflows"));
        empty_state.set_halign(gtk4::Align::Center);
        empty_state.set_valign(gtk4::Align::Center);
        empty_state.set_vexpand(true);
        empty_state.set_wrap(true);
        empty_state.add_css_class("dim-label");
        empty_state.add_css_class("dialog-empty-state");

        let scrolled = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list_box)
            .build();

        let footer = gtk4::Box::new(Orientation::Horizontal, 10);
        footer.add_css_class("dialog-footer-hints");
        let nav_hint = Label::new(Some("↑↓ Navigate  ·  ↵ Select  ·  Esc Close"));
        nav_hint.set_hexpand(true);
        nav_hint.set_xalign(0.0);
        let count_label = Label::new(None);
        count_label.set_xalign(1.0);
        count_label.add_css_class("dialog-count");
        footer.append(&nav_hint);
        footer.append(&count_label);

        let sync_workflow_chrome = {
            let empty_state = empty_state.downgrade();
            let scrolled = scrolled.downgrade();
            let count_label = count_label.downgrade();
            Rc::new(move |count: usize| {
                let empty = count == 0;
                if let Some(label) = empty_state.upgrade() {
                    label.set_visible(empty);
                }
                if let Some(scroll) = scrolled.upgrade() {
                    scroll.set_visible(!empty);
                }
                if let Some(label) = count_label.upgrade() {
                    label.set_text(&match count {
                        0 => "0 workflows".to_string(),
                        1 => "1 workflow".to_string(),
                        n => format!("{n} workflows"),
                    });
                }
            })
        };
        sync_workflow_chrome(visible.len());

        let search_box = gtk4::Box::new(Orientation::Vertical, 0);
        filter_entry.set_margin_start(12);
        filter_entry.set_margin_end(12);
        filter_entry.set_margin_top(8);
        filter_entry.set_margin_bottom(8);
        search_box.append(&filter_entry);
        let load_status = Label::new(Some("Refreshing workflows…"));
        load_status.set_wrap(true);
        load_status.add_css_class("dim-label");
        search_box.append(&load_status);
        search_box.append(&empty_state);
        search_box.append(&scrolled);
        search_box.append(&footer);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&search_box));
        dialog.set_child(Some(&toolbar_view));

        let refresh_query = {
            let list_box = list_box.clone();
            let picker = picker.clone();
            let entry = filter_entry.downgrade();
            let sync_workflow_chrome = sync_workflow_chrome.clone();
            Rc::new(move || {
                let Some(entry) = entry.upgrade() else {
                    return;
                };
                let (normalized, visible) = {
                    let mut picker = picker.borrow_mut();
                    let changed = refresh_workflow_picker_query(&mut picker, entry.text().as_str());
                    let visible =
                        changed.then(|| picker.filtered().into_iter().cloned().collect::<Vec<_>>());
                    (picker.query().to_string(), visible)
                };
                // Complete the refresh in this call: normalization must not
                // depend on a second delayed search-changed signal.
                if entry.text().as_str() != normalized {
                    entry.set_text(&normalized);
                }
                if let Some(visible) = visible {
                    render_workflow_palette_rows(&list_box, &visible);
                    sync_workflow_chrome(visible.len());
                }
            })
        };
        {
            let refresh_query = refresh_query.clone();
            filter_entry.connect_search_changed(move |_| refresh_query());
        }

        // Pick is the only verb here: either write the command directly
        // (no args) or hand off to the args dialog. The row index resolves
        // against the same filtered snapshot the shared picker drew.
        let picker_for_pick = picker.clone();
        let ui_self = self.clone();
        let pane_for_pick = pane.clone();
        let pick = Rc::new(move |idx: usize| {
            let Some(wf) = picker_for_pick.borrow().workflow_at_filtered(idx).cloned() else {
                return;
            };
            if wf.args.is_empty() {
                // Through the template engine, like every other workflow: the
                // raw-template shortcut that used to live here is what made
                // forge's own literal-brace escape a no-op for zero-argument
                // workflows.
                ui_self.insert_workflow(&pane_for_pick, &wf);
            } else {
                ui_self.show_workflow_args_dialog(wf, pane_for_pick.clone());
            }
        });

        let pick_for_activate = pick.clone();
        let dialog_for_activate = dialog.clone();
        list_box.connect_row_activated(move |list, row| {
            let index = row.index();
            // A queued activation from a removed row belongs to the previous
            // library/query, never to the workflow now occupying that index.
            if index < 0 || list.row_at_index(index).as_ref() != Some(row) {
                return;
            }
            dialog_for_activate.force_close();
            pick_for_activate(index as usize);
        });

        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_ref = self.workflows_palette_dialog.clone();
        let list_box_for_key = list_box.clone();
        let dialog_for_key = dialog.clone();
        let pick_for_key = pick.clone();
        let picker_for_key = picker.clone();
        let refresh_query_for_key = refresh_query.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, state| {
            if keyval == Key::Escape
                || (matches!(keyval, Key::M | Key::m)
                    && state.contains(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK))
            {
                let dialog_to_close = dialog_ref.borrow_mut().take();
                if let Some(d) = dialog_to_close {
                    d.force_close();
                }
                return true.into();
            }
            if matches!(keyval, Key::Return | Key::KP_Enter) {
                // Accept the query visible now, before the debounced signal.
                refresh_query_for_key();
                if let Some(row) = list_box_for_key.selected_row() {
                    let idx = row.index() as usize;
                    dialog_for_key.force_close();
                    pick_for_key(idx);
                }
                return true.into();
            }
            if matches!(keyval, Key::Down | Key::Up) {
                let current = list_box_for_key
                    .selected_row()
                    .map(|row| row.index() as usize)
                    .unwrap_or(0);
                let next = {
                    let mut picker = picker_for_key.borrow_mut();
                    picker.select(current);
                    if keyval == Key::Down {
                        picker.select_next();
                    } else {
                        picker.select_prev();
                    }
                    picker.selected()
                };
                if let Some(row) = list_box_for_key.row_at_index(next as i32) {
                    list_box_for_key.select_row(Some(&row));
                    scroll_dialog_row_into_view(&list_box_for_key, &row);
                }
                return true.into();
            }
            let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
                && !state.intersects(
                    ModifierType::SHIFT_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK,
                );
            let jump_delta = match keyval {
                Key::Page_Down => Some(8isize),
                Key::Page_Up => Some(-8),
                Key::n | Key::N if ctrl_only => Some(1),
                Key::p | Key::P if ctrl_only => Some(-1),
                Key::Home if ctrl_only => Some(isize::MIN / 2),
                Key::End if ctrl_only => Some(isize::MAX / 2),
                _ => None,
            };
            if let Some(delta) = jump_delta {
                let len = picker_for_key.borrow().filtered().len();
                if len > 0 {
                    let current = list_box_for_key
                        .selected_row()
                        .map(|row| row.index() as isize)
                        .unwrap_or(0);
                    let next = current.saturating_add(delta).clamp(0, (len - 1) as isize) as usize;
                    picker_for_key.borrow_mut().select(next);
                    if let Some(row) = list_box_for_key.row_at_index(next as i32) {
                        list_box_for_key.select_row(Some(&row));
                        scroll_dialog_row_into_view(&list_box_for_key, &row);
                    }
                }
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        let dialog_ref = self.workflows_palette_dialog.clone();
        dialog.connect_closed(move |_| {
            *dialog_ref.borrow_mut() = None;
        });

        {
            let picker = picker.clone();
            let list = list_box.downgrade();
            let filter = filter_entry.downgrade();
            self.watch_workflow_library(&dialog, &load_status, library, move |workflows| {
                let (Some(list), Some(filter)) = (list.upgrade(), filter.upgrade()) else {
                    return;
                };
                let selected = list.selected_row().map(|row| row.index() as usize);
                let mut picker = picker.borrow_mut();
                let selected = replace_workflow_picker_library(
                    &mut picker,
                    workflows,
                    filter.text().as_str(),
                    selected,
                );
                let visible: Vec<_> = picker.filtered().into_iter().cloned().collect();
                render_workflow_palette_rows(&list, &visible);
                sync_workflow_chrome(visible.len());
                if let Some(row) = list.row_at_index(selected as i32) {
                    list.select_row(Some(&row));
                    scroll_dialog_row_into_view(&list, &row);
                }
            });
        }
        *self.workflows_palette_dialog.borrow_mut() = Some(dialog.clone());
        dialog.present(Some(&self.window));
        filter_entry.grab_focus();
    }

    /// Modal arg-entry dialog for a workflow. One row per argument, seeded
    /// from its declared default; "Insert command" renders and writes the
    /// resolved command into the live PTY (without a trailing newline — the
    /// user reviews and hits Enter). Cancel/Escape exits without touching the
    /// terminal.
    ///
    /// The fill state is a [`crate::workflows::ArgsForm`], not a
    /// `Vec<(String, Entry)>`, because the distinction it carries is the whole
    /// point: an argument whose file declares **no default** starts *unset*,
    /// not pre-seeded with `""`. Every UI in this family used to seed every
    /// declared argument with the empty string, which made `render()`'s
    /// missing-value guard unreachable from all four apps — `kill -9 {pid}`
    /// with an untouched Pid field inserted `kill -9 ` at the prompt. forge
    /// could not even have had that guard: its `WorkflowArg::default` was a
    /// `String`, so "no default" and "empty default" were the same value.
    pub(crate) fn show_workflow_args_dialog(
        &self,
        wf: crate::workflows::Workflow,
        pane: crate::ui::PaneLeaf,
    ) {
        let dialog = adw::Dialog::builder()
            .title(format!("Workflow: {}", wf.name))
            .content_width(520)
            .build();
        super::reference_shell::style_workspace_dialog(&dialog);
        let closed = workflow_dialog_closed(&dialog);

        let header_bar = adw::HeaderBar::new();
        let body = gtk4::Box::new(Orientation::Vertical, 8);
        body.set_margin_start(16);
        body.set_margin_end(16);
        body.set_margin_top(12);
        body.set_margin_bottom(12);

        if !wf.description.is_empty() {
            let desc = Label::new(Some(&wf.description));
            desc.set_xalign(0.0);
            desc.set_wrap(true);
            desc.add_css_class("dim-label");
            body.append(&desc);
        }

        // Preview of the template (so the user sees which placeholders
        // they're filling). Styled monospace code card, updated live.
        let preview = Label::new(Some(&wf.command));
        preview.set_xalign(0.0);
        preview.set_wrap(true);
        preview.set_selectable(true);
        preview.add_css_class("monospace");
        preview.add_css_class("workflow-preview-code");
        body.append(&preview);

        // Which rows are still outstanding, named before the user presses
        // Insert rather than as a failed render afterwards.
        let outstanding = Label::new(None);
        outstanding.set_xalign(0.0);
        outstanding.set_wrap(true);
        outstanding.add_css_class("workflow-missing-hint");

        let run_btn = gtk4::Button::with_label("Insert command");
        run_btn.add_css_class("suggested-action");
        run_btn.set_halign(gtk4::Align::End);
        run_btn.set_margin_top(8);

        let args = wf.args.clone();
        let form = Rc::new(RefCell::new(crate::workflows::ArgsForm::new(wf)));

        // The hint is advisory, and the button stays live behind it:
        // `missing()` is a superset — an argument the template never
        // references does not block the render — so `render()` remains the one
        // authority on whether this workflow can be inserted.
        let refresh_outstanding = Rc::new({
            let form = form.clone();
            let outstanding = outstanding.downgrade();
            let preview = preview.downgrade();
            move || {
                let form_ref = form.borrow();
                if let Some(preview) = preview.upgrade() {
                    preview.set_text(&workflow_live_preview(&form_ref));
                }
                if let Some(outstanding) = outstanding.upgrade() {
                    let names = form_ref.missing().join(", ");
                    outstanding.set_visible(!names.is_empty());
                    if !names.is_empty() {
                        outstanding.set_text(&format!("Still needs a value: {names}"));
                    }
                }
            }
        });

        // One row per argument, seeded from the form so an argument with no
        // declared default comes up visibly empty *and* unset.
        let mut first_entry: Option<adw::EntryRow> = None;
        for (index, arg) in args.iter().enumerate() {
            let seed = form.borrow().value(index).to_string();
            let title = if arg.default.is_some() {
                arg.name.clone()
            } else {
                format!("{} *", arg.name)
            };
            let row = adw::EntryRow::builder().title(&title).text(&seed).build();
            if first_entry.is_none() {
                first_entry = Some(row.clone());
            }
            if !arg.description.is_empty() {
                row.set_tooltip_text(Some(&arg.description));
            }
            let form_for_row = form.clone();
            let refresh_for_row = refresh_outstanding.clone();
            let programmatic_sync = Rc::new(Cell::new(false));
            let sync_for_row = programmatic_sync.clone();
            row.connect_changed(move |row| {
                record_workflow_arg_entry_change(
                    &mut form_for_row.borrow_mut(),
                    index,
                    row.text().as_str(),
                    sync_for_row.get(),
                );
                refresh_for_row();
            });
            let reset = gtk4::Button::with_label("Reset");
            reset.add_css_class("flat");
            reset.set_valign(gtk4::Align::Center);
            reset.set_tooltip_text(Some(if arg.default.is_some() {
                "Restore the workflow's declared default"
            } else {
                "Clear this value and mark it as required"
            }));
            let form_for_reset = form.clone();
            let row_for_reset = row.downgrade();
            let dialog_for_reset = dialog.downgrade();
            let closed_for_reset = closed.clone();
            let refresh_for_reset = refresh_outstanding.clone();
            let sync_for_reset = programmatic_sync.clone();
            reset.connect_clicked(move |_| {
                if workflow_dialog_if_open(&dialog_for_reset, &closed_for_reset).is_none() {
                    return;
                }
                let Some(row_for_reset) = row_for_reset.upgrade() else {
                    return;
                };
                // Drop the mutable borrow before `set_text`: changing the row
                // emits `changed`, whose callback borrows the same form.
                let value = {
                    let mut form = form_for_reset.borrow_mut();
                    form.clear(index);
                    form.value(index).to_string()
                };
                let previous = sync_for_reset.replace(true);
                row_for_reset.set_text(&value);
                sync_for_reset.set(previous);
                refresh_for_reset();
            });
            row.add_suffix(&reset);
            body.append(&row);
        }

        body.append(&outstanding);
        body.append(&run_btn);
        refresh_outstanding();

        let footer = gtk4::Box::new(Orientation::Horizontal, 8);
        footer.add_css_class("dialog-footer-hints");
        let hint = Label::new(Some(
            "Tab Next field  ·  Ctrl+↵ Insert for review  ·  Esc Cancel",
        ));
        hint.set_hexpand(true);
        hint.set_xalign(0.0);
        footer.append(&hint);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&body));
        toolbar_view.add_bottom_bar(&footer);
        dialog.set_child(Some(&toolbar_view));

        let form_for_run = form.clone();
        let pane_for_run = Some(pane.root_widget().downgrade());
        let ui_for_run = self.clone();
        let dialog_for_run = dialog.downgrade();
        let closed_for_run = closed.clone();
        run_btn.connect_clicked(move |_| {
            let Some(dialog_for_run) = workflow_dialog_if_open(&dialog_for_run, &closed_for_run)
            else {
                return;
            };
            let Some((pane_for_run, page_for_run)) =
                ui_for_run.workflow_input_target(&pane_for_run)
            else {
                ui_for_run.toast_overlay.add_toast(adw::Toast::new(
                    "Nothing was inserted: the workflow's original pane is no longer available.",
                ));
                return;
            };
            // `ArgsForm::render` re-validates the workflow, bounds and checks
            // every value, and puts the finished text back across
            // `review_input::validate`. The old path called `substitute`,
            // which is the lenient seam and validates neither its bindings nor
            // its output.
            // Rendered before the match, so no borrow is live across
            // `force_close()` — tearing the dialog down disposes the rows, and
            // a row that emitted `changed` on the way out would re-enter the
            // form mutably.
            let rendered = form_for_run.borrow().render();
            match rendered {
                Ok(resolved) => {
                    finish_workflow_insertion(
                        || ui_for_run.insert_review_text(&pane_for_run, &resolved),
                        || {
                            closed_for_run.set(true);
                            dialog_for_run.force_close();
                            if let Some(page) = ui_for_run.notebook.page_num(&page_for_run) {
                                ui_for_run.notebook.set_current_page(Some(page));
                            }
                            pane_for_run.grab_focus();
                        },
                    );
                }
                Err(error) => {
                    log::warn!("refusing unsafe or incomplete workflow render: {error}");
                    let alert =
                        adw::AlertDialog::new(Some("Command was not inserted"), Some(&error));
                    super::reference_shell::style_workspace_dialog(&alert);
                    alert.add_response("ok", "OK");
                    alert.set_default_response(Some("ok"));
                    alert.present(Some(&dialog_for_run));
                }
            }
        });

        // Escape closes; Ctrl+Enter from any field inserts the command for
        // keyboard-only operation. It deliberately never sends Enter to PTY.
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_for_key = dialog.downgrade();
        let closed_for_key = closed;
        let run_btn_for_key = run_btn.downgrade();
        let ui_for_key = self.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, state| {
            let Some(dialog_for_key) = workflow_dialog_if_open(&dialog_for_key, &closed_for_key)
            else {
                return false.into();
            };
            if keyval == Key::Escape {
                closed_for_key.set(true);
                dialog_for_key.force_close();
                return true.into();
            }
            if matches!(keyval, Key::Return | Key::KP_Enter)
                && state.contains(ModifierType::CONTROL_MASK)
            {
                if let Some(run_btn_for_key) = run_btn_for_key.upgrade() {
                    run_btn_for_key.emit_clicked();
                }
                return true.into();
            }
            if state.intersects(
                ModifierType::CONTROL_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK,
            ) {
                let action = crate::app::chord_from_gdk(keyval, state)
                    .and_then(|chord| ui_for_key.keybinding_map.borrow().lookup(&chord));
                if let Some(action @ (Action::PrevTab | Action::NextTab)) = action {
                    ui_for_key.execute_action(action);
                    return true.into();
                }
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        dialog.present(Some(&self.window));
        if let Some(entry) = first_entry {
            entry.grab_focus();
        } else {
            run_btn.grab_focus();
        }
    }

    fn workflow_input_target(
        &self,
        original: &Option<glib::WeakRef<gtk4::Widget>>,
    ) -> Option<(crate::ui::PaneLeaf, gtk4::Widget)> {
        let root = original.as_ref()?.upgrade()?;
        // A hidden tab remains a valid owner. Removed or replaced widgets
        // must never redirect the draft to the currently selected pane.
        let page = (0..self.notebook.n_pages())
            .filter_map(|index| self.notebook.nth_page(Some(index)))
            .find(|page| root == *page || root.is_ancestor(page))?;
        Some((crate::ui::PaneLeaf::from_widget(&root)?, page))
    }

    /// Read-only view of a completed record's bounded output snapshot:
    /// command identity plus outcome from the record, the snapshot text in a
    /// selectable, scrollable TextView. Deliberately not a terminal surface —
    /// nothing here replays bytes or accepts input.
    pub(crate) fn show_record_snapshot_dialog(&self, record_id: u64) {
        let Some(term_view) = self.current_term_view() else {
            return;
        };
        self.show_record_snapshot_dialog_for(&term_view, record_id);
    }

    /// A search result belongs to its captured pane even if that pane exits
    /// while the dialog is open. Never look up its record in the current pane.
    pub(super) fn show_record_snapshot_dialog_for(
        &self,
        term_view: &crate::block_view::TermView,
        record_id: u64,
    ) {
        let Some(view) = term_view.record_snapshot_view(record_id) else {
            // The budget can evict a snapshot between navigation and
            // presentation; answer with the honest message, not an empty pane.
            self.toast_overlay
                .add_toast(adw::Toast::new(record_snapshot_unavailable_message()));
            return;
        };

        let dialog = adw::Dialog::builder()
            .title(record_snapshot_dialog_title())
            .content_width(640)
            .content_height(480)
            .build();

        super::reference_shell::style_workspace_dialog(&dialog);
        let header_bar = adw::HeaderBar::new();

        if !view.cmd.is_empty() {
            let copy_cmd_btn = Button::with_label("Copy command");
            copy_cmd_btn.set_tooltip_text(Some("Copy the command to clipboard"));
            let cmd_text = view.cmd.clone();
            let copy_gen = Rc::new(Cell::new(0u64));
            copy_cmd_btn.connect_clicked(move |btn| {
                btn.clipboard().set_text(&cmd_text);
                let next_gen = copy_gen.get().wrapping_add(1);
                copy_gen.set(next_gen);
                btn.set_label("Copied ✓");
                btn.add_css_class("dialog-copied-feedback");
                let weak_btn = btn.downgrade();
                let copy_gen = copy_gen.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    if copy_gen.get() == next_gen {
                        if let Some(b) = weak_btn.upgrade() {
                            b.set_label("Copy command");
                            b.remove_css_class("dialog-copied-feedback");
                        }
                    }
                });
            });
            header_bar.pack_end(&copy_cmd_btn);
        }

        let copy_out_btn = Button::with_label("Copy output");
        copy_out_btn.set_tooltip_text(Some("Copy captured output snapshot to clipboard"));
        copy_out_btn.set_sensitive(!view.output.is_empty());
        {
            let out_text = view.output.clone();
            let copy_gen = Rc::new(Cell::new(0u64));
            copy_out_btn.connect_clicked(move |btn| {
                btn.clipboard().set_text(&out_text);
                let next_gen = copy_gen.get().wrapping_add(1);
                copy_gen.set(next_gen);
                btn.set_label("Copied ✓");
                btn.add_css_class("dialog-copied-feedback");
                let weak_btn = btn.downgrade();
                let copy_gen = copy_gen.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    if copy_gen.get() == next_gen {
                        if let Some(b) = weak_btn.upgrade() {
                            b.set_label("Copy output");
                            b.remove_css_class("dialog-copied-feedback");
                        }
                    }
                });
            });
        }
        header_bar.pack_end(&copy_out_btn);

        let body = gtk4::Box::new(Orientation::Vertical, 10);
        body.set_margin_start(16);
        body.set_margin_end(16);
        body.set_margin_top(12);
        body.set_margin_bottom(12);

        if !view.cmd.is_empty() {
            let command = Label::new(Some(&view.cmd));
            command.set_xalign(0.0);
            command.set_wrap(true);
            command.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            command.set_selectable(true);
            command.add_css_class("workflow-preview-code");
            body.append(&command);
        }

        let meta_row = gtk4::Box::new(Orientation::Horizontal, 8);
        let status = Label::new(Some(&record_snapshot_status_line(&view)));
        status.set_xalign(0.0);
        let status_class = match (view.is_background, view.exit_code) {
            (true, _) | (false, None) => "snapshot-status-muted",
            (false, Some(0)) => "snapshot-status-ok",
            (false, Some(_)) => "snapshot-status-err",
        };
        status.add_css_class(status_class);
        meta_row.append(&status);

        if let Some(note) = view.truncation_note() {
            let note_label = Label::new(Some(&note));
            note_label.set_xalign(0.0);
            note_label.set_wrap(true);
            note_label.add_css_class("workflow-missing-hint");
            meta_row.append(&note_label);
        }
        body.append(&meta_row);

        #[cfg(forge_shared_terminal)]
        body.append(jterm_gtk_view::DocumentView::new(&view.output).widget());

        #[cfg(not(forge_shared_terminal))]
        {
            let text = gtk4::TextView::new();
            text.buffer().set_text(&view.output);
            text.set_editable(false);
            text.set_monospace(true);
            text.set_top_margin(10);
            text.set_bottom_margin(10);
            text.set_left_margin(12);
            text.set_right_margin(12);
            let scrolled = ScrolledWindow::builder()
                .hscrollbar_policy(gtk4::PolicyType::Automatic)
                .vscrollbar_policy(gtk4::PolicyType::Automatic)
                .vexpand(true)
                .child(&text)
                .build();
            scrolled.add_css_class("snapshot-output-frame");
            body.append(&scrolled);
        }

        let footer = gtk4::Box::new(Orientation::Horizontal, 8);
        footer.add_css_class("dialog-footer-hints");
        let footer_hint = Label::new(Some("Select text or copy from header · Esc Close"));
        footer_hint.set_xalign(0.0);
        footer_hint.set_hexpand(true);
        footer.append(&footer_hint);

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&header_bar);
        toolbar_view.set_content(Some(&body));
        toolbar_view.add_bottom_bar(&footer);
        dialog.set_child(Some(&toolbar_view));

        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let dialog_for_key = dialog.clone();
        key_controller.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == Key::Escape {
                dialog_for_key.force_close();
                return true.into();
            }
            false.into()
        });
        dialog.add_controller(key_controller);

        dialog.present(Some(&self.window));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_text_picker_rows_disable_implicit_pango_markup() {
        let source = include_str!("dialogs.rs");
        for (start, end) in [
            (
                "fn render_workflow_palette_rows(",
                "fn preferences_group_title(",
            ),
            (
                "pub(crate) fn show_remote_picker(",
                "pub(crate) fn show_history_palette(",
            ),
            (
                "pub(crate) fn show_history_palette(",
                "pub(crate) fn close_cross_block_search(",
            ),
        ] {
            let section = source
                .split(start)
                .nth(1)
                .unwrap()
                .split(end)
                .next()
                .unwrap();
            let builder = section
                .split("let row = adw::ActionRow::builder()")
                .nth(1)
                .unwrap()
                .split(".build()")
                .next()
                .unwrap();
            assert!(
                builder.contains(".use_markup(false)"),
                "plain text row: {start}"
            );
        }
    }

    #[test]
    fn remote_host_delete_uses_one_complete_snapshot_after_reorder() {
        let expected = ("same name", "host-a", "port22");
        let unrelated = ("other", "host-b", "port22");
        let same_name_other = ("same name", "host-c", "port2222");
        let mut hosts = vec![unrelated, same_name_other, expected];
        assert!(super::remove_remote_host_snapshot(&mut hosts, &expected));
        assert_eq!(hosts, [unrelated, same_name_other]);
    }

    #[test]
    fn remote_host_delete_refuses_removed_edited_and_ambiguous_profiles() {
        let expected = ("same name", "host-a", "port22");
        for mut hosts in [
            vec![],
            vec![("same name", "replacement", "port22")],
            vec![("same name", "host-a", "port2222")],
            vec![expected, expected],
        ] {
            let unchanged = hosts.clone();
            assert!(!super::remove_remote_host_snapshot(&mut hosts, &expected));
            assert_eq!(hosts, unchanged);
        }
    }

    #[test]
    fn remote_host_delete_confirmation_captures_profile_and_has_no_name_fallback() {
        let source = include_str!("dialogs.rs");
        let delete = source
            .split_once("let expected_host = host.clone();")
            .unwrap()
            .1
            .split_once("group_for_hosts.add(&row);")
            .unwrap()
            .0;
        assert!(delete.contains("let expected_host = expected_host.clone();"));
        assert!(delete
            .contains("remove_remote_host_snapshot(&mut config.remote_hosts, &expected_host)"));
        assert!(!delete.contains("get(index)"));
        assert!(!delete.contains("retain("));
        assert!(
            delete.find("if let Some(previous_hosts)").unwrap()
                < delete.find("ui_for_response.persist_config()").unwrap()
        );
    }

    #[test]
    fn remote_host_edit_refuses_every_stale_list_without_mutation() {
        let expected = vec![1, 2];
        for mut current in [vec![3, 2], vec![2], vec![], vec![2, 1], vec![1, 2, 3]] {
            let unchanged = current.clone();
            for target in [Some(0), None] {
                assert_eq!(
                    super::apply_remote_host_edit(&mut current, &expected, target, 4),
                    Err(super::REMOTE_HOSTS_CHANGED)
                );
                assert_eq!(current, unchanged);
            }
        }
    }

    #[test]
    fn remote_host_edit_never_appends_for_a_missing_edit_target() {
        let mut current = vec![1];
        assert!(super::apply_remote_host_edit(&mut current, &[1], Some(1), 2).is_err());
        assert_eq!(current, [1]);
        super::apply_remote_host_edit(&mut current, &[1], Some(0), 2).unwrap();
        assert_eq!(current, [2]);
        super::apply_remote_host_edit(&mut current, &[2], None, 3).unwrap();
        assert_eq!(current, [2, 3]);
    }

    use super::{
        clear_cross_block_search_dialog_claim, cross_block_bookmark_confirmation,
        cross_block_bookmark_copy, cross_block_bookmark_unavailable_status,
        cross_block_bookmarked_empty_status, cross_block_enter_key_route,
        cross_block_focus_confirms_result, cross_block_jump_outcome,
        cross_block_refresh_selection_index, cross_block_search_compact_layout,
        cross_block_search_dialog_for_close, cross_block_search_dialog_title,
        cross_block_search_idle_status, cross_block_search_is_bookmark_shortcut,
        cross_block_search_is_plain_refresh_key, cross_block_search_jump_unavailable_status,
        cross_block_search_memory, cross_block_search_pending_status,
        cross_block_search_query_error, cross_block_search_refresh_status,
        cross_block_search_status, cross_block_selection_index, cross_block_should_step,
        finish_workflow_insertion, overlay_scan_status, preferences_group_title,
        record_snapshot_dialog_title, record_snapshot_status_line,
        record_snapshot_unavailable_message, record_workflow_arg_entry_change, remote_picker_guard,
        CrossBlockBookmarkKeyDecision, CrossBlockBookmarkKeyLatch, CrossBlockEnterKeyRoute,
        CrossBlockJumpOutcome, CrossBlockRefreshFrameDecision, CrossBlockRefreshFrameGate,
        CrossBlockRefreshKeyDecision, CrossBlockRefreshKeyLatch, CrossBlockSelectionAnchor,
        CrossBlockSelectionMove, CROSS_BLOCK_SEARCH_LIMIT, CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES,
        WORKFLOW_PALETTE_POLICY,
    };
    use crate::block_view::{
        BookmarkedSearchEmptyReason, CrossBlockHit, CrossBlockSearchOptions, CrossBlockSearchScope,
        RecordNavigationResult, RecordSnapshotView,
    };
    use crate::workflows::{ArgsForm, Workflow, WorkflowArg};

    fn cross_block_hit(block_id: u64) -> CrossBlockHit {
        CrossBlockHit {
            block_id,
            is_output: true,
            line_no: 1,
            line_text: format!("hit {block_id}"),
            cmd_preview: "cargo test".to_string(),
            exit_code: None,
            duration_ms: None,
            cwd: None,
            occurrence: 0,
        }
    }

    fn outcome_hit(
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        cwd: Option<&str>,
    ) -> CrossBlockHit {
        CrossBlockHit {
            block_id: 1,
            is_output: true,
            line_no: 1,
            line_text: "error[E0308]".to_string(),
            cmd_preview: "cargo build".to_string(),
            exit_code,
            duration_ms,
            cwd: cwd.map(str::to_string),
            occurrence: 0,
        }
    }

    /// Optional palette chrome must answer "which of these `cargo build`s
    /// failed" without visiting each one — success stays badge-free, and an
    /// empty record wears no suffix.
    #[test]
    fn outcome_suffix_reports_only_what_the_record_carried() {
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(
                Some(1),
                Some(2_400),
                Some("/srv/ci/work/forge")
            ))
            .as_deref(),
            Some("exit:1 · 2.4s · …/work/forge")
        );
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(Some(0), Some(2_400), None)).as_deref(),
            Some("2.4s"),
            "a success is the absence of an exit badge, not `exit:0`"
        );
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(None, None, None)),
            None,
            "a record with no outcome gets no suffix rather than an empty one"
        );
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(None, None, Some(""))),
            None,
            "an empty cwd is not a directory"
        );
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(Some(137), Some(2_400), None)).as_deref(),
            Some("exit:137 SIGKILL · 2.4s")
        );
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(Some(130), None, None)).as_deref(),
            Some("exit:130 · interrupted")
        );
        assert_eq!(
            super::hit_outcome_label(&outcome_hit(Some(148), None, None)).as_deref(),
            Some("exit:148 · suspended")
        );
        assert_eq!(
            super::hit_outcome_class(Some(148)),
            "block-status-interrupted"
        );
        assert_eq!(
            super::hit_outcome_class(Some(130)),
            "block-status-interrupted"
        );
        assert_eq!(super::hit_outcome_class(Some(137)), "block-status-bad");
        assert_eq!(super::hit_outcome_class(Some(0)), "block-status-ok");
        assert_eq!(
            super::hit_outcome_class(None),
            "block-status-ok",
            "missing exit stays success-class, matching the Block card"
        );
    }

    #[test]
    fn remote_picker_reports_safe_mode_and_empty_config() {
        assert_eq!(
            remote_picker_guard(true, 1),
            Err("Remote connections are disabled in safe mode.")
        );
        assert_eq!(
            remote_picker_guard(false, 0),
            Err("No remote hosts are configured. Add one in Settings → Remote Hosts.")
        );
        assert!(remote_picker_guard(false, 1).is_ok());
    }

    #[test]
    fn workflow_insertion_rejection_preserves_the_form() {
        let open = std::cell::Cell::new(true);
        let draft = std::cell::RefCell::new(String::from("keep these arguments"));
        let calls = std::cell::RefCell::new(Vec::new());
        finish_workflow_insertion(
            || {
                calls.borrow_mut().push("rejected");
                false
            },
            || {
                calls.borrow_mut().push("closed");
                open.set(false);
                draft.borrow_mut().clear();
            },
        );
        assert!(open.get());
        assert_eq!(*draft.borrow(), "keep these arguments");
        assert_eq!(*calls.borrow(), ["rejected"]);
    }

    #[test]
    fn workflow_insertion_acceptance_precedes_form_close() {
        let calls = std::cell::RefCell::new(Vec::new());
        finish_workflow_insertion(
            || {
                calls.borrow_mut().push("accepted");
                true
            },
            || calls.borrow_mut().push("closed"),
        );
        assert_eq!(*calls.borrow(), ["accepted", "closed"]);
    }

    #[test]
    fn workflow_form_callbacks_do_not_keep_dialog_rows_or_pane_alive() {
        let source = include_str!("dialogs.rs");
        let form = source
            .split("    pub(crate) fn show_workflow_args_dialog(")
            .nth(1)
            .unwrap()
            .split("    /// Read-only view of a completed record")
            .next()
            .unwrap();
        for weak in [
            "let row_for_reset = row.downgrade()",
            "let dialog_for_run = dialog.downgrade()",
            "let dialog_for_key = dialog.downgrade()",
            "let pane_for_run = Some(pane.root_widget().downgrade())",
        ] {
            assert!(form.contains(weak), "missing weak callback owner: {weak}");
        }
        assert!(!form.contains("let pane_for_run = pane.clone()"));
        assert!(form.contains("ui_for_run.workflow_input_target(&pane_for_run)"));
        let submit = form
            .split("run_btn.connect_clicked(move |_|")
            .nth(1)
            .unwrap();
        assert!(
            submit.find("workflow_dialog_if_open").unwrap() < submit.find(".render()").unwrap()
        );
        assert!(submit.find("workflow_input_target").unwrap() < submit.find(".render()").unwrap());
    }

    #[test]
    #[ignore = "requires an isolated GTK process and display"]
    fn workflow_form_weak_callbacks_release_closed_widgets() {
        use adw::prelude::*;
        use gtk4::glib;
        use libadwaita as adw;
        use std::cell::Cell;
        use std::rc::Rc;
        adw::init().expect("GTK/Adwaita display");
        let pump = || {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        // The production form has a mapped, allocated host and a focus owner
        // to restore. An empty default-sized host does not establish that
        // lifecycle for Adwaita's in-window sheet.
        let parent_focus = gtk4::Button::with_label("Original input target");
        let window = adw::Window::builder()
            .default_width(640)
            .default_height(480)
            .content(&parent_focus)
            .build();
        let dialog = adw::Dialog::new();
        let closed = super::workflow_dialog_closed(&dialog);
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let row = adw::EntryRow::new();
        let reset = gtk4::Button::with_label("Reset");
        row.add_suffix(&reset);
        body.append(&row);
        let insert = gtk4::Button::with_label("Insert");
        body.append(&insert);
        dialog.set_child(Some(&body));
        let weak_dialog = dialog.downgrade();
        let weak_row = row.downgrade();
        let calls = Rc::new(Cell::new(0));
        {
            let dialog = weak_dialog.clone();
            let closed = closed.clone();
            let calls = calls.clone();
            insert.connect_clicked(move |_| {
                if super::workflow_dialog_if_open(&dialog, &closed).is_some() {
                    calls.set(calls.get() + 1);
                }
            });
        }
        {
            let dialog = weak_dialog.clone();
            let closed = closed.clone();
            let row = weak_row.clone();
            reset.connect_clicked(move |_| {
                if super::workflow_dialog_if_open(&dialog, &closed).is_some() {
                    if let Some(row) = row.upgrade() {
                        row.set_text("reset");
                    }
                }
            });
        }
        window.present();
        assert!(parent_focus.grab_focus());
        let mapped_frames = Rc::new(Cell::new(0));
        let observed = mapped_frames.clone();
        dialog.add_tick_callback(move |_, _| {
            observed.set(observed.get() + 1);
            if observed.get() >= 3 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        dialog.present(Some(&window));
        // Focus can be assigned before Adwaita's opening callbacks finish.
        // Three mapped frames cover both internal map ticks regardless of
        // callback order, and pump returns outside their dispatch before close.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while mapped_frames.get() < 3 || dialog.focus().is_none() {
            assert!(std::time::Instant::now() < deadline, "form did not open");
            pump();
        }
        assert!(row.is_mapped());
        assert!(row.width() > 0 && row.height() > 0);
        insert.emit_clicked();
        assert_eq!(calls.get(), 1);
        row.set_text("retained");
        dialog.force_close();
        assert!(
            closed.get(),
            "close must retire callbacks before the animation"
        );
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&window).as_ref(),
            Some(parent_focus.upcast_ref::<gtk4::Widget>()),
            "close must return focus to the original host target"
        );
        insert.emit_clicked();
        assert_eq!(calls.get(), 1, "late submit after close must be inert");
        reset.emit_clicked();
        assert_eq!(row.text().as_str(), "retained", "late reset must be inert");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // Closing retires controls immediately; unparenting is the separate
        // end of the native animation. Do not mistake that host ownership for
        // an application signal cycle, or destroy the host to hide a cycle.
        while dialog.parent().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "closed form remained parented after its native close animation: mapped={}, focus_in_dialog={}",
                dialog.is_mapped(),
                gtk4::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|focus| focus.is_ancestor(&dialog))
            );
            pump();
        }
        drop((insert, reset, row, body, dialog));
        while weak_dialog.upgrade().is_some() || weak_row.upgrade().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "closed form leaked its widgets: dialog={:?}, row={:?}",
                weak_dialog.upgrade().map(|widget| (
                    widget.parent().is_some(),
                    widget.is_mapped(),
                    widget.ref_count()
                )),
                weak_row.upgrade().map(|widget| (
                    widget.parent().is_some(),
                    widget.is_mapped(),
                    widget.ref_count()
                )),
            );
            pump();
        }
        window.close();
    }

    #[test]
    fn workflow_form_completion_uses_the_captured_target_after_acceptance() {
        let source = include_str!("dialogs.rs");
        let form = source
            .split("pub(crate) fn show_workflow_args_dialog")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn show_record_snapshot_dialog")
            .next()
            .unwrap();
        let success = form
            .split("Ok(resolved) => {")
            .nth(1)
            .unwrap()
            .split("Err(error) => {")
            .next()
            .unwrap();
        let gate = success.find("finish_workflow_insertion(").unwrap();
        let insert = success
            .find("insert_review_text(&pane_for_run, &resolved)")
            .unwrap();
        let close = success.find("dialog_for_run.force_close()").unwrap();
        let focus = success.find("pane_for_run.grab_focus()").unwrap();
        assert!(gate < insert && insert < close && close < focus);
        assert!(!success.contains("current_pane"));
        assert!(!success.contains("write_input"));
    }

    #[test]
    fn workflow_reset_widget_sync_does_not_turn_unset_into_supplied_empty() {
        let workflow = Workflow {
            name: "Run".to_string(),
            description: String::new(),
            command: "run {target}".to_string(),
            tags: Vec::new(),
            shell: None,
            args: vec![WorkflowArg {
                name: "target".to_string(),
                description: String::new(),
                default: None,
            }],
            source_path: None,
        };
        let mut form = ArgsForm::new(workflow);
        form.set(0, "server");
        form.clear(0);
        assert!(!form.is_set(0));

        record_workflow_arg_entry_change(&mut form, 0, "", true);
        assert!(
            !form.is_set(0),
            "the synchronous GTK changed signal must preserve Unset"
        );
        record_workflow_arg_entry_change(&mut form, 0, "", false);
        assert!(
            form.is_set(0),
            "a real user edit is still recorded as supplied"
        );
    }

    #[test]
    fn history_query_refresh_changes_only_effective_filter_text() {
        assert_eq!(
            super::changed_history_query("", "ALPHA"),
            Some("alpha".to_string())
        );
        assert_eq!(super::changed_history_query("alpha", "AlPhA"), None);
        assert_eq!(
            super::changed_history_query("alpha", "zzzz-unmatched"),
            Some("zzzz-unmatched".to_string())
        );
        assert_eq!(
            super::changed_history_query("zzzz-unmatched", ""),
            Some(String::new())
        );
        assert_eq!(super::changed_history_query("", ""), None);
    }

    #[test]
    fn history_enter_refreshes_before_accepting_visible_row() {
        let source = include_str!("dialogs.rs");
        let palette = source
            .split("pub(crate) fn show_history_palette(")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn close_cross_block_search(")
            .next()
            .unwrap();
        let refresh = palette
            .split("let refresh_query = Rc::new(move |text: &str|")
            .nth(1)
            .unwrap()
            .split("// Paste the selected command")
            .next()
            .unwrap();
        assert!(refresh.contains("changed_history_query(&rendered_query.borrow(), text)"));
        assert!(refresh.contains("query.is_empty() || hay.contains(&query)"));
        assert!(refresh.contains("list_box_for_filter.unselect_all()"));
        assert!(!refresh.contains("filter_entry.clone()"));
        let enter = palette
            .split("if matches!(keyval, Key::Return | Key::KP_Enter) {")
            .nth(1)
            .unwrap()
            .split("if keyval == Key::Down")
            .next()
            .unwrap();
        assert!(
            enter
                .find("refresh_query_for_key(filter_for_key.text().as_str())")
                .unwrap()
                < enter.find("selected_row()").unwrap()
        );
        assert!(enter.contains(".filter(|row| row.is_visible())"));
        assert!(enter.find("if let Some(row)").unwrap() < enter.find("force_close()").unwrap());
        let paste = palette
            .split("let paste = {")
            .nth(1)
            .unwrap()
            .split("let paste_for_activate")
            .next()
            .unwrap();
        assert!(paste.contains("let pane = pane.clone();"));
        assert!(paste.contains("ui.insert_review_text(&pane, cmd)"));
        let mouse = palette
            .split("list_box.connect_row_activated")
            .nth(1)
            .unwrap()
            .split("let key_controller")
            .next()
            .unwrap();
        assert!(!mouse.contains("refresh_query"));
    }

    #[test]
    fn workflow_background_refresh_preserves_query_and_selected_source_path() {
        let make = |name: &str| Workflow {
            name: name.into(),
            description: String::new(),
            command: "echo done".into(),
            tags: Vec::new(),
            shell: None,
            args: Vec::new(),
            source_path: Some(std::path::PathBuf::from(format!("/w/{name}.toml"))),
        };
        let mut picker = crate::workflows::WorkflowPicker::new(
            vec![make("alpha"), make("beta")],
            WORKFLOW_PALETTE_POLICY,
        );
        let selected = super::replace_workflow_picker_library(
            &mut picker,
            &[make("new"), make("alpha"), make("beta")],
            "",
            Some(1),
        );
        assert_eq!(selected, 2);
        assert_eq!(picker.workflow_at_filtered(selected).unwrap().name, "beta");
        let selected = super::replace_workflow_picker_library(
            &mut picker,
            &[make("alpha"), make("beta")],
            "beta",
            Some(selected),
        );
        assert_eq!(picker.query(), "beta");
        assert_eq!(selected, 0);
        assert_eq!(picker.workflow_at_filtered(selected).unwrap().name, "beta");
        let selected = super::replace_workflow_picker_library(&mut picker, &[], "beta", Some(0));
        assert_eq!(selected, 0);
        assert!(picker.filtered().is_empty());
    }

    #[test]
    fn workflow_query_refresh_handles_fast_enter_and_preserves_unchanged_selection() {
        let entries = ["alpha", "beta"]
            .into_iter()
            .map(|name| Workflow {
                name: name.to_string(),
                description: String::new(),
                command: format!("echo {name}"),
                tags: Vec::new(),
                shell: None,
                args: Vec::new(),
                source_path: None,
            })
            .collect();
        let mut picker = crate::workflows::WorkflowPicker::new(entries, WORKFLOW_PALETTE_POLICY);
        picker.select(1);
        assert!(!super::refresh_workflow_picker_query(&mut picker, ""));
        assert_eq!(picker.selected(), 1);
        assert!(super::refresh_workflow_picker_query(&mut picker, "alpha\n"));
        assert_eq!(picker.query(), "alpha");
        assert_eq!(picker.workflow_at_filtered(0).unwrap().name, "alpha");
        assert!(!super::refresh_workflow_picker_query(&mut picker, "alpha"));
        assert!(super::refresh_workflow_picker_query(
            &mut picker,
            "zzzz-unmatched"
        ));
        assert!(picker.workflow_at_filtered(0).is_none());
        assert!(super::refresh_workflow_picker_query(&mut picker, ""));
        picker.select(1);
        assert!(!super::refresh_workflow_picker_query(&mut picker, "\n"));
        assert_eq!(picker.query(), "");
        assert_eq!(
            picker.selected(),
            1,
            "normalization-only notification preserves selection"
        );
    }

    #[test]
    fn workflow_enter_refreshes_visible_query_before_selection_and_close() {
        let source = include_str!("dialogs.rs");
        let palette = source
            .split("pub(crate) fn show_workflows_palette(")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn show_workflow_args_dialog(")
            .next()
            .unwrap();
        let refresh = palette
            .split("let refresh_query = {")
            .nth(1)
            .unwrap()
            .split("// Pick is the only verb here:")
            .next()
            .unwrap();
        assert!(
            refresh.contains("refresh_workflow_picker_query(&mut picker, entry.text().as_str())")
        );
        assert!(refresh.contains("if let Some(visible) = visible"));
        assert!(refresh.contains("let entry = filter_entry.downgrade();"));
        let normalization = refresh
            .split("if entry.text().as_str() != normalized")
            .nth(1)
            .unwrap()
            .split("if let Some(visible)")
            .next()
            .unwrap();
        assert!(
            !normalization.contains("return;"),
            "normalization must finish in the same refresh"
        );
        let enter = palette
            .split("if matches!(keyval, Key::Return | Key::KP_Enter) {")
            .nth(1)
            .unwrap()
            .split("if matches!(keyval, Key::Down | Key::Up)")
            .next()
            .unwrap();
        assert!(
            enter.find("refresh_query_for_key()").unwrap() < enter.find("selected_row()").unwrap()
        );
        assert!(enter.find("if let Some(row)").unwrap() < enter.find("force_close()").unwrap());
        let mouse = palette
            .split("list_box.connect_row_activated")
            .nth(1)
            .unwrap()
            .split("let key_controller")
            .next()
            .unwrap();
        assert!(!mouse.contains("refresh_query"));
    }

    #[test]
    fn standalone_workflow_picker_keeps_forge_search_with_a_drawn_row_cap() {
        assert_eq!(WORKFLOW_PALETTE_POLICY.max_results(), 15);
        assert!(WORKFLOW_PALETTE_POLICY.search_command());

        let mut entries: Vec<_> = (0..20)
            .map(|index| crate::workflows::Workflow {
                name: format!("workflow-{index:02}"),
                description: String::new(),
                command: "echo ordinary".to_string(),
                tags: Vec::new(),
                shell: None,
                args: Vec::new(),
                source_path: None,
            })
            .collect();
        entries[19].command = "lsof -ti tcp:4321".to_string();

        let mut picker = crate::workflows::WorkflowPicker::new(entries, WORKFLOW_PALETTE_POLICY);
        assert_eq!(picker.filtered().len(), 15);
        picker.select_prev();
        assert_eq!(picker.selected(), 14, "navigation wraps within drawn rows");
        assert!(!picker.select(15), "an undrawn row cannot be selected");
        assert_eq!(picker.selected(), 14);

        // Forge intentionally retains command-template search. The newline
        // also observes the widget/programmatic query boundary used by the
        // actual SearchEntry callback.
        picker.set_query("lsof\n");
        assert_eq!(picker.query(), "lsof");
        assert_eq!(picker.selected(), 0, "query changes reset selection");
        assert_eq!(picker.filtered().len(), 1);
        assert_eq!(picker.filtered()[0].name, "workflow-19");
    }

    #[test]
    fn organism_availability_description_distinguishes_safe_off_and_on() {
        assert_eq!(
            super::organism_enabled_description(false, true),
            "Local, no-LLM companion for Block, Unified and traditional VTE panes"
        );
        assert_eq!(
            super::organism_enabled_description(false, false),
            "Off. Offline preview is still available below."
        );
        for enabled in [false, true] {
            assert_eq!(
                super::organism_enabled_description(true, enabled),
                "Unavailable in safe mode; offline preview is still available."
            );
        }
    }

    #[test]
    fn organism_availability_description_follows_accepted_controls_and_user_toggle() {
        let source = include_str!("dialogs.rs");
        let sync = source
            .split("    fn sync(&self, enabled: bool,")
            .nth(1)
            .unwrap()
            .split("fn organism_enabled_description(")
            .next()
            .unwrap();
        assert!(sync.contains("organism_enabled_description(self.safe_mode, enabled)"));
        let settings = source
            .split(concat!(
                "    pub(crate) fn ",
                "toggle_settings_panel(&self) {"
            ))
            .nth(1)
            .unwrap();
        let row = settings
            .split(concat!(
                "let ascii_organism_row",
                " = adw::SwitchRow::builder()"
            ))
            .nth(1)
            .unwrap()
            .split("let ascii_organism_motion_model")
            .next()
            .unwrap();
        assert!(row.contains("organism_enabled_description("));
        assert!(row.contains("config.ascii_organism_enabled"));
        let toggle = settings
            .split("ascii_organism_row.connect_active_notify")
            .nth(1)
            .unwrap()
            .split("let controls_for_motion")
            .next()
            .unwrap();
        assert!(
            toggle.find("accepts_user_change()").unwrap()
                < toggle.find("organism_enabled_description(").unwrap()
        );
        assert!(toggle.contains("controls_for_enabled.safe_mode"));
    }

    #[test]
    fn preferences_group_titles_escape_pango_markup() {
        assert_eq!(
            preferences_group_title("AI & Agent <safe>").as_str(),
            "AI &amp; Agent &lt;safe&gt;"
        );
    }

    /// The palette must dispatch on the whole navigation ladder, not on
    /// "did it scroll": a record whose retained snapshot produced the hit is
    /// reachable, and only a record with neither location nor snapshot keeps
    /// the palette open with the unavailable status.
    #[test]
    fn cross_block_jump_dispatches_every_navigation_outcome() {
        assert_eq!(
            cross_block_jump_outcome(RecordNavigationResult::Navigated),
            CrossBlockJumpOutcome::Close
        );
        assert_eq!(
            cross_block_jump_outcome(RecordNavigationResult::SnapshotView { record_id: 42 }),
            CrossBlockJumpOutcome::ShowSnapshot(42)
        );
        assert_eq!(
            cross_block_jump_outcome(RecordNavigationResult::LocationUnavailable),
            CrossBlockJumpOutcome::KeepOpen
        );
        assert_eq!(
            cross_block_jump_outcome(RecordNavigationResult::NoMatchingRecord),
            CrossBlockJumpOutcome::KeepOpen
        );
        assert!(cross_block_should_step(CrossBlockJumpOutcome::Close, true));
        assert!(!cross_block_should_step(
            CrossBlockJumpOutcome::Close,
            false
        ));
        assert!(!cross_block_should_step(
            CrossBlockJumpOutcome::ShowSnapshot(42),
            true
        ));
        assert!(!cross_block_should_step(
            CrossBlockJumpOutcome::KeepOpen,
            true
        ));
    }

    #[test]
    fn cross_block_search_copy_stays_generic_and_consistent() {
        assert_eq!(cross_block_search_dialog_title(), "Search Blocks");
        assert_eq!(
            cross_block_search_idle_status(),
            "Browse blocks or type to search. F5 refreshes; Ctrl+Shift+B bookmarks; Shift+Enter jumps and advances."
        );
        assert_eq!(cross_block_search_pending_status(), "Searching blocks…");
        assert_eq!(cross_block_search_refresh_status(), "Refreshing blocks…");
        assert_eq!(cross_block_search_status(0, None, false), "No matches.");
        assert_eq!(
            overlay_scan_status(
                0,
                None,
                false,
                Some("No bookmarked blocks in retained history."),
                "needle",
            ),
            "No bookmarked blocks in retained history."
        );
        assert_eq!(
            overlay_scan_status(
                0,
                None,
                true,
                Some("No bookmarked blocks in retained history."),
                "needle",
            ),
            cross_block_search_status(0, None, true)
        );
        assert_eq!(
            cross_block_search_status(0, None, true),
            "No matches in the scanned prefix — history scan budget reached; narrow the scope or refine the query."
        );
        assert_eq!(
            cross_block_search_status(CROSS_BLOCK_SEARCH_LIMIT, None, false),
            "500 matching lines (capped) — refine your query."
        );
        assert_eq!(
            cross_block_search_status(37, None, false),
            "37 matching lines"
        );
        assert_eq!(
            cross_block_search_status(37, None, true),
            "37 matching lines (scan budget reached — later blocks not examined)"
        );
        assert_eq!(
            cross_block_search_status(1, Some(0), false),
            "1 of 1 matching line"
        );
        assert_eq!(
            cross_block_search_status(CROSS_BLOCK_SEARCH_LIMIT, Some(36), false),
            "37 of 500 matching lines (capped) — refine your query."
        );
        assert_eq!(
            cross_block_search_jump_unavailable_status(),
            "This result is searchable, but its exact terminal location is not available yet."
        );
    }

    #[test]
    fn cross_block_only_confirmation_focus_routes_enter_to_the_selected_result() {
        use gtk4::gdk::Key;

        for key in [Key::Return, Key::KP_Enter] {
            assert_eq!(
                cross_block_enter_key_route(key, true),
                CrossBlockEnterKeyRoute::ConfirmResult,
                "query and result-list focus preserve picker confirmation"
            );
            assert_eq!(
                cross_block_enter_key_route(key, false),
                CrossBlockEnterKeyRoute::Propagate,
                "every other focused widget, including header controls, owns Enter"
            );
        }
        assert_eq!(
            cross_block_enter_key_route(Key::space, true),
            CrossBlockEnterKeyRoute::Other,
            "non-Enter keys keep their normal widget routing"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn cross_block_enter_focus_classifier_allows_query_and_row_but_not_nested_or_header_controls() {
        use gtk4::prelude::*;

        gtk4::init().expect("GTK display");
        let query = gtk4::SearchEntry::new();
        let results = gtk4::ListBox::new();
        let row = gtk4::ListBoxRow::new();
        let bookmark = gtk4::ToggleButton::new();
        row.set_child(Some(&bookmark));
        results.append(&row);
        let close = gtk4::Button::from_icon_name("window-close-symbolic");
        let query_delegate = query.first_child().expect("SearchEntry text delegate");

        assert!(cross_block_focus_confirms_result(
            Some(query.upcast_ref()),
            &query,
            &results
        ));
        assert!(cross_block_focus_confirms_result(
            Some(&query_delegate),
            &query,
            &results
        ));
        assert!(cross_block_focus_confirms_result(
            Some(row.upcast_ref()),
            &query,
            &results
        ));
        assert!(!cross_block_focus_confirms_result(
            Some(bookmark.upcast_ref()),
            &query,
            &results
        ));
        assert!(!cross_block_focus_confirms_result(
            Some(close.upcast_ref()),
            &query,
            &results
        ));
        assert!(!cross_block_focus_confirms_result(None, &query, &results));
    }

    #[test]
    fn cross_block_search_manual_refresh_f5_modifier_matrix_is_strict() {
        use gtk4::gdk::{Key, ModifierType};

        let cases = [
            (ModifierType::empty(), true),
            // Lock state is not an action modifier, so Caps Lock must not
            // change whether an otherwise bare F5 refreshes.
            (ModifierType::LOCK_MASK, true),
            (ModifierType::CONTROL_MASK, false),
            (ModifierType::SHIFT_MASK, false),
            (ModifierType::ALT_MASK, false),
            (ModifierType::SUPER_MASK, false),
            (ModifierType::HYPER_MASK, false),
            (ModifierType::META_MASK, false),
            (ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK, false),
            (
                ModifierType::ALT_MASK | ModifierType::SUPER_MASK | ModifierType::LOCK_MASK,
                false,
            ),
        ];
        for (state, expected) in cases {
            assert_eq!(
                cross_block_search_is_plain_refresh_key(Key::F5, state),
                expected,
                "{state:?}"
            );
        }
        assert!(!cross_block_search_is_plain_refresh_key(
            Key::F6,
            ModifierType::empty()
        ));
    }

    #[test]
    fn cross_block_search_bookmark_shortcut_requires_the_exact_action_chord() {
        use gtk4::gdk::{Key, ModifierType};

        let chord = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
        assert!(cross_block_search_is_bookmark_shortcut(Key::b, chord));
        assert!(cross_block_search_is_bookmark_shortcut(
            Key::B,
            chord | ModifierType::LOCK_MASK
        ));
        for state in [
            ModifierType::CONTROL_MASK,
            ModifierType::SHIFT_MASK,
            chord | ModifierType::ALT_MASK,
            chord | ModifierType::SUPER_MASK,
            chord | ModifierType::META_MASK,
            chord | ModifierType::HYPER_MASK,
        ] {
            assert!(!cross_block_search_is_bookmark_shortcut(Key::b, state));
        }
        assert!(!cross_block_search_is_bookmark_shortcut(Key::n, chord));
    }

    #[test]
    fn cross_block_search_bookmark_shortcut_latches_the_physical_key() {
        use gtk4::gdk::{Key, ModifierType};
        use CrossBlockBookmarkKeyDecision::{Propagate, SuppressRepeat, Toggle};

        let chord = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
        let mut latch = CrossBlockBookmarkKeyLatch::default();
        assert_eq!(latch.press(Key::b, 56, chord), Toggle);
        assert_eq!(latch.press(Key::b, 56, chord), SuppressRepeat);
        assert_eq!(
            latch.press(Key::b, 56, ModifierType::empty()),
            SuppressRepeat,
            "releasing the modifiers while B is held must not type or toggle"
        );
        latch.release(55);
        assert_eq!(latch.press(Key::b, 56, chord), SuppressRepeat);
        latch.release(56);
        assert_eq!(latch.press(Key::b, 56, chord), Toggle);

        latch.reset();
        assert_eq!(latch.press(Key::b, 56, ModifierType::empty()), Propagate);
        assert_eq!(
            latch.press(Key::b, 56, ModifierType::empty()),
            Propagate,
            "plain query text keeps native auto-repeat"
        );

        latch.reset();
        assert_eq!(latch.press(Key::B, 56, ModifierType::SHIFT_MASK), Propagate);
        assert_eq!(
            latch.press(Key::B, 56, ModifierType::SHIFT_MASK),
            Propagate,
            "holding Shift+B must keep typing uppercase query text"
        );

        latch.reset();
        assert_eq!(
            latch.press(Key::b, 56, chord | ModifierType::ALT_MASK),
            Propagate
        );
        assert_eq!(
            latch.press(Key::b, 56, chord),
            Propagate,
            "a held invalid chord remains pass-through rather than becoming a late toggle"
        );
    }

    #[test]
    fn cross_block_search_bookmark_copy_exposes_both_actions() {
        assert_eq!(
            cross_block_bookmark_copy(false),
            ("☆", "Bookmark this block for this running session")
        );
        assert_eq!(
            cross_block_bookmark_copy(true),
            ("★", "Remove bookmark from this block")
        );
        assert_eq!(
            cross_block_bookmark_confirmation(false),
            "Removed bookmark."
        );
        assert_eq!(cross_block_bookmark_confirmation(true), "Bookmarked block.");
        assert_eq!(
            cross_block_bookmark_unavailable_status(),
            "That block is no longer retained."
        );
    }

    #[test]
    fn cross_block_search_bookmarked_empty_copy_names_the_failed_stage() {
        use BookmarkedSearchEmptyReason as Reason;

        assert_eq!(
            cross_block_bookmarked_empty_status(Reason::NoRetainedBookmarks),
            "No bookmarked blocks in retained history."
        );
        assert_eq!(
            cross_block_bookmarked_empty_status(Reason::MetadataMismatch),
            "No bookmarked blocks match all selected filters."
        );
        assert_eq!(
            cross_block_bookmarked_empty_status(Reason::NoRetainedTextInScope),
            "No bookmarked blocks with retained text in this scope."
        );
        assert_eq!(
            cross_block_bookmarked_empty_status(Reason::QueryNoMatches),
            "No matches in bookmarked blocks."
        );
    }

    #[test]
    fn cross_block_search_manual_refresh_latches_until_f5_release() {
        use gtk4::gdk::{Key, ModifierType};
        use CrossBlockRefreshKeyDecision::{Propagate, Refresh, SuppressRepeat};

        let mut latch = CrossBlockRefreshKeyLatch::default();
        assert_eq!(latch.press(Key::F5, ModifierType::empty()), Refresh);
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            SuppressRepeat,
            "key auto-repeat must not rebuild again"
        );
        latch.release(Key::F4);
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            SuppressRepeat,
            "only the F5 release clears its physical-key latch"
        );
        latch.release(Key::F5);
        assert_eq!(latch.press(Key::F5, ModifierType::empty()), Refresh);

        latch.reset();
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            Refresh,
            "leaving the dialog focus domain clears a missed-release latch"
        );

        for modifier in [
            ModifierType::CONTROL_MASK,
            ModifierType::SHIFT_MASK,
            ModifierType::ALT_MASK,
            ModifierType::SUPER_MASK,
            ModifierType::HYPER_MASK,
            ModifierType::META_MASK,
        ] {
            let mut latch = CrossBlockRefreshKeyLatch::default();
            assert_eq!(latch.press(Key::F5, modifier), Propagate);
            assert_eq!(
                latch.press(Key::F5, ModifierType::empty()),
                SuppressRepeat,
                "releasing {modifier:?} while F5 is held must not refresh"
            );
            latch.release(Key::F5);
            assert_eq!(latch.press(Key::F5, ModifierType::empty()), Refresh);
        }
    }

    #[test]
    fn cross_block_search_manual_refresh_crosses_a_painted_frame_before_rebuild() {
        use CrossBlockRefreshFrameDecision::{PaintStatus, Rebuild};

        let mut gate = CrossBlockRefreshFrameGate::default();
        assert_eq!(
            gate.tick(),
            PaintStatus,
            "the first frame must leave Refreshing blocks visible"
        );
        assert_eq!(gate.tick(), Rebuild);
        assert_eq!(
            gate.tick(),
            Rebuild,
            "a completed gate must never regress to its paint stage"
        );
    }

    #[test]
    fn cross_block_search_closed_callback_only_releases_its_own_claim() {
        let slot = std::cell::RefCell::new(Some(2_u8));

        assert!(!clear_cross_block_search_dialog_claim(&slot, &1));
        assert_eq!(
            *slot.borrow(),
            Some(2),
            "a stale close cannot clear a replacement"
        );
        assert!(clear_cross_block_search_dialog_claim(&slot, &2));
        assert_eq!(*slot.borrow(), None);
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn cross_block_search_close_borrows_the_gtk_dialog_without_releasing_its_slot() {
        gtk4::init().expect("GTK display");
        let old_dialog = libadwaita::Dialog::new();
        let replacement = libadwaita::Dialog::new();
        let slot = std::cell::RefCell::new(Some(old_dialog.clone()));

        let closing = cross_block_search_dialog_for_close(&slot).expect("claimed dialog");
        assert_eq!(closing, old_dialog);
        assert_eq!(slot.borrow().as_ref(), Some(&old_dialog));

        // A replacement cannot occur through production while the old claim
        // remains, but keep the callback identity-safe against future paths.
        *slot.borrow_mut() = Some(replacement.clone());
        assert!(!clear_cross_block_search_dialog_claim(&slot, &old_dialog));
        assert_eq!(slot.borrow().as_ref(), Some(&replacement));
        assert!(clear_cross_block_search_dialog_claim(&slot, &replacement));
        assert!(slot.borrow().is_none());
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn cross_block_search_compact_rows_are_inside_horizontal_scroller() {
        use gtk4::prelude::*;

        gtk4::init().expect("GTK display");
        let matching_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        let filter_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        let scroller = cross_block_search_compact_layout(&matching_row, &filter_row);

        assert_eq!(
            scroller.policy(),
            (gtk4::PolicyType::Automatic, gtk4::PolicyType::Never),
            "theme/font growth must scroll horizontally instead of clipping controls"
        );
        let viewport = scroller
            .child()
            .and_downcast::<gtk4::Viewport>()
            .expect("GTK must provide a viewport for the non-scrollable rows");
        let controls = viewport
            .child()
            .and_downcast::<gtk4::Box>()
            .expect("viewport must directly own the compact rows");
        assert_eq!(controls.orientation(), gtk4::Orientation::Vertical);
        let first = controls.first_child().expect("matching row");
        assert_eq!(first, matching_row.clone().upcast::<gtk4::Widget>());
        let second = first.next_sibling().expect("filter row");
        assert_eq!(second, filter_row.clone().upcast::<gtk4::Widget>());
        assert!(second.next_sibling().is_none(), "exactly two compact rows");
    }

    #[test]
    fn cross_block_selection_wraps_and_pages_within_bounds() {
        use CrossBlockSelectionMove as Move;

        assert_eq!(cross_block_selection_index(None, 0, Move::Next), None);
        assert_eq!(cross_block_selection_index(None, 37, Move::Next), Some(0));
        assert_eq!(
            cross_block_selection_index(None, 37, Move::Previous),
            Some(36)
        );
        assert_eq!(
            cross_block_selection_index(Some(36), 37, Move::Next),
            Some(0)
        );
        assert_eq!(
            cross_block_selection_index(Some(0), 37, Move::Previous),
            Some(36)
        );
        assert_eq!(
            cross_block_selection_index(Some(21), 37, Move::First),
            Some(0)
        );
        assert_eq!(
            cross_block_selection_index(Some(2), 37, Move::Last),
            Some(36)
        );
        assert_eq!(
            cross_block_selection_index(Some(23), 37, Move::PagePrevious),
            Some(13)
        );
        assert_eq!(
            cross_block_selection_index(Some(31), 37, Move::PageNext),
            Some(36)
        );
    }

    #[test]
    fn cross_block_refresh_preserves_identity_then_nearest_rank() {
        let selected = cross_block_hit(2);
        let anchor = CrossBlockSelectionAnchor {
            hit: selected.clone(),
            index: 1,
        };
        assert_eq!(
            cross_block_refresh_selection_index(
                &[cross_block_hit(4), cross_block_hit(3), selected],
                Some(&anchor),
            ),
            2,
            "the same stable hit wins even when its rank moves"
        );
        assert_eq!(
            cross_block_refresh_selection_index(
                &[cross_block_hit(4), cross_block_hit(3)],
                Some(&anchor),
            ),
            1,
            "an evicted hit keeps the closest surviving rank"
        );
        assert_eq!(
            cross_block_refresh_selection_index(&[cross_block_hit(4)], Some(&anchor)),
            0
        );
        assert_eq!(
            cross_block_refresh_selection_index(&[cross_block_hit(4)], None),
            0,
            "a new intent deliberately starts at the top"
        );
        assert_eq!(cross_block_refresh_selection_index(&[], Some(&anchor)), 0);
    }

    #[test]
    fn search_snapshot_keeps_the_captured_owner_and_never_falls_back() {
        let source = include_str!("dialogs.rs");
        let search = source
            .split("pub(crate) fn show_cross_block_search(")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn toggle_debug_dashboard(")
            .next()
            .unwrap();
        let jump = search
            .split("let jump = {")
            .nth(1)
            .unwrap()
            .split("let apply_jump_outcome = {")
            .next()
            .unwrap();
        assert!(jump.contains("let term_view = term_view.clone();"));
        assert!(jump.contains("term_view.navigate_to_record_id(hit.block_id, hit.is_output)"));
        let outcome = search
            .split("let apply_jump_outcome = {")
            .nth(1)
            .unwrap()
            .split("let jump_for_activate")
            .next()
            .unwrap();
        assert!(outcome.contains("let term_view = term_view.clone();"));
        assert!(outcome.contains("ui.show_record_snapshot_dialog_for(&term_view, record_id)"));
        assert!(!outcome.contains("current_term_view"));
        let explicit = source
            .split("    pub(super) fn show_record_snapshot_dialog_for(")
            .nth(1)
            .unwrap()
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .unwrap();
        assert!(explicit.contains("term_view.record_snapshot_view(record_id)"));
        assert!(!explicit.contains("current_term_view"));
        let absent = explicit
            .split("let Some(view) =")
            .nth(1)
            .unwrap()
            .split("let dialog =")
            .next()
            .unwrap();
        assert!(absent.contains("record_snapshot_unavailable_message()"));
        assert!(absent.contains("return;"));
        let wrapper = source
            .split("pub(crate) fn show_record_snapshot_dialog(")
            .nth(1)
            .unwrap()
            .split("    pub(super) fn show_record_snapshot_dialog_for(")
            .next()
            .unwrap();
        assert!(wrapper.contains("self.current_term_view()"));
        assert!(wrapper.contains("self.show_record_snapshot_dialog_for(&term_view, record_id)"));
    }

    /// The snapshot dialog's header values come from the completed record;
    /// unknown outcomes stay explicit and background output names itself.
    #[test]
    fn record_snapshot_dialog_copy_states_outcome_and_retention_honestly() {
        assert_eq!(record_snapshot_dialog_title(), "Output Snapshot");
        assert_eq!(
            record_snapshot_unavailable_message(),
            "This record's output snapshot is no longer retained."
        );

        let view = |exit_code, duration_ms, is_background| RecordSnapshotView {
            cmd: "cargo test".to_string(),
            exit_code,
            duration_ms,
            is_background,
            output: "ok".to_string(),
            truncated: false,
        };
        assert_eq!(
            record_snapshot_status_line(&view(Some(0), Some(1_500), false)),
            "Exit code 0 · 1.5s"
        );
        assert_eq!(
            record_snapshot_status_line(&view(None, None, false)),
            "Exit code unknown (the shell reported none)"
        );
        assert_eq!(
            record_snapshot_status_line(&view(None, Some(250), true)),
            "Background output · 250ms"
        );
    }

    #[test]
    fn cross_block_search_rejects_queries_over_eight_kibibytes() {
        assert_eq!(
            cross_block_search_query_error(&"x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES)),
            None
        );
        assert_eq!(
            cross_block_search_query_error(&"x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES + 1)),
            Some("Query is too long (maximum 8 KiB).")
        );
        assert_eq!(
            cross_block_search_query_error(&"界".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES / 3)),
            None
        );
        assert!(cross_block_search_query_error(
            &"界".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES / 3 + 1)
        )
        .is_some());
    }

    #[test]
    fn cross_block_search_memory_is_bounded_and_keeps_matching_intent() {
        let options = CrossBlockSearchOptions {
            case_sensitive: true,
            regex: true,
            whole_word: true,
        };
        let remembered = cross_block_search_memory(
            "needle",
            options,
            CrossBlockSearchScope::Output,
            true,
            true,
            true,
            true,
        );
        assert_eq!(remembered.query, "needle");
        assert_eq!(remembered.options, options);
        assert_eq!(remembered.scope, CrossBlockSearchScope::Output);
        assert!(remembered.failed_only);
        assert!(remembered.slow_only);
        assert!(remembered.background_only);
        assert!(remembered.bookmarked_only);

        let oversized = cross_block_search_memory(
            &"x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES + 1),
            options,
            CrossBlockSearchScope::Command,
            true,
            false,
            true,
            false,
        );
        assert!(oversized.query.is_empty());
        assert_eq!(oversized.options, options);
        assert_eq!(oversized.scope, CrossBlockSearchScope::Command);
        assert!(oversized.failed_only);
        assert!(!oversized.slow_only);
        assert!(oversized.background_only);
        assert!(!oversized.bookmarked_only);
        assert!(!super::CrossBlockSearchMemory::default().background_only);
        assert!(!super::CrossBlockSearchMemory::default().bookmarked_only);
    }
}

#[cfg(test)]
mod palette_activation_contract_tests {
    use super::*;
    #[test]
    fn stale_activation_never_calls_native_and_false_stays_unsuccessful() {
        use CrossBlockHighlightOutcome as Outcome;
        use CrossBlockHighlightPlan as Plan;
        let called = Cell::new(0);
        assert_eq!(
            cross_block_try_highlight(Plan::NativeHighlightAttempt, false, || {
                called.set(99);
                true
            }),
            Outcome::Unavailable
        );
        assert_eq!(
            cross_block_try_highlight(Plan::NavigatedWithoutHighlight, true, || {
                called.set(99);
                false
            }),
            Outcome::NavigatedWithoutHighlight
        );
        assert_eq!(
            cross_block_try_highlight(Plan::NavigatedWithoutHighlight, false, || {
                called.set(99);
                false
            }),
            Outcome::Unavailable
        );
        assert_eq!(
            cross_block_try_highlight(Plan::Unavailable, true, || {
                called.set(99);
                true
            }),
            Outcome::Unavailable
        );
        assert_eq!(called.get(), 0);
        assert_eq!(
            cross_block_try_highlight(Plan::NativeHighlightAttempt, true, || {
                called.set(called.get() + 1);
                false
            }),
            Outcome::Unavailable
        );
        assert_eq!(
            cross_block_try_highlight(Plan::NativeHighlightAttempt, true, || {
                called.set(called.get() + 1);
                true
            }),
            Outcome::Highlighted
        );
        assert_eq!(called.get(), 2);
    }
    #[test]
    fn missing_native_lease_is_not_a_metadata_navigation_lease() {
        assert_eq!(
            cross_block_highlight_plan(crate::block_view::CrossBlockRecordKind::Missing),
            CrossBlockHighlightPlan::Unavailable
        );
        assert_eq!(
            cross_block_highlight_plan(crate::block_view::CrossBlockRecordKind::MetadataRecord),
            CrossBlockHighlightPlan::NavigatedWithoutHighlight
        );
    }
    #[test]
    fn result_lease_rejects_query_options_and_generation_changes() {
        let version = crate::block_view::CrossBlockSearchVersion::default();
        let options = crate::block_view::CrossBlockSearchOptions {
            case_sensitive: true,
            regex: false,
            whole_word: false,
        };
        let query = ("needle".to_owned(), options);
        assert!(cross_block_results_are_current(
            Some(&query),
            Some((3, version)),
            "needle",
            options,
            3,
            version
        ));
        assert!(!cross_block_results_are_current(
            Some(&query),
            Some((3, version)),
            "new",
            options,
            3,
            version
        ));
        let changed = crate::block_view::CrossBlockSearchOptions {
            regex: true,
            ..options
        };
        assert!(!cross_block_results_are_current(
            Some(&query),
            Some((3, version)),
            "needle",
            changed,
            3,
            version
        ));
        assert!(!cross_block_results_are_current(
            Some(&query),
            Some((3, version)),
            "needle",
            options,
            4,
            version
        ));
    }
    #[test]
    fn palette_counts_lines_for_queries_and_records_for_filters() {
        assert_eq!(
            cross_block_search_status_for_query(2, None, false, "word"),
            "2 matching lines"
        );
        assert_eq!(
            cross_block_search_status_for_query(2, None, false, ""),
            "2 matching records"
        );
        assert_eq!(
            cross_block_search_status_for_query(1, Some(0), false, ""),
            "1 of 1 matching record"
        );
    }
}

#[cfg(test)]
mod native_palette_activation_tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated GTK process and display"]
    fn palette_activation_preserves_snapshot_unfold_failure_focus_and_stale_ownership() {
        gtk4::init().expect("GTK display");
        let pump = || {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
            while std::time::Instant::now() < until {
                while glib::MainContext::default().iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let seed = |view: &crate::block_view::TermView| {
            crate::block_view::palette_activation_test_feed(
                view,
                b"\x1b]133;A\x07$ \x1b]133;B\x07",
            );
            pump();
            crate::block_view::palette_activation_test_feed(view, b"printf needle\r\n\x1b]133;C\x07needle\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
            pump();
        };
        let options = crate::block_view::CrossBlockSearchOptions {
            case_sensitive: true,
            regex: false,
            whole_word: false,
        };
        let view =
            crate::block_view::palette_activation_test_view(crate::config::TerminalMode::Block);
        let window = gtk4::Window::builder()
            .default_width(700)
            .default_height(500)
            .child(&view.widget())
            .build();
        window.present();
        pump();
        seed(&view);
        let hits = view
            .cross_block_search_in_scope(
                "needle",
                options,
                crate::block_view::CrossBlockSearchScope::Output,
                10,
                &crate::block_view::BlockFilters::default(),
            )
            .unwrap()
            .hits;
        let hit = hits
            .first()
            .expect("production PTY completion creates output search row")
            .clone();
        assert_eq!(
            view.cross_block_record_kind(hit.block_id),
            crate::block_view::CrossBlockRecordKind::NativeRecord
        );

        let entry = SearchEntry::new();
        entry.set_text("needle");
        let status = Label::new(None);
        let list = ListBox::new();
        list.append(&Label::new(Some("needle")));
        let body = gtk4::Box::new(Orientation::Vertical, 0);
        body.append(&entry);
        body.append(&status);
        body.append(&list);
        let dialog = adw::Dialog::new();
        dialog.set_child(Some(&body));
        dialog.present(Some(&window));
        pump();
        let lease = view.cross_block_search_version();
        let generation = Rc::new(Cell::new(0));
        let fail = Rc::new(Cell::new(false));
        let calls = Rc::new(Cell::new(0));
        let outcome = Rc::new(Cell::new(CrossBlockJumpOutcome::KeepOpen));
        {
            let view = view.clone();
            let entry = entry.clone();
            let status = status.clone();
            let generation = generation.clone();
            let fail = fail.clone();
            let calls = calls.clone();
            let outcome = outcome.clone();
            list.connect_row_activated(move |_, _| {
                outcome.set(activate_cross_block_palette_hit(
                    cross_block_results_are_current(
                        Some(&("needle".to_owned(), options)),
                        Some((0, lease)),
                        entry.text().as_str(),
                        options,
                        generation.get(),
                        view.cross_block_search_version(),
                    ),
                    cross_block_highlight_plan(view.cross_block_record_kind(hit.block_id)),
                    true,
                    &status,
                    &entry,
                    || {
                        calls.set(calls.get() + 1);
                        view.navigate_to_record_id(hit.block_id, hit.is_output)
                    },
                    || {
                        calls.set(calls.get() + 1);
                        view.focus_match_in_block(
                            hit.block_id,
                            if fail.get() {
                                "absent-fixture-word"
                            } else {
                                "needle"
                            },
                            options,
                            hit.is_output,
                            hit.occurrence,
                        )
                    },
                ));
            });
        }
        let activate = || {
            list.emit_by_name::<()>("row-activated", &[&list.row_at_index(0).unwrap()]);
            pump();
        };
        activate();
        assert_eq!(
            outcome.get(),
            CrossBlockJumpOutcome::Close,
            "expanded native target succeeds"
        );
        assert!(view.set_all_blocks_collapsed(true) > 0);
        pump();
        assert_eq!(
            crate::block_view::palette_activation_test_collapsed(&view, hit.block_id),
            Some(true),
            "target is actually collapsed before activation"
        );
        activate();
        assert_eq!(
            crate::block_view::palette_activation_test_collapsed(&view, hit.block_id),
            Some(false),
            "activation actually unfolds the target"
        );
        assert_eq!(
            outcome.get(),
            CrossBlockJumpOutcome::Close,
            "one-time unfold preserves successful highlight"
        );
        activate();
        assert_eq!(
            outcome.get(),
            CrossBlockJumpOutcome::Close,
            "repeated expanded activation succeeds"
        );
        fail.set(true);
        activate();
        assert_eq!(outcome.get(), CrossBlockJumpOutcome::KeepOpen);
        assert!(dialog.is_visible());
        assert!(status.text().contains("Highlight unavailable"));
        // A Dialog presented from GtkWindow has its own native window.
        // Read the query's actual root, as production keyboard routing does.
        let query_root = entry.root().expect("presented query has a root");
        assert_ne!(&query_root, window.upcast_ref::<gtk4::Root>());
        let query_window = query_root
            .downcast_ref::<gtk4::Window>()
            .expect("dialog query root is a native window");
        assert!(query_window.is_mapped());
        eprintln!(
            "F01 palette focus: separate query root; mapped={}; active={}",
            query_window.is_mapped(),
            query_window.is_active()
        );
        let focused = query_root
            .focus()
            .expect("failed highlight restores query focus");
        let query = entry.upcast_ref::<gtk4::Widget>();
        assert!(
            focused == *query || focused.is_ancestor(query),
            "failed highlight focuses the query entry, not the result list"
        );
        let before = calls.get();
        entry.set_text("new query before debounce");
        activate();
        assert_eq!(outcome.get(), CrossBlockJumpOutcome::KeepOpen);
        assert_eq!(
            calls.get(),
            before,
            "stale activation never navigates or highlights"
        );
        assert!(status.text().contains("Results changed"));
        entry.set_text("needle");
        generation.set(1);
        activate();
        assert_eq!(calls.get(), before, "new UI generation rejects old rows");
        generation.set(0);
        assert!(view.clear_blocks() > 0);
        assert_ne!(lease, view.cross_block_search_version());
        activate();
        assert_eq!(
            calls.get(),
            before,
            "retired finalized record rejects old rows"
        );
        dialog.force_close();
        window.close();
        pump();

        // An unmapped Unified view has retained metadata/snapshot but no
        // draw-proven zone projection. The actual backend returns SnapshotView.
        let unified =
            crate::block_view::palette_activation_test_view(crate::config::TerminalMode::Unified);
        seed(&unified);
        let hit = unified
            .cross_block_search_in_scope(
                "needle",
                options,
                crate::block_view::CrossBlockSearchScope::Output,
                10,
                &crate::block_view::BlockFilters::default(),
            )
            .unwrap()
            .hits
            .into_iter()
            .next()
            .unwrap();
        let plan = cross_block_highlight_plan(unified.cross_block_record_kind(hit.block_id));
        assert_eq!(plan, CrossBlockHighlightPlan::NavigatedWithoutHighlight);
        let outcome = activate_cross_block_palette_hit(
            true,
            plan,
            true,
            &status,
            &entry,
            || unified.navigate_to_record_id(hit.block_id, hit.is_output),
            || panic!("metadata snapshot must not invoke native highlighter"),
        );
        assert_eq!(outcome, CrossBlockJumpOutcome::ShowSnapshot(hit.block_id));
    }
}
