// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The row of a work in the list of works: a line with its name, then,
// dimmed, what it arranges and the collection it's in, a heart if it's a
// favorite, the years it was composed in, and the number of its
// recordings. Under the line, once the work opens, the covers of its
// recordings

use super::{works::CoverRef, *};
use crate::{reveal_bin::RevealBin, tag_date::DateSpan};

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct WorkRow {
        pub(crate) line: gtk::Box,
        pub(crate) name: gtk::Label,
        pub(crate) heart: gtk::Image,
        pub(crate) composed: gtk::Label,
        pub(crate) count: gtk::Label,
        // Made when the work first opens
        pub(crate) covers: RefCell<Option<RevealBin>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WorkRow {
        const NAME: &'static str = "DismasWorkRow";
        type Type = super::WorkRow;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for WorkRow {
        fn signals() -> &'static [Signal] {
            static SIGNALS: LazyLock<Vec<Signal>> = LazyLock::new(|| {
                // The menu of the work, at a point of the line
                vec![
                    Signal::builder("menu-requested")
                        .param_types([f64::static_type(), f64::static_type()])
                        .build(),
                ]
            });
            SIGNALS.as_ref()
        }
    }

    impl WidgetImpl for WorkRow {}
    impl BoxImpl for WorkRow {}
}

glib::wrapper! {
    pub(crate) struct WorkRow(ObjectSubclass<imp::WorkRow>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl WorkRow {
    pub(crate) fn new() -> Self {
        // Set, so that the line's expanding doesn't spread to the list
        let row: Self = glib::Object::builder()
            .property("orientation", gtk::Orientation::Vertical)
            .property("vexpand", false)
            .build();
        let imp = row.imp();
        fill_name_count_line(&imp.line, &imp.name, &imp.count);
        let heart = &imp.heart;
        heart.set_icon_name(Some("heart-filled-symbolic"));
        heart.add_css_class("favorite-work");
        heart.set_visible(false);
        heart.update_property(&[gtk::accessible::Property::Label(&i18n("Favorite"))]);
        imp.line.insert_child_after(heart, Some(&imp.name));
        // Apart from the name, which ellipsizes, so that a long one doesn't
        // hide it
        let composed = &imp.composed;
        composed.add_css_class("dim-label");
        composed.add_css_class("numeric");
        composed.set_visible(false);
        imp.line.insert_child_after(composed, Some(heart));
        row.append(&imp.line);

        // The menu, with a right click or a long press
        utils::setup_context_menu(
            &imp.line,
            clone!(
                #[weak]
                row,
                move |x, y| row.emit_by_name::<()>("menu-requested", &[&x, &y])
            ),
        );
        row
    }

    // The line with the name of the work, above its covers
    pub(crate) fn line(&self) -> &gtk::Box {
        &self.imp().line
    }

    // Shows a work: its name, then, dimmed, what it arranges and the
    // collection it's in, the years it was composed in, the number of its
    // recordings, and a heart before them for a favorite. A work that
    // changed is shown again in the row bound to it, as the list binds the
    // row again only for another item
    pub(crate) fn show(&self, work: &library::WorkInfo) {
        let imp = self.imp();
        // What an arrangement is, e.g. "for two pianos, Busoni", tells it
        // from the work it arranges, whose title it often has
        let arrangement = work.arrangement.as_ref().map(Arrangement::shown);
        let more = [arrangement.as_deref(), work.collection.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        imp.name.set_markup(&with_dimmed(&work.name, &more));
        imp.count.set_label(&work.recordings.to_string());
        imp.heart.set_visible(work.favorite);
        // Screen readers say what the years are, as the tooltip does,
        // rather than read two numbers in a row
        if let Some(composed) = work.composed {
            imp.composed.set_label(&composed_years(composed));
            imp.composed
                .update_property(&[gtk::accessible::Property::Label(&composed_label(composed))]);
        }
        imp.composed.set_visible(work.composed.is_some());
    }

    // The covers of the albums of the work, once it has opened
    pub(crate) fn covers(&self) -> Option<RevealBin> {
        self.imp().covers.borrow().clone()
    }

    // The covers, made by `make` and put under the line the first time
    pub(crate) fn covers_or_insert(&self, make: impl FnOnce() -> RevealBin) -> RevealBin {
        if let Some(bin) = self.covers() {
            return bin;
        }
        let bin = make();
        self.append(&bin);
        self.imp().covers.replace(Some(bin.clone()));
        bin
    }

    // A cover among the covers: the flow box's child that holds its cell,
    // which takes the focus, see `utils::focus_flow_box_child()`. It's the
    // one of the recording of the track on the album, or else the album's
    // first, see `CoverRef`
    pub(crate) fn cover_of(&self, cover: &CoverRef) -> Option<gtk::FlowBoxChild> {
        let flowbox = self.covers()?.child().and_downcast::<gtk::FlowBox>()?;
        let of_album: Vec<(gtk::FlowBoxChild, AlbumCell)> =
            std::iter::successors(flowbox.first_child(), WidgetExt::next_sibling)
                .filter_map(|child| {
                    let cell = child.first_child().and_downcast::<AlbumCell>()?;
                    let album = cell.album()?;
                    let child = child.downcast::<gtk::FlowBoxChild>().ok()?;
                    (album.id_str() == cover.album).then_some((child, cell))
                })
                .collect();
        let holds_track = |cell: &AlbumCell| {
            cover
                .track
                .as_ref()
                .is_some_and(|track| cell.work().is_some_and(|work| work.paths.contains(track)))
        };
        of_album
            .iter()
            .find(|(_, cell)| holds_track(cell))
            .or(of_album.first())
            .map(|(child, _)| child.clone())
    }

    // Asks for the menu of the work from the keyboard, in the middle of the
    // line, as a long press would
    pub(crate) fn request_menu(&self) {
        let line = self.line();
        let x = f64::from(line.width()) / 2.0;
        let y = f64::from(line.height()) / 2.0;
        self.emit_by_name::<()>("menu-requested", &[&x, &y]);
    }

    pub(crate) fn connect_menu_requested<F: Fn(&Self, f64, f64) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_closure(
            "menu-requested",
            false,
            glib::closure_local!(move |row: &Self, x: f64, y: f64| f(row, x, y)),
        )
    }
}

// When a work was composed, as its tooltip says, e.g. "Composed 1721"
pub(super) fn composed_label(composed: DateSpan) -> String {
    i18n_k(
        // Translators: `{years}` must be left unmodified; it is expanded
        // to the year a work was composed in, e.g. 1721, or the years,
        // e.g. 1717–1723
        "Composed {years}",
        &[("years", &composed_years(composed))],
    )
}

// The years a work was composed in, "1721", or "1717–1723" for a span of
// years, whatever the dates say of the months and days
fn composed_years(composed: DateSpan) -> String {
    let (start, end) = (composed.start.year, composed.end.year);
    if start == end {
        start.to_string()
    } else {
        format!("{start}–{end}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_work_is_composed_in_its_years() {
        let years = |text| composed_years(DateSpan::parse(text).unwrap());
        assert_eq!(years("1721"), "1721");
        assert_eq!(years("1726/1731"), "1726–1731");
        assert_eq!(years("1824-02/1824-05"), "1824");
        assert_eq!(years("1806-12-23"), "1806");
    }
}
