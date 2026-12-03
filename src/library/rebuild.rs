// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// A library damaged past its header, as by a disk error or a bad copy,
// still opens, as SQLite only reads the pages it needs, but each read of a
// damaged page fails: the scan failed at its first read, and the album
// grid stayed empty at every start, until the user deleted `library.db`,
// losing what can't be read again from the files, see `seen`. The scan's
// thread makes it again, carrying what can be read of that, see
// `rebuild_if_damaged()`; or the thread that opens it, when a new version
// of the schema fails on its damaged pages, see `open_or_recreate()`

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use rusqlite::{ErrorCode, OpenFlags, Params, Row, types::ValueRef};

use super::*;

// Whether a query found the library damaged, see `report()`
static DAMAGED: AtomicBool = AtomicBool::new(false);

// Whether this run looked at whether to make it again: once at most, as a
// failing disk would otherwise be salvaged, losing rows, at every scan
static TRIED: AtomicBool = AtomicBool::new(false);

// The rows of a table read at a time
const RANGE: i64 = 500;

// The highest rowid read a range at a time, past which a damaged index
// would only give a number that makes no sense
const MAX_ROWID: i64 = 100_000_000;

// The most ranges of a table read again in halves as they failed, see
// `read_ranges()`: enough for a few hundred damaged pages, each found
// among the rows of its range in about twenty reads
const MAX_SPLITS: usize = 20_000;

type Failure = Box<dyn std::error::Error + Send + Sync>;

// Whether an error says that the database is damaged. Not one of the
// disk, which a file that's fine can give for a while, nor a full disk,
// nor a database that's busy
pub(super) fn is_damage(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

// A query through `conn` failed with `e`: if the library is damaged, the
// next scan makes it again. Not when the connection's file was made again
// since, which `with_connection()` opens again
pub(super) fn report(conn: &Connection, e: &rusqlite::Error) {
    if is_damage(e) && !has_moved(conn) && !DAMAGED.swap(true, Ordering::Relaxed) {
        warn!("The library database is damaged: {e}");
    }
}

// Whether the file of a connection was replaced or deleted since it was
// opened, as when the library is made again. One in memory, as a test's
// library, never is
pub(super) fn has_moved(conn: &Connection) -> bool {
    let mut moved = 0;
    conn.file_control(
        rusqlite::DEFAULT_NAME,
        rusqlite::FileControl::HasMoved(&mut moved),
    )
    .is_ok()
        && moved != 0
}

// Makes the user's library again if a query found it damaged, or `found`
// is damage, and a check of the whole file says it is. Only from the
// scan's thread, outside `with_connection()`, as it closes this thread's
// connection, and while no `seen::Numbering` is held, as the numbers go
// on from the file made again. Whether it was made again, for the scan to
// read the music folders into it
pub(super) fn rebuild_if_damaged(found: Option<&rusqlite::Error>) -> bool {
    if !(DAMAGED.load(Ordering::Relaxed) || found.is_some_and(is_damage))
        || TRIED.swap(true, Ordering::Relaxed)
    {
        return false;
    }
    close_connection();
    let _opening = opening();
    let rebuilt = rebuild_at(&library_path());
    DAMAGED.store(false, Ordering::Relaxed);
    match rebuilt {
        Ok(Some(salvage)) => {
            warn!("The library database was damaged, and was made again: {salvage}");
            true
        }
        Ok(None) => {
            debug!("The library database was checked, and isn't damaged");
            false
        }
        Err(e) => {
            warn!("Unable to make the damaged library database again: {e}");
            false
        }
    }
}

// What a library made again carried of the damaged one
#[derive(Debug, Default, PartialEq)]
pub(super) struct Salvage {
    // The rows of `seen_files`, and whether some were lost, or only partly
    // read, from the indexes
    pub(super) seen_files: usize,
    pub(super) seen_lost: bool,
    // Whether the id of the library, and its last arrival number, were
    pub(super) state: bool,
    pub(super) covers: usize,
    pub(super) added_times: usize,
    pub(super) read_folders: usize,
}

impl fmt::Display for Salvage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} files seen{}, {} covers, {} added times, {} folders read; {}",
            self.seen_files,
            if self.seen_lost { ", some lost" } else { "" },
            self.covers,
            self.added_times,
            self.read_folders,
            if self.state {
                "the same library"
            } else {
                "a new library"
            }
        )
    }
}

// Makes the library at `path` again, if a check says it's damaged, with
// what can be read of it, and none of what the scan reads again, see
// `carry()`. None if it isn't damaged. Under `OPENING`.
//
// It's built apart, in `library.db.rebuilt`, and renamed over the damaged
// one, which other threads may have open: their connections see that it
// moved and open it again, see `with_connection()`. Their old connections
// leave the new file's WAL alone when they close, as SQLite only deletes
// the WAL of a database that didn't move
pub(super) fn rebuild_at(path: &Path) -> Result<Option<Salvage>, Failure> {
    let damaged = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    damaged.busy_timeout(Duration::from_secs(5))?;
    if is_sound(&damaged)? {
        return Ok(None);
    }

    let rebuilt = with_suffix(path, ".rebuilt");
    utils::remove_if_exists(&rebuilt)?;
    utils::remove_if_exists(&with_suffix(&rebuilt, "-journal"))?;
    let mut build = Connection::open(&rebuilt)?;
    build.pragma_update(None, "journal_mode", "DELETE")?;
    build.execute_batch(SCHEMA)?;
    let tx = build.transaction()?;
    let salvage = carry(&damaged, &tx)?;
    seen::fill(&tx)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    drop(build);
    drop(damaged);

    set_aside(path, true)?;
    std::fs::rename(&rebuilt, path)?;
    Ok(Some(salvage))
}

// Whether the checks of the whole file find nothing wrong: the quick one,
// then the one that also checks that the indexes have the rows of their
// tables. A query can fail as damaged where the file isn't, as one of
// another thread's connection to a file made again since
fn is_sound(conn: &Connection) -> rusqlite::Result<bool> {
    for check in ["quick_check", "integrity_check"] {
        let sql = format!("PRAGMA {check}(1)");
        match conn.query_row(&sql, [], |row| row.get::<_, String>(0)) {
            Ok(result) if result == "ok" => (),
            Ok(result) => {
                warn!("The library database is damaged: {result}");
                return Ok(false);
            }
            Err(e) if is_damage(&e) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

// Moves the files of a damaged library out of the way, rather than
// deleting them, so that they can be salvaged by hand: the database to
// `library.db.damaged`, replacing one from before, and its WAL and its
// rollback journal with it. With `linked`, the database also stays where
// it is, for another file to be renamed over it. Its shared memory is
// deleted. SQLite would replay a WAL or a journal at the database's name
// onto the file made in its place, which a journal is left for only if
// the first read of the damaged one failed to replay it, as the library
// is in WAL mode from its first open on
pub(super) fn set_aside(path: &Path, linked: bool) -> std::io::Result<()> {
    let aside = with_suffix(path, ".damaged");
    utils::remove_if_exists(&aside)?;
    for suffix in ["-wal", "-journal"] {
        utils::remove_if_exists(&with_suffix(&aside, suffix))?;
    }
    if linked {
        if let Err(e) = std::fs::hard_link(path, &aside) {
            warn!("Unable to keep the damaged library database as {aside:?}: {e}");
        }
    } else {
        rename_if_exists(path, &aside)?;
    }
    for suffix in ["-wal", "-journal"] {
        rename_if_exists(&with_suffix(path, suffix), &with_suffix(&aside, suffix))?;
    }
    utils::remove_if_exists(&with_suffix(path, "-shm"))
}

fn rename_if_exists(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

// A row of `seen_files`
struct SeenRow {
    path: Vec<u8>,
    inode: Option<i64>,
    created: Option<i64>,
    mtime: Option<i64>,
    size: Option<i64>,
    added: Option<i64>,
    arrival: Option<i64>,
}

// Copies what the scan can't read again from the files: the files the
// library has had, `seen_files`; the library's id and its last arrival
// number, which the followings of smart playlists go by; when the files
// were added, `added_times`; the folders read whole, and the covers,
// which take long to make again. The rows that can't be read are lost,
// and a value of a type that makes no sense counts as one that can't be.
//
// A file whose row was lost, or whose time added was, counts as one that
// came in before the library: the last scan isn't carried, so that the
// next scan numbers no file as new, and the times the tracks were added
// are a second source of times added
fn carry(from: &Connection, to: &Connection) -> rusqlite::Result<Salvage> {
    let mut salvage = Salvage::default();
    let state = read_state(from)?;
    let (seen, seen_lost) = read_seen_files(from)?;
    salvage.seen_lost = seen_lost;

    let last_arrival = if let Some((id, last_scan, last_arrival)) = &state {
        salvage.state = true;
        to.execute(
            "UPDATE library_state SET library_id = ?1, last_scan = ?2, last_arrival = ?3",
            params![id, last_scan.filter(|_| !seen_lost), last_arrival],
        )?;
        *last_arrival
    } else {
        // A new id, as for a library made again from nothing, with the
        // numbers going on from those carried
        let last_arrival = seen.iter().filter_map(|row| row.arrival).max();
        let last_arrival = last_arrival.unwrap_or(0).max(0);
        to.execute("UPDATE library_state SET last_arrival = ?1", [last_arrival])?;
        last_arrival
    };

    salvage.seen_files = insert_all(
        to,
        "INSERT OR IGNORE INTO seen_files (path, inode, created, mtime, size, added, arrival)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        seen.iter().map(|row| {
            // A number the library hadn't given yet would come back
            let arrival = row.arrival.filter(|arrival| *arrival <= last_arrival);
            (
                &row.path,
                row.inode,
                row.created,
                row.mtime,
                row.size,
                row.added,
                arrival,
            )
        }),
    )?;

    let (covers, _) = read_rows(
        from,
        "covers",
        &["sqlite_autoindex_covers_1"],
        "album_id, path, cover_files",
        |row| Some((text(row, 1)?, text_or_null(row, 2)?, key_or_null(row, 3)?)),
    )?;
    salvage.covers = insert_all(
        to,
        "INSERT OR IGNORE INTO covers (album_id, path, cover_files) VALUES (?1, ?2, ?3)",
        covers
            .values()
            .map(|(album_id, cover, cover_files)| (album_id, cover, cover_files)),
    )?;

    let (added, _) = read_rows(
        from,
        "added_times",
        &["sqlite_autoindex_added_times_1"],
        "file, added",
        |row| Some((blob(row, 1)?, int(row, 2)?)),
    )?;
    let mut added_times: HashMap<Vec<u8>, i64> = added.into_values().collect();
    if seen_lost {
        let (tracks, _) = read_rows(from, "tracks", &["tracks_file"], "file, added", |row| {
            Some((blob(row, 1)?, int(row, 2)?))
        })?;
        let mut first: HashMap<Vec<u8>, i64> = HashMap::new();
        for (file, added) in tracks.into_values() {
            first
                .entry(file)
                .and_modify(|first| *first = (*first).min(added))
                .or_insert(added);
        }
        for (file, added) in first {
            added_times.entry(file).or_insert(added);
        }
    }
    salvage.added_times = insert_all(
        to,
        "INSERT OR IGNORE INTO added_times (file, added) VALUES (?1, ?2)",
        &added_times,
    )?;

    let (read_folders, _) = read_rows(
        from,
        "read_folders",
        &["sqlite_autoindex_read_folders_1"],
        "path",
        |row| blob(row, 1),
    )?;
    salvage.read_folders = insert_all(
        to,
        "INSERT OR IGNORE INTO read_folders (path) VALUES (?1)",
        read_folders.values().map(|path| (path,)),
    )?;
    Ok(salvage)
}

// Inserts the rows with a statement that ignores those already there, and
// gives how many went in
fn insert_all<P: Params>(
    to: &Connection,
    sql: &str,
    rows: impl IntoIterator<Item = P>,
) -> rusqlite::Result<usize> {
    let mut insert = to.prepare(sql)?;
    let mut inserted = 0;
    for row in rows {
        inserted += insert.execute(row)?;
    }
    Ok(inserted)
}

// The id of the library, when its last scan started, and its last arrival
// number, if they can be read
fn read_state(conn: &Connection) -> rusqlite::Result<Option<(String, Option<i64>, i64)>> {
    let state = conn.query_row(
        "SELECT library_id, last_scan, last_arrival FROM library_state WHERE id = 1",
        [],
        |row| {
            let state = || Some((text(row, 0)?, int_or_null(row, 1)?, int(row, 2)?));
            Ok(state())
        },
    );
    match state {
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        state => Ok(tolerated(state)?.flatten()),
    }
}

// What a statement gave, or None if it failed as the library is damaged or
// lacks a table, column or index, see `is_older_schema()`
fn tolerated<T>(result: rusqlite::Result<T>) -> rusqlite::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if is_damage(&e) || is_older_schema(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

// The rows of `seen_files`, and whether some were lost. A row the table
// can't give is taken from its indexes, which have the path, the identity
// and the arrival number of each row, and can be read when the table's
// pages can't: the rest of it is lost
fn read_seen_files(conn: &Connection) -> rusqlite::Result<(Vec<SeenRow>, bool)> {
    let (mut rows, count) = read_rows(
        conn,
        "seen_files",
        &["seen_files_identity", "sqlite_autoindex_seen_files_1"],
        "path, inode, created, mtime, size, added, arrival",
        |row| {
            Some(SeenRow {
                path: blob(row, 1)?,
                inode: int_or_null(row, 2)?,
                created: int_or_null(row, 3)?,
                mtime: int_or_null(row, 4)?,
                size: int_or_null(row, 5)?,
                added: int_or_null(row, 6)?,
                arrival: int_or_null(row, 7)?,
            })
        },
    )?;
    if count == Some(rows.len()) {
        return Ok((rows.into_values().collect(), false));
    }
    let paths = read_index(
        conn,
        "SELECT rowid, path FROM seen_files INDEXED BY sqlite_autoindex_seen_files_1",
        |row| blob(row, 1),
    )?;
    let identities = read_index(
        conn,
        "SELECT rowid, inode, created FROM seen_files INDEXED BY seen_files_identity",
        |row| Some((int_or_null(row, 1)?, int_or_null(row, 2)?)),
    )?;
    let arrivals = read_index(
        conn,
        "SELECT rowid, arrival FROM seen_files INDEXED BY seen_files_arrival
         WHERE arrival IS NOT NULL",
        |row| int(row, 1),
    )?;
    for (rowid, path) in paths {
        rows.entry(rowid).or_insert_with(|| {
            let (inode, created) = identities.get(&rowid).copied().unwrap_or_default();
            SeenRow {
                path,
                inode,
                created,
                mtime: None,
                size: None,
                added: None,
                arrival: arrivals.get(&rowid).copied(),
            }
        });
    }
    Ok((rows.into_values().collect(), true))
}

// The rows of a table that can be read, by their rowids, with how many it
// has, if that can be read. They're read by ranges of rowids: a range that
// fails as it's damaged is read again in halves, down to single rows, so
// that only the rows on damaged pages are lost. The highest rowid and the
// count come from one of `indexes` that can be read, or else from the
// table. `convert` gives what's kept of a row, whose `columns` come after
// the rowid, None for one with a value of another type than the column's
fn read_rows<T>(
    conn: &Connection,
    table: &str,
    indexes: &[&str],
    columns: &str,
    convert: impl Fn(&Row) -> Option<T>,
) -> rusqlite::Result<(BTreeMap<i64, T>, Option<usize>)> {
    let (last, count) = bounds(conn, table, indexes)?;
    let Some(last) = last else {
        return Ok((BTreeMap::new(), count));
    };
    let sql = format!("SELECT rowid, {columns} FROM {table} WHERE rowid BETWEEN ?1 AND ?2");
    let Some(mut stmt) = tolerated(conn.prepare(&sql))? else {
        return Ok((BTreeMap::new(), count));
    };
    let rows = read_ranges(last.min(MAX_ROWID), |low, high| {
        let mut found = stmt.query([low, high])?;
        let mut read = Vec::new();
        while let Some(row) = found.next()? {
            read.push((row.get::<_, i64>(0)?, convert(row)));
        }
        Ok(read)
    })?;
    Ok((rows, count))
}

// The rows of rowids 1 to `last`, read a range at a time by `read`, see
// `read_rows()`. A range that fails as damaged is read again in halves,
// at most `MAX_SPLITS` times: past that, it's lost whole. A table whose
// every read fails, as one whose root page is damaged, under an index
// that gives it a high rowid, would otherwise be read a row at a time,
// some hundreds of millions of reads, while `OPENING` is held
fn read_ranges<T>(
    last: i64,
    mut read: impl FnMut(i64, i64) -> rusqlite::Result<Vec<(i64, Option<T>)>>,
) -> rusqlite::Result<BTreeMap<i64, T>> {
    let mut rows = BTreeMap::new();
    let mut ranges: Vec<(i64, i64)> = (1..=last)
        .step_by(RANGE as usize)
        .map(|low| (low, (low + RANGE - 1).min(last)))
        .collect();
    // Taken from the end
    ranges.reverse();
    let mut splits = 0;
    while let Some((low, high)) = ranges.pop() {
        match read(low, high) {
            Ok(read) => rows.extend(
                read.into_iter()
                    .filter_map(|(rowid, row)| Some((rowid, row?))),
            ),
            Err(e) if is_damage(&e) => {
                if low < high && splits < MAX_SPLITS {
                    splits += 1;
                    let middle = low + (high - low) / 2;
                    ranges.push((middle + 1, high));
                    ranges.push((low, middle));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(rows)
}

// The highest rowid of a table and how many rows it has, read from the
// first of `indexes` that can be read, as each has a row for each of the
// table's, or else from the table, whose last pages give the highest rowid
// when the others can't be read to count them
fn bounds(
    conn: &Connection,
    table: &str,
    indexes: &[&str],
) -> rusqlite::Result<(Option<i64>, Option<usize>)> {
    let sources = indexes.iter().map(|index| format!(" INDEXED BY {index}"));
    for source in sources.chain([String::new()]) {
        let sql = format!("SELECT max(rowid), count(*) FROM {table}{source}");
        let bounds = conn.query_row(&sql, [], |row| {
            Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)?))
        });
        if let Some((last, count)) = tolerated(bounds)? {
            return Ok((last, usize::try_from(count).ok()));
        }
    }
    let sql = format!("SELECT max(rowid) FROM {table}");
    let last = conn.query_row(&sql, [], |row| row.get::<_, Option<i64>>(0));
    Ok((tolerated(last)?.flatten(), None))
}

// Whether a statement failed as the library, made by an older version,
// has no such table, column or index: what it lacks has nothing to carry.
// A statement that fails to prepare gives the error with where it is
fn is_older_schema(e: &rusqlite::Error) -> bool {
    let code = match e {
        rusqlite::Error::SqlInputError { error, .. } => Some(error.code),
        e => e.sqlite_error_code(),
    };
    code == Some(ErrorCode::Unknown)
}

// The values of an index, by the rowids of their rows, up to its first
// page that can't be read
fn read_index<T>(
    conn: &Connection,
    sql: &str,
    convert: impl Fn(&Row) -> Option<T>,
) -> rusqlite::Result<HashMap<i64, T>> {
    let mut values = HashMap::new();
    let Some(mut stmt) = tolerated(conn.prepare(sql))? else {
        return Ok(values);
    };
    let mut rows = match stmt.query([]) {
        Ok(rows) => rows,
        Err(e) if is_damage(&e) => return Ok(values),
        Err(e) => return Err(e),
    };
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                if let (Ok(rowid), Some(value)) = (row.get::<_, i64>(0), convert(row)) {
                    values.insert(rowid, value);
                }
            }
            Ok(None) => break,
            Err(e) if is_damage(&e) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(values)
}

// The value of a column, if it's of the type the column is meant to have,
// as a damaged page can give anything
fn blob(row: &Row, i: usize) -> Option<Vec<u8>> {
    match row.get_ref(i).ok()? {
        ValueRef::Blob(bytes) if !bytes.is_empty() => Some(bytes.to_vec()),
        _ => None,
    }
}

fn text(row: &Row, i: usize) -> Option<String> {
    match row.get_ref(i).ok()? {
        ValueRef::Text(text) if !text.is_empty() => String::from_utf8(text.to_vec()).ok(),
        _ => None,
    }
}

fn int(row: &Row, i: usize) -> Option<i64> {
    match row.get_ref(i).ok()? {
        ValueRef::Integer(n) => Some(n),
        _ => None,
    }
}

// Some(None) for NULL
fn int_or_null(row: &Row, i: usize) -> Option<Option<i64>> {
    match row.get_ref(i).ok()? {
        ValueRef::Null => Some(None),
        _ => int(row, i).map(Some),
    }
}

fn text_or_null(row: &Row, i: usize) -> Option<Option<String>> {
    match row.get_ref(i).ok()? {
        ValueRef::Null => Some(None),
        _ => text(row, i).map(Some),
    }
}

// The same, for the key of an album's cover files, which is empty for an
// album without any, see `update_covers()`
fn key_or_null(row: &Row, i: usize) -> Option<Option<String>> {
    match row.get_ref(i).ok()? {
        ValueRef::Text(b"") => Some(Some(String::new())),
        _ => text_or_null(row, i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A table whose every read fails as damaged is read once a range, and
    // split at most `MAX_SPLITS` times, rather than a row at a time
    #[test]
    fn a_table_whose_reads_all_fail_is_split_a_limited_number_of_times() {
        let mut reads = 0;
        let rows = read_ranges::<()>(MAX_ROWID, |_, _| {
            reads += 1;
            Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                None,
            ))
        })
        .unwrap();
        assert!(rows.is_empty());
        assert_eq!(reads, (MAX_ROWID / RANGE) as usize + 2 * MAX_SPLITS);
    }

    // The rows of a damaged range are read in halves down to single rows,
    // so only those that fail are lost
    #[test]
    fn only_the_rows_that_fail_are_lost() {
        let damaged = [3, 700, 701];
        let rows = read_ranges(1000, |low, high| {
            if damaged.iter().any(|rowid| (low..=high).contains(rowid)) {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                    None,
                ));
            }
            Ok((low..=high).map(|rowid| (rowid, Some(rowid))).collect())
        })
        .unwrap();
        let lost: Vec<i64> = (1..=1000)
            .filter(|rowid| !rows.contains_key(rowid))
            .collect();
        assert_eq!(lost, damaged);
    }
}
