// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, OnceCell, RefCell},
    time::{Duration, Instant},
};

use async_channel::Sender;
use glib::clone;
use gtk::{glib, prelude::*, subclass::prelude::*};
use log::error;

use crate::audio::PlaybackAction;

mod imp {
    use super::*;

    #[derive(Debug, Default, glib::Properties)]
    #[properties(wrapper_type = super::SleepTimer)]
    pub(crate) struct SleepTimer {
        // Whether the timer is counting down, or waiting for the end of
        // the track once it ran out
        #[property(get)]
        pub(crate) active: Cell<bool>,
        // The seconds left before the music stops, 0 once the timer ran out
        #[property(get)]
        pub(crate) remaining: Cell<u64>,
        // Whether the music stops at the end of the track that is playing
        // when the timer runs out, instead of right away
        #[property(get, set)]
        pub(crate) finish_track: Cell<bool>,
        // The timer ran out with Finish Last Track, and the track playing
        // goes on to its end, where the music stops
        #[property(get)]
        pub(crate) finishing: Cell<bool>,

        pub(crate) deadline: Cell<Option<Instant>>,
        pub(crate) source: RefCell<Option<glib::SourceId>>,
        pub(crate) sender: OnceCell<Sender<PlaybackAction>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SleepTimer {
        const NAME: &'static str = "DismasSleepTimer";
        type Type = super::SleepTimer;
    }

    #[glib::derived_properties]
    impl ObjectImpl for SleepTimer {
        fn dispose(&self) {
            if let Some(source) = self.source.take() {
                source.remove();
            }
        }
    }
}

// Counts down to the time when the music stops, and tells the player
// with a SleepTimerExpired action once it's there
glib::wrapper! {
    pub(crate) struct SleepTimer(ObjectSubclass<imp::SleepTimer>);
}

impl SleepTimer {
    pub(crate) fn new(sender: Sender<PlaybackAction>) -> Self {
        let res: Self = glib::Object::new();
        res.imp().sender.set(sender).unwrap();
        res
    }

    // Starts counting down again from the given number of minutes
    pub(crate) fn start(&self, minutes: u32) {
        self.stop_countdown();

        let imp = self.imp();
        imp.deadline.set(Some(
            Instant::now() + Duration::from_secs(u64::from(minutes) * 60),
        ));
        self.set_finishing(false);
        self.set_active(true);
        self.update_remaining();

        let source = glib::timeout_add_local(
            Duration::from_secs(1),
            clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || this.tick()
            ),
        );
        imp.source.replace(Some(source));
    }

    // Turns the timer off, so the music keeps playing
    pub(crate) fn cancel(&self) {
        self.stop_countdown();
        self.imp().deadline.set(None);
        self.set_remaining(0);
        self.set_finishing(false);
        self.set_active(false);
    }

    // Waits for the end of the track instead of stopping the music now
    pub(crate) fn wait_for_track_end(&self) {
        self.set_finishing(true);
    }

    // There's no track playing any more, as the queue was emptied or
    // another playlist was selected. Waiting for the end of the track is
    // over, so the timer turns off; a countdown goes on, as it doesn't
    // depend on a track
    pub(crate) fn track_gone(&self) {
        if self.finishing() {
            self.cancel();
        }
    }

    fn tick(&self) -> glib::ControlFlow {
        if self.update_remaining() > 0 {
            return glib::ControlFlow::Continue;
        }

        // The source is removed by returning Break
        self.imp().source.take();
        self.imp().deadline.set(None);
        if let Some(sender) = self.imp().sender.get()
            && let Err(e) = sender.try_send(PlaybackAction::SleepTimerExpired)
        {
            error!("Failed to send SleepTimerExpired: {e}");
        }

        glib::ControlFlow::Break
    }

    // Rounds up, so the timer shows 0:00 only when it runs out
    fn update_remaining(&self) -> u64 {
        let remaining = self.imp().deadline.get().map_or(0, |deadline| {
            let left = deadline.saturating_duration_since(Instant::now());
            left.as_secs() + u64::from(left.subsec_nanos() > 0)
        });
        self.set_remaining(remaining);
        remaining
    }

    fn stop_countdown(&self) {
        if let Some(source) = self.imp().source.take() {
            source.remove();
        }
    }

    fn set_active(&self, active: bool) {
        if self.imp().active.replace(active) != active {
            self.notify_active();
        }
    }

    fn set_remaining(&self, remaining: u64) {
        if self.imp().remaining.replace(remaining) != remaining {
            self.notify_remaining();
        }
    }

    fn set_finishing(&self, finishing: bool) {
        if self.imp().finishing.replace(finishing) != finishing {
            self.notify_finishing();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The countdown's source goes on the default main context, and adding
    // it takes the context for a moment, which panics if another thread has
    // it, as the other test of the timer can at the same time: each test
    // holds it while it runs, once it's free
    fn hold(context: &glib::MainContext) -> glib::MainContextAcquireGuard<'_> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(guard) = context.acquire() {
                return guard;
            }
            assert!(Instant::now() < deadline, "the main context stayed taken");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn finishing_the_last_track_and_turning_off() {
        let context = glib::MainContext::default();
        let _held = hold(&context);
        let (sender, _receiver) = async_channel::unbounded();
        let timer = SleepTimer::new(sender);

        timer.start(10);
        assert!(timer.active());
        assert!(!timer.finishing());
        assert!(timer.remaining() > 0);

        // The timer ran out with Finish Last Track
        timer.wait_for_track_end();
        assert!(timer.active());
        assert!(timer.finishing());

        // Starting again counts down rather than waiting for the track
        timer.start(5);
        assert!(!timer.finishing());

        timer.wait_for_track_end();
        timer.cancel();
        assert!(!timer.active());
        assert!(!timer.finishing());
        assert_eq!(timer.remaining(), 0);
    }

    #[test]
    fn waiting_for_the_end_stops_once_the_track_is_gone() {
        let context = glib::MainContext::default();
        let _held = hold(&context);
        let (sender, _receiver) = async_channel::unbounded();
        let timer = SleepTimer::new(sender);

        // The track the timer ran out during, with Finish Last Track
        timer.start(10);
        timer.wait_for_track_end();
        timer.track_gone();
        assert!(!timer.active());

        // A countdown isn't about a track
        timer.start(10);
        timer.track_gone();
        assert!(timer.active());
        assert!(timer.remaining() > 0);
        timer.cancel();
    }
}
