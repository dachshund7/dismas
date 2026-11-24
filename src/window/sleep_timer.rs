// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl Window {
    // win.sleep-timer-start starts the timer for the minutes picked in the
    // popover of the sleep timer button, and win.sleep-timer-cancel turns
    // it off, and takes off the mark of the track the music stops after,
    // which the button shows too (see `Queue::stop_after`)
    pub(super) fn setup_sleep_timer(&self) {
        let player = self.player();
        let timer = player.sleep_timer();
        let settings = &self.imp().settings;

        self.add_action(&settings.create_action("sleep-timer-finish-track"));
        settings
            .bind("sleep-timer-finish-track", timer, "finish-track")
            .get_only()
            .build();
        settings
            .bind(
                "sleep-timer-minutes",
                &self.imp().playback_control.sleep_timer_minutes(),
                "value",
            )
            .build();

        self.add_action_entries([
            gio::ActionEntry::builder("sleep-timer-start")
                .activate(|win: &Window, _, _| {
                    let control = &win.imp().playback_control;
                    let spin = control.sleep_timer_minutes();
                    // Takes in minutes typed without pressing Enter
                    spin.update();
                    win.player()
                        .sleep_timer()
                        .start(spin.value_as_int().max(1) as u32);
                    control.close_sleep_timer();
                })
                .build(),
            gio::ActionEntry::builder("sleep-timer-cancel")
                .activate(|win: &Window, _, _| {
                    let player = win.player();
                    player.sleep_timer().cancel();
                    player.queue().set_stop_after(None);
                    win.imp().playback_control.close_sleep_timer();
                })
                .build(),
        ]);

        for property in ["active", "remaining", "finishing"] {
            let id = timer.connect_notify_local(
                Some(property),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| win.update_sleep_timer()
                ),
            );
            self.disconnect_on_close(timer, id);
        }
        let queue = player.queue();
        let id = queue.connect_stop_after_notify(clone!(
            #[weak(rename_to = win)]
            self,
            move |_| win.update_sleep_timer()
        ));
        self.disconnect_on_close(queue, id);
        self.update_sleep_timer();
    }

    // The button shows what the music stops for: the time left, the end of
    // the track once the timer ran out, and the track marked to stop
    // after, one per line
    fn update_sleep_timer(&self) {
        let player = self.player();
        let timer = player.sleep_timer();
        let stop_after = player.queue().stop_after();
        if let Some(action) = self
            .lookup_action("sleep-timer-cancel")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(timer.active() || stop_after.is_some());
        }

        let mut lines = Vec::new();
        if timer.finishing() {
            lines.push(i18n("Stopping After This Track"));
        } else if timer.active() {
            let remaining = utils::format_duration(timer.remaining());
            lines.push(i18n_k("Stopping in {time}", &[("time", &remaining)]));
        }
        if let Some(track) = stop_after {
            lines.push(i18n_k(
                // Translators: `{title}` must be left unmodified; it is
                // expanded to the title of the track that the music stops
                // at the end of
                "Stopping After “{title}”",
                &[("title", &track.title())],
            ));
        }
        let status = (!lines.is_empty()).then(|| lines.join("\n"));
        self.imp()
            .playback_control
            .set_sleep_timer(status.as_deref());
    }
}
