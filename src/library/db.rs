// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

// Bump when the schema or the way the tags are read changes, so that
// the whole library is read again
pub(super) const SCHEMA_VERSION: i32 = 49;

// The paths of the tracks are kept as bytes, as they are not always valid
// UTF-8. The path of a track of a CUE sheet is under its sheet, which is
// the file the track comes from, with the audio files the sheet splits;
// the times and the size are those of the files. The tracks are made again
// for each version, but not the covers, nor the times their files were
// added, see `keep_added_times()`, nor the files the library has had, see
// `seen`. A column added since to a table that outlives the versions is
// added to the table an older version made, see `add_cover_files_column()`
pub(super) const SCHEMA: &str = "DROP TABLE IF EXISTS tracks;
    CREATE TABLE tracks (
        path BLOB PRIMARY KEY,
        file BLOB NOT NULL,
        mtime INTEGER NOT NULL,
        ctime INTEGER NOT NULL,
        size INTEGER NOT NULL,
        added INTEGER NOT NULL,
        album_id TEXT,
        album TEXT,
        album_artist TEXT,
        artist TEXT,
        artist_sort TEXT,
        -- The dates as the tags have them, see `TagDates`, NULL for a tag
        -- the track lacks, written as `TagDate::sort_text()`, so that
        -- MIN() takes the earliest of an album's. An album goes on to its
        -- other dates only where no track has one, see `earliest_sql()`
        release_sort_date TEXT,
        date_tag_sort_date TEXT,
        original_sort_date TEXT,
        recorded_sort_date TEXT,
        disc INTEGER,
        track INTEGER,
        title TEXT,
        search TEXT,
        composers TEXT,
        work_key TEXT,
        work TEXT,
        work_title TEXT,
        work_collection TEXT,
        work_composers TEXT,
        movement_order TEXT,
        performers TEXT,
        label TEXT,
        catalog_number TEXT,
        work_arrangement_of TEXT,
        work_arrangement TEXT,
        work_arrangement_of_id TEXT,
        work_part_ids TEXT,
        -- When the work was composed, as `DateSpan` writes it, e.g.
        -- '1726/1731', see `WorkEntry::composed`
        work_composed TEXT,
        fields TEXT,
        -- What the queue's sort reads of the track, as the queue reads it
        -- from the tags, beside the path, the disc and track numbers and
        -- the dates, see `sort_entries`; NULL for a file whose tags
        -- couldn't be read
        sort_album TEXT,
        sort_shown_album TEXT,
        sort_album_artist TEXT,
        sort_release TEXT,
        sort_artist TEXT,
        sort_artist_sort TEXT,
        sort_composers TEXT,
        sort_work_key TEXT,
        sort_work_name TEXT,
        sort_work_title TEXT,
        sort_heading TEXT
    );
    CREATE INDEX tracks_album ON tracks (album_id);
    CREATE INDEX tracks_file ON tracks (file);
    CREATE INDEX tracks_work ON tracks (work_key);
    -- What a rule matched of the tracks of the files a scan read again,
    -- while a queue or a playlist follows a smart playlist, see
    -- `with_changed()`: a row for each change of a track, with what it was
    -- before the change, under the change's number, which goes on from the
    -- arrival numbers. A following goes by the earliest change past its
    -- own number, which is what it last saw. A track whose file was
    -- renamed as it changed, as a tagger that renames the files does, is
    -- at its new path, with the one it had before. Made again with the
    -- tracks, as it has their fields
    DROP TABLE IF EXISTS changed_tracks;
    CREATE TABLE changed_tracks (
        path BLOB NOT NULL,
        old_path BLOB,
        number INTEGER NOT NULL,
        search TEXT,
        fields TEXT,
        added INTEGER,
        album_id TEXT,
        work_key TEXT,
        PRIMARY KEY (path, number)
    );
    CREATE INDEX changed_tracks_number ON changed_tracks (number);
    CREATE TABLE IF NOT EXISTS covers (
        album_id TEXT PRIMARY KEY,
        path TEXT,
        cover_files TEXT
    );
    CREATE TABLE IF NOT EXISTS added_times (
        file BLOB PRIMARY KEY,
        added INTEGER NOT NULL
    );
    -- A row for each file the scan has read, kept when the file goes: an
    -- audio file, a CUE sheet, and each audio file a sheet splits. What
    -- tells the file apart, see `Identity`, with the times in nanoseconds,
    -- NULL until the scan reads a file that a new version of the schema
    -- took from `added_times`; when the file was added, in seconds; and its
    -- arrival number, see `seen::Arrival`
    CREATE TABLE IF NOT EXISTS seen_files (
        path BLOB PRIMARY KEY,
        inode INTEGER,
        created INTEGER,
        mtime INTEGER,
        size INTEGER,
        added INTEGER,
        arrival INTEGER
    );
    CREATE INDEX IF NOT EXISTS seen_files_identity ON seen_files (inode, created);
    CREATE INDEX IF NOT EXISTS seen_files_arrival ON seen_files (arrival)
        WHERE arrival IS NOT NULL;
    -- The music folders that a scan has read whole, see `seen::finish_scan()`
    CREATE TABLE IF NOT EXISTS read_folders (
        path BLOB PRIMARY KEY
    );
    -- One row: an id made with the database, which a database made again
    -- doesn't have; when the last scan that finished started, in seconds,
    -- NULL until one has; and the last arrival number given
    CREATE TABLE IF NOT EXISTS library_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        library_id TEXT NOT NULL,
        last_scan INTEGER,
        last_arrival INTEGER NOT NULL
    );
    INSERT OR IGNORE INTO library_state (id, library_id, last_arrival)
        VALUES (1, lower(hex(randomblob(16))), 0);";

fn data_dir() -> PathBuf {
    let mut dir = glib::user_data_dir();
    dir.push("dismas");
    dir
}

// Each thread keeps its connection, rather than opening the database for
// each query: the scan has a thread of its own, and the queries of the UI
// run in the threads of GLib's pool
thread_local! {
    static CONNECTION: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

// A query that finds the library damaged has the scan make it again, see
// `rebuild`. A thread whose library was made again since opens the new one
pub(super) fn with_connection<T>(
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    CONNECTION.with_borrow_mut(|connection| {
        if connection.as_ref().is_some_and(rebuild::has_moved) {
            *connection = None;
        }
        let conn = match connection {
            Some(conn) => conn,
            None => connection.insert(open()?),
        };
        query(conn).inspect_err(|e| rebuild::report(conn, e))
    })
}

// Closes this thread's connection, which the next query opens again
pub(super) fn close_connection() {
    CONNECTION.take();
}

// Puts a library in memory in place of the user's, as the connection of
// the test's own thread, for a test that goes through what the UI calls
#[cfg(test)]
pub(crate) fn use_test_library() {
    CONNECTION.set(Some(super::tests::test_db()));
}

// Runs `query` on that library. Never on the user's, which a test that
// didn't put it in place first would open
#[cfg(test)]
pub(crate) fn with_test_library<T>(
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> T {
    assert!(
        CONNECTION.with_borrow(Option::is_some),
        "use_test_library() first"
    );
    with_connection(query).unwrap()
}

// SQLite looks at whether a query was stopped, see `stoppable()`, each
// time a statement has taken this many more steps. Looking this often
// costs nothing that `time_rules` measures
const STEPS_BETWEEN_CHECKS: std::ffi::c_int = 1000;

// Runs `query` with `conn`, and once `stop` is set, from another thread,
// the statement running then or the next one fails with
// `ErrorCode::OperationInterrupted`. Work done between two statements runs
// to the next one, and work after the last one to its end
pub(super) fn stoppable<T>(
    conn: &mut Connection,
    stop: &Arc<AtomicBool>,
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    // A thread keeps its connection for its later queries, so the check is
    // taken off it again, even when the query panics
    struct Checked<'a>(&'a mut Connection);
    impl Drop for Checked<'_> {
        fn drop(&mut self) {
            if let Err(e) = self.0.progress_handler(0, None::<fn() -> bool>) {
                warn!("Unable to stop checking whether a query was stopped: {e}");
            }
        }
    }
    let stop = Arc::clone(stop);
    conn.progress_handler(
        STEPS_BETWEEN_CHECKS,
        Some(move || stop.load(Ordering::Relaxed)),
    )?;
    let checked = Checked(conn);
    query(&mut *checked.0)
}

// A query of the UI, which gives nothing when it fails, as being unable to
// do `what`
pub(super) fn query_or_default<T: Default>(
    what: impl std::fmt::Display,
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> T {
    query_or_none(what, query).unwrap_or_default()
}

// The same, giving none when it fails, for what's kept once it's read,
// which would otherwise be kept empty
pub(super) fn query_or_none<T>(
    what: impl std::fmt::Display,
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> Option<T> {
    with_connection(query)
        .inspect_err(|e| warn!("Unable to {what}: {e}"))
        .ok()
}

fn open() -> rusqlite::Result<Connection> {
    glib::mkdir_with_parents(data_dir(), 0o700);
    open_or_recreate(&library_path())
}

pub(super) fn library_path() -> PathBuf {
    data_dir().join("library.db")
}

// The database is mostly a cache of the tags, so a damaged one is made
// again, rather than leaving the album grid empty for good. It fails to
// open when a new version of the schema can't drop its tables, as their
// pages are damaged: it's made again with what can be read of it, as the
// scan's thread does, see `rebuild`, by whichever thread opens it first,
// once. No thread can have it open then, so none holds a
// `seen::Numbering`. If that fails too, it's set aside and made new, and
// what it can't read again from the files is lost: the files it has had,
// so when the files that came in later were added, and which were new,
// see `seen`. One thread at a time, see `OPENING`
pub(super) fn open_or_recreate(path: &Path) -> rusqlite::Result<Connection> {
    let _opening = opening();
    match open_at(path) {
        Err(e) if rebuild::is_damage(&e) => {
            warn!("The library database is damaged: {e}");
            match rebuild::rebuild_at(path) {
                Ok(Some(salvage)) => {
                    warn!("The library database was made again: {salvage}");
                }
                Ok(None) => (),
                Err(e) => warn!("Unable to make the damaged library database again: {e}"),
            }
        }
        result => return result,
    }
    match open_at(path) {
        Err(e) if rebuild::is_damage(&e) => {
            warn!("The library database is still damaged, making a new one: {e}");
            if let Err(e) = rebuild::set_aside(path, false) {
                warn!("Unable to set the damaged library database aside: {e}");
            }
            open_at(path)
        }
        result => result,
    }
}

// Holds `OPENING`, which isn't reentrant
pub(super) fn opening() -> std::sync::MutexGuard<'static, ()> {
    OPENING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// The indexes that the queue's search reads what the library keeps of the
// tracks from, see `search::QueueSources`, rather than from the whole of
// `tracks`, whose rows take about a page each: each has all the columns
// that its statement reads, `track_entries_sql()` and
// `listing_rows_sql()`. Not partial, so that `query_work_rows()`, whose
// statement has the same condition, still reads the table once rather
// than through the index. Not part of `SCHEMA`, so that a library made
// before them gets them without reading every file again, see
// `open_at()`; an index whose columns change takes another name
const SEARCH_INDEXES: &str = "
    CREATE INDEX IF NOT EXISTS tracks_entries ON tracks (path, added, album_id, work_key);
    CREATE INDEX IF NOT EXISTS tracks_listings ON tracks (work_key, movement_order,
        work_composers, work_arrangement_of, work_arrangement_of_id, work_part_ids, file,
        album_id)";

pub(super) fn has_search_indexes(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(has_object(conn, "index", "tracks_entries")?
        && has_object(conn, "index", "tracks_listings")?)
}

pub(super) fn add_search_indexes(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SEARCH_INDEXES)
}

// The scan's thread and one of the UI's opened the library at once, at
// the first start: switching a new database to WAL takes a lock that the
// other thread's switch fails on at once, without waiting, and its scan or
// its albums failed with it. A damaged library made again by both threads
// at once could leave one on a file the other one deleted. The rebuild of
// a damaged library holds it too, see `rebuild`
static OPENING: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn open_at(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // The scan writes while the UI reads
    conn.pragma_update(None, "journal_mode", "WAL")?;

    add_functions(&conn)?;

    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == SCHEMA_VERSION && has_search_indexes(&conn)? {
        return Ok(conn);
    }

    // Another thread can be opening the database too, so the version is
    // checked again once this one has the database to itself
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        // The tracks are read again; the covers of the albums are kept, as
        // they take a while to create, and the scan replaces the ones of the
        // albums that are gone or changed
        debug!("Library schema version {version}, recreating it");
        keep_added_times(&tx);
        tx.execute_batch(SCHEMA)?;
        add_cover_files_column(&tx)?;
        seen::fill(&tx)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    // Made once, by the thread that opens the library first, which can be
    // the main one: about half a second for 22,000 tracks
    if !has_search_indexes(&tx)? {
        debug!(
            "Making the indexes of the queue's search, in the thread {:?}",
            std::thread::current().name()
        );
        add_search_indexes(&tx)?;
    }
    tx.commit()?;

    Ok(conn)
}

// Keeps the time each file's tracks were added, before a new version of
// the schema drops them, until the scan has read the file again. Otherwise
// every track would be added at that scan: a new file counts as added
// when it was created, which without a birth time is when it was last
// written, as is a file that a sync tool replaced. A database too old to
// have these columns loses them, as before
fn keep_added_times(conn: &Connection) {
    if !matches!(has_object(conn, "table", "tracks"), Ok(true)) {
        return;
    }
    // The WHERE keeps SQLite from taking ON CONFLICT for a join
    let kept = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS added_times (
             file BLOB PRIMARY KEY,
             added INTEGER NOT NULL
         );
         INSERT INTO added_times (file, added)
             SELECT file, MIN(added) FROM tracks WHERE true GROUP BY file
             ON CONFLICT (file) DO UPDATE SET added = MIN(added, excluded.added);",
    );
    if let Err(e) = kept {
        warn!("Unable to keep the times the tracks were added: {e}");
    }
}

// The covers outlive the versions of the schema, so a column added to
// them since is added to the table an older version made. The albums it
// has start without the key of their cover files, which the next scan
// fills in, see `update_covers`
fn add_cover_files_column(conn: &Connection) -> rusqlite::Result<()> {
    let has_column: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('covers') WHERE name = 'cover_files')",
        [],
        |row| row.get(0),
    )?;
    if !has_column {
        conn.execute_batch("ALTER TABLE covers ADD COLUMN cover_files TEXT")?;
    }
    Ok(())
}

// Whether the database has a table or an index, of `kind`, named `name`,
// which one made by an older version can lack
fn has_object(conn: &Connection, kind: &str, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = ?1 AND name = ?2)",
        [kind, name],
        |row| row.get(0),
    )
}

// The paths of the tracks, as they're kept in the database
pub(super) fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

pub(super) fn path_from_bytes(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

// The path of bytes as `path_from_bytes()` gives it, without copying them
pub(super) fn path_of_bytes(bytes: &[u8]) -> Cow<'_, Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Cow::Borrowed(Path::new(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        Cow::Owned(path_from_bytes(bytes.to_vec()))
    }
}

// A condition that leaves out the tracks whose file is in one of the
// folders, and its parameters, see `folder_range()`
pub(super) fn hidden_condition(column: &str, hidden: &[PathBuf]) -> (String, Vec<Vec<u8>>) {
    let mut sql = String::new();
    let mut params = Vec::new();
    for folder in hidden {
        let (start, end) = folder_range(folder);
        sql.push_str(&format!(" AND NOT ({column} >= ? AND {column} < ?)"));
        params.push(start);
        params.push(end);
    }
    (sql, params)
}

// The paths in a folder sort from its path with a slash, included, to its
// path with the character after the slash, '0', left out
pub(super) fn folder_range(folder: &Path) -> (Vec<u8>, Vec<u8>) {
    let mut start = path_bytes(folder).to_vec();
    if start.last() != Some(&b'/') {
        start.push(b'/');
    }
    let mut end = start.clone();
    if let Some(last) = end.last_mut() {
        *last += 1;
    }
    (start, end)
}

// The placeholders of `n` values in a list of SQL, e.g. "?, ?"
pub(super) fn placeholders(n: usize) -> String {
    std::iter::repeat_n("?", n).join(", ")
}
