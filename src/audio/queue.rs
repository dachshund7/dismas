// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    hash::Hash,
    time::Duration,
};

use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use rand::Rng;

use crate::{
    audio::{
        RepeatMode, SortKey, Track,
        shuffle::{Entry, Mixed, mixed_in_order, shuffled_order},
        sort,
    },
    play_stats::TrackStats,
    utils,
    work_sections::continues_work,
};

mod imp {
    use super::*;

    #[derive(Debug, glib::Properties)]
    #[properties(wrapper_type = super::Queue)]
    pub(crate) struct Queue {
        pub(crate) store: gio::ListStore,
        #[property(get, builder(RepeatMode::default()))]
        pub(crate) repeat_mode: Cell<RepeatMode>,
        #[property(name = "current", get = Self::current, nullable, type = Option<Track>)]
        pub(crate) current_pos: Cell<Option<u32>>,
        #[property(name = "n-tracks", get = Self::n_tracks, type = u32)]
        n_tracks: std::marker::PhantomData<u32>,
        // The tracks Play Next put in, which the next ones go after while
        // they follow the current track
        pub(crate) played_next: RefCell<Vec<glib::WeakRef<Track>>>,
        // Goes up each time the queue is emptied for other tracks, as when
        // switching playlists, so that tracks removed before can't be put
        // back among those of another playlist
        #[property(get)]
        pub(crate) generation: Cell<u64>,
        // The track the music stops after, which is marked as such, see
        // `Track::stops_after`; one at a time
        #[property(get, nullable)]
        pub(crate) stop_after: RefCell<Option<Track>>,
        // The marked track, while a removal took it out of the queue, so that
        // the removal's Undo puts it back marked, see `remove_tracks()`
        pub(crate) removed_stop_after: glib::WeakRef<Track>,
        // The tracks in the order they had before the last shuffle, until the
        // queue is emptied for other tracks, see `unshuffle()`
        pub(crate) before_shuffle: RefCell<Option<Vec<glib::WeakRef<Track>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Queue {
        const NAME: &'static str = "DismasQueue";
        type Type = super::Queue;

        fn new() -> Self {
            Self {
                store: gio::ListStore::new::<Track>(),
                repeat_mode: Cell::new(RepeatMode::default()),
                current_pos: Cell::new(None),
                n_tracks: Default::default(),
                played_next: RefCell::default(),
                generation: Cell::new(0),
                stop_after: RefCell::default(),
                removed_stop_after: glib::WeakRef::new(),
                before_shuffle: RefCell::default(),
            }
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for Queue {}

    impl Queue {
        fn current(&self) -> Option<Track> {
            self.obj().track_at(self.current_pos.get()?)
        }

        fn n_tracks(&self) -> u32 {
            self.store.n_items()
        }
    }
}

glib::wrapper! {
    pub(crate) struct Queue(ObjectSubclass<imp::Queue>);
}

impl Default for Queue {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Queue {
    pub(crate) fn is_empty(&self) -> bool {
        self.imp().store.n_items() == 0
    }

    pub(crate) fn model(&self) -> &gio::ListModel {
        self.imp().store.upcast_ref()
    }

    // The tracks, in the order of the queue
    pub(crate) fn tracks(&self) -> Vec<Track> {
        self.imp().store.iter::<Track>().flatten().collect()
    }

    // The files of the tracks, in the order of the queue, which is the one
    // that is saved
    pub(crate) fn files(&self) -> Vec<gio::File> {
        self.tracks().iter().map(Track::file).collect()
    }

    pub(crate) fn track_at(&self, pos: u32) -> Option<Track> {
        self.imp().store.item(pos).and_downcast()
    }

    // The position of a track in the queue, if it's in it; the same file
    // added twice is two tracks
    pub(crate) fn position(&self, track: &Track) -> Option<u32> {
        self.imp()
            .store
            .iter::<Track>()
            .position(|s| s.is_ok_and(|s| s == *track))
            .map(|pos| pos as u32)
    }

    // Shows the new tags of a track that was updated: its row and the
    // section of its work are made again. When it's the marked track, what
    // is said of it, as its title, and whether it can play change too, so
    // `stop-after` is notified, though it's the same track
    pub(crate) fn track_changed(&self, track: &Track) {
        if let Some(pos) = self.position(track) {
            self.imp().store.splice(pos, 1, std::slice::from_ref(track));
        }
        let marked = self.imp().stop_after.borrow().as_ref() == Some(track);
        if marked {
            self.notify_stop_after();
        }
    }

    #[cfg(test)]
    pub(crate) fn set_current_track(&self, track: Option<Track>) {
        self.forget_played_next();
        if let Some(track) = track {
            if let Some(pos) = self.position(&track) {
                self.imp().current_pos.replace(Some(pos));
                self.notify_current();
            }
        } else {
            self.imp().current_pos.replace(None);
            self.notify_current();
        }
    }

    pub(crate) fn current_track_index(&self) -> Option<u32> {
        self.imp().current_pos.get()
    }

    pub(crate) fn add_tracks(&self, tracks: &[impl IsA<glib::Object>]) {
        self.imp()
            .store
            .splice(self.imp().store.n_items(), 0, tracks);
        self.notify_n_tracks();
        self.put_back_stop_after(tracks);
    }

    // Inserts tracks before another one, or at the end if it's not there
    // anymore; the current track stays
    pub(crate) fn insert_tracks(&self, tracks: &[Track], before: Option<&Track>) {
        let Some(pos) = before.and_then(|before| self.position(before)) else {
            self.add_tracks(tracks);
            return;
        };
        let moved = self.splice(pos, 0, tracks);
        self.notify_n_tracks();
        if moved {
            self.notify_current();
        }
        self.put_back_stop_after(tracks);
    }

    // Marks the track the music stops after, in place of the one marked
    // before, if any, or none. A track that's no longer in the queue, as one
    // that a menu still holds, isn't marked. A mark that a removal took out
    // doesn't come back with the removal's Undo once another is chosen, or
    // none is, see `remove_tracks()`
    pub(crate) fn set_stop_after(&self, track: Option<&Track>) {
        let imp = self.imp();
        imp.removed_stop_after.set(None);
        let track = track.filter(|track| self.position(track).is_some());
        if imp.stop_after.borrow().as_ref() == track {
            return;
        }
        self.mark_stop_after(track.cloned());
    }

    // Whether the music stops after the current track, for the mark, see
    // `stops_between()`
    pub(crate) fn stops_after_current(&self) -> bool {
        self.current_track_index().is_some_and(|pos| {
            let next = self.pos_after(pos, self.repeat_mode());
            self.stops_between(pos, next, self.mark_pos())
        })
    }

    // Where the marked track is
    fn mark_pos(&self) -> Option<u32> {
        let mark = self.imp().stop_after.borrow().clone();
        self.position(&mark?)
    }

    // Whether the music stops after the track at `pos`, which goes on to
    // the one at `next`, or ends the queue when it's None: it's the marked
    // track at `mark`, or the marked track comes in between, as it can't
    // play, which is where the music would have stopped, as for the last
    // movement of a work that went missing. Going on to the next track that
    // can play would skip it, and the mark with it, and the music wouldn't
    // stop at all. Repeating a track goes past nothing
    fn stops_between(&self, pos: u32, next: Option<u32>, mark: Option<u32>) -> bool {
        let Some(mark) = mark else {
            return false;
        };
        if mark == pos {
            return true;
        }
        match self.repeat_mode() {
            RepeatMode::RepeatOne => false,
            RepeatMode::Consecutive => mark > pos && next.is_none_or(|next| mark < next),
            // Round to the start, and to the track itself, past all the others
            RepeatMode::RepeatAll => {
                let n_tracks = self.imp().store.n_items();
                // Safe for a position past the end too, which the queue
                // never gives, see `splice()`
                let after_pos = |p: u32| (p + n_tracks - pos % n_tracks) % n_tracks;
                next.is_none_or(|next| next == pos || after_pos(mark) < after_pos(next))
            }
        }
    }

    // Moves the mark, which only the queue's track has, see
    // `Track::stops_after`
    fn mark_stop_after(&self, track: Option<Track>) {
        let old = self.imp().stop_after.replace(track.clone());
        if let Some(old) = old {
            old.set_stops_after(false);
        }
        if let Some(track) = track {
            track.set_stops_after(true);
        }
        self.notify_stop_after();
    }

    // The marked track was removed: it's unmarked, and kept for the
    // removal's Undo to mark it again, see `put_back_stop_after()`
    fn stop_after_removed(&self) {
        let mark = self.imp().stop_after.borrow().clone();
        self.mark_stop_after(None);
        self.imp().removed_stop_after.set(mark.as_ref());
    }

    // The tracks just put in can be the marked track that a removal took
    // out, which its Undo puts back, see `remove_tracks()`
    fn put_back_stop_after(&self, tracks: &[impl IsA<glib::Object>]) {
        let Some(removed) = self.imp().removed_stop_after.upgrade() else {
            return;
        };
        if tracks
            .iter()
            .any(|track| track.as_ref() == removed.upcast_ref::<glib::Object>())
        {
            self.imp().removed_stop_after.set(None);
            self.mark_stop_after(Some(removed));
        }
    }

    // Puts back tracks that were removed: before the track that came
    // right after them, or else after the one that came right before them,
    // so that tracks added since at the end stay after them. Tracks that
    // were the whole queue go before those added since. At the end when
    // neither of their tracks is there anymore
    pub(crate) fn put_back(&self, run: &RemovedRun) {
        let before = match (&run.before, &run.after) {
            (Some(before), _) if self.position(before).is_some() => Some(before.clone()),
            (_, Some(after)) => self.track_after(after),
            (None, None) => self.track_at(0),
            (Some(_), None) => None,
        };
        self.insert_tracks(&run.tracks, before.as_ref());
    }

    #[cfg(test)]
    pub(crate) fn remove_track(&self, track: &Track) {
        self.remove_tracks(std::slice::from_ref(track));
    }

    // Removes tracks in a single change of the list, which replaces the
    // tracks from the first removed one to the last with those kept among
    // them, as `move_tracks()` does; removing them one at a time would make
    // the list, the sections of the works and the window catch up with each
    // one. Removing tracks moves the ones after them, so the current track
    // is found again first, for the handlers of the number of tracks.
    // Returns the runs of tracks removed, in the order of the queue, to put
    // them back. Removing the marked track unmarks it, and keeps it, so
    // that putting it back marks it again, unless another track was marked
    // since, see `set_stop_after()`
    pub(crate) fn remove_tracks(&self, tracks: &[Track]) -> Vec<RemovedRun> {
        let removed: HashSet<&Track> = tracks.iter().collect();
        let mut old = self.tracks();
        let Some(start) = old.iter().position(|t| removed.contains(t)) else {
            return Vec::new();
        };
        let end = old
            .iter()
            .rposition(|t| removed.contains(t))
            .unwrap_or(start);
        let runs = removed_runs(&old, &removed);
        let kept: Vec<Track> = old
            .drain(start..=end)
            .filter(|t| !removed.contains(t))
            .collect();

        if self.splice(start as u32, (end - start + 1) as u32, &kept) {
            self.notify_current();
        }
        self.notify_n_tracks();

        if self
            .imp()
            .stop_after
            .borrow()
            .as_ref()
            .is_some_and(|mark| removed.contains(mark))
        {
            self.stop_after_removed();
        }
        runs
    }

    // Where playback goes when the current track is removed with others:
    // the first track after it that can play and stays, round to the start
    // when the queue repeats all of it, and even when it repeats the track
    pub(crate) fn following_except(&self, removed: &HashSet<&Track>) -> Option<u32> {
        let n_tracks = self.imp().store.n_items();
        let current = self.current_track_index()?;
        let stays = |pos: u32| {
            self.playable(pos)
                && self
                    .track_at(pos)
                    .is_some_and(|track| !removed.contains(&track))
        };
        let wrap = self.imp().repeat_mode.get() == RepeatMode::RepeatAll;
        let before = if wrap { 0..current } else { 0..0 };
        (current + 1..n_tracks)
            .chain(before)
            .find(|&pos| stays(pos))
    }

    // The first track that can play and isn't removed
    pub(crate) fn first_except(&self, removed: &HashSet<&Track>) -> Option<u32> {
        (0..self.imp().store.n_items()).find(|&pos| {
            self.playable(pos)
                && self
                    .track_at(pos)
                    .is_some_and(|track| !removed.contains(&track))
        })
    }

    // Moves a track before another one, or to the end
    #[cfg(test)]
    pub(crate) fn move_track(&self, track: &Track, before: Option<&Track>) {
        self.move_tracks(std::slice::from_ref(track), before);
    }

    // Moves tracks together before another one, or to the end, keeping
    // the order they had; if the other one is moved as well, they go
    // before the next track that isn't
    pub(crate) fn move_tracks(&self, tracks: &[Track], before: Option<&Track>) {
        let old = self.tracks();
        // Looked up for each track of the queue
        let moving: HashSet<&Track> = tracks.iter().collect();
        let moved: Vec<Track> = old.iter().filter(|t| moving.contains(t)).cloned().collect();
        if moved.is_empty() {
            return;
        }

        let before = before.and_then(|before| {
            let from = old.iter().position(|t| t == before)?;
            old[from..].iter().find(|t| !moving.contains(t))
        });
        let mut new: Vec<Track> = old
            .iter()
            .filter(|t| !moving.contains(t))
            .cloned()
            .collect();
        let to = before
            .and_then(|before| new.iter().position(|t| t == before))
            .unwrap_or(new.len());
        new.splice(to..to, moved);
        self.splice_changed(&old, &new);
    }

    // Puts the `new` tracks in place of the `old` ones the queue has: only
    // the tracks between the first and last ones that changed are
    // replaced, in a single change, rather than removing the tracks and
    // inserting them again, so the list redraws the headers of the works
    // around them, and the list, the sections of the works and the window
    // each catch up once. The current track stays current, as it moves
    fn splice_changed(&self, old: &[Track], new: &[Track]) {
        let (start, removed, added) =
            utils::changed_range(old.len(), new.len(), |o, n| old[o] == new[n]);
        if removed == 0 && added == 0 {
            return;
        }
        let moved = self.splice(start as u32, removed as u32, &new[start..start + added]);
        if removed != added {
            self.notify_n_tracks();
        }
        if moved {
            self.notify_current();
        }
    }

    // Shuffles the tracks, in a single change, by what was heard of them,
    // from the stats of their URIs; see `shuffled_order()`. The track to
    // keep comes first, with the other movements of its work around it, and
    // all the others after it, those that came before it too
    pub(crate) fn shuffle(
        &self,
        keep: Option<&Track>,
        stats: &HashMap<String, TrackStats>,
        now: i64,
        rng: &mut (impl Rng + ?Sized),
    ) {
        let tracks = self.tracks();
        let before: Vec<glib::WeakRef<Track>> = tracks.iter().map(ObjectExt::downgrade).collect();
        self.imp().before_shuffle.replace(Some(before));
        let entries = shuffle_entries(&tracks, stats);
        let keep = keep.and_then(|keep| tracks.iter().position(|t| t == keep));
        let shuffled: Vec<Track> = shuffled_order(&entries, keep, now, rng)
            .into_iter()
            .map(|pos| tracks[pos].clone())
            .collect();
        self.replace_order(&shuffled);
    }

    // Mixes tracks in among those to come, as a shuffle would have put
    // them, see `mixed_in_order()`, as new tracks of a smart playlist come
    // into a queue in a shuffled order. They go after the current track,
    // the other movements of its work and the tracks Play Next put after
    // them, as Play Next's do, since the tracks before were heard in this
    // pass, or among all of them with no current track. The tracks to come
    // keep their order, and the current one stays; the player is told of
    // the next track again, as for Play Next. `read_stats` gives the play
    // stats by URI, read at `now`, of the tracks to come and those mixed
    // in; without `now`, every unit weighs the same, as in a rule's random
    // order, and no stats are read
    pub(crate) fn mix_in(
        &self,
        tracks: &[Track],
        read_stats: impl FnOnce(&[String]) -> HashMap<String, TrackStats>,
        now: Option<i64>,
        rng: &mut (impl Rng + ?Sized),
    ) {
        let queue = self.tracks();
        let mut from = self
            .play_next_before(&[])
            .and_then(|first| queue.iter().position(|track| *track == first))
            .unwrap_or(queue.len());
        // Not inside a work: the last track played next can be the first
        // movement of a work whose other movements were there already, and
        // the tracks to come are mixed by the units they start
        while from > 0 && from < queue.len() && continues_work(&queue[from - 1], &queue[from]) {
            from += 1;
        }
        let stats = match now {
            Some(_) => {
                let uris: Vec<String> =
                    queue[from..].iter().chain(tracks).map(Track::uri).collect();
                read_stats(&uris)
            }
            None => HashMap::new(),
        };
        // The artist of the unit just before the tracks to come, from its
        // first track
        let before = from.checked_sub(1).and_then(|mut first| {
            while first > 0 && continues_work(&queue[first - 1], &queue[first]) {
                first -= 1;
            }
            queue[first].shuffle_artist()
        });
        let order = mixed_in_order(
            before.as_deref(),
            &shuffle_entries(&queue[from..], &stats),
            &shuffle_entries(tracks, &stats),
            now,
            rng,
        );
        let mut mixed: Vec<Track> = queue[..from].to_vec();
        mixed.extend(order.into_iter().map(|mixed| match mixed {
            Mixed::ToCome(track) => queue[from + track].clone(),
            Mixed::Arriving(track) => tracks[track].clone(),
        }));
        // Unshuffled, they come at the end in their own order, as in the
        // order kept with the playlist, see `Window::put_lacked()`
        if let Some(before) = self.imp().before_shuffle.borrow_mut().as_mut() {
            before.extend(tracks.iter().map(ObjectExt::downgrade));
        }
        // In a single change, from the first track that arrives to the
        // last, rather than one for each run of them
        self.splice_changed(&queue, &mixed);
    }

    // Sorts the tracks, in a single change, see `sorted_order()`; the
    // current track stays current, wherever it goes. Says whether the order
    // changed. The tracks Play Next put in are forgotten, as they're no
    // longer after the current track
    pub(crate) fn sort(&self, key: SortKey) -> bool {
        let tracks = self.tracks();
        // Only the first track of each unit is sorted by, so the movements
        // that continue a work need nothing else but their dates, which the
        // album's dates are the earliest of, and every track for Reverse
        // nothing at all, see `sort::sorted_order()`
        let entries: Vec<sort::Entry> = tracks
            .iter()
            .enumerate()
            .map(|(pos, track)| {
                let continues = pos > 0 && continues_work(&tracks[pos - 1], track);
                if key == SortKey::Reverse {
                    sort::Entry {
                        continues_work: continues,
                        ..sort::Entry::default()
                    }
                } else if continues {
                    sort::Entry {
                        continues_work: true,
                        tag_dates: track.tag_dates(),
                        ..sort::Entry::default()
                    }
                } else {
                    track.sort_entry()
                }
            })
            .collect();
        let sorted: Vec<Track> = sort::sorted_order(&entries, key)
            .into_iter()
            .map(|pos| tracks[pos].clone())
            .collect();
        if sorted == tracks {
            return false;
        }
        self.forget_played_next();
        self.replace_order(&sorted);
        true
    }

    // Puts the tracks back in the order they had before they were shuffled,
    // in a single change: the tracks themselves, when they were shuffled
    // since the queue last had other tracks, so that each copy of a file
    // goes back to its own place, as a shuffle puts the playing one first;
    // otherwise, as after a restart, the order of `saved`, the URIs kept
    // with the playlist
    pub(crate) fn unshuffle(&self, saved: &[String]) {
        match self.imp().before_shuffle.take() {
            Some(before) => {
                let before: Vec<Track> = before.iter().filter_map(glib::WeakRef::upgrade).collect();
                self.restore_tracks(&before);
            }
            None => self.restore_order(saved),
        }
    }

    // Puts the tracks back in the order of the URIs saved before they were
    // shuffled, in a single change; see `restored_order()`
    fn restore_order(&self, saved: &[String]) {
        let tracks = self.tracks();
        let uris: Vec<String> = tracks.iter().map(Track::uri).collect();
        self.put_in_order(&tracks, &restored_order(&uris, saved));
    }

    // Puts the tracks back in an order they had, in a single change, as
    // `restore_order()` does, but by the tracks themselves rather than
    // their URIs, so that copies of a file go back to their own places
    pub(crate) fn restore_tracks(&self, saved: &[Track]) {
        let tracks = self.tracks();
        self.put_in_order(&tracks, &restored_order(&tracks, saved));
    }

    fn put_in_order(&self, tracks: &[Track], order: &[usize]) {
        let ordered: Vec<Track> = order.iter().map(|&i| tracks[i].clone()).collect();
        if ordered != tracks {
            self.replace_order(&ordered);
        }
    }

    // The same tracks in another order; the current track stays
    fn replace_order(&self, tracks: &[Track]) {
        if self.splice(0, self.imp().store.n_items(), tracks) {
            self.notify_current();
        }
    }

    // The track that tracks played next go before, or `None` for the end:
    // after the current track and the movements of its work, so that it
    // isn't cut, and after the tracks Play Next put right after those,
    // so that they play in the order they were chosen; the tracks moved
    // there don't count
    pub(crate) fn play_next_before(&self, moving: &[Track]) -> Option<Track> {
        let moving: HashSet<&Track> = moving.iter().collect();
        let tracks: Vec<Track> = self
            .tracks()
            .into_iter()
            .filter(|t| !moving.contains(t))
            .collect();
        let current = self
            .current()
            .and_then(|current| tracks.iter().position(|t| *t == current));
        let played_next: HashSet<Track> = self
            .imp()
            .played_next
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .collect();
        let pos = play_next_pos(
            tracks.len(),
            current,
            |pos| continues_work(&tracks[pos - 1], &tracks[pos]),
            |pos| played_next.contains(&tracks[pos]),
        );
        tracks.into_iter().nth(pos)
    }

    // Tracks Play Next put in; the ones put in next go after them, while
    // nothing else comes in between
    pub(crate) fn mark_played_next(&self, tracks: &[Track]) {
        let mut played_next = self.imp().played_next.borrow_mut();
        let marked: HashSet<&Track> = tracks.iter().collect();
        played_next.retain(|t| t.upgrade().is_some_and(|t| !marked.contains(&t)));
        played_next.extend(tracks.iter().map(ObjectExt::downgrade));
    }

    // Going to another track forgets them, as a jump leaves them behind or
    // far ahead
    fn forget_played_next(&self) {
        self.imp().played_next.borrow_mut().clear();
    }

    // The selected tracks, in the order of the queue
    pub(crate) fn selected_tracks(&self) -> Vec<Track> {
        self.tracks().into_iter().filter(Track::selected).collect()
    }

    // The track after this one in the queue
    pub(crate) fn track_after(&self, track: &Track) -> Option<Track> {
        self.track_at(self.position(track)? + 1)
    }

    // Replaces `n_removed` tracks from `pos` with `added`, with the current
    // track's position worked out first, as the list's `items-changed`
    // handlers read it: the player works out the track that plays next
    // from it at once, see `AudioPlayer::update_next_track()`, and a
    // position from before the change can be past the end of the queue
    // after it. Returns whether the position changed, which the caller
    // notifies once the rest of the queue is up to date too
    fn splice(&self, pos: u32, n_removed: u32, added: &[Track]) -> bool {
        let imp = self.imp();
        let old = imp.current_pos.get();
        let new = old.and_then(|current| {
            if current < pos {
                Some(current)
            } else if current >= pos + n_removed {
                Some(current - n_removed + added.len() as u32)
            } else {
                // Among the tracks replaced: where it is among those that
                // take their place, if it's one of them
                let track = self.track_at(current)?;
                let at = added.iter().position(|added| *added == track)?;
                Some(pos + at as u32)
            }
        });
        imp.current_pos.set(new);
        imp.store.splice(pos, n_removed, added);
        new != old
    }

    // The covers go with the tracks, unless other tracks of their albums
    // are still around, like the tracks that replace these. The mark of the
    // track the music stops after goes as when the track is removed, so
    // that the Undo of Remove All puts it back; once another playlist is
    // selected, its tracks are others
    pub(crate) fn clear(&self) {
        self.forget_played_next();
        self.imp().before_shuffle.take();
        let had_current = self.imp().current_pos.replace(None).is_some();
        self.imp().store.remove_all();
        self.notify_n_tracks();
        if had_current {
            self.notify_current();
        }
        let generation = &self.imp().generation;
        generation.set(generation.get() + 1);
        self.notify_generation();
        if self.imp().stop_after.borrow().is_some() {
            self.stop_after_removed();
        }
    }

    pub(crate) fn skip_track(&self, pos: u32) -> Option<Track> {
        self.forget_played_next();
        self.imp().current_pos.replace(Some(pos));
        self.notify_current();
        self.track_at(pos)
    }

    // The track before the current one that can play, skipping those whose
    // files weren't found
    pub(crate) fn previous_track(&self) -> Option<Track> {
        let current_pos = self.imp().current_pos.get()?;
        let prev = (0..current_pos).rev().find(|&pos| self.playable(pos))?;
        self.forget_played_next();
        self.imp().current_pos.replace(Some(prev));
        self.notify_current();
        self.track_at(prev)
    }

    // The track at a position, if it can play: it's there, and isn't a
    // placeholder for a file that gave no track
    pub(crate) fn playable_track(&self, pos: u32) -> Option<Track> {
        self.track_at(pos).filter(|track| !track.missing())
    }

    fn playable(&self, pos: u32) -> bool {
        self.playable_track(pos).is_some()
    }

    // The first track from a position on that can play
    pub(crate) fn playable_from(&self, pos: u32) -> Option<u32> {
        (pos..self.imp().store.n_items()).find(|&pos| self.playable(pos))
    }

    pub(crate) fn next_track(&self) -> Option<Track> {
        self.advance(self.imp().repeat_mode.get())
    }

    // The track that `next_track` would go to, without going there
    pub(crate) fn peek_next_track(&self) -> Option<Track> {
        self.track_at(self.peek_next_pos()?)
    }

    // Its position
    pub(crate) fn peek_next_pos(&self) -> Option<u32> {
        self.next_pos(self.imp().repeat_mode.get())
    }

    // The positions that play after the next track, in order, up to where
    // the music stops for the mark, see `stops_between()`. Going round and
    // round, as Repeat All and Repeat Track do, it takes as many as the
    // queue has, which is as far as a caller goes: the backend takes them
    // while they go on from each other in a file
    pub(crate) fn positions_after_next(&self) -> impl Iterator<Item = u32> + '_ {
        let repeat_mode = self.repeat_mode();
        let mark = self.mark_pos();
        let n_tracks = self.imp().store.n_items();
        let mut pos = self.peek_next_pos();
        std::iter::from_fn(move || {
            let at = pos?;
            let after = self.pos_after(at, repeat_mode);
            pos = after.filter(|_| !self.stops_between(at, after, mark));
            pos
        })
        .take(n_tracks as usize)
    }

    fn advance(&self, repeat_mode: RepeatMode) -> Option<Track> {
        if self.is_empty() {
            return None;
        }

        let next = self.next_pos(repeat_mode);
        self.imp().current_pos.replace(next);
        self.notify_current();
        self.track_at(next?)
    }

    // The position after the current track, or the first one if there
    // is no current track, skipping the tracks whose files weren't found
    fn next_pos(&self, repeat_mode: RepeatMode) -> Option<u32> {
        let Some(current) = self.current_track_index() else {
            return self.playable_from(0);
        };
        self.pos_after(current, repeat_mode)
    }

    // The position that plays after the track at `pos`
    fn pos_after(&self, pos: u32, repeat_mode: RepeatMode) -> Option<u32> {
        let n_tracks = self.imp().store.n_items();
        match repeat_mode {
            RepeatMode::Consecutive => self.playable_from(pos + 1),
            RepeatMode::RepeatOne => Some(pos).filter(|&pos| self.playable(pos)),
            // Round to the start, and to the track itself
            RepeatMode::RepeatAll => (pos + 1..n_tracks)
                .chain(0..=pos)
                .find(|&pos| self.playable(pos)),
        }
    }

    // The track that plays `ahead` from now, as the queue goes on from
    // `elapsed` into the track at `from`, in its repeat mode; see
    // `AudioPlayer::update_timer_track()`. None when the queue ends first,
    // when a track on the way has no known length, or when the mark stops
    // the music before then (`stops_between()`); the marked track itself
    // when the time comes as it plays. Going round and round, as Repeat All
    // and Repeat Track do, it walks the queue once: after a lap, the time
    // left is what's over once as many laps as fit have played
    pub(crate) fn track_playing_in(
        &self,
        from: u32,
        elapsed: Duration,
        ahead: Duration,
    ) -> Option<Track> {
        let repeat_mode = self.repeat_mode();
        let mark = self.mark_pos();
        let mut pos = from;
        // From the start of the track at `pos`
        let mut left = elapsed + ahead;
        // A lap starts after the first track, which was partly heard
        let mut lap_start = None;
        let mut lap_length = Duration::ZERO;
        loop {
            let track = self.track_at(pos)?;
            let length = track.length();
            if length.is_zero() {
                return None;
            }
            if left < length {
                return Some(track);
            }
            left -= length;
            let next = self.pos_after(pos, repeat_mode);
            if self.stops_between(pos, next, mark) {
                return None;
            }
            let next = next?;
            // Once it's cut short, the time left runs out within the lap
            // that follows, which can't come round to its start again
            match lap_start {
                None => lap_start = Some(next),
                Some(start) => {
                    lap_length += length;
                    if next == start {
                        let over = left.as_nanos() % lap_length.as_nanos();
                        left = Duration::from_nanos(u64::try_from(over).unwrap_or(u64::MAX));
                    }
                }
            }
            pos = next;
        }
    }

    // The last movement of the work of `track`, as far as its movements
    // follow on from `track` in the queue, as under a header of the queue;
    // `track` itself when the work ends there, or it isn't a movement. It
    // goes by the queue rather than by the rows shown, which a search can
    // leave out
    pub(crate) fn work_end(&self, track: &Track) -> Option<Track> {
        let mut pos = self.position(track)?;
        let mut end = track.clone();
        while let Some(next) = self.track_at(pos + 1)
            && continues_work(&end, &next)
        {
            end = next;
            pos += 1;
        }
        Some(end)
    }

    pub(crate) fn set_repeat_mode(&self, repeat_mode: RepeatMode) {
        let old_mode = self.imp().repeat_mode.replace(repeat_mode);
        if old_mode != repeat_mode {
            self.notify_repeat_mode();
        }
    }

    // Whether no track before the current one can play
    pub(crate) fn is_first_track(&self) -> bool {
        self.current_track_index()
            .is_some_and(|current| !(0..current).any(|pos| self.playable(pos)))
    }

    // How many tracks after the current one can play, counted up to
    // `at_most`, as the queue can be long; none without a current track
    pub(crate) fn playable_after_current(&self, at_most: usize) -> usize {
        let Some(current) = self.current_track_index() else {
            return 0;
        };
        (current + 1..self.imp().store.n_items())
            .filter(|&pos| self.playable(pos))
            .take(at_most)
            .count()
    }

    pub(crate) fn unselect_all_tracks(&self) {
        for track in self.imp().store.iter::<Track>().flatten() {
            track.set_selected(false);
        }
    }

    pub(crate) fn n_selected_tracks(&self) -> u32 {
        self.imp()
            .store
            .iter::<Track>()
            .flatten()
            .filter(Track::selected)
            .count() as u32
    }
}

// Tracks that were next to each other in the queue and were removed
// together, with the tracks that came right before and right after them,
// if they stayed, to put them back between: unlike a position, those
// still hold once other tracks were added, moved or removed
#[derive(Debug)]
pub(crate) struct RemovedRun {
    pub(crate) tracks: Vec<Track>,
    pub(crate) after: Option<Track>,
    pub(crate) before: Option<Track>,
}

impl RemovedRun {
    // The whole queue, emptied
    pub(crate) fn all(tracks: Vec<Track>) -> Self {
        Self {
            tracks,
            after: None,
            before: None,
        }
    }
}

// What a shuffle weighs each track by: the movements of a work after its
// first one go with it, and only a unit's first track names its artist.
// `shuffle()` and `mix_in()` both weigh by these, so that a track mixed in
// comes where a shuffle of them all would put it
fn shuffle_entries(tracks: &[Track], stats: &HashMap<String, TrackStats>) -> Vec<Entry> {
    tracks
        .iter()
        .enumerate()
        .map(|(pos, track)| {
            let continues = pos > 0 && continues_work(&tracks[pos - 1], track);
            Entry {
                continues_work: continues,
                artist: if continues {
                    None
                } else {
                    track.shuffle_artist()
                },
                stats: stats.get(&track.uri()).copied(),
            }
        })
        .collect()
}

// The runs of the removed tracks among the tracks of the queue, in its
// order
fn removed_runs(tracks: &[Track], removed: &HashSet<&Track>) -> Vec<RemovedRun> {
    let mut runs: Vec<RemovedRun> = Vec::new();
    let mut run: Vec<Track> = Vec::new();
    let mut after: Option<&Track> = None;
    for track in tracks {
        if removed.contains(track) {
            run.push(track.clone());
            continue;
        }
        if !run.is_empty() {
            runs.push(RemovedRun {
                tracks: std::mem::take(&mut run),
                after: after.cloned(),
                before: Some(track.clone()),
            });
        }
        after = Some(track);
    }
    if !run.is_empty() {
        runs.push(RemovedRun {
            tracks: run,
            after: after.cloned(),
            before: None,
        });
    }
    runs
}

// Where Play Next puts tracks among `n_tracks`, as a position to insert
// at: after the current track and the tracks after it that continue its
// work, which `continues(pos)` tells for the track at `pos` and the one
// before it, then after the tracks that follow them that Play Next put in,
// `played_next(pos)`. A track that comes in between, like one dragged
// there, ends those, so tracks moved around can't push the place further
// down. With no current track, at the start
fn play_next_pos(
    n_tracks: usize,
    current: Option<usize>,
    continues: impl Fn(usize) -> bool,
    played_next: impl Fn(usize) -> bool,
) -> usize {
    let Some(current) = current else {
        return 0;
    };
    let after_work = (current + 1..n_tracks)
        .find(|&pos| !continues(pos))
        .unwrap_or(n_tracks);
    (after_work..n_tracks)
        .find(|&pos| !played_next(pos))
        .unwrap_or(n_tracks)
}

// The order of the tracks of the queue, by their URIs or the tracks
// themselves, put back in an order saved before, as before they were
// shuffled: the nth copy of a file takes the place of the nth one in it,
// the tracks that aren't in it, added since, go after those in the order
// they have, and the ones that are only in it, removed since, stay out.
// Returns the positions of the tracks
fn restored_order<T: Eq + Hash>(current: &[T], saved: &[T]) -> Vec<usize> {
    let mut copies: HashMap<&T, VecDeque<usize>> = HashMap::new();
    for (pos, item) in current.iter().enumerate() {
        copies.entry(item).or_default().push_back(pos);
    }
    let mut order: Vec<usize> = saved
        .iter()
        .filter_map(|item| copies.get_mut(item)?.pop_front())
        .collect();

    let mut placed = vec![false; current.len()];
    for &pos in &order {
        placed[pos] = true;
    }
    order.extend((0..current.len()).filter(|&pos| !placed[pos]));
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{
            TrackCredits,
            track::{Missing, TrackData},
        },
        tag_date::DateKind,
    };
    use std::{cell::RefCell, rc::Rc};

    fn queue_of(n: usize) -> (Queue, Vec<Track>) {
        let queue = Queue::default();
        let tracks: Vec<Track> = (0..n).map(|_| Track::new(TrackData::default())).collect();
        queue.add_tracks(&tracks);
        (queue, tracks)
    }

    fn order(queue: &Queue, tracks: &[Track]) -> Vec<usize> {
        (0..queue.n_tracks())
            .map(|i| {
                let track = queue.track_at(i).unwrap();
                tracks.iter().position(|t| *t == track).unwrap()
            })
            .collect()
    }

    #[test]
    fn insert_tracks_before_a_track_or_at_the_end() {
        let (queue, mut t) = queue_of(3);
        let new: Vec<Track> = (0..2).map(|_| Track::new(TrackData::default())).collect();
        t.extend(new.iter().cloned());

        queue.insert_tracks(&new[..1], Some(&t[1]));
        assert_eq!(order(&queue, &t), [0, 3, 1, 2]);

        queue.insert_tracks(&new[1..], None);
        assert_eq!(order(&queue, &t), [0, 3, 1, 2, 4]);
    }

    #[test]
    fn insert_tracks_keeps_the_current_track() {
        let (queue, t) = queue_of(3);
        queue.set_current_track(Some(t[1].clone()));
        let new: Vec<Track> = (0..2).map(|_| Track::new(TrackData::default())).collect();

        queue.insert_tracks(&new, Some(&t[0]));
        assert_eq!(queue.current(), Some(t[1].clone()));
        assert_eq!(queue.current_track_index(), Some(3));
    }

    #[test]
    fn insert_tracks_before_a_removed_track_goes_at_the_end() {
        let (queue, mut t) = queue_of(3);
        queue.remove_track(&t[1]);
        let new = Track::new(TrackData::default());
        t.push(new.clone());

        queue.insert_tracks(std::slice::from_ref(&new), Some(&t[1]));
        assert_eq!(order(&queue, &t), [0, 2, 3]);
    }

    // The player works out the next track in its `items-changed` handler,
    // from the current track's position, so the position is where the
    // track is after the change by then. Four tracks, Repeat All, the
    // first one marked and the last one playing: removing the two in the
    // middle read a position past the end, which a debug build aborted on
    #[test]
    fn items_changed_sees_where_the_current_track_is_after() {
        let (queue, t) = queue_of(4);
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        queue.set_current_track(Some(t[3].clone()));
        queue.set_stop_after(Some(&t[0]));
        let seen = Rc::new(RefCell::new(Vec::new()));
        queue.model().connect_items_changed({
            let seen = seen.clone();
            let queue = queue.downgrade();
            move |_, _, _, _| {
                let queue = queue.upgrade().unwrap();
                queue.stops_after_current();
                seen.borrow_mut()
                    .push((queue.current_track_index(), queue.current()));
            }
        });
        let current = |pos: u32| (Some(pos), Some(t[3].clone()));

        queue.remove_tracks(&t[1..3]);
        assert_eq!(seen.take(), [current(1)]);

        queue.insert_tracks(&t[1..3], Some(&t[3]));
        assert_eq!(seen.take(), [current(3)]);

        queue.move_tracks(std::slice::from_ref(&t[3]), Some(&t[0]));
        assert_eq!(seen.take(), [current(0)]);

        queue.restore_tracks(&t);
        assert_eq!(seen.take(), [current(3)]);

        // The current track removed has none
        queue.remove_tracks(&t[2..]);
        assert_eq!(seen.take(), [(None, None)]);
    }

    #[test]
    fn clearing_notifies_the_current_track() {
        let (queue, t) = queue_of(3);
        queue.set_current_track(Some(t[1].clone()));
        let notified = Rc::new(Cell::new(0));
        queue.connect_current_notify({
            let notified = notified.clone();
            move |_| notified.set(notified.get() + 1)
        });
        queue.clear();
        assert!(queue.current().is_none());
        assert_eq!(notified.get(), 1);
    }

    #[test]
    fn insert_tracks_is_one_change() {
        let (queue, t) = queue_of(3);
        let changes = Rc::new(RefCell::new(Vec::new()));
        queue.model().connect_items_changed({
            let changes = changes.clone();
            move |_, position, removed, added| changes.borrow_mut().push((position, removed, added))
        });
        let new: Vec<Track> = (0..2).map(|_| Track::new(TrackData::default())).collect();

        queue.insert_tracks(&new, Some(&t[1]));
        assert_eq!(*changes.borrow(), [(1, 0, 2)]);
    }

    #[test]
    fn move_track_forward_backward_and_to_end() {
        let (queue, t) = queue_of(4);

        queue.move_track(&t[0], Some(&t[2]));
        assert_eq!(order(&queue, &t), [1, 0, 2, 3]);

        queue.move_track(&t[3], Some(&t[1]));
        assert_eq!(order(&queue, &t), [3, 1, 0, 2]);

        queue.move_track(&t[3], None);
        assert_eq!(order(&queue, &t), [1, 0, 2, 3]);

        // Before itself, nothing moves
        queue.move_track(&t[2], Some(&t[2]));
        assert_eq!(order(&queue, &t), [1, 0, 2, 3]);
    }

    #[test]
    fn move_tracks_together_in_their_order() {
        let (queue, t) = queue_of(8);

        // Spread out tracks, given out of order, go together before
        // another one, in the order they had
        queue.move_tracks(&[t[5].clone(), t[1].clone(), t[3].clone()], Some(&t[7]));
        assert_eq!(order(&queue, &t), [0, 2, 4, 6, 1, 3, 5, 7]);

        // Before one of them: before the next track that isn't moved,
        // which is where they already are
        queue.move_tracks(&[t[1].clone(), t[3].clone()], Some(&t[3]));
        assert_eq!(order(&queue, &t), [0, 2, 4, 6, 1, 3, 5, 7]);
        queue.move_tracks(&[t[1].clone(), t[3].clone()], Some(&t[1]));
        assert_eq!(order(&queue, &t), [0, 2, 4, 6, 1, 3, 5, 7]);

        // To the start, and to the end
        queue.move_tracks(&[t[6].clone(), t[7].clone()], Some(&t[0]));
        assert_eq!(order(&queue, &t), [6, 7, 0, 2, 4, 1, 3, 5]);
        queue.move_tracks(&[t[6].clone(), t[0].clone()], None);
        assert_eq!(order(&queue, &t), [7, 2, 4, 1, 3, 5, 6, 0]);
    }

    #[test]
    fn move_track_keeps_the_current_track() {
        let (queue, t) = queue_of(4);
        queue.set_current_track(Some(t[1].clone()));

        // The current track itself moves
        queue.move_track(&t[1], None);
        assert_eq!(queue.current_track_index(), Some(3));
        assert_eq!(queue.current(), Some(t[1].clone()));

        // Another track moves past it
        queue.move_track(&t[0], None);
        assert_eq!(queue.current_track_index(), Some(2));
        assert_eq!(queue.current(), Some(t[1].clone()));
    }

    #[test]
    fn remove_track_finds_the_current_track_before_notifying() {
        let (queue, t) = queue_of(3);
        queue.set_current_track(Some(t[2].clone()));

        // What the handlers of the number of tracks see
        let seen = std::rc::Rc::new(Cell::new(None));
        queue.connect_n_tracks_notify({
            let seen = seen.clone();
            move |queue| seen.set(Some(queue.current()))
        });

        queue.remove_track(&t[0]);
        assert_eq!(seen.take(), Some(Some(t[2].clone())));
        assert_eq!(queue.current_track_index(), Some(1));
    }

    #[test]
    fn remove_tracks_is_one_change() {
        let (queue, t) = queue_of(6);
        let changes = Rc::new(RefCell::new(Vec::new()));
        queue.model().connect_items_changed({
            let changes = changes.clone();
            move |_, position, removed, added| changes.borrow_mut().push((position, removed, added))
        });

        // Scattered, given out of order
        queue.remove_tracks(&[t[4].clone(), t[1].clone(), t[2].clone()]);
        assert_eq!(order(&queue, &t), [0, 3, 5]);
        // From the first removed track to the last, with the one kept
        assert_eq!(*changes.borrow(), [(1, 4, 1)]);
    }

    #[test]
    fn remove_tracks_at_the_ends_and_all_of_them() {
        let (queue, t) = queue_of(4);
        queue.remove_tracks(&[t[0].clone(), t[3].clone()]);
        assert_eq!(order(&queue, &t), [1, 2]);
        // Tracks that aren't in the queue change nothing
        queue.remove_tracks(&[t[0].clone()]);
        assert_eq!(order(&queue, &t), [1, 2]);
        queue.remove_tracks(&[t[2].clone(), t[1].clone()]);
        assert!(queue.is_empty());
    }

    #[test]
    fn removed_tracks_go_back_in_their_places() {
        let (queue, t) = queue_of(7);
        let runs = queue.remove_tracks(&[t[5].clone(), t[0].clone(), t[2].clone(), t[3].clone()]);
        assert_eq!(order(&queue, &t), [1, 4, 6]);
        // Each run, with the tracks that came right before and after it
        let index = |track: &Track| t.iter().position(|x| x == track).unwrap();
        let shown: Vec<(Option<usize>, Vec<usize>, Option<usize>)> = runs
            .iter()
            .map(|run| {
                (
                    run.after.as_ref().map(index),
                    run.tracks.iter().map(index).collect(),
                    run.before.as_ref().map(index),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                (None, vec![0], Some(1)),
                (Some(1), vec![2, 3], Some(4)),
                (Some(4), vec![5], Some(6))
            ]
        );

        // Put back the last first, as an Undo does
        for run in runs.iter().rev() {
            queue.put_back(run);
        }
        assert_eq!(order(&queue, &t), [0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn removed_tracks_go_back_after_the_track_before_them() {
        let (queue, mut t) = queue_of(4);
        let first = queue.remove_tracks(&[t[3].clone()]);
        // The track that came after these is removed too
        let second = queue.remove_tracks(&[t[1].clone(), t[2].clone()]);
        assert_eq!(order(&queue, &t), [0]);
        // Tracks added since stay after them
        let added = Track::new(TrackData::default());
        t.push(added.clone());
        queue.add_tracks(&[added]);

        for run in first.iter().chain(&second).rev() {
            queue.put_back(run);
        }
        assert_eq!(order(&queue, &t), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn the_whole_queue_goes_back_before_the_tracks_added_since() {
        let (queue, mut t) = queue_of(3);
        let first = queue.remove_tracks(&[t[2].clone()]);
        let all = RemovedRun::all(queue.tracks());
        queue.clear();
        let added = Track::new(TrackData::default());
        t.push(added.clone());
        queue.add_tracks(&[added]);

        queue.put_back(&all);
        queue.put_back(&first[0]);
        assert_eq!(order(&queue, &t), [0, 1, 2, 3]);
    }

    #[test]
    fn clearing_raises_the_generation() {
        let (queue, t) = queue_of(2);
        let generation = queue.generation();
        queue.remove_track(&t[0]);
        queue.add_tracks(&[Track::new(TrackData::default())]);
        assert_eq!(queue.generation(), generation);
        queue.clear();
        assert_eq!(queue.generation(), generation + 1);
    }

    #[test]
    fn remove_tracks_keeps_the_current_track() {
        let (queue, t) = queue_of(5);
        queue.set_current_track(Some(t[3].clone()));
        queue.remove_tracks(&[t[0].clone(), t[2].clone()]);
        assert_eq!(queue.current(), Some(t[3].clone()));
        assert_eq!(queue.current_track_index(), Some(1));

        // The current one goes too
        queue.remove_tracks(&[t[3].clone()]);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn playback_goes_on_from_a_track_that_stays() {
        let (queue, t) = queue_of(5);
        queue.set_current_track(Some(t[1].clone()));
        let removed: HashSet<&Track> = [1, 2, 4].map(|i| &t[i]).into();
        assert_eq!(queue.following_except(&removed), Some(3));
        assert_eq!(queue.first_except(&removed), Some(0));

        // Past the end, round to the start only when repeating
        let removed: HashSet<&Track> = [1, 2, 3, 4].map(|i| &t[i]).into();
        assert_eq!(queue.following_except(&removed), None);
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert_eq!(queue.following_except(&removed), Some(0));
        // Repeating the track goes on to the next one too
        queue.set_repeat_mode(RepeatMode::RepeatOne);
        let removed: HashSet<&Track> = [1].map(|i| &t[i]).into();
        assert_eq!(queue.following_except(&removed), Some(2));
    }

    fn seeded(seed: u64) -> rand::rngs::StdRng {
        rand::SeedableRng::seed_from_u64(seed)
    }

    // The same tracks, each once
    fn is_permutation(order: &[usize], n: usize) -> bool {
        let mut sorted = order.to_vec();
        sorted.sort_unstable();
        sorted == (0..n).collect::<Vec<_>>()
    }

    #[test]
    fn shuffle_keeps_a_track_first() {
        for seed in 0..20 {
            let (queue, t) = queue_of(10);
            queue.set_current_track(Some(t[6].clone()));

            queue.shuffle(Some(&t[6]), &HashMap::new(), 0, &mut seeded(seed));
            let order = order(&queue, &t);
            assert_eq!(order[0], 6);
            assert!(is_permutation(&order, 10));
            assert_eq!(queue.current(), Some(t[6].clone()));
            assert_eq!(queue.current_track_index(), Some(0));
        }
    }

    #[test]
    fn shuffle_moves_the_tracks_before_the_current_one_too() {
        // Over a few shuffles, every track lands elsewhere at least once,
        // with or without one to keep
        for keep in [None, Some(5)] {
            let mut moved = [false; 10];
            for seed in 0..20 {
                let (queue, t) = queue_of(10);
                queue.set_current_track(Some(t[5].clone()));
                queue.shuffle(keep.map(|k| &t[k]), &HashMap::new(), 0, &mut seeded(seed));

                let order = order(&queue, &t);
                assert!(is_permutation(&order, 10));
                for (pos, &track) in order.iter().enumerate() {
                    moved[track] |= pos != track;
                }
                // The current track is found where it went
                let current = queue.current_track_index().unwrap();
                assert_eq!(order[current as usize], 5);
            }
            assert!(moved.iter().all(|&m| m), "{keep:?}: {moved:?}");
        }
    }

    #[test]
    fn shuffle_is_one_change() {
        let (queue, _) = queue_of(5);
        let changes = Rc::new(RefCell::new(Vec::new()));
        queue.model().connect_items_changed({
            let changes = changes.clone();
            move |_, position, removed, added| changes.borrow_mut().push((position, removed, added))
        });

        queue.shuffle(None, &HashMap::new(), 0, &mut seeded(1));
        assert_eq!(*changes.borrow(), [(0, 5, 5)]);
    }

    #[test]
    fn sort_is_one_change() {
        let (queue, _) = queue_of(4);
        let changes = Rc::new(RefCell::new(Vec::new()));
        queue.model().connect_items_changed({
            let changes = changes.clone();
            move |_, position, removed, added| changes.borrow_mut().push((position, removed, added))
        });

        assert!(queue.sort(SortKey::Reverse));
        assert_eq!(*changes.borrow(), [(0, 4, 4)]);
    }

    #[test]
    fn sort_keeps_the_current_track() {
        let (queue, t) = queue_of(3);
        queue.set_current_track(Some(t[0].clone()));
        queue.sort(SortKey::Reverse);
        assert_eq!(order(&queue, &t), [2, 1, 0]);
        assert_eq!(queue.current().as_ref(), Some(&t[0]));
        assert_eq!(queue.current_track_index(), Some(2));
    }

    #[test]
    fn sort_says_whether_the_order_changed() {
        // Tracks that sort the same keep their order
        let (queue, t) = queue_of(3);
        let changes = Rc::new(RefCell::new(0));
        queue.model().connect_items_changed({
            let changes = changes.clone();
            move |_, _, _, _| *changes.borrow_mut() += 1
        });
        assert!(!queue.sort(SortKey::Album));
        assert_eq!(order(&queue, &t), [0, 1, 2]);
        assert_eq!(*changes.borrow(), 0);
        assert!(queue.sort(SortKey::Reverse));
    }

    #[test]
    fn sort_forgets_the_tracks_played_next() {
        let (queue, t) = queue_of(4);
        queue.skip_track(0);
        queue.mark_played_next(&t[1..3]);
        queue.sort(SortKey::Reverse);
        assert!(queue.imp().played_next.borrow().is_empty());

        // Unless nothing moved
        queue.mark_played_next(&t[1..2]);
        queue.sort(SortKey::Album);
        assert_eq!(queue.imp().played_next.borrow().len(), 1);
    }

    #[test]
    fn restore_tracks_undoes_a_reverse_with_copies() {
        // The tracks have the same URI, as copies of a file
        let (queue, t) = queue_of(3);
        queue.set_current_track(Some(t[2].clone()));
        queue.sort(SortKey::Reverse);
        queue.restore_tracks(&t);
        assert_eq!(order(&queue, &t), [0, 1, 2]);
        assert_eq!(queue.current_track_index(), Some(2));
    }

    fn uris(uris: &[&str]) -> Vec<String> {
        uris.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn restore_puts_back_the_saved_order() {
        let saved = uris(&["a", "b", "c", "d"]);
        let current = uris(&["c", "a", "d", "b"]);
        assert_eq!(restored_order(&current, &saved), [1, 3, 0, 2]);
    }

    #[test]
    fn restore_puts_added_tracks_at_the_end() {
        let saved = uris(&["a", "b", "c"]);
        // Added since, in between: they go after, in the order they have
        let current = uris(&["c", "y", "a", "x", "b"]);
        assert_eq!(restored_order(&current, &saved), [2, 4, 0, 1, 3]);
    }

    #[test]
    fn restore_leaves_out_removed_tracks() {
        let saved = uris(&["a", "b", "c", "d"]);
        let current = uris(&["d", "a"]);
        assert_eq!(restored_order(&current, &saved), [1, 0]);
        assert_eq!(restored_order(&[], &saved), Vec::<usize>::new());
    }

    #[test]
    fn restore_matches_the_copies_of_a_file_in_turn() {
        let saved = uris(&["a", "b", "a", "c"]);
        let current = uris(&["a", "c", "a", "b"]);
        assert_eq!(restored_order(&current, &saved), [0, 3, 2, 1]);

        // A copy removed: the one left takes the place of the first
        let current = uris(&["c", "b", "a"]);
        assert_eq!(restored_order(&current, &saved), [2, 1, 0]);

        // A copy added: the extra one goes at the end
        let current = uris(&["a", "a", "b", "a", "c"]);
        assert_eq!(restored_order(&current, &saved), [0, 2, 1, 4, 3]);
    }

    #[test]
    fn restore_tracks_puts_back_copies_in_their_places() {
        // Two copies of a file, as the same file added twice, which their
        // URIs can't tell apart
        let (queue, t) = queue_of(3);
        let (a, b, a2) = (&t[0], &t[1], &t[2]);
        queue.set_current_track(Some(a2.clone()));
        let reversed = [a2.clone(), b.clone(), a.clone()];
        queue.restore_tracks(&reversed);
        assert_eq!(order(&queue, &t), [2, 1, 0]);

        queue.restore_tracks(&t);
        assert_eq!(order(&queue, &t), [0, 1, 2]);
        assert_eq!(queue.current().as_ref(), Some(a2));
    }

    // A track of the album `album` with these credits
    fn tagged_track(album: &str, credits: TrackCredits) -> Track {
        let number = credits.track_number.unwrap_or_default();
        Track::new(TrackData::tagged(
            credits,
            "Artist",
            album,
            &format!("/music/{album}/{number:02}.flac"),
        ))
    }

    // Movement or track `number` of a reissue, dated as given
    fn dated_track(
        album: &str,
        number: u32,
        work: Option<&str>,
        date: Option<&str>,
        original: Option<&str>,
    ) -> Track {
        tagged_track(
            album,
            TrackCredits {
                work: work.map(ToString::to_string),
                movement: work.map(|_| format!("Movement {number}")),
                track_number: Some(number),
                album_artist: Some("Artist".to_string()),
                date: date.map(ToString::to_string),
                original_date: original.map(ToString::to_string),
                ..Default::default()
            },
        )
    }

    // A reissue whose first track lacks the Date tag goes by the earliest
    // Date of its tracks, whether or not they're the movements of a work
    #[test]
    fn sorting_by_date_reads_the_dates_of_every_movement() {
        for work in [None, Some("Symphony")] {
            let tracks = vec![
                dated_track("Reissue", 1, work, None, Some("1965")),
                dated_track("Reissue", 2, work, Some("2015"), Some("1965")),
                dated_track("Reissue", 3, work, Some("2015"), Some("1965")),
                dated_track("Other", 1, None, Some("1990"), Some("1990")),
            ];
            let queue = Queue::default();
            queue.add_tracks(&tracks);
            assert!(queue.sort(SortKey::Date(DateKind::Released)));
            assert_eq!(order(&queue, &tracks), [3, 0, 1, 2], "work: {work:?}");
        }
    }

    // [A, B, A'], two copies of a file, the second one playing and marked:
    // a shuffle puts it first, and unshuffling puts it back in its place
    #[test]
    fn unshuffling_puts_each_copy_of_a_file_back() {
        let a = || dated_track("X", 1, None, None, None);
        for seed in 0..20 {
            let t = vec![a(), dated_track("X", 2, None, None, None), a()];
            assert_eq!(t[0].uri(), t[2].uri());
            let saved: Vec<String> = t.iter().map(Track::uri).collect();
            let queue = Queue::default();
            queue.add_tracks(&t);
            queue.set_current_track(Some(t[2].clone()));
            queue.set_stop_after(Some(&t[2]));
            queue.shuffle(Some(&t[2]), &HashMap::new(), 0, &mut seeded(seed));
            queue.unshuffle(&saved);
            assert_eq!(order(&queue, &t), [0, 1, 2]);
            assert_eq!(queue.current_track_index(), Some(2));
            assert_eq!(queue.mark_pos(), Some(2));
        }
    }

    // Once the queue had other tracks, it goes by the URIs
    #[test]
    fn unshuffling_after_other_tracks_goes_by_the_uris() {
        let (queue, t) = queue_of(3);
        queue.shuffle(None, &HashMap::new(), 0, &mut seeded(1));
        queue.clear();
        queue.add_tracks(&t);
        queue.unshuffle(&[]);
        assert!(queue.imp().before_shuffle.borrow().is_none());
        assert!(is_permutation(&order(&queue, &t), 3));
    }

    // Movements 2 and 3 of a work follow the current track, and Play Next
    // puts movement 1 before them: a track that arrives never goes between
    // movements 1 and 2
    #[test]
    fn mix_in_never_goes_inside_a_work() {
        let movement = |n| Track::new(TrackData::movement_of("Suite", "release", n));
        for seed in 0..100 {
            let current = dated_track("C", 1, None, None, None);
            let (m1, m2, m3) = (movement(1), movement(2), movement(3));
            let other = dated_track("O", 1, None, None, None);
            let queue = Queue::default();
            queue.add_tracks(&[current.clone(), m2.clone(), m3, other]);
            queue.set_current_track(Some(current));
            let before = queue.play_next_before(std::slice::from_ref(&m1));
            queue.insert_tracks(std::slice::from_ref(&m1), before.as_ref());
            queue.mark_played_next(std::slice::from_ref(&m1));
            assert!(continues_work(&m1, &m2));

            let arriving = tagged_track("N", TrackCredits::default());
            queue.mix_in(
                std::slice::from_ref(&arriving),
                |_| HashMap::new(),
                None,
                &mut seeded(seed),
            );
            let tracks = queue.tracks();
            let at = tracks.iter().position(|track| *track == arriving);
            assert!(at.is_some_and(|at| at > 3), "seed {seed}: at {at:?}");
        }
    }

    #[test]
    fn restore_order_keeps_the_current_track() {
        let (queue, t) = queue_of(4);
        queue.set_current_track(Some(t[1].clone()));
        queue.shuffle(Some(&t[1]), &HashMap::new(), 0, &mut seeded(3));

        // All the tracks have the same URI, so the order is the one they
        // have; what matters is that nothing is lost
        let saved = vec![t[0].uri(); 4];
        queue.restore_order(&saved);
        assert!(is_permutation(&order(&queue, &t), 4));
        assert_eq!(queue.current(), Some(t[1].clone()));
    }

    // A track whose file wasn't found when its playlist loaded
    fn missing_track(name: &str) -> Track {
        let file = gtk::gio::File::for_path(format!("/gone/{name}.flac"));
        Track::new(TrackData::missing(file, Missing::NotFound))
    }

    // Playing tracks at 0 and 2, and missing ones at 1 and 3
    fn queue_with_missing_tracks() -> (Queue, Vec<Track>) {
        let queue = Queue::default();
        let tracks = vec![
            Track::new(TrackData::default()),
            missing_track("b"),
            Track::new(TrackData::default()),
            missing_track("d"),
        ];
        queue.add_tracks(&tracks);
        (queue, tracks)
    }

    #[test]
    fn next_track_skips_missing_tracks() {
        let (queue, t) = queue_with_missing_tracks();
        queue.set_current_track(Some(t[0].clone()));
        assert_eq!(queue.peek_next_track(), Some(t[2].clone()));

        queue.set_current_track(Some(t[2].clone()));
        assert_eq!(queue.peek_next_track(), None);
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert_eq!(queue.peek_next_track(), Some(t[0].clone()));
        queue.set_repeat_mode(RepeatMode::RepeatOne);
        assert_eq!(queue.peek_next_track(), Some(t[2].clone()));

        // Without a current track, the first one that can play
        let queue = Queue::default();
        queue.add_tracks(&[missing_track("a"), t[2].clone()]);
        assert_eq!(queue.peek_next_track(), Some(t[2].clone()));
    }

    #[test]
    fn the_tracks_that_can_play_after_the_current_one_are_counted() {
        let (queue, t) = queue_with_missing_tracks();
        assert_eq!(queue.playable_after_current(3), 0);
        queue.set_current_track(Some(t[0].clone()));
        // Not those whose files weren't found
        assert_eq!(queue.playable_after_current(3), 1);
        queue.add_tracks(&[
            Track::new(TrackData::default()),
            Track::new(TrackData::default()),
        ]);
        assert_eq!(queue.playable_after_current(3), 3);
        assert_eq!(queue.playable_after_current(2), 2);
    }

    #[test]
    fn a_queue_of_missing_tracks_has_nothing_to_play() {
        for mode in [
            RepeatMode::Consecutive,
            RepeatMode::RepeatAll,
            RepeatMode::RepeatOne,
        ] {
            let queue = Queue::default();
            queue.add_tracks(&[missing_track("a"), missing_track("b")]);
            queue.set_repeat_mode(mode);
            assert_eq!(queue.peek_next_track(), None, "{mode}");
            assert_eq!(queue.next_track(), None, "{mode}");
            assert_eq!(queue.playable_from(0), None, "{mode}");
        }
    }

    #[test]
    fn previous_track_skips_missing_tracks() {
        let (queue, t) = queue_with_missing_tracks();
        queue.set_current_track(Some(t[2].clone()));
        assert!(!queue.is_first_track());
        assert_eq!(queue.playable_after_current(3), 0);
        assert_eq!(queue.previous_track(), Some(t[0].clone()));
        assert_eq!(queue.current_track_index(), Some(0));
        assert!(queue.is_first_track());
        assert_eq!(queue.previous_track(), None);
        assert_eq!(queue.current_track_index(), Some(0));
    }

    #[test]
    fn missing_tracks_stay_in_the_playlist() {
        let (queue, _) = queue_with_missing_tracks();
        let uris: Vec<String> = queue.files().iter().map(|f| f.uri().to_string()).collect();
        assert_eq!(uris[1], "file:///gone/b.flac");
        assert_eq!(uris.len(), 4);
        assert_eq!(queue.playable_from(1), Some(2));
        assert_eq!(queue.playable_from(3), None);
    }

    #[test]
    fn peek_next_track_is_where_next_track_goes_past_missing_tracks() {
        for mode in [
            RepeatMode::Consecutive,
            RepeatMode::RepeatAll,
            RepeatMode::RepeatOne,
        ] {
            let (queue, _) = queue_with_missing_tracks();
            queue.set_repeat_mode(mode);
            for _ in 0..5 {
                let peeked = queue.peek_next_track();
                assert_eq!(queue.next_track(), peeked, "{mode}");
            }
        }
    }

    #[test]
    fn peek_next_track_follows_the_repeat_mode() {
        let (queue, t) = queue_of(3);

        // Without a current track, the first one
        assert_eq!(queue.peek_next_track(), Some(t[0].clone()));
        assert_eq!(queue.current_track_index(), None);

        queue.set_current_track(Some(t[2].clone()));
        assert_eq!(queue.peek_next_track(), None);

        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert_eq!(queue.peek_next_track(), Some(t[0].clone()));

        queue.set_repeat_mode(RepeatMode::RepeatOne);
        assert_eq!(queue.peek_next_track(), Some(t[2].clone()));

        assert_eq!(queue.current_track_index(), Some(2));
    }

    #[test]
    fn the_tracks_after_the_next_go_up_to_where_the_music_stops() {
        let (queue, t) = queue_of(5);
        queue.set_current_track(Some(t[0].clone()));
        let after = |queue: &Queue| queue.positions_after_next().collect::<Vec<_>>();
        assert_eq!(after(&queue), [2, 3, 4]);

        // The marked track is the last one
        queue.set_stop_after(Some(&t[3]));
        assert_eq!(after(&queue), [2, 3]);
        queue.set_stop_after(Some(&t[1]));
        assert_eq!(after(&queue), [0u32; 0]);
        queue.set_stop_after(None);

        // Round the queue, no further than its length
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert_eq!(after(&queue), [2, 3, 4, 0, 1]);
        queue.set_repeat_mode(RepeatMode::RepeatOne);
        assert_eq!(after(&queue), [0; 5]);
    }

    #[test]
    fn peek_next_track_is_where_next_track_goes() {
        for mode in [
            RepeatMode::Consecutive,
            RepeatMode::RepeatAll,
            RepeatMode::RepeatOne,
        ] {
            let (queue, _) = queue_of(3);
            queue.set_repeat_mode(mode);
            for _ in 0..5 {
                let peeked = queue.peek_next_track();
                assert_eq!(queue.next_track(), peeked, "{mode}");
            }
        }
    }

    // Tracks 2 to 4 are the movements of a work, the others aren't
    fn continues_the_work(pos: usize) -> bool {
        (3..=4).contains(&pos)
    }

    fn none(_: usize) -> bool {
        false
    }

    #[test]
    fn play_next_goes_after_the_current_track() {
        assert_eq!(play_next_pos(6, Some(0), continues_the_work, none), 1);
        assert_eq!(play_next_pos(6, Some(5), continues_the_work, none), 6);
    }

    #[test]
    fn play_next_goes_after_the_current_work() {
        for current in 2..=4 {
            assert_eq!(play_next_pos(6, Some(current), continues_the_work, none), 5);
        }
        // The last movement of the work ends the queue
        assert_eq!(play_next_pos(5, Some(2), continues_the_work, none), 5);
    }

    #[test]
    fn play_next_goes_after_the_tracks_it_put_in() {
        let played_next = |pos: usize| pos == 1 || pos == 2;
        assert_eq!(
            play_next_pos(6, Some(0), continues_the_work, played_next),
            3
        );
        // Those after the work count, from its last movement
        let played_next = |pos: usize| pos == 5;
        assert_eq!(
            play_next_pos(7, Some(2), continues_the_work, played_next),
            6
        );
        assert_eq!(
            play_next_pos(6, Some(2), continues_the_work, played_next),
            6
        );
    }

    #[test]
    fn play_next_stops_at_a_track_in_between() {
        // Track 2 was dragged between the tracks Play Next put in
        let played_next = |pos: usize| pos == 1 || pos == 3;
        assert_eq!(play_next_pos(6, Some(0), none, played_next), 2);
        // and those further down don't count
        let played_next = |pos: usize| pos == 4;
        assert_eq!(play_next_pos(6, Some(0), none, played_next), 1);
    }

    #[test]
    fn play_next_goes_at_the_start_without_a_current_track() {
        assert_eq!(play_next_pos(6, None, continues_the_work, |_| true), 0);
        assert_eq!(play_next_pos(0, None, continues_the_work, none), 0);
    }

    #[test]
    fn play_next_before_goes_after_the_tracks_put_in_until_a_jump() {
        let (queue, t) = queue_of(5);
        queue.skip_track(0);
        assert_eq!(queue.play_next_before(&[]), Some(t[1].clone()));

        queue.mark_played_next(&t[1..3]);
        assert_eq!(queue.play_next_before(&[]), Some(t[3].clone()));
        // Playing on keeps them, and the tracks moved don't count
        queue.next_track();
        assert_eq!(queue.play_next_before(&[]), Some(t[3].clone()));
        assert_eq!(queue.play_next_before(&t[2..3]), Some(t[3].clone()));
        assert_eq!(queue.play_next_before(&t[3..4]), Some(t[4].clone()));

        queue.skip_track(3);
        assert_eq!(queue.play_next_before(&[]), Some(t[4].clone()));
        queue.mark_played_next(&t[4..5]);
        assert_eq!(queue.play_next_before(&[]), None);
        queue.previous_track();
        assert_eq!(queue.play_next_before(&[]), Some(t[3].clone()));
    }

    #[test]
    fn play_next_before_stays_next_to_the_current_track_after_a_drag() {
        let (queue, t) = queue_of(6);
        queue.skip_track(0);
        queue.mark_played_next(&t[1..2]);
        // Two tracks dragged between the current track and the one Play
        // Next put in, which used to send the next ones below it
        queue.move_tracks(&t[3..5], Some(&t[1]));
        assert_eq!(order(&queue, &t), [0, 3, 4, 1, 2, 5]);
        assert_eq!(queue.play_next_before(&[]), Some(t[3].clone()));

        // The one Play Next put in, dragged further down
        let (queue, t) = queue_of(6);
        queue.skip_track(0);
        queue.mark_played_next(&t[1..3]);
        queue.move_tracks(&t[2..3], None);
        assert_eq!(order(&queue, &t), [0, 1, 3, 4, 5, 2]);
        assert_eq!(queue.play_next_before(&[]), Some(t[3].clone()));
    }

    // Tracks that arrive in a shuffled queue go among those to come, after
    // the current track and those Play Next put after it, which stay where
    // they are, as do those heard before
    // Tracks mixed into a shuffled queue unshuffle to the end, in the order
    // they came in, as they do after a restart from the order kept with the
    // playlist
    #[test]
    fn tracks_mixed_in_unshuffle_in_the_order_they_came() {
        for seed in 0..20 {
            let (queue, mut t) = queue_of(4);
            queue.shuffle(None, &HashMap::new(), 0, &mut seeded(seed));
            let new: Vec<Track> = (0..6).map(|_| Track::new(TrackData::default())).collect();
            t.extend(new.iter().cloned());
            queue.mix_in(&new, |_| HashMap::new(), Some(0), &mut seeded(seed));
            queue.unshuffle(&[]);
            assert_eq!(order(&queue, &t), (0..10).collect::<Vec<_>>());
        }
    }

    #[test]
    fn mix_in_goes_after_the_current_track_and_those_played_next() {
        for seed in 0..50 {
            let (queue, mut t) = queue_of(6);
            queue.skip_track(2);
            queue.mark_played_next(&t[3..4]);
            let new: Vec<Track> = (0..3).map(|_| Track::new(TrackData::default())).collect();
            t.extend(new.iter().cloned());
            queue.mix_in(&new, |_| HashMap::new(), Some(0), &mut seeded(seed));
            let order = order(&queue, &t);
            assert!(is_permutation(&order, 9), "{order:?}");
            assert_eq!(order[..4], [0, 1, 2, 3], "{order:?}");
            let kept: Vec<usize> = order.iter().copied().filter(|&i| i < 6).collect();
            assert_eq!(kept, [0, 1, 2, 3, 4, 5]);
            assert_eq!(queue.current(), Some(t[2].clone()));
        }

        // With no current track, among all of them
        let mut first = HashSet::new();
        for seed in 0..50 {
            let (queue, mut t) = queue_of(2);
            let new = Track::new(TrackData::default());
            t.push(new.clone());
            queue.mix_in(&[new], |_| HashMap::new(), None, &mut seeded(seed));
            first.insert(order(&queue, &t)[0]);
        }
        assert_eq!(first, HashSet::from([0, 2]));
    }

    #[test]
    fn mix_in_is_one_change() {
        let (queue, _) = queue_of(6);
        let changes = Rc::new(RefCell::new(Vec::new()));
        queue.model().connect_items_changed({
            let changes = changes.clone();
            move |_, position, removed, added| changes.borrow_mut().push((position, removed, added))
        });
        let new: Vec<Track> = (0..3).map(|_| Track::new(TrackData::default())).collect();
        queue.mix_in(&new, |_| HashMap::new(), None, &mut seeded(3));
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1, "{changes:?}");
        let (_, removed, added) = changes[0];
        assert_eq!(added - removed, 3);
        assert_eq!(queue.n_tracks(), 9);
    }

    #[test]
    fn one_track_at_a_time_is_marked_to_stop_after() {
        let (queue, t) = queue_of(3);
        queue.set_stop_after(Some(&t[0]));
        assert_eq!(queue.stop_after(), Some(t[0].clone()));
        assert!(t[0].stops_after());

        queue.set_stop_after(Some(&t[2]));
        assert_eq!(queue.stop_after(), Some(t[2].clone()));
        assert!(!t[0].stops_after());
        assert!(t[2].stops_after());

        queue.set_stop_after(None);
        assert_eq!(queue.stop_after(), None);
        assert!(!t[2].stops_after());

        // One that isn't in the queue, as a menu can still hold
        let gone = Track::new(TrackData::default());
        queue.set_stop_after(Some(&gone));
        assert_eq!(queue.stop_after(), None);
        assert!(!gone.stops_after());
    }

    #[test]
    fn the_mark_stays_through_moves_sorts_and_shuffles() {
        let (queue, t) = queue_of(5);
        queue.set_stop_after(Some(&t[1]));
        let notified = Rc::new(Cell::new(0));
        queue.connect_stop_after_notify({
            let notified = notified.clone();
            move |_| notified.set(notified.get() + 1)
        });

        queue.move_tracks(&[t[1].clone()], None);
        queue.sort(SortKey::Reverse);
        queue.shuffle(None, &HashMap::new(), 0, &mut seeded(1));
        let arriving = [Track::new(TrackData::default())];
        queue.mix_in(&arriving, |_| HashMap::new(), None, &mut seeded(2));

        assert_eq!(queue.stop_after(), Some(t[1].clone()));
        assert!(t[1].stops_after());
        assert_eq!(notified.get(), 0);
    }

    #[test]
    fn new_tags_of_the_marked_track_notify_the_mark() {
        let (queue, t) = queue_of(3);
        queue.set_stop_after(Some(&t[1]));
        let notified = Rc::new(Cell::new(0));
        queue.connect_stop_after_notify({
            let notified = notified.clone();
            move |_| notified.set(notified.get() + 1)
        });
        queue.track_changed(&t[0]);
        assert_eq!(notified.get(), 0);
        queue.track_changed(&t[1]);
        assert_eq!(notified.get(), 1);
        assert_eq!(queue.stop_after(), Some(t[1].clone()));
    }

    // Where the music would have gone on to it, which skipping it would
    // play past
    #[test]
    fn a_marked_track_that_cant_play_stops_the_music_before_it() {
        let (queue, t) = queue_with_missing_tracks();
        queue.set_current_track(Some(t[0].clone()));
        queue.set_stop_after(Some(&t[1]));
        assert!(queue.stops_after_current());
        queue.set_current_track(Some(t[2].clone()));
        assert!(!queue.stops_after_current());
        // At the end of the queue, which it would have ended
        queue.set_stop_after(Some(&t[3]));
        assert!(queue.stops_after_current());

        // Round to the start, past the last
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert!(queue.stops_after_current());
        queue.set_stop_after(Some(&t[1]));
        assert!(!queue.stops_after_current());
        queue.set_current_track(Some(t[0].clone()));
        assert!(queue.stops_after_current());

        // Repeating the track goes past none
        queue.set_repeat_mode(RepeatMode::RepeatOne);
        assert!(!queue.stops_after_current());

        // Round to the only track that plays, past all the others
        let queue = Queue::default();
        let t = [Track::new(TrackData::default()), missing_track("gone")];
        queue.add_tracks(&t);
        queue.set_current_track(Some(t[0].clone()));
        queue.set_stop_after(Some(&t[1]));
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert!(queue.stops_after_current());
    }

    #[test]
    fn a_removed_mark_comes_back_with_the_undo() {
        let (queue, t) = queue_of(4);
        queue.set_stop_after(Some(&t[2]));
        let runs = queue.remove_tracks(&[t[1].clone(), t[2].clone()]);
        assert_eq!(queue.stop_after(), None);
        assert!(!t[2].stops_after());
        for run in runs.iter().rev() {
            queue.put_back(run);
        }
        assert_eq!(queue.stop_after(), Some(t[2].clone()));
        assert!(t[2].stops_after());

        // Not once another track was marked, or the mark was turned off
        for other in [Some(&t[0]), None] {
            queue.set_stop_after(Some(&t[2]));
            let runs = queue.remove_tracks(&[t[2].clone()]);
            queue.set_stop_after(other);
            for run in runs.iter().rev() {
                queue.put_back(run);
            }
            assert_eq!(queue.stop_after().as_ref(), other);
            assert!(!t[2].stops_after());
        }
    }

    #[test]
    fn removing_the_marked_track_notifies_once_the_current_track_is_found() {
        let (queue, t) = queue_of(4);
        queue.set_current_track(Some(t[3].clone()));
        queue.set_stop_after(Some(&t[1]));
        let seen = Rc::new(RefCell::new(Vec::new()));
        queue.connect_stop_after_notify({
            let seen = seen.clone();
            move |queue| seen.borrow_mut().push(queue.current())
        });
        queue.remove_tracks(&[t[1].clone()]);
        assert_eq!(*seen.borrow(), [Some(t[3].clone())]);
    }

    #[test]
    fn the_mark_goes_with_the_queue_and_comes_back_with_remove_all_undone() {
        let (queue, t) = queue_of(3);
        queue.set_stop_after(Some(&t[1]));
        let all = RemovedRun::all(queue.tracks());
        queue.clear();
        assert_eq!(queue.stop_after(), None);
        assert!(!t[1].stops_after());
        queue.put_back(&all);
        assert_eq!(queue.stop_after(), Some(t[1].clone()));
        assert!(t[1].stops_after());

        // Another playlist's tracks are others
        queue.clear();
        queue.add_tracks(&[Track::new(TrackData::default())]);
        assert_eq!(queue.stop_after(), None);
    }

    #[test]
    fn a_work_ends_at_its_last_movement_in_the_queue() {
        let queue = Queue::default();
        let t = [
            Track::new(TrackData::default()),
            Track::new(TrackData::movement_of("Work", "album", 1)),
            Track::new(TrackData::movement_of("Work", "album", 2)),
            Track::new(TrackData::movement_of("Work", "album", 3)),
            // The work again, from its start
            Track::new(TrackData::movement_of("Work", "album", 1)),
        ];
        queue.add_tracks(&t);
        for from in 1..=3 {
            assert_eq!(queue.work_end(&t[from]), Some(t[3].clone()), "{from}");
        }
        assert_eq!(queue.work_end(&t[4]), Some(t[4].clone()));
        assert_eq!(queue.work_end(&t[0]), Some(t[0].clone()));
        assert_eq!(queue.work_end(&Track::new(TrackData::default())), None);
    }

    // A queue of tracks that last these seconds
    fn queue_lasting(seconds: &[u64]) -> (Queue, Vec<Track>) {
        let queue = Queue::default();
        let tracks: Vec<Track> = seconds
            .iter()
            .map(|&seconds| Track::new(TrackData::lasting(seconds)))
            .collect();
        queue.add_tracks(&tracks);
        (queue, tracks)
    }

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn the_track_playing_when_the_time_comes() {
        let (queue, t) = queue_lasting(&[100, 200, 300]);
        let playing_in = |elapsed, ahead| queue.track_playing_in(0, secs(elapsed), secs(ahead));
        assert_eq!(playing_in(30, 60), Some(t[0].clone()));
        assert_eq!(playing_in(50, 60), Some(t[1].clone()));
        assert_eq!(playing_in(0, 299), Some(t[1].clone()));
        assert_eq!(playing_in(0, 300), Some(t[2].clone()));
        // Once the queue ended
        assert_eq!(playing_in(0, 600), None);
        // From another track
        assert_eq!(
            queue.track_playing_in(1, secs(0), secs(250)),
            Some(t[2].clone())
        );
    }

    #[test]
    fn the_track_playing_when_the_time_comes_round_again() {
        let (queue, t) = queue_lasting(&[100, 200, 300]);
        let playing_in = |ahead| queue.track_playing_in(1, secs(50), secs(ahead));

        queue.set_repeat_mode(RepeatMode::RepeatOne);
        assert_eq!(playing_in(12 * 3600), Some(t[1].clone()));

        queue.set_repeat_mode(RepeatMode::RepeatAll);
        // The rest of track 1, then 2, and round to 0
        assert_eq!(playing_in(150 + 300 + 50), Some(t[0].clone()));
        // 12 hours on, as many laps of 10 minutes later
        for ahead in [10, 150 + 10, 150 + 300 + 10] {
            assert_eq!(playing_in(ahead), playing_in(ahead + 72 * 600), "{ahead}");
        }
    }

    #[test]
    fn the_track_playing_when_the_time_comes_skips_missing_tracks() {
        let queue = Queue::default();
        let t = [
            Track::new(TrackData::lasting(100)),
            missing_track("gone"),
            Track::new(TrackData::lasting(100)),
        ];
        queue.add_tracks(&t);
        assert_eq!(
            queue.track_playing_in(0, secs(0), secs(150)),
            Some(t[2].clone())
        );

        // Past a track whose length isn't known, there's no telling
        let unknown = Track::new(TrackData::default());
        queue.add_tracks(&[unknown, Track::new(TrackData::lasting(100))]);
        assert_eq!(queue.track_playing_in(0, secs(0), secs(250)), None);
    }

    #[test]
    fn the_music_stops_after_the_marked_track_before_the_time_comes() {
        let (queue, t) = queue_lasting(&[100, 100, 100]);
        queue.set_stop_after(Some(&t[1]));
        // In the marked track, which plays to its end
        assert_eq!(
            queue.track_playing_in(0, secs(0), secs(150)),
            Some(t[1].clone())
        );
        // After it, the music stopped already
        assert_eq!(queue.track_playing_in(0, secs(0), secs(250)), None);
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        assert_eq!(queue.track_playing_in(0, secs(0), secs(12 * 3600)), None);

        // Before a marked track that can't play, where it would have
        let queue = Queue::default();
        let t = [
            Track::new(TrackData::lasting(100)),
            missing_track("gone"),
            Track::new(TrackData::lasting(100)),
        ];
        queue.add_tracks(&t);
        queue.set_stop_after(Some(&t[1]));
        assert_eq!(
            queue.track_playing_in(0, secs(0), secs(50)),
            Some(t[0].clone())
        );
        assert_eq!(queue.track_playing_in(0, secs(0), secs(150)), None);
    }
}
