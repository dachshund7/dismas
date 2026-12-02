// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

// Based on gnome-sound-recorder/src/waveform.js:
// - Copyright 2013 Meg Ford
// - Copyright 2022 Kavan Mevada
// Released under the terms of the LGPL 2.0 or later

use std::{
    cell::{Cell, OnceCell, RefCell},
    ops::DivAssign,
};

use adw::subclass::prelude::*;
use glib::clone;
use gtk::{gdk, glib, graphene, prelude::*};
use log::{debug, warn};

#[derive(Debug, PartialEq)]
pub(crate) struct PeakPair {
    pub(crate) left: f64,
    pub(crate) right: f64,
}

impl PeakPair {
    pub(crate) fn new(left: f64, right: f64) -> Self {
        Self { left, right }
    }
}

impl DivAssign<f64> for PeakPair {
    fn div_assign(&mut self, rhs: f64) {
        self.left /= rhs;
        self.right /= rhs;
    }
}

mod imp {
    use glib::subclass::Signal;
    use std::sync::LazyLock;

    use super::*;

    #[derive(Debug, Default, glib::Properties)]
    #[properties(wrapper_type = super::WaveformView)]
    pub(crate) struct WaveformView {
        #[property(get, set = Self::set_position, explicit_notify, minimum = 0.0, maximum = 1.0)]
        pub(crate) position: Cell<f64>,
        pub(crate) hover_position: Cell<Option<f64>>,
        // left and right channel peaks, normalised between 0 and 1
        pub(crate) peaks: RefCell<Option<Vec<PeakPair>>>,
        // The peaks to show once the current ones have gone down, while
        // they change; the change can be to no peaks
        pub(crate) next_peaks: RefCell<Option<Option<Vec<PeakPair>>>>,
        pub(crate) tick_id: RefCell<Option<gtk::TickCallbackId>>,
        pub(crate) first_frame_time: Cell<Option<i64>>,
        pub(crate) factor: Cell<Option<f64>>,
        // The color of the played bars, which the stylesheet makes the
        // accent color (`waveformview > played`). A custom property can't be
        // read from Rust, but a widget's color can, so it's the color of
        // this child, which takes no room and isn't presented to screen
        // readers. It's snapshotted with the bars, though it draws nothing,
        // so that a change of its color redraws them: GTK passes the redraw
        // of a child on to its parent only if the child was drawn since its
        // last one
        pub(crate) played: OnceCell<gtk::Widget>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaveformView {
        const NAME: &'static str = "DismasWaveformView";
        type Type = super::WaveformView;
        type ParentType = gtk::Widget;
        // So that screen readers get its value, and can set it
        type Interfaces = (gtk::AccessibleRange,);

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("waveformview");
            klass.set_accessible_role(gtk::AccessibleRole::Slider);
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for WaveformView {
        fn signals() -> &'static [Signal] {
            static SIGNALS: LazyLock<Vec<Signal>> = LazyLock::new(|| {
                vec![
                    Signal::builder("position-changed")
                        .param_types([f64::static_type()])
                        .build(),
                ]
            });

            SIGNALS.as_ref()
        }

        fn constructed(&self) {
            self.parent_constructed();

            self.obj().set_focusable(true);

            let played = glib::Object::builder::<gtk::Box>()
                .property("css-name", "played")
                .property("accessible-role", gtk::AccessibleRole::Presentation)
                .build();
            played.set_parent(&*self.obj());
            self.played.set(played.upcast()).unwrap();

            self.obj().setup_gesture();

            self.obj()
                .upcast_ref::<gtk::Accessible>()
                .update_property(&[
                    (gtk::accessible::Property::ValueMin(0.0)),
                    (gtk::accessible::Property::ValueMax(1.0)),
                    (gtk::accessible::Property::ValueNow(0.0)),
                ]);
        }

        fn dispose(&self) {
            if let Some(tick_id) = self.tick_id.replace(None) {
                tick_id.remove();
            }
            if let Some(played) = self.played.get() {
                played.unparent();
            }
        }
    }

    impl WaveformView {
        fn set_position(&self, position: f64) {
            let pos = position.clamp(0.0, 1.0);
            if self.position.replace(pos) == pos {
                return;
            }

            let obj = self.obj();
            obj.update_property(&[gtk::accessible::Property::ValueNow(pos)]);
            obj.queue_draw();
            obj.notify_position();
        }
    }

    impl AccessibleImpl for WaveformView {}

    impl AccessibleRangeImpl for WaveformView {
        fn set_current_value(&self, value: f64) -> bool {
            self.obj()
                .emit_by_name::<()>("position-changed", &[&value.clamp(0.0, 1.0)]);
            true
        }
    }

    impl WidgetImpl for WaveformView {
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            debug!("WaveformView::focus({direction:?})");
            let widget = self.obj();
            if !widget.is_focus() {
                widget.grab_focus();
                return true;
            }

            // The arrows seek, see `setup_gesture()`, rather than move the
            // focus out
            false
        }

        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => {
                    // We ask for as many samples we can fit within a 256 pixels wide area;
                    // the player can make it wider, along with the cover
                    if let Some(ref peaks) = *self.peaks.borrow() {
                        let n_peaks = peaks.len() as i32;
                        let width = i32::min(n_peaks * 4, 256);

                        (width, width, -1, -1)
                    } else {
                        (256, 256, -1, -1)
                    }
                }
                gtk::Orientation::Vertical => (48, 48, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, _width: i32, _height: i32, _baseline: i32) {
            if let Some(played) = self.played.get() {
                // GTK warns of a child allocated without being measured
                played.measure(gtk::Orientation::Horizontal, -1);
                played.allocate(0, 0, -1, None);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(played) = self.played.get() {
                self.obj().snapshot_child(played, snapshot);
            }
            let (x, w) = self.obj().bars_area();
            snapshot.save();
            snapshot.translate(&graphene::Point::new(x as f32, 0.0));
            self.snapshot_bars(snapshot, w as i32);
            snapshot.restore();
        }
    }

    impl WaveformView {
        fn snapshot_bars(&self, snapshot: &gtk::Snapshot, w: i32) {
            let widget = self.obj();
            let h = widget.height();
            if w == 0 || h == 0 {
                return;
            }

            // Our reference line
            let center_y = h as f32 / 2.0;

            // The played bars are in the accent color, and the bars up to
            // the pointer in a lighter one; the others are in the color of
            // the text, faint. In high contrast, the played bars are in
            // the color of the text too (`waveformview > played`)
            let hc = adw::StyleManager::default().is_high_contrast();

            let color = widget.color();
            let played_color = self.played.get().map_or(color, WidgetExt::color);
            let empty_opacity = if hc { 0.4 } else { 0.2 };
            let hover_opacity = if hc { 0.75 } else { 0.55 };

            let empty_color = gdk::RGBA::new(
                color.red(),
                color.green(),
                color.blue(),
                color.alpha() * empty_opacity,
            );

            let hover_color = gdk::RGBA::new(
                played_color.red(),
                played_color.green(),
                played_color.blue(),
                played_color.alpha() * hover_opacity,
            );
            let bar_color = |state| match state {
                BarState::Played => &played_color,
                BarState::Hovered => &hover_color,
                BarState::Unplayed => &empty_color,
            };

            let is_rtl = widget.direction() == gtk::TextDirection::Rtl;
            let bar_size = BAR_SIZE;
            let space_size = SPACE_SIZE;
            let block_size = bar_size + space_size;
            let available_width = w;
            let waveform_width = f64::from(w);
            let cursor_pos = cursors(
                self.position.get(),
                self.hover_position.get(),
                waveform_width,
                is_rtl,
            );

            if let Some(ref peaks) = *self.peaks.borrow() {
                let mut offset = if is_rtl { waveform_width } else { 0.0 };
                let mut samples = peaks.iter();
                for size in super::bar_sizes(peaks.len(), available_width) {
                    let mut accum = PeakPair::new(0.0, 0.0);
                    for sample in samples.by_ref().take(size) {
                        accum.left += sample.left;
                        accum.right += sample.right;
                    }
                    accum /= size as f64;

                    // Scale by half: left goes in the upper half of the
                    // available space, and right goes in the lower half
                    let mut left = accum.left / 2.0;
                    let mut right = accum.right / 2.0;

                    // We optionally apply the scaling factor computed
                    // during the animation
                    if let Some(factor) = self.factor.get() {
                        left *= factor.clamp(0.0, 1.0);
                        right *= factor.clamp(0.0, 1.0);
                    }

                    // The block rectangle, clamped to avoid overdrawing
                    let block = {
                        let x = if is_rtl {
                            offset as f32 - bar_size as f32
                        } else {
                            offset as f32
                        };
                        let y = f32::clamp(center_y - right as f32 * h as f32, 0.0, h as f32 / 2.0);
                        let width: f32 = 2.0;
                        let height = f32::clamp(
                            right as f32 * h as f32 + left as f32 * h as f32,
                            2.0,
                            h as f32,
                        );

                        graphene::Rect::new(x, y, width, height)
                    };

                    let state = bar_state(offset, cursor_pos, is_rtl);
                    snapshot.append_color(bar_color(state), &block);

                    if is_rtl {
                        offset -= f64::from(block_size);
                    } else {
                        offset += f64::from(block_size);
                    }
                }
            } else {
                // A flat line, until the peaks are ready, which still shows
                // the position
                let mut offset = space_size;
                while offset < w - space_size {
                    let x = offset as f32;
                    let y = center_y - 1.0;
                    let width = bar_size as f32;
                    let height: f32 = 2.0;
                    let edge = if is_rtl { offset + bar_size } else { offset };
                    let state = bar_state(f64::from(edge), cursor_pos, is_rtl);
                    snapshot
                        .append_color(bar_color(state), &graphene::Rect::new(x, y, width, height));

                    offset += block_size;
                }
            }
        }
    }
}

// Where a bar is: played, between the position and the hover position,
// or past both
#[derive(Clone, Copy, Debug, PartialEq)]
enum BarState {
    Played,
    Hovered,
    Unplayed,
}

// We have two cursors:
//
// 1. the state position, updated by the player
// 2. the hover position, updated by the motion controller
//
// The hover position may be behind the state position, if we are
// scrubbing backwards; or after the state position, if we are
// scrubbing forward.
//
// The area between the state position and the hover position is
// meant to be shown as a dimmed cursor color; the area between
// the start of the waveform and the state position is meant to be
// shown as a full cursor color; and the area between the hover
// position and the end of the waveform is meant to be shown as a
// current foreground color.
//
// The cursors are in pixels from the left, also right to left, where
// the start of the track is on the right; the hover position is a
// fraction of the width, from the left
fn cursors(position: f64, hover: Option<f64>, width: f64, is_rtl: bool) -> [f64; 2] {
    let position = if is_rtl { 1.0 - position } else { position };
    let mut cursor_pos = [position * width, position * width];
    if let Some(hover) = hover {
        if is_rtl {
            if hover <= position {
                cursor_pos[1] = hover * width;
            } else {
                cursor_pos[0] = hover * width;
            }
        } else if hover <= position {
            cursor_pos[0] = hover * width;
        } else {
            cursor_pos[1] = hover * width;
        }
    }
    cursor_pos
}

// The state of a bar from its leading edge: its left one, or its right
// one right to left
fn bar_state(edge: f64, cursor_pos: [f64; 2], is_rtl: bool) -> BarState {
    let (first, second) = if is_rtl {
        (edge > cursor_pos[0], edge > cursor_pos[1])
    } else {
        (edge < cursor_pos[0], edge < cursor_pos[1])
    };
    if first {
        BarState::Played
    } else if second {
        BarState::Hovered
    } else {
        BarState::Unplayed
    }
}

glib::wrapper! {
    pub(crate) struct WaveformView(ObjectSubclass<imp::WaveformView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleRange, gtk::Buildable, gtk::ConstraintTarget;
}

fn ease_out_cubic(t: f64) -> f64 {
    let p = t - 1.0;
    p * p * p + 1.0
}

impl Default for WaveformView {
    fn default() -> Self {
        glib::Object::new()
    }
}

// How far an arrow key seeks, as a share of the track
const KEY_STEP: f64 = 0.05;

const ANIMATION_USECS: f64 = 250_000.0;

// The width of a bar of the waveform, and of the space after it, in pixels
const BAR_SIZE: i32 = 2;
const SPACE_SIZE: i32 = 2;

// The loudest peak is drawn at the full height, but the peaks of a track
// quieter than this, -40 dB, are not scaled up past it, so that a silent
// track is drawn flat instead of filling the height
const PEAK_FLOOR: f64 = 0.01;

// Scales the peaks of each channel by the loudest one of that channel
fn normalize_peaks(peaks: &[(f64, f64)]) -> Vec<PeakPair> {
    let loudest =
        |channel: fn(&(f64, f64)) -> f64| peaks.iter().map(channel).fold(PEAK_FLOOR, f64::max);
    let (left, right) = (loudest(|p| p.0), loudest(|p| p.1));
    // Anything that isn't a number counts as silence
    let scale = |peak: f64, loudest: f64| {
        let scaled = peak / loudest;
        if scaled.is_nan() {
            0.0
        } else {
            scaled.clamp(0.0, 1.0)
        }
    };

    debug!("Peaks: {}", peaks.len());
    peaks
        .iter()
        .map(|p| PeakPair::new(scale(p.0, left), scale(p.1, right)))
        .collect()
}

impl WaveformView {
    fn setup_gesture(&self) {
        let drag_gesture = gtk::GestureDrag::new();
        drag_gesture.set_name(Some("waveform-drag"));
        drag_gesture.set_button(0);
        drag_gesture.connect_drag_begin(clone!(
            #[weak(rename_to = this)]
            self,
            move |gesture, start_x, _| {
                if !this.has_focus() {
                    this.grab_focus();
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                this.seek_to_coord(start_x);
            }
        ));
        drag_gesture.connect_drag_update(clone!(
            #[weak(rename_to = this)]
            self,
            move |gesture, offset_x, _| {
                if !this.has_focus() {
                    this.grab_focus();
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                this.seek_to_coord(gesture.start_point().unwrap().0 + offset_x);
            }
        ));
        self.add_controller(drag_gesture);

        let motion_gesture = gtk::EventControllerMotion::new();
        motion_gesture.set_name(Some("waveform-motion"));
        motion_gesture.connect_motion(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, x, _| {
                let (start, width) = this.bars_area();
                let position = ((x - start) / width).clamp(0.0, 1.0);
                this.imp().hover_position.replace(Some(position));
                this.queue_draw();
            }
        ));
        motion_gesture.connect_leave(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.imp().hover_position.replace(None);
                this.queue_draw();
            }
        ));
        self.add_controller(motion_gesture);

        // The arrows step through the track, as long as they're held, like
        // a slider's, and Home and End go to its start and its end. The
        // waveform is drawn from the right in right-to-left text, as the
        // pointer seeks it, so the arrows go the other way there. The keys
        // with modifiers are the window's, e.g. Ctrl+Right to seek forward
        let key_controller = gtk::EventControllerKey::new();
        key_controller.set_name(Some("waveform-key"));
        key_controller.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, keyval, _, state| {
                if !(state & gtk::accelerator_get_default_mod_mask()).is_empty() {
                    return glib::Propagation::Proceed;
                }
                let step = match this.direction() {
                    gtk::TextDirection::Rtl => -KEY_STEP,
                    _ => KEY_STEP,
                };
                let position = this.imp().position.get();
                let position = match keyval {
                    gdk::Key::Left | gdk::Key::KP_Left => position - step,
                    gdk::Key::Right | gdk::Key::KP_Right => position + step,
                    gdk::Key::Home | gdk::Key::KP_Home => 0.0,
                    gdk::Key::End | gdk::Key::KP_End => 1.0,
                    _ => return glib::Propagation::Proceed,
                };
                this.emit_by_name::<()>("position-changed", &[&position.clamp(0.0, 1.0)]);
                glib::Propagation::Stop
            }
        ));
        self.add_controller(key_controller);
    }

    // The start and the width of the part of the widget the bars are drawn
    // in: the bars of a track too short to fill the width are centered
    fn bars_area(&self) -> (f64, f64) {
        let width = f64::from(self.width());
        let bars = self
            .imp()
            .peaks
            .borrow()
            .as_ref()
            .filter(|peaks| !peaks.is_empty())
            .map_or(width, |peaks| (peaks.len() as f64 * 4.0).min(width));
        (((width - bars) / 2.0).floor(), bars)
    }

    fn seek_to_coord(&self, pos: f64) {
        let (start, width) = self.bars_area();
        let fraction = ((pos - start) / width).clamp(0.0, 1.0);
        let position = match self.direction() {
            gtk::TextDirection::Rtl => 1.0 - fraction,
            _ => fraction,
        };
        debug!("Seeking to coord {pos} (width: {width}, position: {position})");
        self.emit_by_name::<()>("position-changed", &[&position]);
    }

    pub(crate) fn set_peaks(&self, peaks: Option<Vec<(f64, f64)>>) {
        if let Some(tick_id) = self.imp().tick_id.replace(None) {
            tick_id.remove();
        }

        // Without any peak, e.g. for a track that couldn't be decoded, the
        // waveform is drawn flat
        let peak_pairs = peaks.filter(|p| !p.is_empty()).map(|p| normalize_peaks(&p));
        let enable_animations = self.settings().is_gtk_enable_animations();
        if !enable_animations {
            self.imp().next_peaks.replace(None);
            self.imp().factor.set(None);
            self.imp().peaks.replace(peak_pairs);
            self.queue_resize();
            return;
        }

        self.imp().next_peaks.replace(Some(peak_pairs));
        self.imp().factor.set(None);
        self.imp().first_frame_time.set(None);

        let tick_id = self.add_tick_callback(move |this, clock| {
            let frame_time = clock.frame_time();
            if let Some(first_frame_time) = this.imp().first_frame_time.get() {
                if frame_time < first_frame_time {
                    warn!("Frame clock going backwards");
                    return glib::ControlFlow::Continue;
                }

                let has_peaks = this.imp().peaks.borrow().is_some();
                let pending = this.imp().next_peaks.borrow().is_some();

                if has_peaks && pending {
                    // Animate the existing peaks to zero
                    let progress = 1.0 - ((frame_time - first_frame_time) as f64 / ANIMATION_USECS);
                    let delta = ease_out_cubic(progress);
                    if delta < 0.0 {
                        this.imp().peaks.replace(None);
                        this.imp().factor.replace(None);
                    } else {
                        this.imp().factor.replace(Some(delta));
                        this.queue_draw();
                    }
                } else if pending {
                    // Swap in the next peaks, which go up from zero; without
                    // any, the waveform stays flat
                    let next_peaks = this.imp().next_peaks.take().flatten();
                    let has_next_peaks = next_peaks.is_some();
                    this.imp().peaks.replace(next_peaks);
                    this.imp().first_frame_time.replace(None);
                    this.queue_resize();
                    if !has_next_peaks {
                        this.imp().factor.replace(None);
                        this.imp().tick_id.replace(None);
                        return glib::ControlFlow::Break;
                    }
                    this.imp().factor.replace(Some(0.0));
                } else if has_peaks {
                    // Animate the peaks from zero
                    let progress = (frame_time - first_frame_time) as f64 / ANIMATION_USECS;
                    let delta = ease_out_cubic(progress);
                    if delta > 1.0 {
                        // Animation complete
                        this.imp().factor.replace(None);
                        this.imp().first_frame_time.replace(None);
                        this.imp().tick_id.replace(None);
                        this.queue_resize();
                        return glib::ControlFlow::Break;
                    }
                    this.imp().factor.replace(Some(delta));
                    this.queue_draw();
                } else {
                    // No peaks
                    this.imp().factor.replace(None);
                    this.imp().tick_id.replace(None);
                    this.queue_resize();
                    return glib::ControlFlow::Break;
                }
            } else {
                this.imp().first_frame_time.replace(Some(frame_time));
            }
            glib::ControlFlow::Continue
        });

        self.imp().tick_id.replace(Some(tick_id));
        self.queue_resize();
    }

    pub(crate) fn connect_position_changed<F: Fn(&Self, f64) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_closure(
            "position-changed",
            false,
            glib::closure_local!(move |view: &Self, position: f64| f(view, position)),
        )
    }
}

// How many peaks each bar of a waveform as wide as `width` averages, from
// the first: one each, with the space between them, when they fit, else
// as many as fill each bar's width. The last bar takes what's left
fn bar_sizes(n_peaks: usize, width: i32) -> Vec<usize> {
    let block_size = BAR_SIZE + SPACE_SIZE;
    let pixels_per_peak = if i64::from(width) > n_peaks as i64 * i64::from(block_size) {
        f64::from(block_size)
    } else {
        (f64::from(width) / 2.0) / n_peaks as f64
    };
    let mut sizes = Vec::new();
    let mut pixels = 0.0;
    let mut in_bar = 0;
    for peak in 0..n_peaks {
        pixels += pixels_per_peak;
        in_bar += 1;
        if pixels >= f64::from(BAR_SIZE) || peak == n_peaks - 1 {
            sizes.push(in_bar);
            in_bar = 0;
            pixels -= f64::from(BAR_SIZE);
        }
    }
    sizes
}

#[cfg(test)]
mod tests {
    use super::{BarState, PeakPair, bar_sizes, bar_state, cursors, normalize_peaks};

    // When the bars just fit, each peak has its own; when they don't, each
    // bar averages as many as its width and the space after it take
    #[test]
    fn each_bar_averages_the_peaks_of_its_width() {
        assert_eq!(bar_sizes(3, 100), [1, 1, 1]);
        // 21 peaks in 84 pixels: 21 bars of 4, with their spaces
        assert_eq!(bar_sizes(21, 84), [1; 21]);
        assert_eq!(bar_sizes(8, 16), [2, 2, 2, 2]);
        assert_eq!(bar_sizes(7, 16), [2, 2, 2, 1]);
        assert!(bar_sizes(0, 100).is_empty());
    }

    #[test]
    fn channels_are_scaled_by_their_own_loudest_peak() {
        assert_eq!(
            normalize_peaks(&[(0.5, 0.1), (0.25, 0.05)]),
            [PeakPair::new(1.0, 1.0), PeakPair::new(0.5, 0.5)]
        );
    }

    // The states of the bars whose leading edges are at these pixels
    fn states(edges: &[f64], cursor_pos: [f64; 2], is_rtl: bool) -> Vec<BarState> {
        edges
            .iter()
            .map(|&edge| bar_state(edge, cursor_pos, is_rtl))
            .collect()
    }

    #[test]
    fn bars_before_the_position_are_played() {
        use BarState::*;
        let cursor_pos = cursors(0.5, None, 100.0, false);
        assert_eq!(cursor_pos, [50.0, 50.0]);
        assert_eq!(states(&[10.0, 60.0], cursor_pos, false), [Played, Unplayed]);
    }

    #[test]
    fn bars_up_to_the_hover_position_are_dimmed() {
        use BarState::*;
        // Ahead of the position
        let cursor_pos = cursors(0.5, Some(0.8), 100.0, false);
        assert_eq!(
            states(&[10.0, 60.0, 90.0], cursor_pos, false),
            [Played, Hovered, Unplayed]
        );

        // Behind it
        let cursor_pos = cursors(0.5, Some(0.2), 100.0, false);
        assert_eq!(
            states(&[10.0, 30.0, 60.0], cursor_pos, false),
            [Played, Hovered, Unplayed]
        );
    }

    #[test]
    fn right_to_left_the_played_bars_are_on_the_right() {
        use BarState::*;
        // A quarter of the track, from the right edge
        let cursor_pos = cursors(0.25, None, 100.0, true);
        assert_eq!(cursor_pos, [75.0, 75.0]);
        assert_eq!(states(&[90.0, 50.0], cursor_pos, true), [Played, Unplayed]);

        // Hovering ahead of the position, on its left
        let cursor_pos = cursors(0.25, Some(0.5), 100.0, true);
        assert_eq!(
            states(&[90.0, 60.0, 40.0], cursor_pos, true),
            [Played, Hovered, Unplayed]
        );

        // Hovering behind it, on its right
        let cursor_pos = cursors(0.25, Some(0.9), 100.0, true);
        assert_eq!(
            states(&[95.0, 80.0, 50.0], cursor_pos, true),
            [Played, Hovered, Unplayed]
        );
    }

    #[test]
    fn silence_stays_flat() {
        let peaks = normalize_peaks(&[(0.0, 0.0), (1e-35, f64::NAN)]);
        assert!(peaks.iter().all(|p| p.left < 1e-30 && p.right == 0.0));
    }
}
