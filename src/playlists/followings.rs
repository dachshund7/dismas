// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The smart playlists that the playlists follow, as the
// `followed-smart-playlists` setting keeps them; what following does is in
// `window/following.rs`

use std::collections::HashMap;

use glib::variant::FromVariant;
use gtk::{gio, glib, prelude::*};

use crate::{
    library,
    search_query::{Mode, Query, SortBy},
};

// The setting that keeps what the playlists follow, see `Followings`
const FOLLOWED: &str = "followed-smart-playlists";

// A following as the setting keeps it: its values by their names, which
// are these, and those that a newer version adds, see `Following::others`
pub(crate) type Entry = HashMap<String, glib::Variant>;
const SMART_PLAYLIST: &str = "smart-playlist";
const RULE: &str = "rule";
const LIBRARY: &str = "library";
const ARRIVAL: &str = "arrival";
const RANDOM_ORDER: &str = "random-order";
const OFFERED: &str = "offered";

// What the queue follows
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Following {
    // The name of the smart playlist, and its rule as it played
    pub(crate) name: String,
    pub(crate) rule: String,
    // The id of the library, and the last arrival number of its files that
    // the queue has taken in, see `library::rule_arrivals()`
    pub(crate) library_id: String,
    pub(crate) last_arrival: i64,
    // Whether the queue keeps its rule's random order, see
    // `library::random_order()`, so that new tracks are mixed in as into a
    // shuffled queue: from when it starts until a sort, whose Undo puts it
    // back. Shuffle and Unshuffle leave it as it is
    pub(crate) random_order: bool,
    // The new tracks that came in too many at once to add them without
    // asking, see `MAX_ARRIVALS`, which wait to be added from the Queue
    // row's menu or the toast that offers them, by the arrival numbers of
    // their files: those past the first and up to the second. The queue's
    // number has moved on past them. They're kept with the rest, so that
    // they still wait after a rename, a restart, and in the Undo that puts
    // the following back; see `Offer` for their files
    pub(crate) offered: Option<(i64, i64)>,
    // The values of its entry in the setting that a newer version wrote,
    // which are written back as they are
    pub(crate) others: Entry,
}

impl Following {
    // For a smart playlist made by the user that plays now, whose rule,
    // `query`, written `rule`, picked its tracks from the library of
    // `tracks.library_id`, up to its arrival number then; none for a rule
    // that can't be followed, see `followable()`
    pub(crate) fn of_played(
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

    pub(crate) fn query(&self) -> Query {
        Query::parse(&self.rule, Mode::Rule)
    }

    // Whether it still follows the smart playlist whose rule is now `rule`,
    // none when it's gone or can't be read, and which is `endless` or not: a
    // rule changed from Bach to Handel mustn't feed Handel into a queue of
    // Bach, nor one given a limit take in anything, unless it's endless, see
    // `followable()`. The rules are compared as they're read, not as their
    // text, so that a change to how rules are written out doesn't end it
    pub(crate) fn holds(&self, rule: Option<&Query>, endless: bool) -> bool {
        rule.is_some_and(|rule| followable(rule, endless) && *rule == self.query())
    }

    // Whether it's an endless smart playlist's, whose rule has a limit
    pub(crate) fn is_endless(&self) -> bool {
        self.query().directives().is_limited()
    }

    // What a playlist saved from the queue follows: what the queue does,
    // from where it is, and from the first of the tracks that wait for the
    // queue, as a saved playlist takes in all of them, see
    // `take_playlist_arrivals()`; but not an endless smart playlist, which
    // only the queue follows
    pub(crate) fn copied(&self) -> Option<Self> {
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
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.name == other.name && self.query() == other.query()
    }

    // Whether it takes in the new tracks of the same library by the same
    // rule as another, whatever their names and numbers, as a smart
    // playlist renamed does
    pub(crate) fn same_rule_as(&self, other: &Self) -> bool {
        self.library_id == other.library_id && self.query() == other.query()
    }

    // Whether the tracks that come in are mixed in, rather than put at the
    // end, see `Queue::mix_in()`: while the queue is shuffled, or keeps its
    // rule's random order; and whether they all weigh the same then, as in
    // the rule's `random` order, which the shuffle's weights don't go by
    pub(crate) fn mixes_in(&self, shuffled: bool) -> Option<bool> {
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
pub(crate) struct Followings(HashMap<String, Entry>);

impl Followings {
    pub(crate) fn load(settings: &gio::Settings) -> Self {
        Self(settings.get(FOLLOWED))
    }

    pub(crate) fn store(&self, settings: &gio::Settings) -> Result<(), glib::BoolError> {
        settings.set(FOLLOWED, self.variant())
    }

    // As `ToVariant` makes it, which puts each value in a `v`; `Into`, which
    // `Settings::set()` takes, would leave them as they are
    pub(crate) fn variant(&self) -> glib::Variant {
        self.0.to_variant()
    }

    pub(crate) fn get(&self, playlist: &str) -> Option<Following> {
        self.0
            .get(playlist)
            .cloned()
            .and_then(Following::from_entry)
    }

    // Whether a playlist follows something, also when this version can't
    // read what
    pub(crate) fn has(&self, playlist: &str) -> bool {
        self.0.contains_key(playlist)
    }

    // An entry as a version wrote it, which this one may not read
    #[cfg(test)]
    pub(crate) fn set_entry(&mut self, playlist: &str, entry: Entry) {
        self.0.insert(playlist.to_string(), entry);
    }

    pub(crate) fn set(&mut self, playlist: &str, following: Option<&Following>) {
        match following {
            Some(following) => self.0.insert(playlist.to_string(), following.entry()),
            None => self.0.remove(playlist),
        };
    }

    // A playlist of the new name follows what the old one did, if
    // anything; one left behind by a playlist of that name that went
    // outside the app goes
    pub(crate) fn rename(&mut self, playlist: &str, new_name: &str) {
        self.0.remove(new_name);
        if let Some(entry) = self.0.remove(playlist) {
            self.0.insert(new_name.to_string(), entry);
        }
    }

    // The smart playlist `name` is called `new_name` now: the playlists
    // that follow it, the queue too, follow it under its new name
    pub(crate) fn rename_followed(&mut self, name: &str, new_name: &str) {
        let playlists: Vec<String> = self.0.keys().cloned().collect();
        for playlist in playlists {
            if let Some(mut following) = self.get(&playlist).filter(|f| f.name == name) {
                following.name = new_name.to_string();
                self.set(&playlist, Some(&following));
            }
        }
    }

    // Only the queue's and those of the playlists of `names` are kept, as
    // a playlist deleted outside the app would keep its number for good,
    // see `changes_after()`, and a playlist made later with its name would
    // take it on
    pub(crate) fn retain_playlists(&mut self, names: &[String]) {
        self.0
            .retain(|playlist, _| playlist.is_empty() || names.contains(playlist));
    }

    // The lowest arrival number that a following still needs, see
    // `library::scan()`: the first of the tracks that wait, or the last
    // that came in. None while nothing takes in new tracks, as an endless
    // smart playlist doesn't
    pub(crate) fn changes_after(&self) -> Option<i64> {
        self.0
            .keys()
            .filter_map(|playlist| self.get(playlist))
            .filter(|following| !following.is_endless())
            .map(|following| following.first_needed())
            .min()
    }

    // What the saved playlists follow, by their names, in their order
    pub(crate) fn of_playlists(&self) -> Vec<(String, Following)> {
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

// Whether a queue can follow a rule: not one with a limit, as a track that
// came in would have to push another out, unless it's `endless`, which
// takes more of its tracks before the queue runs out, see
// `SmartRule::is_endless()`
fn followable(rule: &Query, endless: bool) -> bool {
    !rule.directives().is_limited() || endless
}

#[cfg(test)]
mod tests {
    use super::*;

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
    // the saved playlists' entries follow their names, in their order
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
        // A following kept before `catalogue:` was renamed `catalog:`, of a
        // rule now written with the new name
        let renamed = following("Brandenburg", "catalogue:bwv1046..1051 by:track");
        assert!(renamed.holds(Some(&rule("catalog:bwv1046..1051 by:track")), false));
        assert!(renamed.same_as(&following("Brandenburg", "catalog:bwv1046..1051 by:track")));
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
}
