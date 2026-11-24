// SPDX-FileCopyrightText: 2022  John Toohey <john_t@mailo.com>
// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// Filters the queue with a search in the search syntax (`search_query`):
// plain words are found in any of the tags, ignoring case and accents, and
// fields, OR, "-" and the rest narrow it down. Also shows what's wrong with
// a search under its entry, for the album search too.
//
// Fuzzy matching used to be used here, but the tags of classical music are
// long enough that the letters of almost any word can be found in them, in
// order, so most of the tracks matched any search.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use gtk::{glib, prelude::*, subclass::prelude::*};

use crate::{
    i18n::i18n,
    library::{self, TrackEntry, WorkListings},
    play_stats::{self, SearchStats},
    search_query::{Context, Mode, Needs, Problem, Query},
};

// What a search of the queue needs that its tracks don't have, read when a
// search needs it, see `Needs`
#[derive(Debug, Default)]
pub(crate) struct QueueSources {
    // From plays.db, by URI
    pub(crate) stats: SearchStats,
    // From the library, by path
    pub(crate) tracks: HashMap<PathBuf, TrackEntry>,
    // The works the library lists under others, and the keys that
    // `is:favorite-work` finds: the favorite works of `stats`, with those
    // that are one with them, as the library's searches find them, see
    // `WorkListings`. Kept, so that a work marked a favorite is widened
    // without reading the library again
    listings: WorkListings,
    pub(crate) favorite_works: HashSet<String>,
    // What they were read for, and plays.db's `writes()` then
    needs: Needs,
    writes: u64,
}

impl QueueSources {
    fn read(needs: &Needs) -> Self {
        let writes = play_stats::writes();
        let stats = play_stats::search_stats(needs);
        let (tracks, listings) = if needs.library_entry() {
            let listings = needs
                .favorite_works
                .then(library::work_listings)
                .unwrap_or_default();
            (library::track_entries(), listings)
        } else {
            Default::default()
        };
        Self::of(stats, tracks, listings, *needs, writes)
    }

    // The sources of a search of `query` once the library changed, read
    // again when it needs what the library keeps of the tracks, see
    // `SearchFilter::library_changed()`; none when it doesn't
    fn read_after_library_change(query: Option<&Query>) -> Option<Self> {
        let needs = query?.needs();
        needs.library_entry().then(|| Self::read(&needs))
    }

    fn of(
        stats: SearchStats,
        tracks: HashMap<PathBuf, TrackEntry>,
        listings: WorkListings,
        needs: Needs,
        writes: u64,
    ) -> Self {
        Self {
            favorite_works: listings.widen(&stats.favorite_works),
            stats,
            tracks,
            listings,
            needs,
            writes,
        }
    }

    // As `read()` reads them, from the library of `tracks` and `listings`
    #[cfg(test)]
    pub(crate) fn of_library(
        stats: SearchStats,
        tracks: HashMap<PathBuf, TrackEntry>,
        listings: WorkListings,
    ) -> Self {
        Self::of(stats, tracks, listings, Needs::default(), 0)
    }

    // Whether they have what a search that needs `needs` reads, as they
    // were read, with plays.db at `writes`: each key typed would otherwise
    // read all the tracks of the library again, and all their play stats,
    // on the main thread
    fn cover(&self, needs: &Needs, writes: u64) -> bool {
        let read = &self.needs;
        (!needs.library_entry() || read.library_entry())
            && (!needs.stats || read.stats)
            && (!needs.listens || read.listens)
            && (!needs.favorites || read.favorites)
            && (!needs.favorite_albums || read.favorite_albums)
            && (!needs.favorite_works || read.favorite_works)
            && self.writes == writes
    }
}

mod imp {
    use super::*;
    use crate::audio::Track;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::SearchFilter)]
    pub(crate) struct SearchFilter {
        #[property(get, set = Self::set_search, explicit_notify, nullable)]
        pub(crate) search: RefCell<Option<String>>,
        // The search, unless it matches every track, as an empty one does;
        // without one, the search doesn't filter the queue
        #[property(name = "filtering", get = Self::filtering, type = bool)]
        pub(crate) query: RefCell<Option<Query>>,
        // When the search was typed, which its relative dates were worked
        // out at, see `Query::at()`
        pub(crate) context: Cell<Option<Context>>,
        // What the search needs from the library and plays.db, read when
        // it's typed, and again when a favorite is marked
        // (`favorites_changed()`)
        pub(crate) sources: RefCell<Option<QueueSources>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SearchFilter {
        const NAME: &'static str = "DismasSearchFilter";
        type Type = super::SearchFilter;
        type ParentType = gtk::Filter;
    }

    #[glib::derived_properties]
    impl ObjectImpl for SearchFilter {}

    impl SearchFilter {
        fn set_search(&self, search: Option<String>) {
            if *self.search.borrow() == search {
                return;
            }

            let context = Context::now();
            let query = search
                .as_deref()
                .map(|text| Query::parse(text, Mode::Search))
                .filter(|query| !query.matches_all())
                .map(|query| query.at(&context));
            let sources = query.as_ref().map(|query| {
                let needs = query.needs();
                match self.sources.take() {
                    Some(sources) if sources.cover(&needs, play_stats::writes()) => sources,
                    _ => QueueSources::read(&needs),
                }
            });
            self.sources.replace(sources);

            let was_filtering = self.filtering();
            self.search.replace(search);
            self.query.replace(query);
            self.context.set(Some(context));

            let obj = self.obj();
            obj.changed(gtk::FilterChange::Different);
            obj.notify_search();
            if self.filtering() != was_filtering {
                obj.notify_filtering();
            }
        }

        fn filtering(&self) -> bool {
            self.query.borrow().is_some()
        }
    }

    impl FilterImpl for SearchFilter {
        fn strictness(&self) -> gtk::FilterMatch {
            match &*self.query.borrow() {
                None => gtk::FilterMatch::All,
                Some(query) if query.has_errors() => gtk::FilterMatch::None,
                Some(_) => gtk::FilterMatch::Some,
            }
        }

        fn match_(&self, track: &glib::Object) -> bool {
            let query = self.query.borrow();
            let Some(query) = &*query else {
                return true;
            };
            let context = self.context.get().unwrap_or_else(Context::now);
            let track = track.downcast_ref::<Track>().unwrap();
            let sources = self.sources.borrow();
            track.matches_query(query, &context, sources.as_ref())
        }
    }
}

glib::wrapper! {
    pub(crate) struct SearchFilter(ObjectSubclass<imp::SearchFilter>)
        @extends gtk::Filter;
}

impl Default for SearchFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchFilter {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    // A track, an album or a work was marked a favorite, or unmarked; a
    // search for the favorites finds it, or leaves it out, at once
    pub(crate) fn favorites_changed(&self) {
        let imp = self.imp();
        let needs = imp.query.borrow().as_ref().map(Query::needs);
        if !needs.as_ref().is_some_and(Needs::any_favorites) {
            return;
        }
        // What the library keeps of the tracks stays the same
        if let Some(sources) = imp.sources.borrow_mut().as_mut() {
            sources.writes = play_stats::writes();
            sources.stats = play_stats::search_stats(&sources.needs);
            sources.favorite_works = sources.listings.widen(&sources.stats.favorite_works);
        }
        self.changed(gtk::FilterChange::Different);
    }

    // The library changed, as after a scan, or the favorite albums' ids
    // moved with their folders: a search that needs what the library keeps
    // of the tracks reads it again, with the works it lists under others,
    // so that it finds what the album pages' searches find. Otherwise it
    // would keep them until the search is typed again after plays.db
    // changed, see `QueueSources::cover()`
    pub(crate) fn library_changed(&self) {
        let imp = self.imp();
        let read = QueueSources::read_after_library_change(imp.query.borrow().as_ref());
        if let Some(sources) = read {
            imp.sources.replace(Some(sources));
            self.changed(gtk::FilterChange::Different);
        }
    }
}

// How long a problem waits after the field changes before it shows, so
// that its line doesn't come and go with each key typed
const PROBLEM_DELAY: Duration = Duration::from_millis(500);

// Shows what's wrong with the search of an entry, or what to know about
// it, see `ProblemLine`; its tooltip says what can be typed
pub(crate) fn setup_query_entry(
    entry: &gtk::SearchEntry,
    description: String,
    show: impl Fn(Option<&str>) + 'static,
) {
    entry.set_has_tooltip(true);
    entry.connect_query_tooltip(|_, _, _, _, tooltip| {
        tooltip.set_text(Some(&i18n(
            "Search in the tags, or in a field, e.g. composer:bach year:<1970; Search Syntax in the main menu has them all",
        )));
        true
    });
    let line = ProblemLine::new(entry, entry, description, show);
    entry.connect_search_changed(move |entry| {
        let query = Query::parse(&entry.text(), Mode::Search);
        let problems = query.problems();
        let problem = problems
            .iter()
            .find(|problem| problem.is_error(Mode::Search))
            .or_else(|| problems.first())
            .map(Problem::message);
        line.update(problem, query.has_errors());
    });
}

// Shows a problem on its line, or hides the line
type ShowProblem = Box<dyn Fn(Option<&str>)>;

// What's wrong with what's typed in a field, or what to know about it, on
// a line by it. While it has an error, the field is red, and invalid for
// screen readers; the problem shows a moment after typing stops, through
// `show` (`None` hides it, at once), and is announced once. The field's
// description, `description`, is what screen readers say it's for, and
// the problem is added to it. The field can have its text in a widget of
// its own, as an `adw::EntryRow` has, which is what screen readers are
// told of, `accessible`
pub(crate) struct ProblemLine {
    field: glib::WeakRef<gtk::Widget>,
    accessible: glib::WeakRef<gtk::Widget>,
    description: RefCell<String>,
    show: ShowProblem,
    // The problem given last, which the description has
    problem: RefCell<Option<String>>,
    pending: RefCell<Option<glib::SourceId>>,
    announced: RefCell<Option<String>>,
}

impl ProblemLine {
    pub(crate) fn new(
        field: &impl IsA<gtk::Widget>,
        accessible: &impl IsA<gtk::Widget>,
        description: String,
        show: impl Fn(Option<&str>) + 'static,
    ) -> Rc<Self> {
        let line = Rc::new(Self {
            field: field.upcast_ref::<gtk::Widget>().downgrade(),
            accessible: accessible.upcast_ref::<gtk::Widget>().downgrade(),
            description: RefCell::new(description),
            show: Box::new(show),
            problem: RefCell::default(),
            pending: RefCell::default(),
            announced: RefCell::default(),
        });
        line.describe();
        line
    }

    // What screen readers say the field is for, in place of the one it was
    // made with, with the problem, if any, added to it
    pub(crate) fn set_description(&self, description: String) {
        self.description.replace(description);
        self.describe();
    }

    // The field's text changed: `problem` is what's wrong with it, or what
    // to know about it, and `error` whether it can't be used
    pub(crate) fn update(self: &Rc<Self>, problem: Option<String>, error: bool) {
        let (Some(field), Some(accessible)) = (self.field.upgrade(), self.accessible.upgrade())
        else {
            return;
        };
        if error {
            field.add_css_class("error");
            accessible.update_state(&[gtk::accessible::State::Invalid(
                gtk::AccessibleInvalidState::True,
            )]);
        } else {
            field.remove_css_class("error");
            accessible.reset_state(gtk::AccessibleState::Invalid);
        }
        self.problem.replace(problem.clone());
        self.describe();

        if let Some(id) = self.pending.take() {
            id.remove();
        }
        let Some(problem) = problem else {
            (self.show)(None);
            self.announced.replace(None);
            return;
        };
        let line = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(PROBLEM_DELAY, move || {
            let Some(line) = line.upgrade() else {
                return;
            };
            line.pending.replace(None);
            (line.show)(Some(&problem));
            // Changes to a description aren't said
            if line.announced.borrow().as_deref() != Some(problem.as_str())
                && let Some(accessible) = line.accessible.upgrade()
            {
                accessible.announce(&problem, gtk::AccessibleAnnouncementPriority::Medium);
                line.announced.replace(Some(problem));
            }
        });
        self.pending.replace(Some(id));
    }

    fn describe(&self) {
        let Some(accessible) = self.accessible.upgrade() else {
            return;
        };
        let own = self.description.borrow();
        let description = match self.problem.borrow().as_deref() {
            Some(problem) if own.is_empty() => problem.to_string(),
            Some(problem) => format!("{own} {problem}"),
            None => own.clone(),
        };
        if description.is_empty() {
            accessible.reset_property(gtk::AccessibleProperty::Description);
        } else {
            accessible.update_property(&[gtk::accessible::Property::Description(&description)]);
        }
    }
}

impl Drop for ProblemLine {
    fn drop(&mut self) {
        if let Some(id) = self.pending.take() {
            id.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sources_read_serve_the_searches_that_need_as_much() {
        let read = Needs {
            added: true,
            stats: true,
            ..Needs::default()
        };
        let sources = QueueSources {
            needs: read,
            writes: 7,
            ..QueueSources::default()
        };
        assert!(sources.cover(&read, 7));
        // Less, or the same with words to look for too
        assert!(sources.cover(&Needs::default(), 7));
        assert!(sources.cover(
            &Needs {
                search_key: true,
                ..read
            },
            7
        ));
        // More
        assert!(!sources.cover(
            &Needs {
                favorites: true,
                ..read
            },
            7
        ));
        // Once plays.db was written to
        assert!(!sources.cover(&read, 8));
    }

    // The queue's search reads what the library keeps of the tracks again
    // once it changed: after a scan adds the original of an arrangement the
    // queue has, `is:favorite-work` for the original finds the arrangement,
    // as the Works page's heart does. Through the sources and the tracks,
    // as a `SearchFilter` can't be made without GTK, which a test can't
    // start without a display
    #[test]
    fn the_queue_searches_the_library_again_once_it_changed() {
        use gtk::gio;

        library::use_test_library();
        play_stats::use_test_plays();
        // By the same composer, as an arrangement is only listed under a
        // work they share one with
        let add = |path: &str, key: &str, arranges: Option<&str>| {
            library::with_test_library(|conn| {
                conn.execute(
                    "INSERT INTO tracks (path, file, mtime, ctime, size, added, album_id,
                                         work_key, work_composers, work_arrangement_of,
                                         work_arrangement_of_id)
                     VALUES (?1, ?1, 0, 0, 0, 0, ?2, ?3, ?4, ?5, ?5)",
                    rusqlite::params![
                        path.as_bytes(),
                        path,
                        key,
                        "bach\tJohann Sebastian Bach\tBach, Johann Sebastian",
                        arranges
                    ],
                )
            });
        };
        let piano = "/dismas-test-nowhere/piano/01.flac";
        add(piano, "arrangement", Some("concerto"));
        play_stats::set_favorite_work("concerto", true);
        // A placeholder, as its file isn't there, which is all the search
        // looks at: the library's row at its path
        let receiver = crate::audio::load_tracks(vec![gio::File::for_path(piano)], true);
        let track = receiver
            .recv_blocking()
            .unwrap()
            .into_iter()
            .map(crate::audio::Track::new)
            .next()
            .unwrap();

        // As the search is typed
        let query = Query::parse("is:favorite-work", Mode::Search);
        let context = Context::now();
        let typed = QueueSources::read(&query.needs());
        assert!(!track.matches_query(&query, &context, Some(&typed)));
        add("/dismas-test-nowhere/concerto/01.flac", "concerto", None);
        let read = QueueSources::read_after_library_change(Some(&query)).unwrap();
        assert!(track.matches_query(&query, &context, Some(&read)));
        // A search that needs nothing of the library keeps what it has
        let words = Query::parse("bach", Mode::Search);
        assert!(QueueSources::read_after_library_change(Some(&words)).is_none());
        assert!(QueueSources::read_after_library_change(None).is_none());
    }
}
