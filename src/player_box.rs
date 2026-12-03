// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::Cell;

use gtk::{glib, graphene, gsk, prelude::*, subclass::prelude::*};

use crate::{
    cover_picture::{LARGE_SIZE, MEDIUM_SIZE},
    track_cover::TrackCover,
};

// The space between the parts of the player
const SPACING: i32 = 6;

// The style class of the children that grow with the cover, past their
// natural width
const COVER_WIDTH: &str = "cover-width";

// The style class of the children that fade out in zen mode, which leaves
// the cover and the track details
const CONTROLS: &str = "player-controls";

// The space between the cover and the track details in zen mode, where the
// seek bar no longer is between them, and around them
const ZEN_SPACING: i32 = 18;
const ZEN_MARGIN: i32 = 32;

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct PlayerBox {
        // How far the player is into zen mode, from 0 to 1
        pub(crate) zen_progress: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlayerBox {
        const NAME: &'static str = "DismasPlayerBox";
        type Type = super::PlayerBox;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PlayerBox {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    // A vertical box for the player, which gives the cover the room that the
    // rest of the player leaves: the large cover if it fits, the medium one
    // if that fits, and none otherwise. When the rest of the player has
    // its natural height, the room left grows the large cover, e.g. in
    // fullscreen; otherwise the player stays centered around it
    // It's a widget rather than a GtkBox, as a GtkBox is laid out by its
    // layout manager, without calling size_allocate
    impl WidgetImpl for PlayerBox {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (min, nat) = if orientation == gtk::Orientation::Vertical {
                let children = self.measure_children(orientation, for_size);
                let (min, nat) = children
                    .iter()
                    .fold((0, 0), |(min, nat), (_, m, n)| (min + m, nat + n));
                (min + spacings(&children), nat + spacings(&children))
            } else {
                self.measure_children(orientation, -1)
                    .iter()
                    .fold((0, 0), |(min, nat), (_, m, n)| (min.max(*m), nat.max(*n)))
            };
            (min, nat, -1, -1)
        }

        // In zen mode, the cover and the track details go from where they
        // are with the controls to where they are without them, growing the
        // cover into the room the controls leave
        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let children = self.measure_children(gtk::Orientation::Vertical, width);
            let shown = shown_layout(&children, width, height);
            let zen = self.zen_progress.get();
            let zen_layout = (zen > 0.0).then(|| self.zen_layout(&children, &shown, width, height));

            let mix =
                |from: i32, to: i32| (f64::from(from) + f64::from(to - from) * zen).round() as i32;
            for (i, (widget, _, _)) in children.iter().enumerate() {
                let (x, mut y, w, mut h) = shown[i];
                if let Some((zen_y, zen_h)) = zen_layout.as_ref().and_then(|layout| layout[i]) {
                    y = mix(y, zen_y);
                    h = mix(h, zen_h);
                }
                let transform =
                    gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                widget.allocate(w, h, -1, Some(transform));
            }
        }

        // The controls fade out under the cover and the track details, which
        // grow and move over the room they leave
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            for controls in [true, false] {
                let mut child = obj.first_child();
                while let Some(widget) = child {
                    if widget.has_css_class(CONTROLS) == controls {
                        obj.snapshot_child(&widget, snapshot);
                    }
                    child = widget.next_sibling();
                }
            }
        }
    }

    // Where the children go with the controls, and their sizes: x, y, width
    // and height
    fn shown_layout(
        children: &[(gtk::Widget, i32, i32)],
        width: i32,
        height: i32,
    ) -> Vec<(i32, i32, i32, i32)> {
        let spacings = spacings(children);
        let (others_min, others_nat) = children
            .iter()
            .filter(|(widget, _, _)| !widget.is::<TrackCover>())
            .fold((0, 0), |(min, nat), (_, m, n)| (min + m, nat + n));

        // The natural height of the cover is the one with the large
        // cover, and the minimum one is without the cover
        let room = height - spacings - others_min;
        let cover_height = children
            .iter()
            .find_map(|(widget, min, nat)| {
                widget.downcast_ref::<TrackCover>()?;
                let medium = nat - LARGE_SIZE + MEDIUM_SIZE;
                Some(if *nat <= room {
                    *nat
                } else if medium <= room {
                    medium
                } else {
                    *min
                })
            })
            .unwrap_or(0);

        // The rest of the player has its natural height if it fits
        let natural = cover_height + others_nat <= height - spacings;

        // The room left past the natural height of the large cover makes
        // it larger, as far as the width allows, and the waveform under
        // it as wide, so that their edges still line up
        let grow = children
            .iter()
            .find_map(|(widget, _, nat)| {
                widget.downcast_ref::<TrackCover>()?;
                if !natural || cover_height != *nat {
                    return Some(0);
                }
                let (_, nat_width, _, _) = widget.measure(gtk::Orientation::Horizontal, -1);
                let free = height - spacings - others_nat - nat;
                Some(free.min(width - nat_width).max(0))
            })
            .unwrap_or(0);

        let child_height = |widget: &gtk::Widget, min: i32, nat: i32| {
            if widget.is::<TrackCover>() {
                cover_height + grow
            } else if natural {
                nat
            } else {
                min
            }
        };

        let total = spacings
            + children
                .iter()
                .map(|(widget, min, nat)| child_height(widget, *min, *nat))
                .sum::<i32>();

        let mut y = ((height - total) / 2).max(0);
        children
            .iter()
            .map(|(widget, min, nat)| {
                let h = child_height(widget, *min, *nat);
                let (x, w) = if widget.has_css_class(COVER_WIDTH) {
                    let (_, nat_width, _, _) = widget.measure(gtk::Orientation::Horizontal, -1);
                    let w = (nat_width + grow).min(width);
                    ((width - w) / 2, w)
                } else {
                    (0, width)
                };
                let rect = (x, y, w, h);
                y += h + SPACING;
                rect
            })
            .collect()
    }

    impl PlayerBox {
        // Where the children that stay in zen mode go, and how tall they are:
        // in the middle of the parent, the toolbar view, as its header bar
        // fades out with the controls (what's above the box in it is the
        // header bar), with the cover as large as the room the track details
        // leave, and as the width allows. A cover too small to show stays
        // hidden. Only how the room is used changes, not the sizes the box
        // asks for, so the window's size limits stay
        fn zen_layout(
            &self,
            children: &[(gtk::Widget, i32, i32)],
            shown: &[(i32, i32, i32, i32)],
            width: i32,
            height: i32,
        ) -> Vec<Option<(i32, i32)>> {
            let above = self
                .obj()
                .parent()
                .map_or(0, |parent| (parent.height() - height).max(0));
            let staying: Vec<usize> = (0..children.len())
                .filter(|&i| !children[i].0.has_css_class(CONTROLS))
                .collect();
            let spacing = ZEN_SPACING * (staying.len() as i32 - 1).max(0);
            let mut heights: Vec<i32> = staying.iter().map(|&i| shown[i].3).collect();

            if let Some(k) = staying
                .iter()
                .position(|&i| children[i].0.is::<TrackCover>())
                && heights[k] > 0
            {
                let (cover, _, nat_height) = &children[staying[k]];
                let others: i32 = heights.iter().sum::<i32>() - heights[k];
                let room = height + above - 2 * ZEN_MARGIN - spacing - others;
                // The cover is a square, with room around it for its shadow
                let (_, nat_width, _, _) = cover.measure(gtk::Orientation::Horizontal, -1);
                let widest = width - 2 * ZEN_MARGIN - nat_width + nat_height;
                heights[k] = room.min(widest).max(heights[k]);
            }

            let total = heights.iter().sum::<i32>() + spacing;
            let mut y = (height + above - total) / 2 - above;
            let mut layout = vec![None; children.len()];
            for (k, &i) in staying.iter().enumerate() {
                layout[i] = Some((y, heights[k]));
                y += heights[k] + ZEN_SPACING;
            }
            layout
        }

        // The children to lay out, with their minimum and natural sizes
        fn measure_children(
            &self,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> Vec<(gtk::Widget, i32, i32)> {
            let mut children = Vec::new();
            let mut child = self.obj().first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if widget.should_layout() {
                    let (min, nat, _, _) = widget.measure(orientation, for_size);
                    children.push((widget, min, nat));
                }
            }
            children
        }
    }

    fn spacings(children: &[(gtk::Widget, i32, i32)]) -> i32 {
        SPACING * (children.len() as i32 - 1).max(0)
    }
}

glib::wrapper! {
    pub(crate) struct PlayerBox(ObjectSubclass<imp::PlayerBox>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PlayerBox {
    // Fades out the controls, from 0 to 1, as the cover and the track details
    // move to the middle; the window keeps them from being used once
    // they're faded out (`Window::block_while_faded()`)
    pub(crate) fn set_zen_progress(&self, progress: f64) {
        self.imp().zen_progress.set(progress);
        for widget in self.controls() {
            widget.set_opacity(1.0 - progress);
        }
        self.queue_allocate();
    }

    // The children that fade out in zen mode
    pub(crate) fn controls(&self) -> impl Iterator<Item = gtk::Widget> {
        std::iter::successors(self.first_child(), WidgetExt::next_sibling)
            .filter(|widget| widget.has_css_class(CONTROLS))
    }

    pub(crate) fn zen_progress(&self) -> f64 {
        self.imp().zen_progress.get()
    }
}
