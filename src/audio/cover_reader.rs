// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// Covers are decoded when they're first shown rather than as the queue
// loads, which took half a minute for a queue of thousands of albums and
// kept all their textures. The tracks of an album share its slot (see
// `CoverCache`); a row that shows a track, or the player, asks for it, and
// the reader's threads decode it. The player's asks come first: one thread
// takes only those, so that crafted covers, each of which can hold a
// thread for the search's whole time, can't keep the playing track's cover
// waiting. A row asks when it's first drawn, as a list binds rows far past
// the ones on screen, which it doesn't draw; the rows drawn last are read
// first, as they're the ones on screen after a scroll, and a row that
// shows another track takes back its ask, so that the albums scrolled
// past aren't all read. What's read comes back over a channel, to the main
// thread, which tells the tracks waiting for it and the player
// (`connect_read()`)

use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, hash_map::Entry},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use gtk::{gdk, glib, prelude::*};
use log::warn;

use crate::{
    audio::{
        Track,
        cover_cache::{AlbumCover, CoverCache},
    },
    utils,
};

// The threads that read the rows' covers too; another reads only the
// player's. Decoding mostly waits for glycin's sandboxed loader
const ROW_READERS: usize = 2;

// A cover to read, from the file of the track that asked for it, which can
// differ from the file whose tags made its album's key: that one can have
// been renamed or deleted since
#[derive(Debug)]
pub(crate) struct CoverJob {
    pub(crate) cover: AlbumCover,
    pub(crate) path: PathBuf,
    // Whether a track still waits for it, which a row's job is skipped
    // without, once the rows that asked show other tracks
    wanted: Flag,
    // The player's, while it still wants it, see `PlayerAsk`
    player: Option<Flag>,
}

impl CoverJob {
    fn now(&self) -> bool {
        self.player.is_some()
    }
}

type Flag = Arc<AtomicBool>;

// The player's ask, which it takes back once it went on to another track,
// as when Next is held down, so that the covers of the tracks it went past
// aren't all read before the rows' (`want_cover_now()`)
#[derive(Clone, Debug)]
pub(crate) struct PlayerAsk(Flag);

impl PlayerAsk {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
}

// What a job gave: its album's slot is set if the read was definitive, and
// the player's large texture comes along. A job that failed still answers,
// without a texture, so that the player's ask is always answered
#[derive(Debug)]
pub(crate) struct CoverRead {
    pub(crate) cover: AlbumCover,
    pub(crate) path: PathBuf,
    pub(crate) now: bool,
    pub(crate) texture: Option<gdk::Texture>,
}

// The jobs waiting, and the slots being read
#[derive(Debug, Default)]
struct Jobs {
    // The player's, last asked first read: the track it shows last, as
    // it asks for the next track's first, and as Next is held down
    now: Vec<CoverJob>,
    // The rows', last asked first read
    rows: Vec<CoverJob>,
    claimed: Vec<AlbumCover>,
    closed: bool,
}

impl Jobs {
    fn push(&mut self, job: CoverJob) {
        if job.now() {
            self.now.push(job);
        } else {
            self.rows.push(job);
        }
    }

    // The next job for a thread, which takes the rows' if `rows`, with its
    // slot claimed. A slot being read already isn't read twice at once: the
    // job reading it answers for both. A row's job for a slot that's read,
    // or that no row waits for anymore, is done; the player's isn't, as
    // only a read gives the large texture, which the slot doesn't keep. A
    // job the player took back is the rows' if they wait for it too, as
    // they didn't ask for it once the player had; their threads aren't
    // waiting while it was among the player's, as they take those too
    fn take(&mut self, rows: bool) -> Option<CoverJob> {
        while let Some(job) = self.now.pop() {
            if !job
                .player
                .as_ref()
                .is_some_and(|player| player.load(Ordering::Relaxed))
            {
                if job.wanted.load(Ordering::Relaxed) {
                    self.rows.push(CoverJob {
                        player: None,
                        ..job
                    });
                }
                continue;
            }
            if !self.is_claimed(&job.cover) {
                self.claimed.push(job.cover.clone());
                return Some(job);
            }
        }
        while rows && let Some(job) = self.rows.pop() {
            if job.cover.known().is_none()
                && job.wanted.load(Ordering::Relaxed)
                && !self.is_claimed(&job.cover)
            {
                self.claimed.push(job.cover.clone());
                return Some(job);
            }
        }
        None
    }

    fn is_claimed(&self, cover: &AlbumCover) -> bool {
        self.claimed.iter().any(|claimed| claimed.same(cover))
    }

    fn done(&mut self, cover: &AlbumCover) {
        self.claimed.retain(|claimed| !claimed.same(cover));
    }
}

#[derive(Debug, Default)]
struct Shared {
    jobs: Mutex<Jobs>,
    ready: Condvar,
}

impl Shared {
    // Nothing is left half done while the lock is held, so a thread that
    // panicked holding it leaves the jobs as they were
    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Waits for the next job of a thread; none once the reader is gone
    fn next(&self, rows: bool) -> Option<CoverJob> {
        let mut jobs = self.jobs();
        loop {
            if jobs.closed {
                return None;
            }
            if let Some(job) = jobs.take(rows) {
                return Some(job);
            }
            jobs = self
                .ready
                .wait(jobs)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[derive(Debug)]
pub(crate) struct CoverReader {
    shared: Arc<Shared>,
}

impl CoverReader {
    // Starts the threads, which read each job with `read`, giving the large
    // texture; what they read comes in the receiver, until it's dropped
    pub(crate) fn new(
        read: impl Fn(&CoverJob) -> Option<gdk::Texture> + Send + Sync + 'static,
    ) -> (Self, async_channel::Receiver<CoverRead>) {
        let shared = Arc::new(Shared::default());
        let read = Arc::new(read);
        let (sender, receiver) = async_channel::unbounded();
        for rows in std::iter::once(false).chain([true; ROW_READERS]) {
            let (shared, read, sender) = (shared.clone(), read.clone(), sender.clone());
            let spawned = std::thread::Builder::new()
                .name("cover-reader".to_string())
                .spawn(move || {
                    while let Some(job) = shared.next(rows) {
                        // A cover that can't be read is answered as one
                        // that failed, and is tried again when asked again
                        let texture = utils::guarded(job.path.display(), || read(&job), || None);
                        shared.jobs().done(&job.cover);
                        let answer = CoverRead {
                            now: job.now(),
                            cover: job.cover,
                            path: job.path,
                            texture,
                        };
                        if sender.send_blocking(answer).is_err() {
                            break;
                        }
                    }
                });
            if let Err(e) = spawned {
                warn!("Unable to start reading covers: {e}");
            }
        }
        (Self { shared }, receiver)
    }

    // Reads the cover of `cover`'s album from `path`, before the rows'
    // covers if it's for the player, while it wants it; a row's job is
    // skipped once `wanted` is false
    fn want(&self, cover: AlbumCover, path: PathBuf, wanted: Flag, player: Option<&PlayerAsk>) {
        self.shared.jobs().push(CoverJob {
            cover,
            path,
            wanted,
            player: player.map(|ask| ask.0.clone()),
        });
        self.shared.ready.notify_all();
    }

    // Whether a thread reads the cover of `cover`'s album
    fn is_reading(&self, cover: &AlbumCover) -> bool {
        self.shared.jobs().is_claimed(cover)
    }
}

impl Drop for CoverReader {
    fn drop(&mut self) {
        self.shared.jobs().closed = true;
        self.shared.ready.notify_all();
    }
}

// A slot asked for on the main thread and not read yet, with the tracks
// waiting for it
#[derive(Debug)]
struct Waiting {
    cover: AlbumCover,
    // The tracks of the rows bound and of the player, which are told once
    // it's read, whoever asked for it
    tracks: Vec<glib::WeakRef<Track>>,
    // Whether a row asked for it, or only watched for it, see `watch()`
    asked: bool,
    // The player's ask, which is always answered, while it waits for it
    player: Option<PlayerWait>,
    // The files of its tracks that couldn't be read
    failed: Vec<PathBuf>,
    // Shared with its jobs, see `CoverJob::wanted`
    wanted: Arc<AtomicBool>,
}

// The player's ask for a slot, with its track, whose file is tried once
// another's failed, see `Covers::read()`, though no row shows it: its own
// job is dropped while a row's reads the slot
#[derive(Debug)]
struct PlayerWait {
    ask: PlayerAsk,
    track: glib::WeakRef<Track>,
}

impl Waiting {
    // Its jobs are dropped, and it waits for a row to ask for it again,
    // with new ones that try each file once more
    fn rearm(&mut self) {
        self.wanted.store(false, Ordering::Relaxed);
        self.wanted = Arc::new(AtomicBool::new(true));
        self.failed.clear();
        self.asked = false;
        self.player = None;
    }
}

type Listener = Rc<dyn Fn(&CoverRead)>;

// The main thread's side of the reader, which tracks aren't `Send` for:
// the asks, by their slot's address, and the reads told to the tracks
// that wait for them and to the player
#[derive(Default)]
struct Covers {
    // Started at the first ask
    reader: OnceCell<CoverReader>,
    waiting: RefCell<HashMap<usize, Waiting>>,
    listeners: RefCell<Vec<Listener>>,
    #[cfg(test)]
    receiver: OnceCell<async_channel::Receiver<CoverRead>>,
}

thread_local! {
    static COVERS: Rc<Covers> = Rc::default();
}

impl Covers {
    fn get() -> Rc<Self> {
        COVERS.with(Rc::clone)
    }

    fn reader(self: &Rc<Self>) -> &CoverReader {
        self.reader.get_or_init(|| {
            let (reader, receiver) =
                CoverReader::new(|job| CoverCache::read_cover(&job.cover, &job.path));
            self.receive(receiver);
            reader
        })
    }

    // At the default priority: idle callbacks don't run while a list
    // scrolls, which is when the rows' covers are read
    #[cfg(not(test))]
    fn receive(self: &Rc<Self>, receiver: async_channel::Receiver<CoverRead>) {
        let covers = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(read) = receiver.recv().await {
                let Some(covers) = covers.upgrade() else {
                    break;
                };
                covers.read(read);
            }
        });
    }

    // The tests run no main loop, and take each read themselves
    #[cfg(test)]
    fn receive(self: &Rc<Self>, receiver: async_channel::Receiver<CoverRead>) {
        let _ = self.receiver.set(receiver);
    }

    // The entry of `cover`, with `track` among the tracks told of it
    fn entry<'a>(
        waiting: &'a mut HashMap<usize, Waiting>,
        track: &Track,
        cover: &AlbumCover,
    ) -> &'a mut Waiting {
        let entry = waiting.entry(cover.id()).or_insert_with(|| Waiting {
            cover: cover.clone(),
            tracks: Vec::new(),
            asked: false,
            player: None,
            failed: Vec::new(),
            wanted: Arc::new(AtomicBool::new(true)),
        });
        if !entry
            .tracks
            .iter()
            .any(|t| t.upgrade().as_ref() == Some(track))
        {
            entry.tracks.push(track.downgrade());
        }
        entry
    }

    // A row bound to `track`, which isn't drawn yet, is told when the
    // cover is read for another row or the player, without asking
    fn watch(&self, track: &Track, cover: &AlbumCover) {
        Self::entry(&mut self.waiting.borrow_mut(), track, cover);
    }

    // A row asks once for its album, while it's being read for a row or
    // for the player, whose job is the rows' once the player takes it back;
    // the player asks each time, as its ask comes first, and its read gives
    // the large texture
    fn want(
        self: &Rc<Self>,
        track: &Track,
        cover: AlbumCover,
        path: PathBuf,
        player: Option<&PlayerAsk>,
    ) {
        let (ask, wanted) = {
            let mut waiting = self.waiting.borrow_mut();
            let entry = Self::entry(&mut waiting, track, &cover);
            let ask = player.is_some() || !(entry.asked || entry.player.is_some());
            match player {
                Some(player) => {
                    entry.player = Some(PlayerWait {
                        ask: player.clone(),
                        track: track.downgrade(),
                    });
                }
                None => entry.asked = true,
            }
            (ask, entry.wanted.clone())
        };
        if ask {
            self.reader().want(cover, path, wanted, player);
        }
    }

    // The player went on from the track it asked for: the tracks of the
    // rows bound are still told once it's read, and its job is theirs if
    // one of them asked, else it's skipped, as are the player's own
    fn take_back(&self, cover: &AlbumCover) {
        let mut waiting = self.waiting.borrow_mut();
        let Entry::Occupied(mut entry) = waiting.entry(cover.id()) else {
            return;
        };
        let waits = entry.get_mut();
        waits.player = None;
        waits
            .tracks
            .retain(|track| track.upgrade().is_some_and(|track| track.has_rows()));
        if waits.tracks.is_empty() {
            entry.remove().wanted.store(false, Ordering::Relaxed);
        } else if !waits.asked {
            // Asked when one of the rows is drawn
            waits.rearm();
        }
    }

    // The player went on to `track`, of the album whose cover it waits
    // for, as one read ahead from the track before: its file is tried
    // first if the one being read fails, see `read()`, as it's the one
    // whose file is surely there
    fn player_went_on(&self, track: &Track, cover: &AlbumCover) {
        let mut waiting = self.waiting.borrow_mut();
        if let Some(player) = waiting
            .get_mut(&cover.id())
            .and_then(|entry| entry.player.as_mut())
        {
            player.track = track.downgrade();
        }
    }

    // A row shows another track than `track`, which doesn't wait for the
    // cover anymore, nor does the album if no other track does
    fn unwant(&self, track: &Track, cover: &AlbumCover) {
        let mut waiting = self.waiting.borrow_mut();
        let Entry::Occupied(mut entry) = waiting.entry(cover.id()) else {
            return;
        };
        let tracks = &mut entry.get_mut().tracks;
        tracks.retain(|t| t.upgrade().is_some_and(|t| &t != track));
        if tracks.is_empty() && entry.get().player.is_none() {
            entry.remove().wanted.store(false, Ordering::Relaxed);
        }
    }

    fn read(self: &Rc<Self>, mut read: CoverRead) {
        let mut waiting = self.waiting.borrow_mut();
        let Entry::Occupied(mut entry) = waiting.entry(read.cover.id()) else {
            drop(waiting);
            self.tell(&read);
            return;
        };
        if read.cover.known().is_some() {
            let tracks = entry.remove().tracks;
            drop(waiting);
            for track in tracks.iter().filter_map(glib::WeakRef::upgrade) {
                track.cover_read(&read.cover);
            }
            self.tell(&read);
            return;
        }
        // From the file of another track that waits for it, once each, as
        // that file can still be there, before the rows' covers if the
        // player waits for it too, whose track is tried first. A read from
        // before the tracks bound now asked doesn't make them ask
        let entry = entry.get_mut();
        if !entry.asked && entry.player.is_none() {
            drop(waiting);
            self.tell(&read);
            return;
        }
        entry.failed.push(read.path.clone());
        let retry = entry
            .player
            .iter()
            .map(|player| &player.track)
            .chain(&entry.tracks)
            .filter_map(glib::WeakRef::upgrade)
            .filter(|track| track.has_cover_slot(&entry.cover))
            .filter_map(|track| track.audio_file().path())
            .find(|path| !entry.failed.contains(path));
        let (cover, player, wanted) = (
            entry.cover.clone(),
            entry.player.as_ref().map(|player| player.ask.clone()),
            entry.wanted.clone(),
        );
        if let Some(path) = retry {
            drop(waiting);
            // The player's ask isn't answered yet
            read.now = false;
            self.reader().want(cover, path, wanted, player.as_ref());
        } else {
            // Asked again when a row shows one of them again, and its
            // tracks are still told if another reads it; the player's ask
            // is answered, even if a row's job read it
            wanted.store(false, Ordering::Relaxed);
            entry.tracks.retain(|track| {
                track
                    .upgrade()
                    .is_some_and(|track| track.has_cover_slot(&cover))
            });
            if entry.tracks.is_empty() {
                waiting.remove(&cover.id());
            } else {
                entry.rearm();
            }
            drop(waiting);
            read.now |= player.is_some();
        }
        self.tell(&read);
    }

    fn tell(&self, read: &CoverRead) {
        let listeners = self.listeners.borrow().clone();
        for listener in &listeners {
            listener(read);
        }
    }
}

// Asks for the cover of `cover`'s album, read from `path`, for `track`'s
// row, or for the player first, while `player` isn't taken back; the track
// is told once it's read
pub(crate) fn want(track: &Track, cover: AlbumCover, path: PathBuf, player: Option<&PlayerAsk>) {
    Covers::get().want(track, cover, path, player);
}

// The player shows `track`, whose album's cover it waits for already,
// see `Covers::player_went_on()`
pub(crate) fn player_went_on(track: &Track, cover: &AlbumCover) {
    Covers::get().player_went_on(track, cover);
}

// Takes back the player's ask for `cover`'s album, once it doesn't wait
// for it anymore
pub(crate) fn take_back(cover: &AlbumCover, ask: &PlayerAsk) {
    ask.0.store(false, Ordering::Relaxed);
    Covers::get().take_back(cover);
}

// Tells `track` once its album's cover is read, for its row, which is
// bound and isn't drawn yet
pub(crate) fn watch(track: &Track, cover: &AlbumCover) {
    Covers::get().watch(track, cover);
}

// Takes back `track`'s row's ask, once the row shows another track
pub(crate) fn unwant(track: &Track, cover: &AlbumCover) {
    Covers::get().unwant(track, cover);
}

// Whether the cover was asked for and isn't read yet, or is being read: a
// read that no track waits for anymore, once the rows that asked show
// others, still sets the slot, from the file as it was then
pub(crate) fn is_waiting(cover: &AlbumCover) -> bool {
    is_asked(cover)
        || Covers::get()
            .reader
            .get()
            .is_some_and(|reader| reader.is_reading(cover))
}

// Whether the cover was asked for and isn't read yet
fn is_asked(cover: &AlbumCover) -> bool {
    Covers::get()
        .waiting
        .borrow()
        .get(&cover.id())
        .is_some_and(|entry| entry.asked || entry.player.is_some())
}

// Calls `f` with each read, after the tracks that waited for it were told
pub(crate) fn connect_read(f: impl Fn(&CoverRead) + 'static) {
    Covers::get().listeners.borrow_mut().push(Rc::new(f));
}

// Waits for the next read and tells it, as the main loop does in the app
#[cfg(test)]
pub(crate) fn take_read() {
    let covers = Covers::get();
    let read = covers.receiver.get().unwrap().recv_blocking().unwrap();
    covers.read(read);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gtk::prelude::*;

    use super::{CoverJob, CoverReader, Jobs, PlayerAsk};
    use crate::audio::cover_cache::AlbumCover;

    fn job(cover: &AlbumCover, path: &str, now: bool) -> CoverJob {
        CoverJob {
            cover: cover.clone(),
            path: PathBuf::from(path),
            wanted: std::sync::Arc::new(true.into()),
            player: now.then(|| std::sync::Arc::new(true.into())),
        }
    }

    fn taken(jobs: &mut Jobs, rows: bool) -> Option<String> {
        let job = jobs.take(rows)?;
        jobs.done(&job.cover);
        Some(job.path.to_string_lossy().into_owned())
    }

    #[test]
    fn the_players_covers_come_first_then_the_rows_drawn_last() {
        let (a, b, c, d) = (
            AlbumCover::unread("a"),
            AlbumCover::unread("b"),
            AlbumCover::unread("c"),
            AlbumCover::unread("d"),
        );
        let mut jobs = Jobs::default();
        jobs.push(job(&a, "a", false));
        jobs.push(job(&b, "b", false));
        jobs.push(job(&c, "c", true));
        jobs.push(job(&d, "d", true));

        // A thread for the player alone doesn't take the rows'
        assert_eq!(taken(&mut jobs, false).as_deref(), Some("d"));
        assert_eq!(taken(&mut jobs, false).as_deref(), Some("c"));
        assert_eq!(taken(&mut jobs, false), None);
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("b"));
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("a"));
        assert_eq!(taken(&mut jobs, true), None);
    }

    #[test]
    fn a_job_the_player_took_back_is_the_rows_if_one_waits_for_it() {
        use std::sync::atomic::Ordering;

        let (gone, rows, kept) = (
            AlbumCover::unread("gone"),
            AlbumCover::unread("rows"),
            AlbumCover::unread("kept"),
        );
        let mut jobs = Jobs::default();
        let take_back =
            |job: &CoverJob| job.player.as_ref().unwrap().store(false, Ordering::Relaxed);
        let gone = job(&gone, "gone", true);
        take_back(&gone);
        gone.wanted.store(false, Ordering::Relaxed);
        let rows = job(&rows, "rows", true);
        take_back(&rows);
        jobs.push(gone);
        jobs.push(rows);
        jobs.push(job(&kept, "kept", true));

        assert_eq!(taken(&mut jobs, false).as_deref(), Some("kept"));
        assert_eq!(taken(&mut jobs, false), None);
        let job = jobs.take(true).unwrap();
        assert_eq!(job.path, PathBuf::from("rows"));
        assert!(!job.now());
        jobs.done(&job.cover);
        assert_eq!(taken(&mut jobs, true), None);
    }

    #[test]
    fn a_cover_being_read_or_read_is_not_read_again_for_a_row() {
        let (reading, read) = (AlbumCover::unread("reading"), AlbumCover::unread("read"));
        read.set_read(None);
        let mut jobs = Jobs::default();
        jobs.push(job(&reading, "first", false));
        let first = jobs.take(true).unwrap();

        // Asked again by rows while it's read, and once it's read
        jobs.push(job(&reading, "again", false));
        jobs.push(job(&read, "read", false));
        assert!(jobs.take(true).is_none());
        jobs.done(&first.cover);
        jobs.push(job(&reading, "after", false));
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("after"));
    }

    #[test]
    fn a_cover_no_row_waits_for_is_not_read_for_the_rows() {
        use std::sync::atomic::Ordering;

        let cover = AlbumCover::unread("album");
        let mut jobs = Jobs::default();
        let (row, player) = (job(&cover, "row", false), job(&cover, "player", true));
        row.wanted.store(false, Ordering::Relaxed);
        player.wanted.store(false, Ordering::Relaxed);
        jobs.push(row);
        assert!(jobs.take(true).is_none());
        // The player's ask isn't taken back
        jobs.push(player);
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("player"));
    }

    #[test]
    fn the_player_reads_a_read_cover_again_unless_it_is_being_read() {
        let cover = AlbumCover::unread("album");
        let mut jobs = Jobs::default();
        // Asked by a row first, as at startup when the rows are bound before
        // the player's track
        jobs.push(job(&cover, "row", false));
        jobs.push(job(&cover, "player", true));
        let first = jobs.take(true).unwrap();
        assert_eq!(first.path, PathBuf::from("player"));
        assert!(jobs.take(true).is_none());
        jobs.done(&first.cover);

        // For its large texture, which the slot doesn't keep
        cover.set_read(None);
        jobs.push(job(&cover, "player again", true));
        assert_eq!(taken(&mut jobs, false).as_deref(), Some("player again"));
    }

    // The track of a file, as the queue reads it
    fn track(path: &std::path::Path) -> crate::audio::Track {
        crate::audio::Track::new(read(path))
    }

    fn read(path: &std::path::Path) -> crate::audio::TrackData {
        let files = vec![gtk::gio::File::for_path(path)];
        let mut read = crate::audio::load_tracks(files, false)
            .recv_blocking()
            .unwrap();
        read.remove(0)
    }

    fn row_size(track: &crate::audio::Track) -> Option<(i32, i32)> {
        let texture = track.row_cover()?;
        Some((texture.width(), texture.height()))
    }

    fn count_row_covers(track: &crate::audio::Track) -> std::rc::Rc<std::cell::Cell<u32>> {
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = count.clone();
        track.connect_notify_local(Some("row-cover"), move |_, _| {
            counted.set(counted.get() + 1);
        });
        count
    }

    #[test]
    fn a_row_gets_the_new_cover_of_its_track_read_again() {
        use crate::audio::{CoverCache, cover_cache::tests::png};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        std::fs::write(dir.join("cover.png"), png(8, 4)).unwrap();
        let path = crate::audio::cover_cache::tests::wav(&dir, "1.wav", None, None);
        let track = track(&path);
        let notified = count_row_covers(&track);

        // Not read until a row asks for it
        assert_eq!(row_size(&track), None);
        assert!(!track.cover_waiting());
        track.want_cover();
        assert!(track.cover_waiting());
        super::take_read();
        assert!(!track.cover_waiting());
        assert_eq!(row_size(&track), Some((8, 4)));
        assert_eq!(notified.get(), 1);

        // The scan finds its cover changed, and reads the track again,
        // whose row isn't bound again
        std::fs::write(dir.join("cover.png"), png(4, 4)).unwrap();
        let uuid = track.album_cover_uuid().unwrap();
        CoverCache::global().lock().unwrap().forget(&uuid);
        track.update(read(&path));
        assert!(track.cover_waiting());
        super::take_read();
        assert_eq!(row_size(&track), Some((4, 4)));
        assert_eq!(notified.get(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cover_whose_file_is_gone_is_read_from_another_tracks() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (one, two) = (track(&first), track(&second));
        std::fs::remove_file(&first).unwrap();

        // Asked for once, from the first file
        one.want_cover();
        two.want_cover();
        super::take_read();
        assert_eq!(one.cover_known(), None);
        assert!(one.cover_waiting());
        super::take_read();
        assert_eq!(row_size(&one), Some((8, 4)));
        assert_eq!(row_size(&two), Some((8, 4)));
        assert!(!one.cover_waiting());

        // Once each file failed, it's asked for again when a row shows it
        let third = wav(&dir, "3.wav", Some("Other"), Some(png(8, 4)));
        let three = track(&third);
        std::fs::remove_file(&third).unwrap();
        three.want_cover();
        super::take_read();
        assert!(!three.cover_waiting());
        assert_eq!(three.cover_known(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_row_bound_is_told_of_a_cover_read_for_another() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (playing, bound) = (track(&first), track(&second));
        let notified = count_row_covers(&bound);

        // The player's track is read first, while the other's row is bound
        // and not drawn
        bound.watch_cover();
        assert!(!bound.cover_waiting());
        playing.want_cover_now(&PlayerAsk::new());
        super::take_read();
        assert_eq!(notified.get(), 1);
        assert_eq!(row_size(&bound), Some((8, 4)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cover_the_player_went_past_is_still_read_for_a_row_that_asked() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (playing, drawn) = (track(&first), track(&second));
        let cover = playing.album_cover().unwrap();
        // So that the player's job, if it's taken before it's taken back,
        // doesn't read it before the row asks
        std::fs::remove_file(&first).unwrap();

        // The row asks while the player's ask waits, and it's read for the
        // row, from the row's track once the player's failed
        let ask = PlayerAsk::new();
        playing.want_cover_now(&ask);
        drawn.watch_cover();
        drawn.want_cover();
        super::take_back(&cover, &ask);
        assert!(drawn.cover_waiting());
        super::take_read();
        super::take_read();
        assert_eq!(row_size(&drawn), Some((8, 4)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cover_the_player_went_past_is_asked_for_by_a_row_once_drawn() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (playing, bound) = (track(&first), track(&second));
        let cover = playing.album_cover().unwrap();
        std::fs::remove_file(&first).unwrap();

        // No track waits for it once the player took it back, and a row
        // bound and not drawn only watches
        let ask = PlayerAsk::new();
        playing.want_cover_now(&ask);
        super::take_back(&cover, &ask);
        assert!(!super::is_asked(&cover));
        bound.watch_cover();
        let ask = PlayerAsk::new();
        playing.want_cover_now(&ask);
        super::take_back(&cover, &ask);
        assert!(!super::is_asked(&cover));

        // Asked for once the row is drawn; the player's jobs were read
        // only if they were taken before they were taken back
        bound.want_cover();
        assert!(bound.cover_waiting());
        while row_size(&bound).is_none() {
            super::take_read();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_row_bound_is_told_of_the_new_cover_of_its_track_read_again() {
        use crate::audio::{
            CoverCache,
            cover_cache::tests::{png, wav},
        };

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (drawn, bound) = (track(&first), track(&second));
        drawn.watch_cover();
        bound.watch_cover();
        drawn.want_cover();
        super::take_read();
        assert_eq!(row_size(&bound), Some((8, 4)));

        // Both are read again, as after a scan; the row that's drawn asks
        // for the new cover, the other is still told of it
        let uuid = drawn.album_cover_uuid().unwrap();
        CoverCache::global().lock().unwrap().forget(&uuid);
        drawn.update(read(&first));
        bound.update(read(&second));
        assert!(
            drawn
                .album_cover()
                .unwrap()
                .same(&bound.album_cover().unwrap())
        );
        let notified = count_row_covers(&bound);
        assert_eq!(row_size(&bound), None);
        super::take_read();
        assert_eq!(notified.get(), 1);
        assert_eq!(row_size(&bound), Some((8, 4)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rows_are_still_told_of_a_cover_that_failed_for_them() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (one, two) = (track(&first), track(&second));
        let hidden = dir.join("hidden");
        std::fs::rename(&first, &hidden).unwrap();

        // Its file can't be read, and no other row's waits
        one.watch_cover();
        one.want_cover();
        super::take_read();
        assert!(!one.cover_waiting());

        // Read for another track, whose row is bound later
        let notified = count_row_covers(&one);
        two.want_cover();
        super::take_read();
        assert_eq!(notified.get(), 1);
        assert_eq!(row_size(&one), Some((8, 4)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cover_no_row_shows_anymore_is_not_waited_for() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (one, two) = (track(&first), track(&second));
        one.want_cover();
        two.want_cover();
        one.unwant_cover();
        assert!(two.cover_waiting());
        two.unwant_cover();
        // A job taken before can still be read, see `is_waiting()`
        assert!(!super::is_asked(&one.album_cover().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_player_is_answered_when_a_row_failed_to_read_its_track() {
        use std::{cell::RefCell, rc::Rc};

        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let path = wav(&dir, "1.wav", None, Some(png(8, 4)));
        let track = track(&path);
        std::fs::remove_file(&path).unwrap();
        let answers = Rc::new(RefCell::new(Vec::new()));
        let answered = answers.clone();
        super::connect_read(move |read| answered.borrow_mut().push(read.now));

        // The row asked first, whose job can read it while the player's is
        // skipped
        track.want_cover();
        track.want_cover_now(&PlayerAsk::new());
        super::take_read();
        assert_eq!(*answers.borrow(), [true]);
        assert!(!super::is_asked(&track.album_cover().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Starts the reader of the test's thread with reads of `gated` that
    // say they began and wait until the gate given goes; the others read
    // as the app's do
    fn gated_reader(
        gated: PathBuf,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        use std::sync::{Mutex, mpsc};

        let (began, started) = mpsc::channel();
        let (gate, opened) = mpsc::channel::<()>();
        let opened = Mutex::new(opened);
        let (reader, receiver) = CoverReader::new(move |job| {
            if job.path == gated {
                let _ = began.send(());
                let _ = opened.lock().unwrap().recv();
            }
            crate::audio::CoverCache::read_cover(&job.cover, &job.path)
        });
        let covers = super::Covers::get();
        covers.reader.set(reader).unwrap();
        covers.receive(receiver);
        (started, gate)
    }

    // A row's read goes on once no row shows its album, and sets its slot
    // from the file as it was then, so a scan meanwhile still reads the
    // album's other tracks again, see `Window::reload_tracks()`
    #[test]
    fn a_cover_no_row_waits_for_is_waited_for_while_it_is_read() {
        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let path = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let track = track(&path);
        let (started, gate) = gated_reader(path);

        track.watch_cover();
        track.want_cover();
        started.recv().unwrap();
        track.unwant_cover();
        assert!(track.cover_waiting());
        assert!(track.may_lack_cover());

        drop(gate);
        super::take_read();
        assert!(!track.cover_waiting());
        assert_eq!(track.cover_known(), Some(true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The player's job for an album that a row's job reads is dropped, so
    // once the row's file fails, the player's track is tried, though its
    // row shows another track by then
    #[test]
    fn the_players_track_is_tried_once_a_rows_read_of_its_album_failed() {
        use std::{cell::RefCell, rc::Rc};

        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (shown, playing) = (track(&first), track(&second));
        std::fs::remove_file(&first).unwrap();
        let (started, gate) = gated_reader(first);
        let answers = Rc::new(RefCell::new(Vec::new()));
        let answered = answers.clone();
        super::connect_read(move |read| {
            answered
                .borrow_mut()
                .push((read.now, read.texture.is_some()));
        });

        shown.watch_cover();
        shown.want_cover();
        started.recv().unwrap();
        playing.watch_cover();
        playing.want_cover_now(&PlayerAsk::new());
        let reader = super::Covers::get().reader.get().unwrap().shared.clone();
        while !reader.jobs().now.is_empty() {
            std::thread::yield_now();
        }
        playing.unwant_cover();

        // The player isn't answered by the failed read, but by its own
        drop(gate);
        super::take_read();
        assert_eq!(*answers.borrow(), [(false, false)]);
        assert!(playing.cover_waiting());
        super::take_read();
        assert_eq!(*answers.borrow(), [(false, false), (true, true)]);
        assert_eq!(playing.cover_known(), Some(true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The player went on to another track of the album whose cover it read
    // ahead from the track before, whose file is gone: no row shows either
    // of them, and the cover is read from the file of the track it plays
    #[test]
    fn the_player_is_answered_from_the_track_it_went_on_to() {
        use std::{cell::RefCell, rc::Rc};

        use crate::audio::cover_cache::tests::{png, wav};

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let (ahead, playing) = (track(&first), track(&second));
        std::fs::remove_file(&first).unwrap();
        let answers = Rc::new(RefCell::new(Vec::new()));
        let answered = answers.clone();
        super::connect_read(move |read| {
            answered
                .borrow_mut()
                .push((read.now, read.texture.is_some()));
        });

        ahead.want_cover_now(&PlayerAsk::new());
        super::player_went_on(&playing, &playing.album_cover().unwrap());
        super::take_read();
        assert_eq!(*answers.borrow(), [(false, false)]);
        super::take_read();
        assert_eq!(*answers.borrow(), [(false, false), (true, true)]);
        assert_eq!(playing.cover_known(), Some(true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cover_never_read_is_not_one_that_lacks() {
        use crate::audio::{
            CoverCache,
            cover_cache::tests::{png, wav},
        };

        let dir =
            gtk::glib::mkdtemp(std::env::temp_dir().join("dismas-cover-rows-XXXXXX")).unwrap();
        let path = wav(&dir, "1.wav", None, None);
        let track = track(&path);
        assert!(!track.may_lack_cover());
        // The read can be from before the cover came
        track.want_cover();
        assert!(track.may_lack_cover());
        super::take_read();
        assert_eq!(track.cover_known(), Some(false));
        assert!(track.may_lack_cover());

        std::fs::write(dir.join("cover.png"), png(4, 4)).unwrap();
        let uuid = track.album_cover_uuid().unwrap();
        CoverCache::global().lock().unwrap().forget(&uuid);
        track.update(read(&path));
        super::take_read();
        assert!(!track.may_lack_cover());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_job_is_answered() {
        let (reader, receiver) = CoverReader::new(|job| {
            assert!(!job.path.ends_with("panics"), "a crafted file");
            None
        });
        let covers: Vec<AlbumCover> = (0..5).map(|i| AlbumCover::unread(&i.to_string())).collect();
        for (i, cover) in covers.iter().enumerate() {
            let path = if i == 3 {
                "panics".to_string()
            } else {
                i.to_string()
            };
            let wanted = std::sync::Arc::new(true.into());
            let player = PlayerAsk::new();
            reader.want(
                cover.clone(),
                PathBuf::from(path),
                wanted,
                (i % 2 == 0).then_some(&player),
            );
        }
        let mut answered: Vec<String> = (0..covers.len())
            .map(|_| {
                let read = receiver.recv_blocking().unwrap();
                assert!(read.texture.is_none());
                read.cover.uuid().to_string()
            })
            .collect();
        answered.sort();
        assert_eq!(answered, ["0", "1", "2", "3", "4"]);
    }
}
