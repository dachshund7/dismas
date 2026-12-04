// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// One playlist is selected at all times: its tracks are in the queue of
// the player, which plays them, and tracks are added to it. It's either
// the queue, saved in the cache, or one of the saved playlists

use std::borrow::Cow;

use adw::prelude::*;

use super::*;
use crate::{cue_sheet, play_stats, tag_date::DateKind};

impl Window {
    pub(super) fn setup_playlists(&self) {
        // The file of the selected playlist could have been deleted since
        let selected = self.selected_playlist();
        if !selected.is_empty() && !playlists::exists(&selected) {
            self.set_selected_playlist("");
        }
        // Or any other, e.g. outside the app, leaving what's kept of it
        // behind; when they can't be listed, tidying up waits for the next
        // start
        match self.playlists().retain() {
            Ok(left_copies) => self.forget_copies(left_copies),
            Err(e) => log::warn!("Unable to list the playlists: {e}"),
        }
        match self.playlists().retain_smart() {
            Ok(left_copies) => self.forget_copies(left_copies),
            Err(e) => log::warn!("Unable to list the smart playlists: {e}"),
        }
        self.update_playlist_labels();
        self.update_playlists_menu();
    }

    // The name of the selected playlist, empty for the queue
    pub(super) fn selected_playlist(&self) -> String {
        self.playlists().selected()
    }

    // Only changes which playlist the tracks of the queue are saved to
    pub(super) fn set_selected_playlist(&self, name: &str) {
        self.playlists().select(name);
        self.selected_playlist_changed();
    }

    fn selected_playlist_changed(&self) {
        self.update_playlist_labels();
        self.update_playlists_menu();
        if self.playlists_visible() {
            self.update_playlists_page();
        }
        self.sync_queue_shuffled();
        // Add New Tracks goes by where the queue's tracks are
        self.show_following();
    }

    pub(super) fn update_playlists_page(&self) {
        self.imp().playlists_page.set_playlists(
            &playlists::names(),
            &self.selected_playlist(),
            &crate::kept_copies::kept_playlists(&self.imp().settings),
        );
    }

    // The menu of the playlist pane's title, to switch playlists without
    // going through the Playlists page; it's rebuilt whenever they change,
    // even while the page is hidden
    pub(super) fn update_playlists_menu(&self) {
        let selected = self.selected_playlist();
        if let Some(action) = self
            .lookup_action("selected-playlist")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_state(&selected.to_variant());
        }

        let playlists = gio::Menu::new();
        let queue = gio::MenuItem::new(Some(&i18n("Queue")), None);
        queue.set_action_and_target_value(Some("win.selected-playlist"), Some(&"".to_variant()));
        playlists.append_item(&queue);
        for name in playlists::names() {
            // Shortened like where tracks are dropped
            let label = utils::playlist_menu_label(&name);
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(
                Some("win.selected-playlist"),
                Some(&name.to_variant()),
            );
            playlists.append_item(&item);
        }

        let manage = gio::Menu::new();
        let item = gio::MenuItem::new(Some(&i18n("_Manage Playlists…")), None);
        item.set_action_and_target_value(Some("win.page"), Some(&"playlists".to_variant()));
        manage.append_item(&item);

        let imp = self.imp();
        let menu = gio::Menu::new();
        menu.append_section(None, &playlists);
        // Stop Adding New Tracks, while the selected playlist follows a
        // smart playlist, see `show_title_stop()`
        menu.append_section(None, &imp.title_stop_section);
        menu.append_section(None, &manage);
        imp.playlist_view.set_playlists_menu(menu.upcast_ref());

        // The other playlists the Add buttons can add to
        imp.album_tracks.set_add_menu(
            self.add_button_menu("album-tracks", self.shown_playlist().as_deref())
                .upcast_ref(),
        );
        imp.library_view
            .set_add_menu(self.add_button_menu("albums", None).upcast_ref());
    }

    // The label of the buttons that add tracks to the selected playlist
    pub(super) fn add_to_playlist_label(&self) -> String {
        super::adding::add_to_label(&self.selected_playlist())
    }

    fn update_playlist_labels(&self) {
        let imp = self.imp();
        let name = self.selected_playlist();
        imp.playlist_view.set_title(&playlist_title(&name));

        let add_label = self.add_to_playlist_label();
        imp.album_tracks.set_add_label(&add_label);
        imp.library_view.set_add_label(&add_label);

        // The tooltips and the drop target name the list they're about
        let (close, back, drop) = if name.is_empty() {
            (
                i18n("Close the Queue"),
                i18n("Back to the Queue"),
                i18n("Drop tracks to add them to the queue"),
            )
        } else {
            let args = [("playlist", name.as_str())];
            // The tooltips show the whole name, like those of the buttons
            // that add tracks, but it would fill the window when dropping
            let short_name = utils::short_playlist_name(&name);
            (
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a playlist
                i18n_k("Close {playlist}", &args),
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a playlist
                i18n_k("Back to {playlist}", &args),
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a playlist
                i18n_k(
                    "Drop tracks to add them to {playlist}",
                    &[("playlist", short_name.as_str())],
                ),
            )
        };
        imp.playlist_view
            .back_button()
            .set_tooltip_text(Some(&close));
        imp.album_tracks.set_back_tooltip(&back);
        imp.drag_overlay.set_title(drop);
    }

    // Saves the tracks of the queue to the selected playlist. For the queue,
    // which of them its smart playlists put in goes first, so that a crash
    // in between can't leave tracks it added unmarked for good, as they
    // don't come in again; marks removed since go, see `Track::picked_by`
    pub(super) fn store_queue(&self) {
        let name = self.selected_playlist();
        let (files, picks) = self.queue_to_save(&name);
        if self.playlists().save_queue(&name, &files, picks.as_deref()) {
            self.playlist_saved(&name);
        }
    }

    // The same once tracks of the queue moved, by the URIs they had, see
    // `PlaylistStore::relocate_loaded()`
    pub(super) fn store_relocated_queue(
        &self,
        moved: &std::collections::HashMap<String, gio::File>,
    ) {
        let name = self.selected_playlist();
        let (files, picks) = self.queue_to_save(&name);
        let store = self.playlists();
        if store.relocate_loaded(&name, moved, &files, picks.as_deref()) {
            self.playlist_saved(&name);
        }
    }

    // The queue's files, and for the queue, which of them its smart
    // playlists put in
    fn queue_to_save(&self, name: &str) -> (Vec<gio::File>, Option<Vec<playlists::Pick>>) {
        let picks = name.is_empty().then(|| self.queue_picks());
        (self.player().queue().files(), picks)
    }

    // Keeps which of the tracks of the queue, while it's selected, the
    // smart playlists put in, and the name of each, in the queue's order
    pub(super) fn save_queue_picks(&self) {
        self.playlists().save_picks(&self.queue_picks());
    }

    fn queue_picks(&self) -> Vec<playlists::Pick> {
        self.player()
            .queue()
            .tracks()
            .iter()
            .filter(|track| track.is_picked())
            .map(|track| playlists::Pick {
                by: track.picked_by(),
                file: track.file(),
            })
            .collect()
    }

    // Whether the tracks of the selected playlist, `name`, can be put in
    // another order: not while tracks are read, as the queue doesn't have
    // them all yet, nor once a saved playlist is deleted, which can still
    // be playing
    pub(super) fn can_reorder(&self, name: &str) -> bool {
        self.imp().loads.get() == 0 && (name.is_empty() || playlists::exists(name))
    }

    // The shuffle button shows whether the selected playlist was shuffled,
    // and keeps the order it had before; it's on, to put it back, even
    // when there's a single track left
    pub(super) fn sync_queue_shuffled(&self) {
        let shuffled = self.playlists().is_shuffled(&self.selected_playlist());
        if shuffled != self.imp().queue_shuffled.replace(shuffled) {
            self.notify_queue_shuffled();
        }
        self.update_queue_actions();
    }

    // Shuffles the tracks of the selected playlist, keeping the order they
    // had to put it back. The order goes by the play stats, which are read
    // right away: it's a quick read, and the order is saved here as well.
    // The track playing, or paused partway, e.g. where the last session
    // stopped, comes first, to go on from there; otherwise the first of the
    // shuffled tracks is ready to play
    pub(super) fn shuffle_queue(&self) {
        let player = self.player();
        let queue = player.queue();
        let name = self.selected_playlist();
        if queue.is_empty() || !self.can_reorder(&name) {
            return;
        }

        // Kept before the shuffled order is saved, so that a crash in
        // between can't lose it
        if let Err(e) = self.playlists().save_unshuffled(&name, &queue.files()) {
            log::warn!("Unable to keep the order of the playlist '{name}': {e}");
            return;
        }

        let state = player.state();
        let keep = queue
            .current()
            .filter(|_| state.playing() || state.position() > 0);
        let uris: Vec<String> = queue.files().iter().map(|f| f.uri().to_string()).collect();
        let stats = play_stats::track_stats(&uris);
        queue.shuffle(keep.as_ref(), &stats, play_stats::now(), &mut rand::rng());
        if keep.is_none() {
            player.skip_to_first();
        }
        self.store_queue();
    }

    // Puts the tracks of the selected playlist back in the order they had
    // before they were shuffled; the tracks added since go at the end. The
    // current track stays, and playback goes on from it
    pub(super) fn unshuffle_queue(&self) {
        let player = self.player();
        let name = self.selected_playlist();
        if self.imp().loads.get() > 0 {
            return;
        }

        match self.playlists().unshuffled(&name) {
            Some(files) => {
                let uris: Vec<String> = files.iter().map(|f| f.uri().to_string()).collect();
                player.queue().unshuffle(&uris);
                self.store_queue();
            }
            // There but unreadable: it's kept, and the shuffle button stays
            // on, see `sync_queue_shuffled()`, as it couldn't be made again
            None if self.playlists().is_shuffled(&name) => {
                self.add_toast(i18n("Unable to read the order from before shuffling"));
                return;
            }
            None => {}
        }
        // Only once the order is saved, so that a crash in between can't
        // lose it
        self.playlists().drop_unshuffled(&name);
    }

    // Sorts the tracks of the selected playlist once, see `Queue::sort()`,
    // and saves them; the toast's Undo puts back the order they had. A
    // shuffled playlist is no longer shuffled, and the order it had before
    // is dropped, which the Undo puts back too. As in a shuffle, the track
    // playing, or paused partway, goes on from where it is, and otherwise
    // the first of the sorted tracks is ready to play
    pub(super) fn sort_queue(&self, key: SortKey) {
        let player = self.player();
        let queue = player.queue();
        let name = self.selected_playlist();
        if queue.n_tracks() < 2 || !self.can_reorder(&name) {
            return;
        }

        let order = queue.tracks();
        let shuffled = self.playlists().is_shuffled(&name);
        let unshuffled = shuffled
            .then(|| self.playlists().unshuffled(&name))
            .flatten();
        if !queue.sort(key) && !shuffled {
            // Said at once, rather than after the toast of a sort before,
            // whose Undo comes back after it and still puts back its order
            let toast = utils::plain_toast(&if key == SortKey::Reverse {
                // A playlist that is a single work, whose movements stay in
                // their order
                i18n("The movements of a work stay in their order")
            } else {
                i18n("The tracks are already in that order")
            });
            toast.set_priority(adw::ToastPriority::High);
            self.imp().toast_overlay.add_toast(toast);
            return;
        }

        let state = player.state();
        let mut current = None;
        if !state.playing() && state.position() == 0 {
            let before = queue.current();
            player.skip_to_first();
            if let (Some(before), Some(picked)) = (before, queue.current())
                && before != picked
            {
                current = Some((before, picked));
            }
        }
        self.store_queue();
        // Only once the sorted order is saved, so that a crash in between
        // can't lose it
        if shuffled {
            self.playlists().drop_unshuffled(&name);
            self.sync_queue_shuffled();
        }
        // New tracks of the smart playlist the queue follows go at the end
        // of the order sorted, rather than mixed in
        let random_order = name.is_empty() && self.end_random_order();

        let undo = SortUndo {
            generation: queue.generation(),
            order,
            unshuffled,
            current,
            random_order,
        };
        let toast = self.add_undo_toast(sorted_message(key), move |win| win.undo_sort(&undo));
        self.imp().sort_toast.set(Some(&toast));
        self.show_queue_after_reorder();
    }

    // Puts back the order the tracks had before they were sorted; the
    // tracks added since go at the end, and those removed since stay out.
    // The track that was current comes back, unless one played since
    fn undo_sort(&self, undo: &SortUndo) {
        let player = self.player();
        let queue = player.queue();
        let name = self.selected_playlist();
        // Emptied since for other tracks, such as those of another playlist
        if undo.generation != queue.generation() || !self.can_reorder(&name) {
            return;
        }

        // Kept first, so that a crash in between can't lose it; not over
        // the order of a shuffle since
        if let Some(files) = &undo.unshuffled
            && !self.playlists().is_shuffled(&name)
            && let Err(e) = self.playlists().save_unshuffled(&name, files)
        {
            log::warn!("Unable to keep the order of the playlist '{name}': {e}");
        }
        queue.restore_tracks(&undo.order);

        let state = player.state();
        if let Some((before, picked)) = &undo.current
            && !state.playing()
            && state.position() == 0
            && queue.current().as_ref() == Some(picked)
            && let Some(pos) = queue.position(before)
            && queue.playable_track(pos).is_some()
        {
            player.skip_to(pos);
        }
        self.store_queue();
        self.sync_queue_shuffled();
        if undo.random_order {
            self.put_back_random_order();
        }
        self.show_queue_after_reorder();
    }

    // Playing tracks right away replaces those of the queue, rather than
    // those of a saved playlist
    pub(super) fn select_queue_to_play(&self) {
        if !self.selected_playlist().is_empty() {
            // Where the saved one was, to go back to it: the save at idle
            // would come after the switch
            self.save_resume_point();
            self.set_selected_playlist("");
        }
    }

    // What playing dropped tracks is about to replace: the queue, and the
    // playlist that was selected, to put them back. The queue is taken
    // from its file, which also has the tracks that couldn't be read, or
    // from the player if it's unreadable
    pub(super) fn replaced_queue(&self) -> ReplacedQueue {
        self.save_resume_point();
        let selected = self.selected_playlist();
        let queue = self
            .playlists()
            .replaced_queue(|| selected.is_empty().then(|| self.player().queue().files()));
        ReplacedQueue {
            toast: glib::WeakRef::new(),
            loses: true,
            selected,
            queue,
            following: self.following(),
        }
    }

    // Puts back the queue and the playlist that dropped tracks replaced,
    // paused where it was
    pub(super) fn undo_replace(&self, replaced: &ReplacedQueue) {
        let imp = self.imp();
        // Like the actions on playlists, while tracks are read
        if imp.loads.get() > 0 {
            return;
        }

        // Its tracks are read before anything changes. It could have been
        // deleted while the toast was up, or be unreadable, and the queue
        // takes its place, from the tracks put back in the queue's file
        // rather than read from it again: one emptied and left selected
        // would be saved over it with the next tracks added
        let queue = || replaced.queue.files.clone();
        let (selected, files) = match replaced.selected.as_str() {
            "" => ("", queue()),
            name if !playlists::exists(name) => ("", queue()),
            name => {
                if let Some(files) = playlists::load(name) {
                    (name, files)
                } else {
                    self.add_toast(i18n("Unable to open the playlist"));
                    ("", queue())
                }
            }
        };

        // The dropped tracks stop first: points are saved from the current
        // track, at idle and when switching, and theirs would take the
        // place of the one put back. The pane stays meanwhile
        self.save_resume_point();
        imp.pending_playlist.replace(Some(selected.to_string()));
        self.player().clear_queue();

        // What the dropped tracks followed ends, and their marks go, before
        // the queue's are put back with its file, see
        // `PlaylistStore::put_back_queue()`
        self.stop_following();
        self.playlists().put_back_queue(&replaced.queue);
        // Then what it followed, which takes in what came while the toast
        // was up, once the queue is loaded again, or into its file. The
        // load marks the tracks it put in again, unless it stopped as it
        // was put back, as when its rule changed meanwhile
        self.put_back_following(replaced.following.as_ref());
        self.load_playlist_files(selected, files, false, None);
    }

    // Puts the tracks of the playlist in the queue; the tracks of the
    // previous one were saved with each change. They keep playing while
    // the new ones load, which can take a while, rather than leaving
    // nothing to show in the meantime. Once no other tracks are read, see
    // `after_loads()`
    pub(super) fn select_playlist(&self, name: &str) {
        self.switch_to_playlist(name, false, None);
    }

    // The same, and then plays it from where it was, or from `start`, as
    // Play does on the tracks of a playlist that isn't selected; the
    // selected one just plays, or goes on from `start`
    pub(super) fn play_playlist(&self, name: &str, start: Option<ResumePoint>) {
        self.switch_to_playlist(name, true, start);
    }

    fn switch_to_playlist(&self, name: &str, play: bool, start: Option<ResumePoint>) {
        self.request_play();
        let name = name.to_string();
        self.after_loads(move |win| {
            if name != win.selected_playlist() {
                win.load_playlist(&name, play, start);
            } else if play {
                let player = win.player();
                // As when it's loaded, a track whose file isn't there can't
                // play, so it goes on from the next one that can
                if let Some(start) = start {
                    let queue = player.queue();
                    let uris: Vec<String> = queue.tracks().iter().map(Track::uri).collect();
                    if let Some(pos) = start
                        .find_track(&uris)
                        .and_then(|pos| queue.playable_from(pos))
                    {
                        player.skip_to(pos);
                    }
                }
                player.play();
            }
        });
    }

    // Even the selected one, to read its tracks again. It goes on from
    // `start`, if any, rather than from where it was
    fn load_playlist(&self, name: &str, play: bool, start: Option<ResumePoint>) {
        let Some(files) = playlists::load(name) else {
            self.end_pending_playlist();
            self.add_toast(i18n("Unable to open the playlist"));
            return;
        };
        self.load_playlist_files(name, files, play, start);
    }

    // The same with its tracks, `files`, read already
    fn load_playlist_files(
        &self,
        name: &str,
        files: Vec<gio::File>,
        play: bool,
        start: Option<ResumePoint>,
    ) {
        // The tracks of an album could be showing in its place
        self.show_playlist_view();

        if files.is_empty() {
            self.replace_selected_playlist(name);
            self.end_pending_playlist();
            // The new tracks that an empty queue in a shuffled order left
            // waiting while it wasn't selected, as the end of a load takes
            // them in, see `start_load()`
            if name.is_empty() {
                self.take_arrivals();
            }
        } else {
            self.imp().pending_playlist.replace(Some(name.to_string()));
            let resume = start.or_else(|| self.playlists().resume_point(name));
            self.queue_playlist_tracks(files, name, play, resume);
        }
    }

    // After undoing a drop, the pane stayed while the queue was emptied,
    // waiting for the tracks
    fn end_pending_playlist(&self) {
        if self.imp().pending_playlist.take().is_some() {
            self.update_library_for_queue();
        }
    }

    // Stops playing the selected playlist, and empties the queue for the
    // tracks of the new one; with none, the album grid takes the place of
    // the player, to add tracks
    pub(super) fn replace_selected_playlist(&self, name: &str) {
        // Where the previous one was, to go back to it: the save at idle
        // would come after the switch. Its tracks played until now, while
        // those of the new one were read
        self.save_resume_point();
        self.player().clear_queue();
        self.set_selected_playlist(name);
        // The tracks of the new one aren't what was searched for
        self.close_queue_search();
    }

    pub(super) fn show_new_playlist_dialog(&self) {
        self.show_playlist_name_dialog(
            &i18n("New Playlist"),
            &i18n("C_reate"),
            "",
            Self::create_playlist,
        );
    }

    pub(super) fn show_save_queue_dialog(&self) {
        self.show_playlist_name_dialog(
            &i18n("Save the Queue as a Playlist"),
            &i18n("_Save"),
            "",
            Self::save_queue_as_playlist,
        );
    }

    // Renaming and deleting wait for the tracks being read, as Save Queue
    // as Playlist does: a playlist can be switched to while the dialog is
    // up, from the command line or over D-Bus, and would be selected by a
    // name that's gone once it's read
    pub(super) fn show_rename_playlist_dialog(&self, name: &str) {
        let old_name = name.to_string();
        self.show_playlist_name_dialog(
            &i18n("Rename Playlist"),
            &i18n("_Rename"),
            name,
            move |win, new_name| {
                let (name, new_name) = (old_name.clone(), new_name.to_string());
                win.after_loads(move |win| win.rename_playlist(&name, &new_name));
            },
        );
    }

    // Asks for the name of a playlist, starting from `name`, and passes it
    // to `done` without the surrounding spaces
    pub(super) fn show_playlist_name_dialog(
        &self,
        heading: &str,
        response_label: &str,
        name: &str,
        done: impl Fn(&Self, &str) + 'static,
    ) {
        let entry = gtk::Entry::builder()
            .activates_default(true)
            .placeholder_text(i18n("Name"))
            .text(name)
            .build();
        // Screen readers are only given the placeholder while the entry is
        // empty, as a hint
        entry.update_property(&[gtk::accessible::Property::Label(&i18n("Name"))]);
        utils::keep_field_across_breakpoints(&entry);
        let error_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["caption", "error"])
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&entry);
        content.append(&error_label);

        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .extra_child(&content)
            .close_response("cancel")
            .default_response("ok")
            .build();
        dialog.add_responses(&[("cancel", &i18n("_Cancel")), ("ok", response_label)]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("ok", false);

        let name = name.to_string();
        entry.connect_changed(clone!(
            #[weak]
            dialog,
            #[weak]
            error_label,
            move |entry| {
                let text = entry.text();
                // Keeping the name is nothing to do, rather than an error
                let unchanged = !name.is_empty() && text.trim() == name;
                let result = playlists::check_name(&text);
                dialog.set_response_enabled("ok", !unchanged && result.is_ok());

                let message = match result {
                    Err(error) if !unchanged => error.message().unwrap_or_default(),
                    _ => String::new(),
                };
                error_label.set_label(&message);
                error_label.set_visible(!message.is_empty());
            }
        ));

        dialog.connect_response(
            Some("ok"),
            clone!(
                #[weak(rename_to = win)]
                self,
                #[weak]
                entry,
                move |_, _| done(&win, entry.text().trim())
            ),
        );

        dialog.present(Some(self));
        dialog.set_focus(Some(&entry));
        entry.select_region(0, -1);
    }

    // Makes a playlist of the tracks, see `PlaylistStore::create()`
    pub(super) fn make_playlist(&self, name: &str, files: &[gio::File]) -> std::io::Result<()> {
        let created = self.playlists().create(name, files)?;
        self.forget_copies(created.left_copies);
        if created.following {
            self.show_following();
        }
        Ok(())
    }

    // Creates an empty playlist, and selects it to add tracks to it
    fn create_playlist(&self, name: &str) {
        match self.make_playlist(name, &[]) {
            Ok(()) => {
                self.set_playlists_visible(false);
                self.select_playlist(name);
            }
            Err(e) => {
                log::warn!("Unable to create the playlist '{name}': {e}");
                self.add_toast(naming_error(&e, i18n("Unable to create the playlist")));
            }
        }
    }

    // Makes a playlist with the tracks of the queue, in their order; it
    // isn't selected, so that what's playing goes on, and the
    // queue can be cleared without emptying it. The toast can show it.
    // Once no tracks are read, as the queue doesn't have them all until then
    fn save_queue_as_playlist(&self, name: &str) {
        let name = name.to_string();
        self.after_loads(move |win| {
            // The queue in the player, while it's selected, or as last saved
            let files = if win.selected_playlist().is_empty() {
                Some(win.player().queue().files())
            } else {
                playlists::load("")
            };
            // Where the queue is, which the playlist goes on from
            win.save_resume_point();
            let result = files
                .ok_or_else(|| std::io::Error::other("Unable to read the queue"))
                .and_then(|files| win.playlists().save_queue_as(&name, &files));
            match result {
                Ok(left_copies) => {
                    win.forget_copies(left_copies);
                    // It can take in the new tracks of the smart playlist
                    // the queue follows
                    win.show_following();
                    win.update_playlists_page();
                    win.update_playlists_menu();
                    // Translators: `{playlist}` must be left unmodified; it
                    // is expanded to the name of a playlist
                    let message = i18n_k("Saved as “{playlist}”", &[("playlist", &name)]);
                    // Its tracks show in the pane, so that what plays goes on
                    win.add_toast_with_button(message, i18n("Show"), move |win| {
                        win.show_playlist_preview(&name);
                    });
                }
                Err(e) => {
                    log::warn!("Unable to save the queue as '{name}': {e}");
                    win.add_toast(naming_error(&e, i18n("Unable to save the playlist")));
                }
            }
        });
    }

    // The tracks in the queue stay as they are, even when the playlist is
    // the selected one, which keeps playing
    fn rename_playlist(&self, name: &str, new_name: &str) {
        let renamed = match self.playlists().rename(name, new_name) {
            Ok(renamed) => renamed,
            Err(e) => {
                log::warn!("Unable to rename the playlist '{name}': {e}");
                self.add_toast(naming_error(&e, i18n("Unable to rename the playlist")));
                return;
            }
        };
        self.forget_copies(renamed.left_copies);
        self.kept_copy_renamed(name, new_name, renamed.kept);
        // Before the rows are made again, which go by what's shown then
        self.show_following();
        self.shown_renamed(name, new_name, playlists::Kind::Playlist);
        self.imp().playlists_page.playlist_renamed(name, new_name);

        if renamed.selected {
            self.selected_playlist_changed();
        } else {
            self.update_playlists_page();
            self.update_playlists_menu();
        }
    }

    pub(super) fn show_delete_playlist_dialog(&self, name: &str) {
        let body = i18n("The playlist is moved to the trash. Its tracks stay where they are.");
        let deleted = name.to_string();
        self.show_delete_dialog(name, &body, move |win| {
            let deleted = deleted.clone();
            win.after_loads(move |win| win.delete_playlist(&deleted));
        });
    }

    // Asks before a playlist or a smart playlist is moved to the trash,
    // which `delete` does. The dialog closes before it responds, so the
    // focus is back where it was by then
    pub(super) fn show_delete_dialog(
        &self,
        name: &str,
        body: &str,
        delete: impl Fn(&Self) + 'static,
    ) {
        let dialog = adw::AlertDialog::builder()
            // Translators: `{playlist}` must be left unmodified; it is
            // expanded to the name of a playlist
            .heading(i18n_k("Delete “{playlist}”?", &[("playlist", name)]))
            .body(body)
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", &i18n("_Cancel")), ("delete", &i18n("_Delete"))]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);

        dialog.connect_response(
            Some("delete"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| delete(&win)
            ),
        );

        dialog.present(Some(self));
    }

    // The queue takes the place of the selected playlist, when it's the
    // one deleted. The rows of the Playlists page are made again, at once,
    // or once the queue's tracks are read for the selected one, and the
    // focus goes from the row of the one deleted to the row in its place
    fn delete_playlist(&self, name: &str) {
        let deleted = match self.playlists().delete(name) {
            Ok(deleted) => deleted,
            Err(e) => {
                log::warn!("Unable to move the playlist '{name}' to the trash: {e}");
                self.add_toast(i18n("Unable to delete the playlist"));
                return;
            }
        };
        if deleted.kept {
            self.kept_copy_deleted(name);
        }
        if deleted.following.is_some() {
            self.show_following();
        }
        self.shown_playlist_deleted(name, playlists::Kind::Playlist);

        if deleted.selected {
            self.select_playlist("");
        } else {
            self.update_playlists_page();
        }
        // Even while the queue loads in its place
        self.update_playlists_menu();
    }

    // Makes a saved playlist of an M3U playlist, like one from another
    // player or device, keeping the tracks that are here; it isn't
    // selected, so that what's playing goes on
    pub(super) async fn import_playlist(&self) {
        let dialog = playlist_file_dialog(&i18n("Import a Playlist")).await;
        let Ok(file) = dialog.open_future(Some(self)).await else {
            // Cancelled
            return;
        };
        let Some(path) = file.path() else {
            self.add_toast(i18n("Unable to open the playlist"));
            return;
        };

        // Looking for the tracks blocks; those that aren't where it says
        // are looked for in the music folders too
        let music_folders = library::music_folder_paths();
        let read = gio::spawn_blocking(move || {
            let files = playlists::import_m3u(&path, &music_folders)?;
            let n_entries = files.len();
            let found: Vec<gio::File> = files
                .into_iter()
                .filter(|f| f.path().is_some_and(|p| cue_sheet::location_exists(&p)))
                .collect();
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            Some((stem, n_entries, found))
        })
        .await;
        let Ok(Some((stem, n_entries, found))) = read else {
            self.add_toast(i18n("Unable to open the playlist"));
            return;
        };
        if found.is_empty() {
            self.add_toast(i18n("None of the tracks of the playlist were found"));
            return;
        }

        let name = playlists::free_name(&stem);
        if let Err(e) = self.make_playlist(&name, &found) {
            log::warn!("Unable to import the playlist '{name}': {e}");
            self.add_toast(i18n("Unable to import the playlist"));
            return;
        }
        self.update_playlists_page();
        self.update_playlists_menu();

        let n_missing = (n_entries - found.len()) as u32;
        let message = if n_missing == 0 {
            // Translators: `{playlist}` must be left unmodified; it is
            // expanded to the name of a playlist
            i18n_k("Imported “{playlist}”", &[("playlist", &name)])
        } else {
            ni18n_k(
                // Translators: `{playlist}` and `{n}` must be left
                // unmodified; they are expanded to the name of a playlist,
                // and to the number of its tracks that weren't found
                "Imported “{playlist}”, without one track that wasn't found",
                "Imported “{playlist}”, without {n} tracks that weren't found",
                n_missing,
                &[("playlist", &name), ("n", &n_missing.to_string())],
            )
        };
        self.add_toast(message);
    }

    // Saves a playlist where the user picks, e.g. to copy it with the
    // music to a phone; the tracks in that folder have relative paths. Its
    // file is read once the place is picked, in another thread, as it can
    // be on a slow drive
    pub(super) async fn export_playlist(&self, name: &str) {
        let read = name.to_string();
        self.export_tracks(&playlist_title(name), move || {
            playlists::load(&read).ok_or_else(|| playlists::unreadable_error(&read))
        })
        .await;
    }

    // Saves tracks as a playlist where the user picks, named `title`: a
    // playlist's, or those a smart playlist picked. `files` gives them, in
    // the thread that writes them, or the error that kept them from being
    // read, which writes nothing: an empty playlist would take the place of
    // the copy the user picked
    pub(super) async fn export_tracks(
        &self,
        title: &str,
        files: impl FnOnce() -> Result<Vec<gio::File>, glib::Error> + Send + 'static,
    ) {
        let dialog = playlist_file_dialog(&i18n("Export the Playlist")).await;
        dialog.set_initial_name(Some(&format!("{title}.m3u8")));
        let Ok(file) = dialog.save_future(Some(self)).await else {
            // Cancelled
            return;
        };
        let Some(path) = file.path() else {
            self.add_toast(i18n("Unable to export the playlist"));
            return;
        };

        // Written in another thread, as it's often to a USB stick or a phone
        let export = {
            let path = path.clone();
            let options = playlists::ExportOptions::from_settings(&self.imp().settings);
            gio::spawn_blocking(move || playlists::export(&files()?, &path, &options)).await
        };
        let Ok(export) = export else {
            return;
        };
        let report = match export {
            Ok(report) => report,
            Err(e) => {
                log::warn!("Unable to export the playlist '{title}' to {path:?}: {e}");
                self.add_toast(i18n("Unable to export the playlist"));
                return;
            }
        };
        self.add_toast(match report.n_absolute {
            // Translators: `{playlist}` must be left unmodified; it is
            // expanded to the name of a playlist
            0 => i18n_k("Exported “{playlist}”", &[("playlist", title)]),
            n_absolute => ni18n_k(
                // Translators: `{playlist}` and `{n}` must be left
                // unmodified; they are expanded to the name of a playlist,
                // and to the number of its tracks outside the folder it was
                // exported to
                "Exported “{playlist}”; one track isn't in its folder, so other devices won't find it",
                "Exported “{playlist}”; {n} tracks aren't in its folder, so other devices won't find them",
                n_absolute as u32,
                &[("playlist", title), ("n", &n_absolute.to_string())],
            ),
        });
        if report.n_cue > 0 {
            self.add_toast(ni18n_k(
                // Translators: `{n}` must be left unmodified; it is
                // expanded to the number of tracks of an exported playlist
                // that are tracks of CUE sheets, which split one audio file
                // into tracks
                "Most other players will play the track of a CUE sheet as its whole file",
                "Most other players will play the {n} tracks of CUE sheets as their whole files",
                report.n_cue as u32,
                &[("n", &report.n_cue.to_string())],
            ));
        }
    }
}

// What the Undo of a sort puts back: the tracks in the order they had,
// the order they had before they were shuffled, if they were, and, if the
// sort made another track current, the one that was and the one it made;
// and whether the queue kept the random order of the smart playlist it
// follows, see `Following::random_order`
struct SortUndo {
    // The generation of the queue they were sorted in
    generation: u64,
    order: Vec<Track>,
    unshuffled: Option<Vec<gio::File>>,
    current: Option<(Track, Track)>,
    random_order: bool,
}

// What the toast of a sort says, a whole sentence for each, so that
// translations can put each in their own words
fn sorted_message(key: SortKey) -> String {
    match key {
        SortKey::Album => i18n("Sorted by album"),
        SortKey::Artist => i18n("Sorted by artist"),
        SortKey::Composer => i18n("Sorted by composer"),
        SortKey::Title => i18n("Sorted by title"),
        SortKey::Date(DateKind::Released) => i18n("Sorted by release date"),
        SortKey::Date(DateKind::OriginalRelease) => i18n("Sorted by original release date"),
        SortKey::Date(DateKind::Recorded) => i18n("Sorted by recording date"),
        SortKey::FileName => i18n("Sorted by file name"),
        SortKey::Reverse => i18n("Reversed the order"),
    }
}

// The title of a playlist: its name, or "Queue" for the queue, whose name
// is empty
pub(super) fn playlist_title(name: &str) -> Cow<'_, str> {
    if name.is_empty() {
        Cow::Owned(i18n("Queue"))
    } else {
        Cow::Borrowed(name)
    }
}

// A dialog for M3U playlists, starting in the first music folder that's
// there
async fn playlist_file_dialog(title: &str) -> gtk::FileDialog {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&i18n("Playlists")));
    filter.add_mime_type("audio/x-mpegurl");
    filter.add_mime_type("application/vnd.apple.mpegurl");
    filter.add_suffix("m3u");
    filter.add_suffix("m3u8");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);

    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    start_in_music_folder(&dialog).await;
    dialog
}

// Starts a file dialog in the first music folder that's there. Which ones
// are there is found in another thread, as a network drive that's gone
// can keep it waiting
pub(super) async fn start_in_music_folder(dialog: &gtk::FileDialog) {
    let folders = library::music_folder_paths();
    let folder = gio::spawn_blocking(move || folders.into_iter().find(|folder| folder.is_dir()))
        .await
        .ok()
        .flatten();
    if let Some(folder) = folder {
        dialog.set_initial_folder(Some(&gio::File::for_path(folder)));
    }
}

// The queue and the playlist that playing dropped tracks replaced, which
// the Undo of the toast that says so puts back. While the toast is up, it's
// kept in the window, see `Window::add_replaced_toast()`
pub(super) struct ReplacedQueue {
    pub(super) toast: glib::WeakRef<adw::Toast>,
    // Whether the toast tells about it once tracks are read: they take the
    // place of some of the queue's, or of the smart playlist it followed.
    // Once none are, it always does, as the queue was emptied for them
    pub(super) loses: bool,
    // The name of the playlist that was selected, empty for the queue
    selected: String,
    queue: playlists::QueueFiles,
    // The smart playlist the queue followed, if any
    following: Option<Following>,
}

impl ReplacedQueue {
    // Whether playing the files in place of the queue loses some of its
    // tracks
    pub(super) fn loses_tracks(&self, files: &[gio::File]) -> bool {
        loses_tracks(&self.queue.files, files)
    }

    // A smart playlist was renamed: the following and the tracks it put
    // in come back under its new name, as the queue's would have been
    // renamed, see `Window::following_renamed()`. Otherwise the following
    // would end at once, as no smart playlist has the old name, and the
    // tracks would say it
    pub(super) fn following_renamed(&mut self, name: &str, new_name: &str) {
        if let Some(following) = self.following.as_mut()
            && following.name == name
        {
            following.name = new_name.to_string();
        }
        for pick in &mut self.queue.picks {
            if pick.by == name {
                pick.by = new_name.to_string();
            }
        }
    }
}

// Whether playing the files in place of a queue loses some of its tracks,
// the ones they don't include
pub(super) fn loses_tracks(queue: &[gio::File], files: &[gio::File]) -> bool {
    let kept: HashSet<glib::GString> = files.iter().map(FileExt::uri).collect();
    queue.iter().any(|file| !kept.contains(&file.uri()))
}

// What the toast says when a playlist couldn't be made or renamed:
// `unable`, unless another playlist took the name after the name dialog
// checked it, which the toast says as the dialog would have. That playlist
// is kept
pub(super) fn naming_error(error: &std::io::Error, unable: String) -> String {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        i18n("A playlist with this name already exists")
    } else {
        unable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Vec<gio::File> {
        names
            .iter()
            .map(|name| gio::File::for_path(format!("/music/{name}.opus")))
            .collect()
    }

    fn replaced(queue: &[&str]) -> ReplacedQueue {
        ReplacedQueue {
            toast: glib::WeakRef::new(),
            loses: true,
            selected: String::new(),
            queue: playlists::QueueFiles {
                files: files(queue),
                unshuffled: None,
                picks: Vec::new(),
                followed: false,
                point: None,
            },
            following: None,
        }
    }

    #[test]
    fn a_replaced_queue_comes_back_under_the_new_name_of_its_smart_playlist() {
        let following = |name: &str| Following {
            name: name.to_string(),
            rule: "genre:baroque".to_string(),
            library_id: "0123".to_string(),
            last_arrival: 7,
            random_order: false,
            offered: None,
            others: Default::default(),
        };
        let pick = |by: &str, name: &str| playlists::Pick {
            by: by.to_string(),
            file: files(&[name]).remove(0),
        };
        let mut replaced = replaced(&["a", "b", "c"]);
        replaced.following = Some(following("Bach"));
        // One that the queue followed before, which it took over from
        replaced.queue.picks = vec![pick("Bach", "a"), pick("Händel", "b")];

        let picked_by = |replaced: &ReplacedQueue| -> Vec<String> {
            replaced.queue.picks.iter().map(|p| p.by.clone()).collect()
        };
        replaced.following_renamed("Bach", "JS Bach");
        assert_eq!(replaced.following, Some(following("JS Bach")));
        assert_eq!(picked_by(&replaced), ["JS Bach", "Händel"]);

        replaced.following_renamed("Händel", "Handel");
        assert_eq!(replaced.following, Some(following("JS Bach")));
        assert_eq!(picked_by(&replaced), ["JS Bach", "Handel"]);
    }

    #[test]
    fn a_queue_is_lost_only_for_tracks_left_out() {
        // Another track of the album that's queued, in any order
        assert!(!replaced(&["b", "a"]).loses_tracks(&files(&["a", "b", "c"])));
        assert!(!replaced(&[]).loses_tracks(&files(&["a"])));
        assert!(replaced(&["a", "x"]).loses_tracks(&files(&["a", "b"])));
    }
}
