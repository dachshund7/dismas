// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The background of the player. With "Match Cover Art", it's lit by a glow
// of the cover's main color around the cover, and one of its second color
// toward the other corner, which fade out before the edges, into the
// window's tint (`set_stage_colors`). In fullscreen, it's a small blurred
// copy of the cover instead, scaled up to fill it, which fades into the
// next cover. That is blurred once per cover (`CoverImage::backdrop`) rather
// than drawn with a blur node, which the renderer could blur again over the
// whole screen each time the waveform or the time labels change

use std::cell::{Cell, RefCell};

use adw::{prelude::*, subclass::prelude::*};
use gtk::{gdk, glib, graphene, gsk};

use crate::cover_theme::{Oklab, StageColors, rgb};

// As long as the transition of the colors of the window
const FADE_MS: u32 = 350;

// Where the glow is centered without the cover to center it on, as a share
// of the width and the height
const FALLBACK_CENTER: (f32, f32) = (0.5, 0.34);

// One color of the glow, in OKLab, where it fades from one cover's to the
// next one's, and how opaque it is
#[derive(Clone, Copy, Debug, PartialEq)]
struct GlowColor {
    lab: Oklab,
    alpha: f32,
}

impl GlowColor {
    fn rgba(self, alpha: f32) -> gdk::RGBA {
        self.lab.lch().rgba(self.alpha * alpha)
    }
}

// The colors of the glow, the main one and the second, in the light color
// scheme and in the dark one
type Glow = [[GlowColor; 2]; 2];

fn glow_of(colors: &StageColors) -> Glow {
    let color = |color: &gdk::RGBA| GlowColor {
        lab: Oklab::from_srgb(rgb(color)),
        alpha: color.alpha(),
    };
    [
        colors.light.each_ref().map(color),
        colors.dark.each_ref().map(color),
    ]
}

// The same colors, transparent, to fade them in or out
fn faded(glow: Glow) -> Glow {
    glow.map(|pair| {
        pair.map(|color| GlowColor {
            alpha: 0.0,
            ..color
        })
    })
}

fn mix(from: Glow, to: Glow, t: f32) -> Glow {
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    std::array::from_fn(|scheme| {
        std::array::from_fn(|i| {
            let (a, b) = (from[scheme][i], to[scheme][i]);
            GlowColor {
                lab: Oklab {
                    l: lerp(a.lab.l, b.lab.l),
                    a: lerp(a.lab.a, b.lab.a),
                    b: lerp(a.lab.b, b.lab.b),
                },
                alpha: lerp(a.alpha, b.alpha),
            }
        })
    })
}

mod imp {
    use super::*;

    #[derive(Debug, Default, glib::Properties)]
    #[properties(wrapper_type = super::CoverBackdrop)]
    pub(crate) struct CoverBackdrop {
        pub(crate) texture: RefCell<Option<gdk::Texture>>,
        // The cover from before, which the new one fades in over
        pub(crate) previous: RefCell<Option<gdk::Texture>>,
        // How far the new cover has faded in, from 0 to 1
        pub(crate) fade: Cell<f64>,
        pub(crate) animation: RefCell<Option<adw::TimedAnimation>>,

        // The widget the glow is centered on, the cover
        #[property(get, set, nullable)]
        pub(crate) anchor: glib::WeakRef<gtk::Widget>,
        // The glow's colors, as `set_stage_colors` was last given them
        pub(super) stage: Cell<Option<Glow>>,
        // The glow's colors it fades from, and to, and how far it has
        pub(super) glow_from: Cell<Option<Glow>>,
        pub(super) glow_to: Cell<Option<Glow>>,
        pub(crate) glow_fade: Cell<f32>,
        pub(crate) glow_animation: RefCell<Option<adw::TimedAnimation>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoverBackdrop {
        const NAME: &'static str = "DismasCoverBackdrop";
        type Type = super::CoverBackdrop;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("coverbackdrop");
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for CoverBackdrop {
        fn constructed(&self) {
            self.parent_constructed();
            self.fade.set(1.0);
            self.glow_fade.set(1.0);
        }
    }

    // Over the CSS background, which shows without a cover, and under the
    // child
    impl WidgetImpl for CoverBackdrop {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (width, height) = (obj.width() as f32, obj.height() as f32);

            if !obj.has_css_class("fullscreen")
                && let Some(glow) = self.glow()
            {
                let colors = glow[usize::from(adw::StyleManager::default().is_dark())];
                self.draw_glow(snapshot, colors, width, height);
            }

            let fade = self.fade.get();
            if fade < 1.0
                && let Some(previous) = self.previous.borrow().as_ref()
            {
                draw_filling(snapshot, previous, width, height);
            }
            if let Some(texture) = self.texture.borrow().as_ref() {
                if fade < 1.0 {
                    snapshot.push_opacity(fade);
                }
                draw_filling(snapshot, texture, width, height);
                if fade < 1.0 {
                    snapshot.pop();
                }
            }

            self.parent_snapshot(snapshot);
        }
    }

    impl BinImpl for CoverBackdrop {}

    impl CoverBackdrop {
        // The glow's colors as drawn now, if it has any
        pub(super) fn glow(&self) -> Option<Glow> {
            let (from, to) = (self.glow_from.get()?, self.glow_to.get()?);
            Some(mix(from, to, self.glow_fade.get()))
        }

        // The glow of the main color around the cover, which is at its
        // strongest over the cover and about a third as strong at the
        // middle of the edges: the sidebar is tinted with the same hue, so
        // the player meets it with a soft step rather than a seam. The one
        // of the second color is toward the bottom of the other side, from
        // the side of the cover. The cover's place changes with the window,
        // the sidebar and zen mode, all of which draw the backdrop again
        fn draw_glow(
            &self,
            snapshot: &gtk::Snapshot,
            [primary, secondary]: [GlowColor; 2],
            width: f32,
            height: f32,
        ) {
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let obj = self.obj();
            // A hidden widget keeps the size it had
            let center = self
                .anchor
                .upgrade()
                .filter(|anchor| anchor.is_mapped() && anchor.width() > 0)
                .and_then(|anchor| anchor.compute_bounds(&*obj))
                .map_or(
                    graphene::Point::new(width * FALLBACK_CENTER.0, height * FALLBACK_CENTER.1),
                    |bounds| bounds.center(),
                );
            let bounds = graphene::Rect::new(0.0, 0.0, width, height);
            let longest = width.max(height);

            snapshot.append_radial_gradient(
                &bounds,
                &center,
                longest * 0.72,
                height * 0.58,
                0.0,
                1.0,
                &[
                    gsk::ColorStop::new(0.0, primary.rgba(1.0)),
                    gsk::ColorStop::new(0.4, primary.rgba(0.55)),
                    gsk::ColorStop::new(1.0, primary.rgba(0.0)),
                ],
            );

            // Toward the bottom corner on the other side from the start
            let x = if obj.direction() == gtk::TextDirection::Rtl {
                0.18
            } else {
                0.82
            };
            snapshot.append_radial_gradient(
                &bounds,
                &graphene::Point::new(width * x, height * 0.88),
                longest * 0.65,
                longest * 0.65,
                0.0,
                1.0,
                &[
                    gsk::ColorStop::new(0.0, secondary.rgba(0.65)),
                    gsk::ColorStop::new(1.0, secondary.rgba(0.0)),
                ],
            );
        }
    }
}

glib::wrapper! {
    pub(crate) struct CoverBackdrop(ObjectSubclass<imp::CoverBackdrop>)
        @extends gtk::Widget, adw::Bin,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl CoverBackdrop {
    // Fades the new cover in over the one before; without a cover, the one
    // before goes at once, as the player is no longer in fullscreen, or
    // the track has none
    pub(crate) fn set_texture(&self, texture: Option<&gdk::Texture>) {
        let imp = self.imp();
        if imp.texture.borrow().as_ref() == texture {
            return;
        }

        // A playing animation keeps itself alive, so it's paused rather
        // than only dropped
        if let Some(animation) = imp.animation.take() {
            animation.pause();
        }
        let previous = imp.texture.replace(texture.cloned());
        if texture.is_none() {
            imp.previous.take();
            imp.fade.set(1.0);
            self.queue_draw();
            return;
        }
        imp.previous.replace(previous);
        imp.fade.set(0.0);

        let target = adw::CallbackAnimationTarget::new(glib::clone!(
            #[weak(rename_to = backdrop)]
            self,
            move |value| {
                let imp = backdrop.imp();
                imp.fade.set(value);
                if value >= 1.0 {
                    imp.previous.take();
                }
                backdrop.queue_draw();
            }
        ));
        let animation = adw::TimedAnimation::builder()
            .widget(self)
            .value_from(0.0)
            .value_to(1.0)
            .duration(FADE_MS)
            .easing(adw::Easing::Ease)
            .target(&target)
            .build();
        imp.animation.replace(Some(animation.clone()));
        animation.play();
    }

    // Fades the glow into the colors of the new cover, from those drawn,
    // which can be partway from the cover before; without colors, as with
    // recoloring off, in high contrast or for a grey cover, it fades out.
    // The animation skips to its end when animations are off, or the
    // player isn't shown
    pub(crate) fn set_stage_colors(&self, colors: Option<StageColors>) {
        let imp = self.imp();
        let stage = colors.as_ref().map(glow_of);
        if imp.stage.get() == stage {
            return;
        }
        imp.stage.set(stage);

        if let Some(animation) = imp.glow_animation.take() {
            animation.pause();
        }
        let (from, to) = match (imp.glow(), stage) {
            (None, None) => return,
            (Some(drawn), Some(stage)) => (drawn, stage),
            (None, Some(stage)) => (faded(stage), stage),
            (Some(drawn), None) => (drawn, faded(drawn)),
        };
        imp.glow_from.set(Some(from));
        imp.glow_to.set(Some(to));
        imp.glow_fade.set(0.0);

        let target = adw::CallbackAnimationTarget::new(glib::clone!(
            #[weak(rename_to = backdrop)]
            self,
            move |value| {
                let imp = backdrop.imp();
                imp.glow_fade.set(value as f32);
                // Faded out, there's nothing left to draw
                if value >= 1.0 && imp.stage.get().is_none() {
                    imp.glow_from.set(None);
                    imp.glow_to.set(None);
                }
                backdrop.queue_draw();
            }
        ));
        let animation = adw::TimedAnimation::builder()
            .widget(self)
            .value_from(0.0)
            .value_to(1.0)
            .duration(FADE_MS)
            .easing(adw::Easing::EaseOutCubic)
            .target(&target)
            .build();
        imp.glow_animation.replace(Some(animation.clone()));
        animation.play();
    }
}

// Draws the texture over the whole area, at its own aspect ratio, cropping
// what goes past the edges
fn draw_filling(snapshot: &gtk::Snapshot, texture: &gdk::Texture, width: f32, height: f32) {
    let (texture_width, texture_height) = (texture.width() as f32, texture.height() as f32);
    if texture_width <= 0.0 || texture_height <= 0.0 {
        return;
    }
    let scale = (width / texture_width).max(height / texture_height);
    let (w, h) = (texture_width * scale, texture_height * scale);

    snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, width, height));
    snapshot.append_scaled_texture(
        texture,
        gsk::ScalingFilter::Linear,
        &graphene::Rect::new((width - w) / 2.0, (height - h) / 2.0, w, h),
    );
    snapshot.pop();
}

#[cfg(test)]
mod tests {
    use gtk::gdk;

    use super::{faded, glow_of, mix};
    use crate::cover_theme::StageColors;

    // The glow fades through OKLab from one cover's colors to the next,
    // and only its opacity changes as it fades in or out
    #[test]
    fn the_glow_fades_between_covers() {
        let red = gdk::RGBA::new(0.9, 0.8, 0.8, 1.0);
        let blue = gdk::RGBA::new(0.8, 0.8, 0.9, 1.0);
        let from = glow_of(&StageColors {
            light: [red, red],
            dark: [red, red],
        });
        let to = glow_of(&StageColors {
            light: [blue, blue],
            dark: [blue, blue],
        });
        assert_eq!(mix(from, to, 0.0), from);
        assert_eq!(mix(from, to, 1.0), to);
        let middle = mix(from, to, 0.5)[0][0];
        assert!((middle.lab.l - (from[0][0].lab.l + to[0][0].lab.l) / 2.0).abs() < 1e-6);

        let half = mix(faded(from), from, 0.5)[1][1];
        assert_eq!(half.lab, from[1][1].lab);
        assert!((half.alpha - 0.5).abs() < 1e-6);
        let color = from[0][0].rgba(1.0);
        assert!((color.red() - 0.9).abs() < 1e-3 && (color.blue() - 0.8).abs() < 1e-3);
    }
}
