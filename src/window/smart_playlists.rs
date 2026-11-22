// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use adw::prelude::*;

use super::*;
use crate::{
    audio::shuffle,
    library::{RecordingCandidate, WorkCandidate},
    library_view::{LibraryItems, RandomPool},
    play_stats::{FavoriteRecording, TrackStats},
    rule_files,
    search_query::{Mode, Query, Unit},
    smart_playlist_dialog::{Saved, SmartPlaylistDialog},
};

impl Window {
    // The tracks a built-in smart playlist picks now, by its rule, as the
    // user's are picked, in a separate thread; with none, why, for the
    // toast that the caller shows if they're still wanted, see
    // `ok_or_toast()`. What was heard of
    // the track playing isn't saved until it ends, so it's saved now, to be
    // on the list
    pub(super) async fn smart_playlist_files(
        &self,
        kind: SmartPlaylist,
    ) -> Result<Vec<gio::File>, String> {
        self.player().save_listen();
        let tracks = self
            .rule_tracks(Query::parse(kind.rule(), Mode::Rule))
            .await?;
        if tracks.paths.is_empty() {
            return Err(kind.empty_message());
        }
        Ok(files_of(tracks.paths))
    }

    // The tracks a rule picks from the library now, in a separate thread;
    // none when the library can't be read, with why
    async fn rule_tracks(&self, query: Query) -> Result<library::RuleTracks, String> {
        let (sources, hidden) = self.rule_library();
        let tracks = gio::spawn_blocking(move || {
            library::rule_tracks(&query, Some(&sources), &hidden, None)
        })
        .await
        .ok()
        .flatten();
        tracks.ok_or_else(|| i18n("Unable to open the smart playlist"))
    }

    // Where a rule finds its tracks, see `library::rule_tracks()`: the
    // tracks in the music folders that aren't there or are left out aren't
    // picked, as they don't show on the album pages, and `path:` looks into
    // the folders that came through the portal by their paths outside
    pub(super) fn rule_library(&self) -> (library::SearchSources, Vec<PathBuf>) {
        let imp = self.imp();
        (
            library::SearchSources::of_folders(&imp.settings),
            imp.library_view.hidden_folders(),
        )
    }

    // The tracks that a smart playlist made by the user picks from the
    // library now, in a separate thread, see `UserPicked`; with none, why,
    // as for the built-in ones. As for them too, what was heard of the track
    // playing is saved first, when the rule goes by the play stats
    pub(super) async fn user_smart_playlist_files(&self, name: &str) -> Result<UserPicked, String> {
        let rule = rule_files::load(name).ok().and_then(|rule| {
            let caption = rule.description().unwrap_or(rule.text()).to_string();
            let endless = rule.is_endless();
            Some((
                rule.query().ok()?,
                rule.text().to_string(),
                caption,
                endless,
            ))
        });
        let Some((query, text, caption, endless)) = rule else {
            return Err(i18n("Unable to open the smart playlist"));
        };
        if query.rule_needs().stats {
            self.player().save_listen();
        }
        let tracks = self.rule_tracks(query.clone()).await?;
        if tracks.paths.is_empty() {
            return Err(i18n("No tracks found"));
        }
        let following = Following::of_played(name, &text, &query, &tracks, endless);
        Ok(UserPicked {
            caption,
            files: files_of(tracks.paths),
            following,
        })
    }

    // The tracks picked for a smart playlist, or none once a toast says why
    // there are none. Only for tracks still wanted: those picked for a page
    // that went on to others, or for a Play that other tracks took the
    // place of, go without a word
    pub(super) fn ok_or_toast<T>(&self, picked: Result<T, String>) -> Option<T> {
        picked.map_err(|why| self.add_toast(why)).ok()
    }

    // Plays the tracks a built-in smart playlist picks now in place of the
    // queue, from its row's menu on the Playlists page, see `play_picked()`
    pub(super) fn play_smart_playlist(&self, kind: SmartPlaylist) {
        self.play_picked(async move |win| {
            let picked = win.smart_playlist_files(kind).await;
            picked.map(|files| (files, None))
        });
    }

    // The same for a smart playlist made by the user, which the queue
    // follows then, when its rule has no limit
    pub(super) fn play_user_smart_playlist(&self, name: &str) {
        let name = name.to_string();
        self.play_picked(async move |win| {
            let picked = win.user_smart_playlist_files(&name).await;
            picked.map(|picked| (picked.files, picked.following))
        });
    }

    // Plays the tracks a smart playlist picks in place of the queue, as its
    // Play button on the tracks page does, from its row's menu on the
    // Playlists page, which goes once they're found; unless other tracks
    // were asked to play meanwhile, see `request_play()`. The queue follows
    // what `pick` says, if anything, once they're in it
    fn play_picked(
        &self,
        pick: impl AsyncFnOnce(&Self) -> Result<(Vec<gio::File>, Option<Following>), String> + 'static,
    ) {
        let request = self.request_play();
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let picked = pick(&win).await;
                if win.imp().play_request.get() != request {
                    return;
                }
                if let Some((files, following)) = win.ok_or_toast(picked) {
                    win.set_playlists_visible(false);
                    win.play_shown_tracks(files, 0, following);
                }
            }
        ));
    }

    // Asks for tracks to play in place of the queue's, or for a playlist to
    // be selected, so that a smart playlist whose tracks are still being
    // picked for Play doesn't take their place once they are, which can
    // take a few tenths of a second on a large library
    pub(super) fn request_play(&self) -> u32 {
        let imp = self.imp();
        let request = imp.play_request.get().wrapping_add(1);
        imp.play_request.set(request);
        request
    }

    // Saves the tracks a smart playlist made by the user picks now as a
    // playlist, where the user picks, as Export… does a playlist's. They're
    // picked first, so that a rule that finds nothing says so, rather than
    // asking where to save nothing
    // Open as a Search, in a smart playlist's menu: the album pages search
    // for the terms of its rule, the page that plays what its `by:` takes:
    // the Albums page whole albums, with the Tracks toggle on, the tracks
    // matched, alone or by album, and the Works page the recordings of
    // works, or the Albums page with the toggle on when the library has no
    // works. The rule's order and limit aren't searched for, as the grid
    // has its own order, so a rule with a limit can show more than it plays
    pub(super) fn search_user_smart_playlist(&self, name: &str) {
        let Some(query) = rule_files::load(name)
            .ok()
            .and_then(|rule| rule.query().ok())
        else {
            self.add_toast(i18n("Unable to open the smart playlist"));
            return;
        };
        let view = &self.imp().library_view;
        let (page, tracks_only) = match query.directives().by {
            Unit::WholeAlbum => (LibraryPage::Albums, false),
            Unit::Album | Unit::Track => (LibraryPage::Albums, true),
            _ if !view.has_works() => (LibraryPage::Albums, true),
            Unit::Work | Unit::WholeWork => (LibraryPage::Works, false),
        };
        // Which closes the Playlists page and puts the focus in the search
        self.set_page(page.name());
        view.search_for(&query.terms_text(), tracks_only);
    }

    pub(super) async fn export_user_smart_playlist(&self, name: &str) {
        let picked = self.user_smart_playlist_files(name).await;
        if let Some(picked) = self.ok_or_toast(picked) {
            let files = picked.files;
            self.export_tracks(name, move || files).await;
        }
    }

    pub(super) fn show_delete_user_smart_playlist_dialog(&self, name: &str) {
        let body = i18n(
            "The smart playlist is moved to the trash. The tracks it picks stay where they are.",
        );
        let deleted = name.to_string();
        self.show_delete_dialog(name, &body, move |win| {
            win.delete_user_smart_playlist(&deleted);
        });
    }

    // Moves a smart playlist made by the user to the trash, from the dialog
    // that asked, which has closed and given the focus back to the row the
    // menu opened on; the row that takes its place takes it once the rows
    // are made again
    fn delete_user_smart_playlist(&self, name: &str) {
        if let Err(e) = rule_files::trash(name) {
            log::warn!("Unable to move the smart playlist '{name}' to the trash: {e}");
            self.add_toast(i18n("Unable to delete the smart playlist"));
            return;
        }
        self.shown_playlist_deleted(name, playlists::Kind::SmartPlaylist);
        self.kept_playlist_deleted(name);
        self.update_user_smart_playlists();
        // The queue and the saved playlists no longer take in its new tracks
        if self
            .following()
            .is_some_and(|following| following.name == name)
        {
            self.stop_following();
        }
        self.check_playlist_followings();
    }

    // New Smart Playlist, on the Playlists page
    pub(super) fn show_new_smart_playlist_dialog(&self) {
        self.show_smart_playlist_dialog(SmartPlaylistDialog::new_smart_playlist());
    }

    // Save Search as Smart Playlist…, in the album pages' menu: a new smart
    // playlist, with the rule of what the page searches for, see
    // `library_view::search_rule()`
    pub(super) fn show_saved_search_dialog(&self, rule: &str) {
        self.show_smart_playlist_dialog(SmartPlaylistDialog::with_rule(rule));
    }

    // Edit a Copy…, in the menu of a built-in smart playlist: a new smart
    // playlist with its rule, which the built-in one keeps as it is
    pub(super) fn show_copy_smart_playlist_dialog(&self, kind: SmartPlaylist) {
        self.show_smart_playlist_dialog(SmartPlaylistDialog::with_rule(kind.rule()));
    }

    // Edit…, in the menu of a smart playlist made by the user: its file is
    // read again, as it is now
    pub(super) fn show_edit_user_smart_playlist_dialog(&self, name: &str) {
        match rule_files::load(name) {
            Ok(rule) => self.show_smart_playlist_dialog(SmartPlaylistDialog::edit(name, rule)),
            Err(_) => self.add_toast(i18n("Unable to open the smart playlist")),
        }
    }

    fn show_smart_playlist_dialog(&self, dialog: SmartPlaylistDialog) {
        let (sources, hidden) = self.rule_library();
        dialog.set_library(sources, hidden);
        dialog.connect_save(clone!(
            #[weak(rename_to = win)]
            self,
            move |dialog, saved| win.save_user_smart_playlist(dialog, saved)
        ));
        // The rows are made again if a file changed while the editor was
        // open, as when it renamed a smart playlist but couldn't save its
        // rule; only once it closes, as it then gives the focus back to the
        // widget that had it as it opened, which would be gone with its row
        // (`AdwDialogHost` keeps a weak pointer), and the focus would be
        // nowhere. The row of the smart playlist edited takes it
        dialog.connect_closed(clone!(
            #[weak(rename_to = win)]
            self,
            move |dialog| {
                if win.update_user_smart_playlists()
                    && win.playlists_visible()
                    && let Some(name) = dialog.edited_name()
                {
                    win.imp().playlists_page.focus_user_smart_playlist(&name);
                }
            }
        ));
        dialog.present_over(self);
    }

    // Writes what the editor saved: the file is renamed when the name
    // changed, then the rule written when it changed, and the tracks shown
    // follow. What couldn't be done is said over the editor, which stays
    // open with what was typed. Once it's done, the editor closes, which
    // gives the focus back to where it was on the page, and the row of the
    // smart playlist saved takes it, as the rows are made again. One saved
    // from a search isn't on the page shown, so a toast says it's saved,
    // and can show it, as one for a playlist saved from the queue does
    fn save_user_smart_playlist(&self, dialog: &SmartPlaylistDialog, saved: Saved) {
        let Saved {
            old_name,
            name,
            rule,
        } = saved;
        if let Some(old_name) = old_name.as_deref().filter(|old_name| *old_name != name) {
            if let Err(e) = rule_files::rename(old_name, &name) {
                // Another smart playlist took the name after it was checked,
                // which the name's field now says
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    dialog.name_taken();
                    return;
                }
                log::warn!("Unable to rename the smart playlist '{old_name}': {e}");
                dialog.toast(&i18n("Unable to rename the smart playlist"));
                return;
            }
            dialog.renamed(&name);
            self.shown_renamed(old_name, &name, playlists::Kind::SmartPlaylist);
            self.following_renamed(old_name, &name);
            self.kept_playlist_renamed(old_name, &name);
        }
        if let Some(rule) = &rule {
            let written = match old_name {
                Some(_) => rule_files::save(&name, rule),
                None => rule_files::create(&name, rule),
            };
            if let Err(e) = written {
                // Another smart playlist took the name of a new one after
                // it was checked, which the name's field now says too
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    dialog.name_taken();
                    return;
                }
                log::warn!("Unable to save the smart playlist '{name}': {e}");
                dialog.toast(&i18n("Unable to save the smart playlist"));
                return;
            }
            if old_name.is_some() {
                self.shown_user_smart_playlist_changed(&name);
                // The queue and the saved playlists no longer take in the
                // new tracks of a rule that's another now
                self.check_following();
                self.check_playlist_followings();
                self.kept_smart_playlist_changed(&name);
            }
        }
        dialog.force_close();
        self.update_user_smart_playlists();
        if self.playlists_visible() {
            self.imp().playlists_page.focus_user_smart_playlist(&name);
        } else if old_name.is_none() {
            // Translators: `{playlist}` must be left unmodified; it is
            // expanded to the name of a playlist
            let message = i18n_k("Saved as “{playlist}”", &[("playlist", &name)]);
            self.add_toast_with_button(message, i18n("Show"), move |win| {
                win.show_user_smart_playlist_preview(&name);
            });
        }
    }

    // Lists the smart playlists made by the user on the Playlists page,
    // reading their files, as it's shown. They're only read again, and the
    // rows made again, when a file changed, came or went since, so that
    // going back to the page keeps the rows as they were, and a file that
    // can't be read isn't warned of each time. Whether they were made again
    pub(super) fn update_user_smart_playlists(&self) -> bool {
        let imp = self.imp();
        let stamps = rule_files::stamps();
        if stamps.is_some() && *imp.user_smart_stamps.borrow() == stamps {
            return false;
        }
        imp.playlists_page.set_user_smart_playlists(
            &rule_files::list(),
            &crate::kept_copies::kept_smart_playlists(&imp.settings),
        );
        imp.user_smart_stamps.replace(stamps);
        true
    }

    // Play a Random …, in the album pages' menu: plays an album, a track or
    // a recording of a work, picked at random from what the page shows, in
    // place of the queue, with an Undo. One not heard lately is more
    // likely, as with the tracks the shuffle puts first, and the one it
    // played last on the page isn't picked again, so choosing it again
    // plays another
    pub(super) fn play_random(&self) {
        // What was heard of the track playing counts, as for the lists
        self.player().save_listen();
        let view = &self.imp().library_view;
        let pool = view.random_pool();
        let items = pool.items;
        let hidden = view.hidden_folders();
        let last = last_random(self, items).borrow().clone();

        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let picked = gio::spawn_blocking(move || pick(pool, &hidden, last.as_deref()))
                    .await
                    .ok()
                    .flatten();
                let Some(picked) = picked else {
                    win.add_toast(none_found(items));
                    return;
                };
                let message = announce(items, &picked.name, picked.part.as_ref());
                last_random(&win, items).replace(Some(picked.id));
                let files = picked.paths.into_iter().map(gio::File::for_path).collect();
                win.play_announced_in_place_of_queue(files, Some(message));
            }
        ));
    }

    // Asks before clearing the history, from Preferences, which shows the
    // toast once it's done
    pub(super) fn confirm_clear_play_history(&self) {
        let preferences = self.visible_dialog().and_downcast::<PreferencesDialog>();
        let dialog = adw::AlertDialog::builder()
            .heading(i18n("Clear the Play History?"))
            .body(i18n(
                "Recently Played, Most Played and Not Heard Lately will be empty, \
                 and your own smart playlists will pick as if nothing had been played. \
                 The shuffle won’t go by what you’ve heard until you play more. \
                 Your favorites are kept.",
            ))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &i18n("_Cancel")),
            ("clear", &i18n("_Clear History")),
        ]);
        dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
        dialog.connect_response(
            Some("clear"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    let message = win.clear_play_history();
                    match &preferences {
                        Some(preferences) => preferences.toast(&message),
                        None => win.add_toast(message),
                    }
                }
            ),
        );
        dialog.present(Some(self));
    }

    // What was heard of the playing track goes too, and what's heard of it
    // from now on counts
    fn clear_play_history(&self) -> String {
        self.player().forget_listen();
        match play_stats::clear_history() {
            Ok(()) => {
                self.player().current_track_stats_changed();
                i18n("Play history cleared")
            }
            Err(e) => {
                log::warn!("Unable to clear the play history: {e}");
                i18n("Unable to clear the play history")
            }
        }
    }
}

// What a smart playlist made by the user picks now: the text of its rule,
// the files of the tracks it picks, and what the queue follows once they
// play in its place, if they do
pub(super) struct UserPicked {
    // Under the name: the description, or else the rule
    pub(super) caption: String,
    pub(super) files: Vec<gio::File>,
    pub(super) following: Option<Following>,
}

fn files_of(paths: Vec<PathBuf>) -> Vec<gio::File> {
    paths.into_iter().map(gio::File::for_path).collect()
}

// The built-in smart playlists, made of the tracks they pick by the play
// stats when they're shown. They play a snapshot in place of the queue, so
// they're never the selected playlist
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SmartPlaylist {
    RecentlyPlayed,
    MostPlayed,
    NotHeardLately,
}

impl SmartPlaylist {
    pub(crate) const ALL: [Self; 3] = [
        SmartPlaylist::RecentlyPlayed,
        SmartPlaylist::MostPlayed,
        SmartPlaylist::NotHeardLately,
    ];

    // Its name, as the target of the action that shows it
    pub(crate) fn name(self) -> &'static str {
        match self {
            SmartPlaylist::RecentlyPlayed => "recently-played",
            SmartPlaylist::MostPlayed => "most-played",
            SmartPlaylist::NotHeardLately => "not-heard-lately",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    // The one an action's parameter names
    pub(crate) fn from_param(param: Option<&glib::Variant>) -> Option<Self> {
        param
            .and_then(String::from_variant)
            .and_then(|name| Self::named(&name))
    }

    pub(crate) fn title(self) -> String {
        match self {
            SmartPlaylist::RecentlyPlayed => i18n("Recently Played"),
            SmartPlaylist::MostPlayed => i18n("Most Played"),
            SmartPlaylist::NotHeardLately => i18n("Not Heard Lately"),
        }
    }

    // The rule it picks its tracks by, as a smart playlist made by the user
    // would, see `library::rule_tracks()`. Each picks what its list did
    // before it was a rule, see `play_stats`: Most Played the tracks played
    // the most in 26 weeks, which ties go by the last time they were heard
    // for, and which play in the order they were last heard in, so that a
    // work heard through keeps its movements in order
    pub(crate) fn rule(self) -> &'static str {
        match self {
            SmartPlaylist::RecentlyPlayed => {
                "has:played sort:played pick:-played limit:100 by:track"
            }
            SmartPlaylist::MostPlayed => {
                "plays@-26w:1.. sort:-plays@-26w,played pick:-plays@-26w,-played limit:100 by:track"
            }
            SmartPlaylist::NotHeardLately => {
                "plays:3.. played:<-61d pick:-plays,played limit:100 by:track"
            }
        }
    }

    // What it picks
    pub(crate) fn description(self) -> String {
        match self {
            SmartPlaylist::RecentlyPlayed => i18n("The last 100 tracks played"),
            SmartPlaylist::MostPlayed => i18n("The tracks played the most in the last 6 months"),
            SmartPlaylist::NotHeardLately => {
                i18n("The tracks played the most, but not heard in the last 2 months")
            }
        }
    }

    // Why it has no tracks. They only pick the tracks the library has,
    // which can be fewer than were heard, while it reads the music folders
    // again or one isn't there
    fn empty_message(self) -> String {
        match self {
            SmartPlaylist::RecentlyPlayed => i18n("No played tracks found in the library"),
            SmartPlaylist::MostPlayed => {
                i18n("No tracks in the library played in the last 6 months")
            }
            SmartPlaylist::NotHeardLately => {
                i18n("No often played tracks in the library have gone 2 months unheard")
            }
        }
    }
}

// An album, a track or a work that Play a Random … picked: its id, which it isn't
// picked by the next time, its name, and the paths of the tracks to play
struct Picked {
    id: String,
    name: String,
    // For a work, what of it the recording is, if it isn't the work itself
    part: Option<Part>,
    paths: Vec<PathBuf>,
}

// What a recording of a work is, when it isn't the work itself, which the
// toast says
#[derive(Debug, PartialEq, Eq)]
enum Part {
    // A single movement of it, such as an aria of an opera on a recital
    Movement,
    // An arrangement listed under it, and what that is
    Arrangement(String),
}

impl Part {
    // What of its work a recording is, a single movement first, as a
    // movement of an arrangement is still only part of the work
    fn of(recording: &RecordingCandidate) -> Option<Self> {
        if recording.single_movement {
            return Some(Self::Movement);
        }
        let arrangement = recording.arrangement.as_ref()?;
        Some(Self::Arrangement(arrangement.shown()))
    }
}

// The id of the one Play a Random … played last for `items`
fn last_random(win: &Window, items: LibraryItems) -> &RefCell<Option<String>> {
    let imp = win.imp();
    match items {
        LibraryItems::Albums => &imp.last_random_album,
        LibraryItems::Tracks => &imp.last_random_track,
        LibraryItems::Works => &imp.last_random_work,
    }
}

fn none_found(items: LibraryItems) -> String {
    match items {
        LibraryItems::Albums => i18n("No albums found"),
        LibraryItems::Tracks => i18n("No tracks found"),
        LibraryItems::Works => i18n("No works found"),
    }
}

// The toast that names the one picked, as it plays
fn announce(items: LibraryItems, name: &str, part: Option<&Part>) -> String {
    match (items, part) {
        // Translators: `{album}` must be left unmodified; it is
        // expanded to the title of an album
        (LibraryItems::Albums, _) => i18n_k("Playing “{album}”", &[("album", name)]),
        // Translators: `{track}` must be left unmodified; it is
        // expanded to the title of a track
        (LibraryItems::Tracks, _) => i18n_k("Playing “{track}”", &[("track", name)]),
        // Translators: `{work}` must be left unmodified; it is expanded
        // to the name of a musical work, such as “Goldberg Variations”
        (LibraryItems::Works, None) => i18n_k("Playing “{work}”", &[("work", name)]),
        // Translators: `{work}` must be left unmodified; it is expanded
        // to the name of a musical work, such as “Don Giovanni”, of
        // which a single movement plays, such as an aria
        (LibraryItems::Works, Some(Part::Movement)) => {
            i18n_k("Playing part of “{work}”", &[("work", name)])
        }
        // Translators: `{work}` and `{arrangement}` must be left
        // unmodified; they are expanded to the name of a musical work and
        // to what the arrangement of it that plays is, such as “for
        // piano, Busoni”, or “arrangement”
        (LibraryItems::Works, Some(Part::Arrangement(arrangement))) => i18n_k(
            "Playing “{work}”, {arrangement}",
            &[("work", name), ("arrangement", arrangement)],
        ),
    }
}

// One picked at random from the pool, without the tracks in the `hidden`
// folders and without the one played `last` unless it's the only one;
// this blocks
fn pick(pool: RandomPool, hidden: &[PathBuf], last: Option<&str>) -> Option<Picked> {
    let now = play_stats::now();
    let mut rng = rand::rng();
    let RandomPool {
        items,
        filter,
        favorites_only,
    } = pool;
    match items {
        LibraryItems::Albums => pick_album(&filter, hidden, last, now, &mut rng),
        LibraryItems::Tracks => pick_track(&filter, hidden, last, now, &mut rng),
        LibraryItems::Works => pick_work(&filter, favorites_only, hidden, last, now, &mut rng),
    }
}

// An album with a track the filter matches, by what was heard of its
// tracks, with the paths of all its tracks
fn pick_album(
    filter: &TrackFilter,
    hidden: &[PathBuf],
    last: Option<&str>,
    now: i64,
    rng: &mut impl rand::Rng,
) -> Option<Picked> {
    let shown = (!filter.is_empty()).then(|| library::search_albums(filter, hidden));
    let mut albums: Vec<(String, Vec<PathBuf>)> = library::album_track_paths(hidden)
        .into_iter()
        .filter(|(id, _)| shown.as_ref().is_none_or(|shown| shown.contains_key(id)))
        .collect();

    let stats = play_stats::all_track_stats();
    let weights: Vec<f64> = albums
        .iter()
        .map(|(_, paths)| heard_weight(&uris_of(paths), &stats, now))
        .collect();
    let ids: Vec<&str> = albums.iter().map(|(id, _)| id.as_str()).collect();
    let pos = pick_index(&ids, &weights, last, rng)?;
    let (id, paths) = albums.swap_remove(pos);
    Some(Picked {
        name: library::album_title(&id, hidden).unwrap_or_default(),
        id,
        part: None,
        paths,
    })
}

// A track the filter matches, by what was heard of it
fn pick_track(
    filter: &TrackFilter,
    hidden: &[PathBuf],
    last: Option<&str>,
    now: i64,
    rng: &mut impl rand::Rng,
) -> Option<Picked> {
    let mut tracks = library::matching_tracks(filter, hidden);
    let mut uris: Vec<String> = tracks.iter().map(|(path, _)| uri_of(path)).collect();
    let stats = play_stats::all_track_stats();
    let weights: Vec<f64> = uris
        .iter()
        .map(|uri| heard_weight(std::slice::from_ref(uri), &stats, now))
        .collect();
    let pos = pick_index(&uris, &weights, last, rng)?;
    let (path, title) = tracks.swap_remove(pos);
    Some(Picked {
        id: uris.swap_remove(pos),
        name: title.unwrap_or_else(|| crate::audio::title_from_file_name(&path)),
        part: None,
        paths: vec![path],
    })
}

// A work listed for the filter, and one of its recordings that the filter
// matches, see `choose_work()`, with the paths of the recording's tracks
fn pick_work(
    filter: &TrackFilter,
    favorites_only: bool,
    hidden: &[PathBuf],
    last: Option<&str>,
    now: i64,
    rng: &mut impl rand::Rng,
) -> Option<Picked> {
    let mut works = library::work_recording_candidates(filter, hidden);
    // The favorites as the Works page counts them, see `update_works()`
    let favorites = favorites_only.then(|| Favorites {
        recordings: play_stats::favorite_recordings(),
        works: play_stats::favorite_work_keys(),
    });
    if let Some(favorites) = &favorites {
        works.retain(|work| work.info.is_among(&favorites.works));
    }

    let paths: Vec<&Path> = works
        .iter()
        .flat_map(|work| &work.paths)
        .map(PathBuf::as_path)
        .collect();
    let uris: Vec<String> = paths.iter().map(|path| uri_of(path)).collect();
    let stats = play_stats::all_track_stats();
    let heard: HashMap<&Path, TrackStats> = paths
        .into_iter()
        .zip(&uris)
        .filter_map(|(path, uri)| Some((path, *stats.get(uri)?)))
        .collect();

    let (pos, recording) = choose_work(&works, &heard, favorites.as_ref(), last, now, rng)?;
    let mut work = works.swap_remove(pos);
    let recording = work.recordings.swap_remove(recording);
    Some(Picked {
        part: Part::of(&recording),
        paths: recording.paths,
        id: work.info.key,
        name: work.info.name,
    })
}

// The favorite works and recordings, for Play a Random Work with the heart
// on
struct Favorites {
    recordings: HashSet<FavoriteRecording>,
    // The keys of the works marked, and of those of the favorite
    // recordings, see `play_stats::favorite_work_keys()`
    works: HashSet<String>,
}

// The positions of a work and of one of its recordings, picked at random:
// the work by what was heard of all its recordings, so that a work heard
// lately in any of them is less likely, and then the recording by what was
// heard of it, so that the recordings of a work take turns. Both are
// weighed by their length too, the work by that of its longest recording,
// so that short pieces don't crowd out the rest, and the music doesn't
// stop after a few minutes most of the time; a whole recording comes up
// more often than an excerpt of the same work. With the `favorites`, the
// recording is one of the work's favorite recordings, if it has any, or
// else one of a work marked, itself or an arrangement listed under it
fn choose_work(
    works: &[WorkCandidate],
    heard: &HashMap<&Path, TrackStats>,
    favorites: Option<&Favorites>,
    last: Option<&str>,
    now: i64,
    rng: &mut impl rand::Rng,
) -> Option<(usize, usize)> {
    let weight = |paths: &[PathBuf]| {
        shuffle::weight(
            paths
                .iter()
                .filter_map(|path| heard.get(path.as_path()).copied()),
            now,
        )
    };
    let median = median_length(works);
    let length = |recording: &RecordingCandidate| counted_length(recording, median);
    let keys: Vec<&str> = works.iter().map(|work| work.info.key.as_str()).collect();
    let weights: Vec<f64> = works
        .iter()
        .map(|work| {
            let longest = work.recordings.iter().map(length).fold(1.0, f64::max);
            weight(&work.paths) * longest
        })
        .collect();
    let pos = pick_index(&keys, &weights, last, rng)?;

    let recordings = &works[pos].recordings;
    let mut chosen: Vec<usize> = (0..recordings.len()).collect();
    if let Some(favorites) = favorites {
        let favorite = |i: &usize| {
            let recording = &recordings[*i];
            recording.paths.first().is_some_and(|first| {
                favorites.recordings.contains(&FavoriteRecording {
                    work_key: recording.work_key.clone(),
                    album_id: recording.album_id.clone(),
                    uri: uri_of(first),
                })
            })
        };
        let marked = |i: &usize| favorites.works.contains(&recordings[*i].work_key);
        for preferred in [&favorite as &dyn Fn(&usize) -> bool, &marked] {
            let kept: Vec<usize> = chosen.iter().copied().filter(preferred).collect();
            if !kept.is_empty() {
                chosen = kept;
                break;
            }
        }
    }
    let weights: Vec<f64> = chosen
        .iter()
        .map(|&i| weight(&recordings[i].paths) * length(&recordings[i]))
        .collect();
    let recording = shuffle::weighted_pick(&weights, rng)?;
    Some((pos, chosen[recording]))
}

// The median of the lengths of the recordings that are known, which those
// whose length isn't known count as
fn median_length(works: &[WorkCandidate]) -> Option<u64> {
    library::median_length(
        works
            .iter()
            .flat_map(|work| &work.recordings)
            .filter_map(|recording| recording.length),
    )
}

// The length a recording is weighed by, in seconds: its own, or else the
// `median` of those known, as a weight of 0 would never be picked; when no
// length is known, they all count the same
fn counted_length(recording: &RecordingCandidate, median: Option<u64>) -> f64 {
    median.map_or(1.0, |median| {
        recording.length.unwrap_or(median).max(1) as f64
    })
}

// The weight of some tracks, by what was heard of them, see
// `shuffle::weight`
fn heard_weight(uris: &[String], stats: &HashMap<String, TrackStats>, now: i64) -> f64 {
    shuffle::weight(uris.iter().filter_map(|uri| stats.get(uri).copied()), now)
}

// The position of one of the candidates, picked at random by their
// weights, leaving out the one picked `last`, by its id, unless it's the
// only one
fn pick_index(
    ids: &[impl AsRef<str>],
    weights: &[f64],
    last: Option<&str>,
    rng: &mut impl rand::Rng,
) -> Option<usize> {
    let allowed: Vec<usize> = (0..ids.len())
        .filter(|&i| ids.len() == 1 || Some(ids[i].as_ref()) != last)
        .collect();
    let weights: Vec<f64> = allowed.iter().map(|&i| weights[i]).collect();
    shuffle::weighted_pick(&weights, rng).map(|pos| allowed[pos])
}

// The URI of the file at a path, as the play stats know it
fn uri_of(path: &Path) -> String {
    gio::File::for_path(path).uri().to_string()
}

// The URIs of the files at the paths
fn uris_of(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|path| uri_of(path)).collect()
}

#[cfg(test)]
mod tests {
    use rand::{SeedableRng, rngs::StdRng};

    use super::*;
    use crate::library::WorkInfo;

    const NOW: i64 = 1_800_000_000;

    fn recording(album: &str, work_key: &str) -> RecordingCandidate {
        RecordingCandidate {
            album_id: album.to_string(),
            work_key: work_key.to_string(),
            paths: vec![PathBuf::from(format!("/m/{album}/01.flac"))],
            length: Some(600),
            single_movement: false,
            arrangement: None,
        }
    }

    fn lasting(length: Option<u64>, recording: RecordingCandidate) -> RecordingCandidate {
        RecordingCandidate {
            length,
            ..recording
        }
    }

    // How often each recording of each work is picked out of 2,000
    fn picks(works: &[WorkCandidate], seed: u64) -> HashMap<(usize, usize), u32> {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut picks = HashMap::new();
        for _ in 0..2000 {
            let pick = choose_work(works, &HashMap::new(), None, None, NOW, &mut rng).unwrap();
            *picks.entry(pick).or_default() += 1;
        }
        picks
    }

    fn work(key: &str, recordings: Vec<RecordingCandidate>) -> WorkCandidate {
        WorkCandidate {
            paths: recordings
                .iter()
                .flat_map(|recording| recording.paths.clone())
                .collect(),
            info: WorkInfo {
                key: key.to_string(),
                name: key.to_string(),
                title: None,
                collection: None,
                arrangement: None,
                arrangements: Vec::new(),
                composers: Vec::new(),
                recordings: u32::try_from(recordings.len()).unwrap(),
                favorite: false,
            },
            recordings,
        }
    }

    #[test]
    fn smart_playlists_are_found_by_their_names() {
        for kind in SmartPlaylist::ALL {
            assert_eq!(SmartPlaylist::named(kind.name()), Some(kind));
        }
        assert_eq!(SmartPlaylist::named("favorites"), None);
    }

    // As `Query::to_text()` prints them, as Examples in the editor has two
    #[test]
    fn the_rules_of_the_smart_playlists_are_rules_as_they_are_saved() {
        for kind in SmartPlaylist::ALL {
            let rule = kind.rule();
            let query = Query::parse(rule, Mode::Rule);
            assert_eq!(rule_files::problem_of(&query), None, "{rule}");
            assert_eq!(query.to_text(), rule);
        }
    }

    #[test]
    fn nothing_to_pick_picks_nothing() {
        let mut rng = StdRng::seed_from_u64(1);
        assert_eq!(pick_index(&[] as &[&str], &[], None, &mut rng), None);
        assert_eq!(
            choose_work(&[], &HashMap::new(), None, None, NOW, &mut rng),
            None
        );
    }

    #[test]
    fn the_last_pick_is_left_out_unless_it_is_the_only_one() {
        let mut rng = StdRng::seed_from_u64(2);
        for _ in 0..100 {
            let pick = pick_index(&["a", "b", "c"], &[1.0; 3], Some("b"), &mut rng);
            assert_ne!(pick, Some(1));
        }
        assert_eq!(pick_index(&["a"], &[1.0], Some("a"), &mut rng), Some(0));

        let works = [
            work("w", vec![recording("a", "w")]),
            work("v", vec![recording("b", "v")]),
        ];
        for _ in 0..100 {
            let pick = choose_work(&works, &HashMap::new(), None, Some("w"), NOW, &mut rng);
            assert_eq!(pick, Some((1, 0)));
        }
    }

    #[test]
    fn with_the_heart_a_favorite_recording_comes_first() {
        // A work with two recordings of its own and one of an arrangement
        // listed under it
        let works = [work(
            "w",
            vec![
                recording("a", "w"),
                recording("b", "arr"),
                recording("c", "w"),
            ],
        )];
        let favorites = |recordings: &[&RecordingCandidate], works: &[&str]| Favorites {
            recordings: recordings
                .iter()
                .map(|recording| FavoriteRecording {
                    work_key: recording.work_key.clone(),
                    album_id: recording.album_id.clone(),
                    uri: uri_of(&recording.paths[0]),
                })
                .collect(),
            works: works.iter().map(ToString::to_string).collect(),
        };
        let picks = |favorites: Option<&Favorites>| {
            let mut rng = StdRng::seed_from_u64(3);
            (0..200)
                .map(|_| {
                    choose_work(&works, &HashMap::new(), favorites, None, NOW, &mut rng)
                        .unwrap()
                        .1
                })
                .collect::<HashSet<usize>>()
        };

        // Without the heart, any of them
        assert_eq!(picks(None), HashSet::from([0, 1, 2]));
        // The favorite recording, whatever else is marked
        let own = &works[0].recordings;
        assert_eq!(
            picks(Some(&favorites(&[&own[2]], &["w", "arr"]))),
            HashSet::from([2])
        );
        // Without one, the recordings of the work marked: the arrangement,
        // which made the work it's listed under a favorite
        assert_eq!(picks(Some(&favorites(&[], &["arr"]))), HashSet::from([1]));
        // or the work itself
        assert_eq!(picks(Some(&favorites(&[], &["w"]))), HashSet::from([0, 2]));
    }

    #[test]
    fn a_long_work_is_more_likely_than_a_short_one() {
        // 40 minutes and 4 minutes
        let works = [
            work(
                "symphony",
                vec![lasting(Some(2400), recording("a", "symphony"))],
            ),
            work("song", vec![lasting(Some(240), recording("b", "song"))]),
        ];
        let symphony = f64::from(picks(&works, 4)[&(0, 0)]) / 2000.0;
        assert!((0.88..0.94).contains(&symphony), "{symphony}");

        // An hour, and a five-minute excerpt of the same work
        let works = [work(
            "opera",
            vec![
                lasting(Some(3600), recording("a", "opera")),
                lasting(Some(300), recording("b", "opera")),
            ],
        )];
        let whole = f64::from(picks(&works, 5)[&(0, 0)]) / 2000.0;
        assert!((0.89..0.95).contains(&whole), "{whole}");
    }

    #[test]
    fn a_length_that_is_not_known_counts_as_the_median() {
        let works = [
            work("a", vec![lasting(Some(100), recording("a", "a"))]),
            work("b", vec![lasting(Some(300), recording("b", "b"))]),
            work("c", vec![lasting(Some(500), recording("c", "c"))]),
            work("d", vec![lasting(None, recording("d", "d"))]),
        ];
        let median = median_length(&works);
        assert_eq!(median, Some(300));
        let unknown = &works[3].recordings[0];
        assert!((counted_length(unknown, median) - 300.0).abs() < f64::EPSILON);

        // With no length known at all, they count the same
        let works = [
            work("a", vec![lasting(None, recording("a", "a"))]),
            work("b", vec![lasting(None, recording("b", "b"))]),
        ];
        let median = median_length(&works);
        assert_eq!(median, None);
        let counted = counted_length(&works[0].recordings[0], median);
        assert!((counted - 1.0).abs() < f64::EPSILON);
        let picks = picks(&works, 6);
        let a = f64::from(picks[&(0, 0)]) / 2000.0;
        assert!((0.45..0.55).contains(&a), "{a}");
    }

    #[test]
    fn the_toast_says_what_of_a_work_plays() {
        use crate::audio::Arrangement;

        let whole = recording("a", "w");
        assert_eq!(Part::of(&whole), None);
        let aria = RecordingCandidate {
            single_movement: true,
            ..recording("b", "w")
        };
        assert_eq!(Part::of(&aria), Some(Part::Movement));
        let arrangement = Arrangement {
            of: "The work".to_string(),
            of_id: Some("w".to_string()),
            label: Some("for piano, Busoni".to_string()),
        };
        let busoni = RecordingCandidate {
            arrangement: Some(arrangement.clone()),
            ..recording("c", "busoni")
        };
        assert_eq!(
            Part::of(&busoni),
            Some(Part::Arrangement("for piano, Busoni".to_string()))
        );
        // A single movement of an arrangement is still only part of the
        // work
        let movement = RecordingCandidate {
            single_movement: true,
            arrangement: Some(arrangement),
            ..recording("d", "busoni")
        };
        assert_eq!(Part::of(&movement), Some(Part::Movement));
    }
}
