// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The queue follows a smart playlist made by the user from the moment one
// whose rule has no limit plays in the queue's place: a file that comes into
// the library afterwards and that the rule picks joins the queue, at its
// end, or mixed in among the tracks to come when the queue's order is a
// shuffled one. Nothing is removed or moved because of the rule, so a smart
// playlist played is still a copy in the queue. The files new to the
// library come in, by the arrival numbers the scan gives them, see
// `library::rule_arrivals()`, and the tracks of the files tagged again, or
// renamed as they were tagged, that the rule didn't take before, see
// `changed_tracks`; not those it took, which would bring back tracks taken
// out by hand. What the queue follows is kept in the
// `followed-smart-playlists` setting, so that it lasts over a restart. It ends
// when the queue's tracks are replaced or cleared, with Stop Adding New
// Tracks, and once the smart playlist is deleted or its rule changed; the
// Undos of a replaced queue and of Remove All put it back. The Queue's row
// on the Playlists page says that it follows.
//
// An endless smart playlist, whose rule has a limit, is followed too, and
// takes in no new files, but picks more tracks as the queue is about to
// end, see `top_up_queue()`. All the tracks of an endless one added to a
// queue that follows another endless one, or none, make it the one the
// queue follows from then on, see `Window::taking_over()`. The tracks that
// the smart playlists put in the queue are marked with their names, those
// of the ones it took over from too, until it follows none, see
// `Track::picked_by`.
//
// A saved playlist follows a smart playlist too once it's saved from a
// queue that follows one, which isn't endless, see
// `queue_following_copied()`, and keeps following it while other tracks
// play in the queue. It takes in all the new tracks, at its end, as only
// the queue plays while they come in, see `take_playlist_arrivals()`: none
// wait to be offered, and none are mixed in. It ends with its row's Stop
// Adding New Tracks, with Remove All, whose Undo puts it back, and once
// it's deleted; and as the queue's does, once the smart playlist is deleted
// or its rule changed

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
};

use adw::prelude::*;
use glib::variant::FromVariant;

use super::*;
use crate::{
    library::Arrivals,
    rule_files::{LoadError, SmartRule},
    search_query::{Mode, Query, SortBy},
};

// The most new tracks that come into the queue at once without being asked,
// as when a music folder is added; more wait to be added, see
// `Following::offered`
const MAX_ARRIVALS: usize = 300;

// How long the tracks left in a queue that an endless smart playlist plays
// in can last before it picks more, in seconds, see `top_up_queue()`: long
// enough for the rule to be carried out and the tracks read before the
// last one ends, as the next track is handed over a few seconds before
const ENDLESS_AHEAD: u64 = 10 * 60;
// How many tracks that can play such a queue keeps after the current one,
// however long they last: a few long ones, as the movements of a symphony,
// can outlast `ENDLESS_AHEAD`, and Next is off once nothing follows, see
// `Window::update_next_action()`, so it would wait for the tracks to be
// picked and read on the last one, if it only picked more there
const ENDLESS_TRACKS_AHEAD: usize = 3;
// The most tracks such a queue grows to; past them, it stops taking more
const MAX_ENDLESS_TRACKS: u32 = 10_000;

// The setting that keeps what the playlists follow, see `Followings`
const FOLLOWED: &str = "followed-smart-playlists";

// A following as the setting keeps it: its values by their names, which
// are these, and those that a newer version adds, see `Following::others`
type Entry = HashMap<String, glib::Variant>;
const SMART_PLAYLIST: &str = "smart-playlist";
const RULE: &str = "rule";
const LIBRARY: &str = "library";
const ARRIVAL: &str = "arrival";
const RANDOM_ORDER: &str = "random-order";
const OFFERED: &str = "offered";

// What the queue follows
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Following {
    // The name of the smart playlist, and its rule as it played
    pub(super) name: String,
    pub(super) rule: String,
    // The id of the library, and the last arrival number of its files that
    // the queue has taken in, see `library::rule_arrivals()`
    pub(super) library_id: String,
    pub(super) last_arrival: i64,
    // Whether the queue keeps its rule's random order, see
    // `library::random_order()`, so that new tracks are mixed in as into a
    // shuffled queue: from when it starts until a sort, whose Undo puts it
    // back. Shuffle and Unshuffle leave it as it is
    pub(super) random_order: bool,
    // The new tracks that came in too many at once to add them without
    // asking, see `MAX_ARRIVALS`, which wait to be added from the Queue
    // row's menu or the toast that offers them, by the arrival numbers of
    // their files: those past the first and up to the second. The queue's
    // number has moved on past them. They're kept with the rest, so that
    // they still wait after a rename, a restart, and in the Undo that puts
    // the following back; see `Offer` for their files
    pub(super) offered: Option<(i64, i64)>,
    // The values of its entry in the setting that a newer version wrote,
    // which are written back as they are
    pub(super) others: Entry,
}

impl Following {
    // For a smart playlist made by the user that plays now, whose rule,
    // `query`, written `rule`, picked its tracks from the library of
    // `tracks.library_id`, up to its arrival number then; none for a rule
    // that can't be followed, see `followable()`
    pub(super) fn of_played(
        name: &str,
        rule: &str,
        query: &Query,
        tracks: &library::RuleTracks,
        endless: bool,
    ) -> Option<Self> {
        followable(query, endless).then(|| Self {
            name: name.to_string(),
            rule: rule.to_string(),
            library_id: tracks.library_id.clone(),
            last_arrival: tracks.last_arrival,
            random_order: library::random_order(query).is_some(),
            offered: None,
            others: Entry::new(),
        })
    }

    // As the setting keeps it. Without the name of a smart playlist, its
    // rule, the library's id or the number, or with a value of another type
    // than this version gives it, it's no following; without numbers that
    // leave some between them, no tracks wait
    fn from_entry(mut entry: Entry) -> Option<Self> {
        // None when the value has another type, and no value when there's
        // none. The type is checked first, as glib takes a tuple from a
        // longer one
        fn take<T: FromVariant>(entry: &mut Entry, name: &str) -> Option<Option<T>> {
            match entry.remove(name) {
                None => Some(None),
                Some(value) => value
                    .is::<T>()
                    .then(|| value.get::<T>())
                    .flatten()
                    .map(Some),
            }
        }
        let name: String = take(&mut entry, SMART_PLAYLIST)??;
        let rule = take(&mut entry, RULE)??;
        let library_id = take(&mut entry, LIBRARY)??;
        let last_arrival = take(&mut entry, ARRIVAL)??;
        let random_order = take(&mut entry, RANDOM_ORDER)?.unwrap_or_default();
        let offered = take::<(i64, i64)>(&mut entry, OFFERED)?;
        (!name.is_empty()).then_some(Self {
            name,
            rule,
            library_id,
            last_arrival,
            random_order,
            offered: offered.filter(|(after, up_to)| up_to > after),
            others: entry,
        })
    }

    fn entry(&self) -> Entry {
        let mut entry = self.others.clone();
        entry.insert(SMART_PLAYLIST.to_string(), self.name.to_variant());
        entry.insert(RULE.to_string(), self.rule.to_variant());
        entry.insert(LIBRARY.to_string(), self.library_id.to_variant());
        entry.insert(ARRIVAL.to_string(), self.last_arrival.to_variant());
        entry.insert(RANDOM_ORDER.to_string(), self.random_order.to_variant());
        if let Some(offered) = self.offered {
            entry.insert(OFFERED.to_string(), offered.to_variant());
        }
        entry
    }

    fn query(&self) -> Query {
        Query::parse(&self.rule, Mode::Rule)
    }

    // Whether it still follows the smart playlist whose rule is now `rule`,
    // none when it's gone or can't be read, and which is `endless` or not: a
    // rule changed from Bach to Handel mustn't feed Handel into a queue of
    // Bach, nor one given a limit take in anything, unless it's endless, see
    // `followable()`. The rules are compared as they're read, not as their
    // text, so that a change to how rules are written out doesn't end it
    fn holds(&self, rule: Option<&Query>, endless: bool) -> bool {
        rule.is_some_and(|rule| followable(rule, endless) && *rule == self.query())
    }

    // Whether it's an endless smart playlist's, whose rule has a limit
    pub(super) fn is_endless(&self) -> bool {
        self.query().directives().is_limited()
    }

    // What a playlist saved from the queue follows: what the queue does,
    // from where it is, and from the first of the tracks that wait for the
    // queue, as a saved playlist takes in all of them, see
    // `take_playlist_arrivals()`; but not an endless smart playlist, which
    // only the queue follows
    fn copied(&self) -> Option<Self> {
        (!self.is_endless()).then(|| Self {
            last_arrival: self.first_needed(),
            offered: None,
            ..self.clone()
        })
    }

    // The arrival number past which it takes in tracks: the number before
    // those that wait, or else the last that came in
    fn first_needed(&self) -> i64 {
        self.offered.map_or(self.last_arrival, |(after, _)| after)
    }

    // Whether it follows the same smart playlist by the same rule as
    // another, whatever their numbers
    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.name == other.name && self.query() == other.query()
    }

    // Whether it takes in the new tracks of the same library by the same
    // rule as another, whatever their names and numbers, as a smart
    // playlist renamed does
    fn same_rule_as(&self, other: &Self) -> bool {
        self.library_id == other.library_id && self.query() == other.query()
    }

    // Whether the tracks that come in are mixed in, rather than put at the
    // end, see `Queue::mix_in()`: while the queue is shuffled, or keeps its
    // rule's random order; and whether they all weigh the same then, as in
    // the rule's `random` order, which the shuffle's weights don't go by
    fn mixes_in(&self, shuffled: bool) -> Option<bool> {
        if shuffled {
            Some(false)
        } else if self.random_order {
            Some(library::random_order(&self.query()) == Some(SortBy::Random))
        } else {
            None
        }
    }
}

// What the playlists follow, by their names, empty for the queue, as the
// `followed-smart-playlists` setting keeps them. The entries of the other
// playlists are kept as they are, those this version can't read too
struct Followings(HashMap<String, Entry>);

impl Followings {
    fn load(settings: &gio::Settings) -> Self {
        Self(settings.get(FOLLOWED))
    }

    fn store(&self, settings: &gio::Settings) -> Result<(), glib::BoolError> {
        settings.set(FOLLOWED, self.variant())
    }

    // As `ToVariant` makes it, which puts each value in a `v`; `Into`, which
    // `Settings::set()` takes, would leave them as they are
    fn variant(&self) -> glib::Variant {
        self.0.to_variant()
    }

    fn get(&self, playlist: &str) -> Option<Following> {
        self.0
            .get(playlist)
            .cloned()
            .and_then(Following::from_entry)
    }

    // Whether a playlist follows something, also when this version can't
    // read what
    fn has(&self, playlist: &str) -> bool {
        self.0.contains_key(playlist)
    }

    fn set(&mut self, playlist: &str, following: Option<&Following>) {
        match following {
            Some(following) => self.0.insert(playlist.to_string(), following.entry()),
            None => self.0.remove(playlist),
        };
    }

    // A playlist of the new name follows what the old one did, if
    // anything; one left behind by a playlist of that name that went
    // outside the app goes
    fn rename(&mut self, playlist: &str, new_name: &str) {
        self.0.remove(new_name);
        if let Some(entry) = self.0.remove(playlist) {
            self.0.insert(new_name.to_string(), entry);
        }
    }

    // Only the queue's and those of the playlists of `names` are kept, as
    // a playlist deleted outside the app would keep its number for good,
    // see `changes_after()`, and a playlist made later with its name would
    // take it on
    fn retain_playlists(&mut self, names: &[String]) {
        self.0
            .retain(|playlist, _| playlist.is_empty() || names.contains(playlist));
    }

    // The lowest arrival number that a following still needs, see
    // `library::scan()`: the first of the tracks that wait, or the last
    // that came in. None while nothing takes in new tracks, as an endless
    // smart playlist doesn't
    fn changes_after(&self) -> Option<i64> {
        self.0
            .keys()
            .filter_map(|playlist| self.get(playlist))
            .filter(|following| !following.is_endless())
            .map(|following| following.first_needed())
            .min()
    }

    // What the saved playlists follow, by their names, in their order
    fn of_playlists(&self) -> Vec<(String, Following)> {
        let mut playlists: Vec<(String, Following)> = self
            .0
            .keys()
            .filter(|playlist| !playlist.is_empty())
            .filter_map(|playlist| Some((playlist.clone(), self.get(playlist)?)))
            .collect();
        playlists.sort_by(|(a, _), (b, _)| a.cmp(b));
        playlists
    }
}

// A run that takes in the new tracks, see `Window::take_arrivals()`, which
// ends once it's dropped, wherever it went: it waits for the loads with the
// tracks it read, and goes with them
struct ArrivalsRun(glib::WeakRef<Window>);

impl Drop for ArrivalsRun {
    fn drop(&mut self) {
        if let Some(win) = self.0.upgrade() {
            win.end_taking_arrivals();
        }
    }
}

// An add of the tracks that wait, see `Window::add_offered_arrivals()`,
// which ends once it's dropped. Add New Tracks is off while any is going,
// as reading thousands of tracks shows nothing for seconds, and another
// click would read them all again
struct OfferAdding(glib::WeakRef<Window>);

impl OfferAdding {
    fn new(win: &Window) -> Self {
        let adding = &win.imp().adding_offer;
        adding.set(adding.get() + 1);
        win.show_following();
        Self(win.downgrade())
    }
}

impl Drop for OfferAdding {
    fn drop(&mut self) {
        if let Some(win) = self.0.upgrade() {
            let adding = &win.imp().adding_offer;
            adding.set(adding.get().saturating_sub(1));
            win.show_following();
        }
    }
}

// Where the tracks to add come from: a run after a scan, which keeps
// `taken` as what the queue follows, with the number they were taken up
// to, or those that waited to be added, see `Following::offered`, whose
// number has moved on, with whether they're all of them, see `Offer`
enum Arriving {
    // The run ends once this is dropped
    Run { taken: Following, _run: ArrivalsRun },
    Offered { covered: i64, _adding: OfferAdding },
}

// The files of the tracks that wait to be added, see `Following::offered`,
// as the run that found them read them, or as they were read again for
// their numbers, see `Window::read_offer()`; and the number up to which
// they're all of them. While a music folder is away, as a drive that isn't
// plugged in, the tracks read again come in only up to its first file, see
// `library::rule_arrivals()`, and those past it still wait once the others
// are added, until the end of a scan reads them again, see
// `Window::read_offer_after_scan()`. A run's are all of them, as its number
// stops where they do
pub(super) struct Offer {
    following: Following,
    files: Vec<gio::File>,
    covered: i64,
}

impl Offer {
    // Whether they're the files of those that wait for `following`,
    // whatever its name
    fn is_for(&self, following: &Following) -> bool {
        self.following.offered == following.offered && self.following.same_rule_as(following)
    }

    // Whether they're those of all the tracks that wait
    fn whole(&self) -> bool {
        self.following
            .offered
            .is_none_or(|(_, last)| self.covered >= last)
    }
}

impl Window {
    pub(super) fn setup_following(&self) {
        // Marks left by a crash, as between a following that ended and the
        // removal of its file; but not those of a following this version
        // can't read, as one a newer Dismas started, which it keeps
        if !Followings::load(&self.imp().settings).has("") {
            playlists::save_picked(&[]);
        }
        self.show_following();
        // Those that waited when Dismas quit
        self.read_offer();
        // A toast about new tracks waits while the window is hidden, as
        // while Dismas plays in the background
        self.connect_visible_notify(|win| {
            if win.is_visible()
                && let Some(toast) = win.imp().waiting_arrivals_toast.take()
            {
                win.show_arrivals_toast(toast);
            }
        });
    }

    // What the queue follows, if anything
    pub(super) fn following(&self) -> Option<Following> {
        self.following_of("")
    }

    // A file tagged again can be new to what a playlist follows, see
    // `changed_tracks`, so the scan keeps its tracks' rows from before while
    // one follows: from the first scan, which reads the files tagged while
    // Dismas was closed
    pub(super) fn update_changes_after(&self) {
        let imp = self.imp();
        imp.library_view
            .set_changes_after(Followings::load(&imp.settings).changes_after());
    }

    // What a playlist follows, empty for the queue
    pub(super) fn following_of(&self, playlist: &str) -> Option<Following> {
        Followings::load(&self.imp().settings).get(playlist)
    }

    // Changes what the playlists follow, and keeps it, unless it's the same
    fn change_followings(&self, change: impl FnOnce(&mut Followings)) {
        let settings = &self.imp().settings;
        let mut followings = Followings::load(settings);
        let before = followings.variant();
        change(&mut followings);
        if followings.variant() != before
            && let Err(e) = followings.store(settings)
        {
            log::warn!("Unable to store the smart playlists the playlists follow: {e}");
        }
    }

    // Keeps what a playlist follows, empty for the queue. Once it stops, at
    // once, so that a crash can't leave a smart playlist's rule feeding
    // another playlist
    fn store_following(&self, playlist: &str, following: Option<&Following>) {
        self.change_followings(|followings| followings.set(playlist, following));
        if following.is_none() {
            gio::Settings::sync();
        }
    }

    // Keeps what a saved playlist follows, see `set_following()` for the
    // queue's
    fn set_playlist_following(&self, playlist: &str, following: Option<&Following>) {
        self.store_following(playlist, following);
        self.show_following();
    }

    // Stop Adding New Tracks, in a saved playlist's menu
    pub(super) fn stop_playlist_following(&self, playlist: &str) {
        if !playlist.is_empty() {
            self.set_playlist_following(playlist, None);
        }
    }

    // Save as Playlist… on a queue that follows a smart playlist: the saved
    // playlist follows it too, from where the queue is, and goes on doing
    // so while other tracks play. Not an endless one, which only the queue
    // follows, as it takes more tracks as it's about to end. The tracks that
    // wait for the queue go on waiting for it alone
    pub(super) fn queue_following_copied(&self, playlist: &str) {
        if let Some(copied) = self.following().as_ref().and_then(Following::copied) {
            self.set_playlist_following(playlist, Some(&copied));
        }
    }

    // Before the rows are made again, which go by what's shown then
    pub(super) fn playlist_following_renamed(&self, playlist: &str, new_name: &str) {
        self.change_followings(|followings| followings.rename(playlist, new_name));
        self.show_following();
    }

    pub(super) fn retain_playlist_followings(&self, names: &[String]) {
        self.change_followings(|followings| followings.retain_playlists(names));
    }

    pub(super) fn playlist_following_deleted(&self, playlist: &str) {
        if self.following_of(playlist).is_some() {
            self.set_playlist_following(playlist, None);
        }
    }

    // Keeps what the queue follows, see `store_following()`. The files
    // read for the tracks that waited for something else go, and those of
    // the tracks that wait for it are read, if they aren't
    pub(super) fn set_following(&self, following: Option<&Following>) {
        let imp = self.imp();
        self.store_following("", following);
        let stale = |offer: &Offer| following.is_none_or(|following| !offer.is_for(following));
        if imp.offered_arrivals.borrow().as_ref().is_some_and(stale) {
            imp.offered_arrivals.take();
        }
        self.show_following();
        self.read_offer();
    }

    // The Queue's row says that the queue follows, and its menu has Stop
    // Adding New Tracks while it does, and Add New Tracks while some that
    // came in too many at once wait, which is off while the queue can't
    // take them in, see `can_take_arrivals()`, and while they're being
    // added, see `OfferAdding`; so it's shown again once another playlist
    // is selected too. The toasts' buttons are those actions, see
    // `arrivals_toast()`
    pub(super) fn show_following(&self) {
        let imp = self.imp();
        let followings = Followings::load(&imp.settings);
        let following = followings.get("");
        let offered = following.as_ref().and_then(|following| {
            let offer = imp.offered_arrivals.borrow();
            let offer = offer
                .as_ref()
                .filter(|offer| offer.is_for(following) && !offer.files.is_empty())?;
            Some(offer.files.len())
        });
        let can_add = imp.adding_offer.get() == 0
            && following
                .as_ref()
                .is_some_and(|following| self.can_take_arrivals(following));
        self.action_set_enabled("win.stop-adding-new-tracks", following.is_some());
        self.action_set_enabled("win.add-new-tracks", offered.is_some() && can_add);
        imp.library_view
            .set_changes_after(followings.changes_after());
        // The saved playlists that follow a smart playlist, and its name
        let playlist_followings = followings
            .of_playlists()
            .into_iter()
            .map(|(playlist, following)| (playlist, following.name))
            .collect();
        let page = &imp.playlists_page;
        page.set_playlist_followings(&playlist_followings);
        let shown = following
            .as_ref()
            .map(|following| (following.name.as_str(), following.is_endless()));
        imp.follows_endless
            .set(shown.is_some_and(|(_, endless)| endless));
        // Play after it ended picks more, see `top_up_for_play()`, while
        // the queue is selected, rather than a saved playlist
        let selected = self.selected_playlist();
        let queue_selected = selected.is_empty();
        let player = self.player();
        player.set_tops_up(imp.follows_endless.get() && queue_selected);
        // Once it stops, as by Stop Adding New Tracks, Play that waits
        // starts over now, rather than when the helping comes, which can be
        // after a scan. Switching to another playlist ends the wait by its
        // tracks
        if queue_selected && !imp.follows_endless.get() {
            player.no_more_tracks();
        }
        page.set_queue_following(shown);
        page.set_queue_offer(offered);
        // The pane's title menu stops what the selected playlist follows,
        // as its row's menu here does, as it's where the tracks are shown
        let follows = if queue_selected {
            following.is_some()
        } else {
            playlist_followings.contains_key(&selected)
        };
        self.show_title_stop(follows.then_some(selected));
    }

    // Puts Stop Adding New Tracks in the playlist pane's title menu for the
    // selected playlist `stop_for`, empty for the queue, with the action of
    // its row's menu on the Playlists page, or takes it out with none. In
    // place, only once it changes, so that the menu stays as it is while
    // it's open. The queue's action is on while it follows, also while
    // another playlist is selected, for the Queue's row, so the item can't
    // be hidden by it, as that row's is
    fn show_title_stop(&self, stop_for: Option<String>) {
        let imp = self.imp();
        if *imp.title_stop_for.borrow() == stop_for {
            return;
        }
        let section = &imp.title_stop_section;
        section.remove_all();
        if let Some(playlist) = &stop_for {
            let item = gio::MenuItem::new(Some(&i18n("Stop Adding _New Tracks")), None);
            if playlist.is_empty() {
                item.set_action_and_target_value(Some("win.stop-adding-new-tracks"), None);
            } else {
                item.set_action_and_target_value(
                    Some("win.stop-playlist-following"),
                    Some(&playlist.to_variant()),
                );
            }
            section.append_item(&item);
        }
        imp.title_stop_for.replace(stop_for);
    }

    // Whether the queue can take in new tracks now. Mixing them in needs
    // the tracks to come and the one playing, which only a loaded queue
    // has, so while a saved playlist is selected, a queue in a shuffled
    // order takes them in once it's selected again; any other queue takes
    // them at the end of its file
    fn can_take_arrivals(&self, following: &Following) -> bool {
        self.selected_playlist().is_empty()
            || following.mixes_in(playlists::is_shuffled("")).is_none()
    }

    // Once the tracks of a smart playlist made by the user are in the
    // queue, in place of those it had, see `LoadOptions::following`
    pub(super) fn start_following(&self, following: &Following) {
        // The same track can be current again, with tracks to come
        self.imp().topped_up_for.take();
        self.set_following(Some(following));
        self.release_waiting_helping();
        self.take_arrivals();
    }

    // Add, Add to Queue and Play Next on all the tracks of a smart playlist
    // made by the user that its tracks page shows, see
    // `shown_whole_following()`, once they're read: what the queue follows
    // once they're in it, in place of what it followed, if anything, when
    // they take over from that, see `takes_over()`. The tracks of the one
    // it followed keep their marks, with its name, until the queue follows
    // none. When they don't take over, they're added as any tracks are,
    // without marks
    pub(super) fn taking_over(&self, following: Following) -> Option<Following> {
        let queue_selected = self.selected_playlist().is_empty();
        takes_over(self.following().as_ref(), &following, queue_selected).then_some(following)
    }

    // Stop Adding New Tracks, and the queue's tracks replaced or cleared:
    // the tracks the queue has stay, and the toast about new ones goes, so
    // that its button is always about what the queue follows. The marks of
    // the tracks the smart playlists put in go, those of the ones it took
    // over from too, and from the tracks the Undo of a removal would put
    // back; Remove All took its Undo out first, which keeps them for the
    // Undo that puts the following back
    pub(super) fn stop_following(&self) {
        if self.following().is_some() {
            self.set_following(None);
        }
        let imp = self.imp();
        imp.topped_up_for.take();
        imp.waiting_arrivals_toast.take();
        imp.offer_toast_asked.set(false);
        self.dismiss_arrivals_toast();
        self.unmark_picks();
        playlists::save_picked(&[]);
        self.release_waiting_helping();
    }

    // The queue's tracks, and those the Undo of a removal would put back,
    // which a smart playlist put in, see `Track::picked_by`. Those of a
    // saved playlist, while it's selected, are never marked
    fn marked_tracks(&self) -> Vec<Track> {
        let mut tracks = self.player().queue().tracks();
        tracks.extend(self.removed_tracks());
        tracks.retain(Track::is_picked);
        tracks
    }

    fn unmark_picks(&self) {
        mark_picked(&self.marked_tracks(), "");
    }

    // The tracks marked as picked by the smart playlist `name` say
    // `new_name` once it's renamed, in the file too, which keeps them while
    // a saved playlist is selected, and has those of the queue's tracks
    // while they're read, which are marked from it once they're in, see
    // `mark_reloaded_picks()`. Meanwhile the queue's marks aren't saved, as
    // the file would lose those of the tracks not in yet
    fn rename_picks(&self, name: &str, new_name: &str) {
        let reading = self.imp().loads.get() > 0;
        let queue_selected = self.selected_playlist().is_empty();
        if reading || !queue_selected {
            playlists::rename_picked(name, new_name);
        }
        if !queue_selected {
            return;
        }
        let tracks = self.marked_tracks();
        let renamed: Vec<&Track> = tracks
            .iter()
            .filter(|track| track.picked_by() == name)
            .collect();
        if !renamed.is_empty() {
            mark_picked(renamed, new_name);
            if !reading {
                self.save_queue_picks();
            }
        }
    }

    // A removal that took out the last of the queue's tracks that a smart
    // playlist put in, the `removed` runs, ends the following, as Remove
    // All does, so that it adds nothing more to the tracks left, which are
    // the user's own; what it followed, for the removal's Undo to put back,
    // with its tracks, which keep their marks as Remove All's do, see
    // `stop_following()`. While the tracks of a smart playlist it took over
    // from are left, it goes on, as ending it would take away their marks,
    // which the Undo couldn't put back. Not for a saved playlist, whose
    // tracks are never marked, nor for a queue with none to begin with, as
    // one that followed before the marks were kept
    pub(super) fn picks_removed(&self, removed: &[RemovedRun]) -> Option<Following> {
        if !self.selected_playlist().is_empty() {
            return None;
        }
        let took_picks = removed
            .iter()
            .flat_map(|run| &run.tracks)
            .any(Track::is_picked);
        if !took_picks || self.player().queue().tracks().iter().any(Track::is_picked) {
            return None;
        }
        let following = self.following()?;
        debug!(
            "The last track that '{}' put in the queue was removed",
            following.name
        );
        self.stop_following();
        Some(following)
    }

    // Marks the tracks just read for the queue that a smart playlist put
    // in, see `Track::picked_by`, before they're in it: all those of one
    // that plays in place of the queue, or takes over from the one it
    // follows, `played`, see `taking_over()`; and of the queue's own tracks
    // reloaded, as at startup, see `mark_reloaded_picks()`
    pub(super) fn mark_loaded_picks(
        &self,
        tracks: &[Track],
        played: Option<&Following>,
        reloaded: bool,
    ) {
        match played {
            Some(played) => mark_picked(tracks, &played.name),
            None if reloaded => self.mark_reloaded_picks(tracks),
            None => {}
        }
    }

    // The queue's own tracks reloaded, as at startup, or when it's switched
    // back to: those its file of marked tracks keeps, as many copies of
    // each as it has, each with its smart playlist's name, see
    // `picked_among()`, or the one it follows, for a mark that has none. A
    // queue that follows nothing has no such file, see `stop_following()`
    // and `setup_following()`. One whose following this version can't
    // read keeps the marks with a name, as the queue is saved with those
    // its tracks have, see `save_queue_picks()`
    fn mark_reloaded_picks(&self, tracks: &[Track]) {
        if !self.selected_playlist().is_empty() {
            return;
        }
        let following = self.following();
        if following.is_none() && !Followings::load(&self.imp().settings).has("") {
            return;
        }
        let followed = following.as_ref().map(|following| following.name.as_str());
        let picked: Vec<(String, String)> = playlists::load_picked()
            .into_iter()
            .map(|pick| (pick.file.uri().to_string(), pick.by))
            .collect();
        if picked.is_empty() {
            return;
        }
        let uris: Vec<String> = tracks.iter().map(Track::uri).collect();
        for (track, by) in tracks.iter().zip(picked_among(&uris, &picked)) {
            match by {
                Some("") => {
                    if let Some(followed) = followed {
                        track.set_picked_by(followed);
                    }
                }
                Some(by) => track.set_picked_by(by),
                None => {}
            }
        }
    }

    // The same, for the queue emptied for other tracks, or by Remove All,
    // and for a saved playlist emptied by Remove All while it's selected;
    // what it followed, for the Undo to put back, with the tracks that
    // waited for it. A saved playlist emptied leaves the queue in its file,
    // still following
    pub(super) fn queue_cleared(&self) -> Option<Following> {
        let playlist = self.selected_playlist();
        let following = self.following_of(&playlist);
        if playlist.is_empty() {
            self.stop_following();
        } else if following.is_some() {
            self.set_playlist_following(&playlist, None);
        }
        following
    }

    // An Undo put back the queue that followed, or its tracks
    pub(super) fn put_back_following(&self, following: Option<&Following>) {
        if let Some(following) = following {
            self.start_following(following);
        }
    }

    // The same for the selected playlist, the queue or a saved one, whose
    // tracks Remove All's Undo put back
    pub(super) fn put_back_selected_following(&self, following: Option<&Following>) {
        let playlist = self.selected_playlist();
        if playlist.is_empty() {
            self.put_back_following(following);
        } else if let Some(following) = following {
            self.set_playlist_following(&playlist, Some(following));
            self.take_playlist_arrivals();
        }
    }

    // A smart playlist was renamed in the editor: the queue and the saved
    // playlists follow it under its new name, and the tracks that wait for
    // it still do; the queue's tracks it put in say its new name, also
    // when the queue follows another one, which took over from it, and so
    // do the following that a removal's Undo puts back, and the queue that
    // the Undo of a replaced queue does
    pub(super) fn following_renamed(&self, name: &str, new_name: &str) {
        if let Some(mut following) = self.following().filter(|following| following.name == name) {
            following.name = new_name.to_string();
            self.set_following(Some(&following));
        }
        self.rename_picks(name, new_name);
        self.removal_following_renamed(name, new_name);
        self.replaced_following_renamed(name, new_name);
        self.change_followings(|followings| {
            for (playlist, mut following) in followings.of_playlists() {
                if following.name == name {
                    following.name = new_name.to_string();
                    followings.set(&playlist, Some(&following));
                }
            }
        });
        self.show_following();
    }

    // A smart playlist was changed or deleted: the saved playlists that
    // followed it stop, unless its rule is the same, as the queue does,
    // see `check_following()`. The ones that still follow, without those
    // whose rule can't be read now, which still follow, but take in nothing
    pub(super) fn check_playlist_followings(&self) -> Vec<(String, Following)> {
        Followings::load(&self.imp().settings)
            .of_playlists()
            .into_iter()
            .filter(|(playlist, following)| {
                let rule = match rule_now(&following.name) {
                    RuleNow::Rule(query, _) => Some(*query),
                    RuleNow::Gone => None,
                    RuleNow::Unknown => return false,
                };
                let holds = following.holds(rule.as_ref(), false);
                if !holds {
                    debug!("'{playlist}' no longer follows '{}'", following.name);
                    self.set_playlist_following(playlist, None);
                }
                holds
            })
            .collect()
    }

    // What the queue follows, once its smart playlist is checked to be there
    // with the same rule, see `Following::holds()`; if it isn't, the queue
    // stops following it. None, but still following, while the rule can't
    // be read, see `RuleNow::Unknown`
    pub(super) fn check_following(&self) -> Option<Following> {
        let following = self.following()?;
        let (query, endless) = match rule_now(&following.name) {
            RuleNow::Rule(query, endless) => (Some(*query), endless),
            RuleNow::Gone => (None, false),
            RuleNow::Unknown => return None,
        };
        if following.holds(query.as_ref(), endless) {
            return Some(following);
        }
        debug!(
            "The queue no longer follows the smart playlist '{}'",
            following.name
        );
        self.stop_following();
        None
    }

    // Sort puts the queue in an order of its own, which new tracks go at the
    // end of; whether it was the rule's random order, for Sort's Undo to
    // put back
    pub(super) fn end_random_order(&self) -> bool {
        match self.following() {
            Some(mut following) if following.random_order => {
                following.random_order = false;
                self.set_following(Some(&following));
                true
            }
            _ => false,
        }
    }

    pub(super) fn put_back_random_order(&self) {
        if let Some(mut following) = self.following() {
            following.random_order = true;
            self.set_following(Some(&following));
        }
    }

    // Takes in the new tracks of the smart playlist the queue follows: after
    // each scan, when the following starts or an Undo puts it back, and once
    // the queue's tracks are loaded again, as a shuffled queue that isn't
    // loaded leaves them waiting. One run at a time, and another after it if
    // one was asked for meanwhile. A worker carries out the rule over the
    // library, with the folders hidden as the next reload of the albums
    // hides them, as the scan that just finished can have found a drive.
    // The tracks the queue's file has are left out, so that they aren't
    // counted as new, see `lacked_by_queue()`
    pub(super) fn take_arrivals(&self) {
        let imp = self.imp();
        if self.arrivals_wait_for_renames() || imp.taking_arrivals.busy() {
            return;
        }
        // The scan ends with another run, see `scan-finished`. Read in the
        // middle of it, an album whose tracks are written in two of its
        // chunks would match only in the second, and its tracks in the first
        // would be passed over; a scan that starts before the worker reads
        // leaves the number as it was before, and none of its files come
        // in, see `seen::settled_arrival()`
        if self.library_scanning() {
            return;
        }
        let Some(following) = self.check_following() else {
            return;
        };
        if !self.can_take_arrivals(&following) {
            return;
        }
        imp.taking_arrivals.start();
        let run = ArrivalsRun(self.downgrade());
        let query = following.query();
        let sources = library::SearchSources::of_folders(&imp.settings);
        let folders = library::music_folders(&imp.settings);
        let (library_id, after) = (following.library_id.clone(), following.last_arrival);
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let arrivals = gio::spawn_blocking(move || {
                    let (hidden, away) = hidden_folders(&folders);
                    let mut arrivals = library::rule_arrivals(
                        &query,
                        Some(&sources),
                        (&hidden, &away),
                        &library_id,
                        after,
                        None,
                    )?;
                    arrivals.paths = lacked_by_queue(arrivals.paths);
                    Some(arrivals)
                })
                .await
                .ok()
                .flatten();
                if let Some(arrivals) = arrivals {
                    win.took_arrivals(following, arrivals, run).await;
                }
            }
        ));
    }

    // A queue that an endless smart playlist plays in, about to end, picks
    // more of its tracks, `remaining` being how long the tracks left last,
    // in seconds, the current one's rest too, when it's due, see
    // `top_up_due()`: once for each track that's current, while the queue
    // is selected. Not with Repeat All or Repeat Track, with which it never
    // ends. This is asked at each position, so it looks at what the window
    // has before what the settings and the rule's file have
    pub(super) fn top_up_when_due(&self, remaining: u64) {
        let imp = self.imp();
        let player = self.player();
        let queue = player.queue();
        if imp.topping_up.get()
            || !top_up_due(
                remaining,
                queue.playable_after_current(ENDLESS_TRACKS_AHEAD),
            )
            || !self.may_top_up()
        {
            return;
        }
        let Some(current) = queue.current() else {
            return;
        };
        let uri = current.uri();
        if imp.topped_up_for.borrow().as_deref() == Some(uri.as_str()) {
            return;
        }
        if !self
            .following()
            .is_some_and(|following| following.is_endless())
        {
            return;
        }
        imp.topped_up_for.replace(Some(uri));
        if let Some(following) = self.endless_following() {
            self.top_up_queue(following, Asked::of(player, player.state().playing()));
        }
    }

    // Play on a queue that an endless smart playlist plays in, once it
    // ended, waits for more of its tracks, see
    // `AudioPlayer::set_playback_state()`: they're picked as when it's about
    // to end, and play once they're in. With none, or no such playlist, the
    // queue starts over, as Play does after any queue ended, see
    // `AudioPlayer::no_more_tracks()`. What gives nothing while the library
    // changes is picked again, see `put_helping()`
    pub(super) fn top_up_for_play(&self) {
        let imp = self.imp();
        // Its helping is the answer, see `put_helping()`
        if imp.topping_up.get() {
            return;
        }
        let player = self.player();
        let Some(following) = self.endless_following() else {
            player.no_more_tracks();
            return;
        };
        imp.topped_up_for
            .replace(player.queue().current().as_ref().map(Track::uri));
        self.top_up_queue(following, Asked::of(player, true));
    }

    // Whether the queue can take more tracks of an endless smart playlist,
    // by what the window has: it's selected, follows one, and doesn't repeat
    fn may_top_up(&self) -> bool {
        self.imp().follows_endless.get()
            && self.player().queue().repeat_mode() == RepeatMode::Consecutive
            && self.selected_playlist().is_empty()
    }

    // The endless smart playlist the queue follows, if the queue can take
    // more of its tracks, see `may_top_up()`, its rule is still the one it
    // plays, see `check_following()`, and the queue isn't too long for more
    // of its tracks, which ends the following
    fn endless_following(&self) -> Option<Following> {
        if !self.may_top_up() {
            return None;
        }
        let following = self.check_following().filter(Following::is_endless)?;
        if self.player().queue().n_tracks() >= MAX_ENDLESS_TRACKS {
            self.stop_following();
            // The limit, not the queue's length, which a last helping can
            // have taken past it
            self.add_toast(ni18n_k(
                // Translators: `{playlist}` and `{n}` must be left
                // unmodified; they're expanded to the name of a smart
                // playlist, and to the length at which a queue stops taking
                // more of its tracks, e.g. 10000
                "No more tracks from “{playlist}” are added, as the queue has reached one track",
                "No more tracks from “{playlist}” are added, as the queue has reached {n} tracks",
                MAX_ENDLESS_TRACKS,
                &[
                    ("playlist", &following.name),
                    ("n", &MAX_ENDLESS_TRACKS.to_string()),
                ],
            ));
            return None;
        }
        Some(following)
    }

    // Picks more tracks of the endless smart playlist the queue follows,
    // among those the queue doesn't have, see `library::rule_tracks_lacking()`,
    // and puts them at its end, as arrivals are, see `add_arrivals()`, and
    // never mixed in, as they're the rule's own helping. They play on if
    // the queue ran out meanwhile while it played, see `Asked`, or if Play
    // waits for them, see `AudioPlayer::play_on()`
    fn top_up_queue(&self, following: Following, asked: Asked) {
        let imp = self.imp();
        imp.topping_up.set(true);
        let had: HashSet<PathBuf> = self
            .player()
            .queue()
            .tracks()
            .iter()
            .filter_map(|track| track.file().path())
            .collect();
        let query = following.query();
        // The folders are looked at as the rule is carried out, as when the
        // new tracks come in, rather than taken from the last reload of the
        // albums, which a drive plugged in or taken out can be ahead of
        let sources = library::SearchSources::of_folders(&imp.settings);
        let folders = library::music_folders(&imp.settings);
        // Whether the library changed while they're picked, see
        // `put_helping()`
        let settles = imp.library_settles.get();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let found = gio::spawn_blocking(move || {
                    let (hidden, _) = hidden_folders(&folders);
                    library::rule_tracks_lacking(&query, Some(&sources), &hidden, &had)
                })
                .await
                .ok()
                .flatten();
                let files: Vec<gio::File> = found.map_or_default(|found| files_of(found.paths));
                let tracks = read_tracks(files).await;
                win.after_startup(move |win| {
                    win.after_loads(move |win| {
                        win.put_helping(following, tracks, asked, settles);
                    });
                });
            }
        ));
    }

    // Puts the tracks picked for the queue at its end, if it still plays
    // the endless smart playlist they were picked for, and is selected; a
    // helping that can't be put in is asked for again, once the queue is
    // selected and plays again, or now if Play waits for it. The music goes
    // on if it ran out meanwhile, when it played as they were `asked` for,
    // or ran out since, and not if they were asked for long after it ended,
    // as for a track moved to another file. They come in while the library is
    // scanned, or the renames are followed, rather than once that's over,
    // as the music could run out meanwhile: they leave out the units with
    // the files the queue has under their old paths, those that the scan
    // is still writing, and, for a rule that reads the play stats, those
    // whose stats are still at their old URIs, see
    // `library::rule_tracks_lacking()`; and once the queue's are
    // moved, `put_lacked()` leaves them out. A helping that gives
    // nothing while the library changes, or after it changed since it was
    // picked, as `settles` tells, is picked again, see `pick_again()`, as no
    // position asks again on the last track, nor once the music stopped:
    // a scan can have added the tracks it would pick, or the renames moved
    // the files it left out. Each time, the player hears that the looking
    // is over, which plays on or starts over if Play waits, see
    // `AudioPlayer::no_more_tracks()`
    fn put_helping(&self, read: Following, tracks: Vec<Track>, asked: Asked, settles: u64) {
        let imp = self.imp();
        imp.topping_up.set(false);
        let player = self.player();
        if !self
            .following()
            .is_some_and(|following| following.same_as(&read))
            || !self.selected_playlist().is_empty()
        {
            imp.topped_up_for.take();
            // What the queue follows now, if Play waits for it
            if player.state().wants_tracks() {
                self.top_up_for_play();
            }
            return;
        }
        let put = self.put_lacked(tracks, None);
        if put == 0 {
            match pick_again(settles, imp.library_settles.get(), self.library_settling()) {
                Some(PickAgain::OnceSettled) => {
                    debug!("Picking more tracks again once the library settles");
                    imp.topping_up.set(true);
                    let put = move |win: &Self| win.put_helping(read, Vec::new(), asked, settles);
                    imp.waiting_helping.replace(Some(Box::new(put)));
                    return;
                }
                Some(PickAgain::Now) => {
                    if let Some(following) = self.endless_following() {
                        debug!("Picking more tracks again, as the library changed meanwhile");
                        self.top_up_queue(following, asked);
                        return;
                    }
                }
                None => (),
            }
        }
        if put > 0 {
            player.play_on(asked.playing(player));
        }
        // Also when only tracks that can't play came, which aren't next
        player.no_more_tracks();
    }

    // Once the library settled, a helping that gave nothing while it
    // changed, see `put_helping()`, which is then picked again, or waits
    // again if it's changing again
    pub(super) fn put_waiting_helping(&self) {
        if let Some(put) = self.imp().waiting_helping.take() {
            self.after_loads(put);
        }
    }

    // The same once the queue follows another smart playlist, or none: a
    // helping that waits for the library would keep any other from being
    // picked till then, see `topping_up`, also those of the endless smart
    // playlist played since. Put now, it's for a following that's over,
    // which gives way to what the queue follows now, if Play waits for it;
    // or picked again, if an Undo put back the one it was for. Once the
    // change that ended the following is over, as when it clears the queue
    fn release_waiting_helping(&self) {
        if self.imp().waiting_helping.borrow().is_some() {
            glib::idle_add_local_once(clone!(
                #[weak(rename_to = win)]
                self,
                move || win.put_waiting_helping()
            ));
        }
    }

    // The saved playlists that follow a smart playlist take in its new tracks
    // after each scan, as the queue does, see `take_arrivals()`, each its
    // own, by its own number. All of them, at the end of the playlist, and
    // of its order from before a shuffle: in the player while it's selected,
    // and in its file otherwise. One whose smart playlist is gone, or whose
    // rule changed, stops following it. One run at a time, and another
    // after it if one was asked for meanwhile; once no tracks are read, as
    // a playlist being switched to would be saved without them
    pub(super) fn take_playlist_arrivals(&self) {
        let imp = self.imp();
        if self.library_scanning() {
            return;
        }
        if self.arrivals_wait_for_renames() || imp.taking_playlist_arrivals.busy() {
            return;
        }
        let followings = self.check_playlist_followings();
        if followings.is_empty() {
            return;
        }
        imp.taking_playlist_arrivals.start();
        let sources = library::SearchSources::of_folders(&imp.settings);
        let folders = library::music_folders(&imp.settings);
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let found = gio::spawn_blocking(move || {
                    let (hidden, away) = hidden_folders(&folders);
                    followings
                        .into_iter()
                        .filter_map(|(playlist, following)| {
                            let arrivals = library::rule_arrivals(
                                &following.query(),
                                Some(&sources),
                                (&hidden, &away),
                                &following.library_id,
                                following.last_arrival,
                                None,
                            )?;
                            Some((playlist, following, arrivals))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                // The selected one's tracks are read first, as the queue's
                // are, see `add_arrivals()`
                let selected = win.selected_playlist();
                let mut read = Vec::new();
                for (playlist, following, arrivals) in found {
                    let tracks = if playlist == selected {
                        let files = arrivals.paths.iter().map(gio::File::for_path).collect();
                        Some(read_tracks(files).await)
                    } else {
                        None
                    };
                    read.push((playlist, following, arrivals, tracks));
                }
                win.after_startup(move |win| {
                    win.after_loads(move |win| {
                        for (playlist, following, arrivals, tracks) in read {
                            win.put_playlist_arrivals(&playlist, &following, arrivals, tracks);
                        }
                        if win.imp().taking_playlist_arrivals.finish() {
                            win.take_playlist_arrivals();
                        }
                    });
                });
            }
        ));
    }

    // Puts a saved playlist's new tracks at its end, if it still follows
    // what was `read`, and moves its number on: in the player, with the
    // `tracks` read for them, while it's selected, or in its file. The
    // tracks the playlist has are left out, as the queue leaves out its
    // own. Selected or not since they were read, they're taken again
    fn put_playlist_arrivals(
        &self,
        playlist: &str,
        read: &Following,
        arrivals: Arrivals,
        tracks: Option<Vec<Track>>,
    ) {
        let selected = self.selected_playlist() == playlist;
        if self.following_of(playlist).as_ref() != Some(read) || selected != tracks.is_some() {
            self.imp().taking_playlist_arrivals.ask();
            return;
        }
        let Arrivals {
            paths,
            library_id,
            last_arrival,
        } = arrivals;
        let taken = Following {
            library_id,
            last_arrival,
            ..read.clone()
        };
        // Nothing came in, as after most scans: the playlist and its copy
        // are left as they are
        if paths.is_empty() {
            if taken != *read {
                self.set_playlist_following(playlist, Some(&taken));
            }
            return;
        }
        let added = if let Some(tracks) = tracks {
            self.put_lacked(tracks, None)
        } else {
            let had = playlists::load(playlist).unwrap_or_default();
            let files = files_of(lacked(paths, &had));
            if let Err(e) = playlists::append_missing_unshuffled(playlist, &files) {
                log::warn!("Unable to keep the order of the playlist '{playlist}': {e}");
            }
            match playlists::append_missing(playlist, &files) {
                Ok(added) => {
                    self.shown_playlist_added_to(playlist, &added);
                    self.playlist_saved(playlist);
                    added.len()
                }
                // Taken again after the next scan
                Err(e) => {
                    log::warn!("Unable to add the new tracks to '{playlist}': {e}");
                    return;
                }
            }
        };
        self.set_playlist_following(playlist, Some(&taken));
        if added > 0 {
            let message = ni18n_k(
                // Translators: `{smart}`, `{playlist}` and `{n}` must be left
                // unmodified; they are expanded to the name of a smart
                // playlist, to the name of a saved playlist that takes in
                // the new tracks of the library its rule picks, and to how
                // many came in
                "Added one new track from “{smart}” to “{playlist}”",
                "Added {n} new tracks from “{smart}” to “{playlist}”",
                added as u32,
                &[
                    ("smart", &read.name),
                    ("playlist", playlist),
                    ("n", &added.to_string()),
                ],
            );
            self.add_toast(message);
        }
    }

    fn end_taking_arrivals(&self) {
        if self.imp().taking_arrivals.finish() {
            self.take_arrivals();
        }
    }

    // What the worker found for the following `read`: the queue's number
    // becomes the library's, also when nothing came in, or when the library
    // isn't the one its number was of, whose numbers the tracks that waited
    // were known by. Past `MAX_ARRIVALS`, the tracks are only offered, once.
    // While some wait to be added, those that come in join them, so that
    // the numbers they wait between, `Following::offered`, are those of the
    // tracks that wait, which they're read again by after a restart: added
    // in between, those the user removed since would be offered again
    async fn took_arrivals(&self, read: Following, arrivals: Arrivals, run: ArrivalsRun) {
        // Renamed, sorted or replaced while they were found: taken again as
        // things are now, unless it stopped
        let following = self.following();
        if following.as_ref() != Some(&read) {
            self.imp().taking_arrivals.set_asked(following.is_some());
            return;
        }
        let Arrivals {
            paths,
            library_id,
            last_arrival,
        } = arrivals;
        let mut taken = Following {
            library_id,
            last_arrival,
            ..read.clone()
        };
        if taken.library_id != read.library_id {
            taken.offered = None;
        }
        let files = files_of(paths);
        if files.is_empty() {
            if taken != read {
                self.set_following(Some(&taken));
            }
        } else if files.len() <= MAX_ARRIVALS && taken.offered.is_none() {
            self.add_arrivals(read, Arriving::Run { taken, _run: run }, files)
                .await;
        } else {
            // Another library gives no new tracks, so these came in past
            // the number that was read
            self.offer_arrivals(taken, read.last_arrival, files);
        }
    }

    // Adds the tracks that came in, `files`, if the queue still follows what
    // was `read`, see `Arriving`. Not as a load: a load turns the actions on
    // the queue off, and loses the Undos. With the queue selected, they're
    // read first, as `reload_changed_tracks()` reads tracks, and then put in
    // once no tracks are read for the queue, so that they don't go among
    // them, see `after_loads()`. A file that's there but can't be read now,
    // as one still being written, goes in as a track that keeps its place,
    // as it would from the queue's file, see `TrackData::missing()`, and is
    // read again with it; one that's gone doesn't. With a saved playlist
    // selected, they go at the end of the queue's file, unless the queue's
    // order is a shuffled one, see `can_take_arrivals()`
    async fn add_arrivals(&self, read: Following, arriving: Arriving, files: Vec<gio::File>) {
        let tracks = if self.selected_playlist().is_empty() {
            Some(read_tracks(files.clone()).await)
        } else {
            None
        };
        self.after_startup(move |win| {
            // The run ends once they're put in
            win.after_loads(move |win| {
                win.put_arrivals(&read, &arriving, &files, tracks);
            });
        });
    }

    // Puts in the tracks that came in, once none are read for the queue,
    // see `add_arrivals()`. Nothing plays, in an empty queue either, and the
    // pane, the page and the queue's search stay as they are
    fn put_arrivals(
        &self,
        read: &Following,
        arriving: &Arriving,
        files: &[gio::File],
        tracks: Option<Vec<Track>>,
    ) {
        // Stopped meanwhile
        let Some(following) = self.following() else {
            return;
        };
        let changed = match arriving {
            Arriving::Run { .. } => following != *read,
            // Those that waited are still the rule's when it was renamed, or
            // when more came in meanwhile
            Arriving::Offered { .. } => !following.same_rule_as(read),
        };
        if changed {
            if let Arriving::Run { .. } = arriving {
                self.imp().taking_arrivals.ask();
            }
            return;
        }
        // Another playlist was selected meanwhile: they're read again for
        // it. A run takes them again as things are now, without moving the
        // number, and those that waited are added again, if the queue can
        // take them in now
        if self.selected_playlist().is_empty() != tracks.is_some() {
            match arriving {
                Arriving::Run { .. } => self.imp().taking_arrivals.ask(),
                Arriving::Offered { .. } => self.add_offered_arrivals(),
            }
            return;
        }
        let mixes_in = following.mixes_in(playlists::is_shuffled(""));
        let added = match tracks {
            Some(tracks) => self.put_lacked(tracks, mixes_in),
            // Mixing them in waits until the queue is loaded, see
            // `can_take_arrivals()`
            None if mixes_in.is_some() => return,
            None => {
                // Marked first, as `store_queue()` does: a crash in between
                // leaves a mark on a track the queue lacks, which no track
                // takes, rather than tracks in it unmarked for good, as they
                // don't come in again
                let had = playlists::load("").unwrap_or_default();
                let lacked = playlists::missing_files(&had, files);
                if let Err(e) = playlists::append_picked(&following.name, &lacked) {
                    log::warn!("Unable to mark the new tracks of the queue: {e}");
                }
                match playlists::append_missing("", &lacked) {
                    Ok(added) => {
                        self.shown_playlist_added_to("", &added);
                        added.len()
                    }
                    // Taken again after the next scan
                    Err(e) => {
                        log::warn!("Unable to add the new tracks to the queue: {e}");
                        return;
                    }
                }
            }
        };
        match arriving {
            Arriving::Run { taken, .. } => self.set_following(Some(taken)),
            Arriving::Offered { covered, .. } => self.offered_added(read, files, *covered),
        }
        if added > 0 {
            self.add_arrivals_toast(&following, added);
        }
    }

    // Puts the tracks that the selected playlist lacks among those it has:
    // at its end, or mixed in, with every unit weighing the same when
    // `mixes_in` says so. The order from before a shuffle gets them at its
    // end, before the queue is saved, as a shuffle keeps it first: a crash in
    // between leaves paths there that the queue lacks, which Unshuffle
    // leaves out, and the queue's number not yet moved, so they come in
    // again. For the queue, they're marked as picked by the smart playlist
    // it follows, see `Track::picked_by`, and not for a saved playlist,
    // which takes in its new tracks too. How many it lacked
    fn put_lacked(&self, tracks: Vec<Track>, mixes_in: Option<bool>) -> usize {
        let queue = self.player().queue();
        let mut had: HashSet<String> = queue.tracks().iter().map(Track::uri).collect();
        let tracks: Vec<Track> = tracks
            .into_iter()
            .filter(|track| had.insert(track.uri()))
            .collect();
        if tracks.is_empty() {
            return 0;
        }
        let playlist = self.selected_playlist();
        if playlist.is_empty()
            && let Some(following) = self.following()
        {
            mark_picked(&tracks, &following.name);
        }
        let files: Vec<gio::File> = tracks.iter().map(Track::file).collect();
        if let Err(e) = playlists::append_missing_unshuffled(&playlist, &files) {
            log::warn!("Unable to keep the order of the playlist '{playlist}': {e}");
        }
        match mixes_in {
            Some(equal) => {
                let now = (!equal).then(play_stats::now);
                queue.mix_in(&tracks, play_stats::track_stats, now, &mut rand::rng());
            }
            None => queue.add_tracks(&tracks),
        }
        self.store_queue();
        tracks.len()
    }

    // Says how many new tracks came into the queue, and from which smart
    // playlist, with a button to stop the following
    fn add_arrivals_toast(&self, following: &Following, n_tracks: usize) {
        let message = ni18n_k(
            // Translators: `{playlist}` and `{n}` must be left unmodified;
            // they are expanded to the name of a smart playlist that the
            // queue follows, and to the number of new tracks of the library
            // its rule picked, which were added to the queue
            "Added one new track from “{playlist}” to the queue",
            "Added {n} new tracks from “{playlist}” to the queue",
            n_tracks as u32,
            &[("playlist", &following.name), ("n", &n_tracks.to_string())],
        );
        let toast = arrivals_toast(&message, &i18n("Stop"), "win.stop-adding-new-tracks");
        self.show_arrivals_toast(toast);
    }

    // Too many tracks came in at once to add them without asking, as when a
    // music folder is added: they wait to be added, see
    // `Following::offered`, with those that waited already, and a toast says
    // how many, with Add. When the files of those that waited aren't read,
    // as after a restart, the toast waits for them, see `offer_read()`, so
    // that it counts them all, as the menu does. `taken` is what the queue
    // follows with its number past them, up to which they're all of them,
    // see `Offer`, and `after` its number before
    fn offer_arrivals(&self, mut taken: Following, after: i64, files: Vec<gio::File>) {
        let imp = self.imp();
        // With the files of those that waited, if they're read, and all of
        // them; otherwise all of them are read again, see `read_offer()`
        let waited = imp
            .offered_arrivals
            .take()
            .filter(|offer| offer.is_for(&taken) && offer.whole());
        let offer = match (taken.offered, waited) {
            (None, _) => Some(files),
            (Some(_), Some(waited)) => {
                let more = playlists::missing_files(&waited.files, &files);
                Some([waited.files, more].concat())
            }
            (Some(_), None) => None,
        };
        let first = taken.offered.map_or(after, |(first, _)| first);
        taken.offered = Some((first, taken.last_arrival));
        let n_files = offer.as_ref().map(Vec::len);
        if let Some(files) = offer {
            imp.offered_arrivals.replace(Some(Offer {
                following: taken.clone(),
                files,
                covered: taken.last_arrival,
            }));
        }
        imp.offer_toast_asked.set(n_files.is_none());
        self.set_following(Some(&taken));
        if let Some(n_files) = n_files {
            self.offer_toast(&taken, n_files);
        }
    }

    // Says how many new tracks wait to be added for what the queue follows,
    // `n_files`, with Add
    fn offer_toast(&self, following: &Following, n_files: usize) {
        let message = ni18n_k(
            // Translators: `{playlist}` and `{n}` must be left unmodified;
            // they are expanded to the name of a smart playlist that the
            // queue follows, and to the number of new tracks of the library
            // its rule picks, too many to add them to the queue without
            // asking
            "One new track matches “{playlist}”",
            "{n} new tracks match “{playlist}”",
            n_files as u32,
            &[("playlist", &following.name), ("n", &n_files.to_string())],
        );
        let toast = arrivals_toast(&message, &i18n("Add"), "win.add-new-tracks");
        self.show_arrivals_toast(toast);
    }

    // Reads the files of the tracks that wait to be added for what the
    // queue follows, see `Following::offered`, unless they're read, or being
    // read: after a restart, and once an Undo puts the following back. The
    // tracks the queue's file has are left out, as those that came in
    // between two lots that came in too many at once. In a worker, as for
    // `take_arrivals()`, and not in the middle of a scan, which can be
    // reading the tracks again for a new version of the library's schema:
    // the scan ends with another read, see `scan-finished`. One read at a
    // time; one asked for meanwhile reads again once it's over, in place of
    // what it read
    pub(super) fn read_offer(&self) {
        let imp = self.imp();
        if self.library_scanning() {
            return;
        }
        let Some(following) = self.following() else {
            return;
        };
        let Some((after, up_to)) = following.offered else {
            return;
        };
        let read = imp
            .offered_arrivals
            .borrow()
            .as_ref()
            .is_some_and(|offer| offer.is_for(&following));
        if read {
            return;
        }
        if imp.reading_offer.busy() {
            return;
        }
        imp.reading_offer.start();
        let query = following.query();
        let sources = library::SearchSources::of_folders(&imp.settings);
        let folders = library::music_folders(&imp.settings);
        let library_id = following.library_id.clone();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let read = gio::spawn_blocking(move || {
                    let (hidden, away) = hidden_folders(&folders);
                    let arrivals = library::rule_arrivals(
                        &query,
                        Some(&sources),
                        (&hidden, &away),
                        &library_id,
                        after,
                        Some(up_to),
                    )?;
                    // Short of `up_to` when a folder that's away stopped
                    // them; another library gives none, and nothing waits
                    let covered = if arrivals.library_id == library_id {
                        arrivals.last_arrival.min(up_to)
                    } else {
                        up_to
                    };
                    Some((lacked_by_queue(arrivals.paths), covered))
                })
                .await
                .ok()
                .flatten();
                // Asked again, as at the end of a scan, or read in the
                // middle of one
                if win.imp().reading_offer.finish() || win.library_scanning() {
                    win.read_offer();
                    return;
                }
                let files = read.map(|(paths, covered)| (files_of(paths), covered));
                win.offer_read(&following, files);
            }
        ));
    }

    // At the end of a scan, which can have found a drive that was away: the
    // tracks that wait are read again, unless they're all of them, see
    // `Offer`
    pub(super) fn read_offer_after_scan(&self) {
        let imp = self.imp();
        let partial = imp
            .offered_arrivals
            .borrow()
            .as_ref()
            .is_some_and(|offer| !offer.whole());
        if partial {
            imp.offered_arrivals.take();
            self.show_following();
        }
        self.read_offer();
    }

    // The files read for the tracks that wait for `read`, see
    // `read_offer()`, none when the library couldn't be read, with the
    // number up to which they're all of them, see `Offer`. Without any when
    // they're all of them, as when the queue has them all, or the rule no
    // longer gives them, nothing waits any more, so the rule isn't carried
    // out again after every scan. While a folder that's away stopped them,
    // an empty offer is kept, and the end of a scan reads them again. The
    // toast that waited for them, see `offer_arrivals()`, shows now
    fn offer_read(&self, read: &Following, files: Option<(Vec<gio::File>, i64)>) {
        let imp = self.imp();
        let Some(mut following) = self.following() else {
            return;
        };
        // Others wait now
        if following.offered != read.offered || !following.same_rule_as(read) {
            self.read_offer();
            return;
        }
        let toast = imp.offer_toast_asked.take();
        // Read again after a change to what the queue follows, or a scan
        let Some((files, covered)) = files else {
            return;
        };
        let offer = Offer {
            following: read.clone(),
            files,
            covered,
        };
        if offer.files.is_empty() && offer.whole() {
            following.offered = None;
            self.set_following(Some(&following));
            return;
        }
        let n_files = offer.files.len();
        imp.offered_arrivals.replace(Some(offer));
        self.show_following();
        if toast && n_files > 0 {
            self.offer_toast(&following, n_files);
        }
    }

    // Adds the tracks that wait to be added, see `Following::offered`, from
    // the Queue row's menu or the toast, while the queue can take them in
    pub(super) fn add_offered_arrivals(&self) {
        let Some(following) = self
            .following()
            .filter(|following| self.can_take_arrivals(following))
        else {
            return;
        };
        let (files, covered) = match &*self.imp().offered_arrivals.borrow() {
            Some(offer) if offer.is_for(&following) && !offer.files.is_empty() => {
                (offer.files.clone(), offer.covered)
            }
            _ => return,
        };
        let arriving = Arriving::Offered {
            covered,
            _adding: OfferAdding::new(self),
        };
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                win.add_arrivals(following, arriving, files).await;
            }
        ));
    }

    // Those that waited for `read`, `files`, are in the queue, or its file,
    // now, and they were all of them up to `covered`, see `Offer`: what
    // waits goes on from there, as tracks the user removed from the queue
    // since would otherwise be offered again when what waits is read again,
    // see `lacked_by_queue()`. Nothing waits any more, unless more came in
    // meanwhile, which still do, or a music folder was away when they were
    // read, which stopped them short; then what's past them is read again
    fn offered_added(&self, read: &Following, files: &[gio::File], covered: i64) {
        let imp = self.imp();
        let Some(mut following) = self.following() else {
            return;
        };
        let Some((first, last)) = following.offered else {
            return;
        };
        // What came in meanwhile, read with those that were added, unless
        // it's being read, maybe from before they were
        let more = following.offered != read.offered;
        let waiting = imp
            .offered_arrivals
            .take()
            .filter(|offer| more && offer.is_for(&following));
        following.offered = still_offered((first, last), covered);
        if let Some(mut offer) = waiting {
            let added: HashSet<glib::GString> = files.iter().map(FileExt::uri).collect();
            offer.files.retain(|file| !added.contains(&file.uri()));
            if offer.files.is_empty() && offer.whole() {
                following.offered = None;
            } else {
                offer.following = following.clone();
                imp.offered_arrivals.replace(Some(offer));
            }
        }
        // Which reads what still waits, unless it's read
        self.set_following(Some(&following));
    }

    // Shows a toast about new tracks, in place of the one before. There's
    // one at a time, and an Undo toast takes its place, see
    // `add_undo_toast()`, so that the Undo doesn't wait behind it. While
    // the window is hidden, it waits until it shows, see `setup_following()`
    fn show_arrivals_toast(&self, toast: adw::Toast) {
        let imp = self.imp();
        self.dismiss_arrivals_toast();
        if !self.is_visible() {
            imp.waiting_arrivals_toast.replace(Some(toast));
            return;
        }
        imp.arrivals_toast.set(Some(&toast));
        imp.toast_overlay.add_toast(toast);
    }

    pub(super) fn dismiss_arrivals_toast(&self) {
        if let Some(toast) = self.imp().arrivals_toast.upgrade() {
            toast.dismiss();
        }
    }
}

// The tracks of `files` that come into a playlist, read as the queue's
// tracks are read, see `load_tracks()`. A file that's there but can't be
// read now, as one still being written, gives a track that keeps its
// place, see `TrackData::missing()`, and is read again with it; one that's
// gone gives none
async fn read_tracks(files: Vec<gio::File>) -> Vec<Track> {
    let mut tracks = Vec::new();
    if files.is_empty() {
        return tracks;
    }
    let receiver = load_tracks(files, true);
    while let Ok(data) = receiver.recv().await {
        tracks.extend(
            data.into_iter()
                .filter(|data| data.missing_reason() != Some(Missing::NotFound))
                .map(Track::new),
        );
    }
    tracks
}

// A toast about new tracks, whose button activates `action`, and is off
// while the action is: Add while the queue can't take them in, see
// `Window::show_following()`. A plain toast, as an Undo toast dismisses
// the Undo that's up
fn arrivals_toast(message: &str, button: &str, action: &str) -> adw::Toast {
    let toast = utils::plain_toast(message);
    toast.set_button_label(Some(button));
    toast.set_action_name(Some(action));
    toast
}

// How the music stood as more tracks of an endless smart playlist were
// asked for, see `Window::put_helping()`
#[derive(Clone, Copy, Debug)]
struct Asked {
    // Whether it played
    playing: bool,
    // How many times the queue had run out, see `AudioPlayer::runs_out()`
    runs_out: u64,
}

impl Asked {
    fn of(player: &AudioPlayer, playing: bool) -> Self {
        Self {
            playing,
            runs_out: player.runs_out(),
        }
    }

    // Whether it played, or ran out since, as when Play was pressed on a
    // paused last track after they were asked for, while the library was
    // scanned: they play on as if they'd come in time
    fn playing(self, player: &AudioPlayer) -> bool {
        self.playing || player.runs_out() != self.runs_out
    }
}

// A followed smart playlist's rule, as its file has it now, see
// `rule_now()`
#[derive(Debug, PartialEq)]
enum RuleNow {
    // The rule, and whether it's endless, see `SmartRule::is_endless()`
    Rule(Box<Query>, bool),
    // Deleted, or with a rule that can't be carried out, as one changed by
    // hand: what followed it stops
    Gone,
    // In a newer syntax, which this version leaves as it is, or a file that
    // can't be read now, as on a read error: what follows it still does,
    // but takes in nothing meanwhile
    Unknown,
}

fn rule_now(name: &str) -> RuleNow {
    rule_now_of(rule_files::load(name))
}

fn rule_now_of(loaded: Result<SmartRule, LoadError>) -> RuleNow {
    match loaded {
        Ok(rule) => match rule.query() {
            Ok(query) => RuleNow::Rule(Box::new(query), rule.is_endless()),
            Err(_) => RuleNow::Gone,
        },
        Err(LoadError::Missing) => RuleNow::Gone,
        Err(LoadError::Newer | LoadError::Unreadable) => RuleNow::Unknown,
    }
}

// Whether a queue can follow a rule: not one with a limit, as a track that
// came in would have to push another out, unless it's `endless`, which
// takes more of its tracks before the queue runs out, see
// `SmartRule::is_endless()`
fn followable(rule: &Query, endless: bool) -> bool {
    !rule.directives().is_limited() || endless
}

// Whether a queue that an endless smart playlist plays in picks more of
// its tracks, by how long the tracks left last, `remaining`, in seconds,
// and how many that can play come `after` the current one, counted up to
// `ENDLESS_TRACKS_AHEAD`: from `ENDLESS_AHEAD` before the end, or once
// fewer than `ENDLESS_TRACKS_AHEAD` follow, and so on the last track, which
// can be longer, after which no position would ask again. Also while the
// library is scanned or the renames are followed, as the music could run
// out meanwhile, see `put_helping()`
fn top_up_due(remaining: u64, after: usize) -> bool {
    after < ENDLESS_TRACKS_AHEAD || remaining < ENDLESS_AHEAD
}

// What becomes of a helping that gave nothing, see `put_helping()`
#[derive(Debug, PartialEq, Eq)]
enum PickAgain {
    Now,
    OnceSettled,
}

// Whether a helping that gave nothing is picked again, by how many times
// the library had settled when it was picked, `then`, and has `now`, see
// `library_settled()`, and whether it's `settling`: once it settles, while
// it changes; now, if it changed while they were picked; and not
// otherwise, as it would give nothing again. By the times it settled, as
// a scan and its renames can start and end while they're picked
fn pick_again(then: u64, now: u64, settling: bool) -> Option<PickAgain> {
    if settling {
        Some(PickAgain::OnceSettled)
    } else if now != then {
        Some(PickAgain::Now)
    } else {
        None
    }
}

// The numbers the tracks wait between, see `Following::offered`, once
// those that waited between `offered` are added, which were all of them up
// to `covered`, see `Offer`: none once that's all of them
fn still_offered((first, last): (i64, i64), covered: i64) -> Option<(i64, i64)> {
    (covered < last).then_some((first.max(covered), last))
}

// The folders whose tracks a rule leaves out, as the next reload of the
// albums leaves them out, and among them, the music folders that are away,
// as a drive that isn't plugged in, whose tracks come back with it, which
// the tracks that come in wait for, see `library::rule_arrivals()`; the
// folders left out of the library on purpose don't count. This blocks, see
// `library::roots()`
fn hidden_folders(folders: &[library::MusicFolder]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let roots = library::roots(folders);
    (roots.hidden(), roots.unavailable)
}

// The paths, among those of the tracks that came in, of the tracks that
// the queue's file lacks, in their order. Those it has aren't new to the
// queue, and would count among the new tracks, towards `MAX_ARRIVALS`
// too, though none of them is added: a smart playlist played in the middle
// of a scan gives the tracks of the files the scan had numbered by then,
// with the number from before it, see `seen::settled_arrival()`, so they
// all come in again once it's over. This blocks
fn lacked_by_queue(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if paths.is_empty() {
        return paths;
    }
    lacked(paths, &playlists::load("").unwrap_or_default())
}

// The paths that aren't those of the files of `queue`
fn lacked(paths: Vec<PathBuf>, queue: &[gio::File]) -> Vec<PathBuf> {
    let queue: HashSet<glib::GString> = queue.iter().map(FileExt::uri).collect();
    paths
        .into_iter()
        .filter(|path| !queue.contains(&gio::File::for_path(path).uri()))
        .collect()
}

// Whether the tracks of a smart playlist added to the queue, `added`, take
// over from the one it `followed`, if any: only an endless one, which picks
// more tracks before the queue runs out from then on, and only while the
// queue is selected, as it's the only one that picks more. It takes over
// from an endless one, and starts a queue that follows none, whose tracks
// added by hand play first. The tracks of one without a limit are only
// added, as it would take in new tracks instead, as the queue does for the
// one it plays; and so are an endless one's added to a queue that takes
// in new tracks, which goes on doing so
fn takes_over(followed: Option<&Following>, added: &Following, queue_selected: bool) -> bool {
    queue_selected && added.is_endless() && followed.is_none_or(Following::is_endless)
}

// Marks the tracks as put in the queue by the rule of the smart playlist
// `name`, or unmarks them with an empty one, see `Track::picked_by`
fn mark_picked<'a>(tracks: impl IntoIterator<Item = &'a Track>, name: &str) {
    for track in tracks {
        track.set_picked_by(name);
    }
}

// The names that the queue's tracks, by their URIs in its order, are
// marked with again once it's read, by `picked`, the URIs its file of
// marked tracks keeps and their names, in the queue's order: as many
// copies of each, from the first, as the file has, each with the next name
// it has for it, so that a copy added by hand stays unmarked; and none for
// a URI the queue lacks. The file doesn't say which copy was picked, so
// after a copy added by hand was put before it, by Play Next, a drag or a
// sort, the mark goes to that one: the same file, and as many marks
fn picked_among<'a>(uris: &[String], picked: &'a [(String, String)]) -> Vec<Option<&'a str>> {
    let mut left: HashMap<&str, VecDeque<&str>> = HashMap::new();
    for (uri, by) in picked {
        left.entry(uri.as_str()).or_default().push_back(by.as_str());
    }
    uris.iter()
        .map(|uri| left.get_mut(uri.as_str())?.pop_front())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uris(names: &[&str]) -> Vec<String> {
        names
            .iter()
            .map(|name| format!("file:///music/{name}"))
            .collect()
    }

    // The marks of the file, each the URI of a track and the name of the
    // smart playlist that picked it
    fn marks(marked: &[(&str, &str)]) -> Vec<(String, String)> {
        marked
            .iter()
            .map(|(by, name)| (format!("file:///music/{name}"), by.to_string()))
            .collect()
    }

    #[test]
    fn the_marked_tracks_are_marked_again_once_read() {
        let queue = uris(&["a", "b", "c"]);
        assert_eq!(
            picked_among(&queue, &marks(&[("Bach", "c"), ("Händel", "a")])),
            [Some("Händel"), None, Some("Bach")]
        );
        // Nothing kept, as for a queue that follows nothing
        assert_eq!(picked_among(&queue, &[]), [None, None, None]);
    }

    // The rule never picks a track the queue has, so a second copy was
    // added by hand, or by a smart playlist that took over, whose copy
    // comes after
    #[test]
    fn a_copy_added_by_hand_stays_unmarked() {
        let queue = uris(&["a", "b", "a", "a"]);
        assert_eq!(
            picked_among(&queue, &marks(&[("Bach", "a")])),
            [Some("Bach"), None, None, None]
        );
        assert_eq!(
            picked_among(&queue, &marks(&[("Bach", "a"), ("Händel", "a")])),
            [Some("Bach"), None, Some("Händel"), None]
        );
    }

    // As after a crash between the file of marks and the queue's, or a
    // track removed while the queue wasn't read
    #[test]
    fn marks_without_their_tracks_mark_nothing() {
        let queue = uris(&["a", "b"]);
        let picked = marks(&[("Bach", "x"), ("Bach", "b"), ("Bach", "b"), ("Bach", "y")]);
        assert_eq!(picked_among(&queue, &picked), [None, Some("Bach")]);
    }

    // Only an endless smart playlist takes over, from an endless one or
    // from none, while the queue is selected
    #[test]
    fn an_endless_smart_playlist_takes_over_from_another() {
        let endless = following("Bach", "composer:bach limit:2h by:track");
        let added = following("Händel", "composer:händel limit:2h by:track");
        let open = following("Händel", "composer:händel by:track");
        assert!(takes_over(Some(&endless), &added, true));
        // The one it follows again, from where the library is now
        assert!(takes_over(Some(&endless), &endless, true));
        // One that takes in new tracks only adds its tracks
        assert!(!takes_over(Some(&endless), &open, true));
        // Nor does one added to a queue that takes in new tracks
        assert!(!takes_over(Some(&open), &added, true));
        // A queue that follows nothing keeps going with it, but not with
        // one that takes in new tracks
        assert!(takes_over(None, &added, true));
        assert!(!takes_over(None, &open, true));
        // Nor while a saved playlist is selected, whose tracks are added to
        assert!(!takes_over(Some(&endless), &added, false));
    }

    fn following(name: &str, rule: &str) -> Following {
        Following {
            name: name.to_string(),
            rule: rule.to_string(),
            library_id: "0123".to_string(),
            last_arrival: 7,
            random_order: false,
            offered: None,
            others: Entry::new(),
        }
    }

    #[test]
    fn the_setting_keeps_what_the_queue_follows() {
        let kept = Following {
            random_order: true,
            offered: Some((3, 7)),
            ..following("Bach", "composer:bach sort:shuffle by:whole-work")
        };
        assert_eq!(Following::from_entry(kept.entry()), Some(kept));
        // Through a variant, as the settings keep it
        let mut followings = Followings(HashMap::new());
        followings.set("", Some(&following("Bach", "bach by:track")));
        let variant = followings.variant();
        assert_eq!(
            variant.type_().as_str(),
            "a{sa{sv}}",
            "the type of `followed-smart-playlists`"
        );
        let followings = Followings(variant.get().unwrap());
        assert_eq!(followings.get(""), Some(following("Bach", "bach by:track")));
        // Nothing followed
        assert_eq!(followings.get("Bach"), None);
        let mut followings = followings;
        followings.set("", None);
        assert!(followings.0.is_empty());
    }

    // A playlist saved from a queue that follows follows the same, from the
    // first of the tracks that wait for the queue, and not an endless one;
    // the
    // saved playlists' entries follow their names, in their order
    #[test]
    fn a_playlist_saved_from_the_queue_follows_what_it_does() {
        let queue = Following {
            offered: Some((3, 9)),
            last_arrival: 9,
            ..following("Bach", "composer:bach by:track")
        };
        assert_eq!(
            queue.copied(),
            Some(Following {
                offered: None,
                last_arrival: 3,
                ..queue.clone()
            })
        );
        assert_eq!(
            following("Bach", "composer:bach limit:2h by:track").copied(),
            None
        );

        let mut followings = Followings(HashMap::new());
        followings.set("", Some(&queue));
        followings.set("Mine", queue.copied().as_ref());
        followings.set("Another", Some(&following("Handel", "handel by:track")));
        let names = |followings: &Followings| -> Vec<String> {
            followings
                .of_playlists()
                .into_iter()
                .map(|(playlist, following)| format!("{playlist}:{}", following.name))
                .collect()
        };
        assert_eq!(names(&followings), ["Another:Handel", "Mine:Bach"]);
        followings.rename("Mine", "Ours");
        followings.rename("Gone", "Nothing");
        assert_eq!(names(&followings), ["Another:Handel", "Ours:Bach"]);
        assert!(followings.get("").is_some());
        followings.set("Another", None);
        assert_eq!(names(&followings), ["Ours:Bach"]);
        // What a playlist of a name left behind goes, by a rename onto it,
        // and once the playlist isn't there
        followings.set("Stale", Some(&following("Handel", "handel by:track")));
        followings.rename("New", "Stale");
        assert_eq!(names(&followings), ["Ours:Bach"]);
        followings.set("Gone", Some(&following("Handel", "handel by:track")));
        followings.retain_playlists(&["Ours".to_string()]);
        assert_eq!(names(&followings), ["Ours:Bach"]);
        assert!(followings.get("").is_some());
    }

    // An entry without the name of a smart playlist, or with a value of
    // another type, is no following; the tracks that wait need numbers that
    // leave some between them
    #[test]
    fn an_entry_that_cannot_be_read_is_no_following() {
        let entry = following("Bach", "bach by:track").entry();
        let without = |name: &str| {
            let mut entry = entry.clone();
            entry.remove(name);
            Following::from_entry(entry)
        };
        let with = |name: &str, value: glib::Variant| {
            let mut entry = entry.clone();
            entry.insert(name.to_string(), value);
            Following::from_entry(entry)
        };
        for name in [SMART_PLAYLIST, RULE, LIBRARY, ARRIVAL] {
            assert_eq!(without(name), None, "{name}");
        }
        assert_eq!(with(SMART_PLAYLIST, "".to_variant()), None);
        assert_eq!(with(ARRIVAL, 7_i32.to_variant()), None);
        assert_eq!(with(RANDOM_ORDER, 1_i64.to_variant()), None);
        assert_eq!(with(OFFERED, (3_i64, 7_i64, 9_i64).to_variant()), None);
        // Those that may go without a value
        assert_eq!(
            without(RANDOM_ORDER),
            Some(following("Bach", "bach by:track"))
        );
        assert_eq!(
            with(OFFERED, (7_i64, 7_i64).to_variant()),
            Some(following("Bach", "bach by:track"))
        );
    }

    // What a newer version wrote is kept: the values of an entry that this
    // version doesn't know, and the entries of the other playlists, those
    // that it can't read too
    #[test]
    fn what_a_newer_version_wrote_is_kept() {
        let mut entry = following("Bach", "bach by:track").entry();
        entry.insert("endless".to_string(), true.to_variant());
        let read = Following::from_entry(entry.clone()).unwrap();
        assert_eq!(read.name, "Bach");
        assert_eq!(read.entry(), entry);

        let unreadable = Entry::from([(SMART_PLAYLIST.to_string(), 3_u8.to_variant())]);
        let mut followings = Followings(HashMap::from([
            ("Bach".to_string(), entry.clone()),
            ("Odd".to_string(), unreadable.clone()),
        ]));
        followings.set("", Some(&following("Handel", "handel by:track")));
        followings.set("", None);
        assert_eq!(
            followings.0,
            HashMap::from([("Bach".to_string(), entry), ("Odd".to_string(), unreadable)])
        );
        assert_eq!(followings.get("Odd"), None);
    }

    #[test]
    fn a_following_holds_while_the_rule_is_the_same() {
        let kept = following("Bach", "composer:bach by:track");
        let rule = |text: &str| Query::parse(text, Mode::Rule);
        // Written another way, the same rule
        assert!(kept.holds(Some(&rule("  composer:bach   by:track ")), false));
        // Another rule, one with a limit, and no smart playlist
        assert!(kept.holds(Some(&rule("composer:bach by:track")), false));
        assert!(!kept.holds(Some(&rule("composer:handel by:track")), false));
        assert!(!kept.holds(Some(&rule("composer:bach limit:10 by:track")), false));
        assert!(!kept.holds(None, false));
        // An endless smart playlist's, while its rule keeps its limit and
        // it stays endless
        let endless = following("Bach", "composer:bach limit:10 by:track");
        assert!(endless.is_endless() && !kept.is_endless());
        assert!(endless.holds(Some(&rule("composer:bach  limit:10 by:track")), true));
        assert!(!endless.holds(Some(&rule("composer:bach limit:10 by:track")), false));
        assert!(!endless.holds(Some(&rule("composer:bach limit:20 by:track")), true));
    }

    // A rule that can't be read now isn't one that's gone: a following of
    // it is left as it is, as a newer Dismas may have written it
    #[test]
    fn only_a_rule_that_is_gone_ends_its_followings() {
        let rule = |text: &str| Query::parse(text, Mode::Rule);
        let bach = SmartRule::new(&rule("composer:bach by:track")).unwrap();
        assert_eq!(
            rule_now_of(Ok(bach)),
            RuleNow::Rule(Box::new(rule("composer:bach by:track")), false)
        );
        let endless = SmartRule::new(&rule("composer:bach limit:10 by:track")).unwrap();
        assert_eq!(
            rule_now_of(Ok(endless.with_endless(true))),
            RuleNow::Rule(Box::new(rule("composer:bach limit:10 by:track")), true)
        );
        // Edited by hand into one that can't be carried out, or deleted
        let typo = SmartRule::of_text("composr:bach by:track");
        assert_eq!(rule_now_of(Ok(typo)), RuleNow::Gone);
        assert_eq!(rule_now_of(Err(LoadError::Missing)), RuleNow::Gone);
        // In a newer syntax, or not read
        assert_eq!(rule_now_of(Err(LoadError::Newer)), RuleNow::Unknown);
        assert_eq!(rule_now_of(Err(LoadError::Unreadable)), RuleNow::Unknown);
    }

    #[test]
    fn only_a_rule_without_a_limit_is_followed() {
        let tracks = library::RuleTracks {
            library_id: "0123".to_string(),
            last_arrival: 7,
            ..Default::default()
        };
        let played = |rule: &str| {
            Following::of_played(
                "Bach",
                rule,
                &Query::parse(rule, Mode::Rule),
                &tracks,
                false,
            )
        };
        assert_eq!(
            played("composer:bach by:track"),
            Some(following("Bach", "composer:bach by:track"))
        );
        assert_eq!(played("composer:bach limit:2h by:track"), None);
        assert_eq!(played("composer:bach per:composer by:track"), None);
        // Unless it's endless
        let rule = "composer:bach limit:2h by:track";
        let endless =
            Following::of_played("Bach", rule, &Query::parse(rule, Mode::Rule), &tracks, true);
        assert!(endless.is_some_and(|following| following.is_endless()));
        assert!(played("sort:random by:album").is_some_and(|f| f.random_order));
    }

    #[test]
    fn new_tracks_are_mixed_into_a_shuffled_order() {
        let ordered = following("Bach", "composer:bach by:track");
        assert_eq!(ordered.mixes_in(false), None);
        // A shuffle weighs them by the play stats
        assert_eq!(ordered.mixes_in(true), Some(false));
        let random = Following {
            random_order: true,
            ..following("Bach", "sort:random by:track")
        };
        assert_eq!(random.mixes_in(false), Some(true));
        assert_eq!(random.mixes_in(true), Some(false));
        let shuffled = Following {
            random_order: true,
            ..following("Bach", "sort:shuffle by:track")
        };
        assert_eq!(shuffled.mixes_in(false), Some(false));
        // Once a sort ended the rule's order
        let sorted = Following {
            random_order: false,
            ..shuffled
        };
        assert_eq!(sorted.mixes_in(false), None);
    }

    #[test]
    fn the_same_smart_playlist_whatever_the_numbers() {
        let kept = following("Bach", "composer:bach by:track");
        let later = Following {
            last_arrival: 9,
            ..following("Bach", "composer:bach  by:track")
        };
        assert!(kept.same_as(&later));
        assert!(!kept.same_as(&following("Handel", "composer:bach by:track")));
        assert!(!kept.same_as(&following("Bach", "composer:handel by:track")));
    }

    // The tracks that came in are those the queue lacks, in their order:
    // those it has, as from a smart playlist played in the middle of a
    // scan, aren't counted as new
    #[test]
    fn the_tracks_the_queue_has_are_not_new_to_it() {
        let path = |name: &str| PathBuf::from(format!("/music/{name}"));
        let queue: Vec<gio::File> = ["b.opus", "Album.cue/track02"]
            .iter()
            .map(|name| gio::File::for_path(path(name)))
            .collect();
        let came_in = vec![
            path("c.opus"),
            path("b.opus"),
            path("Album.cue/track01"),
            path("Album.cue/track02"),
            path("a #1.opus"),
        ];
        assert_eq!(
            lacked(came_in.clone(), &queue),
            [path("c.opus"), path("Album.cue/track01"), path("a #1.opus")]
        );
        // A queue that was never saved lacks them all
        assert_eq!(lacked(came_in.clone(), &[]), came_in);
        assert!(lacked(Vec::new(), &queue).is_empty());
    }

    // The files read for the tracks that wait go with their numbers and the
    // rule, through a rename, as more come into the queue, and in an Undo
    // that puts the following back
    #[test]
    fn the_tracks_that_wait_are_kept_through_a_rename() {
        let waiting = Following {
            offered: Some((7, 400)),
            ..following("Bach", "composer:bach by:track")
        };
        let offer = Offer {
            following: waiting.clone(),
            files: Vec::new(),
            covered: 400,
        };
        assert!(offer.is_for(&waiting));
        assert!(offer.is_for(&Following {
            name: "JS Bach".to_string(),
            last_arrival: 410,
            ..waiting.clone()
        }));
        // More came in, another rule, another library
        assert!(!offer.is_for(&Following {
            offered: Some((7, 900)),
            ..waiting.clone()
        }));
        assert!(!offer.is_for(&Following {
            rule: "composer:handel by:track".to_string(),
            ..waiting.clone()
        }));
        assert!(!offer.is_for(&Following {
            library_id: "4567".to_string(),
            ..waiting
        }));
    }

    // Once the tracks that wait are added, those up to the number they were
    // all of them up to don't wait any more: only those past it, which a
    // folder that was away when they were read stopped short
    #[test]
    fn what_still_waits_once_the_tracks_that_waited_are_added() {
        assert_eq!(still_offered((7, 400), 400), None);
        assert_eq!(still_offered((7, 400), 250), Some((250, 400)));
        assert_eq!(still_offered((7, 400), 7), Some((7, 400)));
        let offer = |covered| Offer {
            following: Following {
                offered: Some((7, 400)),
                ..following("Bach", "composer:bach by:track")
            },
            files: Vec::new(),
            covered,
        };
        assert!(offer(400).whole());
        assert!(!offer(250).whole());
    }

    // The tracks that wait are all read while every music folder is there.
    // One that's away, as a drive that isn't plugged in, or empty, as its
    // mount point, leaves the tracks on it waiting; a folder left out of
    // the library on purpose is hidden too, but doesn't
    #[test]
    fn only_a_music_folder_that_is_away_leaves_tracks_waiting() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-hidden-XXXXXX")).unwrap();
        let there = dir.join("there");
        std::fs::create_dir_all(there.join("Left out")).unwrap();
        let empty = dir.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let left_out = library::MusicFolder {
            excluded: vec![PathBuf::from("Left out")],
            ..library::MusicFolder::new(there.clone())
        };

        assert_eq!(
            hidden_folders(std::slice::from_ref(&left_out)),
            (vec![there.join("Left out")], Vec::new())
        );
        let away = library::MusicFolder::new(dir.join("away"));
        assert_eq!(
            hidden_folders(&[left_out.clone(), away]),
            (
                vec![dir.join("away"), there.join("Left out")],
                vec![dir.join("away")]
            )
        );
        let (_, away) = hidden_folders(&[left_out, library::MusicFolder::new(empty.clone())]);
        assert_eq!(away, [empty]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    // An endless queue picks more of its tracks near its end, or once few
    // tracks follow, however long, and so on its last track, after which no
    // position would ask again
    #[test]
    fn an_endless_queue_tops_up_near_its_end() {
        assert!(!top_up_due(ENDLESS_AHEAD, ENDLESS_TRACKS_AHEAD));
        assert!(top_up_due(ENDLESS_AHEAD - 1, ENDLESS_TRACKS_AHEAD));
        // Long tracks, which outlast `ENDLESS_AHEAD`
        assert!(top_up_due(ENDLESS_AHEAD * 2, ENDLESS_TRACKS_AHEAD - 1));
        // A last track longer than `ENDLESS_AHEAD`
        assert!(top_up_due(ENDLESS_AHEAD * 2, 0));
    }

    // A helping that gave nothing is picked again once the library
    // settles, while it changes, and now if it changed meanwhile, as a
    // scan and its renames that start and end while it's picked do; not
    // when nothing changed, which would pick nothing again, over and over
    #[test]
    fn a_helping_that_gave_nothing_is_picked_again_after_the_library_changed() {
        assert_eq!(pick_again(3, 3, true), Some(PickAgain::OnceSettled));
        assert_eq!(pick_again(3, 4, true), Some(PickAgain::OnceSettled));
        assert_eq!(pick_again(3, 4, false), Some(PickAgain::Now));
        assert_eq!(pick_again(3, 3, false), None);
    }
}
