// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    fmt::{self, Display, Formatter},
    rc::Rc,
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender};
use glib::clone;
use gtk::{gdk, gio, glib, prelude::*};
use log::{debug, error, warn};

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use crate::audio::TrayController;
use crate::{
    application::ApplicationAction,
    audio::{
        Controller, GstBackend, InhibitController, MprisController, PlayerState, Queue, RemovedRun,
        SleepTimer, Track, TrackSource, WaveformGenerator,
        cover_cache::{self, AlbumCover, CoverCache, CoverInfo},
        cover_reader::{self, CoverRead, PlayerAsk},
        is_muted, same_volume,
    },
    play_stats::{self, Listen, ListenTracker},
    utils,
};

// One step of the volume, by the slider, the keyboard or the tray
pub(crate) const VOLUME_STEP: f64 = 0.05;

// How far the seek keys go
const SEEK_STEP: Duration = Duration::from_secs(10);

// From this many seconds into a track, Previous starts it over rather
// than going to the track before
const PREVIOUS_RESTARTS_AFTER: u64 = 10;

// The position that an ended queue of an endless smart playlist is saved
// at, see `AudioPlayer::resume_point()`: past any track, as resume points
// keep whole seconds in 32 bits, and known without the length of its last
// track, which can be unknown, 0
const AT_END: u64 = u32::MAX as u64;

// Whether a resume point at `position` is at the end of its track, whose
// length is `duration`, see `AudioPlayer::resume_at()`
fn resumes_at_end(position: u64, duration: u64) -> bool {
    position >= AT_END || (duration > 0 && position >= duration)
}

// How long the volume has to stay the same to be saved, so that dragging
// the slider, which changes it many times, saves it once
const VOLUME_SAVE_DELAY: Duration = Duration::from_millis(500);

// How long a volume has to stay to be the one the mute button goes back to:
// longer than the pauses between the steps of a key or a wheel
const UNMUTED_VOLUME_DELAY: Duration = Duration::from_secs(5);

// Follows the volume for the one the mute button goes back to: the last one
// that stayed, so that coming down to 0 with pauses doesn't leave the last
// step before 0, which can't be heard. A volume only counts once it's known,
// from the settings, the backend or the user: until the first report, the
// player's own is a placeholder
#[derive(Default)]
struct UnmutedVolume {
    stayed: Option<f64>,
    // The volume now, unless it's muted, and since when
    latest: Option<(f64, Instant)>,
}

impl UnmutedVolume {
    // A saved volume has stayed already
    fn starting_at(volume: f64, now: Instant) -> Self {
        let mut unmuted = Self::default();
        unmuted.follow(volume, now);
        unmuted.keep_latest();
        unmuted
    }

    fn follow(&mut self, volume: f64, now: Instant) {
        if let Some((latest, since)) = self.latest {
            // The backend's report of a volume it was given
            if same_volume(latest, volume) {
                return;
            }
            if now.duration_since(since) >= UNMUTED_VOLUME_DELAY {
                self.stayed = Some(latest);
            }
        }
        self.latest = (!is_muted(volume)).then_some((volume, now));
    }

    // The mute button was pressed at the volume now, however new it is
    fn keep_latest(&mut self) {
        if let Some((latest, _)) = self.latest {
            self.stayed = Some(latest);
        }
    }
}

// The volume waiting to be saved, the timeout that saves it, and the volume
// to go back to
#[derive(Default)]
struct KeptVolume {
    volume: Cell<Option<f64>>,
    source: RefCell<Option<glib::SourceId>>,
    unmuted: RefCell<UnmutedVolume>,
}

impl KeptVolume {
    fn save(&self, settings: &gio::Settings) {
        let Some(volume) = self.volume.take() else {
            return;
        };
        save_volume_setting(settings, "volume", volume);
        // The saved volume of a muted player is 0, so the one to go back to
        // has to outlast a restart as well
        if is_muted(volume)
            && let Some(unmuted) = self.unmuted.borrow().stayed
        {
            save_volume_setting(settings, "unmuted-volume", unmuted);
        }
    }
}

// Saves a volume, unless it's there already: each start reports the saved
// volume back, and each change of a setting writes the whole database of
// dconf
fn save_volume_setting(settings: &gio::Settings, key: &str, volume: f64) {
    let saved = settings.user_value(key).and_then(|saved| saved.get());
    if saved.is_some_and(|saved| same_volume(saved, volume)) {
        return;
    }
    if let Err(e) = settings.set_double(key, volume) {
        error!("Unable to save {key}: {e}");
    }
}

#[derive(Clone, Debug)]
pub(crate) enum PlaybackAction {
    Play,
    Pause,
    Stop,
    SkipPrevious,
    SkipNext,

    // The position of the track of a generation, and whether to notify it
    UpdatePosition(u64, Duration, bool),
    VolumeChanged(f64),
    // A volume asked for from outside, as the volume slider shows it
    SetVolume(f64),
    // A number of volume steps, negative to lower it
    StepVolume(i32),
    Repeat(RepeatMode),
    // In microseconds, negative to go back
    Seek(i64),
    SeekTo(Duration),
    // The track of a generation ended
    PlayNext(u64),
    // The track handed over to the backend started playing, or the
    // pipeline went on to the next track of the same file
    TrackAdvanced(u64, String),
    // The backend loaded the tracks it was given
    TrackLoaded,
    // The track of a generation failed to play; the URI of the track
    // handed over without a gap if it was that one, before it started
    TrackFailed(u64, Option<String>),
    SleepTimerExpired,
    // The listen to the track with this URI was saved
    ListenRecorded(String),
    // The file of the cover for MPRIS was written, or couldn't be
    CoverFileWritten(AlbumCover),

    Raise,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) enum PlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, glib::Enum, PartialEq, Default)]
#[enum_type(name = "DismasRepeatMode")]
pub(crate) enum RepeatMode {
    #[default]
    Consecutive,
    RepeatAll,
    RepeatOne,
}

impl Display for RepeatMode {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            RepeatMode::Consecutive => write!(f, "consecutive"),
            RepeatMode::RepeatAll => write!(f, "repeat-all"),
            RepeatMode::RepeatOne => write!(f, "repeat-one"),
        }
    }
}

// As the repeat-mode setting stores them
impl From<i32> for RepeatMode {
    fn from(value: i32) -> Self {
        match value {
            1 => Self::RepeatAll,
            2 => Self::RepeatOne,
            _ => Self::Consecutive,
        }
    }
}

impl From<RepeatMode> for i32 {
    fn from(value: RepeatMode) -> Self {
        match value {
            RepeatMode::Consecutive => 0,
            RepeatMode::RepeatAll => 1,
            RepeatMode::RepeatOne => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, glib::Enum, PartialEq, Default)]
#[enum_type(name = "DismasReplayGainMode")]
pub(crate) enum ReplayGainMode {
    #[enum_value(name = "album")]
    Album,
    #[enum_value(name = "track")]
    Track,
    #[enum_value(name = "off")]
    #[default]
    Off,
    // The album gain while the tracks around the one playing in the queue
    // are from its album, in its order, and the track gain otherwise, as
    // in a shuffled queue or a playlist of tracks from many albums
    #[enum_value(name = "auto")]
    Auto,
}

// As the replay-gain setting stores them
impl From<i32> for ReplayGainMode {
    fn from(value: i32) -> Self {
        match value {
            0 => Self::Album,
            1 => Self::Track,
            3 => Self::Auto,
            _ => Self::Off,
        }
    }
}

impl From<ReplayGainMode> for i32 {
    fn from(value: ReplayGainMode) -> Self {
        match value {
            ReplayGainMode::Album => 0,
            ReplayGainMode::Track => 1,
            ReplayGainMode::Off => 2,
            ReplayGainMode::Auto => 3,
        }
    }
}

#[derive(Debug)]
pub(crate) enum SeekDirection {
    Forward,
    Backwards,
}

// How many tracks can fail to play one after the other before playback
// stops at the last of them. When the audio output is broken, rather than
// the tracks, every track fails, and going on would run through the whole
// playlist, leaving its resume point at the end
const MAX_FAILURES_IN_A_ROW: usize = 3;

// What the player does after a track failed to play
#[derive(Debug, PartialEq)]
enum AfterFailure {
    // Go on to the next track
    Next,
    // Stay at the failed track, which Play tries again
    Stop,
    // Pause at the next track, as the music stops at the end of this one,
    // for the sleep timer or the track's mark
    EndForTimer,
}

// After `failures` tracks failed in a row, this one included: whether a
// next track that didn't fail yet comes, whether the player was playing,
// rather than getting a paused track ready, and whether the music stops at
// the end of the track
fn after_failure(
    failures: usize,
    next: bool,
    playing: bool,
    finishing_track: bool,
) -> AfterFailure {
    if finishing_track {
        AfterFailure::EndForTimer
    } else if next && playing && failures < MAX_FAILURES_IN_A_ROW {
        AfterFailure::Next
    } else {
        AfterFailure::Stop
    }
}

// Where the queue stands once its last track played to its end, after
// which playing again starts over, or goes on to tracks added since
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Ended {
    // It didn't end, or played again since
    #[default]
    No,
    // The music stopped at the end, for the sleep timer or the last track's
    // mark, or was paused or stopped after it ended
    Stopped,
    // The music ran out while playing, and goes on if tracks come that
    // were asked for while it played, see `play_on()`
    RanOut,
    // Play was pressed with nothing after the last track, and the window
    // looks for more tracks of the endless smart playlist the queue plays,
    // see `set_playback_state()`
    PlayWaits,
}

impl Ended {
    // At the end of the last track: the sleep timer or the track's mark
    // stopped the music there, or it ran out
    fn at_end(for_timer: bool) -> Self {
        if for_timer {
            Self::Stopped
        } else {
            Self::RanOut
        }
    }

    // Once the music is paused or stopped, or the sleep timer expires:
    // tracks that come later don't start it
    fn stopped(self) -> Self {
        match self {
            Self::No => Self::No,
            _ => Self::Stopped,
        }
    }
}

// The longest quitting waits for the listens still being written, see
// `AudioPlayer::wait_for_listens()`: as long as a write waits for plays.db
// while another connection writes to it
const LISTENS_WAIT: Duration = Duration::from_secs(5);

// How many listens are being written in the background, see `end_listen()`
#[derive(Debug, Default)]
struct ListensWriting {
    count: std::sync::Mutex<usize>,
    done: std::sync::Condvar,
}

impl ListensWriting {
    // Counts one more, until what it gives is dropped, even by a panic
    fn start(self: &std::sync::Arc<Self>) -> ListenWrite {
        *self.lock() += 1;
        ListenWrite(std::sync::Arc::clone(self))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, usize> {
        self.count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Waits for all of them to end, `limit` at most; whether they did
    fn wait(&self, limit: Duration) -> bool {
        let count = self.lock();
        let (_count, waited) = self
            .done
            .wait_timeout_while(count, limit, |count| *count > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !waited.timed_out()
    }
}

struct ListenWrite(std::sync::Arc<ListensWriting>);

impl Drop for ListenWrite {
    fn drop(&mut self) {
        *self.0.lock() -= 1;
        self.0.done.notify_all();
    }
}

// What Play does
#[derive(Debug, PartialEq)]
enum OnPlay {
    // Plays the current track
    Play,
    // Goes on after the queue ended, see `start_over()`
    StartOver,
    // Asks the window for more tracks, and waits for them
    AskForTracks,
    // Goes on waiting for them
    Wait,
}

// Play, when the queue `ended` or not, whether it `tops_up`, as the queue
// of an endless smart playlist does, and whether a track comes after the
// current one
fn on_play(ended: Ended, tops_up: bool, next: bool) -> OnPlay {
    match ended {
        Ended::No => OnPlay::Play,
        Ended::PlayWaits => OnPlay::Wait,
        Ended::Stopped | Ended::RanOut if tops_up && !next => OnPlay::AskForTracks,
        Ended::Stopped | Ended::RanOut => OnPlay::StartOver,
    }
}

// Whether tracks added after the queue ended play: when Play waits for
// them, or when it ran out while playing and was `playing` as they were
// asked for, rather than asked for long after it ended
fn plays_on(ended: Ended, next: bool, playing: bool) -> bool {
    next && match ended {
        Ended::PlayWaits => true,
        Ended::RanOut => playing,
        Ended::No | Ended::Stopped => false,
    }
}

pub(crate) struct AudioPlayer {
    app_sender: Sender<ApplicationAction>,
    sender: Sender<PlaybackAction>,
    receiver: RefCell<Option<Receiver<PlaybackAction>>>,
    backend: GstBackend,
    controllers: Vec<Box<dyn Controller>>,
    queue: Queue,
    state: PlayerState,
    sleep_timer: SleepTimer,
    waveform_generator: WaveformGenerator,
    settings: gio::Settings,
    // Whether the last track of the queue played to its end, and how
    ended: Cell<Ended>,
    // How many times the music ran out at the end of the queue, see
    // `runs_out()`
    runs_out: Cell<u64>,
    // Whether the queue is selected and plays an endless smart playlist,
    // which picks more tracks when Play is pressed after it ended; set by
    // the window, see `Window::show_following()`
    tops_up: Cell<bool>,
    // The track the sleep timer runs out during, which is marked as such,
    // see `update_timer_track()`
    timer_track: RefCell<Option<Track>>,
    // How long the current track has been heard, for the smart playlists
    listens: RefCell<ListenTracker>,
    // The listens that ended, still being written, see `end_listen()`
    listens_writing: std::sync::Arc<ListensWriting>,
    // The tracks that failed to play one after the other, to stop rather
    // than go round a queue none of whose tracks plays, or go on through
    // one whose every track fails
    failed: RefCell<HashSet<Track>>,
    kept_volume: Rc<KeptVolume>,
    // The album whose cover the state shows, or is waiting for, see
    // `show_cover()`
    shown_cover: RefCell<Option<AlbumCover>>,
    cover_pending: Cell<bool>,
    // The next track's album, whose cover is read ahead with its large
    // texture, which is none until it's read
    next_cover: RefCell<Option<(AlbumCover, Option<gdk::Texture>)>>,
    // The asks for the covers of those two, see `take_back_cover_asks()`
    cover_asks: RefCell<Vec<(AlbumCover, PlayerAsk)>>,
}

// The colors of an album's cover, once it's read
fn cover_theme(cover: &AlbumCover) -> Option<crate::cover_theme::CoverTheme> {
    cover.info().map(CoverInfo::theme)
}

impl fmt::Debug for AudioPlayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioPlayer").finish()
    }
}

impl AudioPlayer {
    pub(crate) fn new(app_sender: Sender<ApplicationAction>) -> Rc<Self> {
        let (sender, r) = async_channel::unbounded();
        let receiver = RefCell::new(Some(r));

        let mut controllers: Vec<Box<dyn Controller>> = Vec::new();

        let mpris_controller = MprisController::new(sender.clone(), app_sender.clone());
        controllers.push(Box::new(mpris_controller));

        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        controllers.push(Box::new(TrayController::new(
            sender.clone(),
            app_sender.clone(),
        )));

        // It needs a registered application, which a test's player lacks
        if !cfg!(test) {
            controllers.push(Box::new(InhibitController::new()));
        }

        let waveform_generator = WaveformGenerator::new();
        controllers.push(Box::new(waveform_generator.clone()));

        let sleep_timer = SleepTimer::new(sender.clone());

        let backend = GstBackend::new(sender.clone());

        let queue = Queue::default();
        let state = PlayerState::default();

        // PulseAudio only restores the volume when the first track plays;
        // given one, it keeps it. Until a volume is saved, PulseAudio's
        // stays, rather than the default
        let settings = utils::settings_manager();
        let kept_volume = KeptVolume::default();
        if settings.user_value("volume").is_some() {
            let volume = settings.double("volume");
            state.set_volume(volume);
            backend.set_volume(volume);
            kept_volume
                .unmuted
                .replace(UnmutedVolume::starting_at(volume, Instant::now()));
        }

        let repeat_mode = RepeatMode::from(settings.enum_("repeat-mode"));
        queue.set_repeat_mode(repeat_mode);
        for c in &controllers {
            c.set_repeat_mode(repeat_mode);
        }

        let res = Rc::new(Self {
            app_sender,
            sender,
            receiver,
            backend,
            controllers,
            queue,
            state,
            sleep_timer,
            waveform_generator,
            settings,
            ended: Cell::new(Ended::No),
            runs_out: Cell::new(0),
            tops_up: Cell::new(false),
            timer_track: RefCell::default(),
            listens: RefCell::default(),
            listens_writing: std::sync::Arc::default(),
            failed: RefCell::default(),
            kept_volume: Rc::new(kept_volume),
            shown_cover: RefCell::default(),
            cover_pending: Cell::new(false),
            next_cover: RefCell::default(),
            cover_asks: RefCell::default(),
        });

        let player = Rc::downgrade(&res);
        cover_reader::connect_read(move |read| {
            if let Some(player) = player.upgrade() {
                player.cover_read(read);
                player.take_back_cover_asks();
            }
        });

        res.setup_channel();
        res.setup_next_track();
        res.setup_timer_track();
        res.setup_preamp();
        res.setup_volume();

        res
    }

    // Gives the backend the pre-amp of ReplayGain, and again whenever it
    // changes
    fn setup_preamp(self: &Rc<Self>) {
        self.backend
            .set_preamp(self.settings.double("replaygain-preamp"));
        self.settings.connect_changed(
            Some("replaygain-preamp"),
            clone!(
                #[weak(rename_to = this)]
                self,
                move |settings, key| this.backend.set_preamp(settings.double(key))
            ),
        );
    }

    // Tells the controllers the volume, and again whenever it changes
    fn setup_volume(self: &Rc<Self>) {
        self.tell_volume();
        self.state.connect_volume_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.tell_volume()
        ));
    }

    fn tell_volume(&self) {
        let volume = self.state.volume();
        for c in &self.controllers {
            c.set_volume(volume);
        }
    }

    // Tells the backend and the controllers about the next track whenever
    // it could change
    fn setup_next_track(self: &Rc<Self>) {
        self.queue.model().connect_items_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _, _| this.update_next_track()
        ));
        self.queue.connect_current_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.update_next_track()
        ));
        self.queue.connect_repeat_mode_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |queue| {
                this.update_next_track();
                if let Err(e) = this
                    .settings
                    .set_enum("repeat-mode", queue.repeat_mode().into())
                {
                    error!("Unable to save the repeat mode: {e}");
                }
            }
        ));
        self.sleep_timer.connect_finishing_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.update_next_track()
        ));
        self.queue.connect_stop_after_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.update_next_track()
        ));
    }

    // The music stops at the end of the track for the sleep timer or the
    // track's mark, so the next one isn't handed over. The backend gets the
    // tracks after it too, while each goes on from the one before it in
    // the same file, as the tracks of a CUE sheet do: it decides where the
    // audio ends ahead of what's heard, see `GstBackend::set_upcoming()`
    fn update_next_track(&self) {
        let next_pos = self.queue.peek_next_pos();
        for c in &self.controllers {
            c.set_can_go_next(next_pos.is_some());
        }

        self.update_can_go_previous();

        let source_at = |pos| Some(self.source_at(pos, &self.queue.track_at(pos)?));
        let next = next_pos
            .filter(|_| !self.stops_at_track_end())
            .and_then(source_at);
        let mut then: Vec<TrackSource> = Vec::new();
        if let Some(next) = &next {
            for source in self.queue.positions_after_next().map_while(source_at) {
                if !source.goes_on_from(then.last().unwrap_or(next)) {
                    break;
                }
                then.push(source);
            }
        }
        self.backend.set_upcoming(next, then);
        self.read_next_cover();
        self.take_back_cover_asks();
    }

    // Shows the cover of the player's track. The large texture isn't kept
    // with the album, so it's read for the player, before the rows'
    // covers, unless it was read ahead as the next track's; until it's
    // read, the cover shown before stays, with its colors, rather than the
    // placeholder for a moment, which would restyle the window twice
    fn show_cover(&self, track: Option<&Track>) {
        let Some((track, cover)) = track.and_then(|track| Some((track, track.album_cover()?)))
        else {
            self.shown_cover.take();
            self.cover_pending.set(false);
            self.next_cover.take();
            self.state.set_cover(None, None);
            self.take_back_cover_asks();
            return;
        };
        let shown = self.shows_cover(&cover);
        let mut ask = false;
        if !shown || !(self.cover_pending.get() || self.state.cover().is_some()) {
            self.shown_cover.replace(Some(cover.clone()));
            let ahead = self
                .next_cover
                .borrow()
                .as_ref()
                .filter(|(next, _)| next.same(&cover))
                .map(|(_, texture)| texture.clone());
            self.cover_pending.set(false);
            if cover.known() == Some(false) {
                self.state.set_cover(None, None);
            } else if let Some(Some(texture)) = ahead {
                self.state.set_cover(Some(texture), cover_theme(&cover));
            } else {
                self.cover_pending.set(true);
                // Unless it's being read ahead already
                ask = ahead.is_none();
            }
        }

        if ask {
            self.ask_cover(track, &cover);
        } else if self.cover_pending.get() {
            // Read for another track of the album, as the next one, whose
            // file can fail where this one's doesn't
            cover_reader::player_went_on(track, &cover);
        }
        self.read_next_cover();
        self.take_back_cover_asks();
    }

    // Reads the next track's cover ahead, with its large texture, when its
    // album isn't the one shown: the next album's cover then shows as its
    // first track starts, as it did when every cover was read as the queue
    // loaded. Not while the cover shown is read: the player's asks are read
    // last first, so the next track's would come before it, even the one
    // read ahead that's shown now. It's asked once that's read, see
    // `cover_read()`. What was read ahead for another album goes, and its
    // ask is taken back
    fn read_next_cover(&self) {
        // The queue goes on to its next track before the player shows it,
        // whose cover is the one read ahead: the one after is read ahead
        // once it's taken, see `show_cover()`
        let current = self
            .queue
            .current_track_index()
            .and_then(|pos| self.queue.track_at(pos));
        if current != self.state.track() {
            return;
        }
        let next = self.queue.peek_next_track().and_then(|track| {
            let cover = track.album_cover()?;
            Some((track, cover))
        });
        let Some((track, cover)) =
            next.filter(|(_, cover)| !self.shows_cover(cover) && cover.known() != Some(false))
        else {
            self.next_cover.take();
            return;
        };
        let asked = self
            .next_cover
            .borrow()
            .as_ref()
            .filter(|(next, _)| next.same(&cover))
            .map(|(_, texture)| texture.is_none());
        if let Some(reading) = asked {
            // Read for another track of the album, one that was next before
            // it was moved or removed, whose file can fail where this one's
            // doesn't
            if reading {
                cover_reader::player_went_on(&track, &cover);
            }
            return;
        }
        if self.cover_pending.get() {
            self.next_cover.take();
            return;
        }
        self.next_cover.replace(Some((cover.clone(), None)));
        self.ask_cover(&track, &cover);
    }

    // Whether the cover is the album's the player shows, or waits for
    fn shows_cover(&self, cover: &AlbumCover) -> bool {
        self.shown_cover
            .borrow()
            .as_ref()
            .is_some_and(|shown| shown.same(cover))
    }

    fn ask_cover(&self, track: &Track, cover: &AlbumCover) {
        let ask = PlayerAsk::new();
        self.cover_asks
            .borrow_mut()
            .push((cover.clone(), ask.clone()));
        track.want_cover_now(&ask);
    }

    // Takes back the asks for the covers the player doesn't wait for
    // anymore, as when Next is held down: those of the tracks it went past
    // would otherwise each be read before the rows' covers, and the one it
    // stops at after them
    fn take_back_cover_asks(&self) {
        let shown = self
            .shown_cover
            .borrow()
            .clone()
            .filter(|_| self.cover_pending.get());
        let next = self
            .next_cover
            .borrow()
            .as_ref()
            .filter(|(_, texture)| texture.is_none())
            .map(|(cover, _)| cover.clone());
        let waits =
            |cover: &AlbumCover| [&shown, &next].into_iter().flatten().any(|c| c.same(cover));
        let (kept, gone): (Vec<_>, Vec<_>) = self
            .cover_asks
            .take()
            .into_iter()
            .partition(|(cover, _)| waits(cover));
        // Of two asks for one album's cover, as the one shown before and
        // the next one's, only the last one is read: the reader answers both
        // only while it reads the album, and the earlier one would read it
        // again once that's done. Its wait is the last one's, which it
        // keeps, see `PlayerAsk::withdraw()`
        let mut last: Vec<(AlbumCover, PlayerAsk)> = Vec::with_capacity(kept.len());
        for (cover, ask) in kept.into_iter().rev() {
            if last.iter().any(|(later, _)| later.same(&cover)) {
                ask.withdraw();
            } else {
                last.push((cover, ask));
            }
        }
        last.reverse();
        self.cover_asks.replace(last);
        for (cover, ask) in gone {
            cover_reader::take_back(&cover, &ask);
        }
    }

    // A cover was read, which can be the player's or the next track's. A
    // read that failed answers the player's ask only if it was the
    // player's: a row's file can fail while the player's is still read
    fn cover_read(&self, read: &CoverRead) {
        let answered = read.texture.is_some() || read.now || read.cover.known() == Some(false);
        let ahead = answered
            && (self.next_cover.borrow().as_ref())
                .is_some_and(|(cover, _)| cover.same(&read.cover));
        // Read ahead from the file of another track of the next one's
        // album, as when the player showed that one before: it's read again
        // from the next one's, as for the cover shown below, rather than
        // not read ahead, which would leave the one shown before up while
        // the next one plays, as it waits for the read ahead
        let retry = (ahead && read.texture.is_none() && read.cover.known() == Some(true))
            .then(|| self.queue.peek_next_track())
            .flatten()
            .filter(|track| {
                track
                    .album_cover()
                    .is_some_and(|cover| cover.same(&read.cover))
                    && track
                        .audio_file()
                        .path()
                        .is_some_and(|path| path != read.path)
            });
        if let Some(track) = retry {
            self.ask_cover(&track, &read.cover);
        } else if ahead {
            self.next_cover.replace(
                read.texture
                    .clone()
                    .map(|texture| (read.cover.clone(), Some(texture))),
            );
        }

        let shown = self.shows_cover(&read.cover);
        // A cover that failed for the player can still come from a row's
        let missing = self.state.cover().is_none() && read.texture.is_some();
        let shows = shown && answered && (self.cover_pending.get() || missing);
        if let Some(texture) = read.texture.as_ref().filter(|_| shows || ahead) {
            self.write_cover_file(&read.cover, texture);
        }
        if !shows {
            return;
        }
        // Read from the file of another track of the album, whose read
        // started before the player went on to this one, as the next
        // track's: that file can be gone while this one's is there. The
        // reader only tries other files while the album's cover isn't known
        if read.texture.is_none()
            && read.cover.known() == Some(true)
            && let Some(track) = self.state.track()
            && track
                .audio_file()
                .path()
                .is_some_and(|path| path != read.path)
        {
            self.ask_cover(&track, &read.cover);
            return;
        }
        self.cover_pending.set(false);
        let theme = read.texture.as_ref().and(cover_theme(&read.cover));
        self.state.set_cover(read.texture.clone(), theme);
        // For MPRIS, which has the file of the cover if it was written
        // before, else once it is, see `cover_file_written()`
        if let Some(track) = self.state.track() {
            for c in &self.controllers {
                c.update_cover(&track);
            }
        }
        // Then the next track's, see `read_next_cover()`
        self.read_next_cover();
    }

    // Writes the file of a cover that the player shows or read ahead, for
    // MPRIS, unless it was written, see `CoverCache::write_file()`. It's
    // written as it's read ahead, so that it's there as the next track
    // starts
    fn write_cover_file(&self, cover: &AlbumCover, texture: &gdk::Texture) {
        if cover.file_tried() {
            return;
        }
        let (cover, texture) = (cover.clone(), texture.clone());
        let sender = self.sender.clone();
        gio::spawn_blocking(move || {
            CoverCache::write_file(&cover, &texture, &cover_cache::cache_dir());
            if let Err(e) = sender.try_send(PlaybackAction::CoverFileWritten(cover)) {
                error!("Failed to send CoverFileWritten: {e}");
            }
        });
    }

    // MPRIS takes the file of the cover of the track shown, once it's
    // written
    fn cover_file_written(&self, cover: &AlbumCover) {
        let Some(track) = self
            .state
            .track()
            .filter(|track| track.has_cover_slot(cover))
        else {
            return;
        };
        for c in &self.controllers {
            c.update_cover(&track);
        }
    }

    // Tells the controllers whether Previous would do anything, which goes
    // by the position too, as it can start the first track over
    fn update_can_go_previous(&self) {
        let can_go_previous = self.state.track().is_some()
            && (self.state.position() >= PREVIOUS_RESTARTS_AFTER || !self.queue.is_first_track());
        for c in &self.controllers {
            c.set_can_go_previous(can_go_previous);
        }
    }

    // Whether the music stops at the end of the current track: the sleep
    // timer ran out and waits for its end, or the track is the one marked
    // to stop after. Repeating the track doesn't continue it either. The
    // track is the queue's, as it goes on to the next one before the state
    // shows it, and the mark is the queue's, see `Queue::stop_after`
    fn stops_at_track_end(&self) -> bool {
        self.sleep_timer.finishing() || self.queue.stops_after_current()
    }

    // Follows the track the sleep timer runs out during, see
    // `update_timer_track()`: each second while it counts down, which also
    // catches up with seeks and with changes to the queue's tracks, rather
    // than at each of those, as a scan that retags a long queue changes it
    // one track at a time; and at once when the timer starts or stops,
    // another track is current, the queue repeats otherwise, or another
    // track is marked to stop after
    fn setup_timer_track(self: &Rc<Self>) {
        for property in ["active", "remaining", "finishing", "finish-track"] {
            self.sleep_timer.connect_notify_local(
                Some(property),
                clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |_, _| this.update_timer_track()
                ),
            );
        }
        for property in ["current", "repeat-mode", "stop-after"] {
            self.queue.connect_notify_local(
                Some(property),
                clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |_, _| this.update_timer_track()
                ),
            );
        }
    }

    // Marks the track that plays when the sleep timer runs out, as the
    // queue goes on from where Play would go on from, as if it plays from
    // now on, also while it's paused; see `plays_from()` and
    // `Queue::track_playing_in()`. Once the timer ran out with Finish Last
    // Track, it's the current track. The track marked also says whether the
    // music stops at its end, see `Track::timer_finishes`
    fn update_timer_track(&self) {
        let timer = &self.sleep_timer;
        let track = if !timer.active() {
            None
        } else if timer.finishing() {
            self.queue.current()
        } else {
            self.plays_from().and_then(|(from, elapsed)| {
                self.queue
                    .track_playing_in(from, elapsed, Duration::from_secs(timer.remaining()))
            })
        };
        let old = self.timer_track.replace(track.clone());
        if old != track
            && let Some(old) = old
        {
            old.set_timer_stops_in(false);
            old.set_timer_finishes(false);
        }
        if let Some(track) = track {
            track.set_timer_finishes(timer.finishing() || timer.finish_track());
            track.set_timer_stops_in(true);
        }
    }

    // Where the queue goes on from when Play is pressed, see `on_play()`,
    // and how far into that track: where the current track is, or the start
    // of the first track that can play when none is current; once the
    // queue ended, the start of the track it starts over from, see
    // `start_over()`; and nowhere that's known yet while Play would wait for
    // more tracks of an endless smart playlist. Another track can be
    // current in the queue before the state shows it, which still has the
    // position of the one before, so the position only counts for the
    // track it's of, as in `Window::show_queue_time()`
    fn plays_from(&self) -> Option<(u32, Duration)> {
        let queue = &self.queue;
        let next = queue.peek_next_pos();
        match on_play(self.ended.get(), self.tops_up.get(), next.is_some()) {
            OnPlay::Play => {
                let Some(current) = queue.current_track_index() else {
                    return Some((queue.playable_from(0)?, Duration::ZERO));
                };
                let shown = queue
                    .current()
                    .is_some_and(|track| self.state.track().as_ref() == Some(&track));
                let elapsed = if shown {
                    self.state.position_time()
                } else {
                    Duration::ZERO
                };
                Some((current, elapsed))
            }
            OnPlay::StartOver => Some((next.or_else(|| queue.playable_from(0))?, Duration::ZERO)),
            OnPlay::AskForTracks | OnPlay::Wait => None,
        }
    }

    fn setup_channel(self: &Rc<Self>) {
        let receiver = self.receiver.borrow_mut().take().unwrap();

        glib::MainContext::default().spawn_local(clone!(
            #[strong(rename_to = this)]
            self,
            async move {
                use futures::prelude::*;

                let mut receiver = std::pin::pin!(receiver);
                while let Some(action) = receiver.next().await {
                    this.process_action(action);
                }
            }
        ));
    }

    fn process_action(&self, action: PlaybackAction) {
        match action {
            PlaybackAction::Play => self.set_playback_state(PlaybackState::Playing),
            PlaybackAction::Pause => self.set_playback_state(PlaybackState::Paused),
            PlaybackAction::Stop => self.stop(),
            PlaybackAction::SkipPrevious => self.skip_previous(),
            PlaybackAction::SkipNext => self.skip_next(),
            // Those of a track before the one loaded last, which can come in
            // the turn of the main loop that loaded it, aren't this one's,
            // as for `track_advanced()`
            PlaybackAction::UpdatePosition(generation, pos, notify) => {
                if generation == self.backend.generation() {
                    self.position_reported(pos, notify);
                }
            }
            PlaybackAction::VolumeChanged(vol) => self.update_volume(vol),
            PlaybackAction::SetVolume(vol) => self.set_volume(vol),
            PlaybackAction::StepVolume(steps) => self.step_volume(steps),
            PlaybackAction::PlayNext(generation) => {
                if generation == self.backend.generation() {
                    self.play_next();
                }
            }
            PlaybackAction::TrackAdvanced(generation, uri) => self.track_advanced(generation, &uri),
            PlaybackAction::TrackLoaded => self.backend.loaded(),
            PlaybackAction::TrackFailed(generation, handed) => {
                self.track_failed(generation, handed);
            }
            PlaybackAction::SleepTimerExpired => self.sleep_timer_expired(),
            PlaybackAction::ListenRecorded(uri) => self.listen_recorded(&uri),
            PlaybackAction::CoverFileWritten(cover) => self.cover_file_written(&cover),
            PlaybackAction::Raise => self.present(),
            PlaybackAction::Repeat(mode) => self.update_repeat_mode(mode),
            PlaybackAction::Seek(offset) => self.seek_offset(offset),
            PlaybackAction::SeekTo(position) => self.seek_position_abs(position),
        }
    }

    fn set_playback_state(&self, state: PlaybackState) {
        if state == PlaybackState::Playing {
            let next = self.queue.peek_next_track().is_some();
            match on_play(self.ended.get(), self.tops_up.get(), next) {
                OnPlay::Play => (),
                OnPlay::StartOver => {
                    self.set_ended(Ended::No);
                    self.start_over();
                }
                // The window answers with `play_on()` or `no_more_tracks()`,
                // maybe right away, from inside this call, so nothing is
                // done once it's asked
                OnPlay::AskForTracks => {
                    debug!("Waiting for more tracks before playing on");
                    self.set_ended(Ended::PlayWaits);
                    return;
                }
                OnPlay::Wait => return,
            }
        } else {
            self.set_ended(self.ended.get().stopped());
        }

        // Without a current track, the next one becomes current
        if self.state.track().is_none() {
            let Some(next_track) = self.queue.next_track() else {
                debug!("No tracks left");
                self.backend.set_track(None);
                self.clear_current_track();
                self.announce_state(PlaybackState::Stopped);
                return;
            };
            debug!("Next track: {}", next_track.uri());
            self.backend.set_track(Some(self.source_of(&next_track)));
            self.show_track(next_track);
        }

        self.announce_state(state);
        match state {
            PlaybackState::Playing => self.backend.play(),
            PlaybackState::Paused => self.backend.pause(),
            PlaybackState::Stopped => self.backend.stop(),
        }
    }

    // Shows the playback state, and tells the controllers about it
    fn announce_state(&self, state: PlaybackState) {
        self.state.set_playback_state(state);
        for c in &self.controllers {
            c.set_playback_state(state);
        }
    }

    // Loads a track in place of the current one, and shows it, playing it
    // if the one before was playing
    fn switch_to(&self, track: Track) {
        let was_playing = self.state.playing();
        if was_playing {
            self.set_playback_state(PlaybackState::Paused);
        }

        self.backend.set_track(Some(self.source_of(&track)));
        self.show_track(track);

        if was_playing {
            self.set_playback_state(PlaybackState::Playing);
        }
    }

    // Called at the end of a track
    fn play_next(&self) {
        let timer_ends = self.stops_at_track_end();
        if timer_ends {
            // Go on to the next track without playing it, so playing
            // again starts there. A countdown goes on, as it's not done
            // with: if it runs out while the music is paused, it turns off
            if self.sleep_timer.finishing() {
                self.sleep_timer.cancel();
            }
            // The mark has done its part
            if self.queue.stops_after_current() {
                self.queue.set_stop_after(None);
            }
            self.set_playback_state(PlaybackState::Paused);
        }

        // At the end of the queue, the track stays, at its end, until
        // playing again starts over
        if self.state.track().is_some() && self.queue.peek_next_track().is_none() {
            self.end_listen();
            self.set_playback_state(PlaybackState::Stopped);
            self.update_position(self.state.length(), true);
            self.set_ended(Ended::at_end(timer_ends));
            return;
        }

        self.skip_next();
    }

    // Called at each seek and track change: the controllers and the state
    // are only told when whether Play waits for tracks changes
    fn set_ended(&self, ended: Ended) {
        if ended == Ended::RanOut {
            self.runs_out.set(self.runs_out.get().wrapping_add(1));
        }
        let waits = ended == Ended::PlayWaits;
        if (self.ended.replace(ended) == Ended::PlayWaits) == waits {
            return;
        }
        // The controllers hear of it before the window, which can answer
        // from inside that call and set it again; told after, they'd hear
        // of the two in the wrong order
        for c in &self.controllers {
            c.set_waits_for_tracks(waits);
        }
        // Last, as the window can answer at once, see `set_playback_state()`
        self.state.set_wants_tracks(waits);
    }

    // How many times the music ran out at the end of the queue while it
    // played, for the window to tell whether it did since it asked for more
    // tracks, see `play_on()`
    pub(crate) fn runs_out(&self) -> u64 {
        self.runs_out.get()
    }

    // Whether the queue plays an endless smart playlist, see `tops_up`
    pub(crate) fn set_tops_up(&self, tops_up: bool) {
        self.tops_up.set(tops_up);
    }

    // Tracks were added after the queue ended, as an endless smart
    // playlist adds them: they play on when Play waits for them, or when the
    // queue ran out while it played, and was `playing` as they were asked
    // for, as if they'd come in time, see `plays_on()`
    pub(crate) fn play_on(&self, playing: bool) {
        let next = self.queue.peek_next_track().is_some();
        if plays_on(self.ended.get(), next, playing) {
            debug!("Playing on to the tracks added after the queue ended");
            // Which Play goes on to, see `on_play()`
            self.set_ended(Ended::Stopped);
            self.play();
        }
    }

    // No tracks came for Play to wait for, see `set_playback_state()`: the
    // queue starts over, as Play does after any queue ended. The window
    // calls it whenever it's done looking, so it does nothing unless Play
    // still waits
    pub(crate) fn no_more_tracks(&self) {
        if self.ended.get() == Ended::PlayWaits {
            debug!("No more tracks came, starting over");
            self.set_ended(Ended::No);
            self.start_over();
            self.set_playback_state(PlaybackState::Playing);
        }
    }

    // Goes on after the queue finished: to the track after the last one,
    // if tracks were added or it repeats since, or else to the first one
    // that can play, as the sleep timer expects, see `plays_from()`
    fn start_over(&self) {
        let first = self.queue.playable_from(0);
        if self.queue.peek_next_track().is_some() {
            self.skip_next();
        } else if let Some(first) = first
            && self.queue.current_track_index() != Some(first)
        {
            self.skip_to(first);
        } else {
            self.update_position(Duration::ZERO, true);
        }
    }

    // Goes to the first track that can play, if there is one
    pub(crate) fn skip_to_first(&self) {
        if let Some(first) = self.queue.playable_from(0) {
            self.skip_to(first);
        }
    }

    // The track and position to go on from in a later session
    pub(crate) fn resume_point(&self) -> Option<(Track, u64)> {
        if self.ended.get() != Ended::No {
            // The queue of an endless smart playlist goes on from its end,
            // see `resume_at()`
            if self.tops_up.get() {
                return Some((self.state.track()?, AT_END));
            }
            let first = self.queue.playable_from(0)?;
            return Some((self.queue.track_at(first)?, 0));
        }
        Some((self.state.track()?, self.state.position()))
    }

    // Follows the track that the backend went on to without a gap
    fn track_advanced(&self, generation: u64, uri: &str) {
        // The player loaded another track since
        if generation != self.backend.generation() {
            return;
        }

        // The queue changed after the track was handed over, or the music
        // stops at the end of the track, as the sleep timer ran out or the
        // track was marked since: go on as at the end of the track, loading
        // the track that comes next
        let follows = self.queue.peek_next_track().is_some_and(|t| t.uri() == uri);
        if !follows || self.stops_at_track_end() {
            self.play_next();
            return;
        }

        if let Some(current_track) = self.state.track() {
            current_track.set_playing(false);
        }
        if let Some(next_track) = self.queue.next_track() {
            debug!("Playing next (gapless): {}", next_track.uri());
            self.backend.confirm_switch(self.source_of(&next_track));
            self.show_track(next_track);
        }
    }

    // Skips a track that can't be played, e.g. its file is gone or there's
    // no decoder for it, after the window says so; `after_failure()` says
    // when it stops at the track instead
    fn track_failed(&self, generation: u64, handed: Option<String>) {
        // The player loaded another track since
        if generation != self.backend.generation() {
            return;
        }

        // The track handed over without a gap failed, rather than the one
        // shown, which ended. It's loaded like any next track, so that the
        // backend has it if playback stops there. If the queue changed
        // since it was handed over, it's no longer the next track, and the
        // shown one ended as when the handed track starts; so it did if the
        // music stops at its end, which only the shown track can say, as
        // its mark can have come after the hand-over: the music pauses at
        // the handed track, which Play tries again
        if let Some(id) = handed {
            if !self.queue.peek_next_track().is_some_and(|t| t.uri() == id)
                || self.stops_at_track_end()
            {
                self.play_next();
                return;
            }
            if let Some(next_track) = self.queue.next_track() {
                if let Some(current_track) = self.state.track() {
                    current_track.set_playing(false);
                }
                self.backend.set_track(Some(self.source_of(&next_track)));
                self.show_track(next_track);
            }
        }

        let Some(track) = self.state.track() else {
            return;
        };
        warn!("Unable to play {}", track.uri());
        self.state.emit_track_failed(&track);

        let (failures, next) = {
            let mut failed = self.failed.borrow_mut();
            failed.insert(track);
            let next = self
                .queue
                .peek_next_track()
                .is_some_and(|next_track| !failed.contains(&next_track));
            (failed.len(), next)
        };
        match after_failure(
            failures,
            next,
            self.state.playing(),
            self.stops_at_track_end(),
        ) {
            AfterFailure::Next => self.play_next_track(Queue::next_track),
            // As at the end of the track, where the music stops
            AfterFailure::EndForTimer => self.play_next(),
            AfterFailure::Stop => self.set_playback_state(PlaybackState::Stopped),
        }
    }

    // Shows the track as the one playing
    fn show_track(&self, track: Track) {
        self.set_ended(Ended::No);
        self.end_listen();
        self.listens
            .borrow_mut()
            .start(track.uri(), track.duration());
        for c in &self.controllers {
            c.set_track(&track);
        }
        track.set_playing(true);
        self.state.set_current_track(Some(track));
        self.show_cover(self.state.track().as_ref());
        // The controllers too, as a track that doesn't play yet reports
        // no position
        self.update_position(Duration::ZERO, false);
    }

    // Pausing keeps the position, to go on from there later
    fn sleep_timer_expired(&self) {
        if self.state.playing() && self.sleep_timer.finish_track() {
            self.sleep_timer.wait_for_track_end();
        } else {
            self.sleep_timer.cancel();
            // Nor do tracks still to come for a queue that ended start it
            self.set_ended(self.ended.get().stopped());
            self.pause();
        }
    }

    pub(crate) fn toggle_play(&self) {
        if self.queue.is_empty() {
            return;
        }

        if self.state.playing() {
            self.set_playback_state(PlaybackState::Paused);
        } else if self.ended.get() == Ended::PlayWaits {
            // Pressed again, the button shows Pause while Play waits
            self.set_ended(Ended::Stopped);
        } else {
            self.set_playback_state(PlaybackState::Playing);
        }
    }

    pub(crate) fn play(&self) {
        if !self.state.playing() {
            self.set_playback_state(PlaybackState::Playing);
        }
    }

    pub(crate) fn pause(&self) {
        if self.state.playing() {
            self.set_playback_state(PlaybackState::Paused);
        }
    }

    // Playing again starts the track over, so the position goes back too;
    // the end of the queue stops too, but keeps the track at its end
    pub(crate) fn stop(&self) {
        self.set_playback_state(PlaybackState::Stopped);
        self.update_position(Duration::ZERO, true);
    }

    pub(crate) fn skip_previous(&self) {
        if self.queue.is_empty() {
            return;
        }

        if let Some(current_track) = self.state.track() {
            // We only skip to the previous track if we are
            // within a seek backward step, otherwise we just
            // restart the track
            if self.state.position() >= PREVIOUS_RESTARTS_AFTER {
                // Playing again plays this one, rather than going on after
                // the queue ended
                self.set_ended(Ended::No);
                self.show_start(self.backend.seek_start());
                return;
            }

            if self.queue.is_first_track() {
                return;
            }

            debug!("Marking '{}' as not playing", current_track.uri());
            current_track.set_playing(false);
        }

        if let Some(prev_track) = self.queue.previous_track() {
            debug!("Playing previous: {}", prev_track.uri());
            self.switch_to(prev_track);
        }
    }

    pub(crate) fn skip_next(&self) {
        // Nothing follows the last track, as the Next button is off there;
        // media keys get here too
        if self.state.track().is_some() && self.queue.peek_next_track().is_none() {
            return;
        }
        self.play_next_track(Queue::next_track);
    }

    // Goes on to the track that `next_track` picks in the queue, or stops
    // at the first track if there is none
    fn play_next_track(&self, next_track: impl FnOnce(&Queue) -> Option<Track>) {
        if self.queue.is_empty() {
            return;
        }

        if let Some(current_track) = self.state.track() {
            current_track.set_playing(false);
        }

        if let Some(next_track) = next_track(&self.queue) {
            debug!("Playing next (skip-next): {}", next_track.uri());
            self.switch_to(next_track);
        } else {
            self.skip_to_first();
            self.set_playback_state(PlaybackState::Stopped);
        }
    }

    pub(crate) fn skip_to(&self, pos: u32) {
        if pos >= self.queue.n_tracks() {
            return;
        }

        if Some(pos) == self.queue.current_track_index() {
            return;
        }

        if let Some(current_track) = self.state.track() {
            current_track.set_playing(false);
        }

        if let Some(track) = self.queue.skip_track(pos) {
            debug!("Playing next (skip-to): {}", track.uri());
            self.switch_to(track);
        } else {
            self.backend.set_track(None);
            self.clear_current_track();
            self.set_playback_state(PlaybackState::Stopped);
        }
    }

    fn seek(&self, offset: Duration, direction: SeekDirection) {
        self.set_ended(Ended::No);
        self.show_start(self.backend.seek(
            self.state.position_time(),
            self.state.length(),
            offset,
            direction,
        ));
    }

    // A track that hasn't played yet isn't moved, only the position it
    // will start at, which the backend doesn't report
    fn show_start(&self, start: Option<Duration>) {
        if let Some(position) = start {
            self.update_position(position, true);
        }
    }

    pub(crate) fn seek_backwards(&self) {
        self.seek(SEEK_STEP, SeekDirection::Backwards);
    }

    pub(crate) fn seek_forward(&self) {
        self.seek(SEEK_STEP, SeekDirection::Forward);
    }

    // By a number of microseconds, negative to go back
    pub(crate) fn seek_offset(&self, offset: i64) {
        let direction = if offset < 0 {
            SeekDirection::Backwards
        } else {
            SeekDirection::Forward
        };
        self.seek(Duration::from_micros(offset.unsigned_abs()), direction);
    }

    // Seeks to a share of the track, between seconds too, as a click on the
    // waveform can be; there's none of a track whose length isn't known,
    // which a seek to its start would have taken the place of
    pub(crate) fn seek_position_rel(&self, position: f64) {
        let duration = self.state.duration() as f64;
        if duration == 0.0 {
            return;
        }
        let pos = (duration * position).clamp(0.0, duration);
        self.set_ended(Ended::No);
        let pos = Duration::try_from_secs_f64(pos).unwrap_or_default();
        self.show_start(self.backend.seek_position(pos));
    }

    // Seeks to a time, which MPRIS and the lines of the lyrics ask for; in a
    // track whose length isn't known, as far as it goes, rather than to its
    // start
    pub(crate) fn seek_position_abs(&self, position: Duration) {
        let length = self.state.length();
        let pos = if length.is_zero() {
            position
        } else {
            position.min(length)
        };
        self.set_ended(Ended::No);
        self.show_start(self.backend.seek_position(pos));
    }

    // Shows the track paused at the position of the last session; the
    // backend only gets it ready when it plays
    pub(crate) fn resume_at(&self, position: u64) {
        let at_end = resumes_at_end(position, self.state.duration());
        // The queue of an endless smart playlist that ended stays at its
        // end, from which Play goes on to more of its tracks, see
        // `set_playback_state()`, also when some came after the music
        // stopped. Stopped there as when the track ends, see `play_next()`,
        // with the backend at the start, for the queue starting over
        if at_end && self.tops_up.get() {
            self.update_position(self.state.length(), false);
            self.set_ended(Ended::Stopped);
            self.announce_state(PlaybackState::Stopped);
            return;
        }
        let position = if at_end {
            // The queue finished in the last session, and starts over
            if self.queue.peek_next_track().is_none() {
                self.skip_to_first();
            }
            0
        } else {
            position
        };
        // Shown and saved right away
        let position = Duration::from_secs(position);
        self.update_position(position, false);
        if !position.is_zero() {
            self.backend.resume_at(position);
        }
        self.announce_state(PlaybackState::Paused);
    }

    pub(crate) fn queue(&self) -> &Queue {
        &self.queue
    }

    pub(crate) fn state(&self) -> &PlayerState {
        &self.state
    }

    pub(crate) fn sleep_timer(&self) -> &SleepTimer {
        &self.sleep_timer
    }

    pub(crate) fn waveform_generator(&self) -> &WaveformGenerator {
        &self.waveform_generator
    }

    fn clear_current_track(&self) {
        self.end_listen();
        self.listens.borrow_mut().clear();
        self.failed.borrow_mut().clear();
        // Finishing the last track for the sleep timer was about the track
        // that's gone
        self.sleep_timer.track_gone();
        self.state.set_current_track(None);
        self.show_cover(None);
        for c in &self.controllers {
            c.clear_track();
        }
        self.update_can_go_previous();
    }

    // Logs the listen to the current track, if it was heard long enough,
    // in the background, which quitting waits for, see
    // `wait_for_listens()`
    fn end_listen(&self) {
        if let Some(listen) = self.finish_listen() {
            let generation = play_stats::history_generation();
            let sender = self.sender.clone();
            let writing = self.listens_writing.start();
            gio::spawn_blocking(move || {
                let _writing = writing;
                if play_stats::record(&listen, generation).is_some()
                    && let Err(e) = sender.try_send(PlaybackAction::ListenRecorded(listen.uri))
                {
                    error!("Failed to send ListenRecorded: {e}");
                }
            });
        }
    }

    // The track can still be the current one, as it is when it repeats or
    // when the queue ended, and what was heard of it just changed; the stats
    // read as it became current can be from before the listen was saved
    fn listen_recorded(&self, uri: &str) {
        if self.state.track().is_some_and(|track| track.uri() == uri) {
            self.current_track_stats_changed();
        }
    }

    // Waits for the listens that ended to be written, at quit, as the
    // background stops with the process; `LISTENS_WAIT` at most
    pub(crate) fn wait_for_listens(&self) {
        if !self.listens_writing.wait(LISTENS_WAIT) {
            warn!("Quitting before the last listens were logged");
        }
    }

    // Logs the listen so far right away: on quitting, which wouldn't wait
    // for the background, and before a smart playlist reads the play
    // stats, so that the track playing counts. The listen goes on, as the
    // track can keep playing, as when the smart playlist was empty: when
    // it ends, it takes the place of the one saved, so that it's one
    // listen, and a play once. One too short to log yet keeps what was
    // heard
    pub(crate) fn save_listen(&self) {
        if !self.settings.boolean("keep-play-history") {
            return;
        }
        let Some(listen) = self.listens.borrow().so_far(play_stats::now()) else {
            return;
        };
        if let Some(row) = play_stats::record(&listen, play_stats::history_generation()) {
            self.listens.borrow_mut().saved_as(row);
            self.current_track_stats_changed();
        }
    }

    // What was heard of the current track doesn't count, as when the
    // history is cleared; what is heard from now on does
    pub(crate) fn forget_listen(&self) {
        self.listens.borrow_mut().finish(play_stats::now());
    }

    // The listen to the current track, unless no history is kept
    fn finish_listen(&self) -> Option<Listen> {
        let listen = self.listens.borrow_mut().finish(play_stats::now())?;
        self.settings.boolean("keep-play-history").then_some(listen)
    }

    // Tells the controllers that the current track was marked or unmarked
    // as a favorite, or that what was heard of it changed
    pub(crate) fn current_track_stats_changed(&self) {
        if let Some(track) = self.state.track() {
            for c in &self.controllers {
                c.update_stats(&track);
            }
        }
    }

    // Shows the new tags of the current track, after they were read again,
    // or its new file, once the queue followed a rename, which what's heard
    // of it from then on counts for, and which the backend plays, see
    // `GstBackend::replace_current()`
    pub(crate) fn current_track_changed(&self) {
        let Some(track) = self.state.track() else {
            return;
        };
        self.backend.replace_current(self.source_of(&track));
        self.listens.borrow_mut().follow(track.uri());
        self.state.track_changed();
        // Its album's cover is another one when it was read again
        self.show_cover(Some(&track));
        for c in &self.controllers {
            c.update_track(&track);
        }
    }

    // Where the backend says the track is. A report can still be on its way
    // when the player stops, and a stopped backend sends none that would
    // correct it, so the position would stay wrong and be saved, while Play
    // starts the track over
    fn position_reported(&self, position: Duration, notify: bool) {
        if !self.state.stopped() {
            self.update_position(position, notify);
        }
    }

    // The listens go by whole seconds
    fn update_position(&self, position: Duration, notify: bool) {
        self.state.set_position(position);
        let seconds = position.as_secs();
        // A track plays, so the ones that failed before it don't count
        if seconds > 0 && !self.failed.borrow().is_empty() {
            self.failed.borrow_mut().clear();
        }
        self.listens
            .borrow_mut()
            .advance(seconds, self.state.playing());

        for c in &self.controllers {
            c.set_position(position, notify);
        }
        self.update_can_go_previous();
    }

    // Takes in a volume from the backend or the user: shows it, saves it once
    // it stops changing, and follows it for the mute button
    fn update_volume(&self, volume: f64) {
        debug!("Updating volume to: {volume}");
        self.state.set_volume(volume);

        let volume = volume.clamp(0.0, 1.0);
        let kept = &self.kept_volume;
        kept.volume.set(Some(volume));
        kept.unmuted.borrow_mut().follow(volume, Instant::now());
        if let Some(source) = kept.source.take() {
            source.remove();
        }
        let source = glib::timeout_add_local_once(
            VOLUME_SAVE_DELAY,
            clone!(
                #[weak]
                kept,
                #[strong(rename_to = settings)]
                self.settings,
                move || {
                    kept.source.take();
                    kept.save(&settings);
                }
            ),
        );
        kept.source.replace(Some(source));
    }

    // Saves the volume right away, when quitting
    pub(crate) fn save_volume(&self) {
        if let Some(source) = self.kept_volume.source.take() {
            source.remove();
        }
        self.kept_volume.save(&self.settings);
    }

    // Shown right away, so that quick steps add up before the backend
    // reports the volume, and kept right away, as Dismas can quit before that
    pub(crate) fn set_volume(&self, volume: f64) {
        self.update_volume(volume);
        self.backend.set_volume(volume);
    }

    // Mutes, or goes back to the volume from before. Being muted only depends
    // on the volume, however it got there, so nothing can go out of step with
    // the slider, with MPRIS or with the volume saved at the last quit
    pub(crate) fn toggle_mute(&self) {
        let unmuted = &self.kept_volume.unmuted;
        if is_muted(self.state.volume()) {
            let stayed = unmuted.borrow().stayed;
            self.set_volume(stayed.unwrap_or_else(|| self.settings.double("unmuted-volume")));
        } else {
            unmuted.borrow_mut().keep_latest();
            self.set_volume(0.0);
        }
    }

    fn step_volume(&self, steps: i32) {
        self.set_volume((self.state.volume() + f64::from(steps) * VOLUME_STEP).clamp(0.0, 1.0));
    }

    // Tells the controllers about the shuffle button, which is the window's
    pub(crate) fn update_shuffle(&self, shuffled: bool, can_change: bool) {
        for c in &self.controllers {
            c.set_shuffle(shuffled, can_change);
        }
    }

    pub(crate) fn update_fullscreen(&self, fullscreen: bool, can_change: bool) {
        for c in &self.controllers {
            c.set_fullscreen(fullscreen, can_change);
        }
    }

    pub(crate) fn toggle_repeat_mode(&self) {
        let cur_mode = self.queue.repeat_mode();
        let new_mode = match cur_mode {
            RepeatMode::Consecutive => RepeatMode::RepeatAll,
            RepeatMode::RepeatAll => RepeatMode::RepeatOne,
            RepeatMode::RepeatOne => RepeatMode::Consecutive,
        };
        self.queue.set_repeat_mode(new_mode);

        for c in &self.controllers {
            c.set_repeat_mode(new_mode);
        }
    }

    fn update_repeat_mode(&self, repeat: RepeatMode) {
        if repeat != self.queue.repeat_mode() {
            self.queue.set_repeat_mode(repeat);

            for c in &self.controllers {
                c.set_repeat_mode(repeat);
            }
        }
    }

    fn present(&self) {
        if let Err(e) = self.app_sender.try_send(ApplicationAction::Present(None)) {
            error!("Unable to send Present: {e}");
        }
    }

    pub(crate) fn clear_queue(&self) {
        self.set_ended(Ended::No);
        self.stop();
        self.clear_current_track();
        self.queue.clear();
    }

    // Moves tracks together before another one, or to the end of the
    // queue, keeping the order they had
    pub(crate) fn move_tracks(&self, tracks: &[Track], before: Option<&Track>) {
        self.queue.move_tracks(tracks, before);
    }

    // Removes tracks from the queue. When the current track is one of
    // them, playback goes on from the first track after it that stays, as
    // repeating the track would keep playing it after it's gone; that's one
    // load into the backend, rather than one for each removed track after
    // it. Returns the runs of tracks removed, to put them back
    pub(crate) fn remove_tracks(&self, tracks: &[Track]) -> Vec<RemovedRun> {
        let removed: HashSet<&Track> = tracks.iter().collect();
        if let Some(current_track) = self.state.track().filter(|t| removed.contains(t)) {
            current_track.set_playing(false);
            if let Some(pos) = self.queue.following_except(&removed) {
                self.skip_to(pos);
            } else if let Some(pos) = self.queue.first_except(&removed) {
                // As at the end of the queue
                self.set_playback_state(PlaybackState::Stopped);
                self.skip_to(pos);
            } else {
                self.backend.set_track(None);
                self.clear_current_track();
                self.announce_state(PlaybackState::Stopped);
            }
        }

        let runs = self.queue.remove_tracks(tracks);

        if self.queue.is_empty() {
            self.clear_current_track();
        }
        runs
    }

    // What the backend plays for a track of the queue
    fn source_of(&self, track: &Track) -> TrackSource {
        match self.queue.position(track) {
            Some(position) => self.source_at(position, track),
            None => TrackSource::of(track, false),
        }
    }

    // The same for the track at `position`, without looking for it
    fn source_at(&self, position: u32, track: &Track) -> TrackSource {
        let at = |position| self.queue.playable_track(position);
        let album_order = plays_in_album_order(
            position.checked_sub(1).and_then(at).as_ref(),
            track,
            at(position + 1).as_ref(),
        );
        TrackSource::of(track, album_order)
    }

    pub(crate) fn set_replaygain(&self, replaygain: ReplayGainMode) {
        self.backend.set_replaygain(replaygain);
    }

    pub(crate) fn replaygain_available(&self) -> bool {
        self.backend.replaygain_available()
    }
}

// Whether a track plays as part of its album, for the automatic ReplayGain:
// the track before it or the one after it in the queue is from the same
// release, in the order of the album
pub(super) fn plays_in_album_order(
    previous: Option<&Track>,
    track: &Track,
    next: Option<&Track>,
) -> bool {
    previous.is_some_and(|previous| track.continues_album(previous))
        || next.is_some_and(|next| next.continues_album(track))
}

#[cfg(test)]
mod tests {
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    use super::*;
    use crate::audio::gst_backend::Heard;

    // The tests that build a player play the tracks of a CUE sheet in real
    // time, to a sink that lags behind as a sound server does. A player
    // opens the settings and the play statistics, so they refuse to run
    // unless both are kept out of the user's; each builds a player, so run
    // each alone:
    //
    //   tmp=$(mktemp -d) && mkdir $tmp/schemas
    //   glib-compile-schemas --targetdir=$tmp/schemas data
    //   env HOME=$tmp XDG_DATA_HOME=$tmp/data XDG_CONFIG_HOME=$tmp/config \
    //       XDG_CACHE_HOME=$tmp/cache TMPDIR=$tmp \
    //       GSETTINGS_SCHEMA_DIR=$tmp/schemas GSETTINGS_BACKEND=memory \
    //       cargo test -- --ignored --exact audio::player::tests::<name>
    fn isolated_player() -> (Rc<AudioPlayer>, Arc<Mutex<Heard>>, PathBuf) {
        let isolated = glib::user_data_dir().starts_with(std::env::temp_dir())
            && std::env::var("GSETTINGS_BACKEND").as_deref() == Ok("memory");
        assert!(isolated, "run it as the comment above says");
        crate::audio::init_gstreamer().unwrap();
        let settings = utils::settings_manager();
        settings.set_boolean("show-waveform", false).unwrap();
        settings.set_boolean("keep-play-history", false).unwrap();
        let (app_sender, app_receiver) = async_channel::unbounded();
        std::mem::forget(app_receiver);
        let player = AudioPlayer::new(app_sender);
        let heard = player.backend.use_lagging_sink();
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cue-XXXXXX")).unwrap();
        (player, heard, dir)
    }

    // The tracks of a CUE sheet over a silent WAV file of `seconds`
    fn cue_tracks(dir: &Path, seconds: u32, starts: &[&str]) -> Vec<Track> {
        utils::write_test_wav(&dir.join("Album.wav"), seconds);
        let mut sheet = String::from("FILE \"Album.wav\" WAVE\n");
        for (i, start) in starts.iter().enumerate() {
            sheet += &format!("TRACK {:02} AUDIO\nINDEX 01 {start}\n", i + 1);
        }
        let cue = dir.join("Album.cue");
        std::fs::write(&cue, sheet).unwrap();
        let loaded = crate::audio::load_tracks(vec![gio::File::for_path(&cue)], true);
        let tracks: Vec<Track> = loaded
            .recv_blocking()
            .unwrap()
            .into_iter()
            .map(Track::new)
            .collect();
        assert_eq!(tracks.len(), starts.len());
        tracks
    }

    // Runs the main context until the player stops; and what it showed
    // meanwhile, which of `tracks` and at which position
    fn shown_until_stopped(player: &AudioPlayer, tracks: &[Track]) -> Vec<(usize, Duration)> {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut shown = Vec::new();
        let mut started = false;
        while !(started && player.state.stopped()) {
            assert!(Instant::now() < deadline, "it didn't stop");
            while context.iteration(false) {}
            started |= player.state.playing();
            if let Some(track) = player.state.track()
                && let Some(i) = tracks.iter().position(|t| *t == track)
            {
                shown.push((i, player.state.position_time()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        shown
    }

    // Whether the player showed the track no further than its length
    fn kept_within(shown: &[(usize, Duration)], i: usize, track: &Track) -> bool {
        let end = track.length() + Duration::from_millis(300);
        shown
            .iter()
            .filter(|(shown, _)| *shown == i)
            .all(|(_, position)| *position <= end)
    }

    // The last track queued is the next part of a CUE sheet's file, shorter
    // than the sink's lag, and the file goes on after it: the player shows
    // it once it's heard, and the music stops at its end
    #[test]
    #[ignore = "plays in real time, in an isolated folder: see above"]
    fn a_short_last_part_of_a_file_is_shown_and_ends_the_music() {
        let (player, heard, dir) = isolated_player();
        // 0–3 s, 3–3.5 s, and the rest, which isn't queued
        let tracks = cue_tracks(&dir, 8, &["00:00:00", "00:03:00", "00:03:38"]);
        player.queue.add_tracks(&tracks[..2]);
        player.skip_to(0);
        player.play();
        let shown = shown_until_stopped(&player, &tracks);

        let heard = *heard.lock().unwrap();
        let end = gst::ClockTime::try_from(tracks[1].segment().1.unwrap()).unwrap();
        assert!(heard.reached <= end + gst::ClockTime::MSECOND, "{heard:?}");
        // Once, not loaded again at the end of the stream
        assert!(
            heard.total < end + gst::ClockTime::from_mseconds(250),
            "{heard:?}"
        );
        assert!(kept_within(&shown, 0, &tracks[0]), "{shown:?}");
        assert!(shown.iter().any(|(i, _)| *i == 1), "{shown:?}");
        assert_eq!(player.state.track().as_ref(), Some(&tracks[1]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    // The next part of a CUE sheet's file is queued once the audio was cut
    // at the end of the last track queued, which the sink still plays: the
    // end of the stream loads it, and it plays
    #[test]
    #[ignore = "plays in real time, in an isolated folder: see above"]
    fn the_next_part_of_a_file_queued_after_the_cut_plays() {
        let (player, heard, dir) = isolated_player();
        // 0–3 s, 3–8 s
        let tracks = cue_tracks(&dir, 8, &["00:00:00", "00:03:00"]);
        player.queue.add_tracks(&tracks[..1]);
        player.skip_to(0);
        player.play();
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while player.state.position_time() < Duration::from_millis(1800) {
            assert!(Instant::now() < deadline, "it didn't play");
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
        player.queue.add_tracks(&tracks[1..]);
        let shown = shown_until_stopped(&player, &tracks);

        let heard = *heard.lock().unwrap();
        assert_eq!(heard.reached, gst::ClockTime::from_seconds(8), "{heard:?}");
        assert!(heard.total.mseconds().abs_diff(8000) < 100, "{heard:?}");
        assert!(kept_within(&shown, 0, &tracks[0]), "{shown:?}");
        assert_eq!(player.state.track().as_ref(), Some(&tracks[1]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Albums of one silent WAV file each, in folders of their own, with
    // their covers beside them
    fn albums_with_covers(dir: &Path, names: &[&str]) -> Vec<Track> {
        let files = names
            .iter()
            .map(|name| {
                let folder = dir.join(name);
                std::fs::create_dir(&folder).unwrap();
                let file = folder.join("01.wav");
                utils::write_test_wav(&file, 2);
                image::RgbImage::from_pixel(8, 8, image::Rgb([200, 40, 40]))
                    .save(folder.join("cover.png"))
                    .unwrap();
                gio::File::for_path(file)
            })
            .collect();
        let loaded = crate::audio::load_tracks(files, true);
        let mut tracks: Vec<Track> = std::iter::from_fn(|| loaded.recv_blocking().ok())
            .flatten()
            .map(Track::new)
            .collect();
        tracks.sort_by_key(Track::uri);
        assert_eq!(tracks.len(), names.len());
        assert!(tracks.iter().all(|track| track.album_cover().is_some()));
        tracks
    }

    // Takes the covers read, as the main loop does in the app, until
    // `done`, after a few of them at most
    fn read_covers_until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..4 {
            if done() {
                return;
            }
            cover_reader::take_read();
        }
        assert!(done(), "{what}");
    }

    fn next_cover_of(player: &AudioPlayer) -> Option<(AlbumCover, bool)> {
        (player.next_cover.borrow().as_ref())
            .map(|(cover, texture)| (cover.clone(), texture.is_some()))
    }

    // The next track's cover is read ahead once the one shown is, as the
    // player's asks are read last first, and goes once the track isn't
    // next anymore, with its ask
    #[test]
    #[ignore = "plays in real time, in an isolated folder: see above"]
    fn the_next_cover_is_read_after_the_one_shown_while_it_is_next() {
        let (player, _, dir) = isolated_player();
        let tracks = albums_with_covers(&dir, &["A", "B", "C"]);
        let cover = |i: usize| tracks[i].album_cover().unwrap();
        player.queue.add_tracks(&tracks);
        player.skip_to(0);
        assert!(player.cover_pending.get());
        assert!(next_cover_of(&player).is_none());
        let asked = |cover: &AlbumCover| {
            (player.cover_asks.borrow().iter()).any(|(asked, _)| asked.same(cover))
        };
        assert!(asked(&cover(0)) && !asked(&cover(1)));

        read_covers_until("the covers weren't read", || {
            next_cover_of(&player).is_some_and(|(_, read)| read)
        });
        assert!(player.state.cover().is_some());
        assert!(next_cover_of(&player).unwrap().0.same(&cover(1)));

        // Neither B nor C is next once both are taken out
        player.queue.remove_tracks(&tracks[1..]);
        assert!(next_cover_of(&player).is_none());
        assert!(!asked(&cover(1)) && !asked(&cover(2)));

        // Nor once the queue is cleared
        player.queue.add_tracks(&tracks[1..]);
        read_covers_until("B's cover wasn't read ahead", || {
            next_cover_of(&player).is_some_and(|(_, read)| read)
        });
        player.clear_queue();
        assert!(next_cover_of(&player).is_none());
        assert!(player.cover_asks.borrow().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // An album of two tracks, whose cover is beside them
    fn album_of_two(dir: &Path) -> Vec<Track> {
        let folder = dir.join("B");
        std::fs::create_dir(&folder).unwrap();
        image::RgbImage::from_pixel(8, 8, image::Rgb([40, 40, 200]))
            .save(folder.join("cover.png"))
            .unwrap();
        let files = ["01.wav", "02.wav"].map(|name| {
            utils::write_test_wav(&folder.join(name), 2);
            gio::File::for_path(folder.join(name))
        });
        let loaded = crate::audio::load_tracks(files.to_vec(), true);
        let mut tracks: Vec<Track> = std::iter::from_fn(|| loaded.recv_blocking().ok())
            .flatten()
            .map(Track::new)
            .collect();
        tracks.sort_by_key(Track::uri);
        let cover = tracks[0].album_cover().unwrap();
        assert!(tracks[1].album_cover().is_some_and(|c| c.same(&cover)));
        tracks
    }

    fn asks_for(player: &AudioPlayer, cover: &AlbumCover) -> usize {
        (player.cover_asks.borrow().iter())
            .filter(|(asked, _)| asked.same(cover))
            .count()
    }

    // The next track of an album whose cover is read ahead from the track
    // that was next before, which is taken out, has it read from its own
    // file when that one's is gone
    #[test]
    #[ignore = "plays in real time, in an isolated folder: see above"]
    fn a_cover_read_ahead_for_a_track_taken_out_is_read_from_the_next_one() {
        let (player, _, dir) = isolated_player();
        let a = albums_with_covers(&dir, &["A"]).remove(0);
        let b = album_of_two(&dir);
        let cover = b[0].album_cover().unwrap();
        player.queue.add_tracks(&[a, b[0].clone(), b[1].clone()]);
        player.skip_to(0);
        // Gone before it's read ahead from, once A's is read
        std::fs::remove_file(b[0].audio_file().path().unwrap()).unwrap();
        read_covers_until("A's cover wasn't read", || player.state.cover().is_some());
        assert_eq!(
            next_cover_of(&player).map(|(c, _)| c.same(&cover)),
            Some(true)
        );

        // Before its read, which fails, is told: it's read again, from the
        // next one's file, rather than answered
        player.queue.remove_tracks(&b[..1]);
        cover_reader::take_read();
        assert_eq!(
            next_cover_of(&player).map(|(c, _)| c.same(&cover)),
            Some(true)
        );
        read_covers_until("B's cover wasn't read ahead", || {
            next_cover_of(&player).is_some_and(|(_, read)| read)
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    // A read for the player that failed, from the file of another track of
    // the next one's album, whose cover is known, as one the player showed
    // before, is read again from the next one's file, rather than leaving
    // it not read ahead. The earlier ask isn't read again
    #[test]
    #[ignore = "plays in real time, in an isolated folder: see above"]
    fn a_cover_read_ahead_that_failed_is_read_from_the_next_track() {
        let (player, _, dir) = isolated_player();
        let a = albums_with_covers(&dir, &["A"]).remove(0);
        let b = album_of_two(&dir);
        let cover = b[0].album_cover().unwrap();
        // B's cover is read, as when it was shown
        player.queue.add_tracks(&b[1..]);
        player.skip_to(0);
        read_covers_until("B's cover wasn't read", || player.state.cover().is_some());
        assert_eq!(cover.known(), Some(true));
        player.clear_queue();

        player.queue.add_tracks(&[a, b[1].clone()]);
        player.skip_to(0);
        read_covers_until("A's cover wasn't read", || player.state.cover().is_some());
        assert_eq!(
            next_cover_of(&player).map(|(c, _)| c.same(&cover)),
            Some(true)
        );
        assert_eq!(asks_for(&player, &cover), 1);

        // The read of the first track's file, gone since, comes now
        player.cover_read(&CoverRead {
            cover: cover.clone(),
            path: b[0].audio_file().path().unwrap(),
            now: true,
            texture: None,
        });
        player.take_back_cover_asks();
        assert_eq!(
            next_cover_of(&player).map(|(c, _)| c.same(&cover)),
            Some(true)
        );
        assert_eq!(asks_for(&player, &cover), 1);
        read_covers_until("B's cover wasn't read ahead", || {
            next_cover_of(&player).is_some_and(|(_, read)| read)
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    // An ended endless queue is saved at its end, which is the end also of
    // a last track whose length isn't known, and comes back as saved
    #[test]
    fn an_ended_endless_queue_resumes_at_its_end_without_a_length() {
        let saved: u32 = AT_END.try_into().unwrap();
        assert!(resumes_at_end(saved.into(), 0));
        assert!(resumes_at_end(AT_END, 200));
        assert!(resumes_at_end(200, 200));
        assert!(!resumes_at_end(199, 200));
        assert!(!resumes_at_end(30, 0));
    }

    // Quitting waits for the listens being written, and no longer than it
    // can; one whose write panicked is done with too
    #[test]
    fn quitting_waits_for_the_listens_being_written() {
        let writing = Arc::new(ListensWriting::default());
        assert!(writing.wait(Duration::ZERO));
        let first = writing.start();
        let second = writing.start();
        assert!(!writing.wait(Duration::from_millis(10)));
        let panicked = std::thread::spawn(move || {
            let _second = second;
            panic!("a write that failed");
        });
        assert!(panicked.join().is_err());
        let written = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(first);
        });
        assert!(writing.wait(Duration::from_secs(10)));
        assert_eq!(*writing.lock(), 0);
        written.join().unwrap();
    }

    #[test]
    fn stepping_down_with_pauses_goes_back_to_the_volume_from_before() {
        let start = Instant::now();
        let mut unmuted = UnmutedVolume::starting_at(0.6, start);
        let mut now = start + Duration::from_secs(60);
        for volume in [0.55, 0.3, 0.05, 1e-17] {
            unmuted.follow(volume, now);
            now += Duration::from_secs(1);
        }
        assert_eq!(unmuted.stayed, Some(0.6));
    }

    #[test]
    fn a_volume_that_stayed_is_the_one_to_go_back_to() {
        let start = Instant::now();
        let mut unmuted = UnmutedVolume::starting_at(0.6, start);
        unmuted.follow(0.3, start);
        // The backend's report of it doesn't start the wait again
        unmuted.follow(0.300_000_1, start + Duration::from_secs(1));
        unmuted.follow(0.0, start + UNMUTED_VOLUME_DELAY);
        assert_eq!(unmuted.stayed, Some(0.3));
    }

    #[test]
    fn the_mute_button_keeps_the_volume_it_is_pressed_at() {
        let start = Instant::now();
        let mut unmuted = UnmutedVolume::starting_at(0.6, start);
        unmuted.follow(0.8, start);
        unmuted.keep_latest();
        unmuted.follow(0.0, start);
        assert_eq!(unmuted.stayed, Some(0.8));
    }

    #[test]
    fn a_muted_start_leaves_the_saved_volume_to_go_back_to() {
        let start = Instant::now();
        let mut unmuted = UnmutedVolume::starting_at(0.0, start);
        assert_eq!(unmuted.stayed, None);

        // A slider raised and lowered at once doesn't replace it
        unmuted.follow(0.3, start);
        unmuted.follow(0.0, start + Duration::from_secs(1));
        assert_eq!(unmuted.stayed, None);
    }

    #[test]
    fn no_volume_is_kept_before_one_is_known() {
        let mut unmuted = UnmutedVolume::default();
        unmuted.keep_latest();
        assert_eq!(unmuted.stayed, None);

        unmuted.follow(1.0, Instant::now());
        unmuted.keep_latest();
        assert_eq!(unmuted.stayed, Some(1.0));
    }

    #[test]
    fn repeat_mode_round_trips_through_the_setting() {
        for mode in [
            RepeatMode::Consecutive,
            RepeatMode::RepeatAll,
            RepeatMode::RepeatOne,
        ] {
            assert_eq!(RepeatMode::from(i32::from(mode)), mode);
        }
        assert_eq!(RepeatMode::from(7), RepeatMode::Consecutive);
    }

    #[test]
    fn failures_go_on_to_the_next_track_a_few_times() {
        use AfterFailure::{EndForTimer, Next, Stop};

        assert_eq!(after_failure(1, true, true, false), Next);
        assert_eq!(after_failure(2, true, true, false), Next);
        // A broken audio output fails every track; playback stops near
        // where it was
        assert_eq!(
            after_failure(MAX_FAILURES_IN_A_ROW, true, true, false),
            Stop
        );
        // Nothing follows, or only tracks that failed already
        assert_eq!(after_failure(1, false, true, false), Stop);
        // A paused track that was being got ready
        assert_eq!(after_failure(1, true, false, false), Stop);
        // The music stops at the end of the track
        assert_eq!(after_failure(1, true, true, true), EndForTimer);
        assert_eq!(after_failure(1, false, false, true), EndForTimer);
    }

    #[test]
    fn play_after_the_queue_ended_waits_only_for_an_endless_one() {
        use OnPlay::{AskForTracks, Play, StartOver, Wait};

        for tops_up in [false, true] {
            for next in [false, true] {
                assert_eq!(on_play(Ended::No, tops_up, next), Play);
                assert_eq!(on_play(Ended::PlayWaits, tops_up, next), Wait);
            }
        }
        for ended in [Ended::Stopped, Ended::RanOut] {
            // Tracks came after it ended: it goes on to them
            assert_eq!(on_play(ended, true, true), StartOver);
            assert_eq!(on_play(ended, false, true), StartOver);
            // None came: an endless smart playlist picks more first
            assert_eq!(on_play(ended, true, false), AskForTracks);
            assert_eq!(on_play(ended, false, false), StartOver);
        }
    }

    #[test]
    fn tracks_added_after_the_end_play_on_only_when_awaited() {
        for playing in [false, true] {
            assert!(plays_on(Ended::PlayWaits, true, playing));
            assert!(!plays_on(Ended::Stopped, true, playing));
            assert!(!plays_on(Ended::No, true, playing));
            // Only tracks that can play
            assert!(!plays_on(Ended::PlayWaits, false, playing));
            assert!(!plays_on(Ended::RanOut, false, playing));
        }
        // Asked for while the music played, not long after it ended
        assert!(plays_on(Ended::RanOut, true, true));
        assert!(!plays_on(Ended::RanOut, true, false));
    }

    #[test]
    fn stopping_keeps_later_tracks_from_starting_the_music() {
        assert_eq!(Ended::at_end(true), Ended::Stopped);
        assert_eq!(Ended::at_end(false), Ended::RanOut);
        for ended in [Ended::Stopped, Ended::RanOut, Ended::PlayWaits] {
            assert_eq!(ended.stopped(), Ended::Stopped);
            assert!(!plays_on(ended.stopped(), true, true));
        }
        assert_eq!(Ended::No.stopped(), Ended::No);
    }

    #[test]
    fn replaygain_mode_round_trips_through_the_setting() {
        for mode in [
            ReplayGainMode::Album,
            ReplayGainMode::Track,
            ReplayGainMode::Off,
            ReplayGainMode::Auto,
        ] {
            assert_eq!(ReplayGainMode::from(i32::from(mode)), mode);
        }
        assert_eq!(ReplayGainMode::from(7), ReplayGainMode::Off);
    }
}
