// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl Window {
    // The heart button shows whether the playing track is a favorite, and
    // is off without one
    pub(super) fn sync_track_favorite(&self) {
        let track = self.player().state().track();
        let favorite = track
            .as_ref()
            .is_some_and(|track| play_stats::is_favorite(&track.uri()));
        if favorite != self.imp().track_favorite.replace(favorite) {
            self.notify_track_favorite();
        }
        self.action_set_enabled("win.favorite", track.is_some());
    }

    // Marks any track, from its menu or with the heart button; the heart
    // button follows when it's the playing one, and so does the heart beside
    // the search with the Tracks toggle on
    pub(super) fn mark_favorite(&self, track: &Track, favorite: bool) {
        let uri = track.uri();
        play_stats::set_favorite(&uri, favorite);
        let playing = self
            .player()
            .state()
            .track()
            .is_some_and(|t| t.uri() == uri);
        if playing {
            if favorite != self.imp().track_favorite.replace(favorite) {
                self.notify_track_favorite();
            }
            self.player().current_track_stats_changed();
        }
        self.imp().library_view.favorite_tracks_changed();
        self.imp().queue_filter.favorites_changed();
    }

    // Marks a work as a favorite; the Works page shows it
    pub(super) fn mark_favorite_work(&self, key: &str) {
        play_stats::set_favorite_work(key, true);
        self.favorite_works_changed();
    }

    // Unmarks the works of `keys`, see `favorite_work_item()`
    pub(super) fn unmark_favorite_works(&self, keys: &[String]) {
        play_stats::unset_favorite_works(keys);
        self.favorite_works_changed();
    }

    // Marks a recording as a favorite, or unmarks it; the Works page shows
    // it with a heart, on its work and on its cover
    pub(super) fn mark_favorite_recording(&self, recording: &FavoriteRecording, favorite: bool) {
        play_stats::set_favorite_recording(recording, favorite);
        self.favorite_works_changed();
    }

    // The play stats of renamed files followed them, see
    // `move_renamed_stats()`: any kind of favorite can have moved. A
    // favorite album is found again by its first track, which the albums
    // read again find
    pub(super) fn favorites_moved(&self) {
        self.sync_track_favorite();
        self.player().current_track_stats_changed();
        let imp = self.imp();
        imp.library_view.favorite_tracks_changed();
        self.favorite_works_changed();
        imp.library_view.reload();
    }

    // A favorite recording makes its work one, so both are followed alike,
    // and a search for the favorite works finds them, or leaves them out
    fn favorite_works_changed(&self) {
        let imp = self.imp();
        imp.library_view.favorite_works_changed();
        imp.queue_filter.favorites_changed();
    }

    // Marks albums as favorites, or unmarks them; their covers in the grid
    // show it, and so does the album pane if it shows one of them, and a
    // search for the favorite albums finds them, or leaves them out
    pub(super) fn mark_favorite_albums(&self, ids: &[String], favorite: bool) {
        play_stats::set_favorite_albums(ids, favorite);
        let imp = self.imp();
        imp.library_view.favorite_albums_changed(ids, favorite);
        imp.album_tracks.show_favorite(ids, favorite);
        imp.queue_filter.favorites_changed();
    }

    // The item of a menu that marks the work of `key` as a favorite or
    // unmarks it, with its action in `actions`, under `prefix`. The work is
    // one with those of `keys` on the Works page, whose heart shows if any
    // of them is marked, see `WorkInfo::is_among()`; so the item unmarks
    // them all, or else marks the work of `key`, the one acted on
    pub(super) fn favorite_work_item(
        &self,
        actions: &gio::SimpleActionGroup,
        prefix: &str,
        key: &str,
        keys: Vec<String>,
    ) -> gio::MenuItem {
        let favorite = play_stats::is_any_favorite_work(&keys);
        let action = gio::SimpleAction::new("favorite-work", None);
        action.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            #[to_owned]
            key,
            move |_, _| {
                if favorite {
                    win.unmark_favorite_works(&keys);
                } else {
                    win.mark_favorite_work(&key);
                }
            }
        ));
        actions.add_action(&action);
        let label = if favorite {
            i18n("Remove Work from Favorites")
        } else {
            i18n("Add Work to Favorites")
        };
        gio::MenuItem::new(Some(&label), Some(&format!("{prefix}.favorite-work")))
    }
}
