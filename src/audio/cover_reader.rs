// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// Covers are decoded when they're first shown rather than as the queue
// loads, which took half a minute for a queue of thousands of albums and
// kept all their textures. The tracks of an album share its slot (see
// `CoverCache`); a row that shows a track, or the player, asks for it, and
// the reader's threads decode it. The player's asks come first: one thread
// takes only those, so that crafted covers, each of which can hold a
// thread for the search's whole time, can't keep the playing track's cover
// waiting. The rows bound last are read first, as they're the ones on
// screen. What's read comes back over a channel, to the main thread, which
// tells the tracks waiting for it and the player

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};

use gtk::gdk;
use log::warn;

use crate::{audio::cover_cache::AlbumCover, utils};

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
}

// What a job gave: its album's slot is set if the read was definitive, and
// the player's large texture comes along. A job that failed still answers,
// without a texture, so that the player's ask is always answered
#[derive(Debug)]
pub(crate) struct CoverRead {
    pub(crate) cover: AlbumCover,
    pub(crate) texture: Option<gdk::Texture>,
}

// The jobs waiting, and the slots being read
#[derive(Debug, Default)]
struct Jobs {
    // The player's, first come first served
    now: VecDeque<CoverJob>,
    // The rows', last asked first read
    rows: Vec<CoverJob>,
    claimed: Vec<AlbumCover>,
    closed: bool,
}

impl Jobs {
    fn push(&mut self, job: CoverJob, now: bool) {
        if now {
            self.now.push_back(job);
        } else {
            self.rows.push(job);
        }
    }

    // The next job for a thread, which takes the rows' if `rows`, with its
    // slot claimed. A slot being read already isn't read twice at once: the
    // job reading it answers for both. A row's job for a slot that's read
    // is done; the player's isn't, as only a read gives the large texture,
    // which the slot doesn't keep
    fn take(&mut self, rows: bool) -> Option<CoverJob> {
        while let Some(job) = self.now.pop_front() {
            if !self.is_claimed(&job.cover) {
                self.claimed.push(job.cover.clone());
                return Some(job);
            }
        }
        while rows && let Some(job) = self.rows.pop() {
            if job.cover.known().is_none() && !self.is_claimed(&job.cover) {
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
                            cover: job.cover,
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
    // covers if it's for the player (`now`)
    pub(crate) fn want(&self, cover: AlbumCover, path: PathBuf, now: bool) {
        self.shared.jobs().push(CoverJob { cover, path }, now);
        self.shared.ready.notify_all();
    }
}

impl Drop for CoverReader {
    fn drop(&mut self) {
        self.shared.jobs().closed = true;
        self.shared.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{CoverJob, CoverReader, Jobs};
    use crate::audio::cover_cache::AlbumCover;

    fn job(cover: &AlbumCover, path: &str) -> CoverJob {
        CoverJob {
            cover: cover.clone(),
            path: PathBuf::from(path),
        }
    }

    fn taken(jobs: &mut Jobs, rows: bool) -> Option<String> {
        let job = jobs.take(rows)?;
        jobs.done(&job.cover);
        Some(job.path.to_string_lossy().into_owned())
    }

    #[test]
    fn the_players_covers_come_first_then_the_rows_bound_last() {
        let (a, b, c, d) = (
            AlbumCover::unread("a"),
            AlbumCover::unread("b"),
            AlbumCover::unread("c"),
            AlbumCover::unread("d"),
        );
        let mut jobs = Jobs::default();
        jobs.push(job(&a, "a"), false);
        jobs.push(job(&b, "b"), false);
        jobs.push(job(&c, "c"), true);
        jobs.push(job(&d, "d"), true);

        // A thread for the player alone doesn't take the rows'
        assert_eq!(taken(&mut jobs, false).as_deref(), Some("c"));
        assert_eq!(taken(&mut jobs, false).as_deref(), Some("d"));
        assert_eq!(taken(&mut jobs, false), None);
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("b"));
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("a"));
        assert_eq!(taken(&mut jobs, true), None);
    }

    #[test]
    fn a_cover_being_read_or_read_is_not_read_again_for_a_row() {
        let (reading, read) = (AlbumCover::unread("reading"), AlbumCover::unread("read"));
        read.set_read(None);
        let mut jobs = Jobs::default();
        jobs.push(job(&reading, "first"), false);
        let first = jobs.take(true).unwrap();

        // Asked again by rows while it's read, and once it's read
        jobs.push(job(&reading, "again"), false);
        jobs.push(job(&read, "read"), false);
        assert!(jobs.take(true).is_none());
        jobs.done(&first.cover);
        jobs.push(job(&reading, "after"), false);
        assert_eq!(taken(&mut jobs, true).as_deref(), Some("after"));
    }

    #[test]
    fn the_player_reads_a_read_cover_again_unless_it_is_being_read() {
        let cover = AlbumCover::unread("album");
        let mut jobs = Jobs::default();
        // Asked by a row first, as at startup when the rows are bound before
        // the player's track
        jobs.push(job(&cover, "row"), false);
        jobs.push(job(&cover, "player"), true);
        let first = jobs.take(true).unwrap();
        assert_eq!(first.path, PathBuf::from("player"));
        assert!(jobs.take(true).is_none());
        jobs.done(&first.cover);

        // For its large texture, which the slot doesn't keep
        cover.set_read(None);
        jobs.push(job(&cover, "player again"), true);
        assert_eq!(taken(&mut jobs, false).as_deref(), Some("player again"));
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
            reader.want(cover.clone(), PathBuf::from(path), i % 2 == 0);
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
