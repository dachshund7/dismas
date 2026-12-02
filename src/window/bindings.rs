// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl Window {
    pub(super) fn setup_waveform(&self) {
        let player = self.player();
        let peaks = player.waveform_generator().peaks();
        self.imp().waveform_view.set_peaks(peaks);

        let notify_peaks_id = player.waveform_generator().connect_notify_local(
            Some("has-peaks"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |generator, _| {
                    let peaks = generator.peaks();
                    win.imp().waveform_view.set_peaks(peaks);
                }
            ),
        );
        self.disconnect_on_close(player.waveform_generator(), notify_peaks_id);
    }

    // Keeps a handler connected to an object that outlives the window, to
    // disconnect it when the window closes
    pub(super) fn disconnect_on_close(
        &self,
        object: &impl IsA<glib::Object>,
        id: glib::SignalHandlerId,
    ) {
        self.imp()
            .handlers
            .borrow_mut()
            .push((object.clone().upcast(), id));
    }

    // Bind the PlayerState to the UI
    pub(super) fn bind_state(&self) {
        let imp = self.imp();
        let player = self.player();
        let state = player.state();

        // Use the PlayerState:playing property to control the play/pause button
        self.update_play_button();
        let notify_playing_id = state.connect_notify_local(
            Some("playing"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    win.set_queue_selection(false);
                    win.update_play_button();
                }
            ),
        );
        self.disconnect_on_close(state, notify_playing_id);

        // Play after the queue of an endless smart playlist ended, which
        // waits for more of its tracks; the button shows Pause meanwhile.
        // From inside the player's call, which does nothing after it
        let notify_wants_tracks_id = state.connect_notify_local(
            Some("wants-tracks"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |state, _| {
                    win.update_play_button();
                    if state.wants_tracks() {
                        win.top_up_for_play();
                    }
                }
            ),
        );
        self.disconnect_on_close(state, notify_wants_tracks_id);

        // Update the position labels
        self.update_position_labels();
        let notify_position_id = state.connect_notify_local(
            Some("position"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    win.update_position_labels();
                    win.show_queue_time();
                }
            ),
        );
        self.disconnect_on_close(state, notify_position_id);

        // Update the UI; the time left in the queue follows the queue's
        // current track, which changes along with the track that plays
        self.update_track();
        self.update_queue_time();
        let notify_track_id = state.connect_notify_local(
            Some("track"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    win.update_track();
                }
            ),
        );
        self.disconnect_on_close(state, notify_track_id);

        // Update the cover, if any is available
        self.update_cover();
        let notify_cover_id = state.connect_notify_local(
            Some("cover"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    win.update_cover();
                }
            ),
        );
        self.disconnect_on_close(state, notify_cover_id);

        // The player goes on to the next track, if it can be played
        let track_failed_id = state.connect_track_failed(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, track| win.report_failed_track(track)
        ));
        self.disconnect_on_close(state, track_failed_id);

        // Bind the track properties to the UI
        state
            .bind_property("heading", &imp.track_details.title_label(), "label")
            .sync_create()
            .build();
        state
            .bind_property("artist", &imp.track_details.artist_label(), "label")
            .sync_create()
            .build();
        // With the year it was made
        state
            .bind_property("album-line", &imp.track_details.album_label(), "label")
            .sync_create()
            .build();
        state
            .bind_property("movement", &imp.track_details.movement_label(), "label")
            .sync_create()
            .build();
        state
            .bind_property("movement", &imp.track_details.movement_label(), "visible")
            .transform_to(|_, movement: Option<String>| Some(movement.is_some()))
            .sync_create()
            .build();
        state
            .bind_property("credits", &imp.track_details.credits_label(), "label")
            .sync_create()
            .build();
        // Most tracks have no credits, so we hide the line instead of
        // leaving an empty space
        state
            .bind_property("credits", &imp.track_details.credits_label(), "visible")
            .transform_to(|_, credits: Option<String>| Some(credits.is_some_and(|c| !c.is_empty())))
            .sync_create()
            .build();
        state
            .bind_property("volume", &imp.playback_control.volume_control(), "volume")
            .sync_create()
            .build();
    }

    // Bind the Queue to the UI
    pub(super) fn bind_queue(&self) {
        let player = self.player();
        let queue = player.queue();

        let notify_ntracks_id = queue.connect_notify_local(
            Some("n-tracks"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |queue, _| {
                    debug!("queue.n_tracks() = {}", queue.n_tracks());
                    if queue.is_empty() {
                        win.set_initial_state();
                        win.reset_queue();
                    } else {
                        win.update_library_for_queue();

                        win.action_set_enabled("win.play", true);
                        win.action_set_enabled("win.previous", true);
                        win.update_next_action();
                        win.update_queue_actions();
                    }
                }
            ),
        );
        self.disconnect_on_close(queue, notify_ntracks_id);

        // Tracks removed from the queue can't be put back once it's emptied
        // for other tracks, e.g. those of another playlist, nor the order
        // from before a sort, so the toasts that offer them go
        let notify_generation_id = queue.connect_notify_local(
            Some("generation"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    win.dismiss_removed_toast();
                    win.dismiss_sort_toast();
                }
            ),
        );
        self.disconnect_on_close(queue, notify_generation_id);

        // Moving and shuffling tracks change the time left too, as do new
        // tags; the current track can move along with them, which notifies
        // `current` once the tracks are in their places
        let items_changed_id = queue.model().connect_items_changed(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _, _, _| win.update_queue_time_later()
        ));
        self.disconnect_on_close(queue.model(), items_changed_id);

        let notify_repeat_mode_id = queue.connect_notify_local(
            Some("repeat-mode"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |queue, _| {
                    win.imp()
                        .playback_control
                        .set_repeat_mode(queue.repeat_mode());
                    win.update_next_action();
                }
            ),
        );
        self.disconnect_on_close(queue, notify_repeat_mode_id);

        let notify_current_id = queue.connect_notify_local(
            Some("current"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, _| {
                    win.update_queue_time();
                    win.update_next_action();
                }
            ),
        );
        self.disconnect_on_close(queue, notify_current_id);
    }

    pub(super) fn connect_signals(&self) {
        self.imp().split_view.connect_notify_local(
            Some("collapsed"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |split_view, _| {
                    // The sidebar is pinned, so that it's only shown again
                    // when uncollapsing if it was showing before collapsing;
                    // in fullscreen, it's only shown again once the window
                    // leaves it (window/fullscreen.rs)
                    let imp = win.imp();
                    if split_view.is_collapsed() {
                        split_view.add_css_class("collapsed");
                        imp.sidebar_visible_uncollapsed
                            .set(split_view.shows_sidebar());
                        split_view.set_show_sidebar(false);
                    } else {
                        split_view.remove_css_class("collapsed");
                        if imp.sidebar_visible_uncollapsed.get() && !win.is_fullscreen() {
                            split_view.set_show_sidebar(true);
                        }
                    }
                    win.set_playlist_visible(split_view.shows_sidebar());
                    imp.playlist_view
                        .back_button()
                        .set_visible(split_view.is_collapsed());
                }
            ),
        );

        self.imp().split_view.connect_notify_local(
            Some("show-sidebar"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |split_view, _| {
                    win.set_playlist_visible(split_view.shows_sidebar());
                }
            ),
        );

        self.imp().waveform_view.connect_position_changed(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, position| {
                win.seek_to(position);
            }
        ));

        // Only for the user's changes, not the position the player sets;
        // without a track, the knob stays where it is
        self.imp().seek_scale.connect_change_value(clone!(
            #[weak(rename_to = win)]
            self,
            #[upgrade_or]
            glib::Propagation::Stop,
            move |_, _, value| {
                if win.seek_to(value.clamp(0.0, 1.0)) {
                    glib::Propagation::Proceed
                } else {
                    glib::Propagation::Stop
                }
            }
        ));

        self.imp()
            .playback_control
            .volume_control()
            .connect_volume_changed(clone!(
                #[weak(rename_to = win)]
                self,
                move |_, volume| {
                    debug!("Volume changed: {volume}");
                    win.player().set_volume(volume);
                }
            ));

        self.imp()
            .playlist_view
            .queue_select_all_button()
            .connect_clicked(clone!(
                #[weak(rename_to = win)]
                self,
                move |_| win.select_all_queue_tracks()
            ));

        self.imp()
            .playlist_view
            .queue_searchbar()
            .connect_notify_local(
                Some("search-mode-enabled"),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |searchbar, _| {
                        win.set_queue_search(searchbar.is_search_mode());
                    }
                ),
            );

        self.imp().settings.connect_changed(
            Some("enable-recoloring"),
            clone!(
                #[weak(rename_to = this)]
                self,
                move |settings, _| {
                    debug!(
                        "GSettings:enable-recoloring: {}",
                        settings.boolean("enable-recoloring")
                    );
                    let player = this.player();
                    let state = player.state();
                    this.update_style(state.track().as_ref());
                }
            ),
        );
        let _dummy = self.imp().settings.boolean("enable-recoloring");

        // High contrast turns recoloring off, and the backdrop in fullscreen
        let style_manager = adw::StyleManager::default();
        let notify_high_contrast_id = style_manager.connect_high_contrast_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                let player = this.player();
                let state = player.state();
                this.update_style(state.track().as_ref());
                this.update_backdrop();
            }
        ));
        self.disconnect_on_close(&style_manager, notify_high_contrast_id);

        // The stylesheet has the colors of both color schemes, so only the
        // glow behind the player, which is drawn, changes with the scheme
        let notify_dark_id = style_manager.connect_dark_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.imp().player_backdrop.queue_draw()
        ));
        self.disconnect_on_close(&style_manager, notify_dark_id);

        self.connect_close_request(move |window| {
            window.save_window_state();

            // While playing in the background, the window only hides, so
            // that it comes back as it was, without reading the albums
            // again
            if window.plays_in_background() {
                window.set_visible(false);
                return glib::Propagation::Stop;
            }

            // The window is gone by the time the app shuts down, and the
            // copies waiting to be written with it
            window.flush_kept_copies();
            for (object, id) in window.imp().handlers.take() {
                object.disconnect(id);
            }
            if let Some(display) = gdk::Display::default() {
                gtk::style_context_remove_provider_for_display(&display, &window.imp().provider);
            }

            glib::Propagation::Proceed
        });
    }

    // Seeks to a fraction of the track and plays it, if there is a track
    fn seek_to(&self, position: f64) -> bool {
        debug!("New position: {position}");
        let player = self.player();
        if player.state().track().is_none() {
            return false;
        }
        player.seek_position_rel(position);
        player.play();
        true
    }

    // The pane's Remove All and Select buttons do nothing without
    // tracks, and Remove All waits for the tracks being loaded. So do
    // shuffling and sorting, which save the tracks of the queue: while
    // they're read, it doesn't have them all. A shuffled playlist can
    // always be put back in order, even with a single track left
    pub(super) fn update_queue_actions(&self) {
        let n_tracks = self.player().queue().n_tracks();
        let loading = self.imp().loads.get() > 0;
        self.action_set_enabled("queue.clear", n_tracks > 0 && !loading);
        self.action_set_enabled("queue.select", n_tracks > 0);
        let shuffled = self.queue_shuffled();
        let can_shuffle = !loading && (n_tracks > 1 || (n_tracks > 0 && shuffled));
        self.action_set_enabled("queue.shuffle", can_shuffle);
        self.player().update_shuffle(
            shuffled,
            can_shuffle && self.can_reorder(&self.selected_playlist()),
        );
        // The button that opens the sorts has no action of its own, and a
        // greyed out button tells screen readers it's off
        let can_sort = n_tracks > 1 && !loading;
        self.action_set_enabled("queue.sort", can_sort);
        self.imp()
            .playlist_view
            .sort_button()
            .set_sensitive(can_sort);
        // Playing the tracks a search found needs some that can play, and
        // the search would only find some of those being read
        self.action_set_enabled(
            "queue.play-results",
            self.can_play_search_results() && !loading,
        );
    }

    // Next is off where it would do nothing, see `AudioPlayer::skip_next()`:
    // on the track that nothing follows in the repeat mode. It's updated
    // whenever that can change: the current track, the number of tracks,
    // and the repeat mode, as Repeat All turned on at the last track lets
    // it go round
    fn update_next_action(&self) {
        let queue = self.player().queue();
        let can_skip = !queue.is_empty()
            && (queue.current_track_index().is_none() || queue.peek_next_pos().is_some());
        self.action_set_enabled("win.next", can_skip);
    }

    // The initial state of the playback actions
    pub(super) fn set_initial_state(&self) {
        let player = self.player();
        let queue = player.queue();
        self.action_set_enabled("win.play", !queue.is_empty());
        self.action_set_enabled("win.previous", !queue.is_empty());
        self.update_next_action();

        self.update_queue_actions();
        self.action_set_enabled("win.replaygain", player.replaygain_available());

        let replaygain = self.imp().settings.enum_("replay-gain").into();
        self.set_replaygain_mode(replaygain);

        // Manually set player state, because set_replaygain
        // only updates player state when the value changes.
        player.set_replaygain(replaygain);

        self.imp()
            .playback_control
            .set_repeat_mode(queue.repeat_mode());
        self.sync_queue_shuffled();

        self.update_library_for_queue();
    }
}
