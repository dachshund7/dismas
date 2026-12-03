// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! What has been played, and the favorites, for the smart playlists
//!
//! Each listen to a track is logged with the seconds heard, in a database
//! of its own: the library's is a cache that is made again when its schema
//! changes, and neither the history nor the favorites can be read again
//! from anywhere. The log keeps a year of listening, by its own time rather
//! than the clock's, which can be wrong, see `kept_from()`; the totals of
//! each track are kept for good.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gtk::glib;
use log::{debug, warn};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

mod moves;

pub(crate) use moves::{UriMove, move_tracks, stat_uris};

const SCHEMA_VERSION: i32 = 5;

// Tracks are told apart by their URI, as for the resume points; the stats
// of a file renamed or moved into the music folders follow it, see
// `moves`
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS listens (
        uri TEXT NOT NULL,
        -- Seconds since the epoch
        ended INTEGER NOT NULL,
        -- Seconds heard
        heard INTEGER NOT NULL,
        counted INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS listens_ended ON listens (ended);
    CREATE TABLE IF NOT EXISTS totals (
        uri TEXT PRIMARY KEY,
        plays INTEGER NOT NULL,
        heard INTEGER NOT NULL,
        last_played INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS favorites (
        uri TEXT PRIMARY KEY,
        -- Seconds since the epoch, for the order of the list
        added INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS favorite_works (
        -- What the library tells the work apart by, see `library::WorkInfo`
        key TEXT PRIMARY KEY,
        added INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS favorite_recordings (
        work_key TEXT NOT NULL,
        album_id TEXT NOT NULL,
        -- The URI of its first track, which tells two recordings of the
        -- work on one album apart
        uri TEXT NOT NULL,
        added INTEGER NOT NULL,
        PRIMARY KEY (work_key, album_id, uri)
    );
    CREATE TABLE IF NOT EXISTS favorite_albums (
        -- What the library tells the album apart by, see
        -- `library::AlbumInfo`
        album_id TEXT PRIMARY KEY,
        -- The URI of its first track when it was marked, which finds the
        -- album again once a change to its tags gives it another id; NULL
        -- until it's been looked up in the library
        uri TEXT,
        added INTEGER NOT NULL
    );
    -- What the moves of the stats of renamed files did, see `moves`: a run
    -- of moves at a time; what each side had before, NULL where it had
    -- nothing; the numbers of the listens moved, by commas; and how many
    -- favorite recordings and albums. Nothing reads it while Dismas runs;
    -- it keeps the runs of a year, or more when they're far apart, see
    -- `apply_moves()`
    CREATE TABLE IF NOT EXISTS uri_moves (
        run INTEGER NOT NULL,
        moved INTEGER NOT NULL,
        old_uri TEXT NOT NULL,
        new_uri TEXT NOT NULL,
        old_plays INTEGER,
        old_heard INTEGER,
        old_last_played INTEGER,
        old_favorited INTEGER,
        new_plays INTEGER,
        new_heard INTEGER,
        new_last_played INTEGER,
        new_favorited INTEGER,
        listen_rows TEXT NOT NULL,
        recordings INTEGER NOT NULL,
        albums INTEGER NOT NULL
    );";

const DAY: i64 = 24 * 60 * 60;
// How long the log keeps the listens: a year, as `plays@-1y` counts the
// plays of, which is a day longer in a leap year; by the log's own time,
// see `kept_from()`
const KEPT: i64 = 366 * DAY;
// The most that a stretch without a listen counts for in that time: more
// than the stretches between listening, so that a listener who listens
// once a week keeps the year of the clock
const GAP_COUNTED: i64 = 7 * DAY;
// As the built-in smart playlists had them before they were rules: how far
// back Most Played looks; how long the tracks of Not Heard Lately haven't
// been heard, about 2 months, and the plays they need, all time, to have
// been played often; and the number of tracks in each
#[cfg(test)]
const MOST_PLAYED_SPAN: i64 = 182 * DAY;
#[cfg(test)]
const NOT_HEARD_SPAN: i64 = 61 * DAY;
#[cfg(test)]
const NOT_HEARD_PLAYS: u32 = 3;
#[cfg(test)]
const SMART_PLAYLIST_SIZE: i64 = 100;

// A listen is logged from 30 s, or half of a shorter track
const LOGGED: u64 = 30;
// and counts as a play from half the track, or 4 minutes if that's less,
// as on Last.fm
const PLAYED: u64 = 4 * 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listen {
    pub(crate) uri: String,
    // Seconds since the epoch
    pub(crate) ended: i64,
    // Seconds heard
    pub(crate) heard: u64,
    // Whether it counts as a play
    pub(crate) counted: bool,
    // The row it was saved in while it went on, see
    // `ListenTracker::saved_as()`, which it takes the place of
    pub(crate) row: Option<SavedRow>,
}

// A row of the log that a listen that goes on was saved in: by its number,
// and the end it was saved with, as another listen can take the number of
// a row that's gone; not by its URI, which a file renamed meanwhile can
// have changed, see `write_listen()`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SavedRow {
    pub(crate) id: i64,
    pub(crate) ended: i64,
}

// What was heard of a track, from its totals
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TrackStats {
    pub(crate) plays: u32,
    // Seconds since the epoch: the end of the last listen logged, whether
    // it counted as a play or not
    pub(crate) last_heard: i64,
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// The seconds a listen needs to be logged, and to count as a play; a
// track of unknown length needs 30 s and 4 minutes
fn thresholds(duration: u64) -> (u64, u64) {
    if duration == 0 {
        return (LOGGED, PLAYED);
    }
    let half = duration.div_ceil(2);
    (half.min(LOGGED), half.min(PLAYED))
}

// Measures how long the track playing is heard, from the positions the
// player reports. They're whole seconds, sent four times a second, so a
// step of a second or two is playback; seeks, resume points and going
// back to the start jump further, or backwards, and add nothing
#[derive(Debug, Default)]
pub(crate) struct ListenTracker {
    // The URI and the duration of the track
    track: Option<(String, u64)>,
    heard: u64,
    last: Option<u64>,
    // The row the listen so far was saved in, see `saved_as()`
    row: Option<SavedRow>,
}

impl ListenTracker {
    pub(crate) fn start(&mut self, uri: String, duration: u64) {
        self.track = Some((uri, duration));
        self.heard = 0;
        self.last = None;
        self.row = None;
    }

    pub(crate) fn advance(&mut self, position: u64, playing: bool) {
        if self.track.is_none() {
            return;
        }
        if playing
            && let Some(step) = self.last.and_then(|last| position.checked_sub(last))
            && (1..=2).contains(&step)
        {
            self.heard += step;
        }
        self.last = Some(position);
    }

    // The listen so far, if it was heard long enough to log, which goes on
    pub(crate) fn so_far(&self, ended: i64) -> Option<Listen> {
        let (uri, duration) = self.track.as_ref()?;
        let (logged, played) = thresholds(*duration);
        (self.heard >= logged).then(|| Listen {
            uri: uri.clone(),
            ended,
            heard: self.heard,
            counted: self.heard >= played,
            row: self.row,
        })
    }

    // The listen so far was saved in `row` while it goes on. When it ends,
    // it takes the place of that row, so that it's still one listen, and
    // counts as a play once
    pub(crate) fn saved_as(&mut self, row: SavedRow) {
        self.row = Some(row);
    }

    // The track playing has another file now, as one renamed that the
    // queue followed: what's heard from now on is a listen to it, with
    // what was heard before
    pub(crate) fn follow(&mut self, uri: String) {
        if let Some((track, _)) = &mut self.track {
            *track = uri;
        }
    }

    // The listen, if it was heard long enough to log. The track stays, so
    // playing it again, e.g. once the queue finished, is another listen
    pub(crate) fn finish(&mut self, ended: i64) -> Option<Listen> {
        let listen = self.so_far(ended);
        self.heard = 0;
        self.row = None;
        listen
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

fn data_dir() -> PathBuf {
    glib::user_data_dir().join("dismas")
}

// Each thread keeps its connection, as the library's do: the listens are
// written in the threads of GLib's pool, or on the main thread when quitting
thread_local! {
    static CONNECTION: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

fn with_connection<T>(
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    CONNECTION.with_borrow_mut(|connection| {
        let conn = match connection {
            Some(conn) => conn,
            None => connection.insert(open()?),
        };
        counting_writes(conn, &WRITES, query)
    })
}

// Puts a plays.db in memory in place of the user's, as the connection of
// the test's own thread, for a test that goes through what the UI calls
#[cfg(test)]
pub(crate) fn use_test_plays() {
    CONNECTION.set(Some(tests::test_db()));
}

// Runs `query`, and changes `writes`, which `writes()` reads, if it wrote
// anything. Once what it wrote is committed, so that what's read with the
// number from before is never newer than that number. The count is given,
// so that a test counts in its own, which no other test writes to
fn counting_writes<T>(
    conn: &mut Connection,
    writes: &AtomicU64,
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let changes = conn.total_changes();
    let result = query(conn);
    if conn.total_changes() != changes {
        writes.fetch_add(1, Ordering::SeqCst);
    }
    result
}

// How many times plays.db was written to, in any thread, so that what a
// search reads from it can be kept while it stays the same, see `writes()`
static WRITES: AtomicU64 = AtomicU64::new(0);

// A number that changes each time plays.db is written to. What's read
// after taking it is at least as new as the number
pub(crate) fn writes() -> u64 {
    WRITES.load(Ordering::SeqCst)
}

fn open() -> rusqlite::Result<Connection> {
    let dir = data_dir();
    // The history is the user's own, as the XDG spec asks of the folders
    // an app makes
    glib::mkdir_with_parents(&dir, 0o700);
    open_at(&dir.join("plays.db"))
}

// Two threads that opened a new plays.db at once collided, as for the
// library, see `library::open_or_recreate()`, and the write that one of
// them opened it for was lost. A lock of its own, so that the two never
// nest
static OPENING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn open_at(path: &std::path::Path) -> rusqlite::Result<Connection> {
    let _opening = OPENING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    migrate(&mut conn)?;
    Ok(conn)
}

// Unlike the library, the tables are never made again: a later version
// changes them in place. Version 2 only adds the favorites table,
// version 3 the favorite works and recordings, version 4 the favorite
// albums, and version 5 the journal of the moves, `uri_moves`, as each
// statement of the schema leaves a table that's already there as it is.
// A database from a newer Dismas is left as it is
fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version >= SCHEMA_VERSION {
        return Ok(());
    }

    // Another thread can be opening the database too, so the version is
    // checked again once this one has the database to itself
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < SCHEMA_VERSION {
        debug!("Play stats schema version {version}, updating it to {SCHEMA_VERSION}");
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()
}

// Bumped each time the history is cleared, before it is: a listen that
// ended before, still being written in the background, is dropped
static HISTORY_GENERATION: AtomicU64 = AtomicU64::new(0);

// What a listen that ends now is recorded with
pub(crate) fn history_generation() -> u64 {
    HISTORY_GENERATION.load(Ordering::SeqCst)
}

// Logs the listen, adds it to the totals of its track, and drops the
// listens older than a year; unless the history was cleared since the
// listen ended, at `generation`. That's checked once the database is this
// thread's to write, as clearing it bumps the generation first
// Writes the listen, and gives the row it's in, which a listen that goes
// on takes the place of when it ends
pub(crate) fn record(listen: &Listen, generation: u64) -> Option<SavedRow> {
    let result = with_connection(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if history_generation() != generation {
            debug!(
                "Dropping the listen to {}, from before the history was cleared",
                listen.uri
            );
            return Ok(None);
        }
        let row = write_listen(&tx, listen)?;
        tx.commit()?;
        Ok(Some(SavedRow {
            id: row,
            ended: listen.ended,
        }))
    });
    result.unwrap_or_else(|e| {
        warn!("Unable to record the listen to {}: {e}", listen.uri);
        None
    })
}

#[cfg(test)]
fn insert_listen(conn: &mut Connection, listen: &Listen) -> rusqlite::Result<i64> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = write_listen(&tx, listen)?;
    tx.commit()?;
    Ok(row)
}

fn write_listen(tx: &rusqlite::Transaction, listen: &Listen) -> rusqlite::Result<i64> {
    // What the row it was saved in while it went on has, which the totals
    // count already, with its URI, which a file renamed meanwhile can have
    // changed: the listen goes on at it, so that it's still one listen,
    // and its totals are that URI's. By its end too, in case the row is
    // gone and another listen took its number
    let saved: Option<(i64, String, i64, bool)> = match listen.row {
        Some(row) => tx
            .query_row(
                "SELECT rowid, uri, heard, counted FROM listens WHERE rowid = ?1 AND ended = ?2",
                params![row.id, row.ended],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?,
        None => None,
    };
    let (row, uri, heard_before, counted_before) = if let Some((row, uri, heard, counted)) = saved {
        tx.execute(
            "UPDATE listens SET ended = ?2, heard = ?3, counted = ?4 WHERE rowid = ?1",
            params![row, listen.ended, listen.heard as i64, listen.counted],
        )?;
        (row, uri, heard, counted)
    } else {
        tx.execute(
            "INSERT INTO listens (uri, ended, heard, counted) VALUES (?1, ?2, ?3, ?4)",
            params![
                listen.uri,
                listen.ended,
                listen.heard as i64,
                listen.counted
            ],
        )?;
        (tx.last_insert_rowid(), listen.uri.clone(), 0, false)
    };
    // The listens are written in different threads, and the last of two
    // close together can be written first
    tx.execute(
        "INSERT INTO totals (uri, plays, heard, last_played) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (uri) DO UPDATE SET
             plays = plays + excluded.plays,
             heard = heard + excluded.heard,
             last_played = MAX(last_played, excluded.last_played)",
        params![
            uri,
            i64::from(listen.counted && !counted_before),
            (listen.heard as i64 - heard_before).max(0),
            listen.ended
        ],
    )?;
    // Housekeeping, which mustn't lose the listen when it fails
    if let Err(e) = prune(
        tx,
        "SELECT ended FROM listens WHERE ended <= ?1 ORDER BY ended DESC",
        "DELETE FROM listens WHERE ended < ?1",
        listen.ended,
    ) {
        warn!("Unable to drop the listens older than a year: {e}");
    }
    Ok(row)
}

// Drops the rows of a log that `kept_from()` doesn't keep, from `time`, the
// time of the row written: `times` gives the times of the log up to it,
// from the newest, and `drop` drops those before the time it's given
fn prune(tx: &rusqlite::Transaction, times: &str, drop: &str, time: i64) -> rusqlite::Result<()> {
    let kept = {
        let mut stmt = tx.prepare_cached(times)?;
        kept_from(stmt.query_map([time], |row| row.get(0))?)?
    };
    if let Some(kept) = kept {
        tx.execute(drop, [kept])?;
    }
    Ok(())
}

// The oldest time that a log keeps, `newest_first` being its times from
// the one written to the oldest; none when it keeps them all. The log goes
// by its own time, as the clock can be wrong: each stretch between two of
// its times counts for its length, but `GAP_COUNTED` at most, and the times
// that the stretches after them add up to more than `KEPT` for are
// dropped. Equal times go together, as there's no stretch between them.
// Each time is no older by this than by the clock, so nothing is dropped
// that a year by the clock wouldn't drop. A clock set ahead makes one
// stretch, which counts for a week: the log drops its listens a week early
// at most, and only while the clock is wrong, as once it's put right the
// times written start at the real time, before the ones written ahead. A
// clock set back writes the oldest time, which drops nothing, and isn't
// dropped, as the walk starts there
fn kept_from(
    newest_first: impl IntoIterator<Item = rusqlite::Result<i64>>,
) -> rusqlite::Result<Option<i64>> {
    let mut times = newest_first.into_iter();
    let Some(mut kept) = times.next().transpose()? else {
        return Ok(None);
    };
    let mut age: i64 = 0;
    for time in times {
        let time = time?;
        age = age.saturating_add(kept.saturating_sub(time).clamp(0, GAP_COUNTED));
        if age > KEPT {
            return Ok(Some(kept));
        }
        kept = time;
    }
    Ok(None)
}

// Forgets the listens and the totals of the tracks, but not the favorites,
// which are marked rather than heard; and the journal of the moves of the
// stats of renamed files, and the copies kept before the first and the
// last large run, which have them too, see `moves`
pub(crate) fn clear_history() -> rusqlite::Result<()> {
    HISTORY_GENERATION.fetch_add(1, Ordering::SeqCst);
    with_connection(delete_history)?;
    // Each is tried, and the first that couldn't be removed is told
    let mut failed = None;
    for path in moves::copy_files(&data_dir()) {
        if let Err(e) = crate::utils::remove_if_exists(&path) {
            warn!("Unable to remove {path:?}: {e}");
            failed.get_or_insert(path);
        }
    }
    failed.map_or(Ok(()), |path| Err(rusqlite::Error::InvalidPath(path)))
}

fn delete_history(conn: &mut Connection) -> rusqlite::Result<()> {
    // What was deleted is overwritten in the file, rather than left in
    // pages that are only marked as free, and the log of the changes is
    // emptied once they're in it
    conn.pragma_update(None, "secure_delete", true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM listens", [])?;
    tx.execute("DELETE FROM totals", [])?;
    tx.execute("DELETE FROM uri_moves", [])?;
    tx.commit()?;
    // A checkpoint that another connection holds up doesn't fail: its first
    // column says it was blocked. The next one empties the log then
    match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(0) => {}
        Ok(_) => debug!("Unable to empty the log of the play stats: it's in use"),
        Err(e) => debug!("Unable to empty the log of the play stats: {e}"),
    }
    Ok(())
}

// The URIs of the last tracks heard, in the order they were last heard,
// so that the movements of a work play in their order: Recently Played
// before it was a rule, which the rule is checked against
// (`recently_played_and_not_heard_lately_are_rules`), and which the tests
// read the listens with
#[cfg(test)]
fn query_recently_played(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT uri FROM (
             SELECT uri, MAX(ended) AS last, MAX(rowid) AS logged FROM listens
             GROUP BY uri ORDER BY last DESC, logged DESC LIMIT ?1
         ) ORDER BY last, logged",
    )?;
    stmt.query_map([SMART_PLAYLIST_SIZE], |row| row.get(0))?
        .collect()
}

// The URIs of the tracks played the most in the last 6 months. Tracks
// with the same number of plays are in the order they were last heard,
// so that a work heard through keeps its movements in order: Most Played
// before it was a rule, which the rule is checked against
#[cfg(test)]
fn query_most_played(conn: &Connection, now: i64) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT uri FROM (
             SELECT uri, COUNT(*) AS plays, MAX(ended) AS last, MAX(rowid) AS logged
             FROM listens WHERE counted AND ended >= ?1
             GROUP BY uri ORDER BY plays DESC, last DESC, logged DESC LIMIT ?2
         ) ORDER BY plays DESC, last, logged",
    )?;
    stmt.query_map([now - MOST_PLAYED_SPAN, SMART_PLAYLIST_SIZE], |row| {
        row.get(0)
    })?
    .collect()
}

// The URIs of the tracks played the most, all time, that haven't been
// heard in the last 2 months, even for less than a play. Tracks with the
// same number of plays are in the order they were last heard, so that a
// work heard through keeps its movements in order, and the ones kept are
// those that went unheard the longest: Not Heard Lately before it was a
// rule, which the rule is checked against
#[cfg(test)]
fn query_not_heard_lately(conn: &Connection, now: i64) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT uri FROM totals WHERE plays >= ?1 AND last_played < ?2
         ORDER BY plays DESC, last_played LIMIT ?3",
    )?;
    stmt.query_map(
        params![NOT_HEARD_PLAYS, now - NOT_HEARD_SPAN, SMART_PLAYLIST_SIZE],
        |row| row.get(0),
    )?
    .collect()
}

// The totals of the tracks heard, by URI, for the shuffle; the tracks
// never heard are left out
pub(crate) fn track_stats(uris: &[String]) -> HashMap<String, TrackStats> {
    match with_connection(|conn| query_track_stats(conn, uris)) {
        Ok(stats) => stats,
        Err(e) => {
            warn!("Unable to load the play stats of the tracks: {e}");
            HashMap::new()
        }
    }
}

fn query_all_track_stats(conn: &Connection) -> rusqlite::Result<HashMap<String, TrackStats>> {
    let mut stmt = conn.prepare("SELECT uri, plays, last_played FROM totals")?;
    stmt.query_map([], |row| {
        let track = TrackStats {
            plays: row.get(1)?,
            last_heard: row.get(2)?,
        };
        Ok((row.get(0)?, track))
    })?
    .collect()
}

fn query_track_stats(
    conn: &mut Connection,
    uris: &[String],
) -> rusqlite::Result<HashMap<String, TrackStats>> {
    // A single read, rather than one for each track
    let tx = conn.transaction()?;
    let mut stats = HashMap::new();
    {
        let mut stmt = tx.prepare_cached("SELECT plays, last_played FROM totals WHERE uri = ?1")?;
        for uri in uris {
            let mut rows = stmt.query([uri])?;
            if let Some(row) = rows.next()? {
                let track = TrackStats {
                    plays: row.get(0)?,
                    last_heard: row.get(1)?,
                };
                stats.insert(uri.clone(), track);
            }
        }
    }
    tx.commit()?;
    Ok(stats)
}

// The favorites are read and written on the main thread, as each is a
// single row. If they were written in GLib's pool, like the listens, two
// clicks on the heart close together could be written in the wrong order
pub(crate) fn is_favorite(uri: &str) -> bool {
    match with_connection(|conn| query_is_favorite(conn, uri)) {
        Ok(favorite) => favorite,
        Err(e) => {
            warn!("Unable to find whether {uri} is a favorite: {e}");
            false
        }
    }
}

fn query_is_favorite(conn: &Connection, uri: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT 1 FROM favorites WHERE uri = ?1")?
        .exists([uri])
}

pub(crate) fn set_favorite(uri: &str, favorite: bool) {
    let result = with_connection(|conn| {
        if favorite {
            insert_favorite(conn, uri, now())
        } else {
            delete_favorite(conn, uri)
        }
    });
    if let Err(e) = result {
        warn!("Unable to change whether {uri} is a favorite: {e}");
    }
}

// Marking a favorite again keeps its place in the list
fn insert_favorite(conn: &Connection, uri: &str, added: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO favorites (uri, added) VALUES (?1, ?2)",
        params![uri, added],
    )?;
    Ok(())
}

fn delete_favorite(conn: &Connection, uri: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM favorites WHERE uri = ?1", [uri])?;
    Ok(())
}

// The URIs of the favorites, in the order they were marked, so that the
// movements of a work marked one after another play in their order
pub(crate) fn favorites() -> Vec<String> {
    match with_connection(|conn| query_favorites(conn)) {
        Ok(uris) => uris,
        Err(e) => {
            warn!("Unable to load the favorite tracks: {e}");
            Vec::new()
        }
    }
}

fn query_favorites(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT uri FROM favorites ORDER BY added, rowid")?;
    stmt.query_map([], |row| row.get(0))?.collect()
}

// A recording of a work marked as a favorite: the work, the album, and
// the URI of the recording's first track, which tells two recordings of
// the work on one album apart
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FavoriteRecording {
    pub(crate) work_key: String,
    pub(crate) album_id: String,
    pub(crate) uri: String,
}

// The favorite works and recordings are read and written on the main
// thread too, like the favorite tracks

// Whether any of the works of `keys` is marked as a favorite. Not by its
// favorite recordings, which only their own menus unmark
pub(crate) fn is_any_favorite_work(keys: &[String]) -> bool {
    with_connection(|conn| {
        let mut stmt = conn.prepare_cached("SELECT 1 FROM favorite_works WHERE key = ?1")?;
        for key in keys {
            if stmt.exists([key])? {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .unwrap_or_else(|e| {
        warn!("Unable to find whether works {keys:?} are favorites: {e}");
        false
    })
}

pub(crate) fn set_favorite_work(key: &str, favorite: bool) {
    let result = with_connection(|conn| set_work(conn, key, favorite, now()));
    if let Err(e) = result {
        warn!("Unable to change whether work {key} is a favorite: {e}");
    }
}

// Unmarks the works of `keys`, together
pub(crate) fn unset_favorite_works(keys: &[String]) {
    let result = with_connection(|conn| {
        let tx = conn.transaction()?;
        {
            let mut delete = tx.prepare("DELETE FROM favorite_works WHERE key = ?1")?;
            for key in keys {
                delete.execute([key])?;
            }
        }
        tx.commit()
    });
    if let Err(e) = result {
        warn!("Unable to unmark works {keys:?} as favorites: {e}");
    }
}

// Marking one again keeps its place in the list, as for the tracks
fn set_work(conn: &Connection, key: &str, favorite: bool, added: i64) -> rusqlite::Result<usize> {
    if favorite {
        conn.execute(
            "INSERT OR IGNORE INTO favorite_works (key, added) VALUES (?1, ?2)",
            params![key, added],
        )
    } else {
        conn.execute("DELETE FROM favorite_works WHERE key = ?1", [key])
    }
}

pub(crate) fn is_favorite_recording(recording: &FavoriteRecording) -> bool {
    with_connection(|conn| {
        conn.prepare_cached(
            "SELECT 1 FROM favorite_recordings
             WHERE work_key = ?1 AND album_id = ?2 AND uri = ?3",
        )?
        .exists(params![
            recording.work_key,
            recording.album_id,
            recording.uri
        ])
    })
    .unwrap_or_else(|e| {
        warn!("Unable to find whether a recording is a favorite: {e}");
        false
    })
}

// The favorite recordings, to check what marking them writes
#[cfg(test)]
fn query_favorite_recordings(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashSet<FavoriteRecording>> {
    let mut stmt = conn.prepare("SELECT work_key, album_id, uri FROM favorite_recordings")?;
    stmt.query_map([], |row| {
        Ok(FavoriteRecording {
            work_key: row.get(0)?,
            album_id: row.get(1)?,
            uri: row.get(2)?,
        })
    })?
    .collect()
}

pub(crate) fn set_favorite_recording(recording: &FavoriteRecording, favorite: bool) {
    let result = with_connection(|conn| set_recording(conn, recording, favorite, now()));
    if let Err(e) = result {
        warn!("Unable to change whether a recording is a favorite: {e}");
    }
}

fn set_recording(
    conn: &Connection,
    recording: &FavoriteRecording,
    favorite: bool,
    added: i64,
) -> rusqlite::Result<usize> {
    let FavoriteRecording {
        work_key,
        album_id,
        uri,
    } = recording;
    if favorite {
        conn.execute(
            "INSERT OR IGNORE INTO favorite_recordings (work_key, album_id, uri, added)
             VALUES (?1, ?2, ?3, ?4)",
            params![work_key, album_id, uri, added],
        )
    } else {
        conn.execute(
            "DELETE FROM favorite_recordings WHERE work_key = ?1 AND album_id = ?2 AND uri = ?3",
            params![work_key, album_id, uri],
        )
    }
}

// What the search syntax looks into in plays.db, by URI, read only as far
// as a search needs it, see `search_query::Needs`
#[derive(Clone, Debug, Default)]
pub(crate) struct SearchStats {
    // The totals of the tracks heard, for `plays:` and `played:`
    pub(crate) heard: HashMap<String, TrackStats>,
    // When each listen that counted as a play ended, from the first, for
    // `plays@-26w:`
    pub(crate) listens: HashMap<String, Vec<i64>>,
    // When each favorite track was marked, for `is:favorite` and
    // `favorited:`
    pub(crate) favorites: HashMap<String, i64>,
    // The ids of the favorite albums, for `is:favorite-album`
    pub(crate) favorite_albums: BTreeSet<String>,
    // The keys of the favorite works, and of the works with a favorite
    // recording, for `is:favorite-work`, which widens them to the works
    // that are one with them, see `library::WorkListings`
    pub(crate) favorite_works: std::collections::HashSet<String>,
}

pub(crate) fn search_stats(needs: &crate::search_query::Needs) -> SearchStats {
    match with_connection(|conn| query_search_stats(conn, needs)) {
        Ok(stats) => stats,
        Err(e) => {
            warn!("Unable to load the play stats for a search: {e}");
            SearchStats::default()
        }
    }
}

fn query_search_stats(
    conn: &Connection,
    needs: &crate::search_query::Needs,
) -> rusqlite::Result<SearchStats> {
    let mut stats = SearchStats::default();
    if needs.stats {
        stats.heard = query_all_track_stats(conn)?;
    }
    if needs.listens {
        let mut stmt =
            conn.prepare("SELECT uri, ended FROM listens WHERE counted ORDER BY ended")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            stats
                .listens
                .entry(row.get(0)?)
                .or_insert_with(Vec::new)
                .push(row.get(1)?);
        }
    }
    if needs.favorites {
        let mut stmt = conn.prepare("SELECT uri, added FROM favorites")?;
        stats.favorites = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
    }
    if needs.favorite_albums {
        stats.favorite_albums = query_favorite_album_ids(conn)?;
    }
    if needs.favorite_works {
        stats.favorite_works = query_favorite_work_keys(conn)?;
    }
    Ok(stats)
}

// The keys of the works that are favorites, or have a favorite recording,
// which the Works page marks
pub(crate) fn favorite_work_keys() -> std::collections::HashSet<String> {
    with_connection(|conn| query_favorite_work_keys(conn)).unwrap_or_else(|e| {
        warn!("Unable to load the favorite works: {e}");
        Default::default()
    })
}

fn query_favorite_work_keys(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut stmt = conn
        .prepare("SELECT key FROM favorite_works UNION SELECT work_key FROM favorite_recordings")?;
    stmt.query_map([], |row| row.get(0))?.collect()
}

// An album marked as a favorite, and the URI of its first track, once it's
// been looked up in the library
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FavoriteAlbum {
    pub(crate) id: String,
    pub(crate) uri: Option<String>,
}

// The favorite albums are read and written on the main thread too, like
// the favorite tracks. Albums marked together, from a selection, keep the
// order they're given in
pub(crate) fn set_favorite_albums(ids: &[String], favorite: bool) {
    let result = with_connection(|conn| set_albums(conn, ids, favorite, now()));
    if let Err(e) = result {
        warn!("Unable to change whether albums are favorites: {e}");
    }
}

// Marking one again keeps its place in the list, and its first track
fn set_albums(
    conn: &mut Connection,
    ids: &[String],
    favorite: bool,
    added: i64,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    if favorite {
        let mut insert =
            tx.prepare("INSERT OR IGNORE INTO favorite_albums (album_id, added) VALUES (?1, ?2)")?;
        for id in ids {
            insert.execute(params![id, added])?;
        }
    } else {
        let mut delete = tx.prepare("DELETE FROM favorite_albums WHERE album_id = ?1")?;
        for id in ids {
            delete.execute([id])?;
        }
    }
    tx.commit()
}

// The ids of the favorite albums, in a set whose order doesn't change
pub(crate) fn favorite_album_ids() -> BTreeSet<String> {
    with_connection(|conn| query_favorite_album_ids(conn)).unwrap_or_else(|e| {
        warn!("Unable to load the favorite albums: {e}");
        Default::default()
    })
}

fn query_favorite_album_ids(conn: &Connection) -> rusqlite::Result<BTreeSet<String>> {
    let mut stmt = conn.prepare("SELECT album_id FROM favorite_albums")?;
    stmt.query_map([], |row| row.get(0))?.collect()
}

// The favorite albums, in the order they were marked
pub(crate) fn favorite_albums() -> Vec<FavoriteAlbum> {
    with_connection(|conn| query_favorite_albums(conn)).unwrap_or_else(|e| {
        warn!("Unable to load the favorite albums: {e}");
        Vec::new()
    })
}

fn query_favorite_albums(conn: &Connection) -> rusqlite::Result<Vec<FavoriteAlbum>> {
    let mut stmt =
        conn.prepare("SELECT album_id, uri FROM favorite_albums ORDER BY added, rowid")?;
    stmt.query_map([], |row| {
        Ok(FavoriteAlbum {
            id: row.get(0)?,
            uri: row.get(1)?,
        })
    })?
    .collect()
}

// What follows the favorite albums through changes to the library: the
// albums whose ids changed, as (old id, new id), and the URIs of the first
// tracks of the albums looked up since they were marked, as (id, URI)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FavoriteAlbumUpdates {
    pub(crate) moves: Vec<(String, String)>,
    pub(crate) uris: Vec<(String, String)>,
}

// Follows the favorite albums to their new ids, and keeps the URIs of their
// first tracks. An album unmarked meanwhile stays unmarked, and one that
// moves onto a favorite stays in that one's place
pub(crate) fn update_favorite_albums(updates: &FavoriteAlbumUpdates) {
    if updates.moves.is_empty() && updates.uris.is_empty() {
        return;
    }
    let result = with_connection(|conn| update_albums(conn, updates));
    if let Err(e) = result {
        warn!("Unable to update the favorite albums: {e}");
    }
}

fn update_albums(conn: &mut Connection, updates: &FavoriteAlbumUpdates) -> rusqlite::Result<()> {
    let FavoriteAlbumUpdates { moves, uris } = updates;
    let tx = conn.transaction()?;
    {
        let mut move_to =
            tx.prepare("UPDATE OR IGNORE favorite_albums SET album_id = ?2 WHERE album_id = ?1")?;
        let mut delete = tx.prepare("DELETE FROM favorite_albums WHERE album_id = ?1")?;
        for (old, new) in moves {
            move_to.execute([old, new])?;
            delete.execute([old])?;
        }
        let mut set_uri =
            tx.prepare("UPDATE favorite_albums SET uri = ?2 WHERE album_id = ?1 AND uri IS NULL")?;
        for (id, uri) in uris {
            set_uri.execute([id, uri])?;
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn
    }

    fn listen(uri: &str, ended: i64, heard: u64) -> Listen {
        Listen {
            uri: uri.to_string(),
            ended,
            heard,
            counted: false,
            row: None,
        }
    }

    // Positions as the player reports them, four times a second
    fn play(tracker: &mut ListenTracker, from: u64, to: u64, playing: bool) {
        for quarter in from * 4..=to * 4 {
            tracker.advance(quarter / 4, playing);
        }
    }

    fn heard(tracker: &mut ListenTracker) -> Option<u64> {
        tracker.finish(0).map(|listen| listen.heard)
    }

    // Two threads open a new plays.db at once, each for a write, a few
    // times over
    #[test]
    fn two_threads_open_a_new_plays_db_at_once() {
        use std::sync::{Arc, Barrier};

        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-plays-open-XXXXXX")).unwrap();
        let mut failed = Vec::new();
        for round in 0..10 {
            let path = dir.join(format!("plays-{round}.db"));
            let barrier = Arc::new(Barrier::new(2));
            let threads: Vec<_> = (0..2)
                .map(|thread| {
                    let (path, barrier) = (path.clone(), Arc::clone(&barrier));
                    std::thread::spawn(move || {
                        barrier.wait();
                        open_at(&path)?.execute(
                            "INSERT INTO favorites (uri, added) VALUES (?1, 0)",
                            [format!("file:///{thread}")],
                        )
                    })
                })
                .collect();
            for thread in threads {
                if let Err(e) = thread.join().unwrap() {
                    failed.push(format!("round {round}: {e}"));
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(failed, Vec::<String>::new());
    }

    #[test]
    fn steady_playback_is_heard() {
        let mut tracker = ListenTracker::default();
        tracker.start("file:///a.opus".to_string(), 300);
        tracker.advance(0, false);
        play(&mut tracker, 0, 100, true);
        assert_eq!(heard(&mut tracker), Some(100));
    }

    #[test]
    fn a_late_position_is_still_heard() {
        let mut tracker = ListenTracker::default();
        tracker.start("file:///a.opus".to_string(), 300);
        play(&mut tracker, 0, 40, true);
        play(&mut tracker, 42, 60, true);
        assert_eq!(heard(&mut tracker), Some(60));
    }

    #[test]
    fn jumps_and_pauses_are_not_heard() {
        let mut tracker = ListenTracker::default();
        tracker.start("file:///a.opus".to_string(), 600);
        play(&mut tracker, 0, 40, true);
        // A seek forward
        play(&mut tracker, 100, 120, true);
        // Paused
        play(&mut tracker, 120, 150, false);
        // Going back to the start
        play(&mut tracker, 0, 10, true);
        assert_eq!(heard(&mut tracker), Some(70));
    }

    #[test]
    fn a_resume_point_is_not_heard() {
        let mut tracker = ListenTracker::default();
        tracker.start("file:///a.opus".to_string(), 600);
        tracker.advance(0, false);
        tracker.advance(200, false);
        play(&mut tracker, 200, 240, true);
        assert_eq!(heard(&mut tracker), Some(40));
    }

    #[test]
    fn nothing_is_heard_without_a_track() {
        let mut tracker = ListenTracker::default();
        play(&mut tracker, 0, 100, true);
        assert_eq!(heard(&mut tracker), None);

        tracker.start("file:///a.opus".to_string(), 300);
        play(&mut tracker, 0, 100, true);
        tracker.clear();
        play(&mut tracker, 100, 200, true);
        assert_eq!(heard(&mut tracker), None);
    }

    #[test]
    fn playing_a_track_again_is_another_listen() {
        let mut tracker = ListenTracker::default();
        tracker.start("file:///a.opus".to_string(), 60);
        play(&mut tracker, 0, 60, true);
        assert_eq!(heard(&mut tracker), Some(60));
        assert_eq!(heard(&mut tracker), None);

        play(&mut tracker, 0, 45, true);
        assert_eq!(heard(&mut tracker), Some(45));
    }

    #[test]
    fn long_tracks_need_30_seconds_and_4_minutes() {
        let mut tracker = ListenTracker::default();
        let mut listen_after = |seconds| {
            tracker.start("file:///a.opus".to_string(), 1200);
            play(&mut tracker, 0, seconds, true);
            tracker.finish(0).map(|listen| listen.counted)
        };
        assert_eq!(listen_after(29), None);
        assert_eq!(listen_after(30), Some(false));
        assert_eq!(listen_after(239), Some(false));
        assert_eq!(listen_after(240), Some(true));
    }

    #[test]
    fn short_tracks_need_half_of_them() {
        let mut tracker = ListenTracker::default();
        let mut listen_after = |seconds| {
            tracker.start("file:///a.opus".to_string(), 21);
            play(&mut tracker, 0, seconds, true);
            tracker.finish(0).map(|listen| listen.counted)
        };
        assert_eq!(listen_after(10), None);
        assert_eq!(listen_after(11), Some(true));
    }

    #[test]
    fn mid_length_tracks_count_at_half() {
        let mut tracker = ListenTracker::default();
        let mut listen_after = |seconds| {
            tracker.start("file:///a.opus".to_string(), 180);
            play(&mut tracker, 0, seconds, true);
            tracker.finish(0).map(|listen| listen.counted)
        };
        assert_eq!(listen_after(29), None);
        assert_eq!(listen_after(30), Some(false));
        assert_eq!(listen_after(90), Some(true));
    }

    #[test]
    fn tracks_of_unknown_length_need_30_seconds_and_4_minutes() {
        let mut tracker = ListenTracker::default();
        let mut listen_after = |seconds| {
            tracker.start("file:///a.opus".to_string(), 0);
            play(&mut tracker, 0, seconds, true);
            tracker.finish(0).map(|listen| listen.counted)
        };
        assert_eq!(listen_after(29), None);
        assert_eq!(listen_after(30), Some(false));
        assert_eq!(listen_after(240), Some(true));
    }

    #[test]
    fn recently_played_is_in_the_order_last_heard_and_once_each() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        insert_listen(&mut conn, &listen("a", now - 300, 60)).unwrap();
        insert_listen(&mut conn, &listen("b", now - 200, 60)).unwrap();
        insert_listen(&mut conn, &listen("a", now - 100, 60)).unwrap();
        // Ended in the same second, but logged after
        insert_listen(&mut conn, &listen("c", now - 100, 60)).unwrap();
        assert_eq!(query_recently_played(&conn).unwrap(), ["b", "a", "c"]);
    }

    #[test]
    fn recently_played_keeps_the_latest_tracks() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        let size = SMART_PLAYLIST_SIZE;
        for i in 0..=size {
            insert_listen(&mut conn, &listen(&i.to_string(), now - size + i, 60)).unwrap();
        }
        let expected: Vec<String> = (1..=size).map(|i| i.to_string()).collect();
        assert_eq!(query_recently_played(&conn).unwrap(), expected);
    }

    #[test]
    fn a_listen_saved_as_it_goes_on_is_one_listen() {
        let mut conn = test_db();
        let mut tracker = ListenTracker::default();
        // Logged from 30 s, a play from 4 minutes
        tracker.start("song".to_string(), 600);
        tracker.advance(0, false);
        play(&mut tracker, 0, 20, true);
        // Too short to log, and what was heard is kept
        assert_eq!(tracker.so_far(100), None);
        play(&mut tracker, 20, 250, true);
        let saved = tracker.so_far(100).unwrap();
        assert_eq!((saved.heard, saved.counted, saved.row), (250, true, None));
        let id = insert_listen(&mut conn, &saved).unwrap();
        tracker.saved_as(SavedRow { id, ended: 100 });

        play(&mut tracker, 250, 400, true);
        let ended = tracker.finish(200).unwrap();
        assert!(ended.row.is_some());
        insert_listen(&mut conn, &ended).unwrap();
        let listens: Vec<(i64, i64, bool)> = conn
            .prepare("SELECT ended, heard, counted FROM listens")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(listens, [(200, 400, true)]);
        let totals: (i64, i64, i64) = conn
            .query_row(
                "SELECT plays, heard, last_played FROM totals WHERE uri = 'song'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(totals, (1, 400, 200));

        // Playing it again is another listen
        play(&mut tracker, 0, 60, true);
        let again = tracker.finish(300).unwrap();
        assert_eq!(again.row, None);
        insert_listen(&mut conn, &again).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM listens", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn writes_change_the_number_and_reads_dont() {
        let mut conn = test_db();
        let writes = AtomicU64::new(0);
        counting_writes(&mut conn, &writes, |conn| {
            conn.query_row("SELECT COUNT(*) FROM totals", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap();
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        counting_writes(&mut conn, &writes, |conn| insert_favorite(conn, "a", 1)).unwrap();
        assert_eq!(writes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_saved_listen_whose_row_is_gone_is_written_again() {
        let mut conn = test_db();
        let row = insert_listen(&mut conn, &listen("a", 100, 60)).unwrap();
        conn.execute("DELETE FROM listens", []).unwrap();
        // Another track's listen takes the number of the row
        let other = insert_listen(&mut conn, &listen("b", 150, 60)).unwrap();
        assert_eq!(other, row);
        let ended = Listen {
            row: Some(SavedRow {
                id: row,
                ended: 100,
            }),
            ..listen("a", 200, 90)
        };
        insert_listen(&mut conn, &ended).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM listens", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    fn played(uri: &str, ended: i64) -> Listen {
        Listen {
            counted: true,
            ..listen(uri, ended, 600)
        }
    }

    #[test]
    fn most_played_ranks_by_plays_in_the_last_6_months() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        insert_listen(&mut conn, &played("song", now - 3 * DAY)).unwrap();
        insert_listen(&mut conn, &played("song", now - 2 * DAY)).unwrap();
        insert_listen(&mut conn, &played("movement", now - DAY)).unwrap();
        // Heard, but not long enough to be a play
        insert_listen(&mut conn, &listen("skipped", now - DAY, 3000)).unwrap();
        // Played the most, but too long ago
        for days in 200..203 {
            insert_listen(&mut conn, &played("old", now - days * DAY)).unwrap();
        }
        assert_eq!(query_most_played(&conn, now).unwrap(), ["song", "movement"]);
    }

    #[test]
    fn a_work_played_as_often_keeps_its_order() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        insert_listen(&mut conn, &played("favorite", now - 2 * DAY)).unwrap();
        for (i, movement) in ["I", "II", "III", "IV"].iter().enumerate() {
            insert_listen(&mut conn, &played(movement, now - DAY + i as i64 * 600)).unwrap();
        }
        insert_listen(&mut conn, &played("favorite", now)).unwrap();
        assert_eq!(
            query_most_played(&conn, now).unwrap(),
            ["favorite", "I", "II", "III", "IV"]
        );
    }

    #[test]
    fn most_played_keeps_the_latest_of_as_many_plays() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        let size = SMART_PLAYLIST_SIZE;
        for i in 0..=size {
            insert_listen(&mut conn, &played(&i.to_string(), now - size + i)).unwrap();
        }
        let expected: Vec<String> = (1..=size).map(|i| i.to_string()).collect();
        assert_eq!(query_most_played(&conn, now).unwrap(), expected);
    }

    #[test]
    fn not_heard_lately_is_the_most_played_not_heard_in_2_months() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        let long_ago = now - 300 * DAY;
        for i in 0..3 {
            insert_listen(&mut conn, &played("three plays", long_ago + i)).unwrap();
        }
        for i in 0..5 {
            insert_listen(&mut conn, &played("five plays", long_ago + i)).unwrap();
        }
        // Heard lately, if only for less than a play
        for i in 0..8 {
            insert_listen(&mut conn, &played("heard lately", long_ago + i)).unwrap();
        }
        insert_listen(&mut conn, &listen("heard lately", now - 10 * DAY, 60)).unwrap();
        // Not played often enough
        for i in 0..2 {
            insert_listen(&mut conn, &played("two plays", long_ago + i)).unwrap();
        }
        // Played often more than a year ago, which only the totals keep
        for i in 0..4 {
            insert_listen(&mut conn, &played("year ago", now - 400 * DAY + i)).unwrap();
        }
        assert_eq!(
            query_not_heard_lately(&conn, now).unwrap(),
            ["five plays", "year ago", "three plays"]
        );
    }

    #[test]
    fn not_heard_lately_is_expressible_in_the_search_syntax() {
        use crate::search_query::{Candidate, Context, Mode, Query};

        let mut conn = test_db();
        let now = 1_800_000_000;
        let long_ago = now - 300 * DAY;
        for (uri, plays, last) in [
            ("five plays", 5, long_ago),
            ("three plays", 3, now - 62 * DAY),
            // Just inside the 61 days, which a day's precision would miss
            ("heard 60 days ago", 9, now - 61 * DAY + 3600),
            ("two plays", 2, long_ago),
        ] {
            for i in 0..plays {
                insert_listen(&mut conn, &played(uri, last - i)).unwrap();
            }
        }
        let query = Query::parse("plays:3.. played:<-61d", Mode::Search);
        let stats = query_search_stats(&conn, &query.needs()).unwrap();
        let mut found: Vec<&str> = stats
            .heard
            .iter()
            .filter(|(_, track)| {
                let candidate = Candidate {
                    plays: Some(i64::from(track.plays)),
                    played: Some(track.last_heard),
                    ..Default::default()
                };
                query.matches(&candidate, &Context { now })
            })
            .map(|(uri, _)| uri.as_str())
            .collect();
        found.sort_unstable();
        let mut expected = query_not_heard_lately(&conn, now).unwrap();
        expected.sort();
        assert_eq!(found, expected);
        assert_eq!(found, ["five plays", "three plays"]);
    }

    // The rules of the two lists give the tracks the lists gave before they
    // were rules, on a library that has every track heard, each listened to
    // at a time of its own, so that no order is left to chance
    #[test]
    fn recently_played_and_not_heard_lately_are_rules() {
        use crate::window::SmartPlaylist;

        use std::path::PathBuf;

        use gtk::gio::{self, prelude::FileExt};

        let mut conn = test_db();
        let now = 1_800_000_000;
        let paths: Vec<PathBuf> = (0..130)
            .map(|i| PathBuf::from(format!("/music/{i:03}.flac")))
            .collect();
        let uri = |path: &PathBuf| gio::File::for_path(path).uri().to_string();
        for (i, path) in paths.iter().enumerate() {
            let i = i as i64;
            // Up to 6 plays, months ago, and every fourth track heard
            // lately for less than a play; past 100 tracks heard, so that
            // Recently Played leaves some out
            for play in 0..i % 7 {
                let ended = now - (200 + i) * DAY + play;
                insert_listen(&mut conn, &played(&uri(path), ended)).unwrap();
            }
            if i % 4 == 0 {
                insert_listen(&mut conn, &listen(&uri(path), now - i * 3600, 60)).unwrap();
            }
        }
        let paths_of = |uris: Vec<String>| -> Vec<PathBuf> {
            uris.iter()
                .map(|uri| gio::File::for_uri(uri).path().unwrap())
                .collect()
        };
        let rule = |text: &str| {
            let query = crate::search_query::Query::parse(text, crate::search_query::Mode::Rule);
            let stats = query_search_stats(&conn, &query.rule_needs()).unwrap();
            crate::library::test_rule_paths(&paths, stats, text, now)
        };

        let recently = paths_of(query_recently_played(&conn).unwrap());
        assert_eq!(recently.len(), SMART_PLAYLIST_SIZE as usize);
        assert_eq!(rule(SmartPlaylist::RecentlyPlayed.rule()), recently);
        let not_heard = paths_of(query_not_heard_lately(&conn, now).unwrap());
        assert!(not_heard.len() > 20, "{not_heard:?}");
        assert_eq!(rule(SmartPlaylist::NotHeardLately.rule()), not_heard);
    }

    // Most Played's rule gives the tracks the list gave before it was a
    // rule: the plays of 26 weeks counted, not those before them, nor the
    // listens too short to be plays; on a library that has every track
    // heard, each last heard at a time of its own
    #[test]
    fn most_played_is_a_rule() {
        use std::path::PathBuf;

        use gtk::gio::{self, prelude::FileExt};

        use crate::window::SmartPlaylist;

        let mut conn = test_db();
        let now = 1_800_000_000;
        let paths: Vec<PathBuf> = (0..130)
            .map(|i| PathBuf::from(format!("/music/{i:03}.flac")))
            .collect();
        let uri = |path: &PathBuf| gio::File::for_path(path).uri().to_string();
        for (i, path) in paths.iter().enumerate() {
            let i = i as i64;
            // More plays long ago than lately, which don't count
            for play in 0..5 {
                let ended = now - (200 + i) * DAY + play;
                insert_listen(&mut conn, &played(&uri(path), ended)).unwrap();
            }
            if i % 5 == 0 {
                insert_listen(&mut conn, &listen(&uri(path), now - 190 * DAY, 60)).unwrap();
            }
            // Up to 6 plays lately, past 100 tracks played, so that some
            // are left out
            for play in 0..i % 7 {
                let ended = now - (i * 7 + play) * 3600;
                insert_listen(&mut conn, &played(&uri(path), ended)).unwrap();
            }
        }
        let expected: Vec<PathBuf> = query_most_played(&conn, now)
            .unwrap()
            .iter()
            .map(|uri| gio::File::for_uri(uri).path().unwrap())
            .collect();
        assert_eq!(expected.len(), SMART_PLAYLIST_SIZE as usize);
        let text = SmartPlaylist::MostPlayed.rule();
        let query = crate::search_query::Query::parse(text, crate::search_query::Mode::Rule);
        let stats = query_search_stats(&conn, &query.rule_needs()).unwrap();
        assert_eq!(
            crate::library::test_rule_paths(&paths, stats, text, now),
            expected
        );
    }

    #[test]
    fn a_work_not_heard_lately_keeps_its_order() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        for play in 0..3 {
            for (i, movement) in ["I", "II", "III"].iter().enumerate() {
                let ended = now - (100 - play) * DAY + i as i64 * 600;
                insert_listen(&mut conn, &played(movement, ended)).unwrap();
            }
        }
        assert_eq!(
            query_not_heard_lately(&conn, now).unwrap(),
            ["I", "II", "III"]
        );
    }

    const NOW: i64 = 1_800_000_000;

    // The ends of the listens of the log, from the oldest
    fn log_times(conn: &Connection) -> Vec<i64> {
        conn.prepare("SELECT ended FROM listens ORDER BY ended")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn track_totals(conn: &Connection, uri: &str) -> (i64, i64, i64) {
        conn.query_row(
            "SELECT plays, heard, last_played FROM totals WHERE uri = ?1",
            [uri],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    }

    // The times of a listen a day, on `days` after `start`
    fn days(start: i64, days: std::ops::RangeInclusive<i64>) -> Vec<i64> {
        days.map(|day| start + day * DAY).collect()
    }

    // Writes a listen a day, on `days` after `start`, in that order
    fn daily(conn: &mut Connection, start: i64, days: std::ops::RangeInclusive<i64>) {
        for time in self::days(start, days) {
            insert_listen(conn, &played("a", time)).unwrap();
        }
    }

    #[test]
    fn the_log_keeps_a_year_of_its_own_time() {
        let kept = |times: &[i64]| kept_from(times.iter().map(|&time| Ok(time))).unwrap();
        assert_eq!(kept(&[]), None);
        assert_eq!(kept(&[NOW]), None);
        // A listen a day: those more than 366 days back go
        let daily: Vec<i64> = (0..400).map(|day| NOW - day * DAY).collect();
        assert_eq!(kept(&daily), Some(NOW - 366 * DAY));
        // A stretch of 30 days counts for 7
        let broken: Vec<i64> = (0..=100)
            .chain(130..500)
            .map(|day| NOW - day * DAY)
            .collect();
        assert_eq!(kept(&broken), Some(NOW - 389 * DAY));
        // Equal times go together, kept or dropped
        let mut twice = daily[..=365].to_vec();
        twice.extend([NOW - 366 * DAY, NOW - 366 * DAY, NOW - 367 * DAY]);
        assert_eq!(kept(&twice), Some(NOW - 366 * DAY));
        let mut twice = daily[..=365].to_vec();
        twice.extend([NOW - 367 * DAY, NOW - 367 * DAY]);
        assert_eq!(kept(&twice), Some(NOW - 365 * DAY));
        // Two listens more than a year apart are a stretch of a week
        assert_eq!(kept(&[NOW, NOW - 400 * DAY]), None);
    }

    #[test]
    fn listens_older_than_a_year_are_dropped_but_not_their_totals() {
        let mut conn = test_db();
        daily(&mut conn, NOW, -399..=0);
        assert_eq!(log_times(&conn), days(NOW, -366..=0));
        assert_eq!(track_totals(&conn, "a"), (400, 400 * 600, NOW));
    }

    // A clock put two years ahead for a month drops the log a week early at
    // most, and only while it's wrong: once it's put right, the log keeps a
    // year back from the real time again, and the listens logged ahead
    #[test]
    fn a_clock_set_ahead_keeps_the_log() {
        let mut conn = test_db();
        daily(&mut conn, NOW, -399..=0);
        let ahead = NOW + 2 * 365 * DAY;
        daily(&mut conn, ahead, 1..=30);
        // By the clock it would be from 336 days back, a month on
        let mut expected = days(NOW, -330..=0);
        expected.extend(days(ahead, 1..=30));
        assert_eq!(log_times(&conn), expected);

        // Put right a month on, for 200 days. The month logged ahead is a
        // stretch of the real times, which counts for a week, so the log
        // keeps more than a year back
        daily(&mut conn, NOW, 31..=230);
        let mut expected = days(NOW, -160..=0);
        expected.extend(days(NOW, 31..=230));
        expected.extend(days(ahead, 1..=30));
        assert_eq!(log_times(&conn), expected);
        assert!(expected[0] < NOW + 230 * DAY - KEPT);
    }

    // A listen at a time set back is the oldest of the log, which drops
    // nothing, and isn't dropped: so a listen saved while it goes on is
    // still one when it ends, and counted once
    #[test]
    fn a_clock_set_back_drops_nothing() {
        let mut conn = test_db();
        daily(&mut conn, NOW, -399..=0);
        // In 2000
        let back = 946_684_800;
        let going_on = Listen {
            counted: true,
            ..listen("b", back, 240)
        };
        let id = insert_listen(&mut conn, &going_on).unwrap();
        let ended = Listen {
            counted: true,
            row: Some(SavedRow { id, ended: back }),
            ..listen("b", back + 60, 300)
        };
        insert_listen(&mut conn, &ended).unwrap();

        let mut expected = vec![back + 60];
        expected.extend(days(NOW, -366..=0));
        assert_eq!(log_times(&conn), expected);
        assert_eq!(track_totals(&conn, "b"), (1, 300, back + 60));
    }

    // Whatever a write drops, a year back from it by the clock drops too,
    // and never the listen written: on logs whose listens are minutes to
    // months apart, written now and then with the clock years ahead or back
    #[test]
    fn the_log_drops_no_more_than_a_year_back() {
        let mut dropped = 0;
        // Long enough for the log to hold a year of its own time
        for seed in 1..=4_u64 {
            // xorshift64, so that a failure is the same each time
            let mut state = seed;
            let mut random = move |below: i64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % below as u64) as i64
            };
            let rows = |conn: &Connection| -> HashMap<i64, i64> {
                conn.prepare("SELECT rowid, ended FROM listens")
                    .unwrap()
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            };
            let mut conn = test_db();
            let (mut clock, mut offset) = (NOW, 0);
            for _ in 0..800 {
                clock += 1 + match random(10) {
                    0 => random(90 * DAY),
                    1..=3 => random(3 * DAY),
                    _ => random(3600),
                };
                if random(40) == 0 {
                    offset = [0, 2 * 365 * DAY, -10 * 365 * DAY][random(3) as usize];
                }
                let time = clock + offset;
                let before = rows(&conn);
                let id = insert_listen(&mut conn, &played("a", time)).unwrap();
                let after = rows(&conn);
                assert_eq!(after.get(&id), Some(&time), "seed {seed}");
                for (row, ended) in before {
                    if !after.contains_key(&row) {
                        dropped += 1;
                        assert!(ended < time - KEPT, "seed {seed}: {ended} at {time}");
                    }
                }
            }
        }
        assert!(dropped > 0);
    }

    // How long writing a listen takes with a log of 50,000, a year of a
    // listen every ten minutes, as each write walks the year back to drop
    // what's past it, see `kept_from()`; on the main thread too, at quit
    // and before a smart playlist reads the stats, see `save_listen()`
    #[test]
    #[ignore]
    fn time_listen_writes() {
        let mut conn = test_db();
        let n: i64 = 50_000;
        {
            let tx = conn.transaction().unwrap();
            for i in 0..n {
                tx.execute(
                    "INSERT INTO listens (uri, ended, heard, counted) VALUES (?1, ?2, 300, 1)",
                    params![format!("file:///music/{}", i % 20_000), NOW - i * 632],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let writes = 100;
        let start = std::time::Instant::now();
        for i in 1..=writes {
            insert_listen(&mut conn, &played("a", NOW + i * 600)).unwrap();
        }
        let each = start.elapsed() / writes as u32;
        println!(
            "A listen written with a log of {n}: {} µs",
            each.as_micros()
        );
    }

    // A break counts for a week: the listens from before it are kept until
    // a year of listening has passed, though by the clock it has
    #[test]
    fn a_break_counts_for_a_week() {
        let mut conn = test_db();
        daily(&mut conn, NOW, 0..=179);
        let back = NOW + (179 + 270) * DAY;
        daily(&mut conn, back, 0..=0);
        let mut expected = days(NOW, 0..=179);
        expected.push(back);
        assert_eq!(log_times(&conn), expected);

        // 200 days back to the first listen after the break, and a week for
        // the break: those more than 159 days before it go
        daily(&mut conn, back, 1..=200);
        let mut expected = days(NOW, 20..=179);
        expected.extend(days(back, 0..=200));
        assert_eq!(log_times(&conn), expected);
    }

    #[test]
    fn the_last_played_time_does_not_go_back() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        insert_listen(&mut conn, &listen("a", now, 60)).unwrap();
        insert_listen(&mut conn, &listen("a", now - 60, 60)).unwrap();
        let last_played: i64 = conn
            .query_row("SELECT last_played FROM totals", [], |row| row.get(0))
            .unwrap();
        assert_eq!(last_played, now);
    }

    #[test]
    fn track_stats_are_the_totals_of_the_tracks_heard() {
        let mut conn = test_db();
        let now = 1_800_000_000;
        insert_listen(&mut conn, &played("a", now - DAY)).unwrap();
        insert_listen(&mut conn, &played("a", now - 2 * DAY)).unwrap();
        // Heard since, but not long enough to be a play
        insert_listen(&mut conn, &listen("a", now, 60)).unwrap();
        insert_listen(&mut conn, &listen("b", now - 3 * DAY, 60)).unwrap();

        let uris = ["a", "b", "never heard"].map(String::from);
        let stats = query_track_stats(&mut conn, &uris).unwrap();
        assert_eq!(stats.len(), 2);
        assert_eq!(
            stats["a"],
            TrackStats {
                plays: 2,
                last_heard: now
            }
        );
        assert_eq!(
            stats["b"],
            TrackStats {
                plays: 0,
                last_heard: now - 3 * DAY
            }
        );
    }

    #[test]
    fn a_newer_schema_is_left_as_it_is() {
        let mut conn = test_db();
        insert_listen(&mut conn, &listen("a", 1_800_000_000, 60)).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();

        migrate(&mut conn).unwrap();
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION + 1);
        assert_eq!(query_recently_played(&conn).unwrap(), ["a"]);
    }

    #[test]
    fn migrating_again_keeps_the_listens() {
        let mut conn = test_db();
        insert_listen(&mut conn, &listen("a", 1_800_000_000, 60)).unwrap();
        conn.pragma_update(None, "user_version", 0).unwrap();

        migrate(&mut conn).unwrap();
        assert_eq!(query_recently_played(&conn).unwrap(), ["a"]);
    }

    #[test]
    fn version_1_gains_the_favorites_and_keeps_the_listens() {
        let mut conn = test_db();
        insert_listen(&mut conn, &listen("a", 1_800_000_000, 60)).unwrap();
        conn.execute_batch("DROP TABLE favorites").unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();

        migrate(&mut conn).unwrap();
        insert_favorite(&conn, "a", 1_800_000_000).unwrap();
        assert_eq!(query_favorites(&conn).unwrap(), ["a"]);
        assert_eq!(query_recently_played(&conn).unwrap(), ["a"]);
    }

    #[test]
    fn version_2_gains_the_favorite_works_and_keeps_the_favorites() {
        let mut conn = test_db();
        insert_favorite(&conn, "file:///music/a.flac", 1).unwrap();
        conn.execute_batch(
            "DROP TABLE favorite_works; DROP TABLE favorite_recordings;
             PRAGMA user_version = 2;",
        )
        .unwrap();

        migrate(&mut conn).unwrap();
        set_work(&conn, "work", true, 2).unwrap();
        assert_eq!(query_favorites(&conn).unwrap(), ["file:///music/a.flac"]);
        assert_eq!(
            query_favorite_work_keys(&conn).unwrap(),
            ["work".to_string()].into()
        );
    }

    #[test]
    fn version_3_gains_the_favorite_albums_and_keeps_the_other_favorites() {
        let mut conn = test_db();
        insert_favorite(&conn, "file:///music/a.flac", 1).unwrap();
        set_work(&conn, "work", true, 2).unwrap();
        conn.execute_batch(
            "DROP TABLE favorite_albums;
             PRAGMA user_version = 3;",
        )
        .unwrap();

        migrate(&mut conn).unwrap();
        set_albums(&mut conn, &["album".to_string()], true, 3).unwrap();
        assert_eq!(query_favorites(&conn).unwrap(), ["file:///music/a.flac"]);
        assert_eq!(
            query_favorite_work_keys(&conn).unwrap(),
            ["work".to_string()].into()
        );
        assert_eq!(
            query_favorite_albums(&conn).unwrap(),
            [FavoriteAlbum {
                id: "album".to_string(),
                uri: None
            }]
        );
    }

    fn album_ids(conn: &Connection) -> Vec<String> {
        query_favorite_albums(conn)
            .unwrap()
            .into_iter()
            .map(|album| album.id)
            .collect()
    }

    #[test]
    fn favorite_albums_are_in_the_order_they_were_marked() {
        let mut conn = test_db();
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        set_albums(&mut conn, &ids(&["c"]), true, 10).unwrap();
        // Marked together, in the order of the grid
        set_albums(&mut conn, &ids(&["b", "a"]), true, 20).unwrap();
        // Marking one again keeps its place
        set_albums(&mut conn, &ids(&["c"]), true, 30).unwrap();
        assert_eq!(album_ids(&conn), ["c", "b", "a"]);

        set_albums(&mut conn, &ids(&["b", "c"]), false, 0).unwrap();
        assert_eq!(album_ids(&conn), ["a"]);
    }

    #[test]
    fn favorite_albums_follow_their_new_ids() {
        let mut conn = test_db();
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        set_albums(&mut conn, &ids(&["a", "b", "c"]), true, 10).unwrap();
        let uris = |uris: Vec<(String, String)>| FavoriteAlbumUpdates {
            uris,
            ..Default::default()
        };
        update_albums(
            &mut conn,
            &uris(vec![
                pair("a", "file:///music/a/01.flac"),
                pair("b", "file:///b"),
            ]),
        )
        .unwrap();
        // A URI looked up again doesn't replace the one kept
        update_albums(&mut conn, &uris(vec![pair("a", "file:///music/a/02.flac")])).unwrap();

        // "a" is now "x", and "c" is now "b", which is a favorite already
        let moves = FavoriteAlbumUpdates {
            moves: vec![pair("a", "x"), pair("c", "b")],
            ..Default::default()
        };
        update_albums(&mut conn, &moves).unwrap();
        assert_eq!(
            query_favorite_albums(&conn).unwrap(),
            [
                FavoriteAlbum {
                    id: "x".to_string(),
                    uri: Some("file:///music/a/01.flac".to_string())
                },
                FavoriteAlbum {
                    id: "b".to_string(),
                    uri: Some("file:///b".to_string())
                },
            ]
        );

        // Unmarked before its URI was kept, it stays unmarked
        set_albums(&mut conn, &ids(&["b"]), false, 0).unwrap();
        update_albums(&mut conn, &uris(vec![pair("b", "file:///b")])).unwrap();
        assert_eq!(album_ids(&conn), ["x"]);
    }

    #[test]
    fn a_work_is_a_favorite_while_it_or_a_recording_of_it_is_marked() {
        let conn = test_db();
        let recording = FavoriteRecording {
            work_key: "b".to_string(),
            album_id: "album".to_string(),
            uri: "file:///music/b1.flac".to_string(),
        };
        let keys = |names: &[&str]| -> std::collections::HashSet<String> {
            names.iter().map(ToString::to_string).collect()
        };
        set_work(&conn, "a", true, 10).unwrap();
        set_recording(&conn, &recording, true, 20).unwrap();
        assert_eq!(query_favorite_work_keys(&conn).unwrap(), keys(&["a", "b"]));
        assert_eq!(
            query_favorite_recordings(&conn).unwrap(),
            std::collections::HashSet::from([recording.clone()])
        );

        set_recording(&conn, &recording, false, 0).unwrap();
        set_work(&conn, "a", false, 0).unwrap();
        assert!(query_favorite_work_keys(&conn).unwrap().is_empty());
        assert!(query_favorite_recordings(&conn).unwrap().is_empty());
    }

    #[test]
    fn a_favorite_can_be_marked_and_unmarked() {
        let conn = test_db();
        assert!(!query_is_favorite(&conn, "a").unwrap());
        insert_favorite(&conn, "a", 1_800_000_000).unwrap();
        assert!(query_is_favorite(&conn, "a").unwrap());
        assert!(!query_is_favorite(&conn, "b").unwrap());
        delete_favorite(&conn, "a").unwrap();
        assert!(!query_is_favorite(&conn, "a").unwrap());
    }

    #[test]
    fn favorites_are_in_the_order_they_were_marked() {
        let conn = test_db();
        let now = 1_800_000_000;
        insert_favorite(&conn, "c", now - 100).unwrap();
        insert_favorite(&conn, "a", now).unwrap();
        // Marked in the same second, but after
        insert_favorite(&conn, "b", now).unwrap();
        assert_eq!(query_favorites(&conn).unwrap(), ["c", "a", "b"]);
    }

    #[test]
    fn marking_a_favorite_again_keeps_its_place() {
        let conn = test_db();
        let now = 1_800_000_000;
        insert_favorite(&conn, "a", now - 100).unwrap();
        insert_favorite(&conn, "b", now - 50).unwrap();
        insert_favorite(&conn, "a", now).unwrap();
        assert_eq!(query_favorites(&conn).unwrap(), ["a", "b"]);

        // Unmarked first, it goes to the end
        delete_favorite(&conn, "a").unwrap();
        insert_favorite(&conn, "a", now).unwrap();
        assert_eq!(query_favorites(&conn).unwrap(), ["b", "a"]);
    }

    #[test]
    fn clearing_the_history_keeps_the_favorites() {
        let mut conn = test_db();
        let now = now();
        insert_listen(&mut conn, &listen("a", now - 100, 60)).unwrap();
        insert_listen(&mut conn, &listen("b", now - 50, 60)).unwrap();
        insert_favorite(&conn, "a", now).unwrap();
        set_albums(&mut conn, &["album".to_string()], true, now).unwrap();

        delete_history(&mut conn).unwrap();
        assert!(query_recently_played(&conn).unwrap().is_empty());
        let uris = ["a".to_string(), "b".to_string()];
        assert!(query_track_stats(&mut conn, &uris).unwrap().is_empty());
        assert_eq!(query_favorites(&conn).unwrap(), ["a"]);
        assert_eq!(album_ids(&conn), ["album"]);

        // Listening again starts it over
        insert_listen(&mut conn, &listen("b", now, 60)).unwrap();
        assert_eq!(query_recently_played(&conn).unwrap(), ["b"]);
    }
}
