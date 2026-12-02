// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// A pass-through list model that groups consecutive movements of the same
// work into sections, so that the queue can separate the works.
// The order of the tracks is not changed: if the movements of a work are not
// next to each other, for instance after moving some of them, each run of
// movements gets its own section. So does each recording of the work, and
// each time it's played again: a movement that doesn't come after the one
// above it on their album starts a new section. A list can go by its own
// sections instead, as the album's tracks do, by disc too, and the list of
// works, by their composers (`with_same_section`).

use std::{cell::RefCell, rc::Rc};

use gtk::{gdk, gio, glib, prelude::*, subclass::prelude::*};

use crate::{audio::Track, utils};

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct WorkSectionModel {
        pub(crate) model: RefCell<Option<gio::ListModel>>,
        // Whether an item is in the same section as the one before it, in
        // place of `same_section()`
        pub(crate) same_section: RefCell<Option<SameSection>>,
        // Where each section past the first starts, in order: kept as the
        // items change, so that a long run of tracks that aren't movements,
        // one section, isn't walked for each of its rows
        pub(crate) starts: RefCell<Vec<u32>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WorkSectionModel {
        const NAME: &'static str = "DismasWorkSectionModel";
        type Type = super::WorkSectionModel;
        type Interfaces = (gio::ListModel, gtk::SectionModel);
    }

    impl ObjectImpl for WorkSectionModel {}

    impl ListModelImpl for WorkSectionModel {
        fn item_type(&self) -> glib::Type {
            self.model
                .borrow()
                .as_ref()
                .map_or_else(glib::Object::static_type, ListModelExt::item_type)
        }

        fn n_items(&self) -> u32 {
            self.model
                .borrow()
                .as_ref()
                .map_or(0, ListModelExt::n_items)
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            self.model.borrow().as_ref()?.item(position)
        }
    }

    impl SectionModelImpl for WorkSectionModel {
        fn section(&self, position: u32) -> (u32, u32) {
            let model = self.model.borrow();
            let Some(model) = model.as_ref() else {
                return (0, u32::MAX);
            };

            let n_items = model.n_items();
            if position >= n_items {
                return (n_items, u32::MAX);
            }
            super::section_around(&self.starts.borrow(), position, n_items)
        }
    }
}

// The section an item is in, `[start, end)`, from where the sections start
// past the first
fn section_around(starts: &[u32], position: u32, n_items: u32) -> (u32, u32) {
    let after = starts.partition_point(|&start| start <= position);
    let start = after.checked_sub(1).map_or(0, |before| starts[before]);
    let end = starts.get(after).copied().unwrap_or(n_items).min(n_items);
    (start, end)
}

// Puts where the sections start in step with a change of the items, from
// `position` on, `removed` of them for `added`: the starts before it stay,
// those after it move with their items, and those of the items added and
// of the one after them, which comes after another item now, are found
// with `starts_section`
fn update_starts(
    starts: &mut Vec<u32>,
    (position, removed, added): (u32, u32, u32),
    n_items: u32,
    starts_section: impl Fn(u32) -> bool,
) {
    let first = starts.partition_point(|&start| start < position);
    let past = starts.partition_point(|&start| start <= position + removed);
    let moved: Vec<u32> = starts[past..]
        .iter()
        .map(|&start| start - removed + added)
        .collect();
    starts.truncate(first);
    let last = (position + added).min(n_items.saturating_sub(1));
    starts.extend((position.max(1)..=last).filter(|&position| starts_section(position)));
    starts.extend(moved);
}

glib::wrapper! {
    pub(crate) struct WorkSectionModel(ObjectSubclass<imp::WorkSectionModel>)
        @implements gio::ListModel, gtk::SectionModel;
}

// Whether an item is in the same section as the item before it
pub(crate) type SameSection = Rc<dyn Fn(&glib::Object, &glib::Object) -> bool>;

// Sections of the items of type `T`, by whether one is in the same section
// as the one before it
pub(crate) fn same_section_of<T: IsA<glib::Object>>(
    same: impl Fn(&T, &T) -> bool + 'static,
) -> SameSection {
    Rc::new(
        move |previous, item| match (previous.downcast_ref::<T>(), item.downcast_ref::<T>()) {
            (Some(previous), Some(item)) => same(previous, item),
            _ => false,
        },
    )
}

impl WorkSectionModel {
    pub(crate) fn new(model: &impl IsA<gio::ListModel>) -> Self {
        let res: Self = glib::Object::new();
        let model = model.upcast_ref::<gio::ListModel>();

        model.connect_items_changed(glib::clone!(
            #[weak]
            res,
            move |_, position, removed, added| {
                res.update_starts(position, removed, added);
                res.items_changed(position, removed, added);

                // Changing items can merge or split the sections around them
                let n_items = res.n_items();
                if n_items > 0 {
                    let start = position.saturating_sub(1);
                    let end = (position + added + 1).min(n_items);
                    res.sections_changed(start, end - start);
                }
            }
        ));

        res.imp().model.replace(Some(model.clone()));
        res.find_all_starts();
        res
    }

    // Puts the items in sections by `same`, rather than the tracks by
    // their works
    pub(crate) fn with_same_section(model: &impl IsA<gio::ListModel>, same: SameSection) -> Self {
        let res = Self::new(model);
        res.imp().same_section.replace(Some(same));
        res.find_all_starts();
        res
    }

    fn find_all_starts(&self) {
        self.imp().starts.borrow_mut().clear();
        self.update_starts(0, 0, self.n_items());
    }

    fn update_starts(&self, position: u32, removed: u32, added: u32) {
        let imp = self.imp();
        let model = imp.model.borrow();
        let Some(model) = model.as_ref() else {
            return;
        };
        let custom = imp.same_section.borrow();
        let starts_section = |position: u32| match custom.as_ref() {
            Some(same) => match (model.item(position - 1), model.item(position)) {
                (Some(previous), Some(item)) => !same(&previous, &item),
                _ => true,
            },
            None => !same_section(model, position),
        };
        update_starts(
            &mut imp.starts.borrow_mut(),
            (position, removed, added),
            model.n_items(),
            starts_section,
        );
    }
}

// Whether the track at `position` is in the same section as the one before
// it, see `shares_section()`
fn same_section(model: &gio::ListModel, position: u32) -> bool {
    let track = |position| model.item(position).and_downcast::<Track>();
    let (Some(previous), Some(track)) = (track(position - 1), track(position)) else {
        return false;
    };
    shares_section(&previous, &track)
}

// Whether a track is in the same section as the one before it: a movement
// that continues the work of the one before it, or two tracks that are not
// movements, so that consecutive ones end up in a single section
pub(crate) fn shares_section(previous: &Track, track: &Track) -> bool {
    continues_work(previous, track) || (!previous.is_movement() && !track.is_movement())
}

// Whether a movement continues the work of the track before it, so that
// the queue shows them under one header, and the shuffle moves them
// together: the same work by the same composers, from the same release, and
// later on the album. Two recordings of the work one after the other are
// apart, and so is the work added twice. The composers are the work's,
// which all its movements share: a movement can credit others too, e.g.
// the author of the hymn in a chorale of a Bach cantata. The header shows
// the first movement's own, as MusicBrainz sometimes credits a work to
// someone else, e.g. Bach's BWV 981 to Marcello, whose concerto it
// arranges
pub(crate) fn continues_work(previous: &Track, track: &Track) -> bool {
    track.same_work_as(previous) && track.follows_on_album(previous)
}

// The headers of the sections in the queue: a line between each section,
// followed by the name of the work and its composer for the movements of
// a work; a click on the name calls `on_work_clicked` with the positions of the first
// movement and past the last one, and whether Ctrl was held, and a right
// click or a long press calls `on_work_menu` with the header, the name,
// the point of it, and the first movement. In lists
// whose tracks can be moved, `drop_before_work` says whether they can be
// now, as the rows do, and a track dropped on the header of a work at the
// top of the list is given to it with the position of the first movement;
// elsewhere, tracks go before a work by being dropped below the row above
// its header. `disc_line` gives the line that names the disc a section
// starts, if it starts one, from its first track and its position, above
// the work's name; only an album's tracks have one
pub(crate) fn work_header_factory(
    on_work_clicked: impl Fn(u32, u32, bool) + 'static,
    on_work_menu: impl Fn(&gtk::ListHeader, &gtk::Widget, f64, f64, &Track) + 'static,
    drop_before_work: Option<(impl Fn() -> bool + 'static, impl Fn(&Track, u32) + 'static)>,
    disc_line: impl Fn(&Track, u32) -> Option<String> + 'static,
) -> gtk::ListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let on_work_clicked = Rc::new(on_work_clicked);
    let on_work_menu = Rc::new(on_work_menu);
    let drop_before_work =
        drop_before_work.map(|(can_move, on_drop)| (Rc::new(can_move), Rc::new(on_drop)));

    factory.connect_setup(move |_, item| {
        let header = item.downcast_ref::<gtk::ListHeader>().unwrap();

        let separator = gtk::Separator::builder()
            .orientation(gtk::Orientation::Horizontal)
            .css_classes(["work-separator"])
            .build();
        let work_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .css_classes(["work-title"])
            .build();
        // The rows of movements below parts of the work show the parts in
        // place of the composer, so the composer is shown here
        let composer_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .css_classes(["work-composer", "caption", "dim-label"])
            .build();
        let title = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        title.append(&work_label);
        title.append(&composer_label);

        // Headers are reused for other sections, so the positions are
        // only read on click. The click is taken when it's let go of, like
        // a button's: claiming a touch as it's pressed would take it from
        // the list, which scrolls with it, and from the long press
        let click = gtk::GestureClick::new();
        click.connect_released(glib::clone!(
            #[weak]
            header,
            #[strong]
            on_work_clicked,
            move |gesture, _, _, _| {
                let ctrl = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::CONTROL_MASK);
                gesture.set_state(gtk::EventSequenceState::Claimed);
                on_work_clicked(header.start(), header.end(), ctrl);
            }
        ));
        title.add_controller(click);

        utils::setup_context_menu(
            &title,
            glib::clone!(
                #[weak]
                header,
                #[weak]
                title,
                #[strong]
                on_work_menu,
                move |x, y| {
                    if let Some(track) = header.item().and_downcast::<Track>() {
                        on_work_menu(&header, title.upcast_ref(), x, y, &track);
                    }
                }
            ),
        );

        // A click selects the work only in selection mode, so that's when
        // the title shows it can be clicked
        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter(|motion, _, _| {
            let label = motion.widget().unwrap();
            let selecting = label
                .ancestor(gtk::ListView::static_type())
                .is_some_and(|list| list.has_css_class("selecting"));
            label.set_cursor_from_name(selecting.then_some("pointer"));
        });
        title.add_controller(motion);

        let disc_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .css_classes(["work-disc", "heading"])
            .visible(false)
            .build();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        content.append(&separator);
        content.append(&disc_label);
        content.append(&title);

        if let Some((can_move, on_drop)) = &drop_before_work {
            let drop_target = gtk::DropTarget::new(Track::static_type(), gdk::DragAction::MOVE);
            drop_target.connect_motion(glib::clone!(
                #[weak]
                header,
                #[weak]
                content,
                #[strong]
                can_move,
                #[upgrade_or]
                gdk::DragAction::empty(),
                move |target, _, _| {
                    // A drag that Esc cancelled still moves over the
                    // header on X11, see `utils::cancel_drag`
                    if header.start() > 0
                        || !can_move()
                        || utils::is_drag_cancelled(target.current_drop().as_ref())
                    {
                        content.remove_css_class("drop-above");
                        return gdk::DragAction::empty();
                    }
                    content.add_css_class("drop-above");
                    gdk::DragAction::MOVE
                }
            ));
            drop_target.connect_leave(glib::clone!(
                #[weak]
                content,
                move |_| content.remove_css_class("drop-above")
            ));
            drop_target.connect_drop(glib::clone!(
                #[weak]
                header,
                #[weak]
                content,
                #[strong]
                can_move,
                #[strong]
                on_drop,
                #[upgrade_or]
                false,
                move |target, value, _, _| {
                    content.remove_css_class("drop-above");
                    if utils::is_drag_cancelled(target.current_drop().as_ref()) {
                        return false;
                    }
                    let Ok(track) = value.get::<Track>() else {
                        return false;
                    };
                    if header.start() > 0 || !can_move() {
                        return false;
                    }
                    on_drop(&track, header.start());
                    true
                }
            ));
            content.add_controller(drop_target);
        }

        header.set_child(Some(&content));
    });

    factory.connect_bind(move |_, item| {
        let header = item.downcast_ref::<gtk::ListHeader>().unwrap();
        let Some(content) = header.child() else {
            return;
        };
        let separator = content.first_child().unwrap();
        let disc_label = separator
            .next_sibling()
            .and_downcast::<gtk::Label>()
            .unwrap();
        let title = content.last_child().unwrap();
        let work_label = title.first_child().and_downcast::<gtk::Label>().unwrap();
        let composer_label = title.last_child().and_downcast::<gtk::Label>().unwrap();

        // Nothing to separate at the top of the queue
        separator.set_visible(header.start() > 0);

        let track = header.item().and_downcast::<Track>();
        let disc = track
            .as_ref()
            .and_then(|track| disc_line(track, header.start()));
        disc_label.set_visible(disc.is_some());
        disc_label.set_label(disc.as_deref().unwrap_or_default());

        // A work that goes on to the next disc is named again under it
        let work = track.as_ref().and_then(Track::movement_work);
        title.set_visible(work.is_some());
        work_label.set_label(work.as_deref().unwrap_or_default());
        // With what an arrangement is, as the work often has the title of
        // the work it arranges
        let composer = track.filter(|_| work.is_some()).map(|track| {
            [
                Some(track.composer()),
                track.work_arrangement().map(|a| a.shown()),
            ]
            .into_iter()
            .flatten()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
        });
        composer_label.set_label(composer.as_deref().unwrap_or_default());

        // By what the header has to show, rather than by `is_visible()` of
        // its parts, which is false while the header is hidden: a header
        // bound to a section with nothing to show, at the top of the queue,
        // would stay hidden once bound again to a work there, as after a
        // sort
        content.set_visible(header.start() > 0 || disc.is_some() || work.is_some());
    });

    factory.upcast()
}

#[cfg(test)]
mod tests {
    use rand::{RngExt, SeedableRng, rngs::StdRng};

    use super::{section_around, update_starts};

    // The sections of items that are in the same section as the one before
    // them when they're equal, walked from each item, as `section()` was
    fn walked(items: &[u8], position: usize) -> (u32, u32) {
        let mut start = position;
        while start > 0 && items[start - 1] == items[start] {
            start -= 1;
        }
        let mut end = position + 1;
        while end < items.len() && items[end - 1] == items[end] {
            end += 1;
        }
        (start as u32, end as u32)
    }

    // Splices of every size, anywhere, keep the starts as finding them
    // all again would, and each item's section is the one walked
    #[test]
    fn the_sections_kept_are_the_ones_walked() {
        let mut rng = StdRng::seed_from_u64(7);
        let mut items: Vec<u8> = Vec::new();
        let mut starts = Vec::new();
        for _ in 0..2000 {
            let len = items.len();
            let position = rng.random_range(0..=len);
            let removed = rng.random_range(0..=(len - position).min(4));
            let added = rng.random_range(0..5);
            // Few kinds, so that sections merge and split
            let new: Vec<u8> = (0..added).map(|_| rng.random_range(0..3)).collect();
            items.splice(position..position + removed, new);
            let n_items = items.len() as u32;
            let change = (position as u32, removed as u32, added as u32);
            update_starts(&mut starts, change, n_items, |at| {
                items[at as usize - 1] != items[at as usize]
            });

            let mut all = Vec::new();
            update_starts(&mut all, (0, 0, n_items), n_items, |at| {
                items[at as usize - 1] != items[at as usize]
            });
            assert_eq!(starts, all, "{items:?}");
            for at in 0..items.len() {
                assert_eq!(
                    section_around(&starts, at as u32, n_items),
                    walked(&items, at),
                    "{items:?} at {at}"
                );
            }
        }
    }

    #[test]
    fn a_list_of_one_section_has_no_starts() {
        let mut starts = Vec::new();
        update_starts(&mut starts, (0, 0, 20_000), 20_000, |_| false);
        assert!(starts.is_empty());
        assert_eq!(section_around(&starts, 12_345, 20_000), (0, 20_000));
    }
}
