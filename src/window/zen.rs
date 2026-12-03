// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use adw::prelude::AnimationExt;

use super::*;

// How long the window is left alone before the controls fade out
const ZEN_DELAY: Duration = Duration::from_secs(3);

// The controls fade out slowly, as the cover grows into their room, and
// come back quickly when they're wanted, as it shrinks back: fast at first,
// without jumping, then settling
const FADE_OUT_MS: u32 = 600;
const FADE_IN_MS: u32 = 300;

impl Window {
    // Zen mode: with the playlist hidden, the controls of the player fade out
    // once the pointer leaves the window, focused or not: with focus following
    // the pointer, the window keeps the focus when the pointer goes to an empty
    // part of the screen. They come back when the pointer enters the window,
    // when it gets the focus or a key, and on touchscreens with a tap. In
    // fullscreen, which the pointer can't leave, they always fade out once
    // the pointer stays still, and the pointer hides with them
    pub(super) fn setup_zen_mode(&self) {
        let imp = self.imp();

        // Entering and leaving the window. GTK can believe the pointer is
        // still over it once it's gone: a drag let go outside the window,
        // e.g. resizing it, puts the pointer back over the window, without a
        // leave to follow. So where the pointer is gets asked for, and
        // moving over the window brings the controls back, as it might not
        // count as entering it. Moving into a popover leaves the window and
        // enters it again at once, which the delay before fading out makes
        // up for, and moving over the popover keeps the controls there
        let motion = gtk::EventControllerMotion::new();
        // Before the widgets under the pointer, which can stop the motion
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        motion.connect_contains_pointer_notify(clone!(
            #[weak(rename_to = win)]
            self,
            move |_| win.update_zen()
        ));
        motion.connect_motion(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, x, y| {
                let imp = win.imp();
                // Each move starts the wait again; X11 can send a motion
                // without one, which doesn't count
                if win.is_fullscreen() {
                    if imp.zen_pointer.replace(Some((x, y))) != Some((x, y)) {
                        win.show_controls();
                        win.update_zen();
                    }
                } else if imp.zen_timeout.borrow().is_some() || imp.main_box.zen_progress() > 0.0 {
                    win.show_controls();
                }
            }
        ));
        self.add_controller(motion);

        // A tap brings the controls back, as touch has no pointer to enter
        // the window with, and the wait before fading them out starts again,
        // so they stay while they're used. Faded out, they don't take the
        // tap, see `block_while_faded()`, which sees it after the window:
        // whether they were is kept for it, as without animations they're
        // back at once
        let tap = gtk::GestureClick::new();
        tap.set_touch_only(true);
        tap.set_propagation_phase(gtk::PropagationPhase::Capture);
        tap.connect_pressed(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _, _, _| {
                win.imp().zen_tap_found_faded.set(win.controls_faded_out());
                win.show_controls();
                win.update_zen();
            }
        ));
        self.add_controller(tap.clone());

        for widget in self.fading_controls() {
            self.block_while_faded(&widget, &tap);
        }

        // A key brings the controls back too, and starts the wait again, as
        // moving the pointer does, so that Tab doesn't go through buttons
        // that can't be seen. Before the window's handler of Space and Home,
        // which stops them; GTK stops the accels' keys before either
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = win)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, _, _, _| {
                win.show_controls();
                win.update_zen();
                glib::Propagation::Proceed
            }
        ));
        self.add_controller(keys);

        // Getting the focus brings the controls back, for a while if the
        // pointer is elsewhere, e.g. with a keybinding of the window manager
        self.connect_is_active_notify(|win| {
            if win.is_active() {
                win.show_controls();
            }
            win.update_zen();
        });
        self.connect_playlist_visible_notify(Self::update_zen);
        self.connect_page_notify(Self::update_zen);
        self.connect_fullscreened_notify(|win| {
            win.show_controls();
            win.update_zen();
        });
        // In fullscreen, the controls stay while a menu of the player or a
        // dialog is open, as the pointer could stay still over them
        let control = &imp.playback_control;
        for button in [control.sleep_timer_button(), control.more_button()] {
            button.connect_active_notify(clone!(
                #[weak(rename_to = win)]
                self,
                move |_| win.update_zen()
            ));
        }
        adw::prelude::AdwApplicationWindowExt::connect_visible_dialog_notify(
            self,
            Self::update_zen,
        );
        // The wait starts again at each step of a resize, as dragging an edge
        // of the window has the pointer on the edge, outside the window. A
        // window resized by the window manager can also end up away from the
        // pointer without telling GTK the pointer left
        let resized = |win: &Self| {
            win.cancel_zen_timeout();
            win.update_zen();
        };
        self.connect_default_width_notify(resized);
        self.connect_default_height_notify(resized);
        imp.settings.connect_changed(
            Some("zen-mode"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| win.update_zen()
            ),
        );

        // A window hidden to play in the background comes back with its
        // controls
        self.connect_unmap(|win| {
            win.cancel_zen_timeout();
            if let Some(animation) = win.imp().zen_animation.take() {
                animation.pause();
            }
            win.set_zen_progress(0.0);
        });
    }

    // Faded out, the controls don't take clicks, taps or scrolls, which would
    // work buttons that can't be seen, and come back instead. They stay
    // targets of the pointer all the same: GTK looks for the widget under
    // the pointer only when it moves, before the window sees the move, so
    // the move that brings them back would find what's behind them, which
    // would take the clicks until the pointer moved again. A touch goes
    // by how the window's `tap` found them, as it brought them back first
    fn block_while_faded(&self, widget: &gtk::Widget, tap: &gtk::GestureClick) {
        let click = gtk::GestureClick::new();
        // Any button, and touch
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        click.connect_pressed(clone!(
            #[weak(rename_to = win)]
            self,
            #[weak]
            tap,
            move |gesture, _, _, _| {
                // A touch the tap took: a pointer has no sequence, and the
                // tap takes only the first finger
                let sequence = gesture.current_sequence();
                let faded = if sequence.is_some() && tap.handles_sequence(sequence.as_ref()) {
                    win.imp().zen_tap_found_faded.get()
                } else {
                    win.controls_faded_out()
                };
                if faded {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    win.show_controls();
                    win.update_zen();
                }
            }
        ));
        widget.add_controller(click);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll.connect_scroll(clone!(
            #[weak(rename_to = win)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, _, _| {
                if !win.controls_faded_out() {
                    return glib::Propagation::Proceed;
                }
                win.show_controls();
                win.update_zen();
                glib::Propagation::Stop
            }
        ));
        widget.add_controller(scroll);
    }

    fn controls_faded_out(&self) -> bool {
        self.imp().main_box.zen_progress() >= 1.0
    }

    // The controls that fade out in zen mode
    fn fading_controls(&self) -> impl Iterator<Item = gtk::Widget> {
        let imp = self.imp();
        std::iter::once(imp.player_header_bar.get().upcast()).chain(imp.main_box.controls())
    }

    // The tooltip of a control the pointer rests on as it fades out would
    // stay over the cover, as GTK hides it once the pointer leaves the
    // control, which a fade isn't. The controls let the pointer through for
    // as long as GTK looks again at what's under it, which then isn't
    // them; they take it again after, see `block_while_faded()`
    fn hide_faded_tooltip(&self) {
        let controls: Vec<(gtk::Widget, bool)> = self
            .fading_controls()
            .map(|widget| {
                let can_target = widget.can_target();
                (widget, can_target)
            })
            .collect();
        for (widget, _) in &controls {
            widget.set_can_target(false);
        }
        self.trigger_tooltip_query();
        for (widget, can_target) in &controls {
            widget.set_can_target(*can_target);
        }
    }

    // Whether the controls can fade out, on the player without the playlist:
    // in fullscreen, without a menu or a dialog open, and otherwise in zen
    // mode, with the pointer elsewhere
    fn is_left_alone(&self) -> bool {
        let imp = self.imp();
        if self.playlist_visible() || self.page() != "player" {
            return false;
        }
        if self.is_fullscreen() {
            !imp.playback_control.has_open_menu()
                && adw::prelude::AdwApplicationWindowExt::visible_dialog(self).is_none()
        } else {
            imp.settings.boolean("zen-mode") && self.pointer_widget().is_none()
        }
    }

    fn update_zen(&self) {
        if !self.is_left_alone() {
            self.show_controls();
            return;
        }

        let imp = self.imp();
        if imp.zen_timeout.borrow().is_some() || self.is_fading_out() {
            return;
        }
        let source = glib::timeout_add_local_once(
            ZEN_DELAY,
            clone!(
                #[weak(rename_to = win)]
                self,
                move || {
                    win.imp().zen_timeout.take();
                    if win.is_left_alone() {
                        win.animate_zen(true);
                    }
                }
            ),
        );
        imp.zen_timeout.replace(Some(source));
    }

    // Whether the controls are fading out, or have faded out
    fn is_fading_out(&self) -> bool {
        let imp = self.imp();
        match imp.zen_animation.borrow().as_ref() {
            Some(animation) if animation.state() == adw::AnimationState::Playing => {
                animation.value_to() == 1.0
            }
            _ => imp.main_box.zen_progress() == 1.0,
        }
    }

    fn show_controls(&self) {
        self.cancel_zen_timeout();
        self.animate_zen(false);
    }

    fn cancel_zen_timeout(&self) {
        if let Some(source) = self.imp().zen_timeout.take() {
            source.remove();
        }
    }

    // Fades the controls out or back in, from where they are
    fn animate_zen(&self, zen: bool) {
        let imp = self.imp();
        let to = if zen { 1.0 } else { 0.0 };
        if let Some(animation) = imp.zen_animation.borrow().as_ref()
            && animation.value_to() == to
            && animation.state() == adw::AnimationState::Playing
        {
            return;
        }
        // A playing animation keeps itself alive, so it's paused rather
        // than only dropped
        if let Some(animation) = imp.zen_animation.take() {
            animation.pause();
        }

        let from = imp.main_box.zen_progress();
        if from == to {
            return;
        }

        let target = adw::CallbackAnimationTarget::new(clone!(
            #[weak(rename_to = win)]
            self,
            move |value| win.set_zen_progress(value)
        ));
        let (duration, easing) = if zen {
            (FADE_OUT_MS, adw::Easing::EaseInOutCubic)
        } else {
            (FADE_IN_MS, adw::Easing::Ease)
        };
        let animation = adw::TimedAnimation::builder()
            .widget(&*imp.main_box)
            .value_from(from)
            .value_to(to)
            .duration(duration)
            .easing(easing)
            .target(&target)
            .build();
        imp.zen_animation.replace(Some(animation.clone()));
        animation.play();
    }

    fn set_zen_progress(&self, progress: f64) {
        let imp = self.imp();
        let faded = self.controls_faded_out();
        imp.main_box.set_zen_progress(progress);
        imp.player_header_bar.set_opacity(1.0 - progress);
        if !faded && self.controls_faded_out() {
            self.hide_faded_tooltip();
        }

        // In fullscreen, the pointer hides once the controls are gone
        let hide = progress >= 1.0 && self.is_fullscreen();
        if hide != self.cursor().is_some() {
            if hide {
                self.set_cursor_from_name(Some("none"));
            } else {
                self.set_cursor(None::<&gdk::Cursor>);
            }
        }
    }
}
