// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl Window {
    pub(super) fn update_play_button(&self) {
        let player = self.player();
        let state = player.state();
        let play_button = self.imp().playback_control.play_button();
        // Also while Play waits for more tracks, see `top_up_for_play()`,
        // which pressing it again stops
        if state.playing() || state.wants_tracks() {
            play_button.set_icon_name("media-playback-pause-symbolic");
        } else {
            play_button.set_icon_name("media-playback-start-symbolic");
        }
    }

    pub(super) fn update_position_labels(&self) {
        let player = self.player();
        let state = player.state();
        if state.track().is_some() {
            let elapsed = state.position();
            let duration = state.duration();
            let remaining = duration.saturating_sub(elapsed);
            self.set_track_time(Some(elapsed), Some(remaining));

            // The duration is 0 until it's known, and dividing by it
            // would make the position NaN, which survives clamping
            let position = if duration > 0 {
                elapsed as f64 / duration as f64
            } else {
                0.0
            };
            self.set_track_position(position);
        } else {
            self.set_track_time(None, None);
            self.set_track_position(0.0);
        }
    }

    pub(super) fn update_track(&self) {
        let player = self.player();
        let state = player.state();
        self.scroll_queue_to_track();
        self.update_title(state.track().as_ref());
        self.sync_track_favorite();
        self.update_lyrics_action();
        // Its menu is about the playing track, see `setup_more_button()`
        self.rebuild_more_menu();
    }

    pub(super) fn update_cover(&self) {
        let player = self.player();
        let state = player.state();
        let track_cover = self.imp().track_cover.get();
        if let Some(cover) = state.cover() {
            track_cover.album_image().set_cover(Some(&cover));
            track_cover.show_cover_image(true);

            if let Some(track) = state.track() {
                self.load_full_cover(&track);
            }
        } else {
            track_cover.album_image().set_cover(None::<&gdk::Texture>);
            track_cover.show_cover_image(false);
        }
        self.update_backdrop();
    }

    // The cover shared by all the tracks of an album is too small for the
    // main view, so we replace it with the full resolution cover of the
    // current track, once it has been loaded in a separate thread
    fn load_full_cover(&self, track: &Track) {
        let uuid = track.cover_uuid();
        let loaded = self
            .imp()
            .full_cover
            .borrow()
            .as_ref()
            .filter(|(loaded, _)| Some(loaded) == uuid.as_ref())
            .map(|(_, cover)| cover.clone());
        if let Some(cover) = loaded {
            self.imp().track_cover.album_image().set_cover(Some(&cover));
            return;
        }

        let Some(path) = track.audio_file().path() else {
            return;
        };
        let uri = track.uri();

        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let cover = gio::spawn_blocking(move || CoverCache::load_full_cover(&path))
                    .await
                    .ok()
                    .flatten();
                let Some(cover) = cover else {
                    return;
                };

                // The track might have changed while we were loading: one
                // of the same album has the same cover, which doesn't
                // change as it comes, so it isn't loaded again
                let player = win.player();
                let track = player.state().track();
                let same = match &uuid {
                    Some(uuid) => track.and_then(|t| t.cover_uuid()).as_ref() == Some(uuid),
                    None => track.map(|t| t.uri()) == Some(uri),
                };
                if let Some(uuid) = uuid {
                    win.imp().full_cover.replace(Some((uuid, cover.clone())));
                }
                if !same {
                    return;
                }

                win.imp()
                    .track_cover
                    .get()
                    .album_image()
                    .set_cover(Some(&cover));
            }
        ));
    }

    pub(super) fn setup_provider(&self) {
        let imp = self.imp();
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &imp.provider, 400);
        }
    }

    // The colors of "Match Cover Art", see cover_theme.rs, which are the
    // cover's shown, `theme`; they're made again when the cover, the
    // setting or high contrast change, but not the color scheme, as the
    // stylesheet has the colors of both. They change with the cover, not
    // the track, whose cover is read once it's current, so that the
    // window isn't restyled twice meanwhile
    pub(super) fn update_style(&self, theme: Option<cover_theme::CoverTheme>) {
        let imp = self.imp();

        // In high contrast, the colors of the cover would only take some of
        // the contrast away
        let theme = if !imp.settings.boolean("enable-recoloring")
            || adw::StyleManager::default().is_high_contrast()
        {
            None
        } else {
            theme
        }
        .unwrap_or_default();

        // Loading a stylesheet restyles the whole window, so the colors of
        // the next track of the same album, which are the same, aren't
        // loaded again
        let css = cover_theme::stylesheet(&theme);
        if *imp.provider_css.borrow() != css {
            imp.provider.load_from_string(&css);
            imp.provider_css.replace(css);
        }

        // The window is only tinted with a main color, and the accent color
        // only replaced with one of the cover's, which a cover can have
        // without the other; a grey cover keeps the system's colors
        let recolored = theme.primary.is_some();
        set_css_class(&*imp.toast_overlay, "main-window", recolored);
        set_css_class(&*imp.toast_overlay, "cover-accent", theme.accent.is_some());
        imp.player_backdrop.set_stage_colors(theme.stage_colors());

        // An open track information dialog uses the same colors, which are
        // gone without a cover
        if let Some(dialog) = adw::prelude::AdwApplicationWindowExt::visible_dialog(self)
            .and_downcast::<TrackInfoDialog>()
        {
            set_css_class(&dialog, "recolored", recolored);
        }
    }

    pub(super) fn update_title(&self, track: Option<&Track>) {
        if let Some(track) = track {
            self.set_title(Some(&format!("{} - {}", track.artist(), track.title())));
        } else {
            self.set_title(Some("Dismas"));
        }
    }

    pub(crate) fn set_track_time(&self, elapsed: Option<u64>, remaining: Option<u64>) {
        if let Some(elapsed) = elapsed {
            self.imp()
                .elapsed_label
                .set_text(&utils::format_duration(elapsed));
        } else {
            self.imp().elapsed_label.set_text("0:00");
        }

        if let Some(remaining) = remaining {
            self.imp()
                .remaining_label
                .set_text(&utils::format_remaining_time(remaining));
        } else {
            self.imp().remaining_label.set_text("0:00");
        }

        // A screen reader reads the place in the track as times, rather than
        // as the share of the track that the seek bars' values are
        let imp = self.imp();
        let seek_bars: [&gtk::Accessible; 2] =
            [imp.waveform_view.upcast_ref(), imp.seek_scale.upcast_ref()];
        for seek_bar in seek_bars {
            match (elapsed, remaining) {
                (Some(elapsed), Some(remaining)) => {
                    seek_bar.update_property(&[gtk::accessible::Property::ValueText(&i18n_k(
                        // Translators: `{elapsed}` and `{length}` must be left
                        // unmodified; they are expanded to the time played of
                        // a track and its length, as in "1:23 of 4:56"
                        "{elapsed} of {length}",
                        &[
                            ("elapsed", &utils::format_duration(elapsed)),
                            ("length", &utils::format_duration(elapsed + remaining)),
                        ],
                    ))]);
                }
                _ => seek_bar.reset_property(gtk::AccessibleProperty::ValueText),
            }
        }
    }

    pub(crate) fn set_track_position(&self, position: f64) {
        self.imp().waveform_view.set_position(position);
        self.imp().seek_scale.set_value(position);
    }
}

fn set_css_class(widget: &impl IsA<gtk::Widget>, class: &str, set: bool) {
    if set {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}
