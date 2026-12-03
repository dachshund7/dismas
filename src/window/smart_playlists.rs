// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

use adw::prelude::*;

use super::*;
use crate::{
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
        if query.rule_needs().any_plays() {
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

    // Open as a Search, in a smart playlist's menu: the album pages search
    // for the terms of its rule, the page that plays what its `by:` takes:
    // the Albums page whole albums, with the Tracks toggle on, the tracks
    // matched, alone or by album, and the Works page the recordings of
    // works, or the Albums page with the toggle on when the library has no
    // works. The rule's order and limit aren't searched for, as the grid
    // has its own order, so a rule with a limit can show more than it plays
    pub(super) fn search_user_smart_playlist(&self, name: &str) {
        let Some(query) = rule_files::load_query(name) else {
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

    // Saves the tracks a smart playlist made by the user picks now as a
    // playlist, where the user picks, as Export… does a playlist's. They're
    // picked first, so that a rule that finds nothing says so, rather than
    // asking where to save nothing
    pub(super) async fn export_user_smart_playlist(&self, name: &str) {
        let picked = self.user_smart_playlist_files(name).await;
        if let Some(picked) = self.ok_or_toast(picked) {
            let files = picked.files;
            self.export_tracks(name, move || Ok(files)).await;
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
        let kept = match self.playlists().delete_smart(name) {
            Ok(kept) => kept,
            Err(e) => {
                log::warn!("Unable to move the smart playlist '{name}' to the trash: {e}");
                self.add_toast(i18n("Unable to delete the smart playlist"));
                return;
            }
        };
        self.shown_playlist_deleted(name, playlists::Kind::SmartPlaylist);
        if kept {
            self.kept_copy_deleted(name);
        }
        self.update_user_smart_playlists();
        self.followed_rules_changed();
    }

    // A smart playlist's rule changed or went: the queue and the saved
    // playlists no longer take in the new tracks of a rule that's another
    // now, or gone
    fn followed_rules_changed(&self) {
        self.check_following();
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
            let renamed = match self.playlists().rename_smart(old_name, &name) {
                Ok(renamed) => renamed,
                // Another smart playlist took the name after it was checked,
                // which the name's field now says
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    dialog.name_taken();
                    return;
                }
                Err(e) => {
                    log::warn!("Unable to rename the smart playlist '{old_name}': {e}");
                    dialog.toast(&i18n("Unable to rename the smart playlist"));
                    return;
                }
            };
            dialog.renamed(&name);
            self.forget_copies(renamed.left_copies);
            self.shown_renamed(old_name, &name, playlists::Kind::SmartPlaylist);
            self.following_renamed(old_name, &name, renamed.queue_following.as_ref());
            self.kept_copy_renamed(old_name, &name, renamed.kept);
        }
        if let Some(rule) = &rule {
            let written = match old_name {
                Some(_) => rule_files::save(&name, rule),
                None => (self.playlists().create_smart(&name, rule))
                    .map(|left_copies| self.forget_copies(left_copies)),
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
                self.followed_rules_changed();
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
    // from now on counts. Its stats are read again either way, as the
    // history can be gone from plays.db when a copy of it couldn't be
    // removed, see `play_stats::clear_history()`, which the toast tells,
    // as the history is still on the disk
    fn clear_play_history(&self) -> String {
        self.player().forget_listen();
        let cleared = play_stats::clear_history();
        self.player().current_track_stats_changed();
        match cleared {
            Ok(()) => i18n("Play history cleared"),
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
